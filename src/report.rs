//! The final-line object and the outcome exit codes, as pure functions of the fold
//! (contract section 1). Printing, `--json` and the human form belong to the commands.

use std::path::Path;

use serde::Serialize;

use crate::event::{
    AgentCopy, BuildCreated, Corrected, DriverStarted, Event, EventData, GateReason, LimitKind, MergeEnded, Outcome, ScriptStopped, SelectedVerdict,
    StepOpened, UsageStop, Verdict, VerifyLevel, finding_counts,
};
use crate::fold::{Fold, MergeStatus};
use crate::history::call_id;
use crate::layout::{BuildPaths, CALL, Layout};
use crate::sha256;
use crate::util::parse_rfc3339_ms;
use crate::work::Work;

/// Version of the final-line object's shape.
pub const FINAL_LINE_SCHEMA: u32 = 1;

/// `paths` of the final line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Paths {
    pub design: Option<String>,
    pub contract: Option<String>,
    pub handoff: Option<String>,
}

/// `findings` of the final line: the counts of the newest review step that judged a
/// commit (M2 contract section 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FindingCounts {
    pub blocking: u32,
    pub minor: u32,
}

/// `selecting` of the final line: how many runs of selected entries the closed checks of the build
/// have, those a correction dropped included, and how many gave each kind of answer. The six
/// counts add up to `runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Selecting {
    pub runs: u32,
    pub pass: u32,
    pub fail: u32,
    pub partial: u32,
    pub unavailable: u32,
    /// The command was broken.
    pub error: u32,
    /// It changed the worktree, whatever it answered.
    pub worktree_changed: u32,
    /// Why runs were `unavailable` or an `error`, each word once.
    #[serde(skip)]
    pub reasons: Vec<&'static str>,
}

impl Selecting {
    fn of(fold: &Fold) -> Option<Selecting> {
        let mut n = Selecting::default();
        for g in fold.steps.iter().filter(|s| s.result.is_some()).flat_map(|s| &s.gates).filter(|g| g.is_selected()) {
            n.runs += 1;
            let verdict = g.selected.as_ref().and_then(|s| s.verdict);
            let why = match (verdict, g.reason) {
                (Some(SelectedVerdict::Pass), _) => {
                    n.pass += 1;
                    None
                }
                (Some(SelectedVerdict::Fail), _) => {
                    n.fail += 1;
                    None
                }
                (Some(SelectedVerdict::Partial), _) => {
                    n.partial += 1;
                    None
                }
                (Some(SelectedVerdict::Unavailable), _) => {
                    n.unavailable += 1;
                    Some("unavailable")
                }
                (None, Some(GateReason::WorktreeChanged)) => {
                    n.worktree_changed += 1;
                    None
                }
                (None, reason) => {
                    n.error += 1;
                    Some(reason.map_or("error", GateReason::as_str))
                }
            };
            if let Some(why) = why.filter(|w| !n.reasons.contains(w)) {
                n.reasons.push(why);
            }
        }
        (n.runs > 0).then_some(n)
    }

    /// `no result in <k> of <n> runs (<reasons>)`, when a run was `unavailable` or broken.
    pub fn human(&self) -> Option<String> {
        let none = self.unavailable + self.error;
        (none > 0).then(|| format!("no result in {none} of {} runs ({})", self.runs, self.reasons.join(", ")))
    }
}

/// `merge_tests` of the final line when the merge ran tests: the newest `merge.tested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeTests {
    /// The rebased commit, which a merge made the second parent of `merge_commit`.
    pub commit: String,
    /// `ok` or `failed`.
    pub verdict: Verdict,
    /// Why they failed: the reason of the entry that decided (`exit`, `timeout`,
    /// `worktree-changed`, ...), else what was wrong without one.
    pub reason: Option<String>,
    /// The digest, else the output, of the last entry of a failed run.
    pub out: Option<String>,
    /// How often the target moved during the tests of the attempt.
    pub moved: usize,
}

impl MergeTests {
    /// None without anything to say, `Some(None)` when a rebased commit was merged untested.
    fn of(fold: &Fold, build: &Path) -> Option<Option<MergeTests>> {
        let m = fold.merge.as_ref()?;
        if m.merged_untested().is_some() {
            return Some(None);
        }
        let t = m.tested.last()?;
        let out = t.output().map(|p| build.join(p).to_string_lossy().into_owned());
        Some(Some(MergeTests { commit: t.commit.clone(), verdict: t.verdict, reason: t.why(), out, moved: m.moved.len() }))
    }

    /// `<verdict> @ <short commit>`, why it failed in brackets, where the output of a failure is, and the moves of the target.
    pub fn human(&self) -> String {
        let why = self.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
        let see = self.out.as_ref().map(|p| format!(" see {p}")).unwrap_or_default();
        let moved = if self.moved > 0 { format!(" target moved {}", times(self.moved)) } else { String::new() };
        format!("{} @ {}{why}{see}{moved}", self.verdict, self.commit.get(..12).unwrap_or(&self.commit))
    }
}

/// `1 time`, `2 times`.
pub fn times(n: usize) -> String {
    format!("{n} time{}", if n == 1 { "" } else { "s" })
}

/// The final line (`--json` form), field order as in contract section 1; M2 adds
/// `commit` and `findings` (M2 contract section 1, task 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FinalLine {
    pub schema: u32,
    pub build: String,
    pub state: &'static str,
    pub outcome: Option<Outcome>,
    pub lane: String,
    pub verify: VerifyLevel,
    /// What the selected `[[tests]]` entries answered; null when no closed check ran one.
    pub selecting: Option<Selecting>,
    pub review: &'static str,
    pub branch: String,
    /// The branch's commit as the log knows it (the base commit, then the newest accepted
    /// commit); null until the setup step created the branch.
    pub commit: Option<String>,
    /// `none` when a build that reviews first ended without a full test run on `commit`
    /// ([`Fold::head_untested`]); the key is there only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_tests: Option<&'static str>,
    pub target: String,
    /// The merge status (M2.1): `none`, `attempting`, `merged`, `merged-rebased` or
    /// `not-merged`.
    pub merge: &'static str,
    /// The commit the target got from the merge; null unless `merged` or
    /// `merged-rebased` (Output).
    pub merge_commit: Option<String>,
    /// The newest tests of the merge on a rebased commit, `Some(None)` (null) when one was merged
    /// that did not pass any; the key is there only in these two cases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_tests: Option<Option<MergeTests>>,
    pub holds: Vec<String>,
    pub question: Option<String>,
    pub limit_kind: Option<LimitKind>,
    /// Which runtime is at its usage limit, the CLI's message and the reset time; none
    /// unless `limit_kind` is `usage`. [`Printed`] writes it, as the last key.
    #[serde(skip)]
    pub usage_limit: Option<UsageStop>,
    /// Null until a review step judged a commit.
    pub findings: Option<FindingCounts>,
    pub step: Option<String>,
    pub paths: Paths,
    pub next: Vec<String>,
}

/// The final line as `--json` prints it: the keys of [`FinalLine`], then `usage_limit`,
/// null unless the build stopped at the usage limit.
#[derive(Debug, Serialize)]
pub struct Printed<'a> {
    #[serde(flatten)]
    line: &'a FinalLine,
    usage_limit: Option<&'a UsageStop>,
}

impl FinalLine {
    /// The final line for a folded build. `driver_running` is the result of probing
    /// `driver.lock` (held by a driver). `None` before `build.created`.
    pub fn of(fold: &Fold, driver_running: bool) -> Option<FinalLine> {
        let b = fold.build.as_ref()?;
        let state = if driver_running {
            "running"
        } else if fold.outcome == Some(Outcome::Cancelled) {
            "closed"
        } else {
            "stopped"
        };
        let set = fold.outcome_set.as_ref();
        let question = set.filter(|s| s.outcome == Outcome::Blocked).and_then(|s| s.question.clone());
        let limit_kind = set.filter(|s| s.outcome == Outcome::Limit).and_then(|s| s.limit_kind);
        let usage_limit = (limit_kind == Some(LimitKind::Usage)).then(|| fold.usage_stop().unwrap_or_default());
        // The stub handoff exists once the record step has closed `ok` (no step closes
        // after the record step, so it is the newest closed one).
        let record_ok = fold.record_closed && fold.last_closed.as_ref().and_then(|b| fold.last_close.get(b)).is_some_and(|how| how == "ok");
        let dir = Layout::new(&b.state_root).build(&b.id).dir;
        // A file artifact's path is relative to the build folder.
        let file = |kind: &str| fold.artifact(kind)?.path.as_ref().map(|p| dir.join(p).to_string_lossy().into_owned());
        let handoff = file("handoff").filter(|_| record_ok);
        let design = file("note");
        let repo = b.only_repo();
        let next = if state == "stopped" { next_commands(fold, &b.id, &repo.branch) } else { vec![] };
        Some(FinalLine {
            schema: FINAL_LINE_SCHEMA,
            build: b.id.clone(),
            state,
            outcome: fold.outcome,
            lane: b.lane.clone(),
            verify: fold.verify_level(),
            selecting: Selecting::of(fold),
            // The recorded outcome's review status, else the build's so far (M2 task 3).
            review: set.map_or_else(|| fold.review_status(), |s| s.review).as_str(),
            branch: repo.branch.clone(),
            commit: fold.head.as_ref().filter(|_| fold.setup_ok).map(|h| h.only_commit().to_string()),
            head_tests: fold.head_untested().then_some("none"),
            target: repo.target.clone(),
            merge: fold.merge_status().as_str(),
            merge_commit: fold.merge.as_ref().and_then(|m| m.ended.as_ref()).filter(|e| e.merged).and_then(|e| e.commit.clone()),
            merge_tests: MergeTests::of(fold, &dir),
            holds: vec![],
            question,
            limit_kind,
            usage_limit,
            findings: fold.findings().map(|(blocking, minor)| FindingCounts { blocking, minor }),
            step: fold.step_block().map(str::to_string),
            paths: Paths { design, contract: None, handoff },
            next,
        })
    }

    /// The object as one JSON line (without newline).
    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.printed()).expect("final line serialises")
    }

    /// What `--json` prints.
    pub fn printed(&self) -> Printed<'_> {
        Printed { line: self, usage_limit: self.usage_limit.as_ref() }
    }
}

/// The `next:` commands of a stopped build (M2 contract section 1, task 5): an unfinished
/// merge attempt the `resume-build` that reconciles it (M2.1); `pass` nothing once merged
/// or when its newest merge tests failed, else `git merge <branch>`; `blocked` the exact `resume-build` with an
/// answer; no outcome the exact `resume-build` that continues it; `limit` `time` or `usage` the `resume-build`
/// that continues it, then `cancel-build`, and so `limit` `sessions` with
/// `--max-sessions`; `done` nothing; `fail` and other limits `cancel-build`. A build of an older
/// lanefactory with a TOML lane has nothing but the `git merge` of a pass.
pub fn next_commands(fold: &Fold, id: &str, branch: &str) -> Vec<String> {
    // An older lanefactory's build of a TOML lane: `resume-build` and `cancel-build` refuse it.
    if fold.build.as_ref().is_some_and(|b| b.script.is_none()) && (fold.merge_open() || fold.outcome != Some(Outcome::Pass)) {
        return vec![];
    }
    if fold.merge_open() {
        return vec![format!("lanefactory resume-build {id}")];
    }
    if fold.resumable_limit() {
        return vec![format!("lanefactory resume-build {id}"), format!("lanefactory cancel-build {id}")];
    }
    // A correction that a crash cut off has the answer or the limit already.
    if fold.session_limited() && fold.given_max_sessions.is_none() {
        return vec![format!("lanefactory resume-build {id} --max-sessions N"), format!("lanefactory cancel-build {id}")];
    }
    let cmd = match fold.outcome {
        Some(Outcome::Pass) if matches!(fold.merge_status(), MergeStatus::Merged | MergeStatus::MergedRebased) => return vec![],
        Some(Outcome::Pass) if fold.merge.as_ref().and_then(|m| m.tested.last()).is_some_and(|t| t.verdict != Verdict::Ok) => return vec![],
        Some(Outcome::Pass) => format!("git merge {branch}"),
        Some(Outcome::Blocked | Outcome::Limit) if fold.given_answer.is_some() || fold.session_limited() => format!("lanefactory resume-build {id}"),
        Some(Outcome::Blocked) => format!("lanefactory resume-build {id} --answer \"…\""),
        None => format!("lanefactory resume-build {id}"),
        Some(Outcome::Fail) | Some(Outcome::Limit) => format!("lanefactory cancel-build {id}"),
        Some(Outcome::Cancelled | Outcome::Done) => return vec![],
    };
    vec![cmd]
}

/// `start-build`'s exit code for a recorded outcome: `pass` and `done` 0, `fail` 1, `blocked`
/// 3, `limit` 4. `None` for no outcome or `cancelled` (the caller decides: 130 or an error).
/// [`exit_code`] knows the `done` that is 5.
pub fn start_build_exit(outcome: Option<Outcome>) -> Option<i32> {
    match outcome? {
        Outcome::Pass | Outcome::Done => Some(0),
        Outcome::Fail => Some(1),
        Outcome::Blocked => Some(3),
        Outcome::Limit => Some(4),
        Outcome::Cancelled => None,
    }
}

/// The exit code of a folded build: 5 for a `done` whose commit the newest check or a review
/// rejected ([`Fold::rejected_at_head`]), else [`start_build_exit`].
pub fn exit_code(fold: &Fold) -> Option<i32> {
    match fold.outcome {
        Some(Outcome::Done) if fold.rejected_at_head() => Some(5),
        o => start_build_exit(o),
    }
}

/// One step of a build for `show-build` (M2 contract section 1, task 6): its block and
/// attempt, how it ended and how long it took.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepLine {
    pub block: String,
    pub attempt: u32,
    /// The `step.result` verdict, `interrupted` for a `step.interrupted`, null while the
    /// step is open.
    pub verdict: Option<String>,
    /// The `step.result` `reason`, or the interruption's reason.
    pub reason: Option<String>,
    /// Seconds from `step.opened` to the event that closed the step (three decimals);
    /// null while it is open.
    pub seconds: Option<f64>,
    /// The reviewers of a review step with several, in the step's order; written only then.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<ReviewerLine>,
    /// The agent file whose text the step's session got, in a step without several reviewers;
    /// written only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The call the step is a try of; none, and not written, in a build without a script.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub call: Option<CallLine>,
    /// A correction dropped the step; written only then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
    /// A corrected script asked for the finished call with other arguments, and its result was
    /// kept; written only then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub kept: bool,
    /// Where a reset that moved the head went; written only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<ResetLine>,
}

/// What a `head.set` did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResetLine {
    pub head: String,
    /// The head it left.
    pub was: String,
    /// The refs that keep it and what else was left behind.
    pub refs: Vec<String>,
}

impl ResetLine {
    /// `head <commit>, was <commit>; kept as <refs>`.
    pub fn human(&self) -> String {
        format!("head {}, was {}; kept as {}", self.head, self.was, self.refs.join(", "))
    }
}

/// The call of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallLine {
    /// The call id: the label, `#n` from its second use on.
    pub call: String,
    pub op: &'static str,
    /// Where the script asks for it, `file:line`; null for a step of the engine.
    pub line: Option<String>,
    /// Which try of the call the step is.
    #[serde(skip)]
    pub try_n: u32,
}

/// One reviewer of a review step with several: its session and its review. The session's
/// fields are null until it started, the review's without a recorded result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewerLine {
    pub name: String,
    pub runtime: Option<String>,
    pub model: Option<String>,
    pub pid: Option<u32>,
    pub verdict: Option<String>,
    pub findings: Option<FindingCounts>,
    /// The agent file whose text its session got; written only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl ReviewerLine {
    /// `<name> (<runtime> <model>, pid <pid>[, agent <path>]): <verdict>, <n> blocking, <n>
    /// minor`, or `no session` and `no result` for what is missing.
    pub fn human(&self) -> String {
        let session = match (&self.runtime, &self.model, self.pid) {
            (Some(r), Some(m), Some(pid)) => {
                let agent = self.agent.as_ref().map(|a| format!(", agent {a}")).unwrap_or_default();
                format!("{r} {m}, pid {pid}{agent}")
            }
            _ => "no session".to_string(),
        };
        let result = match (&self.verdict, self.findings) {
            (Some(v), Some(n)) => format!("{v}, {} blocking, {} minor", n.blocking, n.minor),
            _ => "no result".to_string(),
        };
        format!("{} ({session}): {result}", self.name)
    }
}

/// The line of the reviewer `name` in the newest step, whose sessions and reviews come before
/// the next step opens.
fn reviewer<'a>(steps: &'a mut [(StepLine, String)], name: Option<&str>) -> Option<&'a mut ReviewerLine> {
    let name = name?;
    steps.last_mut()?.0.reviewers.iter_mut().find(|r| r.name == name)
}

/// [`steps`] with what the fold of the same events says of them: dropped by a correction, or
/// kept with other arguments for the version of the script in force.
pub fn steps_of(fold: &Fold, events: &[Event]) -> Vec<StepLine> {
    let mut lines = steps(events);
    for (line, fact) in lines.iter_mut().zip(&fold.steps) {
        (line.dropped, line.kept) = (fact.dropped, fact.kept.iter().any(|k| fold.in_force(k)));
    }
    lines
}

/// The steps of a build's events in the order they opened.
pub fn steps(events: &[Event]) -> Vec<StepLine> {
    let mut out: Vec<(StepLine, String)> = Vec::new();
    let script = events.iter().any(|e| matches!(&e.data, EventData::BuildCreated(b) if b.script.is_some()));
    let close = |out: &mut Vec<(StepLine, String)>, block: &str, attempt: u32, verdict: &str, reason: Option<String>, ts: &str| {
        if let Some((s, opened)) = out.iter_mut().rev().find(|(s, _)| s.block == block && s.attempt == attempt) {
            s.verdict = Some(verdict.to_string());
            s.reason = reason;
            s.seconds = parse_rfc3339_ms(opened).zip(parse_rfc3339_ms(ts)).map(|(a, b)| (b - a) as f64 / 1000.0);
        }
    };
    // Refs saved while a correction stands are its own ([`corrections`]).
    let mut corrected = false;
    for e in events {
        match &e.data {
            EventData::Corrected(_) => corrected = true,
            EventData::StepOpened(d) => {
                corrected = false;
                let reviewers = d.reviewers.iter().map(|r| ReviewerLine { name: r.clone(), ..Default::default() }).collect();
                let call = script.then(|| CallLine { call: call_id(&d.block, d.use_n), op: d.op.as_str(), line: d.line.clone(), try_n: d.try_n });
                let line = StepLine {
                    block: d.block.clone(),
                    attempt: d.attempt,
                    verdict: None,
                    reason: None,
                    seconds: None,
                    reviewers,
                    agent: None,
                    call,
                    dropped: false,
                    kept: false,
                    reset: None,
                };
                out.push((line, e.ts.clone()));
            }
            EventData::SessionStarted(d) => {
                if let Some(r) = reviewer(&mut out, d.reviewer.as_deref()) {
                    r.runtime = Some(d.runtime.to_string());
                    r.model = Some(d.model.clone());
                    r.pid = Some(d.pid);
                    r.agent = d.agent.clone();
                } else if let Some((s, _)) = out.last_mut() {
                    s.agent = d.agent.clone();
                }
            }
            EventData::ReviewRecorded(d) => {
                if let Some(r) = reviewer(&mut out, Some(&d.reviewer)) {
                    let (blocking, minor) = finding_counts(&d.findings);
                    r.verdict = Some(d.verdict.to_string());
                    r.findings = Some(FindingCounts { blocking, minor });
                }
            }
            EventData::HeadSet(d) => {
                if let Some((s, _)) = out.last_mut() {
                    let (head, was) = (d.to.only_commit().to_string(), d.was.only_commit().to_string());
                    s.reset = Some(ResetLine { head, was, refs: d.refs.clone() });
                }
            }
            EventData::RefsSaved(d) => {
                // Of the open reset, or of one that was cut off.
                if let Some(r) = out.iter_mut().rev().find_map(|(s, _)| s.reset.as_mut()).filter(|_| !corrected) {
                    r.refs.extend(d.refs.iter().cloned());
                }
            }
            EventData::StepResult(r) => close(&mut out, &r.block, r.attempt, r.verdict.as_str(), r.reason.clone(), &e.ts),
            EventData::StepInterrupted(r) => close(&mut out, &r.block, r.attempt, "interrupted", Some(r.reason.as_str().to_string()), &e.ts),
            _ => {}
        }
    }
    out.into_iter().map(|(s, _)| s).collect()
}

/// The request that ended a build, `finish`, `done` or `fail`: its id and operation, from
/// the `call.json` of the record step `s`. None for an ending of the engine's own.
pub fn ending_request(paths: &BuildPaths, s: &StepOpened) -> Result<Option<(String, String)>, String> {
    let path = paths.resolve(&s.dir).join(CALL);
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if sha256::hex(&bytes) != s.args_sha256 {
        return Err(format!("{} does not match the SHA-256 in the log", path.display()));
    }
    let args: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(args["call"].as_str().zip(args["op"].as_str()).map(|(c, o)| (c.to_string(), o.to_string())))
}

/// How a build ended: the admitted outcome and the request of the script that asked
/// for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EndedLine {
    pub outcome: Outcome,
    /// The id of the request, with its scopes, and its operation; null for an ending of the
    /// engine's own (a limit, a question) and when the record step's `call.json` is not as
    /// the log has it.
    pub call: Option<String>,
    pub op: Option<String>,
    /// Where the script asks for it, `file:line`.
    pub line: Option<String>,
    /// Why it failed; null for another outcome.
    pub reason: Option<String>,
}

/// One correction, from its `corrected`; what it did not do is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CorrectionLine {
    /// The version that came into force, and its lane file.
    pub version: Option<u32>,
    pub file: Option<String>,
    /// The first dropped call.
    pub from: Option<String>,
    /// The head it went back to, and the one before.
    pub head: Option<String>,
    pub was: Option<String>,
    /// The refs that keep what was left behind.
    pub refs: Vec<String>,
    pub keep_changed: bool,
    /// The calls whose results were kept with other arguments, until the next correction.
    pub kept: Vec<String>,
}

impl CorrectionLine {
    fn of(d: &Corrected) -> CorrectionLine {
        let back = d.back.as_ref();
        CorrectionLine {
            version: d.script.as_ref().map(|s| s.version),
            file: d.script.as_ref().map(|s| s.file.clone()),
            from: back.and_then(|b| b.call.clone()),
            head: back.map(|b| b.head.only_commit().to_string()),
            was: back.map(|b| b.was.only_commit().to_string()),
            refs: back.map(|b| b.refs.clone()).unwrap_or_default(),
            keep_changed: d.keep_changed,
            kept: vec![],
        }
    }

    /// `version <n> (<file>); from <call>, head <commit>, was <commit>; work kept as <refs>;
    /// changed calls keep their results: <calls>`, without what the correction did not do.
    pub fn human(&self) -> String {
        let mut parts = vec![];
        if let (Some(v), Some(f)) = (self.version, &self.file) {
            parts.push(format!("version {v} ({f})"));
        }
        if let (Some(head), Some(was)) = (&self.head, &self.was) {
            parts.push(match &self.from {
                Some(call) => format!("from {call}, head {head}, was {was}"),
                None => format!("the ending taken back, head {head}"),
            });
        }
        if !self.refs.is_empty() {
            parts.push(format!("work kept as {}", self.refs.join(", ")));
        }
        if self.keep_changed {
            let kept = if self.kept.is_empty() { "none so far".to_string() } else { self.kept.join(", ") };
            parts.push(format!("changed calls keep their results: {kept}"));
        }
        parts.join("; ")
    }
}

/// The corrections of a build in their order.
pub fn corrections(events: &[Event]) -> Vec<CorrectionLine> {
    let mut out: Vec<CorrectionLine> = vec![];
    // Refs saved once a step opened are those of a reset.
    let mut stands = false;
    for e in events {
        match &e.data {
            EventData::Corrected(_) => stands = true,
            EventData::StepOpened(_) => stands = false,
            _ => {}
        }
        match (&e.data, out.last_mut()) {
            (EventData::Corrected(d), _) => out.push(CorrectionLine::of(d)),
            (EventData::CallKept(k), Some(c)) => c.kept.push(k.call.clone()),
            (EventData::RefsSaved(s), Some(c)) if stands => c.refs.extend(s.refs.iter().cloned()),
            _ => {}
        }
    }
    out
}

/// Which lanefactory ran a build, for `show-build` and the handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLine {
    /// The one that created it.
    pub tool: String,
    /// The others that went on with it, each once, in the order of the log: as its driver, or by
    /// ending the merge attempt a dead driver left open.
    pub resumed_with: Vec<String>,
}

impl ToolLine {
    pub fn of(build: &BuildCreated, events: &[Event]) -> ToolLine {
        let mut resumed_with: Vec<String> = Vec::new();
        for e in events {
            if let EventData::DriverStarted(DriverStarted { tool: Some(t), .. }) | EventData::MergeEnded(MergeEnded { tool: Some(t), .. }) = &e.data
                && !resumed_with.contains(t)
            {
                resumed_with.push(t.clone());
            }
        }
        ToolLine { tool: build.tool.clone(), resumed_with }
    }

    /// `lanefactory: <tool>[; resumed with <text>, ...]`, without newline.
    pub fn human(&self) -> String {
        let resumed = if self.resumed_with.is_empty() { String::new() } else { format!("; resumed with {}", self.resumed_with.join(", ")) };
        format!("lanefactory: {}{resumed}", self.tool)
    }
}

/// The `agent:` lines of `show-build`, one per agent file: `agent: <path>[ (left out: ...)]`.
pub fn human_agents(agents: &[AgentCopy]) -> String {
    let left_out = |a: &AgentCopy| if a.left_out.is_empty() { String::new() } else { format!(" (left out: {})", a.left_out.join(", ")) };
    agents.iter().map(|a| format!("agent: {}{}\n", a.path, left_out(a))).collect()
}

/// What `show-build` says of a build with a script beside its steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptLine {
    /// The lane file, the number and the hash of the version in force.
    pub lane: String,
    pub version: u32,
    pub sha256: String,
    pub api: u64,
    pub corrections: Vec<CorrectionLine>,
    pub sessions: u32,
    /// The most it may use; none for a build made before there was such a limit.
    pub max_sessions: Option<u32>,
    /// Why the newest driver stopped without an ending, if its script did.
    pub stopped: Option<ScriptStopped>,
    /// How the build ended, once it has.
    pub ended: Option<EndedLine>,
}

impl ScriptLine {
    /// Of a folded build and its events; none for a build without a script. The request of the
    /// ending comes with [`ScriptLine::add_request`].
    pub fn of(fold: &Fold, events: &[Event]) -> Option<ScriptLine> {
        let b = fold.build.as_ref()?;
        let first = b.script.as_ref()?;
        let newest = events.iter().rev().take_while(|e| !matches!(e.data, EventData::DriverStarted(_) | EventData::Reopened(_)));
        let stopped = newest.filter(|_| fold.outcome.is_none()).find_map(|e| match &e.data {
            EventData::ScriptStopped(s) => Some(s.clone()),
            _ => None,
        });
        // A cancelled build has no ending of its script, whatever was admitted before.
        let ended = fold.ending.as_ref().filter(|e| fold.outcome == Some(e.outcome)).map(|e| EndedLine {
            outcome: e.outcome,
            call: None,
            op: None,
            line: record_step(events).and_then(|s| s.line.clone()),
            reason: e.origin.reason.clone().filter(|_| e.outcome == Outcome::Fail),
        });
        Some(ScriptLine {
            lane: fold.script_file().unwrap_or(&b.lane).to_string(),
            version: fold.script_version(),
            sha256: fold.script_sha256().cloned().unwrap_or_default(),
            api: fold.script.as_ref().map_or(first.api, |s| s.api),
            corrections: corrections(events),
            sessions: fold.sessions,
            max_sessions: fold.max_sessions,
            stopped,
            ended,
        })
    }

    /// Adds the id and operation of the ending's request, which are in the build folder and not
    /// in the log. Without a readable file they stay null.
    pub fn add_request(&mut self, paths: &BuildPaths, events: &[Event]) {
        let (Some(ended), Some(step)) = (&mut self.ended, record_step(events)) else { return };
        if let Ok(Some((call, op))) = ending_request(paths, step) {
            (ended.call, ended.op) = (Some(call), Some(op));
        }
    }

    /// `lane <file> (script API <n>), sessions <n> of <max>`, from the second version on `lane
    /// <file> version <n> (…`.
    pub fn human(&self) -> String {
        let version = if self.version > 1 { format!(" version {}", self.version) } else { String::new() };
        let of = self.max_sessions.map_or(String::new(), |m| format!(" of {m}"));
        format!("lane {}{version} (script API {}), sessions {}{of}\n", self.lane, self.api, self.sessions)
    }

    /// `stopped: <reason> at call <id> (<file:line>): <message>`; empty when it did not stop.
    pub fn human_stopped(&self) -> String {
        let Some(s) = &self.stopped else { return String::new() };
        let call = s.call.as_ref().map(|c| format!(" at call {c}")).unwrap_or_default();
        let line = s.line.as_ref().map(|l| format!(" ({l})")).unwrap_or_default();
        format!("stopped: {}{call}{line}: {}\n", s.reason, s.message)
    }

    /// `ended: <outcome> at call <id> <op> (<file:line>): <reason>`, without what is not known,
    /// the reason whole with its further lines indented; empty for a build that has not ended.
    pub fn human_ended(&self) -> String {
        let Some(e) = &self.ended else { return String::new() };
        let call = e.call.as_ref().zip(e.op.as_ref()).map(|(c, o)| format!(" at call {c} {o}")).unwrap_or_default();
        let line = e.line.as_ref().map(|l| format!(" ({l})")).unwrap_or_default();
        let reason = e.reason.as_ref().map(|r| format!(": {}", hanging(r))).unwrap_or_default();
        format!("ended: {}{call}{line}{reason}\n", e.outcome)
    }
}

/// The newest record step.
fn record_step(events: &[Event]) -> Option<&StepOpened> {
    events.iter().rev().find_map(|e| match &e.data {
        EventData::StepOpened(s) if s.op == Work::Record => Some(s),
        _ => None,
    })
}

/// The longest reason a `step:` line shows, in characters.
pub const STEP_REASON_MAX: usize = 200;

/// A text of several lines with every line after the first one indented.
pub fn hanging(text: &str) -> String {
    text.trim_end().lines().map(str::trim_end).collect::<Vec<_>>().join("\n  ")
}

/// A reason on one line, its white space folded, cut at [`STEP_REASON_MAX`] characters.
fn short_reason(r: &str) -> String {
    let folded = r.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() > STEP_REASON_MAX { folded.chars().take(STEP_REASON_MAX - 1).chain(std::iter::once('…')).collect() } else { folded }
}

/// The human form: one `step:` line per step, `step: <block> a<attempt> <verdict>`
/// (`open` while open), then ` (<reason>)` with its white space folded and cut at
/// [`STEP_REASON_MAX`] characters, then `; <seconds> s`, then `; agent <path>` when its session
/// got the text of an agent file; under it one `  reviewer:` line for
/// each of several reviewers ([`ReviewerLine::human`]). With a script a line starts
/// `call: <id> <op> a<try>` and has `; <file:line>` after the seconds, then `; dropped` for a step a
/// correction dropped and `; kept` for a result kept with other arguments; under a reset that
/// moved the head is one `  reset:` line ([`ResetLine::human`]).
pub fn human_steps(steps: &[StepLine]) -> String {
    let mut s = String::new();
    for x in steps {
        match &x.call {
            Some(c) => s.push_str(&format!("call: {} {} a{}", c.call, c.op, c.try_n)),
            None => s.push_str(&format!("step: {} a{}", x.block, x.attempt)),
        }
        s.push_str(&format!(" {}", x.verdict.as_deref().unwrap_or("open")));
        if let Some(r) = &x.reason {
            s.push_str(&format!(" ({})", short_reason(r)));
        }
        if let Some(sec) = x.seconds {
            s.push_str(&format!("; {sec:.1} s"));
        }
        if let Some(line) = x.call.as_ref().and_then(|c| c.line.as_ref()) {
            s.push_str(&format!("; {line}"));
        }
        if let Some(a) = &x.agent {
            s.push_str(&format!("; agent {a}"));
        }
        if x.dropped {
            s.push_str("; dropped");
        }
        if x.kept {
            s.push_str("; kept");
        }
        s.push('\n');
        for r in &x.reviewers {
            s.push_str(&format!("  reviewer: {}\n", r.human()));
        }
        if let Some(r) = &x.reset {
            s.push_str(&format!("  reset: {}\n", r.human()));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(seq: u64, ts: &str, kind: &str, data: serde_json::Value) -> Event {
        let line = json!({"v": crate::event::LOG_VERSION, "seq": seq, "ts": ts, "kind": kind, "data": data}).to_string();
        Event::parse_line(line.as_bytes()).unwrap()
    }

    fn opened(seq: u64, ts: &str, block: &str, attempt: u32) -> Event {
        ev(
            seq,
            ts,
            "step.opened",
            json!({"n": seq, "block": block, "type": "change", "op": "change", "attempt": attempt, "use": 1, "try": 1,
                   "args_sha256": "a", "ending": null, "token": "t",
                   "dir": format!("steps/0{seq}-{block}-a{attempt}"), "runs_as": "session", "repair_of": null}),
        )
    }

    /// An unmerged pass offers the merge by hand, unless its newest merge tests failed.
    #[test]
    fn no_merge_command_after_failed_merge_tests() {
        use crate::event::MergeTested;
        use crate::fold::MergeState;
        let next = |tests: Option<&[Verdict]>| {
            let merge = tests.map(|verdicts| MergeState {
                repo: "main".into(),
                target: "main".into(),
                t: Some("t".into()),
                v: "v".into(),
                tested: verdicts
                    .iter()
                    .map(|&verdict| MergeTested {
                        repo: "main".into(),
                        commit: "r".into(),
                        verdict,
                        reason: None,
                        gates: vec![],
                        files: vec![],
                        same_tree: None,
                    })
                    .collect(),
                moved: vec![],
                prepared: None,
                ended: Some(MergeEnded { repo: "main".into(), merged: false, rebased: false, commit: None, tool: None }),
            });
            next_commands(&Fold { outcome: Some(Outcome::Pass), merge, ..Fold::default() }, "b-1", "lanefactory/b-1")
        };
        let (ok, failed) = (Verdict::Ok, Verdict::Failed);
        let offered: [Option<&[Verdict]>; 4] = [None, Some(&[]), Some(&[ok]), Some(&[failed, ok])];
        for tests in offered {
            assert_eq!(next(tests), ["git merge lanefactory/b-1"], "{tests:?}");
        }
        for tests in [&[failed][..], &[ok, failed]] {
            assert!(next(Some(tests)).is_empty(), "{tests:?}");
        }
    }

    #[test]
    fn step_lines_from_results_interruptions_and_an_open_step() {
        let events = vec![
            opened(1, "2026-12-19T10:00:00.000Z", "implement", 1),
            ev(
                2,
                "2026-12-19T10:00:30.400Z",
                "step.interrupted",
                json!({"block": "implement", "attempt": 1, "reason": "no-result", "exit": 0, "signal": null}),
            ),
            opened(3, "2026-12-19T10:01:00.000Z", "implement", 2),
            ev(
                4,
                "2026-12-19T10:03:00.000Z",
                "step.result",
                json!({"block": "implement", "type": "change", "attempt": 2, "verdict": "failed", "by": "mcp",
                       "reason": format!("cannot\n  build {}", "x".repeat(300)), "detail": "change", "artifacts": [], "files": [], "summary": "s",
                       "question": null, "result": "steps/03-implement-a2/result.json"}),
            ),
            opened(5, "2026-12-19T10:04:00.000Z", "implement", 3),
        ];
        let s = steps(&events);
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].verdict.as_deref(), s[0].reason.as_deref(), s[0].seconds), (Some("interrupted"), Some("no-result"), Some(30.4)));
        assert_eq!((s[1].verdict.as_deref(), s[1].seconds), (Some("failed"), Some(120.0)));
        assert_eq!((s[2].verdict.clone(), s[2].reason.clone(), s[2].seconds), (None, None, None));
        let h = human_steps(&s);
        let lines: Vec<&str> = h.lines().collect();
        assert_eq!(lines[0], "step: implement a1 interrupted (no-result); 30.4 s");
        assert!(lines[1].starts_with("step: implement a2 failed (cannot build xxx"), "{}", lines[1]);
        assert!(lines[1].ends_with("x…); 120.0 s"), "{}", lines[1]);
        assert_eq!(lines[1].chars().count(), "step: implement a2 failed (".len() + STEP_REASON_MAX + "); 120.0 s".len());
        assert_eq!(lines[2], "step: implement a3 open");
        assert_eq!(serde_json::to_value(&s[2]).unwrap(), json!({"block": "implement", "attempt": 3, "verdict": null, "reason": null, "seconds": null}));
    }

    #[test]
    fn a_step_with_reviewers_has_a_line_for_each() {
        let events = vec![
            ev(
                1,
                "2026-12-19T10:00:00.000Z",
                "step.opened",
                json!({"n": 1, "block": "review", "type": "review", "op": "review", "attempt": 1, "use": 1, "try": 1,
                       "args_sha256": "a", "ending": null, "token": "t", "dir": "steps/01-review-a1",
                       "runs_as": "session", "repair_of": null, "reviewers": ["a", "b"]}),
            ),
            ev(
                2,
                "2026-12-19T10:00:01.000Z",
                "session.started",
                json!({"block": "review", "attempt": 1, "pid": 7, "pgid": 7, "started": "x", "prefix_hash": "h", "definition": "d",
                       "runtime": "codex", "model": "m", "effort": null, "reviewer": "b"}),
            ),
            ev(
                3,
                "2026-12-19T10:00:09.000Z",
                "review.recorded",
                json!({"block": "review", "attempt": 1, "reviewer": "b", "snapshot": {"main": "c"}, "verdict": "rejected", "summary": "s",
                       "findings": [{"severity": "blocking", "text": "t", "where": null}], "result": "r", "result_sha256": "h"}),
            ),
        ];
        let s = steps(&events);
        assert_eq!(
            human_steps(&s),
            "step: review a1 open\n  reviewer: a (no session): no result\n  reviewer: b (codex m, pid 7): rejected, 1 blocking, 0 minor\n"
        );
        assert_eq!(
            serde_json::to_value(&s[0]).unwrap()["reviewers"][1],
            json!({"name": "b", "runtime": "codex", "model": "m", "pid": 7, "verdict": "rejected", "findings": {"blocking": 1, "minor": 0}})
        );
    }
}
