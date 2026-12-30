//! The `direct` lane end to end with the fake runtime: change and test, up to four times, and no
//! review; a commit adding a cache file is refused at `result` and the amended commit passes.

mod common;

use common::git;
use common::world::*;
use serde_json::{Value, json};

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";

fn start(w: &World) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", "direct", "--json"])
}

/// Two rejected changes, then one that passes: three sessions, no review, `review: none`.
#[test]
fn a_direct_build_is_repaired_until_the_tests_pass_and_has_no_review() {
    let w = World::new("e2e-direct-ok", "[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a3 retry.txt\"]\n");
    w.script("default", &ok_session());
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["lane"].as_str(), v["review"].as_str()), (Some("pass"), Some("direct"), Some("none")));
    let events = w.log(&id);
    let steps = ["setup#1 ok", "implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 rejected", "implement#3 ok", "verify#3 ok", "record#1 ok"];
    assert_eq!(closed(&events), steps);
    let sessions: Vec<&Value> = events.iter().filter(|e| e["kind"] == "session.started").map(|e| &e["data"]["block"]).collect();
    assert_eq!(sessions, ["implement"; 3], "no review session");
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Review: none\n"), "{handoff}");
}

#[test]
fn a_direct_build_gives_up_after_four_attempts() {
    let w = World::new("e2e-direct-cap", "[[tests]]\nrun = [\"false\"]\n");
    w.script("default", &ok_session());
    let (id, v) = finished(&start(&w), 1);
    assert_eq!((v["outcome"].as_str(), &v["limit_kind"]), (Some("fail"), &Value::Null));
    let events = w.log(&id);
    assert_eq!(kinds(&events).iter().filter(|k| **k == "session.started").count(), 4);
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["origin"]["reason"], "four attempts without passing tests");
}

/// D50 inside a real build: the implement session commits a `.pyc`, its `result` is refused
/// with the fix to make, and the same session amends the commit and is accepted.
#[test]
fn a_cache_file_is_refused_at_result_and_the_amended_commit_passes() {
    let w = World::new("e2e-direct-cache", TESTS);
    w.script("default", &ok_session());
    let git_id = "git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false";
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(format!(
        "!mkdir -p pkg/__pycache__ && echo x > pkg/__pycache__/m.cpython-312.pyc && echo try > retry.txt && git add -A && {git_id} commit -q -m retry"
    ));
    s.push(call(2, "result", json!({"status": "ok", "summary": "retry", "commit": "@HEAD@"})));
    s.push(format!("!git rm -q -r --cached pkg && rm -r pkg && {git_id} commit -q --amend -m retry"));
    s.push(call(3, "result", json!({"status": "ok", "summary": "retry", "commit": "@HEAD@"})));
    w.script("02-implement-a1", &s);
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("none")));
    let refused = std::fs::read_to_string(w.build(&id).join("steps/02-implement-a1/refused.jsonl")).unwrap();
    let reasons: Vec<String> = refused.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["reason"].as_str().unwrap().to_string()).collect();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(reasons[0].starts_with("the commit adds cache files (pkg/__pycache__/m.cpython-312.pyc); remove them"), "{}", reasons[0]);
    let wt = w.root().join("worktrees").join(&id);
    let tree = git(&wt, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(!tree.contains(".pyc"), "{tree}");
}
