//! The chooser of a build (`docs/lane-scripts.md` section 17): a Python lane says what
//! comes next, the driver does it. The script lives in a [`Session`] across the turns of one
//! driver. It is told the results of the calls that are finished, made from the history by
//! [`project`]; a request that has none yet is the answer of [`Chooser::next`], and stays the
//! answer until its call is finished.
//!
//! The chooser writes nothing: a finished call has one record, its `step.result`.

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::brief_sources;
use crate::chooser::{Asked, Call, CallArgs, Chooser, Ending, Next, RepairOf, SCRIPT};
use crate::command;
use crate::event::{
    CallKept, CheckDetail, MAIN_REPO, Origin, Outcome as BuildOutcome, ResultDetail, ReviewPolicy, ScriptStarted, Snapshot, StopCause, Verdict,
};
use crate::fold::{Closed, deciding};
use crate::history::{History, PastCall};
use crate::layout::{BuildPaths, RUN_STDERR, RUN_STDOUT};
use crate::profile::{AUTHOR, CLASS_NAMES, REVIEWER, WORKER};
use crate::replay::{self, CallRecord, CallState, Decision, FAILED, Mismatch, Outcome, Request, args_sha256};
use crate::restore::Files;
use crate::rules::{self, FINAL_CHECK, RECORD, SETUP};
use crate::schema;
use crate::script::Python;
use crate::scripthost::{self, API, CALLS_MAX, Init, Message, Prints, REQUEST_TIMEOUT, RunEnd, Session, Stop, StopReason};
use crate::util::event_text;
use crate::work::Work;

/// The operations a build runs, with the arguments each may have.
const BUILT: [(&str, &[&str]); 10] = [
    ("design", &["prompt", "inputs"]),
    ("author", &["prompt", "inputs", "schema", "by"]),
    ("change", &["prompt", "inputs", "repair", "schema", "by"]),
    ("check", &[]),
    ("review", &["prompt", "inputs"]),
    ("run", &["argv", "commit", "timeout_s"]),
    ("reset", &["to"]),
    ("finish", &["report", "review", "merge"]),
    ("done", &["summary"]),
    ("fail", &["reason"]),
];

/// How long a command of a script may run when it does not say, in seconds.
pub const RUN_TIMEOUT_S: u64 = 600;

/// What a script asks a command to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub argv: Vec<String>,
    /// The message of the commit of what it changes.
    pub commit: Option<String>,
    pub timeout_s: u64,
}

impl RunArgs {
    /// Reads them from the arguments of a request; the error is a mistake of the script.
    pub fn of(args: &Map<String, Value>) -> Result<RunArgs, String> {
        let argv: Option<Vec<String>> = args.get("argv").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
        let whole = args.get("argv").and_then(Value::as_array).map(Vec::len);
        let argv = argv.filter(|a| !a.is_empty() && Some(a.len()) == whole).ok_or("argv must be a list of texts with at least one entry")?;
        if argv[0].is_empty() || argv.iter().any(|a| a.contains('\0')) {
            return Err("argv needs a program, and no entry may hold a NUL character".into());
        }
        let commit = match args.get("commit") {
            None => None,
            Some(Value::String(m)) if !m.trim().is_empty() && !m.contains('\0') => Some(m.clone()),
            Some(_) => return Err("commit must be a text that is not empty, the message of the commit, without a NUL character".into()),
        };
        let timeout_s = match args.get("timeout_s") {
            None => RUN_TIMEOUT_S,
            Some(t) => t.as_u64().filter(|t| *t > 0).ok_or("timeout_s must be a whole number of seconds, 1 or more")?,
        };
        Ok(RunArgs { argv, commit, timeout_s })
    }
}

/// Where a script asks a reset to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetArgs {
    pub to: Snapshot,
}

impl ResetArgs {
    /// Reads them from the arguments of a request: a snapshot of the build's repository, or a
    /// commit id as a text. The error is a mistake of the script; whether the commit is one a
    /// reset may go to is for [`rules::reset_target`].
    pub fn of(args: &Map<String, Value>) -> Result<ResetArgs, String> {
        let commit = match args.get("to") {
            Some(Value::String(commit)) => Some(commit),
            Some(Value::Object(map)) if map.len() == 1 => match map.get(MAIN_REPO) {
                Some(Value::String(commit)) => Some(commit),
                _ => None,
            },
            _ => None,
        };
        let commit = commit.filter(|c| !c.is_empty()).ok_or("to must be a snapshot of this build, for example lane.base, or the id of a commit")?;
        Ok(ResetArgs { to: Snapshot::of_only_repo(commit) })
    }
}

/// The most bytes of a `report` as JSON.
pub const REPORT_MAX: usize = 16_000;

/// A script and what it runs with.
pub struct Script<'a> {
    /// The Python to use; without one it is looked for on `path` when the script starts.
    pub python: Option<Python>,
    pub path: Option<OsString>,
    /// The runner beside its helper, and the lane file, of the version in force.
    pub runner: PathBuf,
    pub lane: PathBuf,
    /// The hash of the copy that runs.
    pub sha256: String,
    pub prints: Prints,
    pub goal: String,
    /// What the script sees as `lane.args`: the build's, in every run.
    pub args: Map<String, Value>,
    pub base: Snapshot,
    /// What the script sees as `lane.review_first`: the build's, in every run.
    pub review_first: bool,
    /// The reviewers of a review, when there are several.
    pub reviewers: Vec<String>,
    pub files: Box<Files<'a>>,
    /// The build folder, with the design notes and the lane's files that calls are given.
    pub build: BuildPaths,
    /// How long the script may run without a request ([`REQUEST_TIMEOUT`]).
    pub timeout: Duration,
    /// The most calls ([`CALLS_MAX`]).
    pub calls_max: usize,
    pub stop: Option<&'a AtomicBool>,
}

impl<'a> Script<'a> {
    /// `lane` run by `runner`, with the limits of a real build and nothing else set.
    pub fn new(runner: PathBuf, lane: PathBuf, goal: &str, base: Snapshot, files: Box<Files<'a>>) -> Script<'a> {
        Script {
            python: None,
            path: None,
            runner,
            lane,
            sha256: String::new(),
            prints: Prints::Discard,
            goal: goal.to_string(),
            args: Map::new(),
            base,
            review_first: false,
            reviewers: vec![],
            files,
            build: BuildPaths { dir: PathBuf::new() },
            timeout: REQUEST_TIMEOUT,
            calls_max: CALLS_MAX,
            stop: None,
        }
    }
}

/// The chooser of one driver.
pub struct ScriptChooser<'a> {
    script: Script<'a>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    /// The records of the finished calls, made once each.
    records: Vec<CallRecord>,
    /// How many requests this run of the script has had answered.
    position: usize,
    /// The request that waits for its call.
    waiting: Option<Request>,
    /// The newest request: its id and line.
    last: Option<(String, Option<String>)>,
    stopped: Option<Stop>,
    /// Of a stop where script and records part.
    parted: Option<Parted>,
    /// The finished calls this run got their results for although their arguments changed, not
    /// yet in the log.
    kept: Vec<CallKept>,
}

/// Where a script and the finished calls part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parted {
    /// The finished call; going back to it goes on.
    pub call: String,
    /// Only its arguments differ, so that its result could be kept.
    pub arguments: bool,
}

/// The record of a call as the script's replay sees it (`docs/model.md`); none for a step of
/// the engine. A pure function of the history, git and the build folder `build`: `files` names
/// what changed between two commits; a design's note and the data of a session are compared with
/// their SHA-256.
pub fn project(call: &PastCall, files: &Files<'_>, build: &BuildPaths) -> Result<Option<CallRecord>, Stop> {
    if !matches!(call.op, Work::Design | Work::Author | Work::Change | Work::Check | Work::Review | Work::Run | Work::Reset) {
        return Ok(None);
    }
    let at = |reason, m: String| Stop { call: Some(call.id.clone()), line: call.line.clone(), ..stop(reason, m) };
    let broken = |m: String| at(StopReason::Environment, m);
    let args = call.args.get(SCRIPT).and_then(Value::as_object).cloned().unwrap_or_default();
    let state = match (call.verdict, &call.result, &call.after) {
        (Some(verdict), Some(result), Some(after)) => {
            let reason = result.reason.clone();
            let data = || brief_sources::data_of(build, result).map_err(|e| at(StopReason::ChangedFile, format!("the data of {}: {e}", call.id)));
            let (summary, fields) = match &result.detail {
                ResultDetail::Design(d) => {
                    let note = result.artifact("note").and_then(|a| Some((a.path.as_deref()?, a.sha256.as_deref()?)));
                    let note = note
                        .map(|(path, sha)| brief_sources::note_text(build, path, sha))
                        .transpose()
                        .map_err(|e| at(StopReason::ChangedFile, format!("the design note of {}: {e}", call.id)))?;
                    (d.summary.clone(), json!({"note": note.map(|n| n.text)}))
                }
                ResultDetail::Author(d) => (d.summary.clone(), json!({"data": data()?})),
                ResultDetail::Change(d) => {
                    let before = call.before.as_ref().unwrap_or(after);
                    let changed = match verdict {
                        Verdict::Ok => files(before.only_commit(), after.only_commit()).map_err(broken)?,
                        _ => vec![],
                    };
                    let fields = json!({"commit": after.only_commit(), "files": changed, "unchanged": before == after, "data": data()?});
                    (d.summary.clone(), fields)
                }
                ResultDetail::Check(_) => {
                    // A selected entry that gave no answer decided nothing and is no failure.
                    let decided = deciding(result, &call.gates);
                    let failures: Vec<Value> = decided.iter().map(|g| json!({"gate": g.gate, "index": g.index, "result": g.result})).collect();
                    let summary = match decided {
                        None => "the checks passed".to_string(),
                        Some(g) => format!("{} entry {} did not pass", g.gate, g.index),
                    };
                    (summary, json!({"ok": verdict == Verdict::Ok, "failures": failures}))
                }
                ResultDetail::Review(d) => (d.summary.clone(), json!({"ok": verdict == Verdict::Ok, "findings": d.findings})),
                ResultDetail::Run(d) => {
                    let text = |name: &str, read: &dyn Fn(&Path) -> std::io::Result<String>| {
                        let path = command::output_file(build, result, name)?;
                        read(&path).map(|t| (path.clone(), t)).map_err(|e| format!("{} cannot be read: {e}", path.display()))
                    };
                    let changed = |e: String| at(StopReason::ChangedFile, format!("the output of {}: {e}", call.id));
                    let (path, output) = text(RUN_STDOUT, &|p| command::head_of(p, command::OUTPUT_MAX)).map_err(changed)?;
                    let (_, errors) = text(RUN_STDERR, &|p| command::tail_of(p, command::ERRORS_MAX)).map_err(changed)?;
                    let before = call.before.as_ref().unwrap_or(after);
                    let fields = json!({
                        "ok": d.ok(), "exit": d.exit, "timed_out": d.timed_out, "output": output, "errors": errors,
                        "path": path.to_string_lossy(), "commit": after.only_commit(),
                        "files": files(before.only_commit(), after.only_commit()).map_err(broken)?,
                    });
                    (format!("the command {}", d.ended()), fields)
                }
                ResultDetail::Reset(d) => (format!("head is {}", d.to.only_commit()), json!({})),
                _ => return Err(broken(format!("call {}: its result is not that of its op", call.id))),
            };
            let Value::Object(fields) = fields else { unreachable!("the fields are an object") };
            let failed = verdict == Verdict::Failed;
            CallState::Finished(Outcome {
                verdict: if failed { FAILED.to_string() } else { verdict.to_string() },
                summary: if failed { reason.unwrap_or(summary) } else { summary },
                fields: if failed { Map::new() } else { fields },
                files: vec![],
                head: after.clone(),
            })
        }
        (None, ..) => CallState::Open,
        _ => return Err(broken(format!("call {}: it is finished and has no result", call.id))),
    };
    Ok(Some(CallRecord {
        call: call.id.clone(),
        op: call.op.as_str().to_string(),
        args_sha256: args_sha256(&args),
        args,
        line: call.line.clone(),
        state,
        kept: !call.kept.is_empty(),
        accepted: vec![],
    }))
}

fn stop(reason: StopReason, message: impl Into<String>) -> Stop {
    Stop { reason, call: None, line: None, message: message.into() }
}

/// What `script.stopped` names as the reason; none for an interrupted run, which is no stop
/// of the script.
pub fn cause(reason: StopReason) -> Option<StopCause> {
    Some(match reason {
        StopReason::ScriptError => StopCause::ScriptError,
        StopReason::ReplayMismatch => StopCause::ReplayMismatch,
        StopReason::Refused => StopCause::Refused,
        StopReason::Environment => StopCause::Environment,
        StopReason::Limit => StopCause::Calls,
        StopReason::ChangedFile => StopCause::ChangedFile,
        StopReason::Interrupted => return None,
    })
}

impl<'a> ScriptChooser<'a> {
    pub fn new(script: Script<'a>) -> ScriptChooser<'a> {
        ScriptChooser { script, state: RefCell::default() }
    }

    /// Whether the next answer needs the script and it does not run yet.
    pub fn needs_start(&self, history: &History) -> bool {
        self.state.borrow().session.is_none() && without_script(history).is_none()
    }

    /// Starts the script and exchanges the first lines; returns what `script.started` records.
    pub fn start(&self) -> Result<ScriptStarted, Stop> {
        let s = &self.script;
        let broken = |m: String| stop(StopReason::Environment, m);
        let python = match &s.python {
            Some(p) => p.clone(),
            None => Python::find(s.path.as_deref()).map_err(broken)?,
        };
        let mut session = Session::spawn(&python, &s.runner, &s.lane, &s.prints).map_err(broken)?;
        // The head the lane starts with is the build's before its first call, in every run.
        let init = Init { goal: s.goal.clone(), args: s.args.clone(), base: s.base.clone(), head: s.base.clone(), review_first: s.review_first };
        session.greet(&init, s.timeout, s.stop)?;
        *self.state.borrow_mut() = State { session: Some(session), ..State::default() };
        Ok(ScriptStarted { api: API, sha256: s.sha256.clone(), python: python.version })
    }

    /// The process of the script's interpreter, while there is one.
    pub fn pid(&self) -> Option<u32> {
        self.state.borrow().session.as_ref().map(Session::pid)
    }

    /// The parts of the stop behind the last [`Next::Stop`].
    pub fn stopped(&self) -> Option<Stop> {
        self.state.borrow().stopped.clone()
    }

    /// The newest request of the script: its call and line.
    pub fn asked(&self) -> Option<(String, Option<String>)> {
        self.state.borrow().last.clone()
    }

    /// Where the last stop found script and records apart, if it was one of those.
    pub fn parted(&self) -> Option<Parted> {
        self.state.borrow().parted.clone()
    }

    /// The results kept since the last call of this, for the log.
    pub fn take_kept(&self) -> Vec<CallKept> {
        std::mem::take(&mut self.state.borrow_mut().kept)
    }

    fn ask(&self, state: &mut State, history: &History) -> Result<Next, Stop> {
        for c in history.finished.iter().filter(|c| c.op != Work::Setup).skip(state.records.len()) {
            // What another version of the script was let through with is of no matter.
            let same = |k: &&CallKept| k.script == self.script.sha256 && k.file == self.lane_file();
            let accepted = c.kept.iter().filter(same).map(|k| k.args_sha256.clone()).collect();
            let record = project(c, &*self.script.files, &self.script.build)?;
            state.records.extend(record.map(|r| CallRecord { accepted, ..r }));
        }
        let mut records = state.records.clone();
        if let Some(c) = &history.unfinished {
            records.extend(project(c, &*self.script.files, &self.script.build)?);
        }
        let session = state.session.as_mut().expect("the script runs");
        loop {
            let request = match state.waiting.take() {
                Some(r) => r,
                None => match session.next(self.script.timeout, self.script.stop)? {
                    Message::Request(r) => r,
                    Message::Last(mut m) => {
                        // A finished call that was not asked for has its line in its record.
                        let recorded = |s: Stop| {
                            let line = s.call.as_ref().and_then(|c| records.iter().find(|r| r.call == *c)?.line.clone());
                            Stop { line: s.line.or(line), ..s }
                        };
                        let ended = scripthost::last_message(&mut m, &records, state.position).map_err(recorded);
                        if let Err(Stop { reason: StopReason::ReplayMismatch, call: Some(call), .. }) = &ended {
                            state.parted = Some(Parted { call: call.clone(), arguments: false });
                        }
                        return match ended? {
                            RunEnd::Ended { summary, .. } => {
                                let request = Request { call: "fail".into(), op: "fail".into(), args: reason(&summary), line: last_line(&m) };
                                Ok(ending(&request, history))
                            }
                            RunEnd::Stopped(s) => Err(s),
                        };
                    }
                },
            };
            state.last = Some((request.call.clone(), request.line.clone()));
            refused(&request)?;
            if state.position >= self.script.calls_max && !matches!(request.op.as_str(), "finish" | "done" | "fail") {
                return Err(scripthost::too_many(self.script.calls_max));
            }
            match replay::decide(&records, state.position, &request, history.waives) {
                Decision::Mismatch(m) => {
                    let arguments = matches!(m, Mismatch::ChangedArguments { .. });
                    state.parted = Some(Parted { call: m.call().to_string(), arguments });
                    return Err(stop(StopReason::ReplayMismatch, m.to_string()));
                }
                answer @ (Decision::Answer | Decision::AnswerKept) => {
                    let new = args_sha256(&request.args);
                    if answer == Decision::AnswerKept && !records[state.position].accepted.contains(&new) {
                        let step = history.finished.iter().find(|c| c.id == request.call).and_then(|c| c.tries.last()).map_or(0, |t| t.n);
                        let script = self.script.sha256.clone();
                        state.kept.push(CallKept { call: request.call.clone(), step, args_sha256: new, script, file: self.lane_file() });
                    }
                    let outcome = records[state.position].outcome().expect("an answered call is finished");
                    session.send(&scripthost::reply(&request.call, outcome, outcome.fields.clone()));
                    state.position += 1;
                }
                Decision::Rerun | Decision::DropOpen | Decision::Run => {
                    let next = self.perform(&request, history);
                    state.waiting = Some(request);
                    return next;
                }
            }
        }
    }

    /// What the engine makes of `request`, or what the history says without the script.
    pub fn answer(&self, request: &Request, history: &History) -> Next {
        let answer = without_script(history).map_or_else(|| self.perform(request, history), Ok);
        answer.unwrap_or_else(|s| Next::Stop(s.message))
    }

    /// The name of the lane file in its folder.
    fn lane_file(&self) -> String {
        self.script.lane.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// The folder of the lane, whose files a call may be given.
    fn lane_dir(&self) -> &Path {
        self.script.lane.parent().unwrap_or(Path::new(""))
    }

    /// The engine's call for a request, or its ending.
    fn perform(&self, request: &Request, history: &History) -> Result<Next, Stop> {
        if matches!(request.op.as_str(), "design" | "author" | "change" | "review") {
            let wrong = |m: String| stop(StopReason::ScriptError, format!("{}: {m}", request.op));
            if let Some(m) = request.args.get("schema").and_then(schema::problem) {
                return Err(wrong(m));
            }
            if let Some(by) = request.args.get("by").filter(|by| !by.as_str().is_some_and(|c| CLASS_NAMES.contains(&c))) {
                return Err(wrong(format!("by names a class of the profile ({}), not {by}", CLASS_NAMES.join(", "))));
            }
            // Read again for the brief of the call; here nothing is opened for a mistake.
            brief_sources::given(&request.args, history, &self.script.build, self.lane_dir(), "", &*self.script.files)
                .map_err(|u| stop(reason_of(u.cause), u.message))?;
        }
        let class = |ordinary: &str| Some(request.args.get("by").and_then(Value::as_str).unwrap_or(ordinary).to_string());
        let (op, args) = match request.op.as_str() {
            "design" => (Work::Design, CallArgs { role: Some("design".into()), class: Some(AUTHOR.into()), ..CallArgs::default() }),
            "author" => (Work::Author, CallArgs { role: Some("author".into()), class: class(AUTHOR), ..CallArgs::default() }),
            "change" => {
                let repair_of = request.args.get("repair").map(|r| repaired(r, request, history)).transpose()?;
                (Work::Change, CallArgs { role: Some("implement".into()), class: class(WORKER), repair_of, ..CallArgs::default() })
            }
            "check" => (Work::Check, CallArgs { gates: vec!["tests".into()], ..CallArgs::default() }),
            "run" => {
                RunArgs::of(&request.args).map_err(|m| stop(StopReason::ScriptError, format!("run: {m}")))?;
                (Work::Run, CallArgs::default())
            }
            "reset" => {
                ResetArgs::of(&request.args).map_err(|m| stop(StopReason::ScriptError, format!("reset: {m}")))?;
                (Work::Reset, CallArgs::default())
            }
            "review" if history.head.as_ref() == Some(&self.script.base) => {
                return Err(stop(StopReason::Refused, "review needs a change, and head is still the base commit"));
            }
            "review" => {
                let reviewers = self.script.reviewers.clone();
                (Work::Review, CallArgs { role: Some("review".into()), class: Some(REVIEWER.into()), reviewers, ..CallArgs::default() })
            }
            _ => {
                let size = request.args.get("report").map_or(0, |r| r.to_string().len());
                if size > REPORT_MAX {
                    let why = format!("the report has {size} bytes as JSON, more than the limit of {REPORT_MAX}");
                    return Err(stop(StopReason::ScriptError, why));
                }
                return Ok(ending(request, history));
            }
        };
        let mut call = Call::new(label_of(&request.call), op, &args);
        call.args.insert(SCRIPT.into(), Value::Object(request.args.clone()));
        call.line = request.line.clone();
        Ok(Next::Call(call))
    }
}

impl Chooser for ScriptChooser<'_> {
    fn next(&self, history: &History) -> Next {
        if let Some(next) = without_script(history) {
            return next;
        }
        let started = if self.needs_start(history) { self.start().map(|_| ()) } else { Ok(()) };
        let state = &mut *self.state.borrow_mut();
        started.and_then(|()| self.ask(state, history)).unwrap_or_else(|s| {
            // The line of the newest request is no line of another call.
            let s = match (s.call.is_none(), state.last.clone()) {
                (true, Some((call, line))) => Stop { call: Some(call), line: s.line.or(line), ..s },
                _ => s,
            };
            let message = s.message.clone();
            state.stopped = Some(s);
            Next::Stop(message)
        })
    }
}

/// What the history says without the script: a limit that stands, the setup, its failure, and
/// a question that has no answer yet.
fn without_script(history: &History) -> Option<Next> {
    if let Some(hit) = &history.limit {
        return Some(Next::End(rules::at_limit(hit)));
    }
    let Some(setup) = history.finished.iter().find(|c| c.op == Work::Setup) else {
        return Some(Next::Call(Call::new(SETUP, Work::Setup, &CallArgs::default())));
    };
    if setup.verdict != Some(Verdict::Ok) {
        return Some(end(BuildOutcome::Fail, origin_of(setup), None, None));
    }
    let asks = history.unfinished.as_ref()?;
    let newest = asks.tries.last()?;
    match &newest.closed {
        Some(Closed::Result { verdict: Verdict::Blocked, question, .. }) if newest.reopened.iter().all(|r| r.after.is_none()) => {
            let origin = Origin { verdict: Some(Verdict::Blocked), ..origin_of(asks) };
            Some(end(BuildOutcome::Blocked, origin, question.clone(), None))
        }
        _ => None,
    }
}

/// The newest try of a call as the origin of an ending.
fn origin_of(call: &PastCall) -> Origin {
    let reason = call.result.as_ref().and_then(|r| r.reason.clone());
    Origin { block: call.label.clone(), attempt: call.tries.last().map(|t| t.attempt), verdict: call.verdict, reason }
}

/// The reason of a stop that `script.stopped` names as `cause`.
fn reason_of(cause: StopCause) -> StopReason {
    match cause {
        StopCause::ScriptError => StopReason::ScriptError,
        StopCause::Refused => StopReason::Refused,
        StopCause::ChangedFile => StopReason::ChangedFile,
        _ => StopReason::Environment,
    }
}

fn end(outcome: BuildOutcome, origin: Origin, question: Option<String>, asked: Option<Asked>) -> Next {
    Next::End(Ending { label: RECORD.into(), outcome, origin, question, limit: None, review_policy: ReviewPolicy::Required, asked })
}

/// The ending `finish`, `done` and `fail` ask for. It comes from the newest finished call; the reason
/// of a `fail` is that of a failed call when the script passes it on, else its own.
fn ending(request: &Request, history: &History) -> Next {
    let mut args = Map::from_iter([("call".to_string(), json!(request.call)), ("op".to_string(), json!(request.op))]);
    args.insert(SCRIPT.into(), Value::Object(request.args.clone()));
    let asked = Some(Asked { args, line: request.line.clone() });
    let mut origin = history.finished.last().map(origin_of).unwrap_or(Origin { block: RECORD.into(), attempt: None, verdict: None, reason: None });
    match request.op.as_str() {
        "finish" => {
            let mut next = end(BuildOutcome::Pass, origin, None, asked);
            if let (Next::End(e), Some(Value::Bool(false))) = (&mut next, request.args.get("review")) {
                e.review_policy = ReviewPolicy::None;
            }
            return next;
        }
        "done" => return end(BuildOutcome::Done, origin, None, asked),
        _ => {}
    }
    let why = request.args.get("reason").and_then(Value::as_str).unwrap_or("");
    if origin.verdict != Some(Verdict::Failed) || origin.reason.as_deref() != Some(why) {
        origin.reason = Some(event_text(why).to_string());
    }
    end(BuildOutcome::Fail, origin, None, asked)
}

fn reason(text: &str) -> Map<String, Value> {
    Map::from_iter([("reason".to_string(), json!(text))])
}

/// Where the script's last message says it ended.
fn last_line(message: &Map<String, Value>) -> Option<String> {
    let file = message.get("file")?.as_str()?;
    Some(message.get("line").and_then(Value::as_u64).map_or(file.to_string(), |l| format!("{file}:{l}")))
}

/// The label of a call id: without the `#n` of a later use, which no label holds.
fn label_of(call: &str) -> &str {
    call.split('#').next().unwrap_or(call)
}

/// Refuses what a build cannot run: a call or argument that does not exist, which the helper
/// does not send, and the labels of the engine's own steps.
fn refused(request: &Request) -> Result<(), Stop> {
    let refuse = |m: String| Err(stop(StopReason::Refused, m));
    let Some((_, known)) = BUILT.iter().find(|(op, _)| *op == request.op) else {
        return refuse(format!("unknown call lane.{}", request.op));
    };
    if let Some(arg) = request.args.keys().find(|a| !known.contains(&a.as_str())) {
        return refuse(format!("lane.{} has no argument {arg}", request.op));
    }
    match label_of(&request.call) {
        label @ (SETUP | FINAL_CHECK | RECORD) => refuse(format!("{label} is a step of the engine; a call needs another label")),
        _ => Ok(()),
    }
}

/// The step the `repair` of `request` names: the newest try of a finished check, review or
/// command. A check or review must have rejected, since the brief says that it did; a command
/// may have ended in any way. Of a check that ran nothing it is the step with the gate record.
fn repaired(repair: &Value, request: &Request, history: &History) -> Result<RepairOf, Stop> {
    let wrong = |m: String| Err(stop(StopReason::ScriptError, m));
    let id = repair.get("result").and_then(Value::as_str).unwrap_or("");
    let call = history.finished.iter().find(|c| c.id == id && matches!(c.op, Work::Check | Work::Review | Work::Run));
    let Some((c, newest)) = call.and_then(|c| Some((c, c.tries.last()?))) else {
        return wrong(format!("repair takes the result of a finished check, review or run of this build, not {id:?}"));
    };
    let itself = RepairOf { block: c.label.clone(), attempt: newest.attempt, op: c.op };
    // A log from before this rule may have this very step unfinished; it runs again as it was.
    if c.op == Work::Run || opened_with(repair, request, history) {
        return Ok(itself);
    }
    if c.verdict != Some(Verdict::Rejected) {
        let how = match (c.verdict, c.op) {
            (Some(Verdict::Ok), Work::Check) => "passed",
            (Some(Verdict::Ok), _) => "accepted the change",
            _ => "gave no verdict",
        };
        return wrong(format!(
            "change {}: repair names the {} {id}, which {how}; repair takes a result that rejected: write \"if not v.ok: lane.change(repair=v)\", or leave repair out",
            request.call,
            c.op.as_str()
        ));
    }
    Ok(match c.result.as_ref().map(|r| &r.detail) {
        Some(ResultDetail::Check(CheckDetail { evidence: Some(e), .. })) => RepairOf { block: e.block.clone(), attempt: e.attempt, op: c.op },
        _ => itself,
    })
}

/// Whether `request` is the unfinished call of the log, opened with the same `repair`.
fn opened_with(repair: &Value, request: &Request, history: &History) -> bool {
    let opened = history.unfinished.as_ref().filter(|c| c.id == request.call && c.op == Work::Change);
    opened.and_then(|c| c.args.get(SCRIPT)?.get("repair")) == Some(repair)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        ChangeDetail, CheckEvidence, Evidence, Finding, GateEntry, GateReason, GateResult, ResultBy, ReviewDetail, SetupDetail, Severity, StepResult,
    };
    use crate::history::{Try, call_id};
    use crate::script::{HelperDir, RUNNER};
    use crate::testutil::TempDir;
    use crate::work::BlockType;

    fn at(commit: &str) -> Snapshot {
        Snapshot::of_only_repo(commit)
    }

    fn files(a: &str, b: &str) -> Result<Vec<String>, String> {
        Ok(vec![format!("{a}-to-{b}.txt")])
    }

    /// The `n`-th step as a call that finished with `detail`, from the head `before` to `after`.
    fn finished(n: u32, label: &str, use_n: u32, verdict: Verdict, detail: ResultDetail, (before, after): (&str, &str)) -> PastCall {
        let (op, kind) = match &detail {
            ResultDetail::Setup(_) => (Work::Setup, BlockType::Op),
            ResultDetail::Change(_) => (Work::Change, BlockType::Change),
            ResultDetail::Check(_) => (Work::Check, BlockType::Check),
            _ => (Work::Review, BlockType::Review),
        };
        let reason = (verdict == Verdict::Failed).then(|| "it gave up".to_string());
        let closed = Some(Closed::Result { verdict, reason: reason.clone(), question: None });
        PastCall {
            id: call_id(label, use_n),
            label: label.into(),
            use_n,
            op,
            args: Map::from_iter([(SCRIPT.to_string(), json!({})), ("role".to_string(), json!("implement"))]),
            args_sha256: "of the whole file".into(),
            verdict: Some(verdict),
            files: vec![],
            before: Some(at(before)),
            after: Some(at(after)),
            tries: vec![Try { n, attempt: use_n, args_sha256: String::new(), dir: String::new(), closed, reopened: vec![] }],
            line: Some("lane.py:2".into()),
            gates: vec![],
            kept: vec![],
            result: Some(StepResult {
                block: label.into(),
                kind,
                attempt: use_n,
                verdict,
                by: ResultBy::Driver,
                reason,
                artifacts: vec![],
                files: vec![],
                detail,
            }),
        }
    }

    fn change() -> ResultDetail {
        ResultDetail::Change(ChangeDetail { summary: "changed it".into(), question: None, result: "r".into() })
    }

    fn check() -> ResultDetail {
        ResultDetail::Check(CheckDetail { gate: None, evidence: None })
    }

    fn review(findings: Vec<Finding>) -> ResultDetail {
        ResultDetail::Review(ReviewDetail { summary: "read it".into(), findings, result: "r".into() })
    }

    fn setup() -> PastCall {
        let detail = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        finished(1, SETUP, 1, Verdict::Ok, ResultDetail::Setup(detail), ("c0", "c0"))
    }

    fn entry(index: u32, result: GateResult) -> GateEntry {
        GateEntry {
            gate: "tests".into(),
            index,
            repo: MAIN_REPO.into(),
            argv: vec!["t".into()],
            result,
            exit: Some(1),
            signal: None,
            reason: Some(GateReason::Exit),
            duration_ms: 7,
            out: "o".into(),
            evidence: Evidence::Full,
            digest: None,
            selected: None,
        }
    }

    fn finding() -> Finding {
        Finding { severity: Severity::Blocking, text: "no".into(), location: Some("a:1".into()), reviewer: None }
    }

    fn nowhere() -> BuildPaths {
        BuildPaths { dir: PathBuf::new() }
    }

    fn outcome(call: &PastCall) -> Outcome {
        project(call, &files, &nowhere()).unwrap().unwrap().outcome().unwrap().clone()
    }

    /// Every field of a record comes from where `docs/model.md` says.
    #[test]
    fn a_record_is_made_from_the_call_in_the_history() {
        let mut c = finished(2, "core/fix", 2, Verdict::Ok, change(), ("c0", "c1"));
        c.args.insert(SCRIPT.into(), json!({"repair": {"result": "verify"}}));
        let r = project(&c, &files, &nowhere()).unwrap().unwrap();
        assert_eq!((r.call.as_str(), r.op.as_str(), r.line.as_deref(), r.kept), ("core/fix#2", "change", Some("lane.py:2"), false));
        assert_eq!(Value::Object(r.args.clone()), json!({"repair": {"result": "verify"}}), "what the script sent, nothing of the engine");
        assert_eq!(r.args_sha256, args_sha256(&r.args));
        let o = outcome(&c);
        assert_eq!((o.verdict.as_str(), o.summary.as_str(), o.head), ("ok", "changed it", at("c1")));
        assert_eq!(Value::Object(o.fields), json!({"commit": "c1", "files": ["c0-to-c1.txt"], "unchanged": false, "data": null}));
        assert_eq!(outcome(&finished(2, "a", 1, Verdict::Ok, change(), ("c1", "c1"))).fields["unchanged"], true);

        let mut c = finished(3, "verify", 1, Verdict::Rejected, check(), ("c1", "c1"));
        c.gates = vec![entry(0, GateResult::Pass), entry(1, GateResult::Fail)];
        let o = outcome(&c);
        assert_eq!((o.verdict.as_str(), o.summary.as_str()), ("rejected", "tests entry 1 did not pass"));
        assert_eq!(Value::Object(o.fields), json!({"ok": false, "failures": [{"gate": "tests", "index": 1, "result": "fail"}]}));
        // An accepted check has no failures, whatever its selected entries said.
        for result in [GateResult::NoAnswer, GateResult::Error] {
            let mut c = finished(3, "verify", 1, Verdict::Ok, check(), ("c1", "c1"));
            c.gates = vec![GateEntry { evidence: Evidence::Selected, ..entry(0, result) }, entry(1, GateResult::Pass)];
            let o = outcome(&c);
            assert_eq!((o.summary.as_str(), Value::Object(o.fields)), ("the checks passed", json!({"ok": true, "failures": []})));
            (c.verdict, c.gates[1].result) = (Some(Verdict::Rejected), GateResult::Fail);
            c.result.as_mut().unwrap().verdict = Verdict::Rejected;
            let o = outcome(&c);
            assert_eq!(o.summary, "tests entry 1 did not pass", "the entry that decided");
            assert_eq!(o.fields["failures"], json!([{"gate": "tests", "index": 1, "result": "fail"}]));
        }
        let o = outcome(&finished(3, "verify", 1, Verdict::Ok, check(), ("c1", "c1")));
        assert_eq!((o.summary.as_str(), Value::Object(o.fields)), ("the checks passed", json!({"ok": true, "failures": []})));

        let o = outcome(&finished(4, "review", 1, Verdict::Rejected, review(vec![finding()]), ("c1", "c1")));
        assert_eq!(o.summary, "read it");
        assert_eq!(Value::Object(o.fields), json!({"ok": false, "findings": [{"severity": "blocking", "text": "no", "where": "a:1"}]}));
    }

    #[test]
    fn a_failed_call_has_its_reason_and_an_unfinished_one_no_outcome() {
        let o = outcome(&finished(2, "fix", 1, Verdict::Failed, change(), ("c0", "c0")));
        assert_eq!((o.verdict.as_str(), o.summary.as_str(), o.fields.len()), (FAILED, "it gave up", 0));
        let mut open = finished(2, "fix", 1, Verdict::Ok, change(), ("c0", "c1"));
        open.verdict = None;
        assert_eq!(project(&open, &files, &nowhere()).unwrap().unwrap().state, CallState::Open);
        assert_eq!(project(&setup(), &files, &nowhere()), Ok(None), "a step of the engine is no record");
        let broken = finished(2, "fix", 1, Verdict::Ok, change(), ("c0", "c1"));
        let s = project(&broken, &|_, _| Err("no git".into()), &nowhere()).unwrap_err();
        assert_eq!((s.reason, s.call.as_deref(), s.message.as_str()), (StopReason::Environment, Some("fix"), "no git"));
    }

    #[test]
    fn a_reset_takes_a_snapshot_or_a_commit_id_and_gives_the_head() {
        let of = |to: Value| ResetArgs::of(json!({"to": to}).as_object().unwrap());
        for good in [json!("c1"), json!({MAIN_REPO: "c1"})] {
            assert_eq!(of(good).unwrap().to, at("c1"));
        }
        for bad in [json!(null), json!(""), json!(1), json!([]), json!({}), json!({"other": "c1"}), json!({MAIN_REPO: 1}), json!({MAIN_REPO: "c1", "b": "c"})] {
            assert!(of(bad.clone()).unwrap_err().contains("to must be a snapshot"), "{bad}");
        }
        assert!(ResetArgs::of(&Map::new()).is_err());
        let mut c = finished(2, "reset", 1, Verdict::Ok, ResultDetail::Reset(crate::event::ResetDetail { to: at("c0") }), ("c1", "c0"));
        c.op = Work::Reset;
        let o = outcome(&c);
        assert_eq!((o.verdict.as_str(), o.summary.as_str(), o.head, o.fields.len()), ("ok", "head is c0", at("c0"), 0));
    }

    /// A design's result has the text of its note, as it was when the step closed.
    #[test]
    fn a_design_has_its_note_and_a_changed_note_stops() {
        let tmp = TempDir::new("design-note");
        let build = BuildPaths { dir: tmp.path().to_path_buf() };
        std::fs::write(build.resolve("n.md"), "the note\n").unwrap();
        let detail = ResultDetail::Design(crate::event::DesignDetail { summary: "planned".into(), question: None, result: "r".into() });
        let mut c = finished(2, "design", 1, Verdict::Ok, detail, ("c0", "c0"));
        c.op = Work::Design;
        c.result.as_mut().unwrap().artifacts = vec![crate::event::Artifact::file("note", "n.md", b"the note\n")];
        let o = project(&c, &files, &build).unwrap().unwrap().outcome().unwrap().clone();
        assert_eq!((o.summary.as_str(), Value::Object(o.fields)), ("planned", json!({"note": "the note\n"})));
        std::fs::write(build.resolve("n.md"), "another\n").unwrap();
        let s = project(&c, &files, &build).unwrap_err();
        assert_eq!((s.reason, s.call.as_deref()), (StopReason::ChangedFile, Some("design")));
        assert!(s.message.contains("does not match its recorded sha256"), "{}", s.message);
    }

    const LANE: &str = "\
import json
def main(lane):
    seen = []
    def note(r):
        seen.append([{k: str(v) for k, v in vars(r).items()}, str(lane.head)])
        return r
    note(lane.change('fix'))
    v = note(lane.check())
    note(lane.change('fix', repair=v))
    note(lane.check())
    note(lane.review())
    lane.fail(json.dumps(seen))
";

    fn chooser(dir: &HelperDir, tmp: &TempDir) -> ScriptChooser<'static> {
        let mut s = Script::new(dir.path(RUNNER), tmp.path().join("lane.py"), "goal", at("c0"), Box::new(files));
        s.path = std::env::var_os("PATH");
        ScriptChooser::new(s)
    }

    /// A named request is answered as one of the script, without a script or a Python: the lane
    /// of this chooser does not exist.
    #[test]
    fn a_request_is_answered_without_the_script() {
        let c = ScriptChooser::new(Script::new("no-runner".into(), "no-lane.py".into(), "goal", at("c0"), Box::new(files)));
        let request = |call: &str, op: &str, args: Value| {
            let Value::Object(args) = args else { panic!("{args}") };
            Request { call: call.into(), op: op.into(), args, line: Some("lane.py:2".into()) }
        };
        let implement = request("implement#2", "change", json!({"prompt": "again"}));
        let Next::Call(first) = c.answer(&implement, &History::default()) else { panic!("no setup") };
        assert_eq!((first.label.as_str(), first.op), (SETUP, Work::Setup), "before anything that is asked for");

        let mut history = History { finished: vec![setup()], head: Some(at("c0")), ..History::default() };
        let Next::Call(call) = c.answer(&implement, &history) else { panic!("no call") };
        assert_eq!((call.label.as_str(), call.op, call.line.as_deref()), ("implement", Work::Change, Some("lane.py:2")));
        assert_eq!(Value::Object(call.args), json!({"role": "implement", "class": "worker", "script": {"prompt": "again"}}));
        let review = request("review", "review", json!({}));
        assert_eq!(c.answer(&review, &history), Next::Stop("review needs a change, and head is still the base commit".into()));

        history.finished.push(finished(2, "implement", 1, Verdict::Ok, change(), ("c0", "c1")));
        history.head = Some(at("c1"));
        assert!(matches!(c.answer(&review, &history), Next::Call(call) if call.op == Work::Review));
        let Next::End(end) = c.answer(&request("finish", "finish", json!({"review": false})), &history) else { panic!("no ending") };
        assert_eq!((end.outcome, end.origin.block.as_str(), end.review_policy), (BuildOutcome::Pass, "implement", ReviewPolicy::None));
        assert_eq!(end.asked.unwrap().args[SCRIPT], json!({"review": false}));

        // A limit that stands comes before the request.
        history.limit = Some(crate::event::LimitHit::new(crate::event::LimitKind::Time, "implement", Some(1), 90));
        assert!(matches!(c.answer(&review, &history), Next::End(Ending { outcome: BuildOutcome::Limit, asked: None, .. })));
        assert!(!c.needs_start(&history) && c.asked().is_none(), "nothing ran");
    }

    /// A check or review is repaired only when it rejected; the step of a log from before that
    /// rule goes on.
    #[test]
    fn a_repair_names_what_rejected() {
        let c = ScriptChooser::new(Script::new("no-runner".into(), "no-lane.py".into(), "goal", at("c0"), Box::new(files)));
        let asked = |history: &History, of: &str| {
            let args = json!({"repair": {"result": of}}).as_object().unwrap().clone();
            c.answer(&Request { call: "fix".into(), op: "change".into(), args, line: None }, history)
        };
        let names = |next: Next| match next {
            Next::Call(call) => call.args["repair_of"].clone(),
            other => panic!("{other:?}"),
        };
        let evidence = CheckEvidence { block: "unit".into(), attempt: 3, snapshot: at("c1") };
        let repeated = || ResultDetail::Check(CheckDetail { gate: None, evidence: Some(evidence.clone()) });
        let on = ("c1", "c1");
        let mut history = History {
            finished: vec![
                setup(),
                finished(2, "one", 1, Verdict::Ok, change(), ("c0", "c1")),
                finished(3, "passed", 1, Verdict::Ok, check(), on),
                finished(4, "repeated", 1, Verdict::Ok, repeated(), on),
                finished(5, "accepted", 1, Verdict::Ok, review(vec![]), on),
                finished(6, "failed", 1, Verdict::Failed, review(vec![]), on),
                finished(7, "rejects", 1, Verdict::Rejected, check(), on),
                finished(8, "objects", 1, Verdict::Rejected, review(vec![finding()]), on),
                finished(9, "again", 1, Verdict::Rejected, repeated(), on),
            ],
            head: Some(at("c1")),
            ..History::default()
        };
        let refused = [
            ("passed", "check passed, which passed"),
            ("repeated", "check repeated, which passed"),
            ("accepted", "review accepted, which accepted"),
            ("failed", "review failed, which gave no verdict"),
        ];
        for (of, says) in refused {
            let Next::Stop(why) = asked(&history, of) else { panic!("{of} is refused") };
            assert!(why.starts_with(&format!("change fix: repair names the {says}")) && why.contains("if not v.ok: lane.change(repair=v)"), "{why}");
        }
        assert_eq!(names(asked(&history, "rejects")), json!({"block": "rejects", "attempt": 1, "op": "check"}));
        assert_eq!(names(asked(&history, "objects")), json!({"block": "objects", "attempt": 1, "op": "review"}));
        assert_eq!(names(asked(&history, "again")), json!({"block": "unit", "attempt": 3, "op": "check"}), "the step with the gate record");

        let mut open = finished(10, "fix", 1, Verdict::Ok, change(), on);
        open.verdict = None;
        open.args.insert(SCRIPT.into(), json!({"repair": {"result": "passed"}}));
        history.unfinished = Some(open);
        assert_eq!(names(asked(&history, "passed")), json!({"block": "passed", "attempt": 1, "op": "check"}), "opened before the rule");
        assert!(matches!(asked(&history, "accepted"), Next::Stop(_)), "opened with another repair");
    }

    /// The script sees the same of every call whether it asked for it just now or runs again
    /// from the top, wherever the build was stopped.
    #[test]
    fn a_first_answer_and_its_replay_are_the_same() {
        let (dir, tmp) = (HelperDir::write().unwrap(), TempDir::new("project"));
        std::fs::write(tmp.path().join("lane.py"), LANE).unwrap();
        let mut rejected = finished(3, "verify", 1, Verdict::Rejected, check(), ("c1", "c1"));
        rejected.gates = vec![entry(0, GateResult::Fail)];
        let mut calls = vec![
            finished(2, "fix", 1, Verdict::Ok, change(), ("c0", "c1")),
            rejected,
            finished(4, "fix", 2, Verdict::Ok, change(), ("c1", "c2")),
            finished(5, "verify", 2, Verdict::Ok, check(), ("c2", "c2")),
            finished(6, "review", 1, Verdict::Rejected, review(vec![finding()]), ("c2", "c2")),
        ];

        let through = chooser(&dir, &tmp);
        let mut history = History { finished: vec![setup()], head: Some(at("c0")), ..History::default() };
        for c in &mut calls {
            let Next::Call(asked) = through.next(&history) else { panic!("{} is asked for", c.id) };
            assert_eq!((asked.label.as_str(), asked.op), (c.label.as_str(), c.op));
            let again = chooser(&dir, &tmp).next(&history);
            assert_eq!(again, Next::Call(asked.clone()), "the replay up to {}", c.id);
            assert_eq!(through.next(&history), again, "the request stays the answer until its call is finished");
            c.args = asked.args;
            history.head = c.after.clone();
            history.finished.push(c.clone());
        }
        let end = through.next(&history);
        assert_eq!(chooser(&dir, &tmp).next(&history), end);
        let Next::End(Ending { outcome: BuildOutcome::Fail, asked: Some(asked), .. }) = end else { panic!("{end:?}") };
        let seen = asked.args[SCRIPT]["reason"].as_str().unwrap().to_string();
        for part in ["changed it", "c0-to-c1.txt", "tests entry 0 did not pass", "read it", "a:1"] {
            assert!(seen.contains(part), "{part}: {seen}");
        }
    }
}
