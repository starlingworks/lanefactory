//! Complete builds in log version 4, of a TOML lane and of a lane script.
//!
//! `tests/fixtures/v4-feature/`, a build of the TOML lane `feature`: the `events.jsonl` one real `start-build --lane feature` wrote with the fake runtime (a design,
//! a repair round after a failed gate, a review, a pass and a merge), with only the
//! machine's values replaced (paths under `/world`, host, process ids, boot id).
//!
//! `tests/fixtures/v4-script/`, a build of the built-in lane `feature`, which is a script: the
//! `events.jsonl` one real `start-build "Add retry" --lane feature --json` of the test binary
//! wrote with the fake runtime, in a world of `tests/common/world.rs` that merges. Its sessions
//! gave a design, a change whose check fails, its repair, a review that rejects, its repair, and
//! a review that accepts; then the build merged. Only the machine's values were replaced, by
//! made-up ones: paths under `/world`, host, process ids and start times, boot id.
//! No test writes this file and it is never blessed again: a change that cannot read it needs a
//! new log version.
//!
//! After the first release a failure here means a broken promise, not a fixture to
//! regenerate: published logs stay readable (D72). Repair the version
//! 4 decoders; do not touch the fixtures.

mod common;

use common::fixture;
use lanefactory::event::{Event, EventData, Outcome, Review, ReviewPolicy, Snapshot, Verdict, VerifyLevel};
use lanefactory::fold::MergeStatus;
use lanefactory::history::History;
use lanefactory::log;

#[test]
fn a_version_4_build_loads() {
    let bytes = std::fs::read(fixture("v4-feature/events.jsonl")).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.lines().all(|l| l.starts_with("{\"v\":4,")), "every line is version 4");
    let snap = log::scan(&bytes).unwrap();
    assert_eq!((snap.events.len(), snap.torn_len), (31, 0));
    let f = snap.fold;
    let build = f.build.as_ref().unwrap();
    assert_eq!((build.id.as_str(), build.lane.as_str(), build.merge), ("repo-add-retry-20261225", "feature", true));
    assert_eq!((f.outcome, f.verify_level(), f.review_status()), (Some(Outcome::Pass), VerifyLevel::Full, Review::Ok));
    assert_eq!(f.merge_status(), MergeStatus::Merged);
    assert!(f.open.is_none() && f.record_closed);
    let attempts: Vec<(&str, u32)> = f.attempts.iter().map(|(b, n)| (b.as_str(), *n)).collect();
    assert_eq!(attempts, [("design", 1), ("implement", 2), ("record", 1), ("review", 1), ("setup", 1), ("verify", 2)]);
    assert_eq!((f.sessions, f.findings()), (4, Some((0, 1))));
    assert_eq!(f.head, Some(Snapshot::of_only_repo("f227de26d446b8244611419623525000dd00c779")));
    for (kind, block, attempt) in
        [("note", "design", 1), ("commit", "implement", 2), ("gate-record", "verify", 2), ("diff-findings", "review", 1), ("handoff", "record", 1)]
    {
        let a = f.artifact(kind).unwrap_or_else(|| panic!("no {kind}"));
        assert_eq!((a.block.as_str(), a.attempt, a.verdict), (block, attempt, Verdict::Ok), "{kind}");
    }
    let ending = f.ending.as_ref().unwrap();
    assert_eq!((ending.outcome, ending.origin.block.as_str(), ending.review_policy), (Outcome::Pass, "review", ReviewPolicy::Required));
    let head = f.head.as_ref().unwrap();
    assert!(f.passed_check(head));
    // The calls in order, each with its use, try and result files.
    let history = History::of(&f, |_| Ok(Default::default())).unwrap();
    let calls: Vec<(&str, u32, usize)> = history.calls().map(|c| (c.label.as_str(), c.use_n, c.tries.len())).collect();
    assert_eq!(calls, [("setup", 1, 1), ("design", 1, 1), ("implement", 1, 1), ("verify", 1, 1), ("implement", 2, 1), ("verify", 2, 1), ("review", 1, 1)]);
}

#[test]
fn a_version_4_build_of_a_script_loads() {
    let bytes = std::fs::read(fixture("v4-script/events.jsonl")).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.lines().all(|l| l.starts_with("{\"v\":4,")), "every line is version 4");
    let snap = log::scan(&bytes).unwrap();
    assert_eq!((snap.events.len(), snap.torn_len), (41, 0));
    let f = snap.fold;
    let build = f.build.as_ref().unwrap();
    assert_eq!((build.id.as_str(), build.lane.as_str(), build.merge), ("repo-add-retry-20261230", "feature", true));
    assert_eq!((build.script.as_ref().unwrap().file.as_str(), build.max_sessions), ("script/lane/feature.py", Some(12)));
    assert_eq!((f.outcome, f.verify_level(), f.review_status()), (Some(Outcome::Pass), VerifyLevel::Full, Review::Ok));
    assert_eq!(f.merge_status(), MergeStatus::Merged);
    assert!(f.open.is_none() && f.record_closed);
    assert_eq!((f.sessions, f.findings()), (6, Some((0, 1))));
    assert_eq!(f.head, Some(Snapshot::of_only_repo("eca90ff6b2b2319384b7d493e4f14063c2e2a91b")));
    let ending = f.ending.as_ref().unwrap();
    assert_eq!((ending.outcome, ending.origin.block.as_str(), ending.review_policy), (Outcome::Pass, "review", ReviewPolicy::Required));
    // The calls in order, each with its verdict and the line that asked for it: two rounds of review.
    let history = History::of(&f, |_| Ok(Default::default())).unwrap();
    let calls: Vec<(&str, Option<Verdict>, Option<&str>)> = history.calls().map(|c| (c.id.as_str(), c.verdict, c.line.as_deref())).collect();
    let (ok, rejected) = (Some(Verdict::Ok), Some(Verdict::Rejected));
    assert_eq!(
        calls,
        [
            ("setup", ok, None),
            ("design", ok, Some("feature.py:2")),
            ("implement", ok, Some("feature.py:5")),
            ("verify", rejected, Some("feature.py:9")),
            ("implement#2", ok, Some("feature.py:5")),
            ("verify#2", ok, Some("feature.py:9")),
            ("review", rejected, Some("feature.py:12")),
            ("implement#3", ok, Some("feature.py:5")),
            ("verify#3", ok, Some("feature.py:9")),
            ("review#2", ok, Some("feature.py:12")),
        ]
    );
    let repair_of = |e: &Event| match &e.data {
        EventData::StepOpened(s) if s.block == "implement" => Some(s.repair_of.as_ref().map(|r| r.block.clone())),
        _ => None,
    };
    let repairs: Vec<Option<String>> = snap.events.iter().filter_map(repair_of).collect();
    assert_eq!(repairs, [None, Some("verify".into()), Some("review".into())]);
}
