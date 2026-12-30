//! The step port (contract section 7; M1.3) through the real `lanefactory mcp-server` and
//! `lanefactory hook-result` binaries: `brief`, `result` with each acceptance and refusal
//! of the section 7 table, the commit checks against a real git worktree, `result.json`,
//! `refused.jsonl`, the hook's answer, simultaneous results from two processes (contract
//! test 7, results) and cancellation.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::*;
use lanefactory::brief::{self, Brief};
use lanefactory::event::*;
use serde_json::{Value, json};

/// A build at implement attempt 1 with a session recorded, a real worktree and
/// `brief.md` written.
struct Port {
    h: Harness,
    wt: PathBuf,
    base: String,
    step: StepOpened,
    brief: String,
}

impl Port {
    fn new(tag: &str) -> Self {
        Self::with_base(tag, |_, first| first.to_string())
    }

    /// `base_of` picks the build's base commit given the worktree and its first commit.
    fn with_base(tag: &str, base_of: impl FnOnce(&Path, &str) -> String) -> Self {
        Self::with_profile(tag, PROFILE, base_of)
    }

    /// [`Port::with_base`] with `profile` as the build's frozen profile.
    fn with_profile(tag: &str, profile: &str, base_of: impl FnOnce(&Path, &str) -> String) -> Self {
        let h = Harness::new(tag);
        let (wt, first) = init_worktree(h.tmp.path());
        let base = base_of(&wt, &first);
        h.create_with_profile(&base, profile);
        h.driver_started();
        h.setup_ok();
        let step = h.open_step("implement");
        h.session(&step);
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
        Self { h, wt, base, step, brief: text }
    }

    fn step_name(&self) -> String {
        self.step.dir.rsplit('/').next().unwrap().to_string()
    }

    fn client(&self) -> McpClient {
        self.client_with_token(&self.step.token)
    }

    fn client_with_token(&self, token: &str) -> McpClient {
        let mut c = McpClient::start(self.h.tmp.path(), &self.step_name(), token);
        c.initialize();
        c
    }

    fn step_dir(&self) -> PathBuf {
        self.h.paths.resolve(&self.step.dir)
    }

    fn refused(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.step_dir().join("refused.jsonl")) {
            Ok(t) => t.lines().map(|l| serde_json::from_str(l).unwrap()).collect(),
            Err(_) => vec![],
        }
    }

    fn events(&self) -> Vec<Event> {
        lanefactory::log::read(&self.h.paths.events()).unwrap().events
    }

    fn step_results(&self) -> Vec<StepResult> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.data {
                EventData::StepResult(r) if r.block == "implement" => Some(r),
                _ => None,
            })
            .collect()
    }
}

fn change(r: &StepResult) -> &ChangeDetail {
    match &r.detail {
        ResultDetail::Change(c) => c,
        other => panic!("{other:?}"),
    }
}

/// Runs `lanefactory hook-result` on `input`; its exit code and stdout.
fn hook(input: &[u8]) -> (Option<i32>, String) {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_lanefactory")).arg("hook-result").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

/// The hook input the runtime sends after a `result` call (the measured envelope's keys).
fn envelope(args: &Value, reply: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "session_id": "11111111-0000-4000-8000-000000000001",
        "transcript_path": "/tmp/transcript.jsonl",
        "cwd": "/tmp/worktree",
        "prompt_id": "p",
        "permission_mode": "dontAsk",
        "agent_type": "lane-step",
        "effort": {"level": "low"},
        "model": "claude-haiku-5-5",
        "context_window": {"context_window_size": 200000},
        "hook_event_name": "PostToolUse",
        "tool_name": "mcp__lane__result",
        "tool_input": args,
        "tool_response": reply["result"]["content"],
        "tool_use_id": "toolu_x",
        "duration_ms": 1,
        "mcp_server": {"name": "lane", "source": "dynamic"}
    }))
    .unwrap()
}

#[test]
fn brief_then_ok_result_is_accepted_once() {
    let p = Port::new("mcp-ok");
    let commit = commit_file(&p.wt, "retry.txt", "retry\n");
    let mut c = p.client();
    let (text, err) = c.call(1, "brief", json!({}));
    assert!(!err);
    assert_eq!(text, p.brief, "brief returns the bytes of brief.md");
    assert_eq!(text.as_bytes(), std::fs::read(p.step_dir().join("brief.md")).unwrap());

    let args = json!({"status": "ok", "summary": "added retry.txt", "commit": commit,
        "findings": [{"severity": "minor", "text": "no docs yet"}], "data": {"files": 1}});
    let reply = c.request(2, "tools/call", json!({"name": "result", "arguments": args}));
    assert_eq!(reply["result"], json!({"content": [{"type": "text", "text": "accepted"}]}));
    // The hook stops the session on exactly this reply.
    let (code, out) = hook(&envelope(&args, &reply));
    assert_eq!(code, Some(0));
    assert_eq!(out, "{\"continue\":false,\"stopReason\":\"lanefactory: the step's result was accepted\"}\n");

    // A second call for the same step is refused as not open, and recorded.
    let (text, err) = c.call(3, "result", json!({"status": "ok", "summary": "again", "commit": commit}));
    assert!(err);
    assert_eq!(text, "refused: the step is not open");
    let (code, out) = hook(&envelope(&args, &c.seen.last().unwrap().clone()));
    assert_eq!((code, out.as_str()), (Some(0), ""), "no stop on a refusal");
    let (exit, _) = c.finish();
    assert_eq!(exit, Some(0));

    let results = p.step_results();
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert_eq!((r.verdict, r.by, r.reason.as_deref(), r.attempt), (Verdict::Ok, ResultBy::Mcp, None, 1));
    let d = change(r);
    assert_eq!(r.artifacts, [Artifact::at_snapshot("commit", &Snapshot::of_only_repo(&commit))]);
    assert_eq!((d.summary.as_str(), d.question.as_deref()), ("added retry.txt", None));
    assert_eq!(d.result, format!("{}/result.json", p.step.dir));
    let fold = p.h.fold();
    assert_eq!((fold.head, p.h.finished()), (Some(Snapshot::of_only_repo(&commit)), vec!["setup".to_string(), "implement".into()]));

    let rj: Value = serde_json::from_slice(&std::fs::read(p.h.paths.resolve(&d.result)).unwrap()).unwrap();
    assert_eq!(
        rj,
        json!({"schema": 1, "block": "implement", "attempt": 1, "status": "ok", "summary": "added retry.txt",
            "commit": commit, "question": null, "findings": [{"severity": "minor", "text": "no docs yet"}], "data": {"files": 1}})
    );
    let refused = p.refused();
    assert_eq!(refused.len(), 1);
    assert_eq!((refused[0]["tool"].as_str(), refused[0]["reason"].as_str()), (Some("result"), Some("the step is not open")));
    assert_eq!(refused[0]["arguments"]["summary"], "again");
}

/// The server answers from the log and the step's folder: a result is accepted in a build
/// whose copy of the lane is gone.
#[test]
fn a_result_is_accepted_without_the_lane() {
    let p = Port::new("mcp-no-lane");
    std::fs::remove_dir_all(p.h.paths.resolve("script")).unwrap();
    let mut c = p.client();
    assert_eq!(c.call(1, "brief", json!({})), (p.brief.clone(), false));
    let commit = commit_file(&p.wt, "retry.txt", "x\n");
    assert_eq!(c.call(2, "result", json!({"status": "ok", "summary": "s", "commit": commit})), ("accepted".to_string(), false));
    c.finish();
    let r = &p.step_results()[0];
    assert_eq!(r.artifacts, [Artifact::at_snapshot("commit", &Snapshot::of_only_repo(&commit))]);
    let bytes = std::fs::read(p.step_dir().join("result.json")).unwrap();
    assert_eq!(r.files, [ResultFile::of(format!("{}/result.json", p.step.dir), &bytes)]);
}

#[test]
fn commit_checks_refuse_and_leave_the_step_open() {
    let p = Port::new("mcp-commit");
    let mut c = p.client();
    let before = p.h.bytes();
    let ok = |commit: &str| json!({"status": "ok", "summary": "s", "commit": commit});
    let expect_refused = |c: &mut McpClient, id: i64, args: Value, want: &str| {
        let (text, err) = c.call(id, "result", args);
        assert!(err && text.starts_with("refused: ") && text.contains(want), "{want}: {text}");
        assert_eq!(p.h.bytes(), before, "nothing written: {want}");
        assert!(p.h.fold().open.is_some(), "the step stays open: {want}");
    };
    expect_refused(&mut c, 1, json!({"status": "ok", "summary": "s"}), "status ok needs commit");
    expect_refused(&mut c, 2, ok(&p.base), "is the start commit");
    let c1 = commit_file(&p.wt, "a.txt", "a\n");
    let c2 = commit_file(&p.wt, "b.txt", "b\n");
    expect_refused(&mut c, 3, ok(&c1), &format!("is not the head of branch lanefactory/{ID} (its head is {c2})"));
    std::fs::write(p.wt.join("scratch.txt"), "x").unwrap();
    expect_refused(&mut c, 4, ok(&c2), "the worktree is not clean; commit or remove: ?? scratch.txt");
    std::fs::write(p.wt.join("README"), "edited\n").unwrap();
    expect_refused(&mut c, 5, ok(&c2), "M README");
    std::fs::remove_file(p.wt.join("scratch.txt")).unwrap();
    git(&p.wt, &["checkout", "--", "README"]);
    expect_refused(&mut c, 6, json!({"status": "ok", "summary": "s", "commit": "0".repeat(40)}), "is not the head");
    expect_refused(&mut c, 7, json!({"status": "maybe", "summary": "s"}), "do not match the schema");
    // Corrected, the same session's call is accepted.
    assert_eq!(c.call(8, "result", ok(&c2)), ("accepted".to_string(), false));
    c.finish();
    let refused = p.refused();
    assert_eq!(refused.len(), 7, "every refused call is recorded");
    assert!(refused.iter().all(|r| r["schema"] == 1 && r["tool"] == "result" && r["ts"].is_string()));
    assert_eq!(p.step_results()[0].artifact_snapshot("commit"), Some(&Snapshot::of_only_repo(&c2)));
}

/// Writes `name` (folders created) in the worktree and stages it.
fn add_file(wt: &Path, name: &str, content: &str) {
    let path = wt.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    git(wt, &["add", name]);
}

fn commit_all(wt: &Path, message: &str) -> String {
    git(wt, &["commit", "-q", "-m", message]);
    git(wt, &["rev-parse", "HEAD"])
}

/// A commit that adds a cache file is refused in the same session; the commit
/// amended without it is accepted.
#[test]
fn a_commit_adding_cache_files_is_refused_until_amended() {
    let p = Port::new("mcp-cache");
    let mut c = p.client();
    add_file(&p.wt, "pkg/a.py", "x = 1\n");
    add_file(&p.wt, "pkg/__pycache__/a.cpython-312.pyc", "pyc\n");
    add_file(&p.wt, ".DS_Store", "ds\n");
    let bad = commit_all(&p.wt, "add a");
    let before = p.h.bytes();
    let (text, err) = c.call(1, "result", json!({"status": "ok", "summary": "s", "commit": bad}));
    assert!(err, "{text}");
    assert_eq!(
        text,
        "refused: the commit adds cache files (.DS_Store, pkg/__pycache__/a.cpython-312.pyc); remove them from the commit and, if the tests write them, add an ignore rule"
    );
    assert_eq!(p.h.bytes(), before, "nothing written");
    assert!(p.h.fold().open.is_some(), "the step stays open");
    git(&p.wt, &["rm", "-q", "--cached", "pkg/__pycache__/a.cpython-312.pyc", ".DS_Store"]);
    std::fs::remove_dir_all(p.wt.join("pkg/__pycache__")).unwrap();
    std::fs::remove_file(p.wt.join(".DS_Store")).unwrap();
    git(&p.wt, &["commit", "-q", "--amend", "-m", "add a"]);
    let good = git(&p.wt, &["rev-parse", "HEAD"]);
    assert_eq!(c.call(2, "result", json!({"status": "ok", "summary": "s", "commit": good})), ("accepted".to_string(), false));
    c.finish();
    assert_eq!(p.refused().len(), 1);
    assert_eq!(p.step_results()[0].artifact_snapshot("commit"), Some(&Snapshot::of_only_repo(&good)));
}

/// D50: only added files count; a cache file already tracked at the start commit may change.
#[test]
fn a_commit_changing_a_tracked_cache_file_is_accepted() {
    let p = Port::with_base("mcp-cache-tracked", |wt, _| {
        add_file(wt, "legacy/old.pyc", "v1\n");
        commit_all(wt, "track a pyc")
    });
    add_file(&p.wt, "legacy/old.pyc", "v2\n");
    let commit = commit_all(&p.wt, "change the pyc");
    let mut c = p.client();
    assert_eq!(c.call(1, "result", json!({"status": "ok", "summary": "s", "commit": commit})), ("accepted".to_string(), false));
    c.finish();
}

/// The comparison has no rename detection, so a file moved into a cache path
/// is an added cache file.
#[test]
fn a_file_renamed_into_a_cache_path_is_refused() {
    let content = "a module long enough for git to see a rename, not a new file\n".repeat(4);
    let p = Port::with_base("mcp-cache-rename", |wt, _| {
        add_file(wt, "src/mod.py", &content);
        commit_all(wt, "add mod")
    });
    std::fs::create_dir_all(p.wt.join("node_modules/m")).unwrap();
    git(&p.wt, &["mv", "src/mod.py", "node_modules/m/mod.py"]);
    let commit = commit_all(&p.wt, "move mod");
    // Git itself would call it a rename.
    let renames = git(&p.wt, &["diff", "--name-status", "-M", &p.base, &commit]);
    assert!(renames.starts_with('R'), "{renames}");
    let mut c = p.client();
    let (text, err) = c.call(1, "result", json!({"status": "ok", "summary": "s", "commit": commit}));
    assert!(err && text.contains("the commit adds cache files (node_modules/m/mod.py)"), "{text}");
    c.finish();
}

/// The profile's `cache_paths_allowed` exempts exactly its paths; a sibling
/// cache file is still refused.
#[test]
fn cache_paths_allowed_exempts_its_paths_only() {
    let profile = "schema = 1\nlane = \"direct\"\ncache_paths_allowed = [\"tests/fixtures/pyc\"]\n[[tests]]\nrun = [\"true\"]\n";
    let p = Port::with_profile("mcp-cache-allowed", profile, |_, first| first.to_string());
    add_file(&p.wt, "tests/fixtures/pyc/sample.pyc", "fixture\n");
    add_file(&p.wt, "tests/fixtures/stray.pyc", "stray\n");
    let bad = commit_all(&p.wt, "fixtures");
    let mut c = p.client();
    let (text, err) = c.call(1, "result", json!({"status": "ok", "summary": "s", "commit": bad}));
    assert!(err && text.contains("the commit adds cache files (tests/fixtures/stray.pyc);"), "{text}");
    git(&p.wt, &["rm", "-q", "tests/fixtures/stray.pyc"]);
    let good = commit_all(&p.wt, "drop the stray file");
    assert_eq!(c.call(2, "result", json!({"status": "ok", "summary": "s", "commit": good})), ("accepted".to_string(), false));
    c.finish();
}

#[test]
fn a_commit_that_does_not_descend_from_head_is_refused() {
    // The build's base is a commit on another line of history than the branch head.
    let p = Port::with_base("mcp-descend", |wt, first| {
        git(wt, &["checkout", "-q", "-b", "side"]);
        let side = commit_file(wt, "side.txt", "side\n");
        git(wt, &["checkout", "-q", &format!("lanefactory/{ID}")]);
        assert_ne!(side, first);
        side
    });
    let c1 = commit_file(&p.wt, "a.txt", "a\n");
    let mut c = p.client();
    let (text, err) = c.call(1, "result", json!({"status": "ok", "summary": "s", "commit": c1}));
    assert!(err);
    assert_eq!(text, format!("refused: commit {c1} does not descend from the start commit {}", p.base));
    c.finish();
    assert!(p.step_results().is_empty());
}

#[test]
fn fail_is_accepted_with_the_summary_as_reason() {
    let p = Port::new("mcp-fail");
    let mut c = p.client();
    // A dirty worktree and no commit do not matter for fail.
    std::fs::write(p.wt.join("scratch.txt"), "x").unwrap();
    let args = json!({"status": "fail", "summary": "the HTTP client has no hook for retries"});
    assert_eq!(c.call(1, "result", args), ("accepted".to_string(), false));
    c.finish();
    let r = &p.step_results()[0];
    assert_eq!((r.verdict, r.reason.as_deref()), (Verdict::Failed, Some("the HTTP client has no hook for retries")));
    assert!(r.artifacts.is_empty(), "a failed change records nothing");
    let fold = p.h.fold();
    assert_eq!(p.h.finished(), ["setup", "implement"], "a failed call is finished: no other try follows");
    assert_eq!(fold.head, Some(Snapshot::of_only_repo(&p.base)));
}

#[test]
fn blocked_needs_a_question() {
    let p = Port::new("mcp-blocked");
    let mut c = p.client();
    let (text, err) = c.call(1, "result", json!({"status": "blocked", "summary": "s"}));
    assert_eq!((text.as_str(), err), ("refused: status blocked needs a question", true));
    let q = "Which retry budget should the client use?";
    assert_eq!(c.call(2, "result", json!({"status": "blocked", "summary": "s", "question": q})), ("accepted".to_string(), false));
    c.finish();
    let r = &p.step_results()[0];
    assert_eq!((r.verdict, change(r).question.as_deref()), (Verdict::Blocked, Some(q)));
    assert_eq!(p.h.ending().question.as_deref(), Some(q));
    assert_eq!(p.refused().len(), 1);
}

#[test]
fn token_mismatch_closed_step_and_set_outcome_are_refused_and_recorded() {
    let p = Port::new("mcp-refusals");
    let args = json!({"status": "fail", "summary": "s"});
    let before = p.h.bytes();

    let mut wrong = p.client_with_token("0123456789abcdef0123456789abcdef");
    assert_eq!(wrong.call(1, "result", args.clone()), ("refused: token mismatch".to_string(), true));
    assert_eq!(wrong.call(2, "brief", json!({})), ("refused: token mismatch".to_string(), true));
    wrong.finish();
    assert_eq!(p.h.bytes(), before);

    p.h.interrupt(&p.step, InterruptReason::NoResult);
    let mut c = p.client();
    assert_eq!(c.call(1, "result", args.clone()), ("refused: the step is not open".to_string(), true));
    assert_eq!(c.call(2, "brief", json!({})), ("refused: the step is not open".to_string(), true));
    c.finish();

    p.h.cancel();
    let after_cancel = p.h.bytes();
    let mut c = p.client();
    assert_eq!(c.call(1, "result", args.clone()), ("refused: an outcome is set; the build has ended".to_string(), true));
    c.finish();
    assert_eq!(p.h.bytes(), after_cancel);

    let reasons: Vec<(String, String)> = p.refused().iter().map(|r| (r["tool"].as_str().unwrap().into(), r["reason"].as_str().unwrap().into())).collect();
    let want = [
        ("result", "token mismatch"),
        ("brief", "token mismatch"),
        ("result", "the step is not open"),
        ("brief", "the step is not open"),
        ("result", "an outcome is set; the build has ended"),
    ];
    assert_eq!(reasons, want.map(|(a, b)| (a.to_string(), b.to_string())));
    assert!(p.step_results().is_empty());
}

#[test]
fn oversize_arguments_are_refused_without_copying_them() {
    let p = Port::new("mcp-oversize");
    let mut c = p.client();
    let big = json!({"status": "fail", "summary": "s", "data": {"blob": "x".repeat(300 * 1024)}});
    let (text, err) = c.call(1, "result", big);
    assert!(err && text.contains("more than 262144"), "{text}");
    c.finish();
    let r = &p.refused()[0];
    assert_eq!(r["arguments"], Value::Null);
    assert!(r["arguments_bytes"].as_u64().unwrap() > 300 * 1024);
}

/// Contract test 7 (results): two processes call `result` for one open step at once.
#[test]
fn two_processes_one_result() {
    for round in 0..5 {
        let p = Port::new(&format!("mcp-race-{round}"));
        let commit = commit_file(&p.wt, "a.txt", "a\n");
        let mut a = p.client();
        let mut b = p.client();
        let call = |id: i64, who: &str| {
            let args = json!({"status": "ok", "summary": who, "commit": commit});
            let mut line = serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": "result", "arguments": args}}))
            .unwrap();
            line.push(b'\n');
            line
        };
        a.write(&call(1, "a"));
        b.write(&call(1, "b"));
        let mut replies = [tool_text(&a.wait_for(1)), tool_text(&b.wait_for(1))];
        replies.sort();
        assert_eq!(replies, [("accepted".to_string(), false), ("refused: the step is not open".to_string(), true)], "round {round}");
        a.finish();
        b.finish();
        let events = p.events();
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=events.len() as u64).collect::<Vec<_>>(), "contiguous seq");
        assert_eq!(p.step_results().len(), 1, "round {round}");
        assert_eq!(p.refused().len(), 1);
    }
}

#[test]
fn concurrent_calls_in_one_server() {
    let p = Port::new("mcp-one-server");
    let mut c = p.client();
    let mut bytes = Vec::new();
    for id in 1..=4 {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "result", "arguments": {"status": "fail", "summary": format!("call {id}")}}});
        bytes.extend(serde_json::to_vec(&line).unwrap());
        bytes.push(b'\n');
    }
    c.write(&bytes);
    let mut accepted = 0;
    for id in 1..=4 {
        let (text, err) = tool_text(&c.wait_for(id));
        if !err {
            assert_eq!(text, "accepted");
            accepted += 1;
        } else {
            assert_eq!(text, "refused: the step is not open");
        }
    }
    assert_eq!(accepted, 1);
    c.finish();
    assert_eq!(p.step_results().len(), 1);
    assert_eq!(p.refused().len(), 3);
}

#[test]
fn a_cancelled_result_is_neither_accepted_nor_answered() {
    let p = Port::new("mcp-cancel");
    let mut c = p.client();
    // Hold the append lock so the call waits inside its append.
    let held = std::fs::OpenOptions::new().read(true).write(true).open(p.h.paths.events()).unwrap();
    held.lock().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "result", "arguments": {"status": "fail", "summary": "s"}}}));
    std::thread::sleep(Duration::from_millis(300));
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1, "reason": "timeout"}}));
    std::thread::sleep(Duration::from_millis(300));
    held.unlock().unwrap();
    let pong = c.request(2, "ping", json!({}));
    assert_eq!(pong["result"], json!({}));
    let (exit, seen) = c.finish();
    assert_eq!(exit, Some(0));
    assert!(seen.iter().all(|v| v["id"] != 1), "no reply to the cancelled call: {seen:?}");
    assert!(p.step_results().is_empty(), "not accepted");
    assert!(p.h.fold().open.is_some());
    assert_eq!(p.refused()[0]["reason"], "the call was cancelled");
}

#[test]
fn tools_list_is_pinned() {
    let p = Port::new("mcp-tools");
    let mut c = p.client();
    let r = c.request(1, "tools/list", json!({}));
    c.finish();
    let mut bytes = serde_json::to_vec_pretty(&r["result"]).unwrap();
    bytes.push(b'\n');
    check_fixture("golden/mcp/tools-list.json", &bytes);
}

#[test]
fn server_without_a_step_environment_exits_2() {
    let out =
        Command::new(env!("CARGO_BIN_EXE_lanefactory")).arg("mcp-server").env_clear().env("LANEFACTORY_HOME", "/state").stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("LANEFACTORY_BUILD is not set"));
}

#[test]
fn hook_result_ignores_other_tools_and_bad_input() {
    let accepted = json!({"result": {"content": [{"type": "text", "text": "accepted"}]}});
    let mut brief_call: Value = serde_json::from_slice(&envelope(&json!({}), &accepted)).unwrap();
    brief_call["tool_name"] = json!("mcp__lane__brief");
    for input in [serde_json::to_vec(&brief_call).unwrap(), b"".to_vec(), b"{\"tool_name\":".to_vec()] {
        assert_eq!(hook(&input), (Some(0), String::new()));
    }
}

/// Contract section 7 open item (c), measured in M1.5 (CLI 2.1.352): a refused `result`
/// does not fire `PostToolUse` at all; the runtime sends `PostToolUseFailure` with an
/// `error` string and no `tool_response`. Given that input anyway, the hook prints nothing.
#[test]
fn hook_result_ignores_the_measured_refused_result_input() {
    let input = std::fs::read(fixture("hook/posttoolusefailure-refused-result.json")).unwrap();
    let v: Value = serde_json::from_slice(&input).unwrap();
    assert_eq!(v["hook_event_name"], "PostToolUseFailure");
    assert!(v.get("tool_response").is_none());
    assert!(v["error"].as_str().unwrap().starts_with("refused: "));
    assert_eq!(hook(&input), (Some(0), String::new()));
}
