//! The host of lane scripts (`docs/lane-scripts.md`): starts `python3` with a lane file and
//! answers its requests one at a time over JSON lines, from the records ([`crate::replay`])
//! or by letting an [`Engine`] perform the call. However a run ends, the child is gone when
//! [`run`] returns. A real build has no [`Engine`]: [`crate::scriptchooser`] keeps a
//! [`Session`] across the turns of the driver.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::event::Snapshot;
use crate::replay::{self, CallRecord, Decision, FAILED, Mismatch, Outcome, Records, Request};
use crate::script::{HelperDir, Python, RUNNER};

/// The version of the protocol and of the helper's API.
pub const API: u64 = 1;
/// The longest protocol line, in bytes.
pub const LINE_MAX: usize = 4 * 1024 * 1024;
/// The most calls of one build.
pub const CALLS_MAX: usize = 500;
/// How long a script may run without a request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// How often a wait for the script looks at the stop flag.
const STOP_POLL: Duration = Duration::from_millis(50);
/// How long the child has to end by itself after its input is closed.
const GRACE: Duration = Duration::from_secs(2);

/// The operations that end a build.
const ENDINGS: [&str; 3] = ["finish", "done", "fail"];

/// The values a lane starts with.
#[derive(Debug, Clone, PartialEq)]
pub struct Init {
    pub goal: String,
    pub args: Map<String, Value>,
    pub base: Snapshot,
    /// The build's head before its first call.
    pub head: Snapshot,
    /// Whether a change is reviewed before the full tests run on it (`build.created`).
    pub review_first: bool,
}

/// How a build ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndKind {
    Pass,
    Done,
    Fail,
}

impl EndKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EndKind::Pass => "pass",
            EndKind::Done => "done",
            EndKind::Fail => "fail",
        }
    }
}

/// The result of a performed call.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub verdict: String,
    pub summary: String,
    /// All fields of the result, the large ones inline.
    pub fields: Map<String, Value>,
    /// The head after the call.
    pub head: Snapshot,
}

/// What an engine makes of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Performed {
    Value(Reply),
    /// The agent could not do the work: `Failed` in the script.
    Failed(String),
    /// The build stops here; the call stays open.
    Stop {
        reason: StopReason,
        message: String,
    },
    /// The build ends. `review` is set for a pass: `ok` or `none`.
    End {
        kind: EndKind,
        review: Option<String>,
        summary: String,
    },
}

/// Performs the calls of a script.
pub trait Engine {
    /// `finished` are the records of the calls before this one, all finished. What an engine
    /// must know about them (a passed check, an accepting review) comes from there: a resumed
    /// run has a new engine, and a rewound build no longer has the dropped calls.
    fn perform(&mut self, request: &Request, head: &Snapshot, finished: &[CallRecord]) -> Performed;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The script raised, ended without an ending call, hung or broke the protocol.
    ScriptError,
    /// The script and the records differ.
    ReplayMismatch,
    /// The engine refused the call.
    Refused,
    /// Something outside the script is broken.
    Environment,
    /// [`Options::stop`] or [`Options::interrupt`] said so.
    Interrupted,
    /// Too many calls.
    Limit,
    /// A file of the build is not as it was recorded.
    ChangedFile,
}

/// A run that stopped without an ending: it can be continued from its records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub reason: StopReason,
    /// The call at which the run stopped.
    pub call: Option<String>,
    /// `file:line` in the script's folder.
    pub line: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    Ended { kind: EndKind, review: Option<String>, summary: String },
    Stopped(Stop),
}

/// The points of a performed call at which [`Options::stop`] is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    BeforeOpen,
    Opened,
    Performed,
    Recorded,
}

/// Whether to interrupt the run at a point of the named call.
pub type StopAt<'a> = dyn Fn(Point, &str) -> bool + 'a;

/// Where a lane's prints go.
#[derive(Debug, Clone, Default)]
pub enum Prints {
    #[default]
    Discard,
    /// This process's stderr.
    Stderr,
    /// Appended to a file.
    File(PathBuf),
}

pub struct Options<'a> {
    /// The Python to use; `None` looks for one on `PATH`.
    pub python: Option<Python>,
    pub timeout: Duration,
    /// Answer finished calls from their records although their arguments changed.
    pub keep_changed: bool,
    pub prints: Prints,
    /// Asked at every [`Point`] of a performed call; `true` interrupts the run there.
    pub stop: Option<&'a StopAt<'a>>,
    /// Looked at while the script runs; once set, the run is interrupted.
    pub interrupt: Option<&'a AtomicBool>,
}

impl Default for Options<'_> {
    fn default() -> Self {
        Options { python: None, timeout: REQUEST_TIMEOUT, keep_changed: false, prints: Prints::Discard, stop: None, interrupt: None }
    }
}

/// Runs the lane file `script` until the build ends or stops.
pub fn run(script: &Path, init: &Init, records: &mut dyn Records, engine: &mut dyn Engine, options: &Options<'_>) -> RunEnd {
    let started = Session::start(script, options);
    let mut session = match started {
        Ok(s) => s,
        Err(message) => return RunEnd::Stopped(Stop { reason: StopReason::Environment, call: None, line: None, message }),
    };
    session.drive(init, records, engine, options).unwrap_or_else(RunEnd::Stopped)
}

/// The child process. Dropping it closes its input, gives it [`GRACE`] to end, kills its
/// process group and reaps it.
struct ChildGuard {
    child: Child,
    input: Option<ChildStdin>,
    status: Option<ExitStatus>,
    /// [`GRACE`], none once the run is interrupted.
    grace: Duration,
}

impl ChildGuard {
    fn end(&mut self) -> Option<ExitStatus> {
        self.input = None;
        if self.status.is_none() {
            let until = Instant::now() + self.grace;
            let mut nap = Duration::from_millis(1);
            while matches!(crate::gate::exited(&self.child), Ok(false)) && Instant::now() < until {
                std::thread::sleep(nap);
                nap = (nap * 2).min(Duration::from_millis(20));
            }
            self.status = crate::gate::reap_group(&mut self.child).ok();
        }
        self.status
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.end();
    }
}

/// A message of a script: one more request, or its last word.
pub enum Message {
    Request(Request),
    Last(Map<String, Value>),
}

enum Incoming {
    Line(Vec<u8>),
    TooLong,
    End,
}

/// Reads one line of at most [`LINE_MAX`] bytes. An unfinished last line counts as the end:
/// the child died while writing it.
fn read_line(from: &mut impl BufRead) -> Incoming {
    let mut line = Vec::new();
    match from.take(LINE_MAX as u64 + 1).read_until(b'\n', &mut line) {
        Ok(_) if line.len() > LINE_MAX => Incoming::TooLong,
        Ok(_) if line.last() == Some(&b'\n') => Incoming::Line(line),
        _ => Incoming::End,
    }
}

/// The last message of a script that did not end by a call.
#[derive(Deserialize)]
struct Report {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    message: String,
    file: Option<String>,
    line: Option<u64>,
}

/// A running script. Dropping it ends the child.
pub struct Session {
    child: ChildGuard,
    lines: Receiver<Incoming>,
    /// The newest request, as `call (line)`.
    last: Option<String>,
    // Removed after the child has ended: fields drop in this order.
    _helper: Option<HelperDir>,
}

fn script_error(message: impl Into<String>) -> Stop {
    Stop { reason: StopReason::ScriptError, call: None, line: None, message: message.into() }
}

fn store_error(message: String) -> Stop {
    Stop { reason: StopReason::Environment, call: None, line: None, message }
}

impl Session {
    fn start(script: &Path, options: &Options<'_>) -> Result<Session, String> {
        let python = match &options.python {
            Some(p) => p.clone(),
            None => Python::find(std::env::var_os("PATH").as_deref())?,
        };
        let script = std::path::absolute(script).map_err(|e| format!("{}: {e}", script.display()))?;
        let helper = HelperDir::write().map_err(|e| format!("cannot write the script helper: {e}"))?;
        let runner = helper.path(RUNNER);
        Ok(Session { _helper: Some(helper), ..Session::spawn(&python, &runner, &script, &options.prints)? })
    }

    /// The process of the interpreter.
    pub fn pid(&self) -> u32 {
        self.child.child.id()
    }

    /// Starts `python` with `runner`, whose folder has the helper, on the lane file `script`.
    pub fn spawn(python: &Python, runner: &Path, script: &Path, prints: &Prints) -> Result<Session, String> {
        let prints = match prints {
            Prints::Discard => Stdio::null(),
            Prints::Stderr => Stdio::inherit(),
            Prints::File(p) => {
                let file: File = OpenOptions::new().create(true).append(true).open(p).map_err(|e| format!("{}: {e}", p.display()))?;
                file.into()
            }
        };
        let mut cmd = python.command(runner, script);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(prints).process_group(0);
        crate::session::terminate_with_parent(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("{} does not start: {e}", python.exe.display()))?;
        let output = child.stdout.take().expect("stdout is piped");
        let child = ChildGuard { input: child.stdin.take(), child, status: None, grace: GRACE };
        // The bound keeps a script that writes without waiting for answers from filling memory.
        let (tx, lines) = sync_channel(1);
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let next = read_line(&mut output);
                let more = matches!(next, Incoming::Line(_));
                if tx.send(next).is_err() || !more {
                    return;
                }
            }
        });
        Ok(Session { child, lines, last: None, _helper: None })
    }

    /// The first exchange: the values the lane starts with, and the version check.
    pub fn greet(&mut self, init: &Init, timeout: Duration, stop: Option<&AtomicBool>) -> Result<(), Stop> {
        self.send(&json!({"api": API, "goal": init.goal, "args": init.args, "base": init.base, "head": init.head,
            "review_first": init.review_first}));
        let hello = self.receive(timeout, stop)?;
        if hello.get("hello") != Some(&json!(API)) {
            return Err(script_error(format!("the script helper does not speak API version {API}")));
        }
        Ok(())
    }

    /// The next message: a request, or the script's last one.
    pub fn next(&mut self, timeout: Duration, stop: Option<&AtomicBool>) -> Result<Message, Stop> {
        let message = self.receive(timeout, stop)?;
        if !message.contains_key("call") {
            return Ok(Message::Last(message));
        }
        let request: Request =
            serde_json::from_value(Value::Object(message)).map_err(|e| script_error(format!("the script sent a request that is not valid: {e}")))?;
        self.last = Some(match &request.line {
            Some(l) => format!("{} ({l})", request.call),
            None => request.call.clone(),
        });
        Ok(Message::Request(request))
    }

    /// Sends one message. A child that is gone shows at the next receive.
    pub fn send(&mut self, message: &Value) {
        if let Some(input) = &mut self.child.input {
            let _ = input.write_all(format!("{message}\n").as_bytes());
        }
    }

    /// The next line; an interrupted wait ends the child without its grace.
    fn receive(&mut self, timeout: Duration, stop: Option<&AtomicBool>) -> Result<Map<String, Value>, Stop> {
        let after = self.last.as_ref().map_or("before its first call".to_string(), |l| format!("after {l}"));
        let until = Instant::now() + timeout;
        let received = loop {
            if stop.is_some_and(|s| s.load(Ordering::SeqCst)) {
                self.child.grace = Duration::ZERO;
                return Err(Stop { reason: StopReason::Interrupted, ..script_error("the run was interrupted") });
            }
            let left = until.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(if stop.is_some() { left.min(STOP_POLL) } else { left }) {
                Err(RecvTimeoutError::Timeout) if Instant::now() < until => {}
                other => break other,
            }
        };
        match received {
            Ok(Incoming::Line(line)) => match serde_json::from_slice(&line) {
                Ok(Value::Object(m)) => Ok(m),
                _ => Err(script_error(format!("the script sent a line that is not a JSON object {after}"))),
            },
            Ok(Incoming::TooLong) => Err(script_error(format!("the script sent a line of more than {} MiB {after}", LINE_MAX / (1024 * 1024)))),
            Ok(Incoming::End) | Err(RecvTimeoutError::Disconnected) => {
                let how = self.child.end().map_or("unknown status".to_string(), |s| s.to_string());
                Err(script_error(format!("the script ended early, {after} ({how})")))
            }
            Err(RecvTimeoutError::Timeout) => {
                // A script that hangs does not end by itself.
                self.child.grace = Duration::ZERO;
                Err(script_error(format!("the script made no request for {} s, {after}", timeout.as_secs_f64())))
            }
        }
    }

    fn drive(&mut self, init: &Init, records: &mut dyn Records, engine: &mut dyn Engine, options: &Options<'_>) -> Result<RunEnd, Stop> {
        self.greet(init, options.timeout, options.interrupt)?;
        let mut head = init.head.clone();
        for position in 0.. {
            let request = match self.next(options.timeout, options.interrupt)? {
                Message::Request(r) => r,
                Message::Last(mut message) => return last_message(&mut message, records.calls(), position),
            };
            let answered = if position < CALLS_MAX { answer(&request, position, &head, records, engine, options) } else { Err(too_many(CALLS_MAX)) };
            match answered {
                Ok(Answer::Go { outcome, fields }) => {
                    head = outcome.head.clone();
                    self.send(&reply(&request.call, &outcome, fields));
                }
                Ok(Answer::End(end)) => {
                    self.send(&json!({"call": request.call, "stop": "the build ended"}));
                    return Ok(end);
                }
                Err(stop) => {
                    // An interrupted run ends where it stands, like a killed one.
                    if stop.reason != StopReason::Interrupted {
                        self.send(&json!({"call": request.call, "stop": stop.message}));
                    }
                    return Err(Stop { call: stop.call.or(Some(request.call)), line: stop.line.or(request.line), ..stop });
                }
            }
        }
        unreachable!("the call limit ends the loop")
    }
}

/// The stop at the call after the `max`-th.
pub fn too_many(max: usize) -> Stop {
    Stop { reason: StopReason::Limit, call: None, line: None, message: format!("the script made more than {max} calls") }
}

/// The end of a run whose script stopped asking.
pub fn last_message(message: &mut Map<String, Value>, calls: &[CallRecord], position: usize) -> Result<RunEnd, Stop> {
    let mismatch = |m: Mismatch| {
        let Mismatch::DifferentCall { expected, .. } = &m else { unreachable!("at_end gives no other") };
        Stop { reason: StopReason::ReplayMismatch, call: Some(expected.0.clone()), line: None, message: m.to_string() }
    };
    if let Some(error) = message.remove("error") {
        let r: Report = serde_json::from_value(error).map_err(|e| script_error(format!("the script sent an error that is not valid: {e}")))?;
        return Err(Stop { line: place(&r), ..script_error(format!("{}: {}", r.kind, r.message)) });
    }
    if let Some(Value::String(reason)) = message.remove("failed") {
        replay::at_end(calls, position).map_err(mismatch)?;
        return Ok(RunEnd::Ended { kind: EndKind::Fail, review: None, summary: reason });
    }
    if message.contains_key("returned") {
        replay::at_end(calls, position).map_err(mismatch)?;
        return Err(script_error("main returned without lane.finish(), lane.done() or lane.fail()"));
    }
    Err(script_error("the script sent a message that is not known"))
}

fn place(r: &Report) -> Option<String> {
    let file = r.file.as_ref()?;
    Some(r.line.map_or(file.clone(), |l| format!("{file}:{l}")))
}

enum Answer {
    Go { outcome: Outcome, fields: Map<String, Value> },
    End(RunEnd),
}

/// The wire form of a finished call; the same for a performed and a replayed one.
pub fn reply(call: &str, outcome: &Outcome, mut fields: Map<String, Value>) -> Value {
    if outcome.verdict == FAILED {
        return json!({"call": call, "failed": outcome.summary, "head": outcome.head});
    }
    fields.insert("verdict".into(), json!(outcome.verdict));
    fields.insert("summary".into(), json!(outcome.summary));
    json!({"call": call, "result": fields, "head": outcome.head})
}

/// Answers one request from the records, or performs it and records the result.
fn answer(
    request: &Request,
    position: usize,
    head: &Snapshot,
    records: &mut dyn Records,
    engine: &mut dyn Engine,
    options: &Options<'_>,
) -> Result<Answer, Stop> {
    let decision = replay::decide(records.calls(), position, request, options.keep_changed);
    match decision {
        Decision::Mismatch(m) => {
            return Err(Stop { reason: StopReason::ReplayMismatch, ..script_error(m.to_string()) });
        }
        Decision::Answer | Decision::AnswerKept => {
            if decision == Decision::AnswerKept {
                records.mark_kept(position).map_err(store_error)?;
            }
            let outcome = records.calls()[position].outcome().expect("an answered call is finished").clone();
            let fields = replay::check_files(&request.call, &outcome, &|p| records.read_file(p))
                .map_err(|m| Stop { reason: StopReason::ReplayMismatch, ..script_error(m.to_string()) })?;
            return ended_or_go(request, outcome, fields);
        }
        Decision::Rerun | Decision::DropOpen | Decision::Run => {}
    }

    let ask = |point: Point| match options.stop {
        Some(stop) if stop(point, &request.call) => Err(Stop { reason: StopReason::Interrupted, ..script_error("the run was interrupted") }),
        _ => Ok(()),
    };
    ask(Point::BeforeOpen)?;
    if decision == Decision::DropOpen {
        records.drop_open().map_err(store_error)?;
    }
    records.open(CallRecord::open(request)).map_err(store_error)?;
    ask(Point::Opened)?;
    let performed = engine.perform(request, head, &records.calls()[..position]);
    ask(Point::Performed)?;
    let (verdict, summary, fields, head) = match performed {
        Performed::Value(r) => (r.verdict, r.summary, r.fields, r.head),
        Performed::Failed(why) => (FAILED.to_string(), why, Map::new(), head.clone()),
        Performed::Stop { reason, message } => return Err(Stop { reason, ..script_error(message) }),
        Performed::End { kind, review, summary } => {
            let fields = Map::from_iter([("review".to_string(), json!(review))]);
            (kind.as_str().to_string(), summary, fields, head.clone())
        }
    };
    let (outcome, contents) = Outcome::split(&request.call, &verdict, &summary, fields, head);
    records.finish(outcome.clone(), contents).map_err(store_error)?;
    ask(Point::Recorded)?;
    // Read back, so that the script gets the very values a replay gives it: parsing a number
    // from its text can change the last digit.
    let fields = replay::check_files(&request.call, &outcome, &|p| records.read_file(p)).map_err(|m| store_error(m.to_string()))?;
    ended_or_go(request, outcome, fields)
}

/// An ending call ends the run, also when it is answered from its record.
fn ended_or_go(request: &Request, outcome: Outcome, fields: Map<String, Value>) -> Result<Answer, Stop> {
    if !ENDINGS.contains(&request.op.as_str()) {
        return Ok(Answer::Go { outcome, fields });
    }
    let kind = [EndKind::Pass, EndKind::Done, EndKind::Fail]
        .into_iter()
        .find(|k| k.as_str() == outcome.verdict)
        .ok_or_else(|| store_error(format!("the call {} has no ending as its result", request.call)))?;
    let review = fields.get("review").and_then(Value::as_str).map(str::to_string);
    Ok(Answer::End(RunEnd::Ended { kind, review, summary: outcome.summary }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_bounded_and_an_unfinished_one_is_the_end() {
        let mut two: &[u8] = b"{}\n{\"a\"";
        assert!(matches!(read_line(&mut two), Incoming::Line(l) if l == b"{}\n"));
        assert!(matches!(read_line(&mut two), Incoming::End));
        assert!(matches!(read_line(&mut &b""[..]), Incoming::End));
        let mut long = vec![b' '; LINE_MAX - 1];
        long.push(b'\n');
        assert!(matches!(read_line(&mut &long[..]), Incoming::Line(_)));
        long.insert(0, b' ');
        assert!(matches!(read_line(&mut &long[..]), Incoming::TooLong));
    }

    #[test]
    fn a_failed_call_goes_out_as_failed() {
        let head = Snapshot::of_only_repo("c");
        let (o, _) = Outcome::split("x", FAILED, "no idea", Map::new(), head.clone());
        assert_eq!(reply("x", &o, Map::new()), json!({"call": "x", "failed": "no idea", "head": {"main": "c"}}));
        let fields = Map::from_iter([("ok".to_string(), json!(true))]);
        let (o, _) = Outcome::split("x", "ok", "fine", fields.clone(), head);
        assert_eq!(reply("x", &o, fields), json!({"call": "x", "result": {"ok": true, "verdict": "ok", "summary": "fine"}, "head": {"main": "c"}}));
    }
}
