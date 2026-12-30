//! The engine's own rules (`docs/lane-scripts.md` sections 4 and 5), kept whatever a chooser
//! asks for: what a pass and a `done` need, how often a session may end without a result and how
//! many sessions a build has.
//! [`settle`] turns the answer of a [`crate::chooser::Chooser`] into what the engine does; it
//! is a pure function of the fold, and [`crate::reducer`] refuses what it would not let
//! through.

use crate::chooser::{Call, CallArgs, Ending, Limit, Next, SCRIPT};
use crate::event::{InterruptReason, LimitHit, LimitKind, Origin, Outcome, ReviewPolicy, Snapshot, Verdict, VerifyLevel};
use crate::fold::{Closed, Fold, StepFact};
use crate::history::{History, PastCall};
use crate::scriptchooser::ResetArgs;
use crate::work::{RunsAs, Work};

/// The label of the engine's own check of the final commit; no chooser may use it.
pub const FINAL_CHECK: &str = "final-check";

/// The label of the engine's setup step.
pub const SETUP: &str = "setup";

/// The label of the record step, also of an ending the engine itself decides.
pub const RECORD: &str = "record";

/// How many endings without a result (`no-result` or `timeout`) one call may have.
pub const ENDINGS_MAX: usize = 6;

/// How many `no-result` endings in a row stop the build: one is retried at once.
pub const STREAK_MAX: usize = 2;

/// What the engine does with a chooser's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Ruled {
    Call(Call),
    End(Ending),
    /// Check the final commit first ([`final_check`]), then ask again.
    FinalCheck,
    /// Stop the build without an outcome; a plain resume continues it.
    Halt(String),
    /// The answer breaks a rule: the driver ends with this error, without an outcome.
    Refuse(String),
}

/// The call of the engine's own check.
pub fn final_check() -> Call {
    Call::new(FINAL_CHECK, Work::Check, &CallArgs { gates: vec!["tests".into()], ..CallArgs::default() })
}

/// What the engine does with the answer `next` of a chooser.
pub fn settle(fold: &Fold, next: Next) -> Ruled {
    match next {
        Next::Stop(why) => Ruled::Refuse(why),
        Next::Call(call) => settle_call(fold, call),
        // A timeout or a usage limit ends the build, whatever ending the chooser asks for.
        Next::End(end) if fold.limit.is_some() => {
            Ruled::End(Ending { label: end.label, review_policy: end.review_policy, asked: end.asked, ..standing(fold).expect("a limit stands") })
        }
        Next::End(end) if matches!(end.outcome, Outcome::Pass | Outcome::Done) => match half_reset(fold) {
            Some(c) => Ruled::Refuse(gives_up_reset(fold, &c, &format!("the ending {}", end.outcome))),
            None if end.outcome == Outcome::Pass => settle_pass(fold, end),
            None => done_problem(fold).map_or(Ruled::End(end), Ruled::Refuse),
        },
        Next::End(end) => Ruled::End(end),
    }
}

/// The ending of the `limit.hit` that stands, if one does: its own limit, or `no-result` for
/// a step timeout that was the last ending its call may have.
fn standing(fold: &Fold) -> Option<Ending> {
    let hit = fold.limit.as_ref()?;
    let last = unfinished(fold).filter(|c| hit.limit_kind == LimitKind::Time && c.label == hit.block && endings(c) >= ENDINGS_MAX);
    Some(last.map_or_else(|| at_limit(hit), |c| used_up(&c)))
}

fn settle_call(fold: &Fold, call: Call) -> Ruled {
    if call.label == FINAL_CHECK {
        return Ruled::Refuse(format!("{FINAL_CHECK} is the engine's own check; a call needs another label"));
    }
    // A timeout or a usage limit ends the build, also for a chooser that would go on.
    if let Some(end) = standing(fold) {
        return Ruled::End(end);
    }
    let tried = unfinished(fold).filter(|c| c.label == call.label && c.op == call.op);
    if let Some(c) = tried.as_ref().filter(|c| endings(c) >= ENDINGS_MAX) {
        return Ruled::End(used_up(c));
    }
    if let Some(max) = fold.max_sessions.filter(|max| call.runs_as == RunsAs::Session && fold.sessions >= *max) {
        return Ruled::End(at_limit(&LimitHit::new(LimitKind::Sessions, &call.label, None, max.into())));
    }
    if let Some(c) = half_reset(fold).filter(|c| c.label != call.label || c.op != call.op) {
        return Ruled::Refuse(gives_up_reset(fold, &c, &call.label));
    }
    if call.op == Work::Reset
        && let Err(why) = reset_target(fold, &call)
    {
        return Ruled::Refuse(why);
    }
    let Some(c) = tried else { return Ruled::Call(call) };
    if streak(&c) >= STREAK_MAX {
        let last = c.tries.last().expect("a call has a try");
        return Ruled::Halt(format!("step {} ended twice in a row without a result; see {}", c.label, last.dir));
    }
    Ruled::Call(call)
}

/// Where a `reset` goes: the base commit or a recorded head ([`Fold::recorded_head`]).
pub fn reset_target(fold: &Fold, call: &Call) -> Result<Snapshot, String> {
    let asked = call.args.get(SCRIPT).and_then(|a| a.as_object()).ok_or("a reset without its arguments")?;
    let to = ResetArgs::of(asked).map_err(|m| format!("reset: {m}"))?.to;
    if fold.recorded_head(&to) {
        return Ok(to);
    }
    let what = "it takes the whole id of the base commit or of a head this build recorded, as lane.base and lane.head give it";
    Err(format!("reset cannot go to {}: {what}", to.only_commit()))
}

/// The unfinished `reset` that has moved the head already, if there is one. The script has not
/// been told, so nothing but the same reset may follow it.
fn half_reset(fold: &Fold) -> Option<PastCall> {
    unfinished(fold).filter(|c| c.op == Work::Reset && c.before != fold.head)
}

fn gives_up_reset(fold: &Fold, c: &PastCall, asked: &str) -> String {
    let id = fold.build.as_ref().map_or("", |b| b.id.as_str());
    let back = format!("lanefactory resume-build {id} --from {}", c.id);
    format!("{} has moved head and is not finished, and the lane asks for {asked} instead; {back} undoes it", c.id)
}

fn settle_pass(fold: &Fold, end: Ending) -> Ruled {
    if let Some(why) = pass_problem(fold, end.review_policy) {
        return Ruled::Refuse(why);
    }
    if fold.verify_level() == VerifyLevel::Full {
        return Ruled::End(end);
    }
    // The newest check the engine itself made of the final commit, since the last correction:
    // a corrected build has it made again.
    let since = |s: &&StepFact| s.n > fold.corrected_after;
    let own = fold.kept_steps().rev().filter(since).find(|s| is_final_check(&s.block, s.op) && s.before == fold.head);
    match own.and_then(|s| Some((s, s.closed.as_ref()?))) {
        Some((s, Closed::Result { verdict: verdict @ (Verdict::Rejected | Verdict::Failed), reason, .. })) => {
            let origin = Origin { block: s.block.clone(), attempt: Some(s.attempt), verdict: Some(*verdict), reason: reason.clone() };
            Ruled::End(Ending { outcome: Outcome::Fail, origin, question: None, limit: None, ..end })
        }
        _ => Ruled::FinalCheck,
    }
}

/// Why the build does not pass with its reviews as they are, if it does not: nothing changed,
/// a label whose newest review rejected the final commit (a waiver does not help), or no
/// review of that commit and no waiver ([`ReviewPolicy::None`]). The passed check it also
/// needs is [`Fold::verify_level`].
pub fn pass_problem(fold: &Fold, policy: ReviewPolicy) -> Option<String> {
    if at_base(fold) {
        return Some("the build does not pass: nothing changed since the base commit".into());
    }
    let mut reviews = fold.reviews.iter().filter(|r| Some(&r.snapshot) == fold.head.as_ref()).peekable();
    if policy == ReviewPolicy::Required && reviews.peek().is_none() {
        let how = "call lane.review() first, or write lane.finish(review=False)";
        return Some(format!("the build does not pass: no review of the final commit; {how}"));
    }
    let r = reviews.find(|r| r.verdict != Verdict::Ok)?;
    Some(format!("the build does not pass: the newest review of {} rejected the final commit", r.block))
}

/// Why the build does not end `done`, if it does not: the head is not the base commit.
pub fn done_problem(fold: &Fold) -> Option<String> {
    let why = "the build is not done: head is no longer the base commit; a change ends with lane.finish() or lane.fail()";
    (!at_base(fold)).then(|| why.into())
}

/// Whether the head is the base commit.
fn at_base(fold: &Fold) -> bool {
    fold.head.as_ref().map(|h| h.only_commit()) == fold.build.as_ref().map(|b| b.only_repo().base.as_str())
}

/// Whether a step is the engine's own check.
pub fn is_final_check(label: &str, op: Work) -> bool {
    label == FINAL_CHECK && op == Work::Check
}

/// The call a further try would continue, with the reopens the history gives its tries.
fn unfinished(fold: &Fold) -> Option<PastCall> {
    History::of(fold, |_| Ok(Default::default())).ok()?.unfinished
}

/// The tries of `c` that ended without a result; a usage limit, a stopped or lost driver and
/// a runtime that did not start say nothing about the session.
fn endings(c: &PastCall) -> usize {
    let without = |t: &&crate::history::Try| matches!(t.closed, Some(Closed::Interrupted(InterruptReason::NoResult | InterruptReason::Timeout)));
    c.tries.iter().filter(without).count()
}

/// The `no-result` endings in a row at the end of `c`, since it was last reopened.
fn streak(c: &PastCall) -> usize {
    let silent = Some(Closed::Interrupted(InterruptReason::NoResult));
    c.tries.iter().rev().take_while(|t| t.closed == silent && t.reopened.is_empty()).count()
}

/// The ending of a build whose call `c` has used up its endings without a result.
fn used_up(c: &PastCall) -> Ending {
    let attempt = c.tries.last().map(|t| t.attempt);
    at_limit(&LimitHit::new(LimitKind::NoResult, &c.label, attempt, ENDINGS_MAX as u64))
}

/// The ending of a build at the limit `hit`.
pub fn at_limit(hit: &LimitHit) -> Ending {
    Ending {
        label: RECORD.into(),
        outcome: Outcome::Limit,
        origin: Origin { block: hit.block.clone(), attempt: hit.attempt, verdict: None, reason: None },
        question: None,
        limit: Some(Limit { kind: hit.limit_kind, block: hit.block.clone(), value: hit.value }),
        review_policy: ReviewPolicy::Required,
        asked: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Artifact, ChangeDetail, CheckDetail, Event, EventData, Evidence, Finding, GateEntry, GateReason, GateResult, MAIN_REPO, RecordDetail, ResultBy,
        ResultDetail, ResultFile, Review, ReviewDetail, Severity, Snapshot, StepOpened, StepRef, StepResult, VerifyRecorded,
    };
    use crate::log::Refusal;
    use crate::reducer;
    use crate::testutil;
    use serde_json::json;

    /// A script build in memory: a test names each request, the engine answers it
    /// ([`testutil::ruled`]) and the reducer's guards open its step.
    #[derive(Clone)]
    struct Build(Fold);

    fn call(label: &str, op: Work) -> Call {
        Call::new(label, op, &CallArgs::default())
    }

    fn end(outcome: Outcome, review_policy: ReviewPolicy) -> Ending {
        Ending {
            label: "record".into(),
            outcome,
            origin: Origin { block: "setup".into(), attempt: Some(1), verdict: Some(Verdict::Ok), reason: None },
            question: None,
            limit: None,
            review_policy,
            asked: None,
        }
    }

    impl Build {
        /// Setup is done; the head is the base commit.
        fn new() -> Build {
            Build(testutil::set_up(testutil::created("b")))
        }

        fn apply(&mut self, events: Result<Vec<EventData>, Refusal>) {
            for data in events.unwrap_or_else(|r| panic!("refused: {}", r.0)) {
                testutil::apply(&mut self.0, data).unwrap();
            }
        }

        /// What the engine does with the request for `op` labelled `label`.
        fn ruled(&self, label: &str, op: Work) -> Ruled {
            testutil::ruled(&self.0, label, op.as_str(), json!({}), &[])
        }

        fn open(&mut self, label: &str, op: Work) -> StepOpened {
            let Ruled::Call(c) = self.ruled(label, op) else { panic!("{:?}", self.ruled(label, op)) };
            assert_eq!((c.label.as_str(), c.op), (label, op));
            let s = reducer::open_call(&self.0, &c, "t").unwrap_or_else(|r| panic!("refused: {}", r.0));
            self.apply(Ok(vec![EventData::StepOpened(s.clone())]));
            s
        }

        fn result(s: &StepOpened, verdict: Verdict, artifacts: Vec<Artifact>, detail: ResultDetail) -> StepResult {
            StepResult {
                block: s.block.clone(),
                kind: s.kind,
                attempt: s.attempt,
                verdict,
                by: ResultBy::Driver,
                reason: (verdict == Verdict::Failed).then(|| "broken".into()),
                artifacts,
                files: match s.op {
                    Work::Change | Work::Review => vec![ResultFile::of("r", b"")],
                    _ => vec![],
                },
                detail,
            }
        }

        fn close(&mut self, s: &StepOpened, verdict: Verdict, artifacts: Vec<Artifact>, detail: ResultDetail) {
            self.apply(reducer::close_result(&self.0, None, Build::result(s, verdict, artifacts, detail)));
        }

        /// A change to `commit`.
        fn change(mut self, commit: &str) -> Build {
            let s = self.open("implement", Work::Change);
            let detail = ChangeDetail { summary: "s".into(), question: None, result: "r".into() };
            self.close(&s, Verdict::Ok, vec![Artifact::at_snapshot("commit", &Snapshot::of_only_repo(commit))], ResultDetail::Change(detail));
            self
        }

        fn review(mut self, label: &str, verdict: Verdict) -> Build {
            let s = self.open(label, Work::Review);
            let blocking = Finding { severity: Severity::Blocking, text: "no".into(), location: None, reviewer: None };
            let findings = if verdict == Verdict::Rejected { vec![blocking] } else { vec![] };
            let judged = Artifact::at_snapshot("diff-findings", self.0.head.as_ref().unwrap());
            self.close(&s, verdict, vec![judged], ResultDetail::Review(ReviewDetail { summary: "s".into(), findings, result: "r".into() }));
            self
        }

        fn check(mut self, label: &str, verdict: Verdict) -> Build {
            let s = self.open(label, Work::Check);
            self.checked(&s, verdict);
            self
        }

        /// The engine's own check, run as the driver does.
        fn final_check(mut self, verdict: Verdict) -> Build {
            let s = reducer::open_final_check(&self.0, "t").unwrap();
            self.apply(Ok(vec![EventData::StepOpened(s.clone())]));
            self.checked(&s, verdict);
            self
        }

        fn checked(&mut self, s: &StepOpened, verdict: Verdict) {
            let (result, reason) = match verdict {
                Verdict::Ok => (GateResult::Pass, None),
                Verdict::Rejected => (GateResult::Fail, Some(GateReason::Exit)),
                _ => (GateResult::Error, Some(GateReason::Spawn)),
            };
            let gate = GateEntry {
                gate: "tests".into(),
                index: 0,
                repo: MAIN_REPO.into(),
                argv: vec!["t".into()],
                result,
                exit: None,
                signal: None,
                reason,
                duration_ms: 1,
                out: "o".into(),
                evidence: Evidence::Full,
                digest: None,
                selected: None,
            };
            let head = self.0.head.clone().unwrap();
            let record = VerifyRecorded {
                block: s.block.clone(),
                attempt: s.attempt,
                snapshot: head.clone(),
                contract: None,
                evidence: Evidence::Full,
                verdict,
                gates: vec![gate],
            };
            let detail = ResultDetail::Check(CheckDetail { gate: None, evidence: None });
            let r = Build::result(s, verdict, vec![Artifact::at_snapshot("gate-record", &head)], detail);
            self.apply(reducer::close_check(&self.0, record, r));
        }

        /// The next try of `label`, a change, which ends without a result.
        fn ends(&mut self, label: &str, reason: InterruptReason) {
            self.ends_as(label, Work::Change, reason);
        }

        fn ends_as(&mut self, label: &str, op: Work, reason: InterruptReason) {
            let s = self.open(label, op);
            let step = StepRef { block: s.block, attempt: s.attempt };
            self.apply(reducer::interrupt(&self.0, &step, reason, None, None, 90));
        }

        /// Records the ending and its outcome.
        fn finish(&mut self, e: &Ending) {
            self.apply(reducer::admit_ending(&self.0, e, "t"));
            let s = self.0.open.clone().unwrap();
            let r = StepResult {
                block: s.block,
                kind: s.kind,
                attempt: s.attempt,
                verdict: Verdict::Ok,
                by: ResultBy::Driver,
                reason: None,
                artifacts: vec![Artifact::file("handoff", "handoff.md", b"h")],
                files: vec![],
                detail: ResultDetail::Record(RecordDetail { outcome: e.outcome }),
            };
            self.apply(reducer::close_result(&self.0, None, r));
            self.apply(reducer::set_outcome(&self.0));
        }

        /// A plain resume at `label`.
        fn resume(&mut self, label: &str) {
            self.apply(reducer::reopen(&self.0, None, Some(label), None));
        }

        fn asks(&self, label: &str) -> Ruled {
            self.ruled(label, Work::Change)
        }

        fn passes(&self, policy: ReviewPolicy) -> Ruled {
            let args = if policy == Waived { json!({"review": false}) } else { json!({}) };
            testutil::ruled(&self.0, "finish", "finish", args, &[])
        }

        /// The pass is refused with `why`, here, by the guard and by the fold.
        fn refuses(&self, policy: ReviewPolicy, why: &str) {
            let e = end(Outcome::Pass, policy);
            assert!(matches!(self.passes(policy), Ruled::Refuse(m) if m.contains(why)), "{why}: {:?}", self.passes(policy));
            assert!(reducer::admit_ending(&self.0, &e, "t").unwrap_err().0.contains(why), "{why}");
            let mut forged = reducer::admit_ending(&self.0, &end(Outcome::Fail, policy), "t").unwrap();
            let Some(EventData::StepOpened(s)) = forged.last_mut() else { panic!("no record step") };
            s.ending.as_mut().unwrap().outcome = Outcome::Pass;
            let event = Event { v: crate::event::LOG_VERSION, seq: self.0.last_seq + 1, ts: "t".into(), data: forged.remove(0) };
            assert!(self.0.clone().apply(&event).is_err(), "{why}: the fold");
        }

        /// The pass is admitted with this review status.
        fn passed(mut self, policy: ReviewPolicy, review: Review) {
            let Ruled::End(e) = self.passes(policy) else { panic!("{:?}", self.passes(policy)) };
            assert_eq!((e.outcome, e.review_policy), (Outcome::Pass, policy));
            self.finish(&e);
            let set = self.0.outcome_set.as_ref().unwrap();
            assert_eq!((set.outcome, set.verify, set.review), (Outcome::Pass, VerifyLevel::Full, review));
        }
    }

    use ReviewPolicy::{None as Waived, Required};
    use Verdict::{Failed, Ok as Good, Rejected};

    #[test]
    fn a_rejecting_label_refuses_a_pass_whatever_the_others_and_the_waiver_say() {
        for (first, second) in [(Good, Rejected), (Rejected, Good)] {
            let b = Build::new().change("c1").check("verify", Good).review("style", first).review("security", second);
            let label = if first == Rejected { "style" } else { "security" };
            for policy in [Required, Waived] {
                b.refuses(policy, &format!("the newest review of {label} rejected the final commit"));
            }
            // The same label's next review of that commit replaces its verdict.
            b.review(label, Good).passed(Required, Review::Ok);
        }
    }

    #[test]
    fn a_review_of_an_older_commit_does_not_count() {
        let b = Build::new().change("c1").review("review", Good).change("c2").check("verify", Good);
        b.refuses(Required, "no review of the final commit; call lane.review() first, or write lane.finish(review=False)");
        b.passed(Waived, Review::None);
        // Nor does its rejection.
        Build::new().change("c1").review("review", Rejected).change("c2").check("verify", Good).passed(Waived, Review::None);
    }

    #[test]
    fn a_pass_with_a_waiver_says_so_only_without_a_review() {
        let b = Build::new().change("c1").check("verify", Good);
        assert_eq!(b.0.review_status(), Review::Unreviewed, "not a pass yet");
        b.clone().passed(Waived, Review::None);
        b.review("review", Good).passed(Waived, Review::Ok);
    }

    #[test]
    fn nothing_changed_is_no_pass() {
        let b = Build::new().check("verify", Good);
        b.refuses(Waived, "nothing changed since the base commit");
        b.change("c1").review("review", Good).change("base").refuses(Required, "nothing changed since the base commit");
    }

    #[test]
    fn a_check_of_an_older_commit_does_not_count_and_one_of_the_final_commit_does_from_anywhere() {
        let b = Build::new().change("c1").check("verify", Good).change("c2");
        assert_eq!(b.passes(Waived), Ruled::FinalCheck);
        assert!(reducer::admit_ending(&b.0, &end(Outcome::Pass, Waived), "t").unwrap_err().0.contains("no check of the final commit passed"));
        // Back at the commit that passed, after a check of another one that did not.
        b.check("verify", Rejected).change("c1").passed(Waived, Review::None);
    }

    #[test]
    fn the_engine_checks_the_final_commit_itself() {
        let b = Build::new().change("c1");
        assert_eq!(b.passes(Waived), Ruled::FinalCheck);
        b.refuses(Required, "no review of the final commit");
        let ok = b.clone().final_check(Good);
        assert!(reducer::open_final_check(&ok.0, "t").is_err(), "it has passed");
        ok.passed(Waived, Review::None);
        for verdict in [Rejected, Failed] {
            let mut no = b.clone().final_check(verdict);
            let Ruled::End(e) = no.passes(Waived) else { panic!("{:?}", no.passes(Waived)) };
            assert_eq!((e.outcome, e.origin.block.as_str(), e.origin.attempt, e.origin.verdict), (Outcome::Fail, FINAL_CHECK, Some(1), Some(verdict)));
            assert!(reducer::admit_ending(&no.0, &end(Outcome::Pass, Waived), "t").unwrap_err().0.contains("ends fail, not pass"));
            // Another commit gets its own check.
            assert_eq!(no.clone().change("c2").passes(Waived), Ruled::FinalCheck);
            no.finish(&e);
            assert_eq!(no.0.outcome, Some(Outcome::Fail));
        }
    }

    #[test]
    fn the_engines_check_is_no_call_of_the_history() {
        let labels = |b: &Build| {
            let h = History::of(&b.0, |_| Ok(Default::default())).unwrap();
            (h.finished.iter().map(|c| c.id.clone()).collect::<Vec<_>>(), h.unfinished.map(|c| c.id))
        };
        let mut b = Build::new().change("c1");
        b.ends("more", InterruptReason::DriverLost);
        assert_eq!(labels(&b), (vec!["setup".to_string(), "implement".into()], Some("more".to_string())));
        // Interrupted, resumed and run again: the reopen goes to the try before it.
        let s = reducer::open_final_check(&b.0, "t").unwrap();
        b.apply(Ok(vec![EventData::StepOpened(s)]));
        b.resume("unused");
        assert_eq!(b.0.steps.last().unwrap().reopened[0].block, FINAL_CHECK);
        assert_eq!(b.passes(Waived), Ruled::FinalCheck);
        let b = b.final_check(Good);
        assert_eq!((b.0.steps.last().unwrap().use_n, b.0.steps.last().unwrap().try_n), (1, 2));
        assert_eq!(labels(&b), (vec!["setup".to_string(), "implement".into()], None), "it drops the unfinished call");
        let h = History::of(&b.0, |_| Ok(Default::default())).unwrap();
        assert_eq!(h.finished[1].tries[0].reopened.len(), 1);
        // A chooser's call cannot take its label.
        for op in [Work::Check, Work::Change] {
            assert!(matches!(settle(&b.0, Next::Call(call(FINAL_CHECK, op))), Ruled::Refuse(m) if m.contains("the engine's own check")));
            assert!(reducer::open_call(&b.0, &call(FINAL_CHECK, op), "t").is_err());
        }
    }

    use InterruptReason::{DriverLost, DriverStopped, NoResult, SpawnFailed, Timeout, UsageLimit};

    #[test]
    fn the_second_no_result_in_a_row_stops_until_a_resume() {
        let mut b = Build::new();
        b.ends("x", NoResult);
        assert!(matches!(b.asks("x"), Ruled::Call(c) if c.label == "x" && c.op == Work::Change));
        b.ends("x", NoResult);
        assert!(matches!(b.asks("x"), Ruled::Halt(m) if m == "step x ended twice in a row without a result; see steps/03-x-a2"));
        assert!(reducer::open_call(&b.0, &call("x", Work::Change), "t").unwrap_err().0.contains("twice in a row"));
        assert!(matches!(b.asks("y"), Ruled::Call(c) if c.label == "y" && c.op == Work::Change), "another call is not its retry");
        b.resume("x");
        b.ends("x", NoResult);
        assert!(matches!(b.asks("x"), Ruled::Call(_)));
        // Another kind of ending between two is no row.
        for between in [DriverLost, DriverStopped, SpawnFailed] {
            let mut b = b.clone();
            b.ends("x", between);
            b.ends("x", NoResult);
            assert!(matches!(b.asks("x"), Ruled::Call(_)), "{between}");
        }
    }

    /// `reason` as the driver leaves it: the ending of a limit recorded and resumed.
    fn end_and_resume(b: &mut Build, reason: InterruptReason) {
        b.ends("x", reason);
        match b.asks("x") {
            Ruled::End(e) => {
                b.finish(&e);
                b.apply(reducer::reopen(&b.0, None, None, None));
            }
            _ => b.resume("x"),
        }
    }

    #[test]
    fn the_sixth_ending_without_a_result_ends_the_build() {
        for last in [NoResult, Timeout] {
            let mut b = Build::new();
            for n in 0..5 {
                end_and_resume(&mut b, if n % 2 == 0 { NoResult } else { Timeout });
                // None of these is one of the six.
                for free in [UsageLimit, DriverStopped, DriverLost, SpawnFailed] {
                    end_and_resume(&mut b, free);
                }
                assert!(matches!(b.asks("x"), Ruled::Call(_)), "after {}", n + 1);
            }
            b.ends("x", last);
            let Ruled::End(e) = b.asks("x") else { panic!("{:?}", b.asks("x")) };
            assert_eq!((e.outcome, e.limit.clone()), (Outcome::Limit, Some(Limit { kind: LimitKind::NoResult, block: "x".into(), value: 6 })));
            assert_eq!(e.origin.attempt, Some(26));
            if last == Timeout {
                // A chooser that ends with the timeout's own limit gets the same.
                let time = at_limit(b.0.limit.as_ref().unwrap());
                assert_eq!(settle(&b.0, Next::End(time.clone())), Ruled::End(Ending { review_policy: time.review_policy, ..e.clone() }));
                assert!(reducer::admit_ending(&b.0, &time, "t").unwrap_err().0.contains("limit no-result"));
            }
            assert!(reducer::open_call(&b.0, &call("x", Work::Change), "t").unwrap_err().0.contains("the build ends limit"));
            b.finish(&e);
            assert_eq!(b.0.outcome_set.as_ref().unwrap().limit_kind, Some(LimitKind::NoResult));
            for answer in [None, Some("go on")] {
                let why = reducer::reopen(&b.0, answer, None, None).unwrap_err().0;
                assert_eq!(
                    why,
                    "build b ended limit (no-result): six sessions of x ended without a result; run lanefactory resume-build b --from x, which starts that call anew"
                );
            }
        }
    }

    #[test]
    fn a_standing_limit_ends_the_build_also_for_a_chooser_that_goes_on() {
        for (reason, kind) in [(Timeout, LimitKind::Time), (UsageLimit, LimitKind::Usage)] {
            let mut b = Build::new();
            b.ends("x", reason);
            for label in ["x", "y"] {
                assert!(matches!(b.asks(label), Ruled::End(e) if e.limit.as_ref().is_some_and(|l| l.kind == kind)), "{reason} {label}");
                // The script chooser ends by itself; a call from any other does not get past the limit.
                let c = call(label, Work::Change);
                let ruled = settle(&b.0, Next::Call(c.clone()));
                assert!(matches!(&ruled, Ruled::End(e) if e.limit.as_ref().is_some_and(|l| l.kind == kind)), "{reason} {label}: {ruled:?}");
                assert!(reducer::open_call(&b.0, &c, "t").unwrap_err().0.contains("the build ends limit"), "{reason} {label}");
            }
        }
    }

    /// A chooser that asks for any other ending while a limit stands gets the limit.
    fn only_the_limit_ends(b: &Build, kind: LimitKind) -> Ending {
        let sessions = Limit { kind: LimitKind::Sessions, block: "review".into(), value: 3 };
        let asked = [
            end(Outcome::Pass, Waived),
            end(Outcome::Pass, Required),
            end(Outcome::Fail, Waived),
            end(Outcome::Blocked, Waived),
            Ending { limit: Some(sessions), ..end(Outcome::Limit, Waived) },
        ];
        for e in &asked {
            let Ruled::End(got) = settle(&b.0, Next::End(e.clone())) else { panic!("{e:?}") };
            assert_eq!((got.outcome, got.limit.as_ref().map(|l| l.kind)), (Outcome::Limit, Some(kind)), "{e:?}");
            assert_eq!((got.origin.block.as_str(), got.review_policy), ("review", e.review_policy));
            let why = reducer::admit_ending(&b.0, e, "t").unwrap_err().0;
            assert!(why.contains(&format!("the build ends limit, not {}: limit {kind}", e.outcome)), "{why}");
        }
        assert!(reducer::open_final_check(&b.0, "t").unwrap_err().0.contains("a limit stands"));
        let Ruled::End(limit) = b.passes(Waived) else { unreachable!() };
        // The fold refuses the endings too.
        for outcome in [Outcome::Pass, Outcome::Fail, Outcome::Blocked] {
            let mut forged = reducer::admit_ending(&b.0, &limit, "t").unwrap();
            let Some(EventData::StepOpened(mut s)) = forged.pop() else { panic!("no record step") };
            let e = s.ending.as_mut().unwrap();
            (e.outcome, e.limit_kind) = (outcome, None);
            let event = Event { v: crate::event::LOG_VERSION, seq: b.0.last_seq + 1, ts: "t".into(), data: EventData::StepOpened(s) };
            assert!(b.0.clone().apply(&event).unwrap_err().contains("while a limit stands"), "{outcome}");
        }
        limit
    }

    #[test]
    fn a_standing_limit_ends_the_build_also_for_a_chooser_that_ends_otherwise() {
        for (reason, kind) in [(Timeout, LimitKind::Time), (UsageLimit, LimitKind::Usage)] {
            // With and without the check a pass needs.
            for b in [Build::new().change("c1").check("verify", Good), Build::new().change("c1")] {
                let mut b = b;
                b.ends_as("review", Work::Review, reason);
                let e = only_the_limit_ends(&b, kind);
                b.finish(&e);
                assert_eq!(b.0.outcome, Some(Outcome::Limit));
                // Resumed, the limit stands no longer.
                b.apply(reducer::reopen(&b.0, None, None, None));
                assert!(!matches!(b.passes(Waived), Ruled::End(e) if e.outcome == Outcome::Limit));
            }
        }
    }

    #[test]
    fn a_sixth_timeout_ends_no_result_also_for_a_chooser_that_asks_for_a_pass() {
        let mut b = Build::new().change("c1").check("verify", Good);
        for _ in 0..5 {
            b.ends_as("review", Work::Review, Timeout);
            let e = only_the_limit_ends(&b, LimitKind::Time);
            b.finish(&e);
            b.apply(reducer::reopen(&b.0, None, None, None));
        }
        b.ends_as("review", Work::Review, Timeout);
        let e = only_the_limit_ends(&b, LimitKind::NoResult);
        b.finish(&e);
        assert_eq!(b.0.outcome_set.as_ref().unwrap().limit_kind, Some(LimitKind::NoResult));
    }

    #[test]
    fn a_dropped_call_counts_anew() {
        let mut b = Build::new();
        for _ in 0..5 {
            end_and_resume(&mut b, NoResult);
        }
        b.ends("x", NoResult);
        assert!(matches!(b.asks("x"), Ruled::End(_)));
        let mut b = b.change("c1");
        b.ends("x", NoResult);
        assert!(matches!(b.asks("x"), Ruled::Call(_)));
    }
}
