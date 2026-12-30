//! The routes of the lane scripts: for generated sequences of step results, which steps a
//! build opens, in order, and how it ends. `tests/fixtures/script-routes.txt` holds them, one
//! line per build. The first recording was compared with the lanes these scripts replaced
//! (`docs/lane-scripts.md` section 17); bless it again only for an intended change of a lane or
//! of the engine, and read what changed.
//!
//! A line is what the log says: `<block>#<attempt>` with `<` and the step it repairs, how the
//! step closed (nothing for `ok`); `resume` and `answer` with the block reopened; `hit` with a limit, its
//! block and value; `stop` where the engine stops the build, after two sessions without a
//! result or at a check that could not run (it is then resumed); the outcome with its verify
//! level and review status, its origin and question. Builds run in memory, through the
//! reducer's guards and the fold, and their script in a real Python.

mod common;

use std::path::{Path, PathBuf};

use common::fixture;
use common::routes::*;
use lanefactory::event::*;
use lanefactory::profile::DEFAULT_MAX_SESSIONS;

/// The file of a built-in lane.
fn builtin(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lanes").join(format!("{name}.py"))
}

fn routes() -> Vec<String> {
    let lanes = [
        ("feature", builtin("feature"), DEFAULT_MAX_SESSIONS, 2, 150),
        ("feature, no design", fixture("lanes/feature-nodesign.py"), DEFAULT_MAX_SESSIONS, 2, 50),
        ("direct", builtin("direct"), DEFAULT_MAX_SESSIONS, 1, 100),
        ("skeleton", builtin("skeleton"), DEFAULT_MAX_SESSIONS, 1, 50),
        ("feature, 3 sessions", builtin("feature"), 3, 1, 50),
    ];
    let mut out = vec![];
    for (name, file, sessions, depth, count) in lanes {
        let builds = suite(&LaneScript::new(&file, sessions), depth, count);
        out.extend(builds.iter().map(|b| format!("{name}: {}", route(&b.events))));
    }
    out
}

#[test]
fn every_route_of_the_lane_scripts_is_as_recorded() {
    let text: String = routes().iter().map(|l| format!("{l}\n")).collect();
    common::check_fixture("script-routes.txt", text.as_bytes());
}

/// The recorded builds reach every way a build can end or stop.
#[test]
fn the_recorded_routes_hold_every_ending() {
    let text = std::fs::read_to_string(fixture("script-routes.txt")).unwrap();
    // Some route of `lane` has all of `parts`, in this order.
    let has = |lane: &str, parts: &[&str]| {
        let holds = |line: &str| {
            let mut rest = line.strip_prefix(lane).and_then(|l| l.strip_prefix(": "));
            for part in parts {
                rest = rest.and_then(|r| r.split_once(part)).map(|(_, after)| after);
            }
            rest.is_some()
        };
        assert!(text.lines().any(holds), "{lane}: {parts:?}");
    };
    let lanes = [
        ("feature", "ok", "(five attempts without an accepted change)"),
        ("feature, no design", "ok", "(five attempts without an accepted change)"),
        ("direct", "none", "(four attempts without passing tests)"),
        ("skeleton", "none", "(three attempts without passing tests)"),
    ];
    for (lane, review, attempts) in lanes {
        has(lane, &[&format!("= pass full/{review} from ")]);
        has(lane, &["= fail ", attempts]);
        has(lane, &["implement#1 failed, record#1, = fail ", " from implement#1 failed (gave up)"]);
        has(lane, &["implement#1 blocked, record#1, = blocked ", " \"question ", "answer implement, implement#2, ", "= pass "]);
        has(lane, &["hit time implement ", "= limit ", " limit time, resume implement, "]);
        has(lane, &["hit usage implement ", "= limit ", " limit usage, resume implement, "]);
        has(lane, &["hit no-result ", " 6, record#", "= limit ", " limit no-result"]);
        has(lane, &["implement#1 no-result, implement#2 no-result, stop, resume implement, implement#3"]);
        has(lane, &["verify#1 could-not-run, stop, resume verify, verify#2, "]);
    }
    has("feature, 3 sessions", &["hit sessions ", " 3, record#", "= limit ", " limit sessions"]);
    for lane in ["feature", "feature, no design"] {
        has(lane, &["review#3 rejected, record#1, = fail ", "(three reviews rejected the change)"]);
        // The review was of a commit whose check passed, and the dispute leaves it the head. That
        // the next check runs nothing, its line does not say: the test below reads the events.
        has(lane, &["verify#1, review#1 rejected, implement#2<review#1 disputed, verify#2, review#2"]);
    }
    for line in text.lines() {
        let parts: Vec<&str> = line.split(", ").collect();
        for pair in parts.windows(2).filter(|p| p[0].contains("<review#") && p[0].ends_with(" disputed") && p[1].starts_with("verify#")) {
            assert!(!pair[1].ends_with(" rejected") && !pair[1].ends_with(" could-not-run"), "a check of a commit that passed ran: {line}");
        }
    }
}

/// A line says `verify#2` for a check that ran and for one that ran nothing: the events of the
/// recorded builds with one dispute tell them apart.
#[test]
fn a_check_after_a_dispute_cites_the_one_before_and_runs_nothing() {
    let recorded = std::fs::read_to_string(fixture("script-routes.txt")).unwrap();
    for (name, file) in [("feature", builtin("feature")), ("feature, no design", fixture("lanes/feature-nodesign.py"))] {
        // The first review rejects, and the change that repairs it disputes that.
        let mut left = vec![Disputed, Rejected];
        let build = run(&LaneScript::new(&file, DEFAULT_MAX_SESSIONS), true, |_, offered| {
            let here = match left.last() {
                Some(Rejected) => offered == choices("review", false),
                Some(c) => offered.contains(c),
                None => false,
            };
            if here { left.pop().unwrap() } else { Ok }
        });
        let line = format!("{name}: {}", route(&build.events));
        assert!(line.contains("verify#1, review#1 rejected, implement#2<review#1 disputed, verify#2, review#2"), "{line}");
        assert!(recorded.lines().any(|l| l == line), "not recorded: {line}");

        let ran: Vec<&VerifyRecorded> = build.events.iter().filter_map(|e| if let EventData::VerifyRecorded(r) = &e.data { Some(r) } else { None }).collect();
        assert_eq!(ran.iter().map(|r| (r.block.as_str(), r.attempt)).collect::<Vec<_>>(), [("verify", 1)], "{line}");
        let cited = build.events.iter().filter_map(|e| match &e.data {
            EventData::StepResult(StepResult { attempt, detail: ResultDetail::Check(d), .. }) => Some((*attempt, d.evidence.clone())),
            _ => None,
        });
        let first = CheckEvidence { block: "verify".into(), attempt: 1, snapshot: ran[0].snapshot.clone() };
        assert_eq!(cited.collect::<Vec<_>>(), [(1, None), (2, Some(first))], "{line}");
    }
}

/// The route of a build of `feature.py` whose first sessions, those of its design, end as
/// `choice` as many `times`.
fn ended(sessions: u32, choice: Choice, times: usize) -> String {
    route(&always(&LaneScript::new(&builtin("feature"), sessions), true, None, choice, times).events)
}

/// The same call is opened again after each ending without a result. The session counts, if it
/// had started, also at the usage limit.
#[test]
fn an_ending_without_a_result_opens_the_same_call_again_and_counts_a_session() {
    for choice in [NoResult, Timeout, Usage, Stopped, Lost, LostEarly, SpawnFailed, TornTimeout, TornUsage] {
        // Two sessions that ended, and one each of the design, the change and the review.
        let enough = ended(5, choice, 2);
        assert!(enough.contains("design#3, implement#1, verify#1, review#1, record"), "{choice:?}: {enough}");
        assert!(enough.contains("= pass full/ok"), "{choice:?}: {enough}");
        let fewer = ended(4, choice, 2);
        if matches!(choice, LostEarly | SpawnFailed) {
            assert!(fewer.contains("= pass full/ok"), "{choice:?}: {fewer}");
        } else {
            assert!(fewer.contains("design#3, implement#1, verify#1, hit sessions review 4, record"), "{choice:?}: {fewer}");
            assert!(fewer.ends_with(" limit sessions"), "{choice:?}: {fewer}");
        }
    }
}

#[test]
fn the_sixth_ending_at_one_call_ends_the_build() {
    for choice in [NoResult, Timeout, TornTimeout] {
        let five = ended(20, choice, 5);
        assert!(five.contains("design#6, implement#1") && five.contains("= pass full/ok"), "{choice:?}: {five}");
        let six = ended(20, choice, 6);
        assert!(six.contains("hit no-result design 6, record") && six.ends_with(" from design#6 limit no-result"), "{choice:?}: {six}");
        assert!(!six.contains("design#7"), "{choice:?}: {six}");
    }
    for choice in [Stopped, Lost, SpawnFailed, Usage] {
        let seven = ended(20, choice, 7);
        assert!(seven.contains("design#8, implement#1") && seven.contains("= pass full/ok"), "{choice:?}: {seven}");
    }
    assert_eq!(
        ended(20, NoResult, 4),
        "setup#1, design#1 no-result, design#2 no-result, stop, resume design, design#3 no-result, design#4 no-result, stop, \
         resume design, design#5, implement#1, verify#1, review#1, record#1, = pass full/ok from review#1 ok"
    );
}

/// An answer goes on at the call that asked, as often as it asks.
#[test]
fn an_answer_goes_on_at_the_call_that_asked() {
    let design = ended(20, Blocked, 4);
    assert_eq!(design.matches("answer design, design#").count(), 4, "{design}");
    assert!(design.contains("answer design, design#5, implement#1") && design.contains("= pass full/ok"), "{design}");
    // Choice points 0 to 4: the setup, a pause, the design, a pause, the first change.
    let lane = LaneScript::new(&builtin("feature"), 20);
    let change = route(&run(&lane, true, |i, _| if i == 4 { Blocked } else { Ok }).events);
    assert!(change.contains("implement#1 blocked, record#1, = blocked "), "{change}");
    assert!(change.contains("answer implement, implement#2, verify#1, review#1") && change.contains("= pass full/ok"), "{change}");
}
