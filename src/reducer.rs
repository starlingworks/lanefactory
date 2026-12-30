//! The reducer's operations: guards that, given the fold, decide which events an operation
//! appends (contract section 3). Each is meant to run inside [`crate::log::append`], so
//! the guard and the write are one critical section.

use crate::chooser::{Call, CallArgs, Ending, Limit, Next as Chosen, SCRIPT};
use crate::event::{
    AdmittedEnding, Back, BuildCreated, CallKept, Corrected, DriverReleased, DriverStarted, Event, EventData, HeadSet, InterruptReason, LOG_VERSION, LimitHit,
    LimitKind, MergeEnded, MergeMoved, MergePrepared, MergeStarted, MergeTested, Outcome, OutcomeBy, OutcomeSet, RefsSaved, ReleaseReason, ReopenReason,
    Reopened, ResultDetail, ReviewRecorded, ScriptStarted, ScriptStopped, ScriptVersion, SessionStarted, Snapshot, StepInterrupted, StepOpened, StepRef,
    StepResult, Usage, UsageStop, VerifyLevel, VerifyRecorded,
};
use crate::fold::{
    Fold, OpenStep, call_kept_problem, corrected_problem, could_not_run_problem, evidence_problem, head_set_problem, interrupted_problem, merge_ended_problem,
    merge_moved_problem, merge_prepared_problem, merge_started_problem, merge_tested_problem, opened_problem, record_problem, refs_saved_problem,
    reopen_problem, repos_problem, reset_problem, result_problem, review_problem, script_event_problem, verdict_allowed,
};
use crate::history::{continues_at, first_step, outline};
use crate::layout::step_dir;
use crate::log::Refusal;
use crate::replay::args_sha256;
use crate::rules::{self, Ruled};
use crate::util::ProcessFacts;
use crate::work::Work;
use serde_json::{Map, Value};

fn refuse<T>(m: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(m.into()))
}

fn require_build(fold: &Fold) -> Result<&BuildCreated, Refusal> {
    fold.build.as_ref().ok_or_else(|| Refusal("the build has no build.created".into()))
}

/// `build.created`: only on an empty log, and with the script that drives the build. One without
/// is read, as an older lanefactory wrote it, but not made any more.
pub fn create(fold: &Fold, data: BuildCreated) -> Result<Vec<EventData>, Refusal> {
    if fold.build.is_some() {
        return refuse("the build already exists");
    }
    if data.script.is_none() {
        return refuse("a build needs a lane script");
    }
    if let Some(m) = repos_problem(&data) {
        return refuse(m);
    }
    Ok(vec![EventData::BuildCreated(data)])
}

/// The lanefactory `tool` when it is not the one of `build.created`: what an event says of it.
fn other_tool(b: &BuildCreated, tool: &str) -> Option<String> {
    (b.tool != tool).then(|| tool.to_string())
}

/// `driver.started` for this process, which runs the lanefactory `tool`: named only when it is
/// not the one of `build.created`.
pub fn driver_started(fold: &Fold, me: &ProcessFacts, command: Vec<String>, tool: &str) -> Result<Vec<EventData>, Refusal> {
    let b = require_build(fold)?;
    Ok(vec![EventData::DriverStarted(DriverStarted { pid: me.pid, started: me.started.clone(), host: me.host.clone(), command, tool: other_tool(b, tool) })])
}

/// `driver.released`.
pub fn driver_released(fold: &Fold, pid: u32, reason: ReleaseReason) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    Ok(vec![EventData::DriverReleased(DriverReleased { pid, reason })])
}

/// The build takes a new step: no step is open and no outcome is set.
fn require_idle(fold: &Fold) -> Result<(), Refusal> {
    require_build(fold)?;
    if let Some(o) = &fold.open {
        return refuse(format!("step {} attempt {} is open", o.block, o.attempt));
    }
    if fold.outcome.is_some() {
        return refuse("an outcome is set");
    }
    if fold.record_closed {
        return refuse("the record step has closed");
    }
    Ok(())
}

/// The `step.opened` of `call`, with the numbers that follow the log.
fn opened(fold: &Fold, call: &Call, args: CallArgs, token: &str, ending: Option<AdmittedEnding>) -> Result<StepOpened, Refusal> {
    let numbers = fold.numbers(&call.label, call.op);
    let step = StepOpened {
        n: numbers.n,
        block: call.label.clone(),
        kind: call.kind,
        op: call.op,
        attempt: numbers.attempt,
        use_n: numbers.use_n,
        try_n: numbers.try_n,
        args_sha256: args_sha256(&call.args),
        token: token.to_string(),
        dir: step_dir(numbers.n, &call.label, numbers.attempt),
        runs_as: call.runs_as,
        repair_of: args.repair_of.map(|r| r.step()),
        reviewers: args.reviewers,
        ending,
        line: call.line.clone(),
    };
    match opened_problem(fold, &step) {
        Some(m) => refuse(m),
        None => Ok(step),
    }
}

/// Admits a call: no step is open, no outcome is set, no ending is admitted and the engine's
/// rules let it through ([`rules::settle`]). The label and op of the unfinished call open its
/// next try, any other a new call ([`Fold::numbers`]).
pub fn open_call(fold: &Fold, call: &Call, token: &str) -> Result<StepOpened, Refusal> {
    require_idle(fold)?;
    if let Some(e) = &fold.ending {
        return refuse(format!("the build ends {}; it makes no further call", e.outcome));
    }
    if call.op == Work::Record {
        return refuse("a record step opens with an ending");
    }
    match rules::settle(fold, Chosen::Call(call.clone())) {
        Ruled::Call(_) => {}
        Ruled::End(e) => return refuse(format!("the build ends {}; it makes no further call", e.outcome)),
        Ruled::Halt(why) | Ruled::Refuse(why) => return refuse(why),
        Ruled::FinalCheck => return refuse("internal error: a call settled as the final check"),
    }
    let args = CallArgs::of(&call.args).map_err(Refusal)?;
    opened(fold, call, args, token, None)
}

/// Opens the engine's own check of the final commit ([`rules::final_check`]): only without a
/// passed check of it, with no ending admitted and no limit standing.
pub fn open_final_check(fold: &Fold, token: &str) -> Result<StepOpened, Refusal> {
    require_idle(fold)?;
    if fold.ending.is_some() {
        return refuse("an ending is admitted; it needs no further check");
    }
    if let Some(l) = &fold.limit {
        return refuse(format!("a limit stands ({}); the build ends with it", l.limit_kind));
    }
    if fold.verify_level() == VerifyLevel::Full {
        return refuse("a check of the final commit has passed");
    }
    let call = rules::final_check();
    let args = CallArgs::of(&call.args).map_err(Refusal)?;
    opened(fold, &call, args, token, None)
}

/// The call that records an ending. The engine has no arguments for it; `args` are the request
/// of the script that ended its build, empty in every other.
pub fn record_call(label: &str, args: &Map<String, Value>) -> Call {
    Call { args: args.clone(), ..Call::new(label, Work::Record, &CallArgs::default()) }
}

/// The record step's call of `ending`.
pub fn ending_call(ending: &Ending) -> Call {
    match &ending.asked {
        Some(a) => Call { line: a.line.clone(), ..record_call(&ending.label, &a.args) },
        None => record_call(&ending.label, &Map::new()),
    }
}

/// Admits an ending: opens the record step with it, so the log has it before anything is
/// written about it. A `limit` whose `limit.hit` does not stand yet gets it before the step,
/// in the same append; that of `no-result` also after the `time` one of its last timeout.
/// Refused like a call, when the engine's rules make something else of it
/// ([`rules::settle`]), and once an ending is admitted ([`reopen_record`] opens its record
/// step again).
pub fn admit_ending(fold: &Fold, ending: &Ending, token: &str) -> Result<Vec<EventData>, Refusal> {
    require_idle(fold)?;
    if let Some(e) = &fold.ending {
        return refuse(format!("the ending {} is already admitted", e.outcome));
    }
    match rules::settle(fold, Chosen::End(ending.clone())) {
        Ruled::End(e) if e == *ending => {}
        Ruled::End(e) => {
            let why = e.limit.map_or_else(|| "its last check did not pass".to_string(), |l| format!("limit {}", l.kind));
            return refuse(format!("the build ends {}, not {}: {why}", e.outcome, ending.outcome));
        }
        Ruled::FinalCheck => return refuse("the build does not pass: no check of the final commit passed"),
        Ruled::Halt(why) | Ruled::Refuse(why) => return refuse(why),
        Ruled::Call(_) => return refuse("internal error: an ending settled as a call"),
    }
    let mut out = vec![];
    let mut fold = fold.clone();
    let stands = |l: &&Limit| match &fold.limit {
        None => false,
        Some(hit) => !(l.kind == LimitKind::NoResult && hit.limit_kind == LimitKind::Time),
    };
    if let Some(l) = ending.limit.as_ref().filter(|l| !stands(l)) {
        let hit = LimitHit::new(l.kind, &l.block, ending.origin.attempt, l.value);
        fold.limit = Some(hit.clone());
        out.push(EventData::LimitHit(hit));
    }
    let asked = |key: &str| ending.asked.as_ref()?.args.get(SCRIPT)?.get(key);
    let admitted = AdmittedEnding {
        outcome: ending.outcome,
        origin: ending.origin.clone(),
        limit_kind: ending.limit.as_ref().map(|l| l.kind),
        question: ending.question.clone(),
        review_policy: ending.review_policy,
        merge: asked("merge") != Some(&Value::Bool(false)),
        report: asked("report").cloned(),
        summary: asked("summary").and_then(Value::as_str).filter(|_| ending.outcome == Outcome::Done).map(str::to_string),
    };
    out.push(EventData::StepOpened(opened(&fold, &ending_call(ending), CallArgs::default(), token, Some(admitted))?));
    Ok(out)
}

/// Opens the record step of the admitted ending again, after a try that did not close it, with
/// the arguments it had.
pub fn reopen_record(fold: &Fold, args: &Map<String, Value>, token: &str) -> Result<StepOpened, Refusal> {
    require_idle(fold)?;
    let (Some(ending), Some(label)) = (&fold.ending, fold.record_label()) else { return refuse("no ending is admitted") };
    let before = fold.steps.iter().rev().find(|s| s.op == Work::Record);
    let call = Call { line: before.and_then(|s| s.line.clone()), ..record_call(label, args) };
    if before.is_some_and(|s| s.args_sha256 != args_sha256(&call.args)) {
        return refuse("the record step opens again with the arguments it had");
    }
    opened(fold, &call, CallArgs::default(), token, Some(ending.clone()))
}

fn require_open<'a>(fold: &'a Fold, block: &str, attempt: u32) -> Result<&'a OpenStep, Refusal> {
    if fold.outcome.is_some() {
        return refuse("an outcome is set");
    }
    match &fold.open {
        Some(o) if o.block == block && o.attempt == attempt => Ok(o),
        _ => refuse(format!("step {block} attempt {attempt} is not open")),
    }
}

/// `session.started`, appended at spawn.
pub fn session_started(fold: &Fold, data: SessionStarted) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &data.block, data.attempt)?;
    if !o.takes_session(data.reviewer.as_deref()) {
        return refuse(format!("step {} takes no further session", data.block));
    }
    Ok(vec![EventData::SessionStarted(data)])
}

/// `review.recorded`: one reviewer's accepted result in a step opened with reviewers, whose
/// token must match. The step stays open.
pub fn review_recorded(fold: &Fold, token: &str, data: ReviewRecorded) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &data.block, data.attempt)?;
    if token != o.token {
        return refuse("token mismatch");
    }
    if let Some(m) = review_problem(o, fold.head.as_ref(), &data) {
        return refuse(m);
    }
    Ok(vec![EventData::ReviewRecorded(data)])
}

/// `usage`, one per message id: nothing if the log already holds a `usage` with the same
/// `(session_id, message_id)` (a repeat is skipped silently). Not checked against the open
/// step (the stream may be parsed after the step closed).
pub fn usage(fold: &Fold, data: Usage) -> Result<Vec<EventData>, Refusal> {
    usages(fold, vec![data])
}

/// [`usage`] for several messages in one append; a repeat within `data` is skipped too.
pub fn usages(fold: &Fold, data: Vec<Usage>) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    let mut seen = std::collections::BTreeSet::new();
    Ok(data
        .into_iter()
        .filter(|u| {
            let key = (u.session_id.clone(), u.message_id.clone());
            !fold.usage_seen.contains(&key) && seen.insert(key)
        })
        .map(EventData::Usage)
        .collect())
}

/// Closes the open step with `step.result`. With `token`, the step's token must match
/// (the MCP server's path); the driver passes `None`. Refuses what the fold would reject
/// (`reason` on a verdict other than `failed`, artifacts that do not fit the
/// step's op, a `blocked` change without `question`), so the step stays open. The commit checks of
/// section 7 against the repository belong to the caller.
pub fn close_result(fold: &Fold, token: Option<&str>, result: StepResult) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &result.block, result.attempt)?;
    if token.is_some_and(|t| t != o.token) {
        return refuse("token mismatch");
    }
    if o.kind != result.kind || result.detail.work() != o.op {
        return refuse(format!("step {} is not a {} step", result.block, result.detail.work().as_str()));
    }
    if o.op == Work::Check {
        return refuse("a check step closes with close_check");
    }
    if !verdict_allowed(o.op, result.verdict) {
        return refuse(format!("verdict {} is not allowed here", result.verdict));
    }
    if let Some(m) = result_problem(require_build(fold)?, o, &result).or_else(|| reset_problem(fold, &result)) {
        return refuse(m);
    }
    Ok(vec![EventData::StepResult(result)])
}

/// `head.set` of the open reset step `step` to `to`: `refs` keep the head it leaves.
pub fn set_head(fold: &Fold, step: &StepRef, to: &Snapshot, refs: Vec<String>) -> Result<Vec<EventData>, Refusal> {
    let data = HeadSet { block: step.block.clone(), attempt: step.attempt, to: to.clone(), was: head(fold)?, refs };
    head_set_problem(fold, &data).map_or_else(|| Ok(vec![EventData::HeadSet(data)]), refuse)
}

/// Closes the open check step: `verify.recorded` then its `step.result`, in one append.
/// Both name the same snapshot; an `ok` record needs snapshot = the fold's head and gate
/// entries that all passed.
pub fn close_check(fold: &Fold, record: VerifyRecorded, result: StepResult) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &result.block, result.attempt)?;
    if o.op != Work::Check || result.kind != o.kind || result.detail.work() != o.op {
        return refuse(format!("step {} is not a check step", result.block));
    }
    let same_snapshot = result.artifact_snapshot("gate-record") == Some(&record.snapshot);
    if record.block != result.block || record.attempt != result.attempt || record.verdict != result.verdict || !same_snapshot {
        return refuse("the gate record and the step result disagree");
    }
    let build = require_build(fold)?;
    if let Some(m) = record_problem(build, fold.head.as_ref(), &record).or_else(|| result_problem(build, o, &result)) {
        return refuse(m);
    }
    Ok(vec![EventData::VerifyRecorded(record), EventData::StepResult(result)])
}

/// Closes the open check step without a gate record of its own: `result` names as evidence the
/// step whose record passed the commit before. The commit must be the head.
pub fn close_repeated_check(fold: &Fold, result: StepResult) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &result.block, result.attempt)?;
    let ResultDetail::Check(detail) = &result.detail else { return refuse(format!("step {} is not a check step", result.block)) };
    let Some(evidence) = &detail.evidence else { return refuse("a check without a run needs its evidence") };
    if o.op != Work::Check || result.kind != o.kind {
        return refuse(format!("step {} is not a check step", result.block));
    }
    if fold.head.as_ref() != Some(&evidence.snapshot) {
        return refuse("the evidence is of another commit than the head");
    }
    if let Some(m) = evidence_problem(fold, o, &result, evidence).or_else(|| result_problem(require_build(fold).ok()?, o, &result)) {
        return refuse(m);
    }
    Ok(vec![EventData::StepResult(result)])
}

/// `script.started`.
pub fn script_started(fold: &Fold, data: ScriptStarted) -> Result<Vec<EventData>, Refusal> {
    script_event_problem(fold).map_or_else(|| Ok(vec![EventData::ScriptStarted(data)]), refuse)
}

/// `script.stopped`.
pub fn script_stopped(fold: &Fold, data: ScriptStopped) -> Result<Vec<EventData>, Refusal> {
    script_event_problem(fold).map_or_else(|| Ok(vec![EventData::ScriptStopped(data)]), refuse)
}

/// The step timeout in minutes when the profile does not set `step_timeout_m`.
pub const DEFAULT_STEP_TIMEOUT_M: u64 = 90;

/// The step timeout in minutes: the profile's `step_timeout_m`, else
/// [`DEFAULT_STEP_TIMEOUT_M`].
pub fn step_timeout_m(profile: Option<u64>) -> u64 {
    profile.unwrap_or(DEFAULT_STEP_TIMEOUT_M)
}

/// Closes the open step without a result. `timeout` is followed in the same append by
/// `limit.hit` `time` with `step_timeout_m` as its value; it is refused on a step that does
/// not run as a session (the step timeout applies to sessions only). `spawn-failed` is
/// refused on a step that does not run as a session, on one whose every session has a
/// `session.started` and with an exit code or signal (no process ran). `usage-limit` is
/// followed in the same append by `limit.hit` `usage` (value 0) and refused like `timeout`;
/// [`usage_limited`] adds the details.
pub fn interrupt(
    fold: &Fold,
    step: &StepRef,
    reason: InterruptReason,
    exit: Option<i32>,
    signal: Option<i32>,
    step_timeout_m: u64,
) -> Result<Vec<EventData>, Refusal> {
    let o = require_open(fold, &step.block, step.attempt)?;
    let closes = StepInterrupted { block: step.block.clone(), attempt: step.attempt, reason, exit, signal };
    if let Some(m) = interrupted_problem(o, &closes) {
        return refuse(m);
    }
    if reason == InterruptReason::CouldNotRun
        && let Some(m) = could_not_run_problem(o)
    {
        return refuse(m);
    }
    if reason == InterruptReason::SpawnFailed {
        if !o.misses_session() {
            return refuse(format!("step {} does not run as a session or already has one", step.block));
        }
        if exit.is_some() || signal.is_some() {
            return refuse("spawn-failed carries no exit code or signal");
        }
    }
    let mut out = vec![EventData::StepInterrupted(closes)];
    if reason == InterruptReason::Timeout {
        out.push(EventData::LimitHit(LimitHit::new(LimitKind::Time, &step.block, Some(step.attempt), step_timeout_m)));
    }
    if reason == InterruptReason::UsageLimit {
        out.push(EventData::LimitHit(LimitHit::new(LimitKind::Usage, &step.block, Some(step.attempt), 0)));
    }
    Ok(out)
}

/// [`interrupt`] with `usage-limit`, its `limit.hit` with the details of `stop`.
pub fn usage_limited(fold: &Fold, step: &StepRef, exit: Option<i32>, signal: Option<i32>, stop: UsageStop) -> Result<Vec<EventData>, Refusal> {
    let mut out = interrupt(fold, step, InterruptReason::UsageLimit, exit, signal, 0)?;
    if let Some(EventData::LimitHit(l)) = out.last_mut() {
        (l.runtime, l.message, l.resets) = (stop.runtime, stop.message, stop.resets);
    }
    Ok(out)
}

/// The head snapshot an `outcome.set` records.
fn head(fold: &Fold) -> Result<Snapshot, Refusal> {
    fold.head.clone().ok_or_else(|| Refusal("the build has no head".into()))
}

fn outcome_from_ending(fold: &Fold, by: OutcomeBy) -> Result<OutcomeSet, Refusal> {
    let p = fold.ending.as_ref().ok_or_else(|| Refusal("no ending is admitted".into()))?;
    Ok(OutcomeSet {
        outcome: p.outcome,
        verify: fold.verify_level(),
        review: fold.review_status(),
        origin: Some(p.origin.clone()),
        limit_kind: p.limit_kind,
        question: p.question.clone(),
        snapshot: head(fold)?,
        by,
        after: None,
    })
}

/// The ending: once the record step has closed and no outcome is set, `outcome.set` of
/// the admitted ending, in its own append.
pub fn set_outcome(fold: &Fold) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if fold.outcome.is_some() {
        return refuse("an outcome is set");
    }
    if !fold.record_closed {
        return refuse("the record step has not closed");
    }
    Ok(vec![EventData::OutcomeSet(outcome_from_ending(fold, OutcomeBy::Driver)?)])
}

/// `cancel-build`'s append (the caller holds `driver.lock` and has stopped a live
/// session): nothing if the build is already cancelled; otherwise `step.interrupted`
/// `cancelled` if a step is open, `outcome.set` of the admitted ending if the record step
/// closed and no outcome is set, then `outcome.set` `cancelled` with `after`, the
/// outcome set or admitted before, if any.
pub fn cancel(fold: &Fold) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if fold.outcome == Some(Outcome::Cancelled) {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    if let Some(o) = &fold.open {
        out.push(EventData::StepInterrupted(StepInterrupted {
            block: o.block.clone(),
            attempt: o.attempt,
            reason: InterruptReason::Cancelled,
            exit: None,
            signal: None,
        }));
    }
    let mut after = fold.outcome;
    if fold.record_closed && fold.outcome.is_none() {
        let set = outcome_from_ending(fold, OutcomeBy::CancelBuild)?;
        after = Some(set.outcome);
        out.push(EventData::OutcomeSet(set));
    }
    if after.is_none() {
        after = fold.ending.as_ref().map(|e| e.outcome);
    }
    out.push(EventData::OutcomeSet(OutcomeSet {
        outcome: Outcome::Cancelled,
        verify: fold.verify_level(),
        review: fold.review_status(),
        origin: None,
        limit_kind: None,
        question: None,
        snapshot: head(fold)?,
        by: OutcomeBy::CancelBuild,
        after,
    }));
    Ok(out)
}

/// `resume-build`'s append (the caller holds `driver.lock` and has stopped
/// the newest recorded session). With `answer`: the build's outcome must be `blocked`,
/// and `reopened` `answer` names the block that asked. Without: a build that ended `limit`
/// `time` or `usage` gets `reopened` `retry` with `after` `limit` naming the block that ran
/// out of time or usage; otherwise no outcome may be set; a step left open by
/// a driver that is gone is closed `step.interrupted` `driver-lost`, then `reopened` `retry` names that step's block, the record step of an admitted ending, or `at`:
/// where the chooser continues ([`needs_chooser`]). Every refusal names the command that
/// fits the build's state.
/// `max_sessions` is a new session limit. A build that ended `limit` `sessions` continues only
/// with one above the sessions it used.
/// What a `corrected` was given and no `reopened` took, since the driver died between the two,
/// stands in for an option that is not given.
pub fn reopen(fold: &Fold, answer: Option<&str>, at: Option<&str>, max_sessions: Option<u32>) -> Result<Vec<EventData>, Refusal> {
    let b = require_build(fold)?;
    let id = &b.id;
    let answer_cmd = format!("lanefactory resume-build {id} --answer \"…\"");
    let retry_cmd = format!("lanefactory resume-build {id}");
    let answer = answer.or(fold.given_answer.as_deref());
    let max_sessions = max_sessions.or(fold.given_max_sessions);
    let mut out = Vec::new();
    let reopened = match (fold.outcome, answer) {
        (Some(Outcome::Blocked), Some(text)) => {
            let set = fold.outcome_set.as_ref().ok_or_else(|| Refusal("internal error: blocked without outcome.set".into()))?;
            let block = set.origin.as_ref().map(|o| o.block.clone()).unwrap_or_default();
            Reopened { reason: ReopenReason::Answer, block, answer: Some(text.to_string()), after: Some(Outcome::Blocked), max_sessions }
        }
        (Some(Outcome::Blocked), None) => {
            let q = fold.outcome_set.as_ref().and_then(|s| s.question.as_deref()).unwrap_or("");
            let q: Vec<&str> = q.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect();
            return refuse(format!("build {id} is blocked and waits for an answer ({}); run {answer_cmd}", q.join(" ")));
        }
        // A build that ran out of time or usage continues at the block that did.
        (Some(Outcome::Limit), None) if fold.resumable_limit() => {
            let set = fold.outcome_set.as_ref().ok_or_else(|| Refusal("internal error: limit without outcome.set".into()))?;
            let block = set.origin.as_ref().map(|o| o.block.clone()).unwrap_or_default();
            Reopened { reason: ReopenReason::Retry, block, answer: None, after: Some(Outcome::Limit), max_sessions }
        }
        (Some(Outcome::Limit), None) if fold.session_limited() => {
            let used = fold.sessions;
            if max_sessions.is_none_or(|n| n <= used) {
                return refuse(format!("build {id} ended limit (sessions) after {used} sessions; run {retry_cmd} --max-sessions N with N above {used}"));
            }
            let block = fold.outcome_set.as_ref().and_then(|s| s.origin.as_ref()).map(|o| o.block.clone()).unwrap_or_default();
            Reopened { reason: ReopenReason::Retry, block, answer: None, after: Some(Outcome::Limit), max_sessions }
        }
        (Some(Outcome::Limit), Some(_)) if fold.resumable_limit() => {
            let which = if fold.time_limited() { "time" } else { "usage" };
            return refuse(format!("build {id} stopped at the {which} limit and has no question to answer; run {retry_cmd}"));
        }
        (Some(o), _) => {
            let kind = fold.outcome_set.as_ref().and_then(|s| s.limit_kind).filter(|_| o == Outcome::Limit);
            match kind {
                Some(LimitKind::NoResult) => return refuse(only_from(fold, id)),
                Some(LimitKind::Sessions) => {
                    return refuse(format!("build {id} ended {o} (sessions): its sessions are used up and it cannot be continued"));
                }
                _ => {}
            }
            let ended = match kind {
                Some(k) => format!("{o} ({})", k.as_str()),
                None => o.to_string(),
            };
            let corrected = if o == Outcome::Fail && fold.setup_ok {
                format!("; go on with a corrected lane, {retry_cmd} --script FILE.py, or from an earlier call, {retry_cmd} --from CALL")
            } else {
                String::new()
            };
            return refuse(format!("build {id} ended {ended}; resume-build continues only a stopped, blocked or time-limited build{corrected}"));
        }
        (None, Some(_)) => {
            return refuse(format!("build {id} has no question to answer (no outcome is set); run {retry_cmd}"));
        }
        (None, None) => {
            if let Some(o) = &fold.open {
                out.push(EventData::StepInterrupted(StepInterrupted {
                    block: o.block.clone(),
                    attempt: o.attempt,
                    reason: InterruptReason::DriverLost,
                    exit: None,
                    signal: None,
                }));
            }
            let known = fold.open.as_ref().map(|o| o.block.as_str()).or(fold.record_label());
            let block = known.or(at).ok_or_else(|| Refusal("internal error: nowhere to continue".into()))?.to_string();
            Reopened { reason: ReopenReason::Retry, block, answer: None, after: None, max_sessions }
        }
    };
    // What the fold would reject is refused here (the fold after a `driver-lost` has
    // no step open).
    let mut after = fold.clone();
    after.open = None;
    if let Some(m) = reopen_problem(&after, &reopened) {
        return refuse(m);
    }
    out.push(EventData::Reopened(reopened));
    Ok(out)
}

/// Why nothing but `--from` continues a build that ended `limit` `no-result`.
fn only_from(fold: &Fold, id: &str) -> String {
    let call = outline(fold).unfinished.map_or_else(|| "CALL".to_string(), |c| c.id);
    format!(
        "build {id} ended limit (no-result): six sessions of {call} ended without a result; \
         run lanefactory resume-build {id} --from {call}, which starts that call anew"
    )
}

/// What `resume-build` is asked to correct.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Correction {
    /// `--script`: the version that comes into force.
    pub script: Option<ScriptVersion>,
    /// `--from`: the id of the first call to drop.
    pub from: Option<String>,
    pub keep_changed: bool,
    /// The refs that keep what the build leaves behind.
    pub refs: Vec<String>,
}

/// `resume-build` with a correction, in one append: a step left open by a driver that is gone is
/// closed `driver-lost`, then `corrected`, then the `reopened` that [`reopen`] gives the build
/// after it. A crash may cut the append between the two lines, so `corrected` has the answer and
/// the session limit as well, and a plain resume writes the missing `reopened` with them. Refused, with the command that fits, where a correction cannot go on; the guard is
/// pure, so that it is also the check before anything is written.
pub fn correct(fold: &Fold, c: &Correction, answer: Option<&str>, max_sessions: Option<u32>) -> Result<Vec<EventData>, Refusal> {
    let b = require_build(fold)?;
    let id = &b.id;
    let cmd = format!("lanefactory resume-build {id}");
    let ends = fold.outcome.or(fold.ending.as_ref().map(|e| e.outcome));
    match ends {
        Some(o @ (Outcome::Pass | Outcome::Done | Outcome::Cancelled)) => {
            let how = if fold.outcome.is_some() { format!("ended {o}") } else { format!("is about to end {o} ({cmd} finishes it)") };
            return refuse(format!("build {id} {how}; it cannot be corrected"));
        }
        Some(Outcome::Fail) if !fold.setup_ok => {
            return refuse(format!("build {id} failed in its setup, before any call; there is nothing to correct, start a new build"));
        }
        Some(Outcome::Fail) if c.script.is_none() && c.from.is_none() => {
            return refuse(format!("build {id} ended fail; --keep-changed goes on only with --script FILE.py or --from CALL"));
        }
        _ => {}
    }
    if c.from.is_none() && fold.limited_by(LimitKind::NoResult) {
        return refuse(only_from(fold, id));
    }
    // What an earlier correction was given goes on with this one, but an answer whose question
    // is dropped.
    let answer = answer.or(fold.given_answer.as_deref().filter(|_| c.from.is_none()));
    let max_sessions = max_sessions.or(fold.given_max_sessions);
    if fold.session_limited() && max_sessions.is_none_or(|n| n <= fold.sessions) {
        let used = fold.sessions;
        return refuse(format!("build {id} ended limit (sessions) after {used} sessions; add --max-sessions N with N above {used}"));
    }
    let mut after = fold.clone();
    let mut out = vec![];
    let mut add = |after: &mut Fold, data: EventData| -> Result<(), Refusal> {
        after.apply(&Event { v: LOG_VERSION, seq: after.last_seq + 1, ts: String::new(), data: data.clone() }).map_err(Refusal)?;
        out.push(data);
        Ok(())
    };
    if let Some(o) = &fold.open {
        let (block, attempt) = (o.block.clone(), o.attempt);
        let lost = StepInterrupted { block, attempt, reason: InterruptReason::DriverLost, exit: None, signal: None };
        add(&mut after, EventData::StepInterrupted(lost))?;
    }
    let was = head(&after)?;
    let mut at = None;
    let back = match &c.from {
        Some(call) => {
            let calls = outline(&after);
            let ids: Vec<&str> = calls.calls().filter(|c| c.op != Work::Setup).map(|c| c.id.as_str()).collect();
            let first = first_step(&after, call).filter(|_| ids.contains(&call.as_str()));
            let Some(s) = first else {
                let known = if ids.is_empty() { "it has made none yet".to_string() } else { format!("its calls are {}", ids.join(", ")) };
                return refuse(format!("build {id} has no call {call} to go back to; {known}"));
            };
            at = Some(s.block.clone());
            let head = s.before.clone().ok_or_else(|| Refusal("internal error: a step without a head".into()))?;
            Some(Back { call: Some(call.clone()), step: Some(s.n), head, was, refs: c.refs.clone() })
        }
        None if ends == Some(Outcome::Fail) => Some(Back { call: None, step: None, head: was.clone(), was, refs: c.refs.clone() }),
        None => None,
    };
    // An answer that no question waits for is refused by `reopen` below, which says what to run.
    let taken = answer.filter(|_| ends == Some(Outcome::Blocked) && back.is_none()).map(str::to_string);
    let corrected = Corrected { script: c.script.clone(), back, keep_changed: c.keep_changed, answer: taken, max_sessions };
    if let Some(m) = corrected_problem(&after, &corrected) {
        return refuse(m);
    }
    add(&mut after, EventData::Corrected(corrected))?;
    let at = at.unwrap_or_else(|| continues_at(&after));
    out.extend(reopen(&after, answer, Some(&at), max_sessions)?);
    Ok(out)
}

/// `call.kept`, one for each finished call that a `--keep-changed` in force let through.
pub fn calls_kept(fold: &Fold, kept: Vec<CallKept>) -> Result<Vec<EventData>, Refusal> {
    match kept.iter().find_map(|k| call_kept_problem(fold, k)) {
        Some(m) => refuse(m),
        None => Ok(kept.into_iter().map(EventData::CallKept).collect()),
    }
}

/// `refs.saved`, once the way back of a correction or of a reset is done: those of `refs` that no event names
/// yet; nothing without one.
pub fn refs_saved(fold: &Fold, refs: Vec<String>) -> Result<Vec<EventData>, Refusal> {
    let refs: Vec<String> = refs.into_iter().filter(|r| !fold.named_refs.contains(r)).collect();
    if refs.is_empty() {
        return Ok(vec![]);
    }
    let data = RefsSaved { step: fold.steps_opened, refs };
    refs_saved_problem(fold, &data).map_or_else(|| Ok(vec![EventData::RefsSaved(data)]), refuse)
}

/// Whether only the chooser knows where the build stands: no outcome, no admitted ending and
/// no open step says it.
pub fn needs_chooser(fold: &Fold) -> bool {
    fold.outcome.is_none() && fold.ending.is_none() && fold.open.is_none()
}

/// `merge.started` (M2.1 merge mechanics step 3): only in a build created with `merge`,
/// after the outcome `pass`, once, naming a repository of the build, its target and its
/// commit in `outcome.set.snapshot`.
pub fn merge_started(fold: &Fold, data: MergeStarted) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if let Some(m) = merge_started_problem(fold, &data) {
        return refuse(m);
    }
    Ok(vec![EventData::MergeStarted(data)])
}

/// A merge whose preconditions do not hold (step 2): `merge.started` and `merge.ended` not
/// merged in one append, with nothing touched in between.
pub fn merge_refused(fold: &Fold, data: MergeStarted) -> Result<Vec<EventData>, Refusal> {
    let repo = data.repo.clone();
    let mut out = merge_started(fold, data)?;
    out.push(EventData::MergeEnded(MergeEnded { repo, merged: false, rebased: false, commit: None, tool: None }));
    Ok(out)
}

/// `merge.tested`: the tests of the rebased commit, or the commit whose passed tree it has.
pub fn merge_tested(fold: &Fold, data: MergeTested) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if let Some(m) = merge_tested_problem(fold, &data) {
        return refuse(m);
    }
    Ok(vec![EventData::MergeTested(data)])
}

/// `merge.moved`: the target is not where the commit that just passed was rebased to.
pub fn merge_moved(fold: &Fold, data: MergeMoved) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if let Some(m) = merge_moved_problem(fold, &data) {
        return refuse(m);
    }
    Ok(vec![EventData::MergeMoved(data)])
}

/// `merge.prepared` (step 7): once, while the attempt is open, before publication, and in a
/// build created with `merge_tests` a rebased commit only after its tests passed.
pub fn merge_prepared(fold: &Fold, data: MergePrepared) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if let Some(m) = merge_prepared_problem(fold, &data) {
        return refuse(m);
    }
    Ok(vec![EventData::MergePrepared(data)])
}

/// `merge.ended` (steps 5, 9, 10 and 12): once, closing the open attempt.
pub fn merge_ended(fold: &Fold, data: MergeEnded) -> Result<Vec<EventData>, Refusal> {
    require_build(fold)?;
    if let Some(m) = merge_ended_problem(fold, &data) {
        return refuse(m);
    }
    Ok(vec![EventData::MergeEnded(data)])
}

/// `merge.ended` of an attempt that a dead driver left open (step 12), by the lanefactory `tool`:
/// there is no `driver.started` that could name it.
pub fn merge_reconciled(fold: &Fold, data: MergeEnded, tool: &str) -> Result<Vec<EventData>, Refusal> {
    let tool = other_tool(require_build(fold)?, tool);
    merge_ended(fold, MergeEnded { tool, ..data })
}

/// What the driver loop does next, from the fold alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// No `build.created` yet.
    Create,
    /// A step is open: wait for it or close it (`step.interrupted`).
    Resolve(StepRef),
    /// Ask the chooser.
    Choose,
    /// An ending is admitted and not recorded: open its record step again.
    Record,
    /// The record step closed and no outcome is set: append `outcome.set`.
    SetOutcome,
    /// An outcome is set.
    Done(Outcome),
}

/// The driver loop's decision (contract section 3, "Driver loop").
pub fn next(fold: &Fold) -> Next {
    if fold.build.is_none() {
        return Next::Create;
    }
    if let Some(o) = fold.outcome {
        return Next::Done(o);
    }
    if let Some(o) = &fold.open {
        return Next::Resolve(StepRef { block: o.block.clone(), attempt: o.attempt });
    }
    if fold.record_closed {
        return Next::SetOutcome;
    }
    if fold.ending.is_some() { Next::Record } else { Next::Choose }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Artifact, AuthorDetail, ChangeDetail, CheckDetail, CheckEvidence, Event, Evidence, Finding, GateEntry, GateReason, GateRef, GateResult, MAIN_REPO,
        RecordDetail, ResultBy, ResultDetail, ResultFile, ReviewDetail, RunDetail, Severity, Verdict,
    };
    use crate::fold::MergeStatus;
    use crate::history::History;
    use crate::testutil::{self, setup_ok};
    use crate::work::{BlockType, RunsAs};
    use serde_json::json;

    /// A script build in memory: a test names each request, the engine answers it
    /// ([`testutil::ruled`]) and the guards admit it.
    #[derive(Clone)]
    struct Mem {
        fold: Fold,
    }

    impl Mem {
        fn new() -> Self {
            Self::with_merge(false)
        }

        fn with_merge(merge: bool) -> Self {
            Self::of(BuildCreated { merge, ..testutil::created("b-20261219") })
        }

        fn of(created: BuildCreated) -> Self {
            let mut m = Mem { fold: Fold::default() };
            m.apply(create(&Fold::default(), created).unwrap()).unwrap();
            m
        }

        /// A build whose setup is done.
        fn set_up() -> Self {
            let mut m = Mem::new();
            m.open("setup");
            m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
            m
        }

        fn apply(&mut self, data: Vec<EventData>) -> Result<(), String> {
            data.into_iter().try_for_each(|d| testutil::apply(&mut self.fold, d))
        }

        /// The ending the engine gives by itself, whatever the script asks for: of a failed
        /// setup, a question or a limit that stands. A check never ends a build.
        fn ending(&self) -> Option<Ending> {
            match testutil::ruled(&self.fold, "verify", "check", json!({}), &[]) {
                Ruled::End(e) => Some(e),
                _ => None,
            }
        }

        /// The ending of `lane.finish(review=False)`.
        fn finish(&self) -> Ending {
            match testutil::ruled(&self.fold, "finish", "finish", json!({"review": false}), &[]) {
                Ruled::End(e) => e,
                other => panic!("{other:?}"),
            }
        }

        /// Opens the step `block`: the call of that name, or the record step of the engine's own
        /// ending, else of [`Mem::finish`].
        fn open(&mut self, block: &str) {
            let op = match block {
                "design" => "design",
                "implement" => "change",
                "setup" | "verify" => "check",
                "record" => {
                    let e = self.ending().unwrap_or_else(|| self.finish());
                    return self.apply(admit_ending(&self.fold, &e, "tok").unwrap()).unwrap();
                }
                other => panic!("no request {other}"),
            };
            match testutil::ruled(&self.fold, block, op, json!({}), &[]) {
                Ruled::Call(c) if c.label == block => {
                    let step = open_call(&self.fold, &c, "tok").unwrap();
                    self.apply(vec![EventData::StepOpened(step)]).unwrap();
                }
                other => panic!("{block}: {other:?}"),
            }
        }
    }

    #[test]
    fn step_timeout_defaults_to_90_minutes() {
        assert_eq!(DEFAULT_STEP_TIMEOUT_M, 90);
        assert_eq!(step_timeout_m(None), 90);
        assert_eq!(step_timeout_m(Some(45)), 45);
    }

    fn call(label: &str, op: Work) -> Call {
        Call::new(label, op, &CallArgs::default())
    }

    #[test]
    fn open_guard_refusals() {
        let mut m = Mem::new();
        assert_eq!(next(&m.fold), Next::Choose);
        m.open("setup");
        for other in [call("setup", Work::Setup), call("smoke", Work::Check)] {
            assert_eq!(open_call(&m.fold, &other, "t").unwrap_err().0, "step setup attempt 1 is open");
        }
        assert_eq!(next(&m.fold), Next::Resolve(StepRef { block: "setup".into(), attempt: 1 }));
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        assert!(create(&m.fold, m.fold.build.clone().unwrap()).is_err());
        assert!(open_call(&m.fold, &call("record", Work::Record), "t").unwrap_err().0.contains("opens with an ending"));
        let mut odd = call("smoke", Work::Check);
        odd.kind = BlockType::Review;
        assert!(open_call(&m.fold, &odd, "t").unwrap_err().0.contains("wrong type or runs_as"));
    }

    /// The label of the unfinished call opens its next try, any other a new call, and a
    /// dropped call gives its number back: a script that runs again from the top counts its
    /// own calls. The count of opens of the label runs through all of them.
    #[test]
    fn a_later_use_of_a_label_is_no_retry() {
        let mut m = Mem::new();
        m.open("setup");
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        let mut numbers = vec![];
        let mut open = |m: &mut Mem, label: &str, op| {
            let s = open_call(&m.fold, &call(label, op), "tok").unwrap();
            numbers.push((s.attempt, s.use_n, s.try_n));
            m.apply(vec![EventData::StepOpened(s.clone())]).unwrap();
            StepRef { block: s.block, attempt: s.attempt }
        };
        let lost = |m: &mut Mem, s: &StepRef| {
            let ev = interrupt(&m.fold, s, InterruptReason::DriverLost, None, None, 1).unwrap();
            m.apply(ev).unwrap();
        };
        let done = |m: &mut Mem, s: &StepRef| {
            let mut r = change(Verdict::Ok, Some(C1), None, None);
            (r.block, r.attempt) = (s.block.clone(), s.attempt);
            m.apply(close_result(&m.fold, None, r).unwrap()).unwrap();
        };
        let s = open(&mut m, "part", Work::Change);
        lost(&mut m, &s);
        let s = open(&mut m, "part", Work::Change);
        done(&mut m, &s);
        let s = open(&mut m, "part", Work::Change);
        lost(&mut m, &s);
        // Another call drops the unfinished one; the label's next call has its number.
        let s = open(&mut m, "other", Work::Change);
        done(&mut m, &s);
        let s = open(&mut m, "part", Work::Change);
        done(&mut m, &s);
        assert_eq!(numbers, [(1, 1, 1), (2, 1, 2), (3, 2, 1), (1, 1, 1), (4, 2, 1)]);
        let h = History::of(&m.fold, |_| Ok(Default::default())).unwrap();
        let ids: Vec<_> = h.finished.iter().map(|c| (c.id.as_str(), c.tries.len())).collect();
        assert_eq!(ids, [("setup", 1), ("part", 2), ("other", 1), ("part#2", 1)]);
        assert_eq!(h.unfinished, None);
        // A step.opened with other numbers is corruption.
        let mut s = open_call(&m.fold, &call("part", Work::Change), "t").unwrap();
        assert_eq!((s.use_n, s.try_n), (3, 1));
        s.use_n = 4;
        assert!(fold_rejects(&m, vec![EventData::StepOpened(s)]));
    }

    /// A dropped first use leaves no trace in the ids, and the same label with another op is
    /// another call, not a retry: both as [`crate::replay::decide`] has it.
    #[test]
    fn a_call_is_retried_by_label_and_op_and_a_dropped_one_is_not_counted() {
        for between in [true, false] {
            let mut m = Mem::new();
            m.open("setup");
            m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
            let first = if between { Work::Change } else { Work::Check };
            let s = open_call(&m.fold, &call("x", first), "tok").unwrap();
            m.apply(vec![EventData::StepOpened(s)]).unwrap();
            let x = StepRef { block: "x".into(), attempt: 1 };
            m.apply(interrupt(&m.fold, &x, InterruptReason::DriverLost, None, None, 1).unwrap()).unwrap();
            let next = if between { &["y", "x"][..] } else { &["x"] };
            for label in next {
                let s = open_call(&m.fold, &call(label, Work::Change), "tok").unwrap();
                assert_eq!((s.use_n, s.try_n, s.attempt), (1, 1, if *label == "x" { 2 } else { 1 }), "{label}");
                m.apply(vec![EventData::StepOpened(s.clone())]).unwrap();
                let mut r = change(Verdict::Ok, Some(C1), None, None);
                (r.block, r.attempt) = (s.block, s.attempt);
                m.apply(close_result(&m.fold, None, r).unwrap()).unwrap();
            }
            let h = History::of(&m.fold, |_| Ok(Default::default())).unwrap();
            let calls: Vec<_> = h.finished[1..].iter().map(|c| (c.id.as_str(), c.op, c.tries.len())).collect();
            let want: Vec<_> = next.iter().map(|l| (*l, Work::Change, 1)).collect();
            assert_eq!((calls, h.unfinished), (want, None));
        }
    }

    fn ending(outcome: Outcome) -> Ending {
        Ending {
            label: "record".into(),
            outcome,
            origin: crate::event::Origin { block: "setup".into(), attempt: Some(1), verdict: Some(Verdict::Ok), reason: None },
            question: None,
            limit: None,
            review_policy: crate::event::ReviewPolicy::None,
            asked: None,
        }
    }

    #[test]
    fn a_pass_needs_a_passed_check_of_the_head_and_an_ending_is_admitted_once() {
        let mut m = Mem::new();
        m.open("setup");
        assert!(admit_ending(&m.fold, &ending(Outcome::Fail), "t").unwrap_err().0.contains("is open"));
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        assert!(admit_ending(&m.fold, &ending(Outcome::Pass), "t").unwrap_err().0.contains("nothing changed"));
        let mut changed = m.clone();
        changed.open("implement");
        let ok = close_result(&changed.fold, None, change(Verdict::Ok, Some(C1), None, None)).unwrap();
        changed.apply(ok).unwrap();
        assert!(admit_ending(&changed.fold, &ending(Outcome::Pass), "t").unwrap_err().0.contains("no check of the final commit passed"));
        // Nor does the fold take it.
        let mut unchecked = admit_ending(&changed.fold, &ending(Outcome::Fail), "t").unwrap();
        if let Some(EventData::StepOpened(s)) = unchecked.last_mut() {
            s.ending.as_mut().unwrap().outcome = Outcome::Pass;
        }
        assert!(changed.apply(unchecked).unwrap_err().contains("pass without a passed check of the head"));
        assert!(reopen_record(&m.fold, &Default::default(), "t").is_err(), "no ending yet");
        // The same forged past the guard is corruption.
        let mut forged = admit_ending(&m.fold, &ending(Outcome::Fail), "t").unwrap();
        if let Some(EventData::StepOpened(s)) = forged.last_mut() {
            s.ending.as_mut().unwrap().outcome = Outcome::Pass;
        }
        assert!(fold_rejects(&m, forged));

        m.apply(admit_ending(&m.fold, &ending(Outcome::Fail), "t").unwrap()).unwrap();
        assert_eq!(m.fold.ending.as_ref().unwrap().outcome, Outcome::Fail);
        let record = StepRef { block: "record".into(), attempt: 1 };
        m.apply(interrupt(&m.fold, &record, InterruptReason::DriverLost, None, None, 1).unwrap()).unwrap();
        // The ending stands: no call and no other ending, only its record step again.
        assert_eq!(next(&m.fold), Next::Record);
        assert!(open_call(&m.fold, &call("implement", Work::Change), "t").unwrap_err().0.contains("the build ends fail"));
        assert!(admit_ending(&m.fold, &ending(Outcome::Blocked), "t").unwrap_err().0.contains("already admitted"));
        let again = reopen_record(&m.fold, &Default::default(), "t").unwrap();
        assert_eq!((again.attempt, again.use_n, again.try_n), (2, 1, 2));
        let mut other = again.clone();
        other.ending.as_mut().unwrap().outcome = Outcome::Blocked;
        assert!(fold_rejects(&m, vec![EventData::StepOpened(other)]));
        m.apply(vec![EventData::StepOpened(again)]).unwrap();
        let mut done = record_ok(Outcome::Fail);
        done.attempt = 2;
        m.apply(close_result(&m.fold, None, done).unwrap()).unwrap();
        m.apply(set_outcome(&m.fold).unwrap()).unwrap();
        assert_eq!(m.fold.outcome, Some(Outcome::Fail));
    }

    #[test]
    fn cancel_with_an_open_step_and_no_pending() {
        let mut m = Mem::new();
        m.open("setup");
        let ev = cancel(&m.fold).unwrap();
        let kinds: Vec<_> = ev.iter().map(EventData::kind).collect();
        assert_eq!(kinds, ["step.interrupted", "outcome.set"]);
        m.apply(ev).unwrap();
        assert_eq!(m.fold.outcome, Some(Outcome::Cancelled));
        assert_eq!(m.fold.outcome_set.as_ref().unwrap().after, None);
        assert!(open_call(&m.fold, &call("setup", Work::Setup), "t").is_err(), "an outcome is set");
        assert!(cancel(&m.fold).unwrap().is_empty());
        assert_eq!(next(&m.fold), Next::Done(Outcome::Cancelled));
    }

    #[test]
    fn outcome_must_equal_the_ending_and_follow_the_record_step() {
        let mut m = Mem::new();
        m.open("setup");
        let mut failed = setup_ok();
        failed.verdict = Verdict::Failed;
        failed.reason = Some("no worktree".into());
        m.apply(close_result(&m.fold, None, failed).unwrap()).unwrap();
        assert_eq!(m.ending().unwrap().outcome, Outcome::Fail);
        assert!(set_outcome(&m.fold).is_err(), "record has not closed");
        // The record step opens despite the failed setup.
        m.open("record");
        // A forged outcome that disagrees with the ending is corruption.
        let mut forged = m.clone();
        forged.apply(close_result(&m.fold, None, record_ok(Outcome::Fail)).unwrap()).unwrap();
        let mut set = match set_outcome(&forged.fold).unwrap().remove(0) {
            EventData::OutcomeSet(s) => s,
            _ => unreachable!(),
        };
        set.outcome = Outcome::Pass;
        assert!(forged.apply(vec![EventData::OutcomeSet(set)]).unwrap_err().contains("admitted ending"));
    }

    #[test]
    fn reason_only_on_failed() {
        let mut m = Mem::new();
        m.open("setup");
        let mut bad = setup_ok();
        bad.reason = Some("x".into());
        let e = Event { v: crate::event::LOG_VERSION, seq: m.fold.last_seq + 1, ts: "t".into(), data: EventData::StepResult(bad) };
        assert!(m.fold.clone().apply(&e).is_err());
    }

    fn record_ok(outcome: Outcome) -> StepResult {
        StepResult {
            block: "record".into(),
            kind: BlockType::Op,
            attempt: 1,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![Artifact::file("handoff", "handoff.md", b"h")],
            files: vec![],
            detail: ResultDetail::Record(RecordDetail { outcome }),
        }
    }

    #[test]
    fn a_result_of_another_detail_kind_is_refused_before_it_is_appended() {
        let mut m = Mem::new();
        m.open("setup");
        let mut wrong = setup_ok();
        wrong.detail = record_ok(Outcome::Pass).detail;
        assert_eq!(close_result(&m.fold, None, wrong).unwrap_err().0, "step setup is not a record step");
        let mut failed = setup_ok();
        failed.verdict = Verdict::Failed;
        m.apply(close_result(&m.fold, None, failed).unwrap()).unwrap();
        m.open("record");
        let mut wrong = record_ok(Outcome::Fail);
        wrong.detail = setup_ok().detail;
        assert_eq!(close_result(&m.fold, None, wrong).unwrap_err().0, "step record is not a setup step");
        assert!(close_result(&m.fold, None, record_ok(Outcome::Fail)).is_ok());

        // A design step.
        let mut m = Mem::set_up();
        m.open("design");
        let mut wrong = record_ok(Outcome::Pass);
        (wrong.block, wrong.kind) = ("design".into(), BlockType::Author);
        assert_eq!(close_result(&m.fold, None, wrong).unwrap_err().0, "step design is not a record step");

        // The check guard compares the same way.
        let m = at_verify();
        let (rec, mut res) = check(Verdict::Ok, C1, C1, vec![gate(GateResult::Pass)]);
        res.detail = setup_ok().detail;
        assert!(close_check(&m.fold, rec, res).unwrap_err().0.contains("not a check step"));
    }

    /// Whether the fold rejects `data` applied after `m`'s events.
    fn fold_rejects(m: &Mem, data: Vec<EventData>) -> bool {
        m.clone().apply(data).is_err()
    }

    const C1: &str = "c1";

    fn change(verdict: Verdict, commit: Option<&str>, question: Option<&str>, reason: Option<&str>) -> StepResult {
        StepResult {
            block: "implement".into(),
            kind: BlockType::Change,
            attempt: 1,
            verdict,
            by: ResultBy::Mcp,
            reason: reason.map(str::to_string),
            artifacts: commit.iter().map(|c| Artifact::at_snapshot("commit", &Snapshot::of_only_repo(c))).collect(),
            files: vec![ResultFile::of("r", b"")],
            detail: ResultDetail::Change(ChangeDetail { summary: "s".into(), question: question.map(str::to_string), result: "r".into() }),
        }
    }

    fn gate(result: GateResult) -> GateEntry {
        GateEntry {
            gate: "tests".into(),
            index: 0,
            repo: MAIN_REPO.into(),
            argv: vec!["t".into()],
            result,
            exit: Some(if result == GateResult::Pass { 0 } else { 1 }),
            signal: None,
            reason: (result != GateResult::Pass).then_some(GateReason::Exit),
            duration_ms: 1,
            out: "o".into(),
            evidence: Evidence::Full,
            digest: None,
            selected: None,
        }
    }

    fn check(verdict: Verdict, record_commit: &str, result_commit: &str, gates: Vec<GateEntry>) -> (VerifyRecorded, StepResult) {
        let record = VerifyRecorded {
            block: "verify".into(),
            attempt: 1,
            snapshot: Snapshot::of_only_repo(record_commit),
            contract: None,
            evidence: Evidence::Full,
            verdict,
            gates,
        };
        let result = StepResult {
            block: "verify".into(),
            kind: BlockType::Check,
            attempt: 1,
            verdict,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![Artifact::at_snapshot("gate-record", &Snapshot::of_only_repo(result_commit))],
            files: vec![],
            detail: ResultDetail::Check(CheckDetail { gate: (verdict != Verdict::Ok).then(|| GateRef { gate: "tests".into(), index: 0 }), evidence: None }),
        };
        (record, result)
    }

    /// A build with implement accepted at `C1` and verify open.
    fn at_verify() -> Mem {
        let mut m = Mem::set_up();
        m.open("implement");
        m.apply(close_result(&m.fold, None, change(Verdict::Ok, Some(C1), None, None)).unwrap()).unwrap();
        m.open("verify");
        m
    }

    /// A check at a commit that passed closes on the evidence of the check
    /// that ran, and on nothing else.
    #[test]
    fn a_repeated_check_names_the_check_that_passed_the_head() {
        let again = |m: &mut Mem| {
            let (rec, res) = check(Verdict::Ok, C1, C1, vec![gate(GateResult::Pass)]);
            m.apply(close_check(&m.fold, rec, res).unwrap()).unwrap();
            let opened = open_call(&m.fold, &call("verify", Work::Check), "t").unwrap();
            m.apply(vec![EventData::StepOpened(opened)]).unwrap();
        };
        let of = |attempt: u32, commit: &str| {
            let snapshot = Snapshot::of_only_repo(commit);
            let (_, mut r) = check(Verdict::Ok, C1, commit, vec![]);
            r.attempt = 2;
            r.detail = ResultDetail::Check(CheckDetail { gate: None, evidence: Some(CheckEvidence { block: "verify".into(), attempt, snapshot }) });
            r
        };
        let mut m = at_verify();
        again(&mut m);
        let mut bare = of(1, C1);
        bare.artifacts.clear();
        let mut rejected = of(1, C1);
        rejected.verdict = Verdict::Rejected;
        for (what, r) in [("no such step", of(7, C1)), ("another commit", of(1, "base")), ("no gate record", bare), ("not ok", rejected)] {
            assert!(close_repeated_check(&m.fold, r.clone()).is_err(), "guard: {what}");
            assert!(fold_rejects(&m, vec![EventData::StepResult(r)]), "fold: {what}");
        }

        m.apply(close_repeated_check(&m.fold, of(1, C1)).unwrap()).unwrap();
        assert!(m.fold.passed_check(&Snapshot::of_only_repo(C1)));
        assert_eq!(m.fold.verified.len(), 1, "the evidence stays that of the check that ran");
    }

    /// `could-not-run` closes what the engine could not start, which is then open for its next try:
    /// a check, a command, a reset, and a session step without its session.
    #[test]
    fn a_step_that_could_not_run_is_unfinished() {
        let verify = StepRef { block: "verify".into(), attempt: 1 };
        let close = |m: &Mem, step: &StepRef| interrupt(&m.fold, step, InterruptReason::CouldNotRun, None, None, 90);
        let mut m = at_verify();
        m.apply(close(&m, &verify).unwrap()).unwrap();
        let next = open_call(&m.fold, &call("verify", Work::Check), "t").unwrap();
        assert_eq!((next.attempt, next.use_n, next.try_n), (2, 1, 2));
        let mut setup = Mem::new();
        setup.open("setup");
        assert!(close(&setup, &StepRef { block: "setup".into(), attempt: 1 }).is_err());
        let forged = |step: &StepRef| {
            let (block, attempt) = (step.block.clone(), step.attempt);
            vec![EventData::StepInterrupted(StepInterrupted { block, attempt, reason: InterruptReason::CouldNotRun, exit: None, signal: None })]
        };
        assert!(fold_rejects(&setup, forged(&StepRef { block: "setup".into(), attempt: 1 })));
        for c in [call("more", Work::Run), reset_to("c1"), call("three", Work::Change)] {
            let mut m = two_changes();
            m.apply(vec![EventData::StepOpened(open_call(&m.fold, &c, "t").unwrap())]).unwrap();
            let step = StepRef { block: c.label.clone(), attempt: 1 };
            if c.runs_as == RunsAs::Session {
                let mut with_session = m.clone();
                with_session.apply(session_started(&m.fold, session(&step)).unwrap()).unwrap();
                assert!(close(&with_session, &step).is_err(), "it ran");
                assert!(fold_rejects(&with_session, forged(&step)));
            }
            m.apply(close(&m, &step).unwrap()).unwrap();
            let next = open_call(&m.fold, &c, "t").unwrap();
            assert_eq!((next.use_n, next.try_n), (1, 2), "{}", c.label);
        }
    }

    #[test]
    fn script_events_come_between_the_steps() {
        let started = || ScriptStarted { api: 1, sha256: "h".into(), python: "3.12".into() };
        let stopped = || ScriptStopped { reason: crate::event::StopCause::ScriptError, call: None, line: None, message: "m".into() };
        let mut m = Mem::new();
        m.apply(script_started(&m.fold, started()).unwrap()).unwrap();
        m.apply(script_stopped(&m.fold, stopped()).unwrap()).unwrap();
        m.open("setup");
        assert!(script_stopped(&m.fold, stopped()).unwrap_err().0.contains("while step setup is open"));
        assert!(fold_rejects(&m, vec![EventData::ScriptStarted(started())]));
    }

    /// `done` is of builds whose head is the base commit; the fold holds the log to it.
    #[test]
    fn done_is_admitted_only_at_the_base_commit() {
        let origin = || crate::event::Origin { block: "setup".into(), attempt: Some(1), verdict: Some(Verdict::Ok), reason: None };
        let args = serde_json::json!({"call": "done", "op": "done", SCRIPT: {"summary": "nothing"}});
        let ending = || Ending {
            label: "record".into(),
            outcome: Outcome::Done,
            origin: origin(),
            question: None,
            limit: None,
            review_policy: crate::event::ReviewPolicy::Required,
            asked: Some(crate::chooser::Asked { args: args.as_object().unwrap().clone(), line: None }),
        };
        let mut m = Mem::set_up();
        let events = admit_ending(&m.fold, &ending(), "t").unwrap();
        m.apply(events).unwrap();
        assert_eq!(m.fold.ending.as_ref().unwrap().summary.as_deref(), Some("nothing"));

        let mut moved = Mem::set_up();
        moved.open("implement");
        moved.apply(close_result(&moved.fold, None, change(Verdict::Ok, Some(C1), None, None)).unwrap()).unwrap();
        assert!(admit_ending(&moved.fold, &ending(), "t").is_err() || fold_rejects(&moved, admit_ending(&moved.fold, &ending(), "t").unwrap()));
    }

    /// A session limit is 1 or more, and the newest one holds.
    #[test]
    fn a_session_limit_is_one_or_more_and_the_newest_one_holds() {
        let build = |max: Option<u32>| {
            let created = BuildCreated { max_sessions: max, ..testutil::created("b") };
            let e = Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: EventData::BuildCreated(created) };
            let mut fold = Fold::default();
            fold.apply(&e).map(|()| fold.max_sessions)
        };
        assert_eq!(build(Some(3)), Ok(Some(3)));
        assert_eq!(build(None), Ok(None), "a build of slice 4a");
        assert!(build(Some(0)).is_err());

        let mut m = Mem::set_up();
        m.apply(reopen(&m.fold, None, Some("setup"), Some(5)).unwrap()).unwrap();
        assert_eq!(m.fold.max_sessions, Some(5));
        m.apply(reopen(&m.fold, None, Some("setup"), None).unwrap()).unwrap();
        assert_eq!(m.fold.max_sessions, Some(5), "a resume that names none leaves it");
        let zero = Reopened { reason: ReopenReason::Retry, block: "setup".into(), answer: None, after: None, max_sessions: Some(0) };
        assert!(fold_rejects(&m, vec![EventData::Reopened(zero)]));
    }

    #[test]
    fn an_ok_check_needs_evidence_at_head() {
        let m = at_verify();
        let cases = [
            ("no gate entry", check(Verdict::Ok, C1, C1, vec![])),
            ("an entry that failed", check(Verdict::Ok, C1, C1, vec![gate(GateResult::Pass), gate(GateResult::Fail)])),
            ("a stale snapshot", check(Verdict::Ok, "base", "base", vec![gate(GateResult::Pass)])),
        ];
        for (what, (rec, res)) in cases {
            assert!(close_check(&m.fold, rec.clone(), res.clone()).is_err(), "guard: {what}");
            assert!(fold_rejects(&m, vec![EventData::VerifyRecorded(rec), EventData::StepResult(res)]), "fold: {what}");
        }
        // Record and result naming different snapshots.
        let (rec, res) = check(Verdict::Ok, C1, "base", vec![gate(GateResult::Pass)]);
        assert!(close_check(&m.fold, rec.clone(), res.clone()).is_err());
        assert!(fold_rejects(&m, vec![EventData::VerifyRecorded(rec), EventData::StepResult(res)]));
        // A check step.result without its verify.recorded, or after one with another verdict.
        let (rec, res) = check(Verdict::Ok, C1, C1, vec![gate(GateResult::Pass)]);
        assert!(fold_rejects(&m, vec![EventData::StepResult(res.clone())]));
        let (rejected, _) = check(Verdict::Rejected, C1, C1, vec![gate(GateResult::Fail)]);
        assert!(fold_rejects(&m, vec![EventData::VerifyRecorded(rejected), EventData::StepResult(res.clone())]));
        assert!(fold_rejects(&m, vec![EventData::VerifyRecorded(rec.clone()), EventData::VerifyRecorded(rec.clone())]));
        // A check result without its gate record.
        let mut bare = res.clone();
        bare.artifacts.clear();
        assert!(close_check(&m.fold, rec.clone(), bare.clone()).is_err());
        assert!(fold_rejects(&m, vec![EventData::VerifyRecorded(rec.clone()), EventData::StepResult(bare)]));
        // The real thing.
        let mut ok = m.clone();
        ok.apply(close_check(&ok.fold, rec, res).unwrap()).unwrap();
        assert_eq!(ok.finish().outcome, Outcome::Pass);
    }

    #[test]
    fn results_the_fold_rejects_are_refused_with_the_step_left_open() {
        let mut m = Mem::new();
        m.open("setup");
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        m.open("implement");
        let with = |artifacts: Vec<Artifact>| StepResult { artifacts, ..change(Verdict::Ok, None, None, None) };
        let c1 = Artifact::at_snapshot("commit", &Snapshot::of_only_repo(C1));
        let cases = [
            ("an undeclared kind", with(vec![c1.clone(), Artifact::file("note", "design.md", b"")])),
            ("a kind twice", with(vec![c1.clone(), c1])),
            ("the wrong form", with(vec![Artifact::file("commit", "c", b"")])),
            ("a commit on failed", change(Verdict::Failed, Some(C1), None, None)),
            ("ok without commit", change(Verdict::Ok, None, None, None)),
            ("reason on ok", change(Verdict::Ok, Some(C1), None, Some("why"))),
            ("blocked without question", change(Verdict::Blocked, None, None, None)),
        ];
        for (what, r) in cases {
            let e = close_result(&m.fold, Some("tok"), r.clone()).unwrap_err();
            assert!(!e.0.is_empty(), "{what}");
            assert!(fold_rejects(&m, vec![EventData::StepResult(r)]), "fold: {what}");
        }
        assert!(m.fold.open.is_some());
        let r = change(Verdict::Blocked, None, Some("which API?"), None);
        m.apply(close_result(&m.fold, Some("tok"), r).unwrap()).unwrap();
        assert_eq!(m.ending().unwrap().question.as_deref(), Some("which API?"));
    }

    fn session(step: &StepRef) -> SessionStarted {
        SessionStarted {
            block: step.block.clone(),
            attempt: step.attempt,
            pid: 10,
            pgid: 10,
            started: "s".into(),
            prefix_hash: "p".into(),
            definition: "d".into(),
            runtime: crate::runtime::RuntimeId::ClaudeCode,
            model: "m".into(),
            effort: None,
            reviewer: None,
            agent: None,
        }
    }

    fn spawn_failed(block: &str, attempt: u32) -> Vec<EventData> {
        vec![EventData::StepInterrupted(StepInterrupted { block: block.into(), attempt, reason: InterruptReason::SpawnFailed, exit: None, signal: None })]
    }

    #[test]
    fn spawn_failed_closes_a_session_step_without_a_session_and_nothing_else() {
        let mut m = Mem::new();
        m.open("setup");
        let setup = StepRef { block: "setup".into(), attempt: 1 };
        assert!(interrupt(&m.fold, &setup, InterruptReason::SpawnFailed, None, None, 20).is_err());
        assert!(fold_rejects(&m, spawn_failed("setup", 1)), "a step that does not run as a session");
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        m.open("implement");
        let step = StepRef { block: "implement".into(), attempt: 1 };
        assert!(interrupt(&m.fold, &step, InterruptReason::SpawnFailed, Some(1), None, 20).is_err(), "no exit code");

        // With a session.started it is corrupt and refused.
        let mut with_session = m.clone();
        with_session.apply(session_started(&with_session.fold, session(&step)).unwrap()).unwrap();
        assert!(interrupt(&with_session.fold, &step, InterruptReason::SpawnFailed, None, None, 20).is_err());
        assert!(fold_rejects(&with_session, spawn_failed("implement", 1)));

        // Without one: the step closes, the call waits for its next try, no ending is due, the
        // attempt counts and no session does.
        let ev = interrupt(&m.fold, &step, InterruptReason::SpawnFailed, None, None, 20).unwrap();
        assert_eq!(ev, spawn_failed("implement", 1));
        m.apply(ev).unwrap();
        assert!(m.fold.open.is_none());
        let again = open_call(&m.fold, &call("implement", Work::Change), "t").unwrap();
        assert_eq!((again.use_n, again.try_n), (1, 2));
        assert_eq!((m.ending(), m.fold.outcome), (None, None));
        assert_eq!((m.fold.attempts["implement"], m.fold.sessions), (1, 0));
        assert_eq!(m.fold.last_close["implement"], "spawn-failed");
        assert_eq!(next(&m.fold), Next::Choose);
        // The step.interrupted line round-trips with the new reason.
        let line = Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: spawn_failed("implement", 1).remove(0) }.to_line();
        assert!(line.contains(r#""reason":"spawn-failed","exit":null,"signal":null"#), "{line}");
        assert!(Event::parse_line(line.trim_end().as_bytes()).is_ok());
    }

    #[test]
    fn a_usage_limit_closes_a_session_step_with_its_details() {
        let mut m = Mem::new();
        m.open("setup");
        let setup = StepRef { block: "setup".into(), attempt: 1 };
        let stop = || UsageStop { runtime: Some(crate::runtime::RuntimeId::Codex), message: Some("no usage left".into()), resets: Some("9 PM".into()) };
        assert!(usage_limited(&m.fold, &setup, Some(1), None, stop()).is_err(), "a step that does not run as a session");
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        m.open("implement");
        let step = StepRef { block: "implement".into(), attempt: 1 };
        let ev = usage_limited(&m.fold, &step, Some(1), None, stop()).unwrap();
        let lines: Vec<String> = ev.iter().map(|d| Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: d.clone() }.to_line()).collect();
        assert!(lines[0].contains(r#""reason":"usage-limit","exit":1,"signal":null"#), "{}", lines[0]);
        assert!(
            lines[1].contains(r#""limit_kind":"usage","block":"implement","attempt":1,"value":0,"runtime":"codex","message":"no usage left","resets":"9 PM""#),
            "{}",
            lines[1]
        );
        for (line, data) in lines.iter().zip(&ev) {
            assert_eq!(&Event::parse_line(line.trim_end().as_bytes()).unwrap().data, data);
        }
        // Without details the line is that of any other limit.
        let plain = interrupt(&m.fold, &step, InterruptReason::UsageLimit, None, None, 20).unwrap();
        let line = Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: plain[1].clone() }.to_line();
        assert!(line.contains(r#""attempt":1,"value":0}"#), "{line}");
        m.apply(ev).unwrap();
        assert_eq!(m.fold.last_close["implement"], "usage-limit");
        assert_eq!(m.ending().unwrap().limit.map(|l| l.kind), Some(LimitKind::Usage));
        assert_eq!(m.fold.usage_stop(), Some(stop()));
    }

    #[test]
    fn timeout_only_on_session_steps_and_no_limit_over_an_ending() {
        let mut m = Mem::new();
        m.open("setup");
        let step = StepRef { block: "setup".into(), attempt: 1 };
        assert!(interrupt(&m.fold, &step, InterruptReason::Timeout, None, Some(15), 20).is_err());
        assert!(interrupt(&m.fold, &step, InterruptReason::DriverStopped, None, None, 20).is_ok());
        let mut failed = setup_ok();
        failed.verdict = Verdict::Failed;
        failed.reason = Some("no worktree".into());
        m.apply(close_result(&m.fold, None, failed).unwrap()).unwrap();
        assert!(m.fold.ending.is_none() && m.ending().is_some());
        m.open("record");
        let limit = LimitHit::new(LimitKind::Sessions, "implement", None, 3);
        assert!(fold_rejects(&m, vec![EventData::LimitHit(limit)]));
    }

    /// A build that passed at `C1`, created with or without `merge`.
    fn passed(merge: bool) -> Mem {
        let mut m = Mem::with_merge(merge);
        m.open("setup");
        m.apply(close_result(&m.fold, None, setup_ok()).unwrap()).unwrap();
        m.open("implement");
        m.apply(close_result(&m.fold, None, change(Verdict::Ok, Some(C1), None, None)).unwrap()).unwrap();
        m.open("verify");
        let (rec, res) = check(Verdict::Ok, C1, C1, vec![gate(GateResult::Pass)]);
        m.apply(close_check(&m.fold, rec, res).unwrap()).unwrap();
        m.open("record");
        m.apply(close_result(&m.fold, None, record_ok(Outcome::Pass)).unwrap()).unwrap();
        m.apply(set_outcome(&m.fold).unwrap()).unwrap();
        assert_eq!(m.fold.outcome, Some(Outcome::Pass));
        m
    }

    /// [`passed`] by a build created with `merge` and `merge_tests`.
    fn passed_with_tests() -> Mem {
        let mut m = passed(true);
        m.fold.build.as_mut().unwrap().merge_tests = true;
        m
    }

    fn started(target: &str, t: Option<&str>, v: &str) -> MergeStarted {
        MergeStarted { repo: MAIN_REPO.into(), target: target.into(), t: t.map(str::to_string), v: v.into() }
    }

    fn ended(merged: bool, rebased: bool, commit: Option<&str>) -> MergeEnded {
        MergeEnded { repo: MAIN_REPO.into(), merged, rebased, commit: commit.map(str::to_string), tool: None }
    }

    fn tested(commit: &str, verdict: Verdict) -> MergeTested {
        let result = if verdict == Verdict::Ok { GateResult::Pass } else { GateResult::Fail };
        MergeTested { repo: MAIN_REPO.into(), commit: commit.into(), verdict, reason: None, gates: vec![gate(result)], files: vec![], same_tree: None }
    }

    fn moved(t: &str) -> MergeMoved {
        MergeMoved { repo: MAIN_REPO.into(), t: t.into() }
    }

    /// The tests of rebased commits: what the fold refuses, and that in a build with
    /// `merge_tests` only the commit whose tests passed on the target as it is may be prepared.
    #[test]
    fn only_a_tested_commit_is_prepared_after_a_rebase() {
        let prep = |r: &str| MergePrepared { repo: MAIN_REPO.into(), r: r.into(), m: "m".into() };
        // The guard and the fold refuse the same.
        let refused = |m: &Mem, r: &str| {
            let e = merge_prepared(&m.fold, prep(r)).unwrap_err().0;
            assert!(e.contains("not the tested commit"), "{e}");
            assert!(fold_rejects(m, vec![EventData::MergePrepared(prep(r))]), "{r}");
        };
        let mut m = passed_with_tests();
        assert!(merge_tested(&m.fold, tested("r", Verdict::Ok)).unwrap_err().0.contains("without an open merge attempt"));
        assert!(merge_moved(&m.fold, moved("t2")).unwrap_err().0.contains("without an open merge attempt"));
        m.apply(merge_started(&m.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        let plain = serde_json::to_string(&m.fold).unwrap();
        assert!(!plain.contains("tested") && !plain.contains("moved"), "{plain}");
        let ok = tested("r", Verdict::Ok);
        let mut selected = gate(GateResult::Pass);
        selected.evidence = Evidence::Selected;
        for (bad, why) in [
            (MergeTested { repo: "lib".into(), ..ok.clone() }, "names repository lib"),
            (MergeTested { verdict: Verdict::Rejected, ..ok.clone() }, "with verdict rejected"),
            (MergeTested { gates: vec![], ..ok.clone() }, "no gate entry"),
            (MergeTested { gates: vec![gate(GateResult::Fail)], ..ok.clone() }, "did not all pass"),
            (MergeTested { gates: vec![selected], ..ok.clone() }, "selected"),
            (MergeTested { reason: Some("w".into()), ..ok.clone() }, "with a reason"),
            (MergeTested { same_tree: Some(C1.into()), ..ok.clone() }, "no pass without a run"),
            (MergeTested { same_tree: Some(C1.into()), gates: vec![], verdict: Verdict::Failed, ..ok.clone() }, "no pass without a run"),
            (MergeTested { same_tree: Some("other".into()), gates: vec![], ..ok.clone() }, "did not pass before"),
        ] {
            let e = merge_tested(&m.fold, bad.clone()).unwrap_err().0;
            assert!(e.contains(why), "{why}: {e}");
            assert!(fold_rejects(&m, vec![EventData::MergeTested(bad)]), "{why}");
        }
        assert!(merge_moved(&m.fold, moved("t2")).is_err(), "nothing was tested");
        // Not without its tests, not another commit than the tested one, not a failed one.
        refused(&m, "r");
        let mut failed = m.clone();
        failed.apply(merge_tested(&failed.fold, tested("r", Verdict::Failed)).unwrap()).unwrap();
        refused(&failed, "r");
        assert!(merge_moved(&failed.fold, moved("t2")).is_err());
        assert!(merge_tested(&failed.fold, ok.clone()).is_err(), "no second try of a failure");
        m.apply(merge_tested(&m.fold, ok.clone()).unwrap()).unwrap();
        assert!(merge_tested(&m.fold, ok.clone()).unwrap_err().0.contains("too many"));
        refused(&m, "r2");
        assert!(merge_prepared(&m.fold, prep("r")).is_ok());
        // Once the target moved, the next round's commit counts, here with a tree that passed.
        m.apply(merge_moved(&m.fold, moved("t2")).unwrap()).unwrap();
        refused(&m, "r");
        assert!(merge_moved(&m.fold, moved("t3")).is_err());
        assert!(merge_ended(&m.fold, ended(true, false, Some("t"))).is_err());
        assert!(merge_ended(&m.fold, ended(true, false, Some("t2"))).is_ok(), "nothing to merge into the new tip");
        let same = MergeTested { commit: "r2".into(), gates: vec![], same_tree: Some("r".into()), ..ok.clone() };
        m.apply(merge_tested(&m.fold, same).unwrap()).unwrap();
        let mut done = m.clone();
        done.apply(merge_prepared(&done.fold, prep("r2")).unwrap()).unwrap();
        assert!(merge_tested(&done.fold, ok.clone()).unwrap_err().0.contains("after merge.prepared"));
        assert!(merge_moved(&done.fold, moved("t3")).unwrap_err().0.contains("after merge.prepared"));
        // At most three rounds.
        m.apply(merge_moved(&m.fold, moved("t3")).unwrap()).unwrap();
        m.apply(merge_tested(&m.fold, tested("r3", Verdict::Ok)).unwrap()).unwrap();
        m.apply(merge_moved(&m.fold, moved("t4")).unwrap()).unwrap();
        assert!(merge_tested(&m.fold, tested("r4", Verdict::Ok)).unwrap_err().0.contains("too many"));
        m.apply(merge_ended(&m.fold, ended(false, false, None)).unwrap()).unwrap();
        assert_eq!(m.fold.merge_status(), MergeStatus::NotMerged);
    }

    /// Without `merge_tests`, as in every log from before it, a rebased commit needs no tests, and
    /// the state says which one was merged without them.
    #[test]
    fn a_rebased_commit_needs_no_tests_without_the_option() {
        let prep = MergePrepared { repo: MAIN_REPO.into(), r: "r".into(), m: "m".into() };
        let mut m = passed(true);
        m.apply(merge_started(&m.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        let mut evidence = m.clone();
        for m in [&mut m, &mut evidence] {
            assert!(merge_prepared(&m.fold, prep.clone()).is_ok());
        }
        evidence.apply(merge_tested(&evidence.fold, tested("r", Verdict::Ok)).unwrap()).unwrap();
        for (mut m, want) in [(m, Some("r")), (evidence, None)] {
            m.apply(merge_prepared(&m.fold, prep.clone()).unwrap()).unwrap();
            assert_eq!(m.fold.merge.as_ref().unwrap().merged_untested(), None, "not merged yet");
            m.apply(merge_ended(&m.fold, ended(true, true, Some("m"))).unwrap()).unwrap();
            assert_eq!(m.fold.merge.as_ref().unwrap().merged_untested(), want);
        }
    }

    /// M2.1 merge mechanics steps 1, 3, 5, 7, 9, 10 and 13: the order and refusals of the
    /// three merge kinds, in the guards and in the fold.
    #[test]
    fn merge_events_follow_a_pass_of_a_build_created_with_merge() {
        // Step 1: a build created without `merge` never starts one; nor before the pass.
        let off = passed(false);
        assert!(merge_started(&off.fold, started("main", Some("t"), C1)).is_err());
        assert!(fold_rejects(&off, vec![EventData::MergeStarted(started("main", Some("t"), C1))]));
        let mut early = at_verify();
        early.fold.build.as_mut().unwrap().merge = true;
        assert!(merge_started(&early.fold, started("main", Some("t"), C1)).unwrap_err().0.contains("outcome pass"));
        // Nor after an ending with `finish(merge=False)`.
        let mut kept = passed(true);
        kept.fold.ending.as_mut().unwrap().merge = false;
        assert!(merge_started(&kept.fold, started("main", Some("t"), C1)).unwrap_err().0.contains("not merged"));
        // Another target or verified commit than the build's.
        let on = passed(true);
        assert!(merge_started(&on.fold, started("dev", Some("t"), C1)).is_err());
        assert!(merge_started(&on.fold, started("main", Some("t"), "base")).is_err());
        // A repository that is not the build's.
        let lib = MergeStarted { repo: "lib".into(), ..started("main", Some("t"), C1) };
        assert_eq!(merge_started(&on.fold, lib.clone()).unwrap_err().0, "merge.started names unknown repository lib");
        assert!(fold_rejects(&on, vec![EventData::MergeStarted(lib)]));
        // Nothing prepared or ended without an attempt.
        let prep = MergePrepared { repo: MAIN_REPO.into(), r: "r".into(), m: "m".into() };
        assert!(merge_prepared(&on.fold, prep.clone()).is_err());
        assert!(merge_ended(&on.fold, ended(false, false, None)).is_err());
        assert!(fold_rejects(&on, vec![EventData::MergeEnded(ended(false, false, None))]));
        assert_eq!((on.fold.merge_status(), on.fold.merge_open()), (MergeStatus::None, false));
        let plain = serde_json::to_string(&on.fold).unwrap();
        assert!(!plain.contains(r#""merge":{"#), "absent from the state until an attempt: {plain}");

        // Step 3 then 7: one attempt, one merge commit.
        let mut m = passed(true);
        m.apply(merge_started(&m.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        assert_eq!((m.fold.merge_status(), m.fold.merge_open()), (MergeStatus::Attempting, true));
        assert!(merge_started(&m.fold, started("main", Some("t"), C1)).unwrap_err().0.contains("second"));
        assert!(serde_json::to_string(&m.fold).unwrap().contains(r#""merge":{"repo":"main","target":"main","t":"t","v":"#));
        // Another repository than the attempt's.
        let lib = MergePrepared { repo: "lib".into(), ..prep.clone() };
        assert!(merge_prepared(&m.fold, lib.clone()).unwrap_err().0.contains("names repository lib, not main"));
        assert!(fold_rejects(&m, vec![EventData::MergePrepared(lib)]));
        let lib = MergeEnded { repo: "lib".into(), ..ended(false, false, None) };
        assert!(merge_ended(&m.fold, lib.clone()).unwrap_err().0.contains("names repository lib, not main"));
        assert!(fold_rejects(&m, vec![EventData::MergeEnded(lib)]));
        m.apply(merge_tested(&m.fold, tested("r", Verdict::Ok)).unwrap()).unwrap();
        m.apply(merge_prepared(&m.fold, prep.clone()).unwrap()).unwrap();
        assert!(merge_prepared(&m.fold, prep.clone()).unwrap_err().0.contains("second"));
        // Step 9: merged names the prepared commit, rebased exactly when R differs from V.
        for bad in
            [ended(true, false, Some("m")), ended(true, true, Some("x")), ended(true, true, None), ended(false, true, None), ended(false, false, Some("m"))]
        {
            assert!(merge_ended(&m.fold, bad.clone()).is_err(), "{bad:?}");
            assert!(fold_rejects(&m, vec![EventData::MergeEnded(bad)]));
        }
        let mut merged = m.clone();
        merged.apply(merge_ended(&merged.fold, ended(true, true, Some("m"))).unwrap()).unwrap();
        assert_eq!((merged.fold.merge_status(), merged.fold.merge_open()), (MergeStatus::MergedRebased, false));
        assert!(merge_ended(&merged.fold, ended(false, false, None)).is_err(), "one ending");
        assert!(merge_prepared(&merged.fold, prep.clone()).is_err());
        // Step 10: not merged.
        let mut not = m.clone();
        not.apply(merge_ended(&not.fold, ended(false, false, None)).unwrap()).unwrap();
        assert_eq!(not.fold.merge_status(), MergeStatus::NotMerged);
        // Not rebased: R = V.
        let mut same = passed_with_tests();
        same.apply(merge_started(&same.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        assert!(merge_prepared(&same.fold, prep.clone()).unwrap_err().0.contains("not the tested commit"));
        same.apply(merge_prepared(&same.fold, MergePrepared { repo: MAIN_REPO.into(), r: C1.into(), m: "m".into() }).unwrap()).unwrap();
        assert!(merge_ended(&same.fold, ended(true, true, Some("m"))).is_err());
        same.apply(merge_ended(&same.fold, ended(true, false, Some("m"))).unwrap()).unwrap();
        assert_eq!(same.fold.merge_status(), MergeStatus::Merged);

        // Step 5: R = T, nothing prepared: merged with T itself, not rebased.
        let mut nothing = passed(true);
        nothing.apply(merge_started(&nothing.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        for bad in [ended(true, false, Some("x")), ended(true, true, Some("t")), ended(true, false, None)] {
            assert!(merge_ended(&nothing.fold, bad.clone()).is_err(), "{bad:?}");
        }
        nothing.apply(merge_ended(&nothing.fold, ended(true, false, Some("t"))).unwrap()).unwrap();
        assert_eq!(nothing.fold.merge_status(), MergeStatus::Merged);

        // Step 2: preconditions that fail give both kinds in one append; the target may be
        // unreadable (t null).
        let refused_ev = merge_refused(&passed(true).fold, started("main", None, C1)).unwrap();
        assert_eq!(refused_ev.iter().map(EventData::kind).collect::<Vec<_>>(), ["merge.started", "merge.ended"]);
        let mut r = passed(true);
        r.apply(refused_ev).unwrap();
        assert_eq!(r.fold.merge_status(), MergeStatus::NotMerged);

        // Step 12: an open attempt still ends after a cancel; a cancelled build starts none.
        let mut c = passed(true);
        c.apply(merge_started(&c.fold, started("main", Some("t"), C1)).unwrap()).unwrap();
        c.apply(cancel(&c.fold).unwrap()).unwrap();
        assert_eq!((c.fold.outcome, c.fold.merge_status()), (Some(Outcome::Cancelled), MergeStatus::Attempting));
        c.apply(merge_ended(&c.fold, ended(false, false, None)).unwrap()).unwrap();
        assert_eq!(c.fold.merge_status(), MergeStatus::NotMerged);
        let mut c = passed(true);
        c.apply(cancel(&c.fold).unwrap()).unwrap();
        assert!(merge_started(&c.fold, started("main", Some("t"), C1)).is_err());
        // A pass is not reopened, merge attempt or not.
        assert!(reopen(&m.fold, None, None, None).unwrap_err().0.contains("ended pass"));
    }

    /// A call that ran and gave `verdict`, a change with its commit.
    fn ran(m: &mut Mem, label: &str, op: Work, commit: &str, verdict: Verdict) {
        let step = open_call(&m.fold, &call(label, op), "t").unwrap();
        let (artifact, detail) = match op {
            Work::Change => ("commit", ResultDetail::Change(ChangeDetail { summary: "s".into(), question: None, result: "r".into() })),
            _ => {
                let finding = Finding { severity: Severity::Blocking, text: "t".into(), location: None, reviewer: None };
                let findings = if verdict == Verdict::Rejected { vec![finding] } else { vec![] };
                ("diff-findings", ResultDetail::Review(ReviewDetail { summary: "s".into(), findings, result: "r".into() }))
            }
        };
        let result = StepResult {
            block: label.into(),
            kind: step.kind,
            attempt: step.attempt,
            verdict,
            by: ResultBy::Mcp,
            reason: None,
            artifacts: vec![Artifact::at_snapshot(artifact, &Snapshot::of_only_repo(commit))],
            files: vec![ResultFile::of("r", b"")],
            detail,
        };
        m.apply(vec![EventData::StepOpened(step), EventData::StepResult(result)]).unwrap();
    }

    /// A build with the changes `one` at c1 and `two` at c2, a review of each.
    fn two_changes() -> Mem {
        let mut m = Mem::new();
        m.open("setup");
        m.apply(vec![EventData::StepResult(setup_ok())]).unwrap();
        ran(&mut m, "one", Work::Change, "c1", Verdict::Ok);
        ran(&mut m, "review", Work::Review, "c1", Verdict::Rejected);
        ran(&mut m, "two", Work::Change, "c2", Verdict::Ok);
        ran(&mut m, "review", Work::Review, "c2", Verdict::Ok);
        m
    }

    fn from(call: &str) -> Correction {
        Correction { from: Some(call.into()), refs: vec!["r".into()], ..Correction::default() }
    }

    #[test]
    fn a_rewind_leaves_what_the_kept_steps_say() {
        let mut m = two_changes();
        let before = m.fold.clone();
        m.apply(correct(&m.fold, &from("two"), None, None).unwrap()).unwrap();
        let f = &m.fold;
        assert_eq!(f.head, Some(Snapshot::of_only_repo("c1")));
        assert_eq!(f.steps.iter().map(|s| s.dropped).collect::<Vec<_>>(), [false, false, false, true, true]);
        assert_eq!((f.sessions, f.steps_opened, &f.attempts), (before.sessions, before.steps_opened, &before.attempts));
        assert_eq!(f.reviews.iter().map(|r| (r.attempt, r.verdict)).collect::<Vec<_>>(), [(1, Verdict::Rejected)]);
        assert_eq!(f.artifact("commit").unwrap().snapshot, Some(Snapshot::of_only_repo("c1")));
        assert_eq!(f.back.as_ref().unwrap().step, Some(4));
        // The use counts from the kept calls, the attempt goes on.
        let n = open_call(f, &call("two", Work::Change), "t").unwrap();
        assert_eq!((n.n, n.attempt, n.use_n, n.try_n), (6, 2, 1, 1));
        let ids: Vec<String> = outline(f).calls().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["setup", "one", "review"]);

        // Again behind the first change, whose review goes too; then nothing has judged anything.
        ran(&mut m, "two", Work::Change, "c3", Verdict::Ok);
        assert!(m.fold.back.is_none(), "a step opened");
        m.apply(correct(&m.fold, &from("one"), None, None).unwrap()).unwrap();
        assert_eq!((m.fold.head.clone(), m.fold.reviews.len()), (Some(Snapshot::of_only_repo("base")), 0));
        assert!(m.fold.steps[1..].iter().all(|s| s.dropped) && !m.fold.steps[0].dropped);
        let said = correct(&m.fold, &from("one"), None, None).unwrap_err().0;
        assert!(said.contains("has no call one to go back to; it has made none yet"), "{said}");
    }

    #[test]
    fn the_fold_takes_only_a_correction_that_fits() {
        let good = |m: &Mem| match correct(&m.fold, &from("two"), None, None).unwrap().remove(0) {
            EventData::Corrected(d) => d,
            other => panic!("{other:?}"),
        };
        let m = two_changes();
        let back = |change: &dyn Fn(&mut Back)| {
            let mut d = good(&m);
            change(d.back.as_mut().unwrap());
            d
        };
        let version = |version| ScriptVersion { version, file: "l.py".into(), sha256: "h2".into(), api: 1 };
        let c = |s: &str| Snapshot::of_only_repo(s);
        for (d, why) in [
            (Corrected::default(), "corrects nothing"),
            (Corrected { script: Some(version(1)), ..Corrected::default() }, "not a later one"),
            (back(&|b| b.was = c("c1")), "whose was is not the head"),
            (back(&|b| b.head = c("base")), "start of a call two"),
            (back(&|b| b.step = Some(5)), "start of a call two"),
            (back(&|b| b.call = Some("setup".into())), "start of a call setup"),
            (back(&|b| b.call = None), "a step and no call"),
            (back(&|b| (b.call, b.step) = (None, None)), "other than fail"),
        ] {
            let said = m.clone().apply(vec![EventData::Corrected(d)]).unwrap_err();
            assert!(said.contains(why), "{why}: {said}");
        }
        let mut open = m.clone();
        let d = good(&m);
        open.apply(vec![EventData::StepOpened(open_call(&m.fold, &call("three", Work::Change), "t").unwrap())]).unwrap();
        assert!(open.apply(vec![EventData::Corrected(d.clone())]).unwrap_err().contains("while step three is open"));
        // The guard closes such a step first.
        let events = correct(&open.fold, &from("two"), None, None).unwrap();
        assert!(matches!(&events[..2], [EventData::StepInterrupted(_), EventData::Corrected(_)]), "{events:?}");
    }

    /// `refs.saved`: only while the way back of a correction stands, and only new refs.
    #[test]
    fn refs_saved_later_belong_to_a_correction() {
        let mut m = two_changes();
        let names = |r: &[&str]| r.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        assert!(refs_saved(&m.fold, names(&["r2"])).is_err(), "no correction");
        m.apply(correct(&m.fold, &from("two"), None, None).unwrap()).unwrap();
        assert_eq!(m.fold.corrected_after, 5);
        assert_eq!(refs_saved(&m.fold, names(&["r"])).unwrap(), [], "the correction names it");
        let events = refs_saved(&m.fold, names(&["r", "r2", "r3"])).unwrap();
        assert_eq!(events, [EventData::RefsSaved(RefsSaved { step: 5, refs: names(&["r2", "r3"]) })]);
        for (step, refs) in [(4, names(&["r2"])), (5, vec![]), (5, names(&["r2", "r"]))] {
            assert!(m.clone().apply(vec![EventData::RefsSaved(RefsSaved { step, refs })]).is_err());
        }
        m.apply(events).unwrap();
        assert_eq!(refs_saved(&m.fold, names(&["r3"])).unwrap(), []);
        ran(&mut m, "two", Work::Change, "c3", Verdict::Ok);
        assert!(refs_saved(&m.fold, names(&["r4"])).is_err(), "a step opened");
    }

    fn reset_to(commit: &str) -> Call {
        let mut c = call("reset", Work::Reset);
        c.args.insert(SCRIPT.into(), serde_json::json!({"to": {MAIN_REPO: commit}}));
        c
    }

    fn reset_ok(attempt: u32, to: &str) -> StepResult {
        StepResult {
            block: "reset".into(),
            kind: BlockType::Op,
            attempt,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![],
            files: vec![],
            detail: ResultDetail::Reset(crate::event::ResetDetail { to: Snapshot::of_only_repo(to) }),
        }
    }

    /// Only an open reset step moves the head, once, from where it is to an earlier one.
    #[test]
    fn a_reset_moves_the_head_and_drops_no_call() {
        let c = |s: &str| Snapshot::of_only_repo(s);
        let names = |r: &[&str]| r.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let mut m = two_changes();
        for bad in ["c3", "c", ""] {
            assert!(open_call(&m.fold, &reset_to(bad), "t").is_err(), "{bad}");
        }
        let step = open_call(&m.fold, &reset_to("c1"), "t").unwrap();
        assert_eq!((step.kind, step.runs_as), (BlockType::Op, RunsAs::Command));
        let sref = StepRef { block: "reset".into(), attempt: 1 };
        assert!(set_head(&m.fold, &sref, &c("c1"), names(&["r"])).is_err(), "no step is open");
        m.apply(vec![EventData::StepOpened(step)]).unwrap();
        assert!(close_result(&m.fold, None, reset_ok(1, "c1")).unwrap_err().0.contains("not the head"));
        assert!(refs_saved(&m.fold, names(&["r2"])).is_err(), "before the head moved");
        let good = HeadSet { block: "reset".into(), attempt: 1, to: c("c1"), was: c("c2"), refs: names(&["r"]) };
        for (bad, why) in [
            (HeadSet { was: c("c1"), ..good.clone() }, "whose was is not the head"),
            (HeadSet { to: c("c2"), ..good.clone() }, "no earlier head"),
            (HeadSet { to: c("c3"), ..good.clone() }, "no earlier head"),
            (HeadSet { refs: vec![], ..good.clone() }, "without a new ref"),
            (HeadSet { attempt: 2, ..good.clone() }, "attempt 2"),
        ] {
            let said = m.clone().apply(vec![EventData::HeadSet(bad)]).unwrap_err();
            assert!(said.contains(why), "{why}: {said}");
        }
        let events = set_head(&m.fold, &sref, &c("c1"), names(&["r"])).unwrap();
        assert_eq!(events, [EventData::HeadSet(good.clone())]);
        let (before, reviews) = (m.fold.kept_steps().count(), m.fold.reviews.clone());
        m.apply(events).unwrap();
        assert_eq!(m.fold.head, Some(c("c1")));
        let again = HeadSet { to: c("base"), was: c("c1"), refs: names(&["r9"]), ..good };
        assert!(m.clone().apply(vec![EventData::HeadSet(again)]).unwrap_err().contains("cannot move the head"));
        assert_eq!(refs_saved(&m.fold, names(&["r"])).unwrap(), [], "named already");
        // Cut off, its way back is finished by the next driver: before its next try, not after it.
        let mut cut = m.clone();
        cut.apply(interrupt(&cut.fold, &sref, InterruptReason::DriverLost, None, None, 1).unwrap()).unwrap();
        assert!(cut.fold.reset_cut_off());
        cut.apply(refs_saved(&cut.fold, names(&["r", "r2"])).unwrap()).unwrap();
        cut.apply(vec![EventData::StepOpened(open_call(&cut.fold, &reset_to("c1"), "t").unwrap())]).unwrap();
        assert!(refs_saved(&cut.fold, names(&["r3"])).is_err(), "the next try moved nothing");
        cut.apply(close_result(&cut.fold, None, reset_ok(2, "c1")).unwrap()).unwrap();
        assert!(!cut.fold.reset_cut_off());
        m.apply(refs_saved(&m.fold, names(&["r", "r2"])).unwrap()).unwrap();
        m.apply(close_result(&m.fold, None, reset_ok(1, "c1")).unwrap()).unwrap();
        assert!(refs_saved(&m.fold, names(&["r3"])).is_err(), "the step is closed");
        assert_eq!((m.fold.kept_steps().count(), &m.fold.reviews), (before, &reviews));
        let last = m.fold.steps.last().unwrap();
        assert_eq!((last.before.clone(), last.after.clone()), (Some(c("c2")), Some(c("c1"))));
        // The review of c1 is the one that is reported, though that of c2 is newer.
        assert_eq!(m.fold.review_status(), crate::event::Review::Rejected);
        // Forward again, to a commit that is no ancestor; then back behind it all.
        assert!(open_call(&m.fold, &reset_to("c2"), "t").is_ok());
        m.apply(correct(&m.fold, &Correction { refs: names(&["r4"]), ..from("two") }, None, None).unwrap()).unwrap();
        assert_eq!(m.fold.head, Some(c("c1")));
        assert!(open_call(&m.fold, &reset_to("c2"), "t").is_err(), "only a dropped call had it");
        assert!(m.fold.recorded_head(&c("base")) && m.fold.recorded_head(&c("c1")));

        // No other step moves it.
        let mut other = Mem::set_up();
        other.open("implement");
        let forged = HeadSet { block: "implement".into(), attempt: 1, to: c("c1"), was: c("base"), refs: names(&["r"]) };
        assert!(other.apply(vec![EventData::HeadSet(forged)]).unwrap_err().contains("cannot move the head"));
    }

    /// A reset cut off after its `head.set` is finished or undone, never passed over.
    #[test]
    fn a_reset_that_moved_the_head_is_not_given_up() {
        let mut m = two_changes();
        let sref = StepRef { block: "reset".into(), attempt: 1 };
        m.apply(vec![EventData::StepOpened(open_call(&m.fold, &reset_to("c1"), "t").unwrap())]).unwrap();
        let lost = |m: &Mem| interrupt(&m.fold, &sref, InterruptReason::DriverLost, None, None, 90).unwrap();
        let mut before = m.clone();
        before.apply(lost(&m)).unwrap();
        assert!(open_call(&before.fold, &call("three", Work::Change), "t").is_ok(), "nothing moved yet");
        m.apply(set_head(&m.fold, &sref, &Snapshot::of_only_repo("c1"), vec!["r".into()]).unwrap()).unwrap();
        m.apply(lost(&m)).unwrap();
        let said = open_call(&m.fold, &call("three", Work::Change), "t").unwrap_err().0;
        assert!(said.contains("resume-build b-20261219 --from reset undoes it"), "{said}");
        for outcome in [Outcome::Pass, Outcome::Done] {
            assert!(matches!(rules::settle(&m.fold, Chosen::End(ending(outcome))), Ruled::Refuse(w) if w.contains("--from reset")));
        }
        let n = open_call(&m.fold, &reset_to("c1"), "t").unwrap();
        assert_eq!((n.use_n, n.try_n), (1, 2));
        m.apply(correct(&m.fold, &Correction { refs: vec!["r2".into()], ..from("reset") }, None, None).unwrap()).unwrap();
        assert_eq!(m.fold.head, Some(Snapshot::of_only_repo("c2")), "as before the call, not before its newest try");
        assert!(open_call(&m.fold, &call("three", Work::Change), "t").is_ok());
    }

    /// The result of an author step: its question when it is blocked, no artifact, head as it was.
    #[test]
    fn an_author_result_leaves_head_and_names_its_files() {
        let result = |m: &Mem, verdict, question: Option<&str>, artifacts| {
            let o = m.fold.open.as_ref().unwrap();
            StepResult {
                block: o.block.clone(),
                kind: o.kind,
                attempt: o.attempt,
                verdict,
                by: ResultBy::Mcp,
                reason: None,
                artifacts,
                files: vec![ResultFile::of("r", b""), ResultFile::of("steps/06-plan-a1/data.json", b"{}")],
                detail: ResultDetail::Author(AuthorDetail { summary: "s".into(), question: question.map(str::to_string), result: "r".into() }),
            }
        };
        let mut m = two_changes();
        m.apply(vec![EventData::StepOpened(open_call(&m.fold, &call("plan", Work::Author), "t").unwrap())]).unwrap();
        let commit = Artifact::at_snapshot("commit", &Snapshot::of_only_repo("c2"));
        for bad in [result(&m, Verdict::Ok, None, vec![commit]), result(&m, Verdict::Blocked, None, vec![]), result(&m, Verdict::Rejected, None, vec![])] {
            assert!(close_result(&m.fold, Some("t"), bad.clone()).is_err(), "{bad:?}");
        }
        let mut asks = m.clone();
        asks.apply(close_result(&m.fold, Some("t"), result(&m, Verdict::Blocked, Some("q"), vec![])).unwrap()).unwrap();
        let ok = result(&m, Verdict::Ok, None, vec![]);
        assert_eq!(ok.data_file().map(|f| f.path.as_str()), Some("steps/06-plan-a1/data.json"));
        m.apply(close_result(&m.fold, Some("t"), ok).unwrap()).unwrap();
        assert_eq!(m.fold.head, Some(Snapshot::of_only_repo("c2")));
    }

    /// The append of a correction cut after `corrected`: its answer and session limit are in the
    /// fold until a `reopened` takes them.
    #[test]
    fn a_correction_without_its_reopened_is_reopened_with_what_it_was_given() {
        let version = |version| ScriptVersion { version, file: "l.py".into(), sha256: "h2".into(), api: 1 };
        let script = |n| Correction { script: Some(version(n)), ..Correction::default() };
        let mut m = two_changes();
        m.fold.outcome = Some(Outcome::Blocked);
        m.fold.outcome_set = Some(OutcomeSet {
            outcome: Outcome::Blocked,
            verify: m.fold.verify_level(),
            review: m.fold.review_status(),
            origin: Some(crate::event::Origin { block: "two".into(), attempt: Some(1), verdict: Some(Verdict::Blocked), reason: None }),
            limit_kind: None,
            question: Some("Which port?".into()),
            snapshot: Snapshot::of_only_repo("c2"),
            by: OutcomeBy::Driver,
            after: None,
        });
        let whole = correct(&m.fold, &script(2), Some("8080"), Some(30)).unwrap();
        assert_eq!(whole.len(), 2);
        let mut cut = m.clone();
        cut.apply(whole[..1].to_vec()).unwrap();
        assert_eq!(cut.fold.outcome, Some(Outcome::Blocked));
        assert_eq!(reopen(&cut.fold, None, None, None).unwrap(), whole[1..]);
        // What is given now goes before it.
        let other = reopen(&cut.fold, Some("9090"), None, None).unwrap();
        assert!(matches!(&other[..], [EventData::Reopened(r)] if r.answer.as_deref() == Some("9090") && r.max_sessions == Some(30)));
        // Another correction takes it over; one that drops the question only the limit.
        let next = correct(&cut.fold, &script(3), None, None).unwrap();
        assert_eq!(next[1..], whole[1..]);
        assert!(matches!(&next[0], EventData::Corrected(c) if c.answer.as_deref() == Some("8080") && c.max_sessions == Some(30)));
        let next = correct(&cut.fold, &from("two"), None, None).unwrap();
        assert!(
            matches!(&next[..], [EventData::Corrected(c), EventData::Reopened(r)] if c.answer.is_none() && r.answer.is_none() && r.max_sessions == Some(30))
        );
        // Taken once.
        cut.apply(whole[1..].to_vec()).unwrap();
        assert_eq!((cut.fold.max_sessions, &cut.fold.given_answer, cut.fold.given_max_sessions), (Some(30), &None, None));
        // No question, no answer.
        let stray = Corrected { keep_changed: true, answer: Some("8080".into()), ..Corrected::default() };
        assert!(two_changes().apply(vec![EventData::Corrected(stray)]).unwrap_err().contains("no question waits for"));
        assert!(correct(&two_changes().fold, &script(2), Some("8080"), None).unwrap_err().0.contains("has no question to answer"));
    }

    #[test]
    fn a_driver_names_its_tool_only_when_the_build_has_another() {
        let me = ProcessFacts { pid: 1, started: "s".into(), host: "h".into() };
        let fold = two_changes().fold;
        for (tool, want) in [("t", None), ("t (abcdef0)", Some("t (abcdef0)"))] {
            let ev = driver_started(&fold, &me, vec![], tool).unwrap();
            assert!(matches!(&ev[..], [EventData::DriverStarted(d)] if d.tool.as_deref() == want), "{ev:?}");
        }
    }

    #[test]
    fn a_result_is_kept_only_while_the_option_is_in_force() {
        let mut m = two_changes();
        let version = ScriptVersion { version: 2, file: "l.py".into(), sha256: "h2".into(), api: 1 };
        let kept =
            |call: &str, step: u32, script: &str| CallKept { call: call.into(), step, args_sha256: "a".into(), script: script.into(), file: "l.py".into() };
        assert!(calls_kept(&m.fold, vec![kept("one", 2, "h2")]).is_err());
        let c = Correction { script: Some(version.clone()), keep_changed: true, ..Correction::default() };
        m.apply(correct(&m.fold, &c, None, None).unwrap()).unwrap();
        assert!(m.fold.waives && m.fold.back.is_none());
        let of_another_file = CallKept { file: "other.py".into(), ..kept("one", 2, "h2") };
        for wrong in [kept("one", 4, "h2"), kept("two", 2, "h2"), kept("one", 2, "h1"), of_another_file] {
            assert!(calls_kept(&m.fold, vec![wrong.clone()]).is_err(), "{wrong:?}");
            assert!(m.clone().apply(vec![EventData::CallKept(wrong)]).is_err());
        }
        m.apply(calls_kept(&m.fold, vec![kept("one", 2, "h2")]).unwrap()).unwrap();
        assert_eq!(outline(&m.fold).finished[1].kept, [kept("one", 2, "h2")]);
        // Another version without the option ends it, and so does the next step.
        let mut other = m.clone();
        let third = Correction { script: Some(ScriptVersion { version: 3, ..version }), ..Correction::default() };
        other.apply(correct(&m.fold, &third, None, None).unwrap()).unwrap();
        assert!(!other.fold.waives);
        ran(&mut m, "three", Work::Change, "c3", Verdict::Ok);
        assert!(calls_kept(&m.fold, vec![kept("one", 2, "h2")]).is_err());
    }

    /// The result of a command: its commit, if it made one, and `ok` exactly with exit code 0 in time.
    #[test]
    fn a_command_is_ok_exactly_when_it_exited_with_0_in_time() {
        let result = |verdict, exit, timed_out, commit: Option<&str>| StepResult {
            block: "update".into(),
            kind: BlockType::Op,
            attempt: 1,
            verdict,
            by: ResultBy::Driver,
            reason: None,
            artifacts: commit.iter().map(|c| Artifact::at_snapshot("commit", &Snapshot::of_only_repo(c))).collect(),
            files: vec![ResultFile::of("r", b"")],
            detail: ResultDetail::Run(RunDetail { exit: Some(exit), signal: None, timed_out, run_id: "i".into(), receipt: "r".into() }),
        };
        let mut m = two_changes();
        m.apply(vec![EventData::StepOpened(open_call(&m.fold, &call("update", Work::Run), "t").unwrap())]).unwrap();
        for bad in [result(Verdict::Ok, 1, false, None), result(Verdict::Ok, 0, true, None), result(Verdict::Rejected, 0, false, None)] {
            assert!(close_result(&m.fold, None, bad.clone()).unwrap_err().0.contains("exactly when the command exited with 0 in time"), "{bad:?}");
            assert!(fold_rejects(&m, vec![EventData::StepResult(bad)]));
        }
        for (good, head) in
            [(result(Verdict::Ok, 0, false, Some("c3")), "c3"), (result(Verdict::Ok, 0, false, None), "c2"), (result(Verdict::Rejected, 3, false, None), "c2")]
        {
            let mut m = m.clone();
            m.apply(close_result(&m.fold, None, good).unwrap()).unwrap();
            assert_eq!((m.fold.head.clone(), m.fold.sessions), (Some(Snapshot::of_only_repo(head)), 0));
        }
    }

    /// Only a correction continues a build that ended `fail` after its setup, and one that corrects
    /// what failed.
    #[test]
    fn a_failed_build_names_the_corrections_that_continue_it() {
        let failed = |mut m: Mem| {
            let e = m.ending().unwrap_or_else(|| ending(Outcome::Fail));
            m.apply(admit_ending(&m.fold, &e, "t").unwrap()).unwrap();
            m.apply(close_result(&m.fold, None, record_ok(Outcome::Fail)).unwrap()).unwrap();
            m.apply(set_outcome(&m.fold).unwrap()).unwrap();
            m
        };
        let keep = Correction { keep_changed: true, ..Correction::default() };
        let script = Correction { script: Some(ScriptVersion { version: 2, file: "l.py".into(), sha256: "h2".into(), api: 1 }), ..Correction::default() };
        let m = failed(two_changes());
        let said = reopen(&m.fold, None, None, None).unwrap_err().0;
        assert!(said.contains("ended fail; resume-build continues only") && said.contains("--script FILE.py, or from an earlier call"), "{said}");
        assert!(correct(&m.fold, &keep, None, None).unwrap_err().0.contains("goes on only with --script FILE.py or --from CALL"));
        for c in [script.clone(), from("two")] {
            let mut m = m.clone();
            m.apply(correct(&m.fold, &c, None, None).unwrap()).unwrap();
            assert_eq!((m.fold.outcome, m.fold.ending.as_ref()), (None, None));
        }

        let mut m = Mem::new();
        m.open("setup");
        let broken = StepResult { verdict: Verdict::Failed, reason: Some("no worktree".into()), ..setup_ok() };
        m.apply(close_result(&m.fold, None, broken).unwrap()).unwrap();
        let m = failed(m);
        let said = reopen(&m.fold, None, None, None).unwrap_err().0;
        assert!(said.contains("ended fail") && !said.contains("--script"), "{said}");
        assert!(correct(&m.fold, &script, None, None).unwrap_err().0.contains("failed in its setup"));
    }

    /// `--keep-changed` without another version is for the one in force, the build's first here,
    /// and stands until another version comes without it.
    #[test]
    fn a_result_is_kept_for_the_first_version_too() {
        let mut m = two_changes();
        let kept = |script: &str| CallKept { call: "one".into(), step: 2, args_sha256: "a".into(), script: script.into(), file: "l.py".into() };
        assert_eq!((m.fold.script_sha256().map(String::as_str), m.fold.script_file(), m.fold.script_version()), (Some("h"), Some("l.py"), 1));
        m.apply(correct(&m.fold, &Correction { keep_changed: true, ..Correction::default() }, None, None).unwrap()).unwrap();
        assert!(calls_kept(&m.fold, vec![kept("h2")]).is_err());
        m.apply(calls_kept(&m.fold, vec![kept("h")]).unwrap()).unwrap();
        m.apply(correct(&m.fold, &from("two"), None, None).unwrap()).unwrap();
        assert!(m.fold.waives, "a correction of something else leaves it");
    }

    /// The log of an older build is read, but no build without a script is made any more.
    #[test]
    fn a_build_is_not_created_without_a_script() {
        let older = Fold::of(&testutil::older_events()).unwrap().build.unwrap();
        assert!(older.script.is_none());
        assert_eq!(create(&Fold::default(), older).unwrap_err().0, "a build needs a lane script");
        let without = BuildCreated { script: None, ..testutil::created("b") };
        assert!(create(&Fold::default(), without).is_err());
        assert!(create(&Fold::default(), testutil::created("b")).is_ok());
    }
}
