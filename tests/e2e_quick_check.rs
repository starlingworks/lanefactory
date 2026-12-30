//! The profile's `quick_check` through a whole build with the fake runtime: the brief of every
//! change step names the command and no other brief does; lanefactory never runs it and says
//! nothing of it in the log or the handoff.

mod common;

use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::json;

const NOTE: &[&str] = &[
    "## Problem",
    "Requests fail on a flaky network.",
    "",
    "## Approach",
    "Retry three times.",
    "",
    "## Files",
    "- README",
    "- retry.txt (new)",
    "",
    "## Acceptance",
    "- a request is tried three times",
    "",
    "## Out of scope",
    "Backoff.",
];

/// Passes at the second change only.
const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a2 retry.txt\"]\n";

/// The design, first change, review and repair briefs of a passed `feature` build whose first
/// check fails, and its log and handoff. `key` is the profile's line for the command; with it the
/// review comes before the check (D92).
fn build(w: &World, key: &str) -> ([String; 4], String) {
    if !key.is_empty() {
        w.commit_tests(&format!("{key}{TESTS}"));
    }
    let note: Vec<String> = NOTE.iter().map(|l| format!("'{l}'")).collect();
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    design.push(format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {DRAFT_PATH}", note.join(" ")));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    w.script("default", &ok_session());
    let mut review = initialize();
    review.push(call(1, "brief", json!({})));
    review.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": []})));
    w.sessions_of("review", &review);

    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let read = |rel: &str| std::fs::read_to_string(w.build(&id).join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    let briefs = if key.is_empty() {
        ["02-design-a1", "03-implement-a1", "05-implement-a2", "07-review-a1"]
    } else {
        ["02-design-a1", "03-implement-a1", "06-implement-a2", "07-review-a2"]
    };
    let briefs = briefs.map(|s| read(&format!("steps/{s}/brief.md")));
    assert!(briefs[2].contains("\n# Repair\n"), "{}", briefs[2]);
    (briefs, read("events.jsonl") + &read("handoff.md"))
}

#[test]
fn every_change_brief_names_the_command_and_nothing_runs_it() {
    let w = World::new("e2e-quick-check", TESTS);
    let ran = w.path("quick-check-ran");
    let script = w.path("select-tests.sh");
    std::fs::write(&script, format!("touch '{}'\n", ran.display())).unwrap();
    let (briefs, records) = build(&w, &format!("quick_check = [\"sh\", \"{}\"]\n", script.display()));
    let command = format!("```json\n[\"sh\",\"{}\"]\n```\n", script.display());
    for brief in &briefs[1..3] {
        let section = brief.split_once("\n# Quick check\n").expect("the section").1.split_once("\n# Worktree\n").unwrap().0;
        assert!(section.contains(&command), "{section}");
    }
    for brief in [&briefs[0], &briefs[3]] {
        assert!(!brief.contains("Quick check") && !brief.contains("select-tests.sh"), "{brief}");
    }
    assert!(!records.contains("quick_check") && !records.contains("select-tests.sh"), "{records}");
    assert!(!ran.exists(), "lanefactory does not run the command");
}

#[test]
fn without_the_key_no_brief_has_the_section() {
    let w = World::new("e2e-no-quick-check", TESTS);
    let (briefs, _) = build(&w, "");
    assert!(briefs.iter().all(|b| !b.contains("Quick check")));
}
