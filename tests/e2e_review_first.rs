//! D92 end to end on the fake runtime: with `quick_check` in the profile a change is reviewed
//! before the full tests run on it, in the lane `feature` and in `accepted`; without it the tests
//! come first. In either order a pass needs both on the final commit, whatever the lane does.

mod common;

use common::world::*;
use lanefactory::driver::Point;
use serde_json::Value;

/// A command that says so if anything ran it.
const QUICK: &str = "quick_check = [\"sh\", \"-c\", \"touch quick-check-ran\"]\n";
const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
/// Rejects the state with exactly one line in `retry.txt`: a line per change session.
const NOT_ONE: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 1\"]\n";
const NOT_TWO: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 2\"]\n";
const REJECTS: &str = "[[tests]]\nrun = [\"false\"]\n";

fn world(tag: &str, key: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    if !key.is_empty() {
        w.commit_tests(&format!("{key}{tests}"));
    }
    w.script("default", &ok_session());
    w.sessions_of("design", &design_session());
    w.sessions_of("review", &review_session(&[]));
    w
}

/// The review of attempt `attempt` rejects, whichever step it is.
fn rejects(w: &World, attempt: u32) {
    for n in 2..40 {
        w.script(&format!("{n:02}-review-a{attempt}"), &review_session(&[("blocking", "a bad name")]));
    }
}

fn feature(w: &World, exit: i32) -> (String, Value) {
    finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), exit)
}

/// The closed steps between the design and the record step.
fn went(w: &World, id: &str) -> Vec<String> {
    closed(&w.log(id)).into_iter().filter(|c| !["setup", "design", "record"].contains(&c.split('#').next().unwrap())).collect()
}

fn brief(w: &World, id: &str, step: &str) -> String {
    let steps = w.build(id).join("steps");
    let dir = std::fs::read_dir(&steps).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    let dir = dir.into_iter().find(|d| d.ends_with(&format!("-{step}"))).unwrap_or_else(|| panic!("no step {step}"));
    std::fs::read_to_string(steps.join(dir).join("brief.md")).unwrap()
}

/// The commit the change step `attempt` made.
fn commit(w: &World, id: &str, attempt: u64) -> String {
    let log = w.log(id);
    let is = |e: &&Value| e["kind"] == "step.result" && e["data"]["block"] == "implement" && e["data"]["attempt"] == attempt;
    commit_of(&log.iter().find(is).unwrap()["data"]).to_string()
}

fn part<'a>(brief: &'a str, from: &str, to: &str) -> &'a str {
    let rest = brief.split_once(&format!("\n# {from}\n")).unwrap_or_else(|| panic!("no {from}: {brief}")).1;
    rest.split_once(&format!("\n# {to}")).unwrap().0
}

#[test]
fn an_accepted_change_is_tested_and_passes() {
    let w = world("first-pass", QUICK, GATE);
    let (id, v) = feature(&w, 0);
    assert_eq!(went(&w, &id), ["implement#1 ok", "review#1 ok", "verify#1 ok"]);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["review"].as_str()), (Some("pass"), Some("full"), Some("ok")));
    assert!(v.get("head_tests").is_none(), "{v}");
    let log = w.log(&id);
    assert_eq!(log[0]["data"]["review_first"], true);
    let review = brief(&w, &id, "review-a1");
    assert!(!review.contains("already passed"), "{review}");
    for words in ["only after a review that accepts", "A missing test run is not a finding", "you may run a single test"] {
        assert!(review.contains(words), "{words}\n{review}");
    }
    let change = brief(&w, &id, "implement-a1");
    assert!(part(&change, "Quick check", "Worktree").contains("runs the full tests after the review accepts it"), "{change}");
    // The command is the worker's: nothing ran it, and the records do not speak of it.
    let records = std::fs::read_to_string(w.build(&id).join("events.jsonl")).unwrap() + &std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(!records.contains("quick"), "{records}");
}

#[test]
fn a_rejected_review_costs_no_test_run() {
    let w = world("first-rejected", QUICK, GATE);
    rejects(&w, 1);
    let (id, _) = feature(&w, 0);
    assert_eq!(went(&w, &id), ["implement#1 ok", "review#1 rejected", "implement#2 ok", "review#2 ok", "verify#1 ok"]);
    assert_eq!(kinds(&w.log(&id)).iter().filter(|k| **k == "verify.recorded").count(), 1);
}

/// The tests reject what the review accepted, after a round the review rejected and before two
/// more: only the reviews count as rounds, and the briefs show both sides.
#[test]
fn failed_tests_after_an_accepted_review_lead_to_a_new_review_and_new_tests() {
    let w = world("first-tests-fail", QUICK, NOT_TWO);
    rejects(&w, 1);
    rejects(&w, 3);
    let (id, v) = feature(&w, 0);
    assert_eq!(v["outcome"], "pass");
    let want = [
        "implement#1 ok",
        "review#1 rejected",
        "implement#2 ok",
        "review#2 ok",
        "verify#1 rejected",
        "implement#3 ok",
        "review#3 rejected",
        "implement#4 ok",
        "review#4 ok",
        "verify#2 ok",
    ];
    assert_eq!(went(&w, &id), want);

    let (x, next) = (commit(&w, &id, 2), commit(&w, &id, 3));
    let repair = brief(&w, &id, "implement-a3");
    let section = part(&repair, "Repair", "Quick check");
    for words in
        ["rejected by the `tests` gate".to_string(), format!("The review (step review attempt 2) had accepted commit {x} before these tests ran on it")]
    {
        assert!(section.contains(&words), "{words}\n{section}");
    }
    let review = brief(&w, &id, "review-a3");
    let gates = part(&review, "Gates", "Diff");
    for words in [
        format!("The previous review (step review attempt 2) accepted commit {x}. The full tests then failed on that commit"),
        ": fail in ".into(),
        "gates/0-tests.out".into(),
        "A missing test run is not a finding".into(),
    ] {
        assert!(gates.contains(&words), "{words}\n{gates}");
    }
    let diff = part(&review, "Diff", "Worktree");
    assert!(diff.contains(&format!("{x}..{next}")) && diff.contains("\nWhole change: git diff --no-ext-diff --no-color --no-textconv "), "{diff}");
    assert!(!review.contains("# Earlier findings"), "the review that accepted settled them: {review}");
    // A round after that one is about its own findings again.
    let last = brief(&w, &id, "review-a4");
    assert!(last.contains("(step review attempt 3) rejected commit") && !last.contains("tests then failed"), "{last}");
}

#[test]
fn a_build_that_ends_at_the_review_limit_says_that_the_tests_did_not_run() {
    let w = world("first-limit", QUICK, GATE);
    (1..=3).for_each(|a| rejects(&w, a));
    let (id, v) = feature(&w, 1);
    assert_eq!(went(&w, &id).last().unwrap(), "review#3 rejected");
    assert!(!kinds(&w.log(&id)).contains(&"verify.recorded"));
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["head_tests"].as_str()), (Some("fail"), Some("none"), Some("none")));
    let head = commit(&w, &id, 3);
    let line = format!("@ {0}\ntests: none (the full tests did not run on {0})\n", &head[..12]);
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains(&line), "{shown}");
    let json: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(json["head_tests"], "none");
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Review: rejected\n- Tests: none (the full tests did not run on the head commit)\n"), "{handoff}");
    // The human form of the line `start-build` prints.
    let w = world("first-limit-human", QUICK, GATE);
    (1..=3).for_each(|a| rejects(&w, a));
    let o = w.run(&["start-build", "Add retry", "--lane", "feature"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("\ntests: none (the full tests did not run on "), "{}", stdout(&o));
}

/// The driver dies between the accepting review and the tests; the profile's key decides nothing
/// on the resume.
#[test]
fn a_build_stopped_between_review_and_tests_goes_on_with_the_tests() {
    let w = world("first-resume", QUICK, GATE);
    let reviewed = |p: Point| {
        let last = matches!(p, Point::Logged(_)).then(|| w.log(&w.only_build()).pop()).flatten();
        last.is_some_and(|e| e["kind"] == "step.result" && e["data"]["block"] == "review")
    };
    w.start_here("feature", Some(&reviewed), |_| {});
    let id = w.only_build();
    assert_eq!(went(&w, &id), ["implement#1 ok", "review#1 ok"]);
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    assert_eq!(went(&w, &id), ["implement#1 ok", "review#1 ok", "verify#1 ok"]);
}

/// A build an older lanefactory started has no `review_first` in its log: it keeps the tests first,
/// although its profile has `quick_check`.
#[test]
fn a_log_without_the_flag_goes_on_in_the_old_order() {
    let w = world("first-old-log", QUICK, GATE);
    let designing = |p: Point| {
        let last = matches!(p, Point::Logged(_)).then(|| w.log(&w.only_build()).pop()).flatten();
        last.is_some_and(|e| e["kind"] == "step.opened" && e["data"]["block"] == "design")
    };
    w.start_here("feature", Some(&designing), |_| {});
    let id = w.only_build();
    let file = w.build(&id).join("events.jsonl");
    let log = std::fs::read_to_string(&file).unwrap();
    assert_eq!(log.matches(r#","review_first":true"#).count(), 1);
    std::fs::write(&file, log.replace(r#","review_first":true"#, "")).unwrap();
    finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(went(&w, &id), ["implement#1 ok", "verify#1 ok", "review#1 ok"]);
    let review = brief(&w, &id, "review-a1");
    assert!(review.contains("The full test suite already passed on this commit"), "{review}");
    assert!(brief(&w, &id, "implement-a1").contains(lanefactory::brief::QUICK_CHECK_USE));
}

#[test]
fn without_the_key_the_tests_come_first() {
    let w = world("first-off", "", NOT_ONE);
    rejects(&w, 1);
    let (id, _) = feature(&w, 0);
    let want = ["implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 ok", "review#1 rejected", "implement#3 ok", "verify#3 ok", "review#2 ok"];
    assert_eq!(went(&w, &id), want);
    assert!(w.log(&id)[0]["data"].get("review_first").is_none());
    for step in ["implement-a1", "implement-a2", "implement-a3", "review-a1", "review-a2"] {
        let b = brief(&w, &id, step);
        for new in ["# Quick check", "after a review that accepts", "had accepted commit", "tests then failed", "after it accepts"] {
            assert!(!b.contains(new), "{step}: {new}");
        }
    }

    // At the review limit the tests have passed there, and nothing says otherwise.
    let w = world("first-off-limit", "", GATE);
    (1..=3).for_each(|a| rejects(&w, a));
    let (id, v) = feature(&w, 1);
    assert_eq!((v["verify"].as_str(), v.get("head_tests")), (Some("full"), None));
    assert!(!std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap().contains("- Tests:"));
}

/// `accepted` in the lane of someone else follows the build's order too.
#[test]
fn the_helper_accepted_follows_the_order_of_the_build() {
    let lane = "from lanefactory import accepted\ndef main(lane):\n    last = accepted(lane)\n    assert last.ok and last.call.startswith('review')\n    lane.finish()\n";
    let cases = [
        (QUICK, vec!["implement#1 ok", "review#1 ok", "verify#1 rejected", "implement#2 ok", "review#2 ok", "verify#2 ok"]),
        ("", vec!["implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 ok", "review#1 ok"]),
    ];
    in_parallel(&cases, |(key, want)| {
        let w = world("first-accepted", key, NOT_ONE);
        let id = w.build_to_the_end(&w.lane("lane.py", lane), false, 0);
        assert_eq!(went(&w, &id), *want, "{key}");
    });
}

/// What a pass needs is the engine's to enforce: a lane that leaves out the review or the tests of
/// the final commit does not get one, in either order.
#[test]
fn a_lane_that_skips_a_part_gets_no_pass() {
    let run = |key: &str, tests: &str, skip: &str, exit: i32| {
        let w = world("first-skips", key, tests);
        let o = w.run(&["start-build", "Add retry", "--lane", &w.fixture_lane("skips.py"), "--arg", &format!("skip={skip}"), "--json"]);
        assert_eq!(o.status.code(), Some(exit), "{key} {skip}: {}\n{}", stdout(&o), stderr(&o));
        let id = w.only_build();
        let passed = w.log(&id).iter().any(|e| e["kind"] == "outcome.set" && e["data"]["outcome"] == "pass");
        assert_eq!(passed, exit == 0, "{key} {skip}");
        (went(&w, &id), stdout(&o))
    };
    in_parallel(&[QUICK, ""], |key| {
        for skip in ["review", "review-of-final"] {
            let (_, out) = run(key, GATE, skip, 1);
            assert!(out.contains("no review of the final commit"), "{key} {skip}: {out}");
        }
        // The engine tests the final commit itself, and that decides.
        let (steps, _) = run(key, REJECTS, "tests", 1);
        assert_eq!(steps, ["implement#1 ok", "review#1 ok", "final-check#1 rejected"], "{key}");
        let (steps, _) = run(key, NOT_TWO, "tests-of-final", 1);
        assert_eq!(steps, ["implement#1 ok", "verify#1 ok", "implement#2 ok", "review#1 ok", "final-check#1 rejected"], "{key}");
        let (steps, _) = run(key, GATE, "tests", 0);
        assert_eq!(steps.last().unwrap(), "final-check#1 ok", "{key}");
    });
}
