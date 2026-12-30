//! The fold: build state as a pure function of the log (contract section 3). It holds what
//! happened, never what comes next: that is the chooser's ([`crate::chooser`]). Every
//! complete line is applied in order; a line that breaks the log's rules (a step closed that
//! is not open, an outcome that disagrees with the admitted ending, …) is corruption at that
//! line.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::event::{
    AdmittedEnding, Back, BuildCreated, CallKept, CheckDetail, CheckEvidence, Corrected, Event, EventData, Evidence, Finding, GateEntry, GateReason,
    GateResult, HeadSet, InterruptReason, LimitHit, LimitKind, MAIN_REPO, MergeEnded, MergeMoved, MergePrepared, MergeStarted, MergeTested, Outcome,
    OutcomeSet, RefsSaved, ReopenReason, Reopened, ResultBy, ResultDetail, ResultFile, Review, ReviewRecorded, ScriptVersion, SelectedVerdict, Snapshot,
    StepInterrupted, StepOpened, StepRef, StepResult, StopCause, UsageStop, Verdict, VerifyLevel, VerifyRecorded, finding_counts, recorded_on,
};
use crate::merge::TEST_ROUNDS;
use crate::rules::{done_problem, pass_problem};
use crate::work::{BlockType, RunsAs, Work};

/// The session recorded for the open step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub pid: u32,
    pub pgid: u32,
    pub started: String,
}

/// The open step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenStep {
    pub n: u32,
    pub block: String,
    #[serde(rename = "type")]
    pub kind: BlockType,
    /// What the step does ([`Work`]): the detail kind and the artifacts its result must have.
    pub op: Work,
    pub attempt: u32,
    pub token: String,
    pub dir: String,
    pub runs_as: RunsAs,
    pub repair_of: Option<StepRef>,
    pub session: Option<SessionInfo>,
    /// The reviewers of a review step opened with several, in their order; such a step has
    /// its sessions in `sessions`, never in `session`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    /// Reviewer to its session.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, SessionInfo>,
    /// Reviewer to its accepted review.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub reviews: BTreeMap<String, ReviewRecorded>,
    /// A check step's `verify.recorded` (snapshot and verdict), once written. Derived from
    /// the step's own events, so not part of the serialised state.
    #[serde(skip)]
    pub verified: Option<(Snapshot, Verdict)>,
    /// Whether a reset step has its `head.set`. Derived.
    #[serde(skip)]
    pub moved: bool,
}

impl OpenStep {
    /// Whether the step takes a `session.started` of `reviewer` (`None` in a step without
    /// reviewers): each reviewer, else the step, has one session.
    pub fn takes_session(&self, reviewer: Option<&str>) -> bool {
        self.runs_as == RunsAs::Session
            && match reviewer {
                None => self.reviewers.is_empty() && self.session.is_none(),
                Some(r) => self.lists(r) && !self.sessions.contains_key(r),
            }
    }

    /// Whether the step can close `spawn-failed`: a session it should have was never started.
    pub fn misses_session(&self) -> bool {
        self.runs_as == RunsAs::Session && if self.reviewers.is_empty() { self.session.is_none() } else { self.sessions.len() < self.reviewers.len() }
    }

    /// Whether `reviewer` is one of the step's reviewers.
    pub fn lists(&self, reviewer: &str) -> bool {
        self.reviewers.iter().any(|r| r == reviewer)
    }

    /// An open session step of `block` with these reviewers.
    #[cfg(test)]
    pub(crate) fn for_tests(block: &str, reviewers: &[&str]) -> OpenStep {
        OpenStep {
            n: 5,
            block: block.into(),
            kind: BlockType::Review,
            op: Work::Review,
            attempt: 1,
            token: "t".into(),
            dir: format!("steps/05-{block}-a1"),
            runs_as: RunsAs::Session,
            repair_of: None,
            session: None,
            reviewers: reviewers.iter().map(|r| r.to_string()).collect(),
            sessions: BTreeMap::new(),
            reviews: BTreeMap::new(),
            verified: None,
            moved: false,
        }
    }

    fn has_review(&self, verdict: Verdict) -> bool {
        self.reviews.values().any(|r| r.verdict == verdict)
    }
}

/// The newest accepted artifact of a kind: its [`crate::event::Artifact`] entry, the step
/// that produced it and that step's verdict (M2 contract section 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Produced {
    pub path: Option<String>,
    pub sha256: Option<String>,
    pub snapshot: Option<Snapshot>,
    pub block: String,
    pub attempt: u32,
    pub verdict: Verdict,
}

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Closed {
    /// With a `step.result`: the reason of a `failed` one, the question of a `blocked` one.
    Result { verdict: Verdict, reason: Option<String>, question: Option<String> },
    /// Without a result.
    Interrupted(InterruptReason),
}

impl Closed {
    /// Whether the call is finished: it is when its step ended `ok`, `rejected` or `failed`; a
    /// step that asked or left no result leaves it to a further try.
    pub fn finishes(&self) -> bool {
        matches!(self, Closed::Result { verdict, .. } if *verdict != Verdict::Blocked)
    }

    /// The verdict, or the reason of the interruption.
    fn how(&self) -> &'static str {
        match self {
            Closed::Result { verdict, .. } => verdict.as_str(),
            Closed::Interrupted(reason) => reason.as_str(),
        }
    }
}

/// One step of the log: a try of a call, or of recording the ending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepFact {
    pub n: u32,
    /// The label of the call.
    pub block: String,
    pub op: Work,
    pub attempt: u32,
    /// Which call of the label, and which try of that call. A call dropped for another one
    /// gives its number back, so two calls can have the same `use`: try 1 starts a call.
    #[serde(rename = "use")]
    pub use_n: u32,
    #[serde(rename = "try")]
    pub try_n: u32,
    pub dir: String,
    pub args_sha256: String,
    /// The head when the step opened, and after a result `ok`, `rejected` or `failed`.
    pub before: Option<Snapshot>,
    pub after: Option<Snapshot>,
    /// None while the step is open.
    pub closed: Option<Closed>,
    /// The files of its result; before that, and without one, those of its recorded reviews.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ResultFile>,
    /// The `reopened` events between this step and the next.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reopened: Vec<Reopened>,
    /// What a script is told of the step beside the above: the `line` it was asked for at, the
    /// gate entries of its `verify.recorded` and its result. Not part of the serialised state.
    #[serde(skip)]
    pub line: Option<String>,
    #[serde(skip)]
    pub gates: Vec<GateEntry>,
    #[serde(skip)]
    pub result: Option<StepResult>,
    /// Taken out of the kept history by a `corrected`: it is in the log, and decides and
    /// informs nothing any more.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
    /// The `call.kept` events of its call. Not part of the serialised state.
    #[serde(skip)]
    pub kept: Vec<CallKept>,
}

impl StepFact {
    fn finished(&self) -> bool {
        self.closed.as_ref().is_some_and(Closed::finishes)
    }

    /// The gate entry that decided the check of this step, once closed with a result.
    pub fn deciding(&self) -> Option<&GateEntry> {
        deciding(self.result.as_ref()?, &self.gates)
    }
}

/// The entry among `gates` that decided the check with this result: the one the result names, else
/// the last when it did not pass. None for a check that passed.
pub fn deciding<'a>(result: &StepResult, gates: &'a [GateEntry]) -> Option<&'a GateEntry> {
    match &result.detail {
        ResultDetail::Check(_) if result.verdict == Verdict::Ok => None,
        ResultDetail::Check(CheckDetail { gate: Some(by), .. }) => gates.iter().find(|g| g.gate == by.gate && g.index == by.index),
        ResultDetail::Check(_) => gates.last().filter(|g| matches!(g.result, GateResult::Fail | GateResult::Error)),
        _ => None,
    }
}

/// The newest verdict of a check or review label on one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Judged {
    pub snapshot: Snapshot,
    pub block: String,
    pub attempt: u32,
    pub verdict: Verdict,
    /// The numbers of blocking and minor findings; zero for a check.
    pub blocking: u32,
    pub minor: u32,
}

/// The merge status of a build (M2.1 merge mechanics step 13): `none` (no attempt in the
/// log: merge off, the build did not pass, or no driver got to it), `attempting` (a
/// `merge.started` without `merge.ended`), `merged`, `merged-rebased` (the target got a
/// rebased commit, which was tested before only in a build created with `merge_tests`;
/// [`MergeState::tested`] has the record, if any) or `not-merged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStatus {
    None,
    Attempting,
    Merged,
    MergedRebased,
    NotMerged,
}

impl MergeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeStatus::None => "none",
            MergeStatus::Attempting => "attempting",
            MergeStatus::Merged => "merged",
            MergeStatus::MergedRebased => "merged-rebased",
            MergeStatus::NotMerged => "not-merged",
        }
    }
}

/// The build's merge attempt: `merge.started`, then the tests of rebased commits,
/// `merge.prepared` and `merge.ended` once written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeState {
    /// The name of the repository merged.
    pub repo: String,
    pub target: String,
    pub t: Option<String>,
    pub v: String,
    /// Every `merge.tested`, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tested: Vec<MergeTested>,
    /// The target tip of every `merge.moved`, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<String>,
    /// `merge.prepared`: the rebased tip and the merge commit.
    pub prepared: Option<MergePrepared>,
    /// `merge.ended`; none while the attempt is open.
    pub ended: Option<MergeEnded>,
}

impl MergeState {
    /// The newest tested commit that passed, unless the target moved during its tests.
    pub fn tested_in_place(&self) -> Option<&str> {
        self.tested.last().filter(|t| t.verdict == Verdict::Ok && self.moved.len() < self.tested.len()).map(|t| t.commit.as_str())
    }

    /// The rebased commit that was merged without having passed the tests, if one was.
    pub fn merged_untested(&self) -> Option<&str> {
        let r = self.prepared.as_ref().filter(|_| self.status() == MergeStatus::MergedRebased)?.r.as_str();
        (self.tested_in_place() != Some(r)).then_some(r)
    }

    pub fn status(&self) -> MergeStatus {
        match &self.ended {
            None => MergeStatus::Attempting,
            Some(e) if !e.merged => MergeStatus::NotMerged,
            Some(e) if e.rebased => MergeStatus::MergedRebased,
            Some(_) => MergeStatus::Merged,
        }
    }
}

/// Build state after a prefix of the log.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Fold {
    pub build: Option<BuildCreated>,
    pub open: Option<OpenStep>,
    /// Per label: the number of `step.opened` events.
    pub attempts: BTreeMap<String, u32>,
    /// The number of `step.opened` events (the `n` of the last one).
    pub steps_opened: u32,
    /// The number of steps with a `session.started`.
    pub sessions: u32,
    /// The snapshot of the base commit, then the last accepted one.
    pub head: Option<Snapshot>,
    /// Every step in order: what the history is made from.
    pub steps: Vec<StepFact>,
    /// The newest verdict of each check per commit and label, the newest last.
    pub checks: Vec<Judged>,
    /// The same of each review that judged a commit (`ok` or `rejected`).
    pub reviews: Vec<Judged>,
    /// Artifact kind to its newest accepted entry, whatever the verdict of its step.
    pub artifacts: BTreeMap<String, Produced>,
    /// The merge attempt after a pass (M2.1); absent from the serialised state until a
    /// `merge.started` (so the state of a build without one is as before).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeState>,
    /// The `limit.hit` the build stopped at, until an answer or a reopen after the limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<LimitHit>,
    /// The ending the build was admitted to, from the `step.opened` of the record step; an
    /// answer or a reopen after a limit takes it back.
    pub ending: Option<AdmittedEnding>,
    pub record_closed: bool,
    pub outcome: Option<Outcome>,
    /// The newest `outcome.set`.
    pub outcome_set: Option<OutcomeSet>,
    /// The label of the newest closed step.
    pub last_closed: Option<String>,
    /// Per label: how its newest step closed (a verdict or an interruption reason).
    pub last_close: BTreeMap<String, String>,
    /// `seq` of the newest event.
    pub last_seq: u64,
    /// Every passed `verify.recorded`, in order: what a check that runs nothing may point to.
    /// Derived.
    #[serde(skip)]
    pub verified: Vec<CheckEvidence>,
    /// `(session_id, message_id)` of every `usage` event, so a writer skips a repeat.
    /// Derived bookkeeping, not part of the serialised state.
    #[serde(skip)]
    pub usage_seen: BTreeSet<(String, String)>,
    /// Whether the setup step has closed with a result. Derived.
    #[serde(skip)]
    pub setup_closed: bool,
    /// Whether the setup step closed `ok`, so the build branch and worktree exist (the
    /// final line's `commit`, M2 task 6). Derived.
    #[serde(skip)]
    pub setup_ok: bool,
    /// The most sessions the build may use, from its `build.created` or the newest `reopened`
    /// with one; none for a build without such a limit. Derived.
    #[serde(skip)]
    pub max_sessions: Option<u32>,
    /// The version of the lane script in force, once a `corrected` brought one. Derived.
    #[serde(skip)]
    pub script: Option<ScriptVersion>,
    /// Where the newest `corrected` takes the build back to, until the next step opens: a
    /// driver that starts brings branch and worktree there first. Derived.
    #[serde(skip)]
    pub back: Option<Back>,
    /// How many steps were opened when the newest `corrected` came: the engine's own check of
    /// the final commit counts only when it opened after it. Derived.
    #[serde(skip)]
    pub corrected_after: u32,
    /// Every ref a `corrected`, a `head.set` or a `refs.saved` names. Derived.
    #[serde(skip)]
    pub named_refs: BTreeSet<String>,
    /// Whether a finished call may be asked for with other arguments (`--keep-changed`): from
    /// its `corrected` until the next step opens or the script stops, but for a stop with the
    /// reason `environment`. Derived.
    #[serde(skip)]
    pub waives: bool,
    /// The answer and the session limit given with the newest `corrected`, until the `reopened`
    /// that takes them: still here only when the driver died between the two. Derived.
    #[serde(skip)]
    pub given_answer: Option<String>,
    #[serde(skip)]
    pub given_max_sessions: Option<u32>,
}

/// The longest answer `resume-build --answer` takes, in characters.
pub const ANSWER_MAX: usize = 2_000;

/// The most characters of questions and answers a build's `# Answers` may hold, the new
/// answer and the question it answers included; `resume-build` refuses an answer beyond
/// it, so a build cannot collect answers its briefs could not carry.
pub const ANSWERS_TOTAL_MAX: usize = 6_000;

/// Why the fold rejects a `reopened`, if it does, before it changes anything (M2 contract
/// section 3): a step open; an answer that does not reopen a `blocked` build at the call
/// that asked, or whose text is empty or longer than [`ANSWER_MAX`]; a retry of a build
/// with an outcome, with an answer or `after`, at another step than the record step once
/// the ending is admitted; a retry with `after` `limit` of a build that did not end `limit` `time` or `usage`, with an answer,
/// or at another call than the one that ran out of time or usage. A build that ended `limit`
/// `sessions` is reopened so too, with a `max_sessions` above the sessions it used. Where a plain
/// retry continues is the chooser's to say, so any label is taken there.
// Tightening this or any other `*_problem` can make existing builds unreadable: see `docs/model.md`, "Invariants".
pub fn reopen_problem(f: &Fold, d: &Reopened) -> Option<String> {
    if let Some(o) = &f.open {
        return Some(format!("reopened while step {} attempt {} is open", o.block, o.attempt));
    }
    if d.max_sessions == Some(0) {
        return Some("a reopened with max_sessions 0".into());
    }
    let origin = f.outcome_set.as_ref().and_then(|s| s.origin.as_ref()).map(|o| o.block.as_str());
    match d.reason {
        ReopenReason::Answer => {
            if f.outcome != Some(Outcome::Blocked) || d.after != Some(Outcome::Blocked) {
                return Some("an answer reopens only a blocked build, with after blocked".into());
            }
            if let Some(m) = answer_problem(d.answer.as_deref().unwrap_or("")) {
                return Some(m);
            }
            if origin != Some(d.block.as_str()) {
                return Some(format!("an answer reopens the block that asked, not {}", d.block));
            }
        }
        // The second form, after a step that ran out of time or usage.
        ReopenReason::Retry if d.after == Some(Outcome::Limit) => {
            let raised = f.session_limited() && d.max_sessions.is_some_and(|n| n > f.sessions);
            if !(f.resumable_limit() || raised) || d.answer.is_some() {
                return Some(
                    "a retry with after limit reopens only a build that ended limit time or usage, or limit sessions with a higher one, with no answer".into(),
                );
            }
            if origin != Some(d.block.as_str()) {
                let what = if f.time_limited() {
                    "time"
                } else if raised {
                    "sessions"
                } else {
                    "usage"
                };
                return Some(format!("a retry after the {what} limit reopens the block that ran out of {what}, not {}", d.block));
            }
        }
        ReopenReason::Retry => {
            if f.outcome.is_some() || d.after.is_some() || d.answer.is_some() {
                return Some("a retry reopens only a build without an outcome, with no answer and no after".into());
            }
            if let Some(record) = f.record_label()
                && record != d.block
            {
                return Some(format!("a retry reopens the record step of an admitted ending, not {}", d.block));
            }
        }
    }
    None
}

/// Why `text` is no answer: empty, or longer than [`ANSWER_MAX`].
fn answer_problem(text: &str) -> Option<String> {
    let fits = !text.trim().is_empty() && text.chars().count() <= ANSWER_MAX;
    (!fits).then(|| format!("an answer needs a text of 1 to {ANSWER_MAX} characters"))
}

/// Why the fold rejects a `step.opened`, if it does, before it changes anything: a step
/// open; a build that has ended; a `type` or `runs_as` that is not the op's; reviewers it
/// cannot have; numbers that do not follow the log; and what [`ending_problem`] names.
pub fn opened_problem(f: &Fold, d: &StepOpened) -> Option<String> {
    if let Some(o) = &f.open {
        return Some(format!("step {} opened while {} is open", d.block, o.block));
    }
    if f.outcome.is_some() || f.record_closed {
        return Some(format!("step {} opened after the build ended", d.block));
    }
    if d.op.kind() != d.kind || d.op.runs_as() != d.runs_as {
        return Some(format!("step {} has the wrong type or runs_as", d.block));
    }
    let numbers = Numbers { n: d.n, attempt: d.attempt, use_n: d.use_n, try_n: d.try_n };
    if numbers != f.numbers(&d.block, d.op) {
        return Some(format!("step {} has the wrong n, attempt, use or try", d.block));
    }
    reviewers_problem(d).or_else(|| ending_problem(f, d))
}

/// Why the fold rejects a `step.opened` for its `ending`, if it does: one on a step that is
/// no record step or a record step without; a call, or another ending, once an ending is
/// admitted; a cancelled one; a `pass` without a passed check of the head or that
/// [`pass_problem`] refuses; a `done` that [`done_problem`] refuses; a `limit` that does not name the standing `limit.hit`, or any
/// other ending while one stands. The rules
/// for endings without a result are not checked: a log written before them may hold more tries.
fn ending_problem(f: &Fold, d: &StepOpened) -> Option<String> {
    let Some(e) = &d.ending else {
        if d.op == Work::Record {
            return Some(format!("record step {} opened without an ending", d.block));
        }
        return f.ending.as_ref().map(|e| format!("step {} opened after the ending {} was admitted", d.block, e.outcome));
    };
    if d.op != Work::Record {
        return Some(format!("step {} opened with an ending", d.block));
    }
    if let Some(admitted) = &f.ending
        && (admitted != e || f.record_label() != Some(&d.block))
    {
        return Some("a record step with another ending than the admitted one".into());
    }
    match e.outcome {
        Outcome::Cancelled => Some("a record step does not record cancelled".into()),
        Outcome::Pass | Outcome::Done | Outcome::Fail | Outcome::Blocked if f.limit.is_some() => Some(format!("the ending {} while a limit stands", e.outcome)),
        Outcome::Pass if f.verify_level() != VerifyLevel::Full => Some("the ending pass without a passed check of the head".into()),
        Outcome::Pass if e.limit_kind.is_none() => pass_problem(f, e.review_policy),
        Outcome::Limit if e.limit_kind.is_none() || f.limit.as_ref().map(|l| l.limit_kind) != e.limit_kind => {
            Some("the ending limit without its limit.hit".into())
        }
        Outcome::Done if e.limit_kind.is_none() => done_problem(f),
        Outcome::Pass | Outcome::Done | Outcome::Fail | Outcome::Blocked if e.limit_kind.is_some() => Some(format!("the ending {} with a limit", e.outcome)),
        _ => None,
    }
}

/// Why the fold rejects a `script.started` or `script.stopped`, if it does: a step open.
pub fn script_event_problem(f: &Fold) -> Option<String> {
    f.open.as_ref().map(|o| format!("a script event while step {} is open", o.block))
}

/// Why the fold rejects a `corrected`, if it does: with a step open;
/// after an outcome, or with an ending admitted, that no correction takes back; an ending that
/// stays although only `back` helps; a version that does not follow; an answer where no question
/// waits for one, or a session limit of 0; or a `back` that does not start at a call of the kept
/// history with the head before it.
pub fn corrected_problem(f: &Fold, d: &Corrected) -> Option<String> {
    if let Some(o) = &f.open {
        return Some(format!("a corrected while step {} is open", o.block));
    }
    if d.script.is_none() && d.back.is_none() && !d.keep_changed {
        return Some("a corrected that corrects nothing".into());
    }
    if d.script.as_ref().is_some_and(|s| s.version <= f.script_version()) {
        return Some("a corrected whose version of the script is not a later one".into());
    }
    let ends = f.outcome.or(f.ending.as_ref().map(|e| e.outcome));
    if let Some(o @ (Outcome::Pass | Outcome::Done | Outcome::Cancelled)) = ends {
        return Some(format!("a corrected in a build that ends {o}"));
    }
    if ends == Some(Outcome::Fail) && f.setup_closed && !f.setup_ok {
        return Some("a corrected in a build whose setup failed".into());
    }
    if let Some(answer) = &d.answer {
        if ends != Some(Outcome::Blocked) || d.back.is_some() {
            return Some("a corrected with an answer that no question waits for".into());
        }
        if let Some(m) = answer_problem(answer) {
            return Some(m);
        }
    }
    if d.max_sessions == Some(0) {
        return Some("a corrected with max_sessions 0".into());
    }
    let Some(back) = &d.back else {
        let stays = ends == Some(Outcome::Fail) || f.limited_by(LimitKind::NoResult);
        return stays.then(|| "a corrected that leaves an ending which only its back takes back".into());
    };
    if f.head.as_ref() != Some(&back.was) {
        return Some("a corrected whose was is not the head".into());
    }
    match (&back.call, back.step) {
        (None, None) if ends != Some(Outcome::Fail) => Some("a corrected that takes back an ending other than fail without a call".into()),
        (None, None) => (back.head != back.was).then(|| "a corrected that drops no call and moves head".into()),
        (Some(call), Some(n)) => {
            let first = crate::history::first_step(f, call);
            let fits = first.is_some_and(|s| s.n == n && s.op != Work::Setup && s.before.as_ref() == Some(&back.head));
            (!fits).then(|| format!("a corrected that does not go back to the start of a call {call}"))
        }
        _ => Some("a corrected with a call and no step, or a step and no call".into()),
    }
}

/// Why the fold rejects a `call.kept`, if it does: with a step open, without a
/// `--keep-changed` in force, of another version of the script, or of a step that is not the
/// result of that call.
pub fn call_kept_problem(f: &Fold, d: &CallKept) -> Option<String> {
    if f.open.is_some() || !f.waives {
        return Some(format!("a call.kept of {} that nothing allows", d.call));
    }
    if !f.in_force(d) {
        return Some(format!("a call.kept of {} for another version of the script", d.call));
    }
    let step = f.kept_steps().find(|s| s.n == d.step);
    let fits = step.is_some_and(|s| s.finished() && crate::history::call_id(&s.block, s.use_n) == d.call);
    (!fits).then(|| format!("a call.kept of {} that names no result of it", d.call))
}

/// Why the fold rejects a `refs.saved`, if it does: without the way back of a correction or of
/// a reset to finish, open or cut off ([`Fold::reset_cut_off`]), of another step than the last
/// one opened, or without a new ref.
pub fn refs_saved_problem(f: &Fold, d: &RefsSaved) -> Option<String> {
    let goes_back = f.open.as_ref().map_or_else(|| f.back.is_some() || f.reset_cut_off(), |o| o.moved);
    if !goes_back || d.step != f.steps_opened {
        return Some("a refs.saved that belongs to no correction and no reset".into());
    }
    let new = !d.refs.is_empty() && d.refs.iter().all(|r| !f.named_refs.contains(r));
    (!new).then(|| "a refs.saved without a new ref".into())
}

/// Why the fold rejects a `head.set`, if it does: of another step than a
/// reset, a second one of its step, a `was` that is not the head, a `to` that is the head or no
/// recorded one, or without a new ref, which has to keep the head it leaves.
pub fn head_set_problem(f: &Fold, d: &HeadSet) -> Option<String> {
    let o = match f.require_open(&d.block, d.attempt) {
        Ok(o) => o,
        Err(m) => return Some(m),
    };
    if o.op != Work::Reset || o.moved {
        return Some(format!("a head.set of step {} that cannot move the head", d.block));
    }
    if f.head.as_ref() != Some(&d.was) {
        return Some("a head.set whose was is not the head".into());
    }
    if d.to == d.was || !f.recorded_head(&d.to) {
        return Some(format!("a head.set to {}, which is no earlier head of the build", d.to));
    }
    let new = !d.refs.is_empty() && d.refs.iter().all(|r| !f.named_refs.contains(r));
    (!new).then(|| "a head.set without a new ref".into())
}

/// Why the fold rejects the result of a reset step, if it does: of another commit than
/// the head.
pub fn reset_problem(f: &Fold, r: &StepResult) -> Option<String> {
    let ResultDetail::Reset(d) = &r.detail else { return None };
    (f.head.as_ref() != Some(&d.to)).then(|| format!("a reset result to {} that is not the head", d.to))
}

/// The numbers of a step the build opens next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Numbers {
    pub n: u32,
    pub attempt: u32,
    pub use_n: u32,
    pub try_n: u32,
}

/// Why the fold rejects a `build.created` for its `repos`, if it does: any other list than
/// one entry named [`MAIN_REPO`].
pub fn repos_problem(d: &BuildCreated) -> Option<String> {
    match &d.repos[..] {
        [r] if r.name == MAIN_REPO => None,
        [r] => Some(format!("build.created names the repository {}; exactly one, named {MAIN_REPO}, is accepted", r.name)),
        more => Some(format!("build.created names {} repositories; exactly one, named {MAIN_REPO}, is accepted", more.len())),
    }
}

/// Why the fold rejects a snapshot, if it does: its repository names are not exactly those
/// of the build.
pub fn snapshot_problem(build: &BuildCreated, s: &Snapshot) -> Option<String> {
    let want: BTreeSet<&str> = build.repos.iter().map(|r| r.name.as_str()).collect();
    let got: BTreeSet<&str> = s.names().collect();
    (got != want).then(|| format!("a snapshot of the repositories {got:?} in a build of {want:?}"))
}

/// Why the fold rejects a `merge.started`, if it does (M2.1 merge mechanics steps 1 and 3):
/// a build created without `merge`, an ending with `finish(merge=False)`, an outcome other than `pass`, a second attempt, a
/// repository that is not the build's, or a target or verified commit other than that
/// repository's target and its commit in `outcome.set.snapshot`.
pub fn merge_started_problem(f: &Fold, d: &MergeStarted) -> Option<String> {
    let b = f.build.as_ref()?;
    if !b.merge {
        return Some("merge.started in a build created without merge".into());
    }
    if f.ending.as_ref().is_some_and(|e| !e.merge) {
        return Some("merge.started after an ending that is not merged".into());
    }
    if f.outcome != Some(Outcome::Pass) {
        return Some("merge.started without the outcome pass".into());
    }
    if f.merge.is_some() {
        return Some("a second merge.started".into());
    }
    let Some(r) = b.repos.iter().find(|r| r.name == d.repo) else {
        return Some(format!("merge.started names unknown repository {}", d.repo));
    };
    if d.target != r.target || f.outcome_set.as_ref().and_then(|s| s.snapshot.commit_of(&d.repo)) != Some(d.v.as_str()) {
        return Some("merge.started names another target or verified commit than the build's".into());
    }
    None
}

/// The open attempt a `merge.tested` or `merge.moved` (`kind`) of repository `repo` belongs to,
/// or why there is none: both come before `merge.prepared`.
fn merge_testing<'a>(f: &'a Fold, kind: &str, repo: &str) -> Result<&'a MergeState, String> {
    match &f.merge {
        Some(m) if m.ended.is_none() && m.prepared.is_none() => {
            if repo != m.repo {
                Err(format!("{kind} names repository {repo}, not {} of its attempt", m.repo))
            } else {
                Ok(m)
            }
        }
        Some(m) if m.ended.is_none() => Err(format!("{kind} after merge.prepared")),
        _ => Err(format!("{kind} without an open merge attempt")),
    }
}

/// Why the fold rejects a `merge.tested`, if it does: outside the tests of an open attempt, more
/// than [`TEST_ROUNDS`], a second one with no `merge.moved` between; a verdict other than `ok`
/// and `failed`; an entry that is not full or that `verify.recorded` could not have; an `ok` with
/// an entry that did not pass, a reason, or neither entries nor a `same_tree`; a `same_tree` with
/// entries, on a failure, or of a commit that did not pass before.
pub fn merge_tested_problem(f: &Fold, d: &MergeTested) -> Option<String> {
    let m = match merge_testing(f, "merge.tested", &d.repo) {
        Ok(m) => m,
        Err(why) => return Some(why),
    };
    if m.tested.len() >= TEST_ROUNDS || m.tested.len() != m.moved.len() {
        return Some("a merge.tested too many".into());
    }
    if let Some(why) = f.build.as_ref().and_then(|b| entries_problem(b, &d.gates)) {
        return Some(why);
    }
    if d.gates.iter().any(GateEntry::is_selected) {
        return Some("a merge.tested with a selected entry".into());
    }
    if let Some(same) = &d.same_tree {
        if d.verdict != Verdict::Ok || !d.gates.is_empty() {
            return Some("a merge.tested with a same_tree that is no pass without a run".into());
        }
        if *same != m.v && !m.tested.iter().any(|t| t.verdict == Verdict::Ok && t.commit == *same) {
            return Some(format!("a merge.tested whose same_tree {same} did not pass before"));
        }
    }
    match d.verdict {
        Verdict::Failed => None,
        Verdict::Ok if d.reason.is_some() => Some("an ok merge.tested with a reason".into()),
        Verdict::Ok if d.gates.is_empty() && d.same_tree.is_none() => Some("an ok merge.tested with no gate entry".into()),
        Verdict::Ok => d.gates.iter().any(|g| g.result != GateResult::Pass).then(|| "an ok merge.tested whose entries did not all pass".into()),
        other => Some(format!("a merge.tested with verdict {other}")),
    }
}

/// Why the fold rejects a `merge.moved`, if it does: outside the tests of an open attempt, or
/// without an `ok` `merge.tested` just before it.
pub fn merge_moved_problem(f: &Fold, d: &MergeMoved) -> Option<String> {
    match merge_testing(f, "merge.moved", &d.repo) {
        Ok(m) => m.tested_in_place().is_none().then(|| "a merge.moved without a passed merge.tested before it".into()),
        Err(why) => Some(why),
    }
}

/// Why the fold rejects a `merge.prepared`: no open attempt, a second one, another
/// repository than the attempt's or, in a build created with `merge_tests`, a commit other than
/// the verified one without an `ok` `merge.tested` of exactly itself that no `merge.moved` follows.
/// Without that flag, as in every log from before it, nothing asks for the tests.
pub fn merge_prepared_problem(f: &Fold, d: &MergePrepared) -> Option<String> {
    match &f.merge {
        Some(m) if m.ended.is_none() && m.prepared.is_none() => {
            if d.repo != m.repo {
                return Some(format!("merge.prepared names repository {}, not {} of its attempt", d.repo, m.repo));
            }
            let needs_tests = f.build.as_ref().is_some_and(|b| b.merge_tests) && d.r != m.v;
            (needs_tests && m.tested_in_place() != Some(d.r.as_str())).then(|| format!("merge.prepared of {}, which is not the tested commit", d.r))
        }
        Some(m) if m.ended.is_none() => Some("a second merge.prepared".into()),
        _ => Some("merge.prepared without an open merge attempt".into()),
    }
}

/// Why the fold rejects a `merge.ended`: no open attempt; another repository than the
/// attempt's; `not merged` with `rebased` or a
/// commit; `merged` without the commit of `merge.prepared` (with `rebased` exactly when the
/// rebased tip differs from the verified commit) or, with nothing prepared, without the
/// target tip itself, the newest one found, and `rebased` false (step 5: nothing to merge).
pub fn merge_ended_problem(f: &Fold, d: &MergeEnded) -> Option<String> {
    let Some(m) = f.merge.as_ref().filter(|m| m.ended.is_none()) else {
        return Some("merge.ended without an open merge attempt".into());
    };
    if d.repo != m.repo {
        return Some(format!("merge.ended names repository {}, not {} of its attempt", d.repo, m.repo));
    }
    if !d.merged {
        return (d.rebased || d.commit.is_some()).then(|| "a merge.ended not merged has no commit and is not rebased".into());
    }
    let fits = match &m.prepared {
        Some(p) => d.commit.as_deref() == Some(p.m.as_str()) && d.rebased == (p.r != m.v),
        None => d.commit.is_some() && d.commit.as_ref() == m.moved.last().or(m.t.as_ref()) && !d.rebased,
    };
    (!fits).then(|| "a merge.ended merged names another commit or rebased value than its attempt".into())
}

/// Why the fold rejects the `reviewers` of a `step.opened`, if it does: a list on a step
/// that is no review session, one with a single name, or a name twice.
fn reviewers_problem(d: &StepOpened) -> Option<String> {
    let unique: BTreeSet<&String> = d.reviewers.iter().collect();
    let fits = d.kind == BlockType::Review && d.runs_as == RunsAs::Session && d.reviewers.len() >= 2 && unique.len() == d.reviewers.len();
    (!d.reviewers.is_empty() && !fits).then(|| format!("step {} opened with reviewers it cannot have", d.block))
}

/// Whether a review verdict follows from its findings: `rejected` exactly with a blocking
/// one; `failed` goes with any.
fn follows_findings(verdict: Verdict, findings: &[Finding]) -> bool {
    match verdict {
        Verdict::Ok => finding_counts(findings).0 == 0,
        Verdict::Rejected => finding_counts(findings).0 > 0,
        _ => true,
    }
}

/// Why the fold rejects a `review.recorded` of the open step `o` at `head`, if it does: a
/// reviewer the step does not list, one without a session or with a review already, another
/// snapshot than the head, or a verdict that is not a review's or does not follow from the
/// findings.
pub fn review_problem(o: &OpenStep, head: Option<&Snapshot>, d: &ReviewRecorded) -> Option<String> {
    let who = &d.reviewer;
    if !o.lists(who) {
        return Some(format!("step {} has no reviewer {who}", d.block));
    }
    if !o.sessions.contains_key(who) {
        return Some(format!("reviewer {who} has no session in step {} attempt {}", d.block, d.attempt));
    }
    if o.reviews.contains_key(who) {
        return Some(format!("reviewer {who} already gave its result in step {} attempt {}", d.block, d.attempt));
    }
    if head != Some(&d.snapshot) {
        return Some(format!("reviewer {who} reviewed {}, not the head", d.snapshot));
    }
    if !verdict_allowed(Work::Review, d.verdict) {
        return Some(format!("verdict {} is not allowed on a review", d.verdict));
    }
    (!follows_findings(d.verdict, &d.findings)).then(|| "a review verdict must be rejected exactly when a finding is blocking".into())
}

/// Why the verdict of a `step.result` does not fit the reviews recorded in the open step `o`
/// with reviewers, if it does not: `ok` needs an `ok` of every reviewer, `rejected` a
/// `rejected` one, and nothing but `rejected` goes with a `rejected` one. Only the driver
/// joins, and it names each review's file as it was recorded.
fn joined_problem(o: &OpenStep, r: &StepResult) -> Option<String> {
    if o.reviewers.is_empty() {
        return None;
    }
    if r.by != ResultBy::Driver {
        return Some(format!("step {} has several reviewers; only the driver closes it", r.block));
    }
    if let Some(v) = o.reviews.values().find(|v| !r.files.contains(&v.file())) {
        return Some(format!("step {} does not name {} as it was recorded", r.block, v.result));
    }
    let missing = o.reviewers.iter().find(|n| o.reviews.get(*n).is_none_or(|v| v.verdict != Verdict::Ok));
    match r.verdict {
        Verdict::Ok => missing.map(|n| format!("step {} ends ok without an ok review of {n}", r.block)),
        Verdict::Rejected => (!o.has_review(Verdict::Rejected)).then(|| format!("step {} ends rejected and no reviewer rejected", r.block)),
        v => o.has_review(Verdict::Rejected).then(|| format!("step {} ends {v} and a reviewer rejected", r.block)),
    }
}

/// Verdicts a step that does `op` may close with. A reviewer cannot ask (`blocked`); it
/// reports a blocking finding instead. A command has succeeded or not. A
/// reset is done or left without a result.
pub fn verdict_allowed(op: Work, verdict: Verdict) -> bool {
    match op {
        Work::Run => matches!(verdict, Verdict::Ok | Verdict::Rejected),
        Work::Reset => verdict == Verdict::Ok,
        Work::Setup | Work::Record | Work::Change | Work::Design | Work::Author => {
            matches!(verdict, Verdict::Ok | Verdict::Failed | Verdict::Blocked)
        }
        Work::Check | Work::Review => matches!(verdict, Verdict::Ok | Verdict::Rejected | Verdict::Failed),
    }
}

/// Why the fold rejects a `verify.recorded` at `head`, if it does: a snapshot or a gate entry
/// of other repositories than the build's; a passing entry with a digest; a `fail` entry
/// whose reason is neither `exit` nor `worktree-changed` (the latter only for untracked
/// files); a selected entry that does not fit its report, or a full one with
/// what only a selected one has. The pass rule: an `ok` record needs `snapshot` = head, evidence
/// `full`, and gate entries of which the last is full, every full one passed and no selected one
/// failed or changed the worktree.
pub fn record_problem(build: &BuildCreated, head: Option<&Snapshot>, r: &VerifyRecorded) -> Option<String> {
    if let Some(m) = snapshot_problem(build, &r.snapshot) {
        return Some(format!("verify.recorded has {m}"));
    }
    if let Some(m) = entries_problem(build, &r.gates) {
        return Some(m);
    }
    if r.verdict != Verdict::Ok {
        return None;
    }
    if head != Some(&r.snapshot) {
        let head = head.map_or("none".to_string(), Snapshot::to_string);
        return Some(format!("an ok gate record for {} where head is {head}", r.snapshot));
    }
    if r.gates.is_empty() {
        return Some("an ok gate record with no gate entry".into());
    }
    if r.evidence != Evidence::Full {
        return Some(format!("an ok gate record with evidence {}", r.evidence));
    }
    let refuses = |g: &&GateEntry| match g.evidence {
        Evidence::Full => g.result != GateResult::Pass,
        Evidence::Selected => g.result == GateResult::Fail || g.reason == Some(GateReason::WorktreeChanged),
    };
    if let Some(g) = r.gates.iter().find(refuses) {
        return Some(format!("an ok gate record whose entry {} {} did not pass", g.gate, g.index));
    }
    if r.gates.last().is_some_and(GateEntry::is_selected) {
        return Some("an ok gate record whose last entry is selected".into());
    }
    None
}

/// What is wrong with the gate entries of a record, whatever its verdict, if anything.
fn entries_problem(build: &BuildCreated, gates: &[GateEntry]) -> Option<String> {
    for g in gates {
        if !build.repos.iter().any(|b| b.name == g.repo) {
            return Some(format!("gate entry {} {} names unknown repository {}", g.gate, g.index, g.repo));
        }
        if g.result == GateResult::Pass && g.digest.is_some() {
            return Some(format!("a passing gate entry {} {} with a digest", g.gate, g.index));
        }
        if g.result == GateResult::Fail && g.reason.is_some_and(|x| !matches!(x, GateReason::Exit | GateReason::WorktreeChanged)) {
            return Some(format!("a failed gate entry {} {} with reason {}", g.gate, g.index, g.reason.expect("some").as_str()));
        }
        if let Some(why) = selected_problem(g) {
            return Some(format!("gate entry {} {} {why}", g.gate, g.index));
        }
    }
    None
}

/// What is wrong with the `selected` of a gate entry, if anything: it is there on selected
/// entries only, and its verdict is what the result says; only they give no answer or a report
/// that cannot be used.
fn selected_problem(g: &GateEntry) -> Option<&'static str> {
    let Some(s) = g.selected.as_ref().filter(|_| g.is_selected()) else {
        if g.is_selected() {
            return Some("is selected and does not say what it reported");
        }
        let only_selected = g.selected.is_some() || g.result == GateResult::NoAnswer || g.reason == Some(GateReason::Report);
        return only_selected.then_some("is full and has what only a selected one has");
    };
    let fits = match g.result {
        GateResult::Pass => s.verdict == Some(SelectedVerdict::Pass),
        GateResult::NoAnswer => matches!(s.verdict, Some(SelectedVerdict::Partial | SelectedVerdict::Unavailable)),
        GateResult::Fail if g.reason == Some(GateReason::WorktreeChanged) => s.verdict.is_none(),
        GateResult::Fail => s.verdict == Some(SelectedVerdict::Fail),
        GateResult::Error => s.verdict.is_none(),
    };
    (!fits).then_some("has another result than its report")
}

/// Why the fold rejects the artifacts of a `step.result` of the open step `o`, if it does:
/// a kind the step's op does not record, a kind twice, an entry without its kind's form, a
/// snapshot of other repositories than the build's, a kind this verdict does not record, or one it
/// records missing.
fn artifacts_problem(build: &BuildCreated, o: &OpenStep, r: &StepResult) -> Option<String> {
    for (i, a) in r.artifacts.iter().enumerate() {
        if !o.op.outputs().contains(&a.kind.as_str()) {
            return Some(format!("step {} records undeclared artifact {}", r.block, a.kind));
        }
        if r.artifacts[..i].iter().any(|b| b.kind == a.kind) {
            return Some(format!("step {} records artifact {} twice", r.block, a.kind));
        }
        if !recorded_on(&a.kind, r.verdict) {
            return Some(format!("step {} records artifact {} on verdict {}", r.block, a.kind, r.verdict));
        }
        if !a.has_its_form() {
            return Some(format!("artifact {} of step {} does not have the fields of its kind", a.kind, r.block));
        }
        if let Some(m) = a.snapshot.as_ref().and_then(|s| snapshot_problem(build, s)) {
            return Some(format!("artifact {} of step {} has {m}", a.kind, r.block));
        }
    }
    // A command that changed nothing has no commit of its own.
    let missing = o.op.outputs().iter().filter(|_| o.op != Work::Run).find(|k| recorded_on(k, r.verdict) && r.artifact(k).is_none())?;
    Some(format!("step {} ends {} without its declared artifact {missing}", r.block, r.verdict))
}

/// Why the fold rejects a check result that names `evidence` instead of a gate record of its
/// own, if it does: with a record of its own, another verdict than
/// `ok`, another commit than the evidence's, or evidence that is not in the log. The commit
/// tested comes from the evidence, never from the head: that it is the head is the rule of
/// [`crate::reducer::close_repeated_check`] alone.
pub fn evidence_problem(f: &Fold, o: &OpenStep, r: &StepResult, evidence: &CheckEvidence) -> Option<String> {
    let why = if o.verified.is_some() {
        "beside a gate record of its own"
    } else if r.verdict != Verdict::Ok || !r.files.is_empty() {
        "without being ok and empty"
    } else if r.artifact_snapshot("gate-record") != Some(&evidence.snapshot) {
        "of another commit"
    } else if !f.verified.contains(evidence) {
        "that is not in the log"
    } else {
        return None;
    };
    Some(format!("check step.result for {} names evidence {why}", r.block))
}

/// Why the fold rejects a `step.result` of the open step `o`, if it does: `reason` on a
/// verdict other than `failed`, artifacts that do not fit the step's op and the verdict, a
/// result file named twice or a `result.json` without its SHA-256, a `blocked` change, design or author without `question`, a review verdict that does not
/// follow from its findings or, in a step with reviewers, from their recorded reviews.
pub fn result_problem(build: &BuildCreated, o: &OpenStep, r: &StepResult) -> Option<String> {
    if r.verdict != Verdict::Failed && r.reason.is_some() {
        return Some("reason is set on a verdict other than failed".into());
    }
    if let Some(m) = artifacts_problem(build, o, r) {
        return Some(m);
    }
    if let Some(f) = r.files.iter().enumerate().find_map(|(i, f)| r.files[..i].iter().any(|g| g.path == f.path).then_some(f)) {
        return Some(format!("step {} names the result file {} twice", r.block, f.path));
    }
    let named = match &r.detail {
        ResultDetail::Change(d) => Some(&d.result),
        ResultDetail::Design(d) => Some(&d.result),
        ResultDetail::Author(d) => Some(&d.result),
        ResultDetail::Review(d) => Some(&d.result),
        ResultDetail::Run(d) => Some(&d.receipt),
        ResultDetail::Setup(_) | ResultDetail::Check(_) | ResultDetail::Record(_) | ResultDetail::Reset(_) => None,
    };
    if let Some(path) = named.filter(|p| !r.files.iter().any(|f| f.path == **p)) {
        return Some(format!("step {} names no SHA-256 of its result {path}", r.block));
    }
    match &r.detail {
        ResultDetail::Change(c) => {
            if r.verdict == Verdict::Blocked && c.question.is_none() {
                return Some("a blocked change result needs a question".into());
            }
        }
        ResultDetail::Design(d) => {
            if r.verdict == Verdict::Blocked && d.question.is_none() {
                return Some("a blocked design result needs a question".into());
            }
        }
        ResultDetail::Author(d) => {
            if r.verdict == Verdict::Blocked && d.question.is_none() {
                return Some("a blocked author result needs a question".into());
            }
        }
        ResultDetail::Run(d) => {
            if d.ok() != (r.verdict == Verdict::Ok) {
                return Some("a command result must be ok exactly when the command exited with 0 in time".into());
            }
        }
        ResultDetail::Review(v) => {
            if !follows_findings(r.verdict, &v.findings) {
                return Some("a review verdict must be rejected exactly when a finding is blocking".into());
            }
            return joined_problem(o, r);
        }
        _ => {}
    }
    None
}

/// Why the open step `o` cannot close `could-not-run`, if it cannot: a step that is no check, no command, no reset and no session step whose session never started.
pub fn could_not_run_problem(o: &OpenStep) -> Option<String> {
    let fits = matches!(o.op, Work::Check | Work::Run | Work::Reset) || o.misses_session();
    (!fits).then(|| format!("could-not-run for step {} that cannot end so", o.block))
}

/// Why `d` cannot close the open step `o`, if it cannot, for the endings only a session has: the
/// step timeout and the account's usage limit.
pub fn interrupted_problem(o: &OpenStep, d: &StepInterrupted) -> Option<String> {
    let what = match d.reason {
        InterruptReason::Timeout => "step timeout",
        InterruptReason::UsageLimit => "usage limit",
        _ => return None,
    };
    (o.runs_as != RunsAs::Session).then(|| format!("step {} does not run as a session and has no {what}", o.block))
}

/// Puts `new` last, in place of the older verdict of its label on its commit.
fn judge(all: &mut Vec<Judged>, new: Judged) {
    all.retain(|j| j.block != new.block || j.snapshot != new.snapshot);
    all.push(new);
}

impl Fold {
    /// Folds a whole event list; the error names the 0-based index of the bad event.
    pub fn of(events: &[Event]) -> Result<Fold, (usize, String)> {
        let mut f = Fold::default();
        for (i, e) in events.iter().enumerate() {
            f.apply(e).map_err(|m| (i, m))?;
        }
        Ok(f)
    }

    /// The steps of the kept history: those no `corrected` dropped. Whatever decides or
    /// informs reads these.
    pub fn kept_steps(&self) -> impl DoubleEndedIterator<Item = &StepFact> {
        self.steps.iter().filter(|s| !s.dropped)
    }

    /// The first closed check a selected entry decided, by its `fail` or a changed worktree: after
    /// it no check of the build runs selected entries. A correction that drops the check does not
    /// bring them back.
    pub fn selected_spent(&self) -> Option<&StepFact> {
        self.steps.iter().find(|s| s.deciding().is_some_and(GateEntry::is_selected))
    }

    /// Whether `snapshot` is a recorded head: the base, or the head before or after a step of the
    /// kept history. A commit that only a saved ref holds is none.
    pub fn recorded_head(&self, snapshot: &Snapshot) -> bool {
        let base = self.build.as_ref().map(|b| Snapshot::of_only_repo(&b.only_repo().base));
        base.as_ref() == Some(snapshot) || self.kept_steps().any(|s| [&s.before, &s.after].into_iter().flatten().any(|h| h == snapshot))
    }

    /// The number of the version of the lane script in force; 1 is the build's first.
    pub fn script_version(&self) -> u32 {
        self.script.as_ref().map_or(1, |s| s.version)
    }

    /// The hash of the version in force; none before `build.created`.
    pub fn script_sha256(&self) -> Option<&String> {
        self.script.as_ref().map(|s| &s.sha256).or(self.build.as_ref().map(|b| &b.lane_hash))
    }

    /// The lane file of the version in force; none before `build.created`, or when that names none.
    pub fn script_file(&self) -> Option<&str> {
        let first = self.build.as_ref().and_then(|b| b.script.as_ref()).map(|s| s.name());
        self.script.as_ref().map(|s| s.file.as_str()).or(first)
    }

    /// Whether a result was kept for the version of the script in force.
    pub fn in_force(&self, kept: &CallKept) -> bool {
        self.script_sha256() == Some(&kept.script) && self.script_file() == Some(kept.file.as_str())
    }

    /// Takes the record of an ending back: none is admitted, no limit stands.
    fn take_ending_back(&mut self) {
        self.outcome = None;
        self.outcome_set = None;
        self.ending = None;
        self.limit = None;
        self.record_closed = false;
    }

    /// What a `corrected` with `back` leaves: the steps it drops are marked, the head is the
    /// target, and what was derived from the results of the steps is derived again from the
    /// kept ones.
    fn go_back(&mut self, back: &Back) {
        if self.ending.is_some() {
            // Every try of its record step.
            for s in self.steps.iter_mut().rev().take_while(|s| s.op == Work::Record) {
                s.dropped = true;
                if s.try_n == 1 {
                    break;
                }
            }
        }
        if let Some(n) = back.step {
            self.steps.iter_mut().filter(|s| s.n >= n).for_each(|s| s.dropped = true);
        }
        self.take_ending_back();
        self.head = Some(back.head.clone());
        (self.checks, self.reviews) = (vec![], vec![]);
        (self.artifacts, self.last_close, self.last_closed) = Default::default();
        let steps = std::mem::take(&mut self.steps);
        self.verified.retain(|e| steps.iter().any(|s| !s.dropped && s.block == e.block && s.attempt == e.attempt));
        for s in steps.iter().filter(|s| !s.dropped) {
            if let Some(r) = &s.result {
                self.note(r);
            }
            if let Some(closed) = &s.closed {
                self.last_close.insert(s.block.clone(), closed.how().to_string());
                self.last_closed = Some(s.block.clone());
            }
        }
        self.steps = steps;
    }

    /// Takes in the artifacts of a result, and the verdict of a check or review.
    fn note(&mut self, d: &StepResult) {
        for a in &d.artifacts {
            let produced = Produced {
                path: a.path.clone(),
                sha256: a.sha256.clone(),
                snapshot: a.snapshot.clone(),
                block: d.block.clone(),
                attempt: d.attempt,
                verdict: d.verdict,
            };
            self.artifacts.insert(a.kind.clone(), produced);
        }
        let judged = |snapshot: &Snapshot, (blocking, minor)| Judged {
            snapshot: snapshot.clone(),
            block: d.block.clone(),
            attempt: d.attempt,
            verdict: d.verdict,
            blocking,
            minor,
        };
        match &d.detail {
            ResultDetail::Check(_) => {
                if let Some(s) = d.artifact_snapshot("gate-record") {
                    judge(&mut self.checks, judged(s, (0, 0)));
                }
            }
            ResultDetail::Review(v) => {
                if let Some(s) = d.artifact_snapshot("diff-findings") {
                    judge(&mut self.reviews, judged(s, finding_counts(&v.findings)));
                }
            }
            _ => {}
        }
    }

    /// The newest accepted artifact of a kind.
    pub fn artifact(&self, kind: &str) -> Option<&Produced> {
        self.artifacts.get(kind)
    }

    /// Whether a check of `commit` passed: the newest verdict there of at least one check
    /// label is `ok`.
    pub fn passed_check(&self, commit: &Snapshot) -> bool {
        self.checks.iter().any(|c| c.snapshot == *commit && c.verdict == Verdict::Ok)
    }

    /// The newest review step that judged a commit (verdict `ok` or `rejected`).
    pub fn review(&self) -> Option<&Judged> {
        self.reviews.last()
    }

    /// The review the reports speak of: the newest one of the head, which after a `reset` need
    /// not be the newest, else [`Fold::review`]. A build that ends `done` changed nothing: what
    /// was said of a commit it left is not said of it.
    pub fn reported_review(&self) -> Option<&Judged> {
        let of_head = self.reviews.iter().rev().find(|r| Some(&r.snapshot) == self.head.as_ref());
        let done = self.ending.as_ref().is_some_and(|e| e.outcome == Outcome::Done);
        of_head.or_else(|| self.review().filter(|_| !done))
    }

    /// The numbers of blocking and minor findings of [`Fold::reported_review`].
    pub fn findings(&self) -> Option<(u32, u32)> {
        self.reported_review().map(|r| (r.blocking, r.minor))
    }

    /// `full` when a check of the head passed ([`Fold::passed_check`]), else `none`.
    pub fn verify_level(&self) -> VerifyLevel {
        if self.head.as_ref().is_some_and(|h| self.passed_check(h)) { VerifyLevel::Full } else { VerifyLevel::None }
    }

    /// Whether the reports must say that no full tests ran on the head: a build that has a change
    /// reviewed before the tests (`build.created.review_first`) ended `fail` or `limit` with a
    /// change that no check has a record of. A check that rejected is one; so is one a
    /// `corrected` dropped, since the tests did run.
    pub fn head_untested(&self) -> bool {
        let (Some(b), Some(head)) = (&self.build, &self.head) else { return false };
        let ended = self.outcome.or(self.ending.as_ref().map(|e| e.outcome));
        let ran = |s: &StepFact| s.op == Work::Check && s.result.as_ref().and_then(|r| r.artifact_snapshot("gate-record")) == Some(head);
        b.review_first && matches!(ended, Some(Outcome::Fail | Outcome::Limit)) && head.only_commit() != b.only_repo().base && !self.steps.iter().any(ran)
    }

    /// The review status of the build (`outcome.set.review`). Once it is admitted to a pass:
    /// `ok` when a review judged the head, else `none`. Before that and otherwise: the verdict
    /// of [`Fold::reported_review`], `unreviewed` when none judged a commit.
    pub fn review_status(&self) -> Review {
        if self.ending.as_ref().is_some_and(|e| e.outcome == Outcome::Pass) {
            let judged = self.reviews.iter().any(|r| Some(&r.snapshot) == self.head.as_ref());
            return if judged { Review::Ok } else { Review::None };
        }
        match self.reported_review().map(|r| r.verdict) {
            Some(Verdict::Ok) => Review::Ok,
            Some(Verdict::Rejected) => Review::Rejected,
            _ => Review::Unreviewed,
        }
    }

    /// The label of the record step of the admitted ending.
    pub fn record_label(&self) -> Option<&str> {
        self.ending.as_ref()?;
        self.steps.iter().rev().find(|s| s.op == Work::Record).map(|s| s.block.as_str())
    }

    /// The step of a call or record that a further try would continue: the newest call that
    /// has not finished, once an ending is admitted its record step.
    fn unfinished(&self) -> Option<&StepFact> {
        let recording = self.ending.is_some();
        self.steps.iter().rev().find(|s| (s.op == Work::Record) == recording).filter(|s| !s.finished() && !s.dropped)
    }

    /// Whether the unfinished call is a `reset` that has moved the head in one of its tries: the
    /// next driver finishes its way back before it asks for it again.
    pub fn reset_cut_off(&self) -> bool {
        let Some(last) = self.unfinished().filter(|s| s.op == Work::Reset) else { return false };
        let same = |s: &&StepFact| s.block == last.block && s.op == last.op;
        let first = self.steps.iter().rev().filter(same).find(|s| s.try_n == 1);
        first.is_some_and(|s| s.before != self.head)
    }

    /// The numbers of the step that opens `label` for `op` next. The label and op of the
    /// unfinished call are its next try, as in [`crate::replay::decide`]. Any other is a new
    /// call: its `use` counts the finished calls of the label only, so that it is the number
    /// a script that runs again from the top arrives at. The record step is no call and is
    /// counted apart.
    pub fn numbers(&self, label: &str, op: Work) -> Numbers {
        let attempts = self.attempts.get(label).copied().unwrap_or(0);
        let (use_n, try_n) = match self.unfinished().filter(|s| s.block == label && s.op == op) {
            Some(s) => (s.use_n, s.try_n + 1),
            None => {
                let same = |s: &&StepFact| s.block == label && (s.op == Work::Record) == (op == Work::Record);
                (self.kept_steps().filter(same).filter(|s| s.finished()).count() as u32 + 1, 1)
            }
        };
        Numbers { n: self.steps_opened + 1, attempt: attempts + 1, use_n, try_n }
    }

    /// The details of the `usage` limit the build stopped at.
    pub fn usage_stop(&self) -> Option<UsageStop> {
        let l = self.limit.as_ref().filter(|l| l.limit_kind == LimitKind::Usage)?;
        Some(UsageStop { runtime: l.runtime, message: l.message.clone(), resets: l.resets.clone() })
    }

    /// Whether the build ended `limit` with `limit_kind` `time` (a session ran out of
    /// time): `resume-build` reopens it without an answer.
    pub fn time_limited(&self) -> bool {
        self.limited_by(LimitKind::Time)
    }

    /// Whether the build ended `limit` with `limit_kind` `time` or `usage`: a plain
    /// `resume-build` continues it at the step that stopped.
    pub fn resumable_limit(&self) -> bool {
        self.time_limited() || self.limited_by(LimitKind::Usage)
    }

    /// Whether the build ended `limit` `sessions`: `resume-build --max-sessions` with a higher
    /// number continues it.
    pub fn session_limited(&self) -> bool {
        self.limited_by(LimitKind::Sessions)
    }

    /// Whether a `done` build found something: the newest check of the head, or the newest
    /// review of a label there, rejected it.
    pub fn rejected_at_head(&self) -> bool {
        let here = |j: &&Judged| Some(&j.snapshot) == self.head.as_ref();
        self.checks.iter().rev().find(here).is_some_and(|c| c.verdict == Verdict::Rejected)
            || self.reviews.iter().filter(here).any(|r| r.verdict == Verdict::Rejected)
    }

    pub fn limited_by(&self, kind: LimitKind) -> bool {
        self.outcome == Some(Outcome::Limit) && self.outcome_set.as_ref().is_some_and(|s| s.limit_kind == Some(kind))
    }

    /// The merge status (M2.1 merge mechanics step 13).
    pub fn merge_status(&self) -> MergeStatus {
        self.merge.as_ref().map_or(MergeStatus::None, MergeState::status)
    }

    /// Whether a merge attempt is open (`merge.started` without `merge.ended`): `resume-build`
    /// and `cancel-build` reconcile it (step 12).
    pub fn merge_open(&self) -> bool {
        self.merge.as_ref().is_some_and(|m| m.ended.is_none())
    }

    /// The block for the final line's `step`: the open step's, else the last closed one's.
    pub fn step_block(&self) -> Option<&str> {
        self.open.as_ref().map(|o| o.block.as_str()).or(self.last_closed.as_deref())
    }

    fn close(&mut self, block: &str, how: &str, closed: Closed) {
        self.open = None;
        self.last_close.insert(block.to_string(), how.to_string());
        self.last_closed = Some(block.to_string());
        if let Some(s) = self.steps.last_mut() {
            s.after = closed.finishes().then(|| self.head.clone()).flatten();
            s.closed = Some(closed);
        }
    }

    fn require_open(&self, block: &str, attempt: u32) -> Result<&OpenStep, String> {
        match &self.open {
            Some(o) if o.block == block && o.attempt == attempt => Ok(o),
            Some(o) => Err(format!("names step {block} attempt {attempt} but {} attempt {} is open", o.block, o.attempt)),
            None => Err(format!("names step {block} attempt {attempt} but no step is open")),
        }
    }

    fn created(&self) -> Result<&BuildCreated, String> {
        self.build.as_ref().ok_or_else(|| "the first event must be build.created".into())
    }

    /// Applies one event.
    pub fn apply(&mut self, event: &Event) -> Result<(), String> {
        if !matches!(event.data, EventData::BuildCreated(_)) {
            self.created()?;
        }
        self.last_seq = event.seq;
        match &event.data {
            EventData::BuildCreated(d) => {
                if self.build.is_some() {
                    return Err("a second build.created".into());
                }
                if let Some(m) = repos_problem(d) {
                    return Err(m);
                }
                if d.max_sessions == Some(0) {
                    return Err("build.created with a max_sessions it cannot have".into());
                }
                self.max_sessions = d.max_sessions;
                self.build = Some(d.clone());
                self.head = Some(Snapshot::of_only_repo(&d.only_repo().base));
            }
            EventData::DriverStarted(_) | EventData::DriverReleased(_) => {}
            EventData::ScriptStarted(_) | EventData::ScriptStopped(_) => {
                if let Some(m) = script_event_problem(self) {
                    return Err(m);
                }
                // A stop for the environment says nothing of the script's calls.
                self.waives &= !matches!(&event.data, EventData::ScriptStopped(s) if s.reason != StopCause::Environment);
            }
            EventData::Corrected(d) => {
                if let Some(m) = corrected_problem(self, d) {
                    return Err(m);
                }
                // Another version has to be asked for with the option again.
                self.waives = d.keep_changed || (self.waives && d.script.is_none());
                self.script = d.script.clone().or(self.script.take());
                (self.given_answer, self.given_max_sessions) = (d.answer.clone(), d.max_sessions);
                self.corrected_after = self.steps_opened;
                if let Some(back) = &d.back {
                    self.named_refs.extend(back.refs.iter().cloned());
                    self.go_back(back);
                    self.back = Some(back.clone());
                }
            }
            EventData::CallKept(d) => {
                if let Some(m) = call_kept_problem(self, d) {
                    return Err(m);
                }
                if let Some(s) = self.steps.iter_mut().find(|s| s.n == d.step) {
                    s.kept.push(d.clone());
                }
            }
            EventData::RefsSaved(d) => {
                if let Some(m) = refs_saved_problem(self, d) {
                    return Err(m);
                }
                self.named_refs.extend(d.refs.iter().cloned());
            }
            EventData::HeadSet(d) => {
                if let Some(m) = head_set_problem(self, d) {
                    return Err(m);
                }
                self.named_refs.extend(d.refs.iter().cloned());
                self.head = Some(d.to.clone());
                if let Some(o) = &mut self.open {
                    o.moved = true;
                }
            }
            EventData::Usage(d) => {
                self.usage_seen.insert((d.session_id.clone(), d.message_id.clone()));
            }
            EventData::StepOpened(d) => {
                if let Some(m) = opened_problem(self, d) {
                    return Err(m);
                }
                (self.back, self.waives) = (None, false);
                self.attempts.insert(d.block.clone(), d.attempt);
                self.steps_opened = d.n;
                if d.ending.is_some() {
                    self.ending = d.ending.clone();
                }
                self.steps.push(StepFact {
                    n: d.n,
                    block: d.block.clone(),
                    op: d.op,
                    attempt: d.attempt,
                    use_n: d.use_n,
                    try_n: d.try_n,
                    dir: d.dir.clone(),
                    args_sha256: d.args_sha256.clone(),
                    before: self.head.clone(),
                    after: None,
                    closed: None,
                    files: vec![],
                    reopened: vec![],
                    line: d.line.clone(),
                    gates: vec![],
                    result: None,
                    dropped: false,
                    kept: vec![],
                });
                self.open = Some(OpenStep {
                    n: d.n,
                    block: d.block.clone(),
                    kind: d.kind,
                    op: d.op,
                    attempt: d.attempt,
                    token: d.token.clone(),
                    dir: d.dir.clone(),
                    runs_as: d.runs_as,
                    repair_of: d.repair_of.clone(),
                    session: None,
                    reviewers: d.reviewers.clone(),
                    sessions: BTreeMap::new(),
                    reviews: BTreeMap::new(),
                    verified: None,
                    moved: false,
                });
            }
            EventData::SessionStarted(d) => {
                let o = self.require_open(&d.block, d.attempt)?;
                if !o.takes_session(d.reviewer.as_deref()) {
                    return Err(format!("session.started for step {} that takes none", d.block));
                }
                // The sessions of a step with several reviewers count as one.
                if o.sessions.is_empty() {
                    self.sessions += 1;
                }
                if let Some(o) = &mut self.open {
                    let info = SessionInfo { pid: d.pid, pgid: d.pgid, started: d.started.clone() };
                    match &d.reviewer {
                        None => o.session = Some(info),
                        Some(r) => {
                            o.sessions.insert(r.clone(), info);
                        }
                    }
                }
            }
            EventData::ReviewRecorded(d) => {
                let o = self.require_open(&d.block, d.attempt)?;
                if let Some(m) = review_problem(o, self.head.as_ref(), d) {
                    return Err(m);
                }
                if let Some(o) = &mut self.open {
                    o.reviews.insert(d.reviewer.clone(), d.clone());
                }
                if let Some(s) = self.steps.last_mut() {
                    s.files.push(d.file());
                }
            }
            EventData::VerifyRecorded(d) => {
                let o = self.require_open(&d.block, d.attempt)?;
                if o.kind != BlockType::Check || d.verdict == Verdict::Blocked {
                    return Err(format!("verify.recorded for step {} is not a check", d.block));
                }
                if o.verified.is_some() {
                    return Err(format!("a second verify.recorded for step {}", d.block));
                }
                if let Some(m) = record_problem(self.created()?, self.head.as_ref(), d) {
                    return Err(m);
                }
                if let Some(o) = &mut self.open {
                    o.verified = Some((d.snapshot.clone(), d.verdict));
                }
                if d.verdict == Verdict::Ok {
                    self.verified.push(CheckEvidence { block: d.block.clone(), attempt: d.attempt, snapshot: d.snapshot.clone() });
                }
                if let Some(s) = self.steps.last_mut() {
                    s.gates = d.gates.clone();
                }
            }
            EventData::StepResult(d) => {
                let o = self.require_open(&d.block, d.attempt)?;
                let work = o.op;
                if o.kind != d.kind || d.detail.work() != work {
                    return Err(format!(
                        "step.result for {} has type {} and detail {}, not those of a {} step",
                        d.block,
                        d.kind.as_str(),
                        d.detail.work().as_str(),
                        work.as_str()
                    ));
                }
                if !verdict_allowed(work, d.verdict) {
                    return Err(format!("verdict {} is not allowed on {}", d.verdict, d.kind.as_str()));
                }
                if let Some(m) = result_problem(self.created()?, o, d) {
                    return Err(m);
                }
                if let Some(m) = reset_problem(self, d) {
                    return Err(m);
                }
                let verified = o.verified.as_ref().map(|(s, v)| (s, *v));
                let evidence = match &d.detail {
                    ResultDetail::Check(c) => c.evidence.as_ref(),
                    _ => None,
                };
                if let Some(m) = evidence.and_then(|e| evidence_problem(self, o, d, e)) {
                    return Err(m);
                }
                if work == Work::Check && evidence.is_none() && (verified.is_none() || verified != d.artifact_snapshot("gate-record").map(|s| (s, d.verdict))) {
                    return Err(format!("check step.result for {} without a verify.recorded of the same snapshot and verdict", d.block));
                }
                self.note(d);
                if work == Work::Setup {
                    self.setup_closed = true;
                    self.setup_ok = d.verdict == Verdict::Ok;
                }
                let question = match &d.detail {
                    ResultDetail::Record(r) => {
                        if self.ending.as_ref().map(|e| e.outcome) != Some(r.outcome) {
                            return Err("the record step records another outcome than the admitted ending".into());
                        }
                        self.record_closed = true;
                        None
                    }
                    ResultDetail::Change(c) => c.question.clone(),
                    ResultDetail::Design(c) => c.question.clone(),
                    ResultDetail::Author(c) => c.question.clone(),
                    ResultDetail::Setup(_) | ResultDetail::Check(_) | ResultDetail::Review(_) | ResultDetail::Run(_) | ResultDetail::Reset(_) => None,
                };
                if let Some(s) = d.artifact_snapshot("commit") {
                    self.head = Some(s.clone());
                }
                if let Some(s) = self.steps.last_mut() {
                    s.files = d.files.clone();
                    s.result = Some(d.clone());
                }
                let question = question.filter(|_| d.verdict == Verdict::Blocked);
                self.close(&d.block, d.verdict.as_str(), Closed::Result { verdict: d.verdict, reason: d.reason.clone(), question });
            }
            EventData::StepInterrupted(d) => {
                let o = self.require_open(&d.block, d.attempt)?;
                if let Some(m) = interrupted_problem(o, d) {
                    return Err(m);
                }
                // `spawn-failed` closes a session step with a runtime that never started.
                if d.reason == InterruptReason::SpawnFailed && !o.misses_session() {
                    return Err(format!("spawn-failed for step {} that does not run as a session or has a session.started", d.block));
                }
                if d.reason == InterruptReason::CouldNotRun
                    && let Some(m) = could_not_run_problem(o)
                {
                    return Err(m);
                }
                self.close(&d.block, d.reason.as_str(), Closed::Interrupted(d.reason));
            }
            EventData::LimitHit(d) => {
                if self.open.is_some() || self.outcome.is_some() || self.record_closed {
                    return Err("limit.hit with a step open or after the build ended".into());
                }
                // The timeout that was the last ending its call may have.
                let last = |l: &LimitHit| l.limit_kind == LimitKind::Time && d.limit_kind == LimitKind::NoResult && l.block == d.block;
                if self.ending.is_some() || self.limit.as_ref().is_some_and(|l| !last(l)) {
                    return Err("limit.hit while an ending or a limit stands".into());
                }
                self.limit = Some(d.clone());
            }
            EventData::OutcomeSet(d) => {
                if self.open.is_some() {
                    return Err("outcome.set with a step open".into());
                }
                if let Some(m) = snapshot_problem(self.created()?, &d.snapshot) {
                    return Err(format!("outcome.set has {m}"));
                }
                if d.outcome == Outcome::Cancelled {
                    if self.outcome == Some(Outcome::Cancelled) {
                        return Err("a second cancelled outcome".into());
                    }
                    // Before an ending is admitted the log does not say where the build was
                    // heading; `after` is then what the canceller knew.
                    let known = self.outcome.or(self.ending.as_ref().map(|e| e.outcome));
                    if d.after == Some(Outcome::Cancelled) || (known.is_some() && d.after != known) {
                        return Err("cancelled outcome names the wrong `after`".into());
                    }
                } else {
                    if self.outcome.is_some() {
                        return Err("an outcome is already set".into());
                    }
                    if !self.record_closed {
                        return Err("outcome.set before the record step closed".into());
                    }
                    let p = self.ending.as_ref().ok_or("outcome.set without an admitted ending")?;
                    if d.outcome != p.outcome
                        || d.origin.as_ref() != Some(&p.origin)
                        || d.limit_kind != p.limit_kind
                        || d.question != p.question
                        || d.after.is_some()
                    {
                        return Err("outcome.set does not equal the admitted ending".into());
                    }
                }
                self.outcome = Some(d.outcome);
                self.outcome_set = Some(d.clone());
            }
            // An answer, and a retry after the time or usage limit,
            // take the ending back; a plain retry changes nothing.
            EventData::Reopened(d) => {
                if let Some(m) = reopen_problem(self, d) {
                    return Err(m);
                }
                if d.after.is_some() {
                    self.take_ending_back();
                }
                self.max_sessions = d.max_sessions.or(self.max_sessions);
                (self.given_answer, self.given_max_sessions) = (None, None);
                if let Some(s) = self.steps.iter_mut().rev().find(|s| !s.dropped) {
                    s.reopened.push(d.clone());
                }
            }
            // M2.1 merge mechanics: one attempt after a pass, a merge commit prepared before
            // it is published, and one ending (also after a later `cancelled`, when
            // `resume-build` reconciles the attempt).
            EventData::MergeStarted(d) => {
                if let Some(m) = merge_started_problem(self, d) {
                    return Err(m);
                }
                self.merge = Some(MergeState {
                    repo: d.repo.clone(),
                    target: d.target.clone(),
                    t: d.t.clone(),
                    v: d.v.clone(),
                    tested: vec![],
                    moved: vec![],
                    prepared: None,
                    ended: None,
                });
            }
            EventData::MergeTested(d) => {
                if let Some(m) = merge_tested_problem(self, d) {
                    return Err(m);
                }
                if let Some(m) = &mut self.merge {
                    m.tested.push(d.clone());
                }
            }
            EventData::MergeMoved(d) => {
                if let Some(m) = merge_moved_problem(self, d) {
                    return Err(m);
                }
                if let Some(m) = &mut self.merge {
                    m.moved.push(d.t.clone());
                }
            }
            EventData::MergePrepared(d) => {
                if let Some(m) = merge_prepared_problem(self, d) {
                    return Err(m);
                }
                if let Some(m) = &mut self.merge {
                    m.prepared = Some(d.clone());
                }
            }
            EventData::MergeEnded(d) => {
                if let Some(m) = merge_ended_problem(self, d) {
                    return Err(m);
                }
                if let Some(m) = &mut self.merge {
                    m.ended = Some(d.clone());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Artifact, ArtifactForm, ChangeDetail, DesignDetail, Evidence, GateEntry, Origin, RepoEntry, ReviewDetail, SetupDetail, Severity, artifact_form,
    };
    use crate::history::continues_at;
    use crate::rules::Ruled;
    use crate::testutil;
    use serde_json::{Value, json};

    fn repo(name: &str) -> RepoEntry {
        RepoEntry { name: name.into(), ..testutil::created("b").repos.remove(0) }
    }

    /// The snapshot of the one repository at `commit`.
    fn at(commit: &str) -> Snapshot {
        Snapshot::of_only_repo(commit)
    }

    /// Snapshots whose names are not the build's: none, one more, another.
    fn wrong_names() -> [Snapshot; 3] {
        [r#"{}"#, r#"{"main":"c1","lib":"c1"}"#, r#"{"lib":"c1"}"#].map(|s| serde_json::from_str(s).unwrap())
    }

    /// A script build in memory: a test names each request, the engine answers it
    /// ([`testutil::ruled`]) and the reducer's guards open its step.
    #[derive(Clone)]
    struct Mem {
        fold: Fold,
    }

    /// Where a build is heading, admitted or not yet.
    #[derive(Debug, Clone, PartialEq)]
    struct Pending {
        outcome: Outcome,
        origin: Origin,
        limit_kind: Option<LimitKind>,
        question: Option<String>,
    }

    impl Mem {
        fn new() -> Mem {
            Mem::with_sessions(12)
        }

        /// A build with this session limit.
        fn with_sessions(max: u32) -> Mem {
            let mut m = Mem { fold: Fold::default() };
            m.apply(EventData::BuildCreated(BuildCreated { max_sessions: Some(max), ..testutil::created("b") })).unwrap();
            m
        }

        fn apply(&mut self, data: EventData) -> Result<(), String> {
            testutil::apply(&mut self.fold, data)
        }

        /// What the engine does with the request labelled `block`, with `args`.
        fn ruled(&self, block: &str, args: Value) -> Ruled {
            testutil::ruled(&self.fold, block, work(block).as_str(), args, &[])
        }

        /// What it does with `block` asked for again, or next.
        fn asks(&self, block: &str) -> Ruled {
            self.ruled(block, json!({}))
        }

        /// What it does with `lane.finish()`.
        fn finishes(&self) -> Ruled {
            testutil::ruled(&self.fold, "finish", "finish", json!({}), &[])
        }

        /// The admitted ending, else the one the engine gives by itself, whatever the script asks
        /// for: of a failed setup, a question or a limit that stands. A check never ends a build.
        fn pending(&self) -> Option<Pending> {
            if let Some(e) = self.fold.ending.clone() {
                return Some(Pending { outcome: e.outcome, origin: e.origin, limit_kind: e.limit_kind, question: e.question });
            }
            match self.asks("verify") {
                Ruled::End(e) => Some(Pending { outcome: e.outcome, origin: e.origin, limit_kind: e.limit.map(|l| l.kind), question: e.question }),
                _ => None,
            }
        }

        /// Opens a step of `block`: the call of that name, or the record step of the admitted
        /// ending, of the engine's own or of `lane.finish()`.
        fn open(&mut self, block: &str) -> u32 {
            if block != "record" {
                let Ruled::Call(c) = self.asks(block) else { panic!("{block}: {:?}", self.asks(block)) };
                assert_eq!(c.label, block);
                let step = crate::reducer::open_call(&self.fold, &c, "t").unwrap();
                self.apply(EventData::StepOpened(step)).unwrap();
            } else if self.fold.ending.is_some() {
                let step = crate::reducer::reopen_record(&self.fold, &Default::default(), "t").unwrap();
                self.apply(EventData::StepOpened(step)).unwrap();
            } else {
                let own = Some(self.asks("verify")).filter(|r| matches!(r, Ruled::End(_)));
                let Ruled::End(e) = own.unwrap_or_else(|| self.finishes()) else { panic!("{:?}", self.finishes()) };
                self.events(crate::reducer::admit_ending(&self.fold, &e, "t").unwrap());
            }
            self.fold.attempts[block]
        }

        /// The session of the open step, of `reviewer` when there are several.
        fn session(&mut self, reviewer: Option<&str>) -> Result<(), String> {
            let o = self.fold.open.as_ref().unwrap();
            let started = crate::event::SessionStarted {
                block: o.block.clone(),
                attempt: o.attempt,
                pid: 1,
                pgid: 1,
                started: "s".into(),
                prefix_hash: "p".into(),
                definition: "d".into(),
                runtime: crate::runtime::RuntimeId::ClaudeCode,
                model: "m".into(),
                effort: None,
                reviewer: reviewer.map(str::to_string),
                agent: None,
            };
            self.apply(EventData::SessionStarted(started))
        }

        /// Closes the step with the artifacts its op records and `verdict` records.
        fn result(&mut self, block: &str, attempt: u32, verdict: Verdict, detail: ResultDetail) -> Result<(), String> {
            let artifacts = declared(block, verdict);
            self.result_with(block, attempt, verdict, detail, artifacts)
        }

        fn result_with(&mut self, block: &str, attempt: u32, verdict: Verdict, detail: ResultDetail, artifacts: Vec<Artifact>) -> Result<(), String> {
            let kind = work(block).kind();
            let files = match &detail {
                ResultDetail::Change(_) | ResultDetail::Design(_) | ResultDetail::Review(_) => vec![ResultFile::of("r", b"")],
                _ => vec![],
            };
            self.apply(EventData::StepResult(StepResult {
                block: block.into(),
                kind,
                attempt,
                verdict,
                by: ResultBy::Mcp,
                reason: None,
                artifacts,
                files,
                detail,
            }))
        }
    }

    /// What the step labelled `label` does.
    fn work(label: &str) -> Work {
        match label {
            "setup" => Work::Setup,
            "design" => Work::Design,
            "implement" => Work::Change,
            "verify" => Work::Check,
            "review" => Work::Review,
            "record" => Work::Record,
            other => panic!("no step {other}"),
        }
    }

    /// The entries a step of `block` records with `verdict`, those tied to a commit at `c1`.
    fn declared(block: &str, verdict: Verdict) -> Vec<Artifact> {
        work(block).outputs().iter().filter(|k| recorded_on(k, verdict)).map(|k| entry(k)).collect()
    }

    fn entry(kind: &str) -> Artifact {
        match artifact_form(kind) {
            ArtifactForm::Snapshot => Artifact::at_snapshot(kind, &at("c1")),
            ArtifactForm::File => Artifact::file(kind, &format!("{kind}.md"), kind.as_bytes()),
        }
    }

    fn change() -> ResultDetail {
        ResultDetail::Change(ChangeDetail { summary: "s".into(), question: None, result: "r".into() })
    }

    /// Verify run on `c1` with `verdict`: its `verify.recorded` and `step.result`.
    fn verify(m: &mut Mem, verdict: Verdict) {
        let a = m.open("verify");
        let record = VerifyRecorded {
            block: "verify".into(),
            attempt: a,
            snapshot: at("c1"),
            contract: None,
            evidence: Evidence::Full,
            verdict,
            gates: if verdict == Verdict::Ok { vec![gate()] } else { vec![] },
        };
        m.apply(EventData::VerifyRecorded(record)).unwrap();
        m.result("verify", a, verdict, ResultDetail::Check(crate::event::CheckDetail { gate: None, evidence: None })).unwrap();
    }

    fn design(verdict: Verdict) -> ResultDetail {
        ResultDetail::Design(DesignDetail { summary: "s".into(), question: (verdict == Verdict::Blocked).then(|| "Which port?".into()), result: "r".into() })
    }

    fn review(findings: &[Severity]) -> ResultDetail {
        ResultDetail::Review(ReviewDetail {
            summary: "s".into(),
            findings: findings.iter().map(|&severity| Finding { severity, text: "t".into(), location: None, reviewer: None }).collect(),
            result: "r".into(),
        })
    }

    fn gate() -> GateEntry {
        GateEntry {
            gate: "tests".into(),
            index: 0,
            repo: "main".into(),
            argv: vec!["t".into()],
            result: GateResult::Pass,
            exit: Some(0),
            signal: None,
            reason: None,
            duration_ms: 1,
            out: "o".into(),
            evidence: Evidence::Full,
            digest: None,
            selected: None,
        }
    }

    /// setup, design ok, implement ok at c1, verify ok: a review is what a pass needs.
    fn to_review() -> Mem {
        to_review_in(Mem::new())
    }

    fn to_review_in(mut m: Mem) -> Mem {
        let a = m.open("setup");
        let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
        let a = m.open("design");
        assert!(m.fold.artifacts.is_empty(), "setup records nothing");
        m.result("design", a, Verdict::Ok, design(Verdict::Ok)).unwrap();
        let note = m.fold.artifact("note").unwrap();
        assert_eq!((note.path.as_deref(), note.sha256.clone()), (Some("note.md"), Some(crate::sha256::hex(b"note"))));
        let a = m.open("implement");
        m.result("implement", a, Verdict::Ok, change()).unwrap();
        verify(&mut m, Verdict::Ok);
        assert_eq!(m.pending(), None);
        assert!(matches!(m.finishes(), Ruled::Refuse(w) if w.contains("no review of the final commit")), "a pass waits for the review");
        m
    }

    /// D92: said only of a build that reviews first, that ended `fail` or `limit`, with a change no
    /// check has a record of.
    #[test]
    fn a_head_without_a_test_run_is_named_only_after_a_review_first_build_failed() {
        let mut tested = to_review();
        tested.fold.build.as_mut().unwrap().review_first = true;
        tested.fold.outcome = Some(Outcome::Fail);
        assert!(!tested.fold.head_untested(), "the check passed there");
        tested.fold.head = Some(at("c2"));
        assert!(tested.fold.head_untested(), "a check of an earlier commit is none of the head");
        for (outcome, says) in [
            (Some(Outcome::Limit), true),
            (Some(Outcome::Pass), false),
            (Some(Outcome::Blocked), false),
            (Some(Outcome::Done), false),
            (Some(Outcome::Cancelled), false),
            (None, false),
        ] {
            tested.fold.outcome = outcome;
            assert_eq!(tested.fold.head_untested(), says, "{outcome:?}");
        }
        tested.fold.outcome = Some(Outcome::Fail);
        tested.fold.head = Some(at("base"));
        assert!(!tested.fold.head_untested(), "nothing changed");
        tested.fold.head = Some(at("c2"));
        tested.fold.build.as_mut().unwrap().review_first = false;
        assert!(!tested.fold.head_untested(), "the old order says nothing new");

        // A check that rejected is a test run too.
        let mut m = Mem::new();
        m.fold.build.as_mut().unwrap().review_first = true;
        let a = m.open("setup");
        let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
        let a = m.open("design");
        m.result("design", a, Verdict::Ok, design(Verdict::Ok)).unwrap();
        let a = m.open("implement");
        m.result("implement", a, Verdict::Ok, change()).unwrap();
        m.fold.outcome = Some(Outcome::Fail);
        assert!(m.fold.head_untested());
        m.fold.outcome = None;
        verify(&mut m, Verdict::Rejected);
        m.fold.outcome = Some(Outcome::Fail);
        assert!(!m.fold.head_untested());
    }

    #[test]
    fn a_rejected_review_is_followed_by_its_repair_and_an_ok_review_by_the_pass() {
        let mut m = to_review();
        let a = m.open("review");
        m.result("review", a, Verdict::Rejected, review(&[Severity::Minor, Severity::Blocking])).unwrap();
        assert!(matches!(m.finishes(), Ruled::Refuse(w) if w.contains("the newest review of review rejected the final commit")));
        m.open_repair("review");
        assert_eq!(m.fold.open.as_ref().unwrap().repair_of, Some(StepRef { block: "review".into(), attempt: 1 }));

        let mut m = to_review();
        let a = m.open("review");
        m.result("review", a, Verdict::Ok, review(&[Severity::Minor])).unwrap();
        let Ruled::End(e) = m.finishes() else { panic!("{:?}", m.finishes()) };
        assert_eq!((e.outcome, e.origin.block.as_str()), (Outcome::Pass, "review"));
    }

    #[test]
    fn the_newest_review_verdict_is_the_review_status() {
        let mut m = to_review();
        assert_eq!((m.fold.review(), m.fold.findings(), m.fold.review_status()), (None, None, Review::Unreviewed));
        let a = m.open("review");
        m.result("review", a, Verdict::Rejected, review(&[Severity::Blocking, Severity::Minor, Severity::Blocking])).unwrap();
        let r = m.fold.review().unwrap();
        assert_eq!((r.block.as_str(), r.attempt, &r.snapshot, r.verdict), ("review", 1, &at("c1"), Verdict::Rejected));
        assert_eq!((m.fold.findings(), m.fold.review_status()), (Some((2, 1)), Review::Rejected));
        // Left behind by a reset to the base, it is still the newest, but not for `done`.
        let mut f = m.fold.clone();
        f.head = Some(at("base"));
        assert_eq!((f.findings(), f.review_status()), (Some((2, 1)), Review::Rejected));
        let origin = Origin { block: "review".into(), attempt: Some(1), verdict: None, reason: None };
        f.ending = Some(crate::event::AdmittedEnding {
            outcome: Outcome::Done,
            origin,
            limit_kind: None,
            question: None,
            review_policy: crate::event::ReviewPolicy::Required,
            merge: true,
            report: None,
            summary: None,
        });
        assert_eq!((f.findings(), f.review_status()), (None, Review::Unreviewed));
        f.head = Some(at("c1"));
        assert_eq!((f.findings(), f.review_status()), (Some((2, 1)), Review::Rejected));
        let state = serde_json::to_string(&m.fold).unwrap();
        let entry = r#""diff-findings":{"path":null,"sha256":null,"snapshot":{"main":"c1"},"block":"review","attempt":1,"verdict":"rejected"}"#;
        assert!(state.contains(entry), "{state}");
    }

    impl Mem {
        /// Opens implement as the repair of the call `of`.
        fn open_repair(&mut self, of: &str) -> u32 {
            let asked = self.ruled("implement", json!({"repair": {"result": of}}));
            let Ruled::Call(c) = asked else { panic!("{asked:?}") };
            let step = crate::reducer::open_call(&self.fold, &c, "t").unwrap();
            self.apply(EventData::StepOpened(step)).unwrap();
            self.fold.attempts["implement"]
        }
    }

    /// Review rejected, implement repaired at c1 (unchanged), verify ok, with their two sessions.
    fn reject_and_repair(m: &mut Mem) {
        let a = m.open("review");
        m.session(None).unwrap();
        m.result("review", a, Verdict::Rejected, review(&[Severity::Blocking])).unwrap();
        let a = m.open_repair("review");
        m.session(None).unwrap();
        m.result("implement", a, Verdict::Ok, change()).unwrap();
        verify(m, Verdict::Ok);
    }

    #[test]
    fn the_session_limit_comes_with_its_limit_hit_in_place_of_the_next_session() {
        let mut m = to_review_in(Mem::with_sessions(3));
        reject_and_repair(&mut m);
        assert!(matches!(m.asks("review"), Ruled::Call(_)), "two of three sessions used");
        m.end_session("review", InterruptReason::DriverStopped);
        assert_eq!((m.fold.sessions, m.fold.max_sessions), (3, Some(3)));
        assert!(matches!(m.asks("verify"), Ruled::Call(_)), "a check is no session");
        // The engine gives the limit instead of the session; it comes with the ending.
        let Ruled::End(ending) = m.asks("review") else { panic!("{:?}", m.asks("review")) };
        let ev = crate::reducer::admit_ending(&m.fold, &ending, "t").unwrap();
        let [EventData::LimitHit(limit), EventData::StepOpened(step)] = &ev[..] else { panic!("{ev:?}") };
        assert_eq!((limit.limit_kind, limit.block.as_str(), limit.attempt, limit.value), (LimitKind::Sessions, "review", None, 3));
        assert_eq!((step.block.as_str(), step.op), ("record", Work::Record));
        // The fold refuses the ending without its limit.hit.
        assert!(m.clone().apply(ev[1].clone()).unwrap_err().contains("without its limit.hit"));
        m.events(ev);
        let p = m.pending().unwrap();
        assert_eq!((p.outcome, p.origin.block.as_str(), p.limit_kind), (Outcome::Limit, "review", Some(LimitKind::Sessions)));
        assert_eq!((m.fold.record_label(), m.fold.head.as_ref()), (Some("record"), Some(&at("c1"))));
        assert_eq!(m.fold.review_status(), Review::Rejected);
    }

    #[test]
    fn a_review_verdict_must_follow_from_its_findings_and_cannot_ask() {
        for (verdict, findings) in
            [(Verdict::Ok, &[Severity::Blocking][..]), (Verdict::Rejected, &[Severity::Minor][..]), (Verdict::Rejected, &[][..]), (Verdict::Blocked, &[][..])]
        {
            let mut m = to_review();
            let a = m.open("review");
            assert!(m.result("review", a, verdict, review(findings)).is_err(), "{verdict} {findings:?}");
        }
        let mut m = to_review();
        let a = m.open("review");
        let r = StepResult {
            block: "review".into(),
            kind: BlockType::Review,
            attempt: a,
            verdict: Verdict::Failed,
            by: ResultBy::Mcp,
            reason: Some("cannot review".into()),
            artifacts: vec![],
            files: vec![ResultFile::of("r", b"")],
            detail: review(&[]),
        };
        let mut judged = r.clone();
        judged.artifacts = vec![entry("diff-findings")];
        assert!(m.apply(EventData::StepResult(judged)).unwrap_err().contains("records artifact diff-findings on verdict failed"));
        m.apply(EventData::StepResult(r)).unwrap();
        assert_eq!(m.fold.last_close["review"], "failed");
        assert_eq!(m.fold.review(), None);
    }

    #[test]
    fn design_results_store_the_note_only_on_ok_and_a_blocked_design_asks() {
        let mut m = Mem::new();
        let a = m.open("setup");
        let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
        let a = m.open("design");
        assert!(m.result_with("design", a, Verdict::Ok, design(Verdict::Ok), vec![]).unwrap_err().contains("without its declared artifact note"));
        let noted = vec![entry("note")];
        assert!(m.result_with("design", a, Verdict::Blocked, design(Verdict::Blocked), noted).unwrap_err().contains("on verdict blocked"));
        let ResultDetail::Design(mut silent) = design(Verdict::Blocked) else { unreachable!() };
        silent.question = None;
        assert!(m.result("design", a, Verdict::Blocked, ResultDetail::Design(silent)).is_err());
        m.result("design", a, Verdict::Blocked, design(Verdict::Blocked)).unwrap();
        assert!(m.fold.artifacts.is_empty(), "a blocked design stores no note");
        let p = m.pending().unwrap();
        assert_eq!((p.outcome, p.question.as_deref()), (Outcome::Blocked, Some("Which port?")));
    }

    /// A result records exactly the kinds its op records, each once and in its form.
    #[test]
    fn artifacts_must_fit_the_outputs_of_the_op() {
        let mut m = Mem::new();
        let a = m.open("setup");
        let setup = ResultDetail::Setup(SetupDetail { worktrees: Default::default(), definitions: Default::default() });
        let e = m.result_with("setup", a, Verdict::Ok, setup.clone(), vec![entry("note")]).unwrap_err();
        assert_eq!(e, "step setup records undeclared artifact note");
        m.result("setup", a, Verdict::Ok, setup).unwrap();
        let a = m.open("design");
        let half = Artifact { sha256: None, ..entry("note") };
        for (artifacts, want) in [
            (vec![entry("note"), entry("commit")], "step design records undeclared artifact commit"),
            (vec![entry("note"), entry("note")], "step design records artifact note twice"),
            (vec![Artifact::at_snapshot("note", &at("c1"))], "artifact note of step design does not have the fields of its kind"),
            (vec![half], "artifact note of step design does not have the fields of its kind"),
            (vec![], "step design ends ok without its declared artifact note"),
        ] {
            let e = m.result_with("design", a, Verdict::Ok, design(Verdict::Ok), artifacts).unwrap_err();
            assert_eq!(e, want);
            assert!(m.fold.open.is_some() && m.fold.artifacts.is_empty(), "{want}");
        }
        m.result("design", a, Verdict::Ok, design(Verdict::Ok)).unwrap();
        // A change stopped without a commit records nothing.
        let a = m.open("implement");
        assert!(m.result_with("implement", a, Verdict::Failed, change(), vec![entry("commit")]).unwrap_err().contains("on verdict failed"));
        m.result("implement", a, Verdict::Failed, change()).unwrap();
        assert_eq!((m.fold.artifact("commit"), m.fold.head.as_ref()), (None, Some(&at("base"))));
    }

    /// A check records its gate record on every verdict: a newer failure replaces a pass.
    #[test]
    fn a_newer_verdict_replaces_an_older_pass() {
        for verdict in [Verdict::Rejected, Verdict::Failed] {
            let mut m = to_review();
            assert_eq!((m.fold.passed_check(&at("c1")), m.fold.verify_level()), (true, VerifyLevel::Full));
            let a = m.open("review");
            m.result("review", a, Verdict::Rejected, review(&[Severity::Blocking])).unwrap();
            let a = m.open("implement");
            m.result("implement", a, Verdict::Ok, change()).unwrap();
            verify(&mut m, verdict);
            let g = m.fold.artifact("gate-record").unwrap();
            assert_eq!((g.block.as_str(), g.attempt, g.verdict), ("verify", 2, verdict));
            assert_eq!(m.fold.verify_level(), VerifyLevel::None);
            assert_eq!(m.fold.checks.len(), 1, "one verdict per commit and label");
        }
        // The same for a review: ok, then rejected.
        let mut m = to_review();
        let a = m.open("review");
        m.result("review", a, Verdict::Ok, review(&[])).unwrap();
        assert_eq!((m.fold.review_status(), m.fold.findings()), (Review::Ok, Some((0, 0))));
        let a = m.open("review");
        m.result("review", a, Verdict::Rejected, review(&[Severity::Blocking])).unwrap();
        assert_eq!((m.fold.review().unwrap().attempt, m.fold.review_status()), (2, Review::Rejected));
    }

    #[test]
    fn a_result_of_another_detail_kind_is_refused_also_when_the_type_matches() {
        let setup = || ResultDetail::Setup(SetupDetail { worktrees: Default::default(), definitions: Default::default() });
        let record = |outcome| ResultDetail::Record(crate::event::RecordDetail { outcome });
        let mut m = Mem::new();
        let a = m.open("setup");
        assert!(m.result("setup", a, Verdict::Ok, record(Outcome::Pass)).unwrap_err().contains("detail record"));
        assert!(!m.fold.setup_closed && !m.fold.record_closed && m.fold.open.is_some());
        m.result("setup", a, Verdict::Ok, setup()).unwrap();
        assert!(m.fold.setup_closed && m.fold.setup_ok);
        let a = m.open("design");
        assert!(m.result("design", a, Verdict::Ok, record(Outcome::Pass)).unwrap_err().contains("detail record"));
        m.result("design", a, Verdict::Blocked, design(Verdict::Blocked)).unwrap();
        let a = m.open("record");
        assert!(m.result("record", a, Verdict::Ok, setup()).unwrap_err().contains("detail setup"));
        assert!(!m.fold.record_closed);
        // The record result, an `op` too, says nothing about setup.
        (m.fold.setup_closed, m.fold.setup_ok) = (false, false);
        m.result("record", a, Verdict::Ok, record(Outcome::Blocked)).unwrap();
        assert!(m.fold.record_closed && !m.fold.setup_closed && !m.fold.setup_ok);
    }

    #[test]
    fn driver_lost_closes_the_step_and_nothing_else() {
        let mut m = to_review();
        let a = m.open("review");
        let before = m.fold.clone();
        m.apply(EventData::StepInterrupted(StepInterrupted {
            block: "review".into(),
            attempt: a,
            reason: InterruptReason::DriverLost,
            exit: None,
            signal: None,
        }))
        .unwrap();
        assert_eq!(m.fold.open, None);
        assert_eq!(m.pending(), None);
        assert_eq!(m.fold.last_close["review"], "driver-lost");
        assert_eq!(m.fold.artifacts, before.artifacts, "an interrupted step records nothing");
        m.open("review");
        assert_eq!(m.fold.steps.last().map(|s| (s.use_n, s.try_n)), Some((1, 2)), "the same call goes on");
    }

    impl Mem {
        fn events(&mut self, data: Vec<EventData>) {
            for d in data {
                self.apply(d).unwrap();
            }
        }

        /// The record step and the outcome, as the driver writes them.
        fn finish(&mut self) {
            self.open("record");
            self.close_record();
        }

        /// The rest of it, with the record step open.
        fn close_record(&mut self) {
            let a = self.fold.attempts["record"];
            let outcome = self.fold.ending.as_ref().unwrap().outcome;
            let record = crate::event::RecordDetail { outcome };
            self.result("record", a, Verdict::Ok, ResultDetail::Record(record)).unwrap();
            let set = crate::reducer::set_outcome(&self.fold).unwrap();
            self.events(set);
        }

        fn reopen(&mut self, answer: Option<&str>) -> Result<Vec<EventData>, crate::log::Refusal> {
            self.reopen_with(answer, None)
        }

        /// `resume-build`, with `--max-sessions max` if given.
        fn reopen_with(&mut self, answer: Option<&str>, max: Option<u32>) -> Result<Vec<EventData>, crate::log::Refusal> {
            let at = crate::reducer::needs_chooser(&self.fold).then(|| continues_at(&self.fold));
            let r = crate::reducer::reopen(&self.fold, answer, at.as_deref(), max);
            if let Ok(ev) = &r {
                self.events(ev.clone());
            }
            r
        }
    }

    /// Setup ok, then design without a result and, tried again, `blocked`: two sessions of four.
    fn blocked_at_the_second_design() -> Mem {
        let mut m = Mem::with_sessions(4);
        let a = m.open("setup");
        let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
        m.end_session("design", InterruptReason::NoResult);
        let a = m.open("design");
        m.session(None).unwrap();
        m.result("design", a, Verdict::Blocked, design(Verdict::Blocked)).unwrap();
        m.finish();
        assert_eq!((m.fold.outcome, m.fold.sessions), (Some(Outcome::Blocked), 2));
        m
    }

    #[test]
    fn an_answer_reopens_the_asking_call_for_its_next_try() {
        let mut m = blocked_at_the_second_design();
        // The wrong flag for the state, and what the fold rejects.
        assert!(m.reopen(None).unwrap_err().0.contains("--answer"));
        let long = "x".repeat(ANSWER_MAX + 1);
        assert!(m.reopen(Some(&long)).is_err());
        let bad =
            Reopened { reason: ReopenReason::Answer, block: "implement".into(), answer: Some("a".into()), after: Some(Outcome::Blocked), max_sessions: None };
        assert!(m.apply(EventData::Reopened(bad)).unwrap_err().contains("block that asked"));

        let ev = m.reopen(Some("Port 8080.")).unwrap();
        let want = Reopened {
            reason: ReopenReason::Answer,
            block: "design".into(),
            answer: Some("Port 8080.".into()),
            after: Some(Outcome::Blocked),
            max_sessions: None,
        };
        assert_eq!(ev, vec![EventData::Reopened(want)]);
        assert_eq!((m.fold.outcome, m.fold.outcome_set.clone(), m.fold.ending.clone(), m.pending(), m.fold.record_closed), (None, None, None, None, false));
        // A second resume before the new attempt opens (the first died after its append) is a
        // plain retry of the same call.
        let ev = m.reopen(None).unwrap();
        assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.reason == ReopenReason::Retry && r.block == "design"));
        assert_eq!((m.fold.sessions, m.fold.max_sessions), (2, Some(4)), "neither gives a session");
        // The row of no-result endings starts again after the answer: one is a rerun.
        assert_eq!(m.end_session("design", InterruptReason::NoResult), 3);
        assert_eq!(m.fold.steps.last().map(|s| (s.use_n, s.try_n)), Some((1, 3)), "another try of the same call");
        assert_eq!(m.pending(), None);
        assert!(matches!(m.asks("design"), Ruled::Call(c) if c.label == "design"));
        // Every session counted, that of the answer too.
        m.end_session("design", InterruptReason::DriverStopped);
        let next = m.asks("design");
        assert!(matches!(&next, Ruled::End(e) if e.limit.as_ref().is_some_and(|l| l.kind == LimitKind::Sessions && l.value == 4)), "{next:?}");
    }

    #[test]
    fn a_retry_keeps_the_state_and_closes_an_open_step_driver_lost() {
        // A step open when the driver died: driver-lost, then the retry.
        let mut m = to_review();
        let a = m.open("review");
        assert!(m.reopen(Some("x")).unwrap_err().0.contains("no question"));
        let before = m.fold.clone();
        let ev = m.reopen(None).unwrap();
        assert_eq!(ev.iter().map(EventData::kind).collect::<Vec<_>>(), ["step.interrupted", "reopened"]);
        assert!(matches!(&ev[0], EventData::StepInterrupted(i) if i.reason == InterruptReason::DriverLost && i.attempt == a));
        assert!(matches!(&ev[1], EventData::Reopened(r) if r.block == "review" && r.reason == ReopenReason::Retry));
        assert_eq!((m.pending(), m.fold.head.clone()), (None, before.head));
        // Each way a try ends without a result: its session is used, and a retry gives none back.
        for (n, reason) in [InterruptReason::NoResult, InterruptReason::DriverStopped, InterruptReason::DriverLost].into_iter().enumerate() {
            m.end_session("review", reason);
            for _ in 0..2 {
                let ev = m.reopen(None).unwrap();
                assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.block == "review"), "{ev:?}");
            }
            assert_eq!((m.fold.sessions, m.fold.max_sessions), (n as u32 + 1, Some(12)), "{reason}");
        }
        let a = m.open("review");
        let step = StepRef { block: "review".into(), attempt: a };
        m.events(crate::reducer::interrupt(&m.fold, &step, InterruptReason::SpawnFailed, None, None, 90).unwrap());
        m.reopen(None).unwrap();
        assert_eq!((m.fold.sessions, m.fold.max_sessions), (3, Some(12)), "no session started");

        // Between steps (the newest step ended with a verdict): a retry names that step.
        let mut m = to_review();
        let ev = m.reopen(None).unwrap();
        assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.block == "verify"), "{ev:?}");
        m.open("review");
        assert_eq!(m.fold.steps.last().map(|s| (s.use_n, s.try_n)), Some((1, 1)));
    }

    #[test]
    fn every_log_prefix_around_record_outcome_and_reopen() {
        // A blocked design, cut at each event from the result to the outcome.
        let mut m = Mem::new();
        let a = m.open("setup");
        let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
        m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
        let a = m.open("design");
        m.result("design", a, Verdict::Blocked, design(Verdict::Blocked)).unwrap();
        // Pending blocked, the record step not opened: a retry, which names the call that asked,
        // finishes the path.
        let mut p = m.clone();
        assert!(p.reopen(Some("a")).unwrap_err().0.contains("no question"));
        let ev = p.reopen(None).unwrap();
        assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.block == "design" && r.after.is_none()));
        assert_eq!(p.pending().map(|x| x.outcome), Some(Outcome::Blocked));
        p.finish();
        assert_eq!(p.fold.outcome_set.as_ref().unwrap().question.as_deref(), Some("Which port?"));
        // The record step open: closed driver-lost, then reopened at record.
        let mut p = m.clone();
        p.open("record");
        let ev = p.reopen(None).unwrap();
        assert_eq!(ev.iter().map(EventData::kind).collect::<Vec<_>>(), ["step.interrupted", "reopened"]);
        assert!(matches!(&ev[1], EventData::Reopened(r) if r.block == "record"));
        assert_eq!(p.fold.sessions, 0, "record is no session");
        let elsewhere = Reopened { after: None, ..time_reopen("design") };
        assert!(p.clone().apply(EventData::Reopened(elsewhere)).unwrap_err().contains("reopens the record step of an admitted ending, not design"));
        p.finish();
        assert_eq!(p.fold.outcome, Some(Outcome::Blocked));
        // The record step closed, no outcome: the retry leads to outcome.set.
        let mut p = m.clone();
        let r = p.open("record");
        let record = crate::event::RecordDetail { outcome: Outcome::Blocked };
        p.result("record", r, Verdict::Ok, ResultDetail::Record(record)).unwrap();
        p.reopen(None).unwrap();
        assert_eq!(crate::reducer::next(&p.fold), crate::reducer::Next::SetOutcome);
        let set = crate::reducer::set_outcome(&p.fold).unwrap();
        p.events(set);
        // The outcome set: only an answer reopens it.
        assert!(p.reopen(None).unwrap_err().0.contains("waits for an answer"));
        p.reopen(Some("8080")).unwrap();
        assert_eq!(p.pending(), None);
        assert_eq!(p.open("design"), 2);
        // A build stopped before or during its setup runs it again.
        let mut s = Mem::new();
        for opened in [false, true] {
            if opened {
                s.open("setup");
            }
            let ev = s.reopen(None).unwrap();
            assert_eq!(ev.len(), if opened { 2 } else { 1 });
            assert!(matches!(ev.last(), Some(EventData::Reopened(r)) if r.block == "setup"), "{ev:?}");
        }
        assert_eq!(s.open("setup"), 2);
        // An ended build is not reopened.
        let mut e = to_review();
        let a = e.open("review");
        e.result("review", a, Verdict::Ok, review(&[])).unwrap();
        e.finish();
        assert!(e.reopen(None).unwrap_err().0.contains("ended pass"));
        assert!(e.reopen(Some("a")).unwrap_err().0.contains("ended pass"));
    }

    impl Mem {
        /// Opens `block` with its session and ends it at the step timeout, as the driver
        /// does (`step.interrupted` `timeout` and `limit.hit` `time` in one append).
        fn time_out(&mut self, block: &str) -> u32 {
            self.end_session(block, InterruptReason::Timeout)
        }

        /// Opens `block` with its session, which ends without a result for `reason`.
        fn end_session(&mut self, block: &str, reason: InterruptReason) -> u32 {
            let a = self.open(block);
            self.session(None).unwrap();
            let step = StepRef { block: block.into(), attempt: a };
            let ev = crate::reducer::interrupt(&self.fold, &step, reason, None, Some(15), 90).unwrap();
            self.events(ev);
            a
        }
    }

    fn time_reopen(block: &str) -> Reopened {
        Reopened { reason: ReopenReason::Retry, block: block.into(), answer: None, after: Some(Outcome::Limit), max_sessions: None }
    }

    /// A build that ended `limit` `time` is reopened by a retry with `after`
    /// `limit` at the call that ran out of time; it clears the ending and gives no session back.
    #[test]
    fn a_time_limit_is_reopened_at_its_call() {
        let mut m = to_review();
        m.time_out("review");
        m.finish();
        assert!(m.fold.time_limited());
        let used = (m.fold.sessions, m.fold.max_sessions);
        assert_eq!(used, (1, Some(12)));
        // The fold's refusals: another block, the record block, an answer, the wrong after.
        let mut bad = time_reopen("implement");
        assert!(m.clone().apply(EventData::Reopened(bad.clone())).unwrap_err().contains("ran out of time, not implement"));
        bad.block = "record".into();
        assert!(m.clone().apply(EventData::Reopened(bad)).unwrap_err().contains("not record"));
        let mut bad = time_reopen("review");
        bad.answer = Some("a".into());
        assert!(m.clone().apply(EventData::Reopened(bad)).unwrap_err().contains("with no answer"));
        let mut bad = time_reopen("review");
        bad.after = None;
        assert!(m.clone().apply(EventData::Reopened(bad)).unwrap_err().contains("without an outcome"));
        // The reducer refuses an answer and builds the event.
        assert!(m.reopen(Some("x")).unwrap_err().0.contains("stopped at the time limit and has no question to answer"));
        let ev = m.reopen(None).unwrap();
        assert_eq!(ev, vec![EventData::Reopened(time_reopen("review"))]);
        assert_eq!((m.fold.outcome, m.fold.outcome_set.clone(), m.fold.ending.clone(), m.pending(), m.fold.record_closed), (None, None, None, None, false));
        assert_eq!((m.fold.limit.as_ref(), m.fold.sessions, m.fold.max_sessions), (None, used.0, used.1));
        // The same form again is refused (the build no longer ended); a plain retry before
        // the new attempt changes nothing.
        assert!(m.clone().apply(EventData::Reopened(time_reopen("review"))).is_err());
        let ev = m.reopen(None).unwrap();
        assert_eq!(
            ev,
            vec![EventData::Reopened(Reopened { reason: ReopenReason::Retry, block: "review".into(), answer: None, after: None, max_sessions: None })]
        );
        assert_eq!((m.fold.sessions, m.fold.max_sessions), used);
        // The new attempt opens; a pass then runs the record step and the outcome again.
        let a = m.open("review");
        assert_eq!((a, m.fold.steps.last().map(|s| (s.use_n, s.try_n))), (2, Some((1, 2))));
        m.result("review", a, Verdict::Ok, review(&[])).unwrap();
        m.finish();
        assert_eq!((m.fold.outcome, m.fold.attempts["record"]), (Some(Outcome::Pass), 2));
    }

    /// A stop at the usage limit is no ending without a result. Its session counts like any other.
    #[test]
    fn usage_limits_are_no_part_of_a_streak_and_their_sessions_count() {
        let mut m = to_review_in(Mem::with_sessions(23));
        for n in 1..=20 {
            assert_eq!(m.end_session("review", InterruptReason::UsageLimit), n);
            assert!(m.fold.usage_stop().is_some());
            m.finish();
            assert!(m.fold.resumable_limit() && !m.fold.time_limited());
            assert!(m.reopen(Some("x")).unwrap_err().0.contains("stopped at the usage limit and has no question to answer"));
            let wrong = m.clone().apply(EventData::Reopened(time_reopen("implement"))).unwrap_err();
            assert!(wrong.contains("ran out of usage, not implement"), "{wrong}");
            assert_eq!(m.reopen(None).unwrap(), vec![EventData::Reopened(time_reopen("review"))]);
            assert_eq!((m.fold.limit.as_ref(), m.pending(), m.fold.outcome), (None, None, None));
            assert!(matches!(m.asks("review"), Ruled::Call(c) if c.label == "review"), "stop {n}");
            assert_eq!((m.fold.sessions, m.fold.max_sessions), (n, Some(23)), "stop {n}");
        }
        // One ending without a result after it is the first of its row; two still stop the build.
        m.end_session("review", InterruptReason::NoResult);
        assert_eq!(m.pending(), None);
        assert!(matches!(m.asks("review"), Ruled::Call(_)));
        let mut two = m.clone();
        two.end_session("review", InterruptReason::NoResult);
        assert_eq!(two.pending(), None);
        assert!(matches!(two.asks("review"), Ruled::Halt(_)));
        m.end_session("review", InterruptReason::UsageLimit);
        assert_eq!(m.pending().unwrap().limit_kind, Some(LimitKind::Usage));
        // The last session of the limit, though it stopped for the usage too.
        m.finish();
        m.reopen(None).unwrap();
        m.end_session("review", InterruptReason::UsageLimit);
        m.finish();
        m.reopen(None).unwrap();
        let next = m.asks("review");
        assert!(matches!(&next, Ruled::End(e) if e.limit.as_ref().is_some_and(|l| l.kind == LimitKind::Sessions && l.value == 23)), "{next:?}");
    }

    /// The `limit.hit` torn off the log: the plain retry goes on with the same call, as after a
    /// whole one.
    #[test]
    fn a_limit_without_its_limit_event_is_made_up_for_by_the_retry() {
        for reason in [InterruptReason::UsageLimit, InterruptReason::Timeout] {
            let mut m = to_review();
            let a = m.open("review");
            m.session(None).unwrap();
            let step = StepRef { block: "review".into(), attempt: a };
            let ev = crate::reducer::interrupt(&m.fold, &step, reason, Some(1), None, 90).unwrap();
            assert_eq!(ev.len(), 2);
            let mut whole = m.clone();
            whole.events(ev.clone());
            whole.finish();
            m.apply(ev[0].clone()).unwrap();
            assert_eq!((m.fold.limit.as_ref(), m.pending()), (None, None));
            whole.reopen(None).unwrap();
            let ev = m.reopen(None).unwrap();
            assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.block == "review" && r.after.is_none()), "{ev:?}");
            for m in [&mut m, &mut whole] {
                assert_eq!((m.open("review"), m.fold.sessions), (2, 1), "{reason}");
                assert_eq!(m.fold.steps.last().map(|s| (s.use_n, s.try_n)), Some((1, 2)), "{reason}");
            }
        }
    }

    /// Only a session has a step timeout or meets a usage limit, for the reader of a log as for
    /// its writer.
    #[test]
    fn a_timeout_or_usage_limit_of_a_step_that_is_no_session_is_corrupt() {
        for reason in [InterruptReason::Timeout, InterruptReason::UsageLimit] {
            let closes = |block: &str, attempt| EventData::StepInterrupted(StepInterrupted { block: block.into(), attempt, reason, exit: None, signal: None });
            let mut m = to_review();
            let mut check = m.clone();
            let a = check.open("verify");
            let e = check.apply(closes("verify", a)).unwrap_err();
            assert!(e.contains("step verify does not run as a session"), "{reason}: {e}");
            let a = m.open("review");
            m.session(None).unwrap();
            m.apply(closes("review", a)).unwrap();
            assert_eq!(m.fold.last_close["review"], reason.as_str());
        }
    }

    /// `limit` `sessions` goes on only with a higher limit, `no-result` not at all.
    #[test]
    fn a_session_limit_is_reopened_only_with_a_higher_one_and_no_result_never() {
        let mut m = to_review_in(Mem::with_sessions(2));
        reject_and_repair(&mut m);
        let Ruled::End(e) = m.asks("review") else { panic!("{:?}", m.asks("review")) };
        m.events(crate::reducer::admit_ending(&m.fold, &e, "t").unwrap());
        m.close_record();
        assert!(m.fold.session_limited() && !m.fold.resumable_limit());
        for max in [None, Some(1), Some(2)] {
            let why = m.reopen_with(None, max).unwrap_err().0;
            assert_eq!(why, "build b ended limit (sessions) after 2 sessions; run lanefactory resume-build b --max-sessions N with N above 2");
            let forged = Reopened { max_sessions: max, ..time_reopen("review") };
            assert!(m.clone().apply(EventData::Reopened(forged)).unwrap_err().contains("limit sessions with a higher one"), "{max:?}");
        }
        assert!(m.reopen_with(Some("a"), Some(3)).is_err(), "no question");
        let forged = Reopened { max_sessions: Some(3), ..time_reopen("implement") };
        assert!(m.clone().apply(EventData::Reopened(forged)).unwrap_err().contains("ran out of sessions, not implement"));
        let ev = m.reopen_with(None, Some(3)).unwrap();
        assert_eq!(ev, vec![EventData::Reopened(Reopened { max_sessions: Some(3), ..time_reopen("review") })]);
        assert_eq!((m.fold.outcome, m.fold.limit.as_ref(), m.pending(), m.fold.max_sessions), (None, None, None, Some(3)));
        m.end_session("review", InterruptReason::DriverStopped);
        assert!(matches!(m.asks("review"), Ruled::End(e) if e.limit.as_ref().is_some_and(|l| l.kind == LimitKind::Sessions && l.value == 3)));

        let mut m = to_review();
        for n in 1..=crate::rules::ENDINGS_MAX {
            m.end_session("review", InterruptReason::NoResult);
            if n < crate::rules::ENDINGS_MAX {
                m.reopen(None).unwrap();
            }
        }
        let Ruled::End(e) = m.asks("review") else { panic!("{:?}", m.asks("review")) };
        m.events(crate::reducer::admit_ending(&m.fold, &e, "t").unwrap());
        m.close_record();
        assert!(m.fold.limited_by(LimitKind::NoResult) && !m.fold.resumable_limit() && !m.fold.session_limited());
        for max in [None, Some(100)] {
            let why = m.reopen_with(None, max).unwrap_err().0;
            assert!(
                why.contains("ended limit (no-result): six sessions of review ended without a result; run lanefactory resume-build b --from review"),
                "{why}"
            );
            let forged = Reopened { max_sessions: max, ..time_reopen("review") };
            assert!(m.clone().apply(EventData::Reopened(forged)).is_err());
        }
        // Nor by a correction that keeps the call.
        let keep = crate::reducer::Correction { keep_changed: true, ..Default::default() };
        assert!(crate::reducer::correct(&m.fold, &keep, None, None).unwrap_err().0.contains("--from review"));
    }

    /// Every log prefix between a timeout and the next open continues with the same call.
    #[test]
    fn a_timed_out_review_and_every_prefix_up_to_the_next_open() {
        let mut m = to_review();
        reject_and_repair(&mut m);
        assert_eq!(m.time_out("review"), 2);
        // Pending limit, the record step not opened: a plain retry of the call, which ends
        // limit time again; then the time-limit reopen.
        let mut p = m.clone();
        let ev = p.reopen(None).unwrap();
        assert!(matches!(&ev[..], [EventData::Reopened(r)] if r.block == "review" && r.after.is_none()));
        p.finish();
        assert!(p.fold.time_limited());
        // The record step open: closed driver-lost, then a retry at record.
        let mut p = m.clone();
        p.open("record");
        let ev = p.reopen(None).unwrap();
        assert_eq!(ev.iter().map(EventData::kind).collect::<Vec<_>>(), ["step.interrupted", "reopened"]);
        assert_eq!(p.fold.sessions, 3, "record is no session");
        p.finish();
        assert!(p.fold.time_limited());
        // The record step closed, no outcome: the retry leads to outcome.set.
        let mut p = m.clone();
        let r = p.open("record");
        let record = crate::event::RecordDetail { outcome: Outcome::Limit };
        p.result("record", r, Verdict::Ok, ResultDetail::Record(record)).unwrap();
        p.reopen(None).unwrap();
        assert_eq!(crate::reducer::next(&p.fold), crate::reducer::Next::SetOutcome);
        p.events(crate::reducer::set_outcome(&p.fold).unwrap());
        assert!(p.fold.time_limited());
        // The outcome set: the time-limit reopen.
        m.finish();
        m.reopen(None).unwrap();
        // The driver died after the reopen: the next resume is a plain retry.
        let mut p = m.clone();
        p.reopen(None).unwrap();
        for mut p in [m, p] {
            assert_eq!((p.open("review"), p.fold.sessions, p.fold.max_sessions), (3, 3, Some(12)));
            assert_eq!(p.fold.steps.last().map(|s| (s.use_n, s.try_n)), Some((2, 2)));
        }
    }

    #[test]
    fn gate_entries_untracked_only_failures_and_digests() {
        let record = |entry: GateEntry, verdict: Verdict| VerifyRecorded {
            block: "verify".into(),
            attempt: 1,
            snapshot: at("c1"),
            contract: None,
            evidence: Evidence::Full,
            verdict,
            gates: vec![entry],
        };
        let fail = |reason: GateReason| GateEntry {
            result: GateResult::Fail,
            exit: Some(0),
            reason: Some(reason),
            digest: Some("steps/03-verify-a1/gates/0-tests.digest.md".into()),
            ..gate()
        };
        let build = Mem::new().fold.build.unwrap();
        // Untracked files alone: a rejection with a digest.
        assert_eq!(record_problem(&build, Some(&at("c1")), &record(fail(GateReason::WorktreeChanged), Verdict::Rejected)), None);
        assert_eq!(record_problem(&build, Some(&at("c1")), &record(fail(GateReason::Exit), Verdict::Rejected)), None);
        let bad = record_problem(&build, Some(&at("c1")), &record(fail(GateReason::Timeout), Verdict::Rejected));
        assert_eq!(bad.as_deref(), Some("a failed gate entry tests 0 with reason timeout"));
        let digest = GateEntry { digest: Some("d".into()), ..gate() };
        assert_eq!(record_problem(&build, Some(&at("c1")), &record(digest, Verdict::Ok)).as_deref(), Some("a passing gate entry tests 0 with a digest"));
    }

    #[test]
    fn a_build_has_exactly_one_repository_named_main() {
        let m = Mem::new();
        for (repos, names) in
            [(vec![], "names 0 repositories"), (vec![repo("main"), repo("lib")], "names 2 repositories"), (vec![repo("lib")], "names the repository lib")]
        {
            let created = BuildCreated { repos, ..m.fold.build.clone().unwrap() };
            let want = format!("build.created {names}; exactly one, named main, is accepted");
            assert_eq!(crate::reducer::create(&Fold::default(), created.clone()).unwrap_err().0, want);
            let mut f = Fold::default();
            let e = Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: EventData::BuildCreated(created) };
            assert_eq!(f.apply(&e).unwrap_err(), want);
            assert_eq!((f.build, f.head), (None, None));
        }
    }

    /// Every recorded snapshot names exactly the build's repositories.
    #[test]
    fn a_snapshot_of_other_repositories_is_refused() {
        for s in wrong_names() {
            // The change, its check and the review of it.
            let mut m = Mem::new();
            let a = m.open("setup");
            let setup = SetupDetail { worktrees: Default::default(), definitions: Default::default() };
            m.result("setup", a, Verdict::Ok, ResultDetail::Setup(setup)).unwrap();
            let a = m.open("design");
            m.result("design", a, Verdict::Ok, design(Verdict::Ok)).unwrap();
            let a = m.open("implement");
            let e = m.result_with("implement", a, Verdict::Ok, change(), vec![Artifact::at_snapshot("commit", &s)]).unwrap_err();
            assert!(e.starts_with("artifact commit of step implement has a snapshot of the repositories"), "{e}");
            m.result("implement", a, Verdict::Ok, change()).unwrap();
            let a = m.open("verify");
            for verdict in [Verdict::Ok, Verdict::Rejected] {
                let e = m.apply(EventData::VerifyRecorded(record_at(a, &s, verdict, gate()))).unwrap_err();
                assert!(e.starts_with("verify.recorded has a snapshot of the repositories"), "{e}");
            }
            let mut m = to_review();
            let a = m.open("review");
            let e = m.result_with("review", a, Verdict::Ok, review(&[]), vec![Artifact::at_snapshot("diff-findings", &s)]).unwrap_err();
            assert!(e.contains("has a snapshot of the repositories"), "{e}");
            m.result("review", a, Verdict::Ok, review(&[])).unwrap();
            // The outcome, set and cancelled.
            let mut set = crate::reducer::cancel(&m.fold).unwrap();
            let Some(EventData::OutcomeSet(o)) = set.last_mut() else { panic!("{set:?}") };
            o.snapshot = s;
            let e = m.apply(set.remove(0)).unwrap_err();
            assert!(e.starts_with("outcome.set has a snapshot of the repositories"), "{e}");
        }
    }

    fn selected(result: GateResult, reason: Option<GateReason>, verdict: Option<SelectedVerdict>) -> GateEntry {
        let run = crate::event::SelectedRun { verdict, ..Default::default() };
        GateEntry { result, reason, evidence: Evidence::Selected, selected: Some(run), ..gate() }
    }

    /// The pass rule with selected entries: only full ones make a pass, and a selected one that
    /// failed or changed the worktree refuses it.
    #[test]
    fn a_pass_on_selected_evidence_is_refused() {
        let build = Mem::new().fold.build.unwrap();
        let full = |index| GateEntry { index, ..gate() };
        let check = |evidence, verdict, gates: Vec<GateEntry>| {
            let r = VerifyRecorded { evidence, gates, ..record_at(1, &at("c1"), verdict, gate()) };
            record_problem(&build, Some(&at("c1")), &r)
        };
        let ok = |gates| check(Evidence::Full, Verdict::Ok, gates);
        let passed = || selected(GateResult::Pass, None, Some(SelectedVerdict::Pass));
        let failed = || selected(GateResult::Fail, Some(GateReason::Exit), Some(SelectedVerdict::Fail));
        for goes_on in [
            passed(),
            selected(GateResult::NoAnswer, None, Some(SelectedVerdict::Partial)),
            selected(GateResult::NoAnswer, None, Some(SelectedVerdict::Unavailable)),
            selected(GateResult::Error, Some(GateReason::Spawn), None),
            selected(GateResult::Error, Some(GateReason::Report), None),
        ] {
            assert_eq!(ok(vec![goes_on, full(1)]), None);
        }
        assert_eq!(check(Evidence::Selected, Verdict::Ok, vec![full(0)]).as_deref(), Some("an ok gate record with evidence selected"));
        assert_eq!(ok(vec![passed()]).as_deref(), Some("an ok gate record whose last entry is selected"));
        assert_eq!(ok(vec![full(0), passed()]).as_deref(), Some("an ok gate record whose last entry is selected"));
        for stops in [
            failed(),
            selected(GateResult::Fail, Some(GateReason::WorktreeChanged), None),
            selected(GateResult::Error, Some(GateReason::WorktreeChanged), None),
        ] {
            assert_eq!(ok(vec![stops, full(1)]).as_deref(), Some("an ok gate record whose entry tests 0 did not pass"));
        }
        let broken = GateEntry { result: GateResult::Error, reason: Some(GateReason::Spawn), ..full(1) };
        assert_eq!(ok(vec![passed(), broken, full(2)]).as_deref(), Some("an ok gate record whose entry tests 1 did not pass"));
        // Whatever the verdict: an entry says what fits its evidence and its report.
        let rejected = |g| check(Evidence::Full, Verdict::Rejected, vec![g]);
        assert_eq!(rejected(failed()), None);
        for only in [
            GateEntry { selected: failed().selected, ..gate() },
            GateEntry { result: GateResult::NoAnswer, ..gate() },
            GateEntry { result: GateResult::Error, reason: Some(GateReason::Report), ..gate() },
        ] {
            assert!(rejected(only).unwrap().contains("is full and has what only a selected one has"));
        }
        assert!(rejected(GateEntry { selected: None, ..passed() }).unwrap().contains("does not say what it reported"));
        let hidden = selected(GateResult::Pass, None, Some(SelectedVerdict::Fail));
        assert!(ok(vec![hidden, full(1)]).unwrap().contains("another result than its report"));
    }

    fn record_at(attempt: u32, snapshot: &Snapshot, verdict: Verdict, entry: GateEntry) -> VerifyRecorded {
        VerifyRecorded { block: "verify".into(), attempt, snapshot: snapshot.clone(), contract: None, evidence: Evidence::Full, verdict, gates: vec![entry] }
    }

    /// The pass rule: every gate entry passed at exactly the head snapshot.
    #[test]
    fn a_pass_needs_the_gate_record_at_the_head_snapshot() {
        let mut m = to_review();
        assert_eq!(m.fold.verify_level(), VerifyLevel::Full);
        let build = m.fold.build.clone().unwrap();
        let head = m.fold.head.clone();
        assert_eq!(record_problem(&build, head.as_ref(), &record_at(1, &at("c1"), Verdict::Ok, gate())), None);
        let e = record_problem(&build, head.as_ref(), &record_at(1, &at("c0"), Verdict::Ok, gate())).unwrap();
        assert_eq!(e, r#"an ok gate record for {"main": "c0"} where head is {"main": "c1"}"#);
        // A rejection may name another snapshot; an entry of another repository is refused
        // on any verdict.
        assert_eq!(record_problem(&build, head.as_ref(), &record_at(1, &at("c0"), Verdict::Rejected, gate())), None);
        for verdict in [Verdict::Ok, Verdict::Rejected] {
            let entry = GateEntry { repo: "lib".into(), ..gate() };
            let e = record_problem(&build, head.as_ref(), &record_at(1, &at("c1"), verdict, entry)).unwrap();
            assert_eq!(e, "gate entry tests 0 names unknown repository lib");
        }
        // The head moves on: the old pass no longer counts.
        m.fold.head = Some(at("c2"));
        assert_eq!(m.fold.verify_level(), VerifyLevel::None);
    }

    impl Mem {
        /// Opens review for the reviewers `a` and `b`, each with its session.
        fn open_reviewers(&mut self) -> u32 {
            self.open_named(&["a", "b"]).unwrap();
            for r in ["a", "b"] {
                self.session(Some(r)).unwrap();
            }
            self.fold.attempts["review"]
        }

        fn open_named(&mut self, reviewers: &[&str]) -> Result<(), String> {
            let Ruled::Call(c) = testutil::ruled(&self.fold, "review", "review", json!({}), reviewers) else { panic!("no review") };
            let opened = crate::reducer::open_call(&self.fold, &c, "t").map_err(|r| r.0)?;
            self.apply(EventData::StepOpened(opened))
        }

        fn recorded(&self, reviewer: &str, verdict: Verdict) -> ReviewRecorded {
            let severity = if verdict == Verdict::Rejected { Severity::Blocking } else { Severity::Minor };
            ReviewRecorded {
                block: "review".into(),
                attempt: self.fold.attempts["review"],
                reviewer: reviewer.into(),
                snapshot: at("c1"),
                verdict,
                summary: "s".into(),
                findings: vec![Finding { severity, text: "t".into(), location: None, reviewer: None }],
                result: format!("{reviewer}/r"),
                result_sha256: crate::sha256::hex(reviewer.as_bytes()),
            }
        }

        fn record_review(&mut self, reviewer: &str, verdict: Verdict) -> Result<(), String> {
            self.apply(EventData::ReviewRecorded(self.recorded(reviewer, verdict)))
        }

        /// The joined result of the driver, through the closing guard and the fold.
        fn join(&mut self, verdict: Verdict) -> Result<(), String> {
            let (result, _) = crate::reviewers::joined_result(self.fold.open.as_ref().unwrap(), verdict);
            let guarded = crate::reducer::close_result(&self.fold, None, result.clone()).map_err(|r| r.0);
            let folded = self.apply(EventData::StepResult(result));
            assert_eq!(guarded.is_ok(), folded.is_ok(), "{guarded:?} {folded:?}");
            folded
        }
    }

    #[test]
    fn the_sessions_of_reviewers_count_once_and_each_reviews_once() {
        let mut m = to_review();
        let sessions = m.fold.sessions;
        for bad in [&["a"][..], &["a", "a"]] {
            assert!(m.clone().open_named(bad).unwrap_err().contains("reviewers it cannot have"));
        }
        m.open_named(&["a", "b"]).unwrap();
        assert!(m.record_review("a", Verdict::Ok).unwrap_err().contains("has no session"));
        m.session(Some("a")).unwrap();
        assert!(m.fold.open.as_ref().unwrap().misses_session(), "b has not started");
        for bad in [Some("a"), Some("c"), None] {
            assert!(m.session(bad).unwrap_err().contains("takes none"), "{bad:?}");
        }
        m.session(Some("b")).unwrap();
        assert!(!m.fold.open.as_ref().unwrap().misses_session());
        assert_eq!(m.fold.sessions, sessions + 1);

        assert!(m.record_review("c", Verdict::Ok).unwrap_err().contains("has no reviewer c"));
        let mut other = m.recorded("a", Verdict::Ok);
        other.snapshot = at("c2");
        assert!(m.apply(EventData::ReviewRecorded(other)).unwrap_err().contains("not the head"));
        let mut unfit = m.recorded("a", Verdict::Rejected);
        unfit.verdict = Verdict::Ok;
        assert!(m.apply(EventData::ReviewRecorded(unfit)).unwrap_err().contains("exactly when a finding is blocking"));
        assert!(m.record_review("a", Verdict::Blocked).unwrap_err().contains("not allowed"));
        m.record_review("a", Verdict::Ok).unwrap();
        assert!(m.fold.open.is_some(), "the step stays open");
        assert!(m.record_review("a", Verdict::Ok).unwrap_err().contains("already gave its result"));
        let review = m.recorded("b", Verdict::Ok);
        assert_eq!(crate::reducer::review_recorded(&m.fold, "other", review.clone()).unwrap_err().0, "token mismatch");
        assert_eq!(crate::reducer::review_recorded(&m.fold, "t", review).unwrap().len(), 1);
    }

    #[test]
    fn a_step_with_reviewers_closes_only_as_its_reviews_say() {
        use Verdict::{Failed, Ok as Pass, Rejected};
        let reviewed = |reviews: &[(&str, Verdict)]| {
            let mut m = to_review();
            m.open_reviewers();
            reviews.iter().for_each(|(r, v)| m.record_review(r, *v).unwrap());
            m
        };
        for (reviews, verdict, want) in [
            (&[("a", Pass), ("b", Pass)][..], Pass, None),
            (&[("a", Pass)], Pass, Some("without an ok review of b")),
            (&[("b", Pass)], Pass, Some("without an ok review of a")),
            (&[("a", Pass), ("b", Failed)], Pass, Some("without an ok review of b")),
            (&[("a", Pass), ("b", Failed)], Failed, None),
            (&[("a", Rejected), ("b", Failed)], Failed, Some("a reviewer rejected")),
            (&[("a", Rejected), ("b", Failed)], Rejected, None),
            (&[("b", Rejected)], Rejected, None),
        ] {
            let got = reviewed(reviews).join(verdict);
            match want {
                None => assert_eq!(got, Ok(()), "{reviews:?} {verdict}"),
                Some(w) => assert!(got.clone().unwrap_err().contains(w), "{reviews:?} {verdict}: {got:?}"),
            }
        }
        // Only the driver closes it.
        let mut m = reviewed(&[("a", Pass), ("b", Pass)]);
        let a = m.fold.attempts["review"];
        assert!(m.result("review", a, Pass, review(&[])).unwrap_err().contains("only the driver closes it"));
        // It names the reviewers' files as they were recorded.
        let m = reviewed(&[("a", Pass), ("b", Pass)]);
        let (mut other, _) = crate::reviewers::joined_result(m.fold.open.as_ref().unwrap(), Pass);
        other.files[0].sha256 = crate::sha256::hex(b"changed");
        assert!(crate::reducer::close_result(&m.fold, None, other).unwrap_err().0.contains("does not name a/r as it was recorded"));
        // The joined findings of a rejection are the repair's, and the counts are sums.
        let mut m = reviewed(&[("a", Rejected), ("b", Pass)]);
        m.join(Rejected).unwrap();
        assert_eq!(m.fold.findings(), Some((1, 1)));
        m.open_repair("review");
        assert_eq!(m.fold.open.as_ref().unwrap().repair_of, Some(StepRef { block: "review".into(), attempt: 1 }));
    }

    #[test]
    fn a_build_keeps_the_arguments_it_was_created_with() {
        let args: BTreeMap<String, String> = [("files".to_string(), "a b".to_string())].into();
        let mut f = Fold::default();
        testutil::apply(&mut f, EventData::BuildCreated(BuildCreated { args: args.clone(), ..testutil::created("b") })).unwrap();
        assert_eq!(f.build.unwrap().args, args);
    }

    /// The log of a finished build of an older lanefactory, whose `build.created` names no script:
    /// the rules of every log fold it, cut at any line.
    #[test]
    fn a_log_of_an_older_build_folds_at_every_prefix() {
        let events = testutil::older_events();
        for k in 0..=events.len() {
            let f = Fold::of(&events[..k]).unwrap_or_else(|(i, why)| panic!("{k} lines: event {i}: {why}"));
            assert_eq!(f.last_seq, k as u64);
            assert!(f.build.is_none_or(|b| b.script.is_none()));
        }
        let f = Fold::of(&events).unwrap();
        assert_eq!((f.outcome, f.merge_status()), (Some(Outcome::Pass), MergeStatus::Merged));
        assert!(f.open.is_none() && !f.merge_open());
    }
}
