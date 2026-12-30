//! Golden logs (contract section 9, tests 1 to 5 and 9 as replay): whole `events.jsonl`
//! files written through the append protocol with an injected clock, token source, pid
//! and host. Each is checked for byte-equal regeneration against
//! `tests/fixtures/golden/<name>.jsonl`, and for the fold state, final line and exit code
//! after every prefix against `<name>.states.jsonl`. `LANEFACTORY_BLESS=1` rewrites both.

mod common;

use common::*;
use lanefactory::event::{
    InterruptReason, LimitKind, MAIN_REPO, MergeEnded, MergePrepared, MergeStarted, Outcome, RecordDetail, ReleaseReason, ResultBy, ResultDetail, SetupDetail,
    Snapshot, StepResult, Verdict, VerifyLevel,
};
use lanefactory::reducer::{self, Next};
use lanefactory::report::{FinalLine, start_build_exit};
use lanefactory::rules::Ruled;
use lanefactory::work::BlockType;

fn check_golden(name: &str, h: &Harness) {
    let bytes = h.bytes();
    check_fixture(&format!("golden/{name}.jsonl"), &bytes);
    check_fixture(&format!("golden/{name}.states.jsonl"), &prefix_states(&bytes));
}

fn final_line(h: &Harness) -> FinalLine {
    FinalLine::of(&h.fold(), false).unwrap()
}

/// The driver's ending: `outcome.set` in its own append, then `driver.released`.
fn finish(h: &Harness) {
    assert_eq!(reducer::next(&h.fold()), Next::SetOutcome);
    h.set_outcome();
    h.released(ReleaseReason::Finished);
}

#[test]
fn golden_1_success() {
    let h = Harness::new("success");
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    let s = h.finish(false);
    let e = s.ending.as_ref().unwrap();
    assert_eq!((s.block.as_str(), e.outcome, e.origin.block.as_str()), ("record", Outcome::Pass, "verify"));
    finish(&h);

    let f = h.fold();
    assert_eq!(f.outcome, Some(Outcome::Pass));
    assert_eq!(start_build_exit(f.outcome), Some(0));
    let fl = final_line(&h);
    assert_eq!(fl.verify, VerifyLevel::Full);
    assert_eq!(fl.state, "stopped");
    assert_eq!(fl.step.as_deref(), Some("record"));
    assert_eq!(fl.next, vec![format!("git merge lanefactory/{ID}")]);
    assert_eq!(fl.paths.handoff.as_deref(), Some("/lanefactory-state/builds/add-retry-20261219/handoff.md"));
    let json = fl.to_json();
    assert!(json.starts_with(r#"{"schema":1,"build":"add-retry-20261219","state":"stopped","outcome":"pass","lane":"skeleton","verify":"full","selecting":null,"review":"none","branch":"lanefactory/add-retry-20261219","commit":"2222222222222222222222222222222222222222","target":"main","merge":"none","merge_commit":null,"holds":[],"question":null,"limit_kind":null,"findings":null,"step":"record","paths":{"design":null,"contract":null,"handoff":"#), "{json}");
    assert_eq!(FinalLine::of(&f, true).unwrap().state, "running");
    assert!(FinalLine::of(&f, true).unwrap().next.is_empty());
    check_golden("success", &h);
}

#[test]
fn golden_2_repair() {
    let h = Harness::new("repair");
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Rejected, C1);
    let s = h.repair("verify", C2);
    assert_eq!((s.attempt, s.use_n, s.try_n), (2, 2, 1));
    let rep = s.repair_of.expect("repair_of on the repair attempt");
    assert_eq!((rep.block.as_str(), rep.attempt), ("verify", 1));
    let v = h.verify(Verdict::Ok, C2);
    assert_eq!(v.attempt, 2);
    assert!(v.repair_of.is_none());
    h.finish(false);
    finish(&h);
    let f = h.fold();
    assert_eq!(f.outcome, Some(Outcome::Pass));
    assert_eq!(f.head, Some(Snapshot::of_only_repo(C2)));
    assert_eq!(final_line(&h).verify, VerifyLevel::Full);
    check_golden("repair", &h);
}

#[test]
fn golden_3_blocked() {
    let h = Harness::new("blocked");
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Blocked, None, Some("Which retry budget should apply?"));
    let p = h.ending();
    assert_eq!(p.outcome, Outcome::Blocked);
    assert_eq!(p.question.as_deref(), Some("Which retry budget should apply?"));
    h.record();
    // The ending stands in the log after the record step.
    let f = h.fold();
    assert!(f.record_closed);
    assert_eq!(f.ending.as_ref().unwrap().question.as_deref(), Some("Which retry budget should apply?"));
    finish(&h);
    let fl = final_line(&h);
    assert_eq!(fl.outcome, Some(Outcome::Blocked));
    assert_eq!(fl.question.as_deref(), Some("Which retry budget should apply?"));
    assert_eq!(fl.verify, VerifyLevel::None);
    assert_eq!(start_build_exit(fl.outcome), Some(3));
    check_golden("blocked", &h);
}

#[test]
fn golden_4_limit_sessions() {
    let mut h = Harness::new("limit-sessions");
    h.max_sessions = 2;
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Rejected, C1);
    h.repair("verify", C2);
    h.verify(Verdict::Rejected, C2);
    match h.open("implement") {
        Opened::Limit(l, s) => {
            assert_eq!(l.limit_kind, LimitKind::Sessions);
            assert_eq!(l.value, 2);
            h.close_record(&s);
        }
        other => panic!("expected limit, got {other:?}"),
    }
    finish(&h);
    let fl = final_line(&h);
    assert_eq!(fl.limit_kind, Some(LimitKind::Sessions));
    assert_eq!(start_build_exit(fl.outcome), Some(4));
    check_golden("limit-sessions", &h);
}

#[test]
fn golden_4_limit_time() {
    let h = Harness::new("limit-time");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    h.session(&s);
    h.interrupt(&s, InterruptReason::Timeout);
    assert!(h.fold().open.is_none());
    let p = h.ending();
    assert_eq!((p.outcome, p.limit.map(|l| l.kind)), (Outcome::Limit, Some(LimitKind::Time)));
    assert_eq!(p.origin.attempt, Some(1));
    h.record();
    finish(&h);
    let fl = final_line(&h);
    assert_eq!(fl.limit_kind, Some(LimitKind::Time));
    assert_eq!(start_build_exit(fl.outcome), Some(4));
    check_golden("limit-time", &h);
}

/// The build that ran out of time, resumed with plain `resume-build`: the
/// `reopened` `retry` with `after` `limit` names the block, credits it nothing,
/// and the build passes; the record step and `outcome.set` run again.
#[test]
fn golden_limit_time_resumed() {
    let h = Harness::new("limit-time-resumed");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    h.session(&s);
    h.interrupt(&s, InterruptReason::Timeout);
    h.record();
    finish(&h);
    let fl = final_line(&h);
    assert_eq!(fl.next, vec![format!("lanefactory resume-build {ID}"), format!("lanefactory cancel-build {ID}")]);
    // resume-build: a second driver, the reopen first.
    h.reopen(None);
    let f = h.fold();
    assert_eq!((f.outcome, f.ending.is_none(), f.record_closed, h.unfinished().as_deref()), (None, true, false, Some("implement")));
    h.driver_started();
    let s = h.implement(Verdict::Ok, Some(C1), None);
    assert_eq!((s.attempt, s.use_n, s.try_n), (2, 1, 2));
    h.verify(Verdict::Ok, C1);
    h.finish(false);
    finish(&h);
    let f = h.fold();
    assert_eq!(f.outcome, Some(Outcome::Pass));
    assert_eq!(f.attempts["record"], 2);
    assert_eq!(start_build_exit(f.outcome), Some(0));
    check_golden("limit-time-resumed", &h);
}

/// M2.1: a build created with `merge` and `merge_tests` passes; the driver's one merge attempt comes after
/// `outcome.set` and before `driver.released`: `merge.started`, the merge commit prepared
/// after a rebase that moved the branch and the tests on what it gave, `merge.ended` merged and rebased.
#[test]
fn golden_merged_rebased() {
    const T: &str = "5555555555555555555555555555555555555555";
    const R: &str = "6666666666666666666666666666666666666666";
    const M: &str = "7777777777777777777777777777777777777777";
    let h = Harness::new("merged-rebased");
    h.create_merging_with_tests();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    h.finish(false);
    h.set_outcome();
    let started = MergeStarted { repo: MAIN_REPO.into(), target: "main".into(), t: Some(T.into()), v: C1.into() };
    h.append(|f| reducer::merge_started(f, started));
    assert_eq!(final_line(&h).merge, "attempting");
    let prepared = MergePrepared { repo: MAIN_REPO.into(), r: R.into(), m: M.into() };
    assert!(h.try_append(|f| reducer::merge_prepared(f, prepared.clone())).is_err(), "not before its tests");
    h.append(|f| reducer::merge_tested(f, Harness::merge_tested(R)));
    h.append(|f| reducer::merge_prepared(f, prepared));
    h.append(|f| reducer::merge_ended(f, MergeEnded { repo: MAIN_REPO.into(), merged: true, rebased: true, commit: Some(M.into()), tool: None }));
    h.released(ReleaseReason::Finished);
    let fl = final_line(&h);
    assert_eq!((fl.merge, fl.merge_commit.as_deref(), fl.next.len()), ("merged-rebased", Some(M), 0));
    assert_eq!(start_build_exit(h.fold().outcome), Some(0));
    check_golden("merged-rebased", &h);
}

#[test]
fn golden_5_crash_after_record_closure() {
    let h = Harness::new("crash");
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    h.finish(false);
    // The driver dies here: no outcome.set, no driver.released.
    let f = h.fold();
    let p = f.ending.as_ref().unwrap();
    assert_eq!((p.outcome, p.origin.block.as_str()), (Outcome::Pass, "verify"));
    assert_eq!(f.outcome, None);
    let fl = final_line(&h);
    assert_eq!((fl.state, fl.outcome), ("stopped", None));
    assert_eq!(fl.next, vec![format!("lanefactory resume-build {ID}")]);
    // cancel-build: the admitted ending's outcome.set, then cancelled.
    let a = h.cancel();
    let kinds: Vec<_> = a.events.iter().map(|e| e.data.kind()).collect();
    assert_eq!(kinds, ["outcome.set", "outcome.set"]);
    let f = h.fold();
    assert_eq!(f.outcome, Some(Outcome::Cancelled));
    let set = f.outcome_set.as_ref().unwrap();
    assert_eq!(set.after, Some(Outcome::Pass));
    let fl = final_line(&h);
    assert_eq!(fl.state, "closed");
    assert!(fl.next.is_empty());
    // A second cancel writes nothing.
    assert!(h.cancel().events.is_empty());
    check_golden("crash-after-record", &h);
}

#[test]
fn golden_9_no_result_reruns_once_then_stops() {
    let h = Harness::new("no-result");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s1 = h.open_step("implement");
    h.session(&s1);
    h.interrupt(&s1, InterruptReason::NoResult);
    let s2 = h.open_step("implement");
    assert_eq!((s2.attempt, s2.use_n, s2.try_n), (2, 1, 2));
    h.session(&s2);
    h.interrupt(&s2, InterruptReason::NoResult);
    let halt = h.ruled("implement", serde_json::json!({}));
    assert!(matches!(&halt, Ruled::Halt(why) if why.ends_with(&s2.dir)), "{halt:?}");
    h.released(ReleaseReason::Error);
    let f = h.fold();
    assert_eq!((f.outcome, f.ending, f.limit), (None, None, None));
    assert_eq!(final_line(&h).next, vec![format!("lanefactory resume-build {ID}")]);
    check_golden("no-result-stopped", &h);
}

#[test]
fn golden_9_no_result_then_success() {
    let h = Harness::new("no-result-ok");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s1 = h.open_step("implement");
    h.session(&s1);
    h.interrupt(&s1, InterruptReason::NoResult);
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    h.finish(false);
    finish(&h);
    assert_eq!(h.fold().outcome, Some(Outcome::Pass));
    check_golden("no-result-rerun", &h);
}

#[test]
fn no_handoff_path_when_the_record_step_failed() {
    let h = Harness::new("record-failed");
    h.create();
    h.driver_started();
    let setup = h.open_step("setup");
    let failed = StepResult {
        block: setup.block.clone(),
        kind: BlockType::Op,
        attempt: setup.attempt,
        verdict: Verdict::Failed,
        by: ResultBy::Driver,
        reason: Some("no worktree".into()),
        artifacts: vec![],
        files: vec![],
        detail: ResultDetail::Setup(SetupDetail { worktrees: Default::default(), definitions: Default::default() }),
    };
    h.append(|f| reducer::close_result(f, None, failed));
    let s = h.open_record();
    let outcome = s.ending.as_ref().unwrap().outcome;
    let r = StepResult {
        block: s.block.clone(),
        kind: BlockType::Op,
        attempt: s.attempt,
        verdict: Verdict::Failed,
        by: ResultBy::Driver,
        reason: Some("could not write handoff.md".into()),
        artifacts: vec![],
        files: vec![],
        detail: ResultDetail::Record(RecordDetail { outcome }),
    };
    h.append(|f| reducer::close_result(f, None, r));
    assert!(h.fold().record_closed);
    assert_eq!(final_line(&h).paths.handoff, None);
}
