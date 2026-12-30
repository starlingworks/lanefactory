//! One runtime session for a session step (contract section 7; M1.2): launch files,
//! argument list and environment as the child sees them, `session.started` and `usage`
//! events, the step timeout, the stop flag and how the step is closed. The runtime is
//! `tests/fixtures/fake-runtime.sh`, which replays the recorded stream fixtures; no test
//! starts the real runtime or uses the network.

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use lanefactory::event::*;
use lanefactory::launch::{BuildEnv, FIRST_MESSAGE, SessionSpec, build_spec};
use lanefactory::log::AppendError;
use lanefactory::reducer;
use lanefactory::runtime::RuntimeId;
use lanefactory::session::{self, BuildCtx, Closed, Ended, SessionError, SessionOptions, SessionRun};
use lanefactory::stream::{self, FinalResult};
use lanefactory::work::BlockType;

const HOOK_STOP_SESSION: &str = "11111111-0000-4000-8000-000000000001";

/// A started build at implement attempt 1, with a worktree folder and the fake runtime.
struct Bench {
    h: Harness,
    step: StepOpened,
    worktree: PathBuf,
    rec: PathBuf,
}

impl Bench {
    fn new(tag: &str) -> Self {
        let h = Harness::new(tag);
        h.create();
        h.driver_started();
        h.setup_ok();
        let worktree = h.tmp.path().join("worktree");
        let rec = h.tmp.path().join("rec");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&rec).unwrap();
        let step = session::open_call(ctx(&h), &h.call("implement"), "feedfacefeedfacefeedfacefeedface").unwrap();
        Self { h, step, worktree, rec }
    }

    fn step_ref(&self) -> StepRef {
        StepRef { block: self.step.block.clone(), attempt: self.step.attempt }
    }

    fn step_dir(&self) -> PathBuf {
        self.h.paths.resolve(&self.step.dir)
    }

    /// The spec as the driver builds it, the fake's variables standing in for the
    /// environment file.
    fn spec(&self, fake: &[(&str, &str)]) -> SessionSpec {
        let env = BuildEnv::for_tests(self.h.tmp.path(), ID, &self.worktree, fixture("fake-runtime.sh"), PathBuf::from(env!("CARGO_BIN_EXE_lanefactory")))
            .with_definition("worker", "You are a step agent.")
            .with_model("worker", "claude-haiku-5-5")
            .with_env_extra(fake.iter().copied());
        let spec = build_spec(&env, &self.step).unwrap();
        assert_eq!(spec.input.first_message, FIRST_MESSAGE);
        spec
    }

    fn run(&self, fake: &[(&str, &str)], opts: &SessionOptions, stop: &AtomicBool) -> Result<SessionRun, SessionError> {
        session::run_step(ctx(&self.h), &self.step_ref(), &self.spec(fake), opts, driver_env, stop)
    }

    /// The closing `result` of the step's `stream.jsonl`, by Claude Code's own parser.
    fn final_result(&self) -> Option<FinalResult> {
        stream::parse(&std::fs::read(self.step_dir().join("stream.jsonl")).unwrap()).result
    }

    fn events(&self) -> Vec<Event> {
        lanefactory::log::read(&self.h.paths.events()).unwrap().events
    }

    fn usage_events(&self) -> Vec<Usage> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.data {
                EventData::Usage(u) => Some(u),
                _ => None,
            })
            .collect()
    }

    fn kinds_after_open(&self) -> Vec<&'static str> {
        let ev = self.events();
        let at = ev.iter().rposition(|e| matches!(e.data, EventData::StepOpened(_))).unwrap();
        ev[at + 1..].iter().map(|e| e.data.kind()).collect()
    }

    /// Waits until `session.started` is in the log.
    fn wait_for_session(&self) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.h.fold().open.as_ref().is_none_or(|o| o.session.is_none()) {
            assert!(Instant::now() < until, "no session.started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn ctx(h: &Harness) -> BuildCtx<'_> {
    h.ctx()
}

/// The driver's environment as the session sees it: a real `PATH` (the fake runtime needs
/// `sh`, `cat`, `sleep`, `env`), a marker value for anything else, so a variable read
/// beyond `HOME`, `USER` and `PATH` would show.
fn driver_env(k: &str) -> Option<OsString> {
    if k == "PATH" { std::env::var_os("PATH") } else { Some(OsString::from(format!("driver-{k}"))) }
}

fn opts() -> SessionOptions {
    let mut o = SessionOptions::new(reducer::step_timeout_m(None), sha256_hex(b"definition"));
    o.kill_grace = Duration::from_millis(200);
    o
}

fn sha256_hex(b: &[u8]) -> String {
    lanefactory::sha256::hex(b)
}

fn path_str(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// The hook-stop fixture without its closing `result` line.
fn without_result(dir: &Path) -> PathBuf {
    let text = std::fs::read_to_string(fixture("stream/hook-stop.jsonl")).unwrap();
    let kept: String = text.lines().filter(|l| !l.contains(r#""type":"result""#)).map(|l| format!("{l}\n")).collect();
    let p = dir.join("no-result.jsonl");
    std::fs::write(&p, kept).unwrap();
    p
}

#[test]
fn success_with_result_and_hook_stop() {
    let b = Bench::new("sess-ok");
    let go = b.h.tmp.path().join("go");
    let stream = path_str(&fixture("stream/hook-stop.jsonl"));
    let (rec, go_s) = (path_str(&b.rec), path_str(&go));
    let fake = [("FAKE_STREAM", stream.as_str()), ("FAKE_WAIT_FOR", go_s.as_str()), ("FAKE_RECORD", rec.as_str())];
    let run = std::thread::scope(|s| {
        let t = s.spawn(|| b.run(&fake, &opts(), &AtomicBool::new(false)));
        // Stand in for the MCP server: accept a result while the session runs.
        b.wait_for_session();
        let r = StepResult {
            block: "implement".into(),
            kind: BlockType::Change,
            attempt: 1,
            verdict: Verdict::Ok,
            by: ResultBy::Mcp,
            reason: None,
            artifacts: vec![Artifact::at_snapshot("commit", &Snapshot::of_only_repo(C1))],
            files: vec![ResultFile::of(format!("{}/result.json", b.step.dir), b"")],
            detail: ResultDetail::Change(ChangeDetail { summary: "done".into(), question: None, result: format!("{}/result.json", b.step.dir) }),
        };
        b.h.append(|f| reducer::close_result(f, Some(&b.step.token), r));
        std::fs::write(&go, b"").unwrap();
        t.join().unwrap()
    })
    .unwrap();

    assert_eq!((run.ended, run.exit, run.signal, run.closed), (Ended::Exited, Some(0), None, Closed::Elsewhere));
    let s = &run.stream;
    assert_eq!(s.session_id.as_deref(), Some(HOOK_STOP_SESSION));
    assert_eq!((s.usage.len(), s.output_final, s.bad_lines, s.torn_tail), (2, Some(108), 0, false));
    let result = b.final_result().unwrap();
    assert_eq!(result.terminal_reason.as_deref(), Some("hook_stopped"));
    assert_eq!((result.subtype.as_deref(), result.is_error, result.stop_reason.as_deref()), (Some("success"), false, Some("tool_use")));
    assert!(result.permission_denials.is_empty());
    let t = result.totals;
    assert_eq!((t.input, t.cache_read, t.cache_write, t.output), (4, 3553, 3614, 108));
    assert_eq!(run.usage_written, 2);

    let spec = b.spec(&fake);
    let launch = spec.runtime.launch(&spec.input, driver_env);
    // The log: session.started at spawn, the result, then one usage per message id.
    assert_eq!(b.kinds_after_open(), ["session.started", "step.result", "usage", "usage"]);
    let started = b.events().into_iter().find_map(|e| match e.data {
        EventData::SessionStarted(d) => Some(d),
        _ => None,
    });
    let started = started.unwrap();
    assert_eq!(Some(started.pid), run.pid);
    assert_eq!(started.pgid, started.pid);
    assert!(started.started.starts_with("boot:"));
    assert_eq!((started.prefix_hash, started.definition), (launch.prefix_hash, sha256_hex(b"definition")));
    assert_eq!((started.runtime, started.model.as_str(), started.effort.as_deref()), (RuntimeId::ClaudeCode, "claude-haiku-5-5", Some("medium")));
    let usage: Vec<_> = b.usage_events().into_iter().map(|u| (u.session_id, u.message_id, u.input, u.cache_read, u.cache_write, u.output)).collect();
    let sid = HOOK_STOP_SESSION.to_string();
    assert_eq!(
        usage,
        [(sid.clone(), "msg_01Example000000000000001".to_string(), 2, 0, 3553, 24), (sid, "msg_01Example000000000000002".to_string(), 2, 3553, 61, 24),]
    );
    assert_eq!(run.fold.sessions, 1);
    assert_eq!(b.h.finished(), ["setup", "implement"]);

    // Step folder: launch files, argv.json, the raw stream byte for byte, the stubs.
    let dir = b.step_dir();
    for f in ["agents.json", "settings.json", "mcp.json", "argv.json", "stream.jsonl", "stderr.log", "files-read.json"] {
        assert!(dir.join(f).is_file(), "{f}");
    }
    assert_eq!(std::fs::read(dir.join("stream.jsonl")).unwrap(), std::fs::read(fixture("stream/hook-stop.jsonl")).unwrap());
    assert_eq!(std::fs::read_to_string(dir.join("files-read.json")).unwrap(), r#"{"schema":1,"files":null}"#);
    let argv: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("argv.json")).unwrap()).unwrap();
    assert_eq!(argv["argv"][0], path_str(&fixture("fake-runtime.sh")));
    assert_eq!(argv["cwd"], path_str(&b.worktree));

    // What the child saw: the argument list, the worktree as cwd, the environment.
    let args = std::fs::read_to_string(b.rec.join("args")).unwrap();
    let want: Vec<String> = launch.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args.lines().collect::<Vec<_>>(), want);
    assert_eq!(std::fs::read_to_string(b.rec.join("cwd")).unwrap().trim(), path_str(&b.worktree));
    let env: BTreeMap<String, String> = std::fs::read_to_string(b.rec.join("env"))
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .filter(|(k, _)| !matches!(k.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_"))
        .collect();
    let keys: Vec<&str> = env.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "BASH_DEFAULT_TIMEOUT_MS",
            "BASH_MAX_TIMEOUT_MS",
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "FAKE_RECORD",
            "FAKE_STREAM",
            "FAKE_WAIT_FOR",
            "FORCE_PROMPT_CACHING_5M",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "HOME",
            "LANG",
            "PATH",
            "TERM",
            "USER"
        ]
    );
    assert_eq!((env["HOME"].as_str(), env["USER"].as_str()), ("driver-HOME", "driver-USER"));
    assert_eq!((env["LANG"].as_str(), env["TERM"].as_str(), env["FORCE_PROMPT_CACHING_5M"].as_str()), ("C.UTF-8", "dumb", "1"));
    assert_eq!((env["BASH_DEFAULT_TIMEOUT_MS"].as_str(), env["BASH_MAX_TIMEOUT_MS"].as_str()), ("200000", "200000"));
    // No value of the session environment is in a file of the step folder.
    for f in ["agents.json", "settings.json", "mcp.json", "argv.json"] {
        let text = std::fs::read_to_string(dir.join(f)).unwrap();
        assert!(!text.contains(&rec) && !text.contains("driver-HOME") && !text.contains("200000"), "{f}");
    }
}

#[test]
fn an_output_file_past_its_limit_stops_the_session_without_a_result() {
    let b = Bench::new("sess-limit");
    let stream = path_str(&without_result(b.h.tmp.path()));
    let mut o = opts();
    o.stream_limit = 1000;
    let t0 = Instant::now();
    let run = b.run(&[("FAKE_STREAM", &stream), ("FAKE_SLEEP", "30")], &o, &AtomicBool::new(false)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert_eq!((run.ended, run.signal), (Ended::OutputLimit, Some(15)));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::NoResult));
    assert_eq!(run.usage_written, 2, "the stream is still parsed");
    assert_eq!(b.kinds_after_open(), ["session.started", "usage", "usage", "step.interrupted"]);
    let s = b.h.open_step("implement");
    assert_eq!((s.use_n, s.try_n), (1, 2), "one rerun, as for any no-result");
}

#[test]
fn refusals_are_read_from_permission_denials() {
    let b = Bench::new("sess-refusals");
    let stream = path_str(&fixture("stream/refusals.jsonl"));
    let run = b.run(&[("FAKE_STREAM", &stream)], &opts(), &AtomicBool::new(false)).unwrap();
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::NoResult), "no result tool accepted anything");
    let result = b.final_result().unwrap();
    let denials = &result.permission_denials;
    let names: Vec<&str> = denials.iter().map(|d| d.tool_name.as_str()).collect();
    assert_eq!(names, ["Bash", "Read", "Bash", "Bash"]);
    assert_eq!(denials[0].tool_use_id, "toolu_01Example000000000000006");
    assert_eq!(denials[0].tool_input["command"], "touch made-by-agent.txt");
    assert_eq!(denials[3].tool_input["command"], "cat secret.txt");
    // Repeated message ids in the stream: one usage each, from the message's last event.
    assert_eq!(run.usage_written, 8);
    let usage = b.usage_events();
    assert_eq!(usage.len(), 8);
    let thinking = usage.iter().find(|u| u.message_id == "msg_01Example000000000000004").unwrap();
    assert_eq!((thinking.cache_read, thinking.cache_write, thinking.output), (3578, 235, 7));
    assert_eq!(run.stream.output_final, Some(1038));
    let t = result.totals;
    assert_eq!((t.input, t.cache_read, t.cache_write, t.output), (16, 33639, 1959, 1038));
}

#[test]
fn no_result_closes_the_step_and_keeps_the_cursor() {
    let b = Bench::new("sess-noresult");
    let stream = path_str(&without_result(b.h.tmp.path()));
    let run = b.run(&[("FAKE_STREAM", &stream)], &opts(), &AtomicBool::new(false)).unwrap();
    assert_eq!((run.ended, run.exit, run.closed), (Ended::Exited, Some(0), Closed::Interrupted(InterruptReason::NoResult)));
    assert!(run.stream.output_final.is_none());
    assert_eq!(run.usage_written, 2);
    assert_eq!(b.kinds_after_open(), ["session.started", "usage", "usage", "step.interrupted"]);
    assert!(run.fold.open.is_none());
    let s = b.h.open_step("implement");
    assert_eq!((s.use_n, s.try_n), (1, 2), "the first no-result reruns the call");
}

#[test]
fn non_zero_exit_without_output() {
    let b = Bench::new("sess-exit");
    let run = b.run(&[("FAKE_EXIT", "3")], &opts(), &AtomicBool::new(false)).unwrap();
    assert_eq!((run.ended, run.exit, run.signal), (Ended::Exited, Some(3), None));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::NoResult));
    assert_eq!(run.usage_written, 0);
    assert_eq!(run.stream.session_id, None);
    let last = b.events().pop().unwrap();
    match last.data {
        EventData::StepInterrupted(i) => assert_eq!((i.reason, i.exit, i.signal), (InterruptReason::NoResult, Some(3), None)),
        other => panic!("{other:?}"),
    }
}

fn gone_or_zombie(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(s) => s.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

#[test]
fn timeout_kills_the_process_group() {
    let b = Bench::new("sess-timeout");
    let child_pid = b.h.tmp.path().join("child.pid");
    let child_s = path_str(&child_pid);
    let stream = path_str(&without_result(b.h.tmp.path()));
    let mut o = opts();
    o.timeout = Duration::from_millis(400);
    let t0 = Instant::now();
    let fake = [("FAKE_IGNORE_TERM", "1"), ("FAKE_CHILD", child_s.as_str()), ("FAKE_STREAM", stream.as_str()), ("FAKE_SLEEP", "30")];
    let run = b.run(&fake, &o, &AtomicBool::new(false)).unwrap();
    assert!(t0.elapsed() < Duration::from_secs(5), "TERM ignored, KILL after the grace");
    assert_eq!((run.ended, run.exit, run.signal), (Ended::Timeout, None, Some(9)));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::Timeout));
    assert_eq!(run.usage_written, 2, "the stream is parsed after the stop too");
    assert_eq!(b.kinds_after_open(), ["session.started", "usage", "usage", "step.interrupted", "limit.hit"]);
    match b.events().pop().unwrap().data {
        EventData::LimitHit(l) => assert_eq!((l.limit_kind, l.attempt, l.value), (LimitKind::Time, Some(1), 90)),
        other => panic!("{other:?}"),
    }
    assert_eq!(run.fold.limit.as_ref().map(|l| l.limit_kind), Some(LimitKind::Time));
    // The grandchild in the session's group is gone too.
    let pid: u32 = std::fs::read_to_string(&child_pid).unwrap().trim().parse().unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while !gone_or_zombie(pid) {
        assert!(Instant::now() < until, "child {pid} of the session survived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn stop_flag_stops_the_session() {
    let b = Bench::new("sess-stop");
    let stop = AtomicBool::new(false);
    let run = std::thread::scope(|s| {
        let t = s.spawn(|| b.run(&[("FAKE_SLEEP", "30")], &opts(), &stop));
        b.wait_for_session();
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap()
    })
    .unwrap();
    assert_eq!((run.ended, run.exit, run.signal), (Ended::Stopped, None, Some(15)));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::DriverStopped));
    assert_eq!(b.kinds_after_open(), ["session.started", "step.interrupted"]);
    let f = b.h.fold();
    let unfinished = b.h.unfinished();
    assert_eq!((f.ending, f.limit, unfinished.as_deref()), (None, None, Some("implement")), "driver-stopped closes the step and nothing else");
}

#[test]
fn stop_flag_set_before_the_spawn_starts_nothing() {
    let b = Bench::new("sess-prestop");
    let run = b.run(&[], &opts(), &AtomicBool::new(true)).unwrap();
    assert_eq!((run.pid, run.ended), (None, Ended::Stopped));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::DriverStopped));
    assert_eq!(b.kinds_after_open(), ["step.interrupted"]);
    assert!(!b.step_dir().join("stream.jsonl").exists());
}

#[test]
fn torn_stream_tail() {
    let b = Bench::new("sess-torn");
    let stream = path_str(&without_result(b.h.tmp.path()));
    let run = b.run(&[("FAKE_STREAM", &stream), ("FAKE_TORN", "1"), ("FAKE_EXIT", "1")], &opts(), &AtomicBool::new(false)).unwrap();
    assert!(run.stream.torn_tail);
    assert_eq!(run.stream.bad_lines, 0);
    assert_eq!(run.usage_written, 2, "complete messages still count");
    assert!(b.usage_events().iter().all(|u| u.message_id != "msg_torn"));
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::NoResult));
}

#[test]
fn repeated_usage_is_skipped() {
    let b = Bench::new("sess-repeat");
    let stream = path_str(&fixture("stream/hook-stop.jsonl"));
    b.run(&[("FAKE_STREAM", &stream)], &opts(), &AtomicBool::new(false)).unwrap();
    let before = b.h.bytes();
    let again = b.usage_events();
    assert_eq!(again.len(), 2);
    // The same usage again, alone or in a batch with itself: nothing is written.
    let appended = b.h.append(|f| reducer::usages(f, [again.clone(), again.clone()].concat()));
    assert!(appended.events.is_empty());
    b.h.append(|f| reducer::usage(f, again[0].clone()));
    assert_eq!(b.h.bytes(), before);
    // A new message id is written once even when repeated within the batch.
    let mut new = again[0].clone();
    new.message_id = "msg_new".into();
    let appended = b.h.append(|f| reducer::usages(f, vec![new.clone(), new.clone()]));
    assert_eq!(appended.events.len(), 1);
}

#[test]
fn refuses_before_spawning_when_the_step_is_not_a_session_step() {
    let b = Bench::new("sess-refuse");
    b.h.interrupt(&b.step, InterruptReason::NoResult);
    let err = b.run(&[], &opts(), &AtomicBool::new(false)).unwrap_err();
    assert!(matches!(err, SessionError::Append(AppendError::Refused(_))), "{err}");
    assert!(!b.step_dir().join("argv.json").exists(), "nothing launched");
}

#[test]
fn spawn_failure_appends_nothing() {
    let b = Bench::new("sess-spawn");
    let mut spec = b.spec(&[]);
    spec.exe = b.h.tmp.path().join("no-such-runtime");
    let before = b.h.bytes();
    let err = session::run_step(ctx(&b.h), &b.step_ref(), &spec, &opts(), driver_env, &AtomicBool::new(false)).unwrap_err();
    assert!(matches!(err, SessionError::Spawn(_)), "{err}");
    assert_eq!(b.h.bytes(), before);
    assert!(b.h.fold().open.is_some(), "the caller decides how to close the step");
}

/// Waits until the fake runtime has written a whole line to `file`.
fn wait_for_line(file: &Path) {
    let until = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(file).is_ok_and(|t| t.ends_with('\n')) {
        assert!(Instant::now() < until, "nothing in {}", file.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Runs a session that sleeps, accepts a result for the step once it runs, then lets
/// `end` end it (timeout or stop): the step was closed by the result, so nothing else is
/// appended (contract test 9: a late interrupt racing the result closes the step once).
fn result_then(tag: &str, timeout: Duration, end: impl FnOnce(&AtomicBool)) -> (Bench, SessionRun, lanefactory::fold::Fold, u32) {
    let b = Bench::new(tag);
    let child_pid = b.h.tmp.path().join("child.pid");
    let child_s = path_str(&child_pid);
    let stop = AtomicBool::new(false);
    let mut o = opts();
    o.timeout = timeout;
    let fake = [("FAKE_SLEEP", "30"), ("FAKE_CHILD", child_s.as_str())];
    let (run, after_result) = std::thread::scope(|s| {
        let t = s.spawn(|| b.run(&fake, &o, &stop));
        b.wait_for_session();
        let r = StepResult {
            block: "implement".into(),
            kind: BlockType::Change,
            attempt: 1,
            verdict: Verdict::Ok,
            by: ResultBy::Mcp,
            reason: None,
            artifacts: vec![Artifact::at_snapshot("commit", &Snapshot::of_only_repo(C1))],
            files: vec![ResultFile::of(format!("{}/result.json", b.step.dir), b"")],
            detail: ResultDetail::Change(ChangeDetail { summary: "done".into(), question: None, result: format!("{}/result.json", b.step.dir) }),
        };
        let after = b.h.append(|f| reducer::close_result(f, Some(&b.step.token), r)).fold;
        // `session.started` is logged at the spawn, before the fake has started its child:
        // an earlier stop would end it without a `child.pid`.
        wait_for_line(&child_pid);
        end(&stop);
        (t.join().unwrap().unwrap(), after)
    });
    let pid: u32 = std::fs::read_to_string(&child_pid).unwrap().trim().parse().unwrap();
    (b, run, after_result, pid)
}

fn assert_closed_once(b: &Bench, run: &SessionRun, after_result: &lanefactory::fold::Fold, child: u32) {
    assert_eq!(run.closed, Closed::Elsewhere);
    assert_eq!(b.kinds_after_open(), ["session.started", "step.result"], "no step.interrupted, no limit.hit");
    assert_eq!((&run.fold.steps, &run.fold.limit), (&after_result.steps, &after_result.limit));
    assert_eq!(b.h.finished(), ["setup", "implement"]);
    let leader = run.pid.unwrap();
    assert!(gone_or_zombie(leader), "session leader {leader} survived");
    let until = Instant::now() + Duration::from_secs(3);
    while !gone_or_zombie(child) {
        assert!(Instant::now() < until, "child {child} of the session survived");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_timeout_after_an_accepted_result_appends_nothing() {
    let (b, run, after, child) = result_then("sess-race-timeout", Duration::from_millis(1500), |_| {});
    assert_eq!(run.ended, Ended::Timeout);
    assert_closed_once(&b, &run, &after, child);
}

#[test]
fn a_stop_after_an_accepted_result_appends_nothing() {
    let (b, run, after, child) = result_then("sess-race-stop", Duration::from_secs(60), |stop| stop.store(true, Ordering::SeqCst));
    assert_eq!(run.ended, Ended::Stopped);
    assert_closed_once(&b, &run, &after, child);
}

#[test]
fn refuses_a_spec_for_another_step_or_token() {
    let b = Bench::new("sess-mismatch");
    let mut wrong_token = b.spec(&[]);
    wrong_token.input.token = "x".into();
    let mut wrong_dir = b.spec(&[]);
    wrong_dir.input.step_dir = b.h.tmp.path().join("elsewhere/02-implement-a1");
    let before = b.h.bytes();
    for spec in [wrong_token, wrong_dir] {
        let err = session::run_step(ctx(&b.h), &b.step_ref(), &spec, &opts(), driver_env, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(err, SessionError::Append(AppendError::Refused(_))), "{err}");
        assert!(!spec.input.step_dir.join("argv.json").exists(), "nothing launched");
        assert!(!b.step_dir().join("argv.json").exists(), "nothing launched");
        assert_eq!(b.h.bytes(), before, "log unchanged");
    }
}

#[test]
fn refuses_relative_or_non_utf8_paths_before_writing() {
    use std::os::unix::ffi::OsStrExt;
    let b = Bench::new("sess-invalid");
    let mut relative = b.spec(&[]);
    relative.input.tool_exe = "target/debug/lanefactory".into();
    let mut not_utf8 = b.spec(&[]);
    not_utf8.input.state_root = PathBuf::from(std::ffi::OsStr::from_bytes(b"/state-\xff"));
    let before = b.h.bytes();
    for spec in [relative, not_utf8] {
        let err = session::run_step(ctx(&b.h), &b.step_ref(), &spec, &opts(), driver_env, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(err, SessionError::Invalid(_)), "{err}");
        for f in ["agents.json", "argv.json", "stream.jsonl"] {
            assert!(!b.step_dir().join(f).exists(), "{f} written");
        }
        assert_eq!(b.h.bytes(), before, "log unchanged");
    }
}
