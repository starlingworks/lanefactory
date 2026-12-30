//! M2 test 10: the final line and `show-build`, human and JSON, for each outcome (M2
//! contract section 1, task 6). Each build's log is written through the append protocol
//! with an injected clock (the harness of `tests/golden.rs`); `show-build`'s output is
//! compared with `tests/fixtures/golden/final/<name>.txt`, which holds the human form and
//! then the `--json` line. `LANEFACTORY_BLESS=1` rewrites them.

mod common;

use common::*;
use lanefactory::cli::{Shown, human_final};
use lanefactory::event::{
    Artifact, DesignDetail, Finding, InterruptReason, LimitKind, Outcome, ReleaseReason, ResultBy, ResultDetail, ResultFile, ReviewDetail, Severity, Snapshot,
    StepOpened, StepResult, Verdict,
};
use lanefactory::log;
use lanefactory::reducer;
use lanefactory::report::{FinalLine, start_build_exit};
use lanefactory::work::BlockType;

/// Opens design, records its session, closes it `ok` with a stored note or `blocked`.
fn design(h: &Harness, question: Option<&str>) -> StepOpened {
    let s = h.open_step("design");
    h.session(&s);
    let ok = question.is_none();
    let r = StepResult {
        block: s.block.clone(),
        kind: BlockType::Author,
        attempt: s.attempt,
        verdict: if ok { Verdict::Ok } else { Verdict::Blocked },
        by: ResultBy::Mcp,
        reason: None,
        artifacts: ok.then(|| Artifact::file("note", &format!("{}/design.md", s.dir), b"# Design\n")).into_iter().collect(),
        files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
        detail: ResultDetail::Design(DesignDetail {
            summary: "the retry design".into(),
            question: question.map(str::to_string),
            result: format!("{}/result.json", s.dir),
        }),
    };
    let token = s.token.clone();
    h.append(|f| reducer::close_result(f, Some(&token), r));
    s
}

/// Opens review, records its session, closes it with `findings` (the verdict follows).
fn review(h: &Harness, commit: &str, findings: &[(Severity, &str)]) -> StepOpened {
    let s = h.open_step("review");
    h.session(&s);
    let blocking = findings.iter().any(|(sev, _)| *sev == Severity::Blocking);
    let r = StepResult {
        block: s.block.clone(),
        kind: BlockType::Review,
        attempt: s.attempt,
        verdict: if blocking { Verdict::Rejected } else { Verdict::Ok },
        by: ResultBy::Mcp,
        reason: None,
        artifacts: vec![Artifact::at_snapshot("diff-findings", &Snapshot::of_only_repo(commit))],
        files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
        detail: ResultDetail::Review(ReviewDetail {
            summary: format!("review {}", s.attempt),
            findings: findings
                .iter()
                .map(|(sev, text)| Finding { severity: *sev, text: text.to_string(), location: Some("src/http.rs:10".into()), reviewer: None })
                .collect(),
            result: format!("{}/result.json", s.dir),
        }),
    };
    let token = s.token.clone();
    h.append(|f| reducer::close_result(f, Some(&token), r));
    s
}

/// The driver's ending after the record step.
fn end(h: &Harness) {
    h.set_outcome();
    h.released(ReleaseReason::Finished);
}

/// `show-build`'s human form, a blank line, then its `--json` line, checked against the
/// golden; returns what `show-build` prints.
fn check(name: &str, h: &Harness, want: Option<Outcome>, exit: Option<i32>) -> Shown {
    let snap = log::read(&h.paths.events()).unwrap();
    assert_eq!(snap.fold.outcome, want);
    assert_eq!(start_build_exit(snap.fold.outcome), exit);
    let shown = Shown::of(&snap.fold, &snap.events, false).unwrap();
    // The final line `start-build` prints is the end of `show-build`'s human form.
    assert!(shown.human().ends_with(&human_final(&shown.line)));
    let text = format!("{}\n{}\n", shown.human(), shown.to_json());
    check_fixture(&format!("golden/final/{name}.txt"), text.as_bytes());
    shown
}

#[test]
fn pass_reviewed_with_a_minor_finding() {
    let h = Harness::with_lane("final-pass", "feature");
    h.create();
    h.driver_started();
    h.setup_ok();
    design(&h, None);
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    review(&h, C1, &[(Severity::Minor, "name the retry constant")]);
    h.finish(true);
    end(&h);
    let s = check("pass", &h, Some(Outcome::Pass), Some(0));
    assert_eq!((s.line.review, s.line.verify.as_str()), ("ok", "full"));
    assert_eq!(s.line.commit.as_deref(), Some(C1));
    assert_eq!(s.line.paths.design.as_deref(), Some(format!("{FAKE_ROOT}/builds/{ID}/steps/02-design-a1/design.md").as_str()));
    assert_eq!(s.line.next, [format!("git merge lanefactory/{ID}")]);
    let f = s.line.findings.unwrap();
    assert_eq!((f.blocking, f.minor), (0, 1));
    assert_eq!(s.steps.len(), 6);
}

/// A failed review records no findings; the handoff's round line still names the commit.
#[test]
fn a_failed_review_records_nothing_and_its_round_names_the_head() {
    let h = Harness::with_lane("final-review-failed", "feature");
    h.create();
    h.driver_started();
    h.setup_ok();
    design(&h, None);
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    let s = h.open_step("review");
    let r = StepResult {
        block: s.block.clone(),
        kind: BlockType::Review,
        attempt: s.attempt,
        verdict: Verdict::Failed,
        by: ResultBy::Mcp,
        reason: Some("cannot read the diff".into()),
        artifacts: vec![],
        files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
        detail: ResultDetail::Review(ReviewDetail { summary: "s".into(), findings: vec![], result: format!("{}/result.json", s.dir) }),
    };
    h.append(|f| reducer::close_result(f, None, r));
    h.open_step_with("fail", serde_json::json!({"reason": "cannot read the diff"}));
    let snap = log::read(&h.paths.events()).unwrap();
    assert!(snap.fold.review().is_none());
    let input = lanefactory::record::HandoffInput { goal: "g", events: &snap.events, commits: None, ended_by: None };
    let text = lanefactory::record::handoff_text(&snap.fold, &input).unwrap();
    assert!(text.contains(&format!("- Attempt 1: commit {C1}, failed, 0 blocking and 0 minor findings\n")), "{text}");
}

#[test]
fn blocked_design_carries_the_question_and_the_resume_command() {
    let h = Harness::with_lane("final-blocked", "feature");
    h.create();
    h.driver_started();
    h.setup_ok();
    design(&h, Some("Which retry budget?\nThree or five?"));
    h.record();
    end(&h);
    let s = check("blocked", &h, Some(Outcome::Blocked), Some(3));
    assert_eq!(s.line.commit.as_deref(), Some(BASE), "the branch is at the base commit");
    assert_eq!((s.line.paths.design.as_deref(), s.line.findings), (None, None));
    assert_eq!(s.line.next, [format!("lanefactory resume-build {ID} --answer \"…\"")]);
}

/// The last review the session limit leaves room for rejects the change.
#[test]
fn limit_at_the_review_cap_says_rejected_with_the_findings() {
    let mut h = Harness::with_lane("final-limit", "feature");
    h.max_sessions = 7;
    h.create();
    h.driver_started();
    h.setup_ok();
    design(&h, None);
    for (c, rejected) in [(C1, None), (C2, Some("review")), (C3, Some("review#2"))] {
        match rejected {
            None => h.implement(Verdict::Ok, Some(c), None),
            Some(by) => h.repair(by, c),
        };
        h.verify(Verdict::Ok, c);
        review(&h, c, &[(Severity::Blocking, "no retry on 503"), (Severity::Minor, "typo"), (Severity::Minor, "log level")]);
    }
    // The repair is never opened: it would be the eighth session.
    let Opened::Limit(l, s) = h.open("implement") else { panic!("no limit") };
    assert_eq!((l.limit_kind, l.value), (LimitKind::Sessions, 7));
    h.close_record(&s);
    end(&h);
    let s = check("limit", &h, Some(Outcome::Limit), Some(4));
    assert_eq!((s.line.review, s.line.commit.as_deref()), ("rejected", Some(C3)));
    let f = s.line.findings.unwrap();
    assert_eq!((f.blocking, f.minor), (1, 2));
}

#[test]
fn fail_of_the_direct_lane() {
    let h = Harness::new("final-fail");
    h.create();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Failed, None, None);
    h.fail("could not build the change");
    end(&h);
    let s = check("fail", &h, Some(Outcome::Fail), Some(1));
    assert_eq!((s.line.review, s.line.findings), ("unreviewed", None));
    assert_eq!(s.steps[1].reason.as_deref(), Some("could not build the change"));
}

/// D92: a build that has its changes reviewed before the full tests may end without a test run on
/// its last commit, and says so in every form.
#[test]
fn a_review_first_build_that_fails_untested_says_so() {
    let h = Harness::new("final-fail-untested");
    h.create_review_first();
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.fail("three reviews rejected the change");
    end(&h);
    let s = check("fail-untested", &h, Some(Outcome::Fail), Some(1));
    assert!(human_final(&s.line).contains("@ 222222222222\ntests: none (the full tests did not run on 222222222222)\n"));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&s.to_json()).unwrap()["head_tests"], "none");
}

#[test]
fn stopped_without_an_outcome_offers_resume() {
    let h = Harness::new("final-stopped");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    h.session(&s);
    h.interrupt(&s, InterruptReason::DriverStopped);
    h.released(ReleaseReason::Interrupted);
    let s = check("stopped", &h, None, None);
    assert_eq!(s.line.next, [format!("lanefactory resume-build {ID}")]);
    assert_eq!(s.steps[1].verdict.as_deref(), Some("interrupted"));
}

/// A driver error with a step open (the driver prints only the error, no
/// final line); `show-build` gives the state the guide quotes: no outcome, and
/// `next: lanefactory resume-build <id>`.
#[test]
fn a_driver_error_with_a_step_open_offers_resume() {
    let h = Harness::new("final-error");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    h.session(&s);
    h.released(ReleaseReason::Error);
    let s = check("error-step-open", &h, None, None);
    assert_eq!((s.line.state, s.line.outcome), ("stopped", None));
    assert_eq!(s.line.next, [format!("lanefactory resume-build {ID}")]);
    assert_eq!((s.steps[1].verdict.as_deref(), s.steps[1].seconds), (None, None), "the step is still open");
    assert!(s.human().ends_with(&format!("state: stopped outcome: none verify: none merge: none review: unreviewed holds: none\nbranch: lanefactory/{ID} @ 111111111111\nnext: lanefactory resume-build {ID}\n")));
}

#[test]
fn cancelled_during_a_session() {
    let h = Harness::new("final-cancelled");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    h.session(&s);
    h.cancel();
    let s = check("cancelled", &h, Some(Outcome::Cancelled), None);
    assert_eq!((s.line.state, s.line.next.len()), ("closed", 0));
}

#[test]
fn a_build_stopped_before_setup_has_no_branch_line() {
    let h = Harness::new("final-early");
    h.create();
    h.driver_started();
    let s = check("before-setup", &h, None, None);
    assert_eq!((s.line.commit.as_deref(), s.steps.len()), (None, 0));
    assert_eq!(s.line.next, [format!("lanefactory resume-build {ID}")]);
}

const T: &str = "5555555555555555555555555555555555555555";
const R: &str = "6666666666666666666666666666666666666666";
const M: &str = "7777777777777777777777777777777777777777";

/// A skeleton build created with `merge`, without `merge_tests`, that passed at `C1`: the merge
/// events `events` between `outcome.set` and `driver.released` (M2.1); with `released` false the driver
/// died after them.
fn merging_pass(tag: &str, events: Vec<lanefactory::event::EventData>, released: bool) -> Harness {
    let h = Harness::new(tag);
    h.create_merging();
    to_the_end(&h, events, released);
    h
}

/// The rest of the build of [`merging_pass`].
fn to_the_end(h: &Harness, events: Vec<lanefactory::event::EventData>, released: bool) {
    h.driver_started();
    h.setup_ok();
    h.implement(Verdict::Ok, Some(C1), None);
    h.verify(Verdict::Ok, C1);
    h.finish(false);
    h.set_outcome();
    for e in events {
        h.append(|_| Ok::<_, lanefactory::log::Refusal>(vec![e]));
    }
    if released {
        h.released(ReleaseReason::Finished);
    }
}

fn merge_started() -> lanefactory::event::EventData {
    lanefactory::event::EventData::MergeStarted(lanefactory::event::MergeStarted {
        repo: "main".into(),
        target: "main".into(),
        t: Some(T.into()),
        v: C1.into(),
    })
}

fn merge_prepared(r: &str) -> lanefactory::event::EventData {
    lanefactory::event::EventData::MergePrepared(lanefactory::event::MergePrepared { repo: "main".into(), r: r.into(), m: M.into() })
}

fn merge_ended(merged: bool, rebased: bool) -> lanefactory::event::EventData {
    lanefactory::event::EventData::MergeEnded(lanefactory::event::MergeEnded {
        repo: "main".into(),
        merged,
        rebased,
        commit: merged.then(|| M.into()),
        tool: None,
    })
}

#[test]
fn merged_names_the_merge_commit_and_offers_nothing() {
    let h = merging_pass("final-merged", vec![merge_started(), merge_prepared(C1), merge_ended(true, false)], true);
    let s = check("merged", &h, Some(Outcome::Pass), Some(0));
    assert_eq!((s.line.merge, s.line.merge_commit.as_deref()), ("merged", Some(M)));
    assert!(s.line.next.is_empty());
    assert!(human_final(&s.line).contains(&format!("branch: lanefactory/{ID} @ 222222222222\nmerged: main @ 777777777777\n")));
}

/// Without the option, and in a log from before it, a rebased commit is merged without its tests,
/// and the final line says so.
#[test]
fn merged_rebased_without_evidence_says_untested() {
    let h = merging_pass("final-merged-untested", vec![merge_started(), merge_prepared(R), merge_ended(true, true)], true);
    let line = check("merged-rebased-untested", &h, Some(Outcome::Pass), Some(0)).line;
    assert_eq!((line.merge, line.merge_commit.as_deref(), &line.merge_tests), ("merged-rebased", Some(M), &Some(None)));
    assert!(line.to_json().contains(r#""merge_tests":null"#));
    assert!(human_final(&line).contains("merged: main @ 777777777777\nmerge-tests: none\n"));
}

/// The record of the tests taken out of the log of a build with the option: the log is refused.
/// The same log without the option is one of an untested merge.
#[test]
fn a_log_with_the_option_needs_the_test_record_of_a_rebased_merge() {
    let h = Harness::new("final-tests-missing");
    h.create_merging_with_tests();
    let tested = lanefactory::event::EventData::MergeTested(Harness::merge_tested(R));
    to_the_end(&h, vec![merge_started(), tested, merge_prepared(R), merge_ended(true, true)], true);
    assert_eq!(h.fold().merge.unwrap().merged_untested(), None);
    let mut lines: Vec<serde_json::Value> = String::from_utf8(h.bytes()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    lines.retain(|e| e["kind"] != "merge.tested");
    for (i, e) in lines.iter_mut().enumerate() {
        e["seq"] = (i + 1).into();
    }
    let write = |lines: &[serde_json::Value]| {
        let text: String = lines.iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(h.paths.events(), text).unwrap();
        lanefactory::log::read(&h.paths.events())
    };
    let Err(e) = write(&lines) else { panic!("the log was taken") };
    assert!(e.to_string().contains("not the tested commit"), "{e}");
    lines[0]["data"].as_object_mut().unwrap().remove("merge_tests").unwrap();
    let fold = write(&lines).unwrap().fold;
    assert_eq!(FinalLine::of(&fold, false).unwrap().merge_tests, Some(None));
}

#[test]
fn merged_rebased_says_the_merged_tree_was_tested() {
    let tested = lanefactory::event::EventData::MergeTested(Harness::merge_tested(R));
    let h = merging_pass("final-merged-rebased", vec![merge_started(), tested, merge_prepared(R), merge_ended(true, true)], true);
    let s = check("merged-rebased", &h, Some(Outcome::Pass), Some(0));
    assert_eq!((s.line.merge, s.line.merge_commit.as_deref(), s.line.verify.as_str()), ("merged-rebased", Some(M), "full"));
    assert!(human_final(&s.line).contains("merged: main @ 777777777777\nmerge-tests: ok @ 666666666666\n"));
    assert_eq!(s.line.commit.as_deref(), Some(C1), "the final line keeps describing the verified commit");
    assert!(s.line.next.is_empty());
}

#[test]
fn not_merged_offers_the_merge_by_hand_and_keeps_exit_0() {
    let h = merging_pass("final-not-merged", vec![merge_started(), merge_ended(false, false)], true);
    let s = check("not-merged", &h, Some(Outcome::Pass), Some(0));
    assert_eq!((s.line.merge, s.line.merge_commit.as_deref()), ("not-merged", None));
    assert_eq!(s.line.next, [format!("git merge lanefactory/{ID}")]);
    assert!(!human_final(&s.line).contains("merged:"));
}

#[test]
fn an_unreconciled_attempt_says_attempting_and_offers_resume() {
    let h = merging_pass("final-attempting", vec![merge_started(), merge_prepared(C1)], false);
    let s = check("attempting", &h, Some(Outcome::Pass), Some(0));
    assert_eq!((s.line.merge, s.line.merge_commit.as_deref()), ("attempting", None));
    assert_eq!(s.line.next, [format!("lanefactory resume-build {ID}")]);
    assert!(s.human().contains(" merge: attempting "));
}
