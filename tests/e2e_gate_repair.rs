//! Gate repairs end to end (M2 contract section 7; tests 6 and 7) through the built binary
//! with the fake runtime: a failing `cargo` gate's digest in the repair brief, and a gate
//! that leaves only untracked files going to repair and passing after the
//! repair removes them. The tracked-change case, which still fails the build, is the
//! `worktree-changed` row of `tests/e2e_start.rs`.

mod common;

use common::fixture;
use common::world::*;
use serde_json::{Value, json};

fn records(events: &[Value]) -> Vec<&Value> {
    events.iter().filter(|e| e["kind"] == "verify.recorded").map(|e| &e["data"]).collect()
}

/// A repair session: runs `fix` in the worktree, then commits and reports `ok`.
fn fixing_session(fix: &str) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(format!("!{fix}"));
    s.push(COMMIT.into());
    s.push(call(2, "result", json!({"status": "ok", "summary": "fixed", "commit": "@HEAD@"})));
    s
}

#[test]
fn test_6_the_repair_brief_carries_the_cargo_digest() {
    let out = fixture("digest/cargo-test-failure.out");
    let tests =
        format!("[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a2 retry.txt || {{ cat '{}'; exit 101; }}\"]\nkind = \"cargo\"\n", out.display());
    let w = World::new("e2e-digest", &tests);
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    let recs = records(&events);
    assert_eq!(recs.len(), 2);
    let entry = &recs[0]["gates"][0];
    assert_eq!((entry["result"].as_str(), entry["reason"].as_str()), (Some("fail"), Some("exit")));
    assert_eq!(entry["digest"], "steps/03-verify-a1/gates/0-tests.digest.md");
    assert_eq!(recs[1]["gates"][0]["digest"], Value::Null, "a passing entry has no digest");
    let build = w.build(&id);
    let digest = std::fs::read_to_string(build.join("steps/03-verify-a1/gates/0-tests.digest.md")).unwrap();
    assert_eq!(digest, std::fs::read_to_string(fixture("golden/digest/cargo-test-failure.md")).unwrap());

    let brief = std::fs::read_to_string(build.join("steps/04-implement-a2/brief.md")).unwrap();
    let repair = &brief[brief.find("# Repair").expect("a repair section")..brief.find("# Worktree").unwrap()];
    assert!(repair.contains(&format!("```text\n{digest}```\n")), "{repair}");
    assert!(repair.contains("1. tests::subtracts | src/lib.rs:21\n"), "{repair}");
    let (d, t) = (repair.find("RESULT: fail exit 101").unwrap(), repair.find("test tests::adds ... ok").unwrap());
    assert!(d < t, "the digest comes before the raw tail");
    assert!(repair.contains(&format!("The whole output is in {}.", build.join("steps/03-verify-a1/gates/0-tests.out").display())), "{repair}");
}

#[test]
fn test_7_untracked_files_left_by_a_gate_go_to_repair_and_pass_after_the_fix() {
    let w = World::new("e2e-untracked", "[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a2 retry.txt || touch stray.txt\"]\n");
    w.script("default", &ok_session());
    w.script("04-implement-a2", &fixing_session("rm stray.txt"));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    let events = w.log(&id);
    let recs = records(&events);
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0]["verdict"], "rejected");
    let entry = &recs[0]["gates"][0];
    assert_eq!((entry["result"].as_str(), entry["reason"].as_str(), entry["exit"].as_i64()), (Some("fail"), Some("worktree-changed"), Some(0)));
    assert_eq!(recs[1]["verdict"], "ok");
    let repair = events.iter().find(|e| e["kind"] == "step.opened" && e["data"]["attempt"] == 2).unwrap();
    assert_eq!(repair["data"]["repair_of"], json!({"block": "verify", "attempt": 1}));

    let build = w.build(&id);
    let digest = std::fs::read_to_string(build.join(entry["digest"].as_str().unwrap())).unwrap();
    assert_eq!(digest, "RESULT: fail exit 0 (worktree-changed)\nUNTRACKED: 1\n- stray.txt\n");
    let brief = std::fs::read_to_string(build.join("steps/04-implement-a2/brief.md")).unwrap();
    assert!(brief.contains("exited with code 0, and it left new untracked files in the worktree."), "{brief}");
    assert!(brief.contains("- stray.txt\n") && brief.contains("add them to `.gitignore`"), "{brief}");
}
