//! The engine's own rules end to end on the fake runtimes, through the binary: what a pass
//! needs, with lane scripts that leave a part of it out, and sessions that end without a
//! result: the stop after two in a row, its plain resume, and the builds that a plain resume
//! does not continue. A pass without a review and without a waiver is the stop
//! `refused finish` in `tests/e2e_script.rs`.

mod common;

use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
const RED: &str = "[[tests]]\nrun = [\"false\"]\n";

/// A change and a pass that waives the review: the lane asks for no check.
const UNCHECKED: &str = "def main(lane):\n    lane.change('part')\n    lane.finish(review=False)\n";

/// `start-build` with the lane `text`: (build id, final line).
fn start(w: &World, text: &str, exit: i32) -> (String, Value) {
    let lane = w.lane("lane.py", text);
    finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), exit)
}

/// A plain `resume-build`: its final line.
fn resume(w: &World, id: &str, exit: i32) -> Value {
    finished(&w.run(&["resume-build", id, "--json"]), exit).1
}

fn world(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    w.script("default", &ok_session());
    w
}

#[test]
fn a_check_of_the_final_commit_under_any_label_is_enough_for_a_pass() {
    let w = world("rules-smoke", GATE);
    let lane = "def main(lane):\n    lane.change('part')\n    lane.check('smoke')\n    lane.check('smoke')\n    lane.finish(review=False)\n";
    let (id, v) = start(&w, lane, 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["review"].as_str()), (Some("pass"), Some("full"), Some("none")));
    // The lane's own check of the final commit counts; the engine makes none.
    assert_eq!(closed(&w.log(&id)), ["setup#1 ok", "part#1 ok", "smoke#1 ok", "smoke#2 ok", "record#1 ok"]);
    let uses: Vec<_> = w.log(&id).iter().filter(|e| e["data"]["block"] == "smoke" && e["kind"] == "step.opened").map(|e| e["data"]["use"].clone()).collect();
    assert_eq!(uses, [1, 2]);
}

#[test]
fn a_pass_without_a_check_is_checked_by_the_engine() {
    let w = world("rules-final-ok", GATE);
    let (id, v) = start(&w, UNCHECKED, 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["review"].as_str()), (Some("pass"), Some("full"), Some("none")));
    assert_eq!(closed(&w.log(&id)), ["setup#1 ok", "part#1 ok", "final-check#1 ok", "record#1 ok"]);

    let w = world("rules-final-red", RED);
    let (id, v) = start(&w, UNCHECKED, 1);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["review"].as_str()), (Some("fail"), Some("none"), Some("unreviewed")));
    let log = w.log(&id);
    assert_eq!(closed(&log), ["setup#1 ok", "part#1 ok", "final-check#1 rejected", "record#1 ok"]);
    let set = &log.iter().find(|e| e["kind"] == "outcome.set").unwrap()["data"];
    assert_eq!(set["origin"], json!({"block": "final-check", "attempt": 1, "verdict": "rejected", "reason": null}));

    // The driver died in the engine's check: the resume makes it again.
    let w = world("rules-final-lost", GATE);
    let (id, _) = start(&w, UNCHECKED, 0);
    cut(&w, &id, |l| l.contains("\"kind\":\"step.opened\"") && l.contains("final-check"));
    assert_eq!(resume(&w, &id, 0)["outcome"], "pass");
    assert_eq!(closed(&w.log(&id))[2..], ["final-check#1 driver-lost", "final-check#2 ok", "record#1 ok"]);
}

/// The log of `id` up to and with the first line that `at` accepts.
fn cut(w: &World, id: &str, at: impl Fn(&str) -> bool) {
    let path = w.build(id).join("events.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let n = text.lines().position(at).unwrap() + 1;
    std::fs::write(path, text.lines().take(n).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
}

/// With the ending in the log a resumed driver finishes it, whether the record step is open
/// or closed, and does not ask the script, which would raise by now.
#[test]
fn an_admitted_ending_is_finished_without_asking_the_script() {
    let w = world("rules-ending", GATE);
    let mark = w.path("mark");
    let raises = format!("import os\ndef main(lane):\n    if os.path.exists({mark:?}):\n        raise ValueError('asked again')\n");
    let (id, _) = start(&w, &UNCHECKED.replace("def main(lane):\n", &raises), 0);
    std::fs::write(&mark, "").unwrap();
    let log = w.build(&id).join("events.jsonl");
    let whole = std::fs::read(&log).unwrap();
    for closes in [false, true] {
        std::fs::write(&log, &whole).unwrap();
        let kind = if closes { "\"kind\":\"step.result\"" } else { "\"kind\":\"step.opened\"" };
        cut(&w, &id, |l| l.contains(kind) && l.contains("\"block\":\"record\""));
        let v = resume(&w, &id, 0);
        assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("none")), "closed {closes}");
    }
    // One event earlier there is no ending yet: the script is asked, and does raise.
    std::fs::write(&log, &whole).unwrap();
    cut(&w, &id, |l| l.contains("\"kind\":\"step.result\"") && l.contains("final-check"));
    let (_, error) = stopped(&w.run(&["resume-build", &id, "--json"]));
    assert!(error.contains("ValueError: asked again"), "{error}");
}

#[test]
fn a_skeleton_pass_says_review_none_everywhere() {
    let w = world("rules-none", GATE);
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("none")));
    let set = w.log(&id).into_iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["review"], "none");
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains("outcome: pass verify: full merge: none review: none holds: none\n"), "{shown}");
    let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(shown["review"], "none");
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Review: none\n"), "{handoff}");
}

/// The stop after two sessions without a result: no outcome, exit 1, `next:` the plain resume.
fn assert_stopped_after_two(o: &std::process::Output, step: &str, dir: &str) -> String {
    let (id, v) = finished(o, 1);
    assert_eq!((&v["outcome"], v["state"].as_str(), &v["question"]), (&Value::Null, Some("stopped"), &Value::Null), "{v}");
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));
    let said = format!("lanefactory: step {step} ended twice in a row without a result; see {dir}\n");
    assert!(stderr(o).contains(&said), "{}", stderr(o));
    id
}

#[test]
fn two_endings_without_a_result_stop_the_build_and_a_plain_resume_goes_on() {
    let w = world("rules-twice", GATE);
    for step in ["02-implement-a1", "03-implement-a2"] {
        w.script(step, &initialize());
    }
    let id = assert_stopped_after_two(&w.run(&["start-build", "Add retry", "--json"]), "implement", "steps/03-implement-a2");
    let log = w.log(&id);
    assert_eq!(closed(&log), ["setup#1 ok", "implement#1 no-result", "implement#2 no-result"]);
    assert_eq!(log.last().unwrap()["data"]["reason"], "error");
    let o = w.run(&["resume-build", &id, "--answer", "go on"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("has no question to answer"), "{}", stderr(&o));
    let (_, v) = finished(&w.run(&["resume-build", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let reopened = w.log(&id).into_iter().find(|e| e["kind"] == "reopened").unwrap();
    assert_eq!(reopened["data"], json!({"reason": "retry", "block": "implement", "answer": null, "after": null}));
}

/// A world whose feature builds have two reviewers.
fn review_world(tag: &str) -> World {
    let w = world(tag, &format!("{GATE}[[reviewers]]\nname = \"one\"\n\n[[reviewers]]\nname = \"two\"\n"));
    let note = "## Problem\\n\\nx\\n\\n## Approach\\n\\nx\\n\\n## Files\\n\\n- README\\n- retry.txt (new)\\n\\n\
                ## Acceptance\\n\\n- x\\n\\n## Out of scope\\n\\nx\\n";
    let mut design = initialize();
    design.push(format!("!mkdir -p .lanefactory && printf '{note}' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    w
}

fn review() -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": []})));
    s
}

#[test]
fn one_silent_reviewer_of_two_stops_the_build_the_same_way() {
    let w = review_world("rules-reviewers");
    for step in ["05-review-a1", "06-review-a2"] {
        w.script(&format!("{step}.one"), &review());
        w.script(&format!("{step}.two"), &initialize());
    }
    w.script("07-review-a3", &review());
    let id = assert_stopped_after_two(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), "review", "steps/06-review-a2");
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let started = w.log(&id).iter().filter(|e| e["kind"] == "session.started" && e["data"]["block"] == "review").count();
    assert_eq!(started, 6, "both reviewers, three times");
}

/// Refused with exit 2 and nothing written: a plain resume with `plain`, one with an answer
/// with `answered`.
fn refused(w: &World, id: &str, plain: &str, answered: &str) {
    let before = std::fs::read(w.build(id).join("events.jsonl")).unwrap();
    for (args, why) in [(&["resume-build", id][..], plain), (&["resume-build", id, "--answer", "go on"], answered)] {
        let o = w.run(args);
        assert_eq!(o.status.code(), Some(2), "{}", stdout(&o));
        assert!(stderr(&o).contains(why), "{args:?}: {}", stderr(&o));
    }
    assert_eq!(std::fs::read(w.build(id).join("events.jsonl")).unwrap(), before);
}

/// Sessions without a result count: below the session limit a plain resume goes on, at it the
/// build ends, and only a higher limit continues it.
#[test]
fn a_build_at_its_session_limit_needs_a_higher_one() {
    let w = World::new("rules-sessions", GATE);
    let id = without_results(&w, "3");
    let v = resume(&w, &id, 4);
    assert_eq!((v["outcome"].as_str(), v["limit_kind"].as_str()), (Some("limit"), Some("sessions")));
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id} --max-sessions N"), format!("lanefactory cancel-build {id}")]));
    assert_eq!(closed(&w.log(&id)).iter().filter(|c| c.ends_with(" no-result")).count(), 3);
    refused(&w, &id, "--max-sessions N with N above 3", "ended limit (sessions): its sessions are used up");
    w.script("default", &ok_session());
    let (_, v) = finished(&w.run(&["resume-build", &id, "--max-sessions", "4", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
}

#[test]
fn a_build_with_six_endings_at_one_call_is_not_continued_there() {
    let w = World::new("rules-six", GATE);
    let id = without_results(&w, "20");
    assert_eq!(resume(&w, &id, 1)["outcome"], Value::Null, "four endings");
    let v = resume(&w, &id, 4);
    assert_eq!((v["outcome"].as_str(), v["limit_kind"].as_str()), (Some("limit"), Some("no-result")));
    assert_eq!(v["next"], json!([format!("lanefactory cancel-build {id}")]));
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains(" limit: no-result\n"), "{shown}");
    assert_eq!(closed(&w.log(&id)).iter().filter(|c| c.ends_with(" no-result")).count(), 6);
    let why = format!(
        "build {id} ended limit (no-result): six sessions of implement ended without a result; \
         run lanefactory resume-build {id} --from implement"
    );
    refused(&w, &id, &why, &why);
}

/// A build with this session limit whose sessions give no result, stopped after two of them.
fn without_results(w: &World, sessions: &str) -> String {
    let lane = w.lane("lane.py", "def main(lane):\n    lane.change()\n    lane.check()\n    lane.finish(review=False)\n");
    finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--max-sessions", sessions, "--json"]), 1).0
}
