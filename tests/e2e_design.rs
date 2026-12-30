//! A design step end to end (M2 task 2): the binary with the lane script
//! `tests/fixtures/lanes/design.py` (a design, a change, the tests) and the fake runtime. The
//! design session's draft is refused by the lint once and accepted corrected; the note is
//! stored as `design.md` in the step folder and reaches the implement brief whole with its
//! files; a blocked design keeps its draft and ends the build with exit 3.

mod common;

use common::git;
use common::world::*;
use lanefactory::design::{BLOCKED_DRAFT, DRAFT_PATH};
use serde_json::{Value, json};

/// The fake session line that writes `lines` to the draft path in the worktree.
fn write_draft(lines: &[&str]) -> String {
    let quoted: Vec<String> = lines.iter().map(|l| format!("'{l}'")).collect();
    format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {DRAFT_PATH}", quoted.join(" "))
}

const NOTE: &[&str] = &[
    "## Problem",
    "Requests fail on a flaky network.",
    "",
    "## Approach",
    "Retry three times.",
    "",
    "## Files",
    "- README",
    "- src/retry.rs (new)",
    "",
    "## Acceptance",
    "- a request is tried three times",
    "",
    "## Out of scope",
    "Backoff.",
];

fn note_text() -> String {
    NOTE.iter().map(|l| format!("{l}\n")).collect()
}

/// `start-build` on the design test lane: (build id, final line).
fn start(w: &World, exit: i32) -> (String, Value) {
    finished(&w.run(&["start-build", "Add retry", "--lane", &w.fixture_lane("design.py"), "--json"]), exit)
}

fn opened_blocks(events: &[Value]) -> Vec<&str> {
    events.iter().filter(|e| e["kind"] == "step.opened").map(|e| e["data"]["block"].as_str().unwrap()).collect()
}

#[test]
fn design_then_implement_verify_record_passes_with_the_note_in_the_implement_brief() {
    let w = World::new("e2e-design", "[[tests]]\nrun = [\"true\"]\n");
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    // First draft: no Approach heading, refused by the lint; then the corrected one.
    let bad: Vec<&str> = NOTE.iter().copied().filter(|l| !l.starts_with("## Approach")).collect();
    design.push(write_draft(&bad));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    design.push(write_draft(NOTE));
    design.push(call(3, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    w.script("03-implement-a1", &ok_session());

    let (id, fin) = start(&w, 0);
    assert_eq!((fin["outcome"].as_str(), fin["lane"].as_str(), fin["verify"].as_str()), (Some("pass"), Some("design.py"), Some("full")));
    let events = w.log(&id);
    assert_eq!(opened_blocks(&events), ["setup", "design", "implement", "verify", "record"]);
    let opened = events.iter().find(|e| e["kind"] == "step.opened" && e["data"]["block"] == "design").unwrap();
    assert_eq!((opened["data"]["type"].as_str(), opened["data"]["runs_as"].as_str()), (Some("author"), Some("session")));

    let b = w.build(&id);
    let note = note_text();
    let stored = "steps/02-design-a1/design.md";
    assert_eq!(std::fs::read_to_string(b.join(stored)).unwrap(), note);
    let result = events.iter().find(|e| e["kind"] == "step.result" && e["data"]["block"] == "design").unwrap();
    let d = &result["data"];
    assert_eq!((d["verdict"].as_str(), d["by"].as_str()), (Some("ok"), Some("mcp")));
    assert_eq!(d["artifacts"], json!([{"kind": "note", "path": stored, "sha256": lanefactory::sha256::hex(note.as_bytes()), "snapshot": null}]));
    let refused = std::fs::read_to_string(b.join("steps/02-design-a1/refused.jsonl")).unwrap();
    assert_eq!(refused.lines().count(), 1);
    assert!(refused.contains("no `## Approach` heading line"), "{refused}");

    // The design session ran on the author class, the implement session on the worker.
    let sessions: Vec<&Value> = events.iter().filter(|e| e["kind"] == "session.started").collect();
    assert_eq!(sessions.len(), 2);
    let setup = events.iter().find(|e| e["kind"] == "step.result" && e["data"]["block"] == "setup").unwrap();
    assert_eq!(sessions[0]["data"]["definition"], setup["data"]["definitions"]["author"]);
    assert_eq!(sessions[1]["data"]["definition"], setup["data"]["definitions"]["worker"]);

    let design_brief = std::fs::read_to_string(b.join("steps/02-design-a1/brief.md")).unwrap();
    assert!(design_brief.starts_with(&format!("# Role\n\n{}", lanefactory::texts::ROLE_DESIGN)));
    assert!(design_brief.ends_with(lanefactory::brief::DESIGN_ENDING));
    assert!(!design_brief.contains("# Design\n") && !design_brief.contains("# Draft"));
    let brief = std::fs::read_to_string(b.join("steps/03-implement-a1/brief.md")).unwrap();
    let heads: Vec<&str> = brief.lines().filter(|l| l.starts_with("# ")).collect();
    assert_eq!(heads, ["# Role", "# Goal", "# Design", "# Files", "# Worktree", "# Ending"]);
    assert!(brief.contains(&format!("(stored at {}):\n\n```markdown\n{note}```\n", b.join(stored).display())));
    assert!(brief.contains("- README: 1 line\n- src/retry.rs: new\n"));
    assert!(brief.ends_with(&format!("{}{}", lanefactory::brief::ENDING, lanefactory::brief::ENDING_UNCHANGED)));

    let wt = w.root().join("worktrees").join(&id);
    assert!(!wt.join(DRAFT_PATH).exists(), "the draft left the worktree");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

#[test]
fn a_blocked_design_keeps_its_draft_and_ends_blocked() {
    let w = World::new("e2e-design-blocked", "[[tests]]\nrun = [\"true\"]\n");
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    design.push(write_draft(&["## Problem", "Half done."]));
    let q = "Should the retry count be configurable?";
    design.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": q})));
    w.script("02-design-a1", &design);

    let (id, fin) = start(&w, 3);
    assert_eq!((fin["outcome"].as_str(), fin["question"].as_str()), (Some("blocked"), Some(q)));
    let events = w.log(&id);
    assert_eq!(opened_blocks(&events), ["setup", "design", "record"]);
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["origin"]["block"], "design");
    let b = w.build(&id);
    assert_eq!(std::fs::read_to_string(b.join("steps/02-design-a1").join(BLOCKED_DRAFT)).unwrap(), "## Problem\nHalf done.\n");
    assert!(!b.join("steps/02-design-a1/design.md").exists());
    assert!(!w.root().join("worktrees").join(&id).join(DRAFT_PATH).exists());
}
