//! A whole session step on the scripted fake runtime (M1.3): `session::run_step` launches
//! `tests/fixtures/fake-runtime.sh`, which starts the real `lanefactory mcp-server` from the
//! step's `mcp.json`, calls `brief` and `result` from a script and runs the real
//! `lanefactory hook-result` from `agents.json`, as the runtime would. The real `claude`
//! binary is never started.

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::*;
use lanefactory::brief::{self, Brief};
use lanefactory::event::*;
use lanefactory::launch::{BuildEnv, build_spec, session_options};
use lanefactory::session::{self, Closed, SessionRun};
use serde_json::{Value, json};

struct Bench {
    h: Harness,
    wt: PathBuf,
    step: StepOpened,
}

impl Bench {
    fn new(tag: &str) -> Self {
        let h = Harness::new(tag);
        let (wt, base) = init_worktree(h.tmp.path());
        h.create_at(&base);
        h.driver_started();
        h.setup_ok();
        let ctx = h.ctx();
        let step = session::open_call(ctx, &h.call("implement"), "feedfacefeedfacefeedfacefeedface").unwrap();
        let text = Brief {
            kind: brief::StepKind::Change,
            role: lanefactory::texts::ROLE_IMPLEMENT,
            agent: None,
            goal: GOAL,
            goal_path: &h.paths.goal(),
            review_brief: None,
            given: &Default::default(),
            answers: &[],
            draft: None,
            design: None,
            files: &[],
            repair: None,
            run_repair: None,
            review_repair: None,
            gates: None,
            untested: false,
            diff: None,
            earlier: None,
            review_first: false,
            accepted: None,
            failed_tests: None,
            quick_check: None,
            worktree: &wt,
            branch: &format!("lanefactory/{ID}"),
            head: &base,
            reviewers: 1,
            rerun: lanefactory::brief::Rerun::No,
        }
        .render()
        .unwrap();
        brief::write(&h.paths.resolve(&step.dir), &text).unwrap();
        Self { h, wt, step }
    }

    fn run(&self, script: &[Value]) -> (SessionRun, Vec<String>) {
        let tmp = self.h.tmp.path();
        let script_path = tmp.join("session.jsonl");
        let lines: String = script.iter().map(|v| format!("{}\n", serde_json::to_string(v).unwrap())).collect();
        std::fs::write(&script_path, lines).unwrap();
        let out_path = tmp.join("session.out");
        let stream = fixture("stream/hook-stop.jsonl");
        let fake: Vec<(String, String)> = vec![
            ("FAKE_MCP".into(), script_path.to_str().unwrap().into()),
            ("FAKE_MCP_OUT".into(), out_path.to_str().unwrap().into()),
            ("FAKE_STREAM".into(), stream.to_str().unwrap().into()),
        ];
        let build_env =
            BuildEnv::for_tests(tmp, ID, &self.wt, fixture("fake-runtime.sh"), PathBuf::from(env!("CARGO_BIN_EXE_lanefactory"))).with_env_extra(fake);
        let spec = build_spec(&build_env, &self.step).unwrap();
        let mut opts = session_options(&build_env, &self.step).unwrap();
        opts.timeout = Duration::from_secs(60);
        opts.kill_grace = Duration::from_millis(200);
        let env = |k: &str| if k == "PATH" { std::env::var_os("PATH") } else { Some(OsString::from(format!("driver-{k}"))) };
        let step = StepRef { block: self.step.block.clone(), attempt: self.step.attempt };
        let ctx = self.h.ctx();
        let run = session::run_step(ctx, &step, &spec, &opts, env, &AtomicBool::new(false)).unwrap();
        let out = std::fs::read_to_string(&out_path).unwrap_or_default().lines().map(str::to_string).collect();
        (run, out)
    }

    fn kinds_after_open(&self) -> Vec<&'static str> {
        let ev = lanefactory::log::read(&self.h.paths.events()).unwrap().events;
        let at = ev.iter().rposition(|e| matches!(e.data, EventData::StepOpened(_))).unwrap();
        ev[at + 1..].iter().map(|e| e.data.kind()).collect()
    }
}

fn initialize() -> [Value; 3] {
    [
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    ]
}

fn call(id: i64, tool: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}})
}

fn text_of(line: &str) -> (i64, String, bool) {
    let v: Value = serde_json::from_str(line).unwrap();
    let (text, err) = tool_text(&v);
    (v["id"].as_i64().unwrap(), text, err)
}

#[test]
fn brief_then_result_through_the_real_server_and_hook() {
    let b = Bench::new("fake-ok");
    let commit = commit_file(&b.wt, "retry.txt", "retry\n");
    let mut script = initialize().to_vec();
    script.extend([
        call(2, "brief", json!({})),
        call(3, "result", json!({"status": "ok", "summary": "no commit"})),
        call(4, "result", json!({"status": "ok", "summary": "added retry.txt", "commit": commit})),
        call(5, "result", json!({"status": "ok", "summary": "never sent", "commit": commit})),
    ]);
    let (run, out) = b.run(&script);

    // Replies 0 to 4, a hook answer after each result call; the hook stopped the session
    // after the accepted result, so call 5 was never sent.
    assert_eq!(out.len(), 7, "{out:#?}");
    let tools: Value = serde_json::from_str(&out[1]).unwrap();
    assert_eq!(tools["result"]["tools"][1]["name"], "result");
    let (id, brief_text, err) = text_of(&out[2]);
    assert_eq!((id, err), (2, false));
    assert_eq!(brief_text.as_bytes(), std::fs::read(b.h.paths.resolve(&b.step.dir).join("brief.md")).unwrap());
    assert_eq!(text_of(&out[3]), (3, "refused: status ok needs commit: the full hash of the branch head".into(), true));
    assert_eq!(out[4], "hook ", "no stop on a refusal");
    assert_eq!(text_of(&out[5]), (4, "accepted".into(), false));
    assert_eq!(out[6], "hook {\"continue\":false,\"stopReason\":\"lanefactory: the step's result was accepted\"}");

    // The step was closed by the accepted result, not by the session's end.
    assert_eq!(run.closed, Closed::Elsewhere);
    assert_eq!(run.exit, Some(0));
    assert_eq!(b.kinds_after_open(), ["session.started", "step.result", "usage", "usage"]);
    assert_eq!(run.fold.head, Some(Snapshot::of_only_repo(&commit)));
    assert_eq!(b.h.finished(), ["setup", "implement"]);
    let dir = b.h.paths.resolve(&b.step.dir);
    assert!(dir.join("result.json").is_file());
    assert_eq!(std::fs::read_to_string(dir.join("refused.jsonl")).unwrap().lines().count(), 1);
}

/// A runtime that calls `result` as its first act (no brief) is accepted after
/// `session.started`, never refused, and the driver sees the step closed by the result.
#[test]
fn a_result_at_startup_is_accepted_after_session_started() {
    for i in 0..3 {
        let b = Bench::new(&format!("fake-early-{i}"));
        let script = [
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake", "version": "0"}}}),
            call(1, "result", json!({"status": "blocked", "summary": "s", "question": "Which retry budget?"})),
        ];
        let (run, out) = b.run(&script);
        assert_eq!(text_of(&out[1]), (1, "accepted".into(), false), "{out:#?}");
        assert_eq!(run.closed, Closed::Elsewhere);
        assert_eq!(b.kinds_after_open(), ["session.started", "step.result", "usage", "usage"]);
        assert_eq!(b.h.ending().question.as_deref(), Some("Which retry budget?"));
    }
}

#[test]
fn a_session_that_only_reads_its_brief_ends_without_a_result() {
    let b = Bench::new("fake-noresult");
    let mut script = initialize().to_vec();
    script.push(call(2, "brief", json!({})));
    let (run, out) = b.run(&script);
    assert_eq!(out.len(), 3);
    assert_eq!(run.closed, Closed::Interrupted(InterruptReason::NoResult));
    assert_eq!(b.kinds_after_open(), ["session.started", "usage", "usage", "step.interrupted"]);
    assert!(!b.h.paths.resolve(&b.step.dir).join("result.json").exists());
}

/// Exit code 86 of a "!" line ends the fake runtime itself by SIGKILL; after any other it goes on.
#[test]
fn the_reserved_exit_code_of_a_line_kills_the_fake_runtime() {
    use std::os::unix::process::ExitStatusExt;
    let tmp = TempDir::new("fake-reserved");
    let file = |name: &str| tmp.path().join(name);
    std::fs::write(file("mcp.json"), "{\n  \"command\": \"true\"\n}\n").unwrap();
    std::fs::write(file("session"), "!exit 85\n!touch before\n!exit 86\n!!touch after\n").unwrap();
    let mut cmd = std::process::Command::new(fixture("fake-runtime.sh"));
    cmd.current_dir(tmp.path()).env("FAKE_MCP", file("session"));
    let status = cmd.args(["--mcp-config", "mcp.json", "--agents", "mcp.json"]).status().unwrap();
    assert_eq!(status.signal(), Some(9), "{status}");
    assert!(file("before").exists() && !file("after").exists());
}
