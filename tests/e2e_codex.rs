//! Builds with a class on Codex, end to end on the fake runtimes: a Claude Code worker with
//! a Codex reviewer through the feature lane and both forms of `show-build`; every class on
//! Codex; a reviewer that ends without a result; a missing and a logged-out Codex CLI.

mod common;

use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const REVIEWER: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n[classes.reviewer]\nruntime = \"codex\"\n";

/// A feature-lane world: the design and review sessions scripted, the others commit.
fn world(tag: &str, profile: &str) -> World {
    let w = World::new(tag, profile);
    let note = "## Problem\\n\\nx\\n\\n## Approach\\n\\nx\\n\\n## Files\\n\\n- README\\n- retry.txt (new)\\n\\n\
                ## Acceptance\\n\\n- x\\n\\n## Out of scope\\n\\nx\\n";
    let mut design = initialize();
    design.push(format!("!mkdir -p .lanefactory && printf '{note}' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    let mut review = initialize();
    review.push(call(1, "brief", json!({})));
    review.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": []})));
    w.script("05-review-a1", &review);
    w.script("default", &ok_session());
    w
}

fn start(w: &World) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", "feature", "--json"])
}

/// (block, runtime, model, effort) of every session.
fn launches(events: &[Value]) -> Vec<[&str; 4]> {
    events.iter().filter(|e| e["kind"] == "session.started").map(|e| ["block", "runtime", "model", "effort"].map(|k| e["data"][k].as_str().unwrap())).collect()
}

fn argv(w: &World, id: &str, step: &str) -> Vec<String> {
    let bytes = std::fs::read(w.build(id).join("steps").join(step).join("argv.json")).unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    v["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
}

fn setup_reason(w: &World, id: &str) -> String {
    let events = w.log(id);
    let r = events.iter().find(|e| e["kind"] == "step.result" && e["data"]["block"] == "setup").unwrap();
    assert_eq!(r["data"]["verdict"], "failed");
    r["data"]["reason"].as_str().unwrap().to_string()
}

#[test]
fn a_claude_worker_with_a_codex_reviewer() {
    let w = world("e2e-codex-review", REVIEWER);
    w.codex(true);
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    assert_eq!(
        launches(&w.log(&id)),
        [["design", "claude-code", "fable", "medium"], ["implement", "claude-code", "opus", "medium"], ["review", "codex", "gpt-6.3-astra", "medium"],]
    );
    let review = argv(&w, &id, "05-review-a1");
    assert!(review.windows(2).any(|a| a == ["-s", "read-only"]) && !review.contains(&"--add-dir".to_string()), "{review:?}");
    // The Codex-only variable reaches no Claude Code launch file.
    let mcp = std::fs::read_to_string(w.build(&id).join("steps/03-implement-a1/mcp.json")).unwrap();
    assert!(mcp.contains("LANEFACTORY_TOKEN") && !mcp.contains("LANEFACTORY_INSTRUCTIONS"), "{mcp}");
    let replies = std::fs::read_to_string(w.path("mcp.out")).unwrap();
    assert_eq!(replies.lines().filter(|l| l.contains("\"instructions\"")).count(), 1, "the reviewer's server only");

    let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    let sessions = shown["cache"]["sessions"].as_array().unwrap();
    // The replayed Claude Code stream is the same in both of its sessions, so its usage
    // counts once, for the design session.
    let (design, review) = (&sessions[0], &sessions[2]);
    assert_eq!(design["requests"], 2);
    assert!(design["first_request"].is_object());
    for k in ["requests", "first_request"] {
        assert_eq!(review.get(k), Some(&Value::Null), "{k}");
    }
    assert_eq!(review["totals"], json!({"input": 200, "cache_read": 800, "cache_write": 50, "output": 70}));
    assert_eq!((review["output_final"].as_u64(), review["model"].as_str()), (Some(70), Some("gpt-6.3-astra")));

    let text = stdout(&w.run(&["show-build", &id]));
    let line = text.lines().find(|l| l.starts_with("cache: review a1")).unwrap();
    let want = "cache: review a1 session 0199a213 (gpt-6.3-astra medium): totals input 200 read 800 write 50 output 70; gap ";
    assert!(line.starts_with(want), "{line}");
    assert!(!line.contains("request") && !line.contains("no usage recorded"), "{line}");
    let line = text.lines().find(|l| l.starts_with("cache: design a1")).unwrap();
    assert!(line.contains(": first request read 0 write 3553; totals ") && line.contains(" in 2 requests; gap "), "{line}");
}

#[test]
fn every_class_on_codex() {
    let classes: String = ["worker", "author", "reviewer", "scout"].map(|c| format!("[classes.{c}]\nruntime = \"codex\"\n")).concat();
    let w = world("e2e-codex-all", &format!("[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n{classes}"));
    w.codex(true);
    // Claude Code is not needed.
    std::fs::remove_file(w.path("bin/claude")).unwrap();
    let (id, v) = finished(&start(&w), 0);
    assert_eq!(v["outcome"], "pass");
    assert_eq!(
        launches(&w.log(&id)).iter().map(|l| (l[0], l[1], l[3])).collect::<Vec<_>>(),
        [("design", "codex", "high"), ("implement", "codex", "medium"), ("review", "codex", "medium"),]
    );
    // Both write sandboxes name the repository's git folder and the worktree's own.
    let common = w.repo().join(".git").canonicalize().unwrap();
    let own = common.join("worktrees").join(&id);
    let write = ["-s", "workspace-write", "--add-dir", common.to_str().unwrap(), "--add-dir", own.to_str().unwrap()];
    for step in ["02-design-a1", "03-implement-a1"] {
        let a = argv(&w, &id, step);
        assert!(a.windows(write.len()).any(|x| x == write), "{step}: {a:?}");
    }
}

/// What the environment file exports with the driver's own value reaches a Codex session; a
/// driver variable it does not name does not.
#[test]
fn an_export_with_the_drivers_own_value_reaches_a_codex_session() {
    let w = world("e2e-codex-env", REVIEWER);
    w.codex(true);
    // The review is the last session, so its record is the one that stays.
    let rec = w.path("rec");
    std::fs::create_dir_all(&rec).unwrap();
    w.write_env_file("env.sh", &format!("export FAKE_RECORD=\"{}\"\nexport XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/elsewhere}}\"\n", rec.display()));
    let mut c = w.cmd(&w.repo(), &["start-build", "Add retry", "--lane", "feature", "--json"]);
    let o = c.env("XDG_RUNTIME_DIR", "/run/lf-probe").env("XDG_DATA_HOME", "/lf-unnamed").output().unwrap();
    let (id, _) = finished(&o, 0);
    assert_eq!(launches(&w.log(&id)).last().unwrap()[..2], ["review", "codex"]);
    let args = std::fs::read_to_string(rec.join("args")).unwrap();
    assert!(args.lines().any(|l| l == "read-only"), "the record is the Codex session's: {args}");
    let session = std::fs::read_to_string(rec.join("env")).unwrap();
    assert!(session.lines().any(|l| l == "XDG_RUNTIME_DIR=/run/lf-probe"), "{session}");
    assert!(!session.contains("XDG_DATA_HOME") && !session.contains("/lf-unnamed"), "{session}");
    for name in ["MSBUILDDISABLENODEREUSE=1", "UseSharedCompilation=false", "GRADLE_OPTS=-Dorg.gradle.daemon=false", "PYTEST_XDIST_AUTO_NUM_WORKERS="] {
        assert!(session.lines().any(|l| l.starts_with(name)), "{name}: {session}");
    }
}

/// The review session ends without a result twice: `no-result`, one rerun, then a
/// stop, as on Claude Code. A plain `resume-build` builds the same launch from the log.
#[test]
fn a_codex_session_without_a_result_and_a_resume() {
    let w = world("e2e-codex-silent", REVIEWER);
    w.codex(true);
    let script = std::fs::read_to_string(w.path("scripts/05-review-a1")).unwrap();
    for step in ["05-review-a1", "06-review-a2"] {
        w.script(step, &initialize());
    }
    std::fs::write(w.path("scripts/default"), script).unwrap();
    w.script("03-implement-a1", &ok_session());
    let (id, v) = finished(&start(&w), 1);
    assert_eq!(v["outcome"], Value::Null);
    let events = w.log(&id);
    let closed: Vec<&Value> = events.iter().filter(|e| e["kind"] == "step.interrupted").map(|e| &e["data"]).collect();
    assert_eq!(closed.len(), 2);
    assert!(closed.iter().all(|d| d["block"] == "review" && d["reason"] == "no-result"), "{closed:?}");

    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(v["outcome"], "pass", "{v}");
    assert_eq!(launches(&w.log(&id)).last().unwrap()[..2], ["review", "codex"]);
}

#[test]
fn a_missing_codex_cli() {
    // With an environment file setup looks it up; without one start-build refuses.
    let w = world("e2e-codex-missing", REVIEWER);
    let (id, v) = finished(&start(&w), 1);
    assert_eq!(v["outcome"], "fail");
    assert_eq!(setup_reason(&w, &id), "runtime codex not found on PATH");

    let w = World::new("e2e-codex-missing-path", "");
    let classes = ["worker", "author", "reviewer", "scout"].map(|c| format!("[classes.{c}]\nruntime = \"codex\"\n")).concat();
    w.commit_profile(&format!("[[tests]]\nrun = [\"true\"]\n{classes}"));
    let o = w.run(&["start-build", "Add retry"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("runtime codex not found on PATH"), "{}", stderr(&o));
    assert!(w.build_dirs().is_empty());
}

#[test]
fn a_logged_out_codex_fails_setup() {
    let w = world("e2e-codex-login", REVIEWER);
    w.codex(false);
    let (id, v) = finished(&start(&w), 1);
    assert_eq!(v["outcome"], "fail");
    assert_eq!(setup_reason(&w, &id), "codex is not logged in");
    assert!(launches(&w.log(&id)).is_empty(), "no session was started");
}
