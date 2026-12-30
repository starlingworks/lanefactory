//! What a brief is told, and where it is read: the goal and settings of the build, the fold, the
//! history, the event log, the build folder and git. [`Sources`] chooses among it for the sessions of
//! a step: which rejection a repair answers, whether an older review still counts after a reset, from
//! which commit the diff of a review starts. [`crate::brief`] has the type and how it reads; the
//! driver says when a brief is made and where it is written.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::brief::{
    AcceptedReview, AgentText, Brief, DIGEST_CAP, DRAFT_CAP, DesignText, Diff, DigestText, Draft, EarlierFindings, FailedTests, FileLine, GateLine, Gates,
    Given, Input, PATCH_CAP, REPAIR_MIN, REPAIR_OUT_CAP, Repair, RepairReply, Rerun, ReviewRepair, RunRepair, StepKind, answers_from_log, head_chars, indented,
    stream_text, tail_chars,
};
use crate::chooser::{CallArgs, SCRIPT};
use crate::event::{
    AuthorDetail, ChangeDetail, Event, EventData, GateEntry, GateReason, GateResult, InterruptReason, ResultDetail, Severity, StepOpened, StepRef, StepResult,
    StopCause, Verdict, VerifyRecorded,
};
use crate::fold::{Fold, deciding};
use crate::history::{History, PastCall, kept_events};
use crate::layout::{BuildPaths, CALL, RUN_STDERR, RUN_STDOUT, gate_report};
use crate::log;
use crate::repo::Repo;
use crate::restore::{self, Files};
use crate::work::Work;

/// How much of a digest file is read to see whether it lists failures, in characters.
const DIGEST_READ: usize = 64_000;

/// Why a call cannot be given its inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unfit {
    /// What `script.stopped` names as the reason.
    pub cause: StopCause,
    pub message: String,
}

/// An error outside the script.
impl From<String> for Unfit {
    fn from(message: String) -> Unfit {
        Unfit { cause: StopCause::Environment, message }
    }
}

impl From<&str> for Unfit {
    fn from(message: &str) -> Unfit {
        message.to_string().into()
    }
}

fn unfit<T>(cause: StopCause, message: String) -> Result<T, Unfit> {
    Err(Unfit { cause, message })
}

/// What the briefs of a build are chosen from and does not change while it runs.
#[derive(Clone, Copy)]
pub struct BuildFacts<'a> {
    pub id: &'a str,
    pub goal: &'a str,
    /// The build's base commit.
    pub base: &'a str,
    /// The `--review-brief` text (D67).
    pub review_brief: Option<&'a str>,
    /// Whether a change is reviewed before the full tests run on it (D92).
    pub review_first: bool,
    /// The profile's `quick_check`.
    pub quick_check: Option<&'a [String]>,
    pub paths: &'a BuildPaths,
    pub repo: &'a Repo,
    /// The lane's folder in the build's copy, in the version in force.
    pub lane_dir: &'a Path,
    pub worktree: &'a Path,
}

/// What a repair answers.
struct Repairs {
    /// The rejected check.
    gate: Option<Repair>,
    /// The review that rejected, or the one still open while a check or command is repaired.
    review: Option<ReviewRepair>,
    accepted: Option<AcceptedReview>,
}

/// What only a review step is told.
#[derive(Default)]
struct Reviewed {
    gates: Option<Gates>,
    diff: Option<Diff>,
    earlier: Option<EarlierFindings>,
    failed_tests: Option<FailedTests>,
}

/// What the briefs of a step are chosen from: the build and where it stands.
pub struct Sources<'a> {
    build: BuildFacts<'a>,
    fold: &'a Fold,
    history: &'a History,
    /// Without what a correction dropped, which is in no brief.
    events: Cow<'a, [Event]>,
}

impl<'a> Sources<'a> {
    pub fn new(build: BuildFacts<'a>, snap: &'a log::Snapshot, history: &'a History) -> Sources<'a> {
        Sources { build, fold: &snap.fold, history, events: kept_events(&snap.fold, &snap.events) }
    }

    /// The brief of a session step (M2 contract section 6): every step gets the answers;
    /// a design step its earlier draft; a change or review step whose call has a design among its
    /// `inputs` that design (a change step also its files) and what else the script gave; a repair the gate output
    /// or the review's findings, a gate repair while the newest review is `rejected` both;
    /// a review step the gate record, the diff and, after a rejected round,
    /// the diff since the reviewed commit, that round's findings and the repair step's
    /// answer. One text per entry of `agents`, the agent
    /// file of each session; they differ in `# Agent` only.
    pub fn briefs(
        &self,
        step: &StepOpened,
        args: &CallArgs,
        asked: &Map<String, Value>,
        kind: StepKind,
        agents: &[Option<AgentText<'_>>],
    ) -> Result<Vec<String>, Unfit> {
        let BuildFacts { paths, worktree, review_first, .. } = self.build;
        let changed = |from: &str, to: &str| restore::changed_files(worktree, from, to);
        let given = given(asked, self.history, paths, self.build.lane_dir, &step.dir, &changed)?;
        let run_repair = self.run_repair(args)?;
        let role = args.role.as_deref().and_then(|r| crate::texts::role_text_in(r, review_first));
        let role = role.ok_or_else(|| format!("block {} has no role text", step.block))?;
        let head = self.fold.head.as_ref().ok_or("internal error: no head")?.only_commit();
        let events = &*self.events;
        let answers = answers_from_log(events);
        let draft = self.draft(step, kind)?;
        let design = given.design.clone();
        let files = self.files(design.as_ref(), kind, head)?;
        let Repairs { gate: repair, review: review_repair, accepted } = self.repairs(args, run_repair.is_some(), head)?;
        let Reviewed { gates, diff, earlier, failed_tests } = match kind {
            StepKind::Review => self.reviewed(step, head)?,
            StepKind::Design | StepKind::Author | StepKind::Change => Reviewed::default(),
        };
        let branch = format!("lanefactory/{}", self.build.id);
        let brief = Brief {
            kind,
            role,
            agent: None,
            goal: self.build.goal,
            goal_path: &paths.goal(),
            review_brief: self.build.review_brief.filter(|_| kind == StepKind::Review),
            given: &given,
            answers: &answers,
            draft: draft.as_ref(),
            design: design.as_ref(),
            files: &files,
            repair: repair.as_ref(),
            run_repair: run_repair.as_ref(),
            review_repair: review_repair.as_ref(),
            gates: gates.as_ref(),
            untested: kind == StepKind::Review && gates.is_none(),
            diff: diff.as_ref(),
            earlier: earlier.as_ref(),
            review_first,
            accepted: accepted.as_ref(),
            failed_tests: failed_tests.as_ref(),
            quick_check: self.build.quick_check,
            worktree,
            branch: &branch,
            head,
            reviewers: step.reviewers.len().max(1),
            // The block's previous attempt ended without an accepted change: without a
            // result (`resume-build` continues it) or `blocked` and answered.
            rerun: rerun_from_log(events, &step.block),
        };
        agents.iter().map(|&agent| Brief { agent, ..brief.clone() }.render().map_err(|e| e.to_string().into())).collect()
    }

    /// The command whose result a change step repairs.
    fn run_repair(&self, args: &CallArgs) -> Result<Option<RunRepair>, Unfit> {
        let Some(r) = args.repair_of.as_ref().filter(|r| r.op == Work::Run) else { return Ok(None) };
        let same = |c: &&PastCall| c.label == r.block && c.tries.last().is_some_and(|t| t.attempt == r.attempt);
        let call = self.history.finished.iter().find(same).ok_or_else(|| format!("no finished command {} to repair", r.block))?;
        run_repair(call, self.build.paths).map(Some)
    }

    /// The draft an earlier try of a design step left.
    fn draft(&self, step: &StepOpened, kind: StepKind) -> Result<Option<Draft>, String> {
        if kind != StepKind::Design {
            return Ok(None);
        }
        earlier_draft(&self.events, self.build.paths, &step.block, step.attempt + 1 - step.try_n..step.attempt)
            .map_err(|e| format!("cannot read the earlier design draft: {e}"))
    }

    /// The files of the design a change step gets.
    fn files(&self, design: Option<&DesignText>, kind: StepKind, head: &str) -> Result<Vec<FileLine>, String> {
        let Some(d) = design.filter(|_| kind == StepKind::Change) else { return Ok(vec![]) };
        file_lines(&d.text, |path| self.build.repo.show_at(head, path).map_err(io::Error::other))
            .map_err(|e| format!("cannot count the lines of the design's files: {e}"))
    }

    /// The rejection a step repairs; `after_run` when it repairs a command.
    fn repairs(&self, args: &CallArgs, after_run: bool, head: &str) -> Result<Repairs, String> {
        let BuildFacts { paths, worktree, review_first, .. } = self.build;
        let events = &*self.events;
        let repair_of = args.repair_of.as_ref().map(|r| r.step());
        let rejecting_review = repair_of.as_ref().filter(|_| args.repair_of.as_ref().is_some_and(|r| r.op == Work::Review));
        let gate = match &repair_of {
            Some(r) if rejecting_review.is_none() && !after_run => {
                repair_from_log(events, paths, r).map_err(|e| format!("cannot read the repair output: {e}"))?
            }
            _ => None,
        };
        // A gate repair while the newest review verdict is `rejected` keeps that
        // review's findings in sight.
        // One of a commit that a `reset` left behind says nothing of the work there is now.
        let newest = self.fold.reviews.iter().rev().find(|r| restore::is_in(worktree, r.snapshot.only_commit(), head));
        let open_review = match (gate.is_some() || after_run, newest) {
            (true, Some(r)) if r.verdict == Verdict::Rejected => Some(StepRef { block: r.block.clone(), attempt: r.attempt }),
            _ => None,
        };
        let review = rejecting_review.or(open_review.as_ref()).and_then(|r| review_repair_from_log(events, paths, r));
        // D92: the review had accepted the commit whose tests this step repairs.
        let accepted = match (&gate, newest) {
            (Some(tests), Some(r)) if review_first => accepted_from_log(events, &StepRef { block: r.block.clone(), attempt: r.attempt }, &tests.step),
            _ => None,
        };
        Ok(Repairs { gate, review, accepted })
    }

    /// What a review step judges, and what was said of the rounds before it.
    fn reviewed(&self, step: &StepOpened, head: &str) -> Result<Reviewed, String> {
        let BuildFacts { paths, worktree, base, review_first, .. } = self.build;
        let events = &*self.events;
        // D92: what this review accepted before failed the full tests; one a `reset` left behind says nothing.
        let failed_tests = if review_first { failed_tests_from_log(events, paths, &step.block, step.attempt) } else { None };
        let failed_tests = failed_tests.filter(|f| restore::is_in(worktree, &f.accepted.commit, head));
        // A review that accepted since then settled the findings of the rounds before it.
        let earlier = if failed_tests.is_some() { Ok(None) } else { earlier_findings_from_log(events, paths, &step.block, step.attempt) };
        let earlier = earlier.map_err(|e| format!("cannot read the earlier review findings: {e}"))?;
        // After a rejected round or failed tests, the change since the commit it reviewed.
        let reviewed = earlier.as_ref().map(|e| &e.commit).or(failed_tests.as_ref().map(|f| &f.accepted.commit));
        let (from, whole) = match reviewed {
            Some(commit) => (commit.as_str(), Some(base)),
            None => (base, None),
        };
        let diff = diff_of(worktree, from, head, whole).map_err(|e| format!("cannot read the diff under review: {e}"))?;
        Ok(Reviewed { gates: gates_from_log(events, paths, head), diff: Some(diff), earlier, failed_tests })
    }
}

/// Reads what the arguments `args` of a script's call name: results of finished calls of
/// `history`, files of the build's copy of the lane, which must be as the arguments have them,
/// and texts. `lane` is the folder of that copy, in the version in force; `step_dir` is the
/// folder of the call's step, whose `call.json` has the texts in full. `changed` names the paths
/// that differ between two commits.
pub fn given(args: &Map<String, Value>, history: &History, paths: &BuildPaths, lane: &Path, step_dir: &str, changed: &Files<'_>) -> Result<Given, Unfit> {
    let prompt = args.get("prompt").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string);
    let mut out = Given { prompt, schema: args.get("schema").cloned(), ..Given::default() };
    for (i, input) in args.get("inputs").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let n = i + 1;
        let text = |key: &str| input.get(key).and_then(Value::as_str);
        if let Some(id) = text("result") {
            let Some(call) = history.finished.iter().find(|c| c.id == id && c.op != Work::Setup) else {
                return unfit(StopCause::ScriptError, format!("input {n} is the result of {id}, which is no finished call of this build"));
            };
            if call.op == Work::Run {
                out.inputs.push(run_input(call, paths, changed)?);
                continue;
            }
            if call.op != Work::Design {
                match result_input(call, paths) {
                    Ok(input) => out.inputs.push(input),
                    Err(e) => return unfit(StopCause::ChangedFile, format!("the data of {id}: {e}")),
                }
                continue;
            }
            if out.design.is_some() {
                return unfit(StopCause::ScriptError, format!("input {n} is a second design result; a call takes one"));
            }
            let note = call.result.as_ref().and_then(|r| r.artifact("note"));
            let Some((path, sha)) = note.and_then(|a| Some((a.path.as_deref()?, a.sha256.as_deref()?))) else {
                return unfit(StopCause::ScriptError, format!("input {n} is the result of {id}, which has no design note"));
            };
            match note_text(paths, path, sha) {
                Ok(d) => out.design = Some(d),
                Err(e) => return unfit(StopCause::ChangedFile, format!("the design note of {id}: {e}")),
            }
        } else if let Some(t) = text("text") {
            let whole = paths.resolve(step_dir).join(CALL);
            out.inputs.push(Input { title: "a text".into(), body: t.to_string(), whole, cut: false, fenced: true });
        } else if let Some((name, sha)) = text("file").zip(text("sha256")) {
            let whole = lane.join(name);
            let bytes = match std::fs::read(&whole) {
                Ok(b) => b,
                Err(e) => return unfit(StopCause::ChangedFile, format!("the input file {name} cannot be read: {e}")),
            };
            if crate::sha256::hex(&bytes) != sha {
                return unfit(StopCause::ChangedFile, format!("the input file {name} is not as the script read it"));
            }
            let Ok(body) = String::from_utf8(bytes) else {
                return unfit(StopCause::ScriptError, format!("the input file {name} is not UTF-8 text"));
            };
            out.inputs.push(Input { title: format!("the file {name} of the lane"), body, whole, cut: false, fenced: true });
        } else {
            return unfit(StopCause::Refused, format!("input {n} is not a result, a text or a file of the lane"));
        }
    }
    Ok(out)
}

/// The data a session gave with its result, from the file `result` names; `null` without one.
pub fn data_of(paths: &BuildPaths, result: &StepResult) -> io::Result<Value> {
    let Some(file) = result.data_file() else { return Ok(Value::Null) };
    let path = paths.resolve(&file.path);
    let broken = |what: &str| io::Error::other(format!("{} {what}", path.display()));
    let bytes = std::fs::read(&path).map_err(|e| broken(&format!("cannot be read: {e}")))?;
    if crate::sha256::hex(&bytes) != file.sha256 {
        return Err(broken("does not match its recorded sha256"));
    }
    serde_json::from_slice(&bytes).map_err(|_| broken("is not JSON"))
}

/// The result of a finished call as an input: its verdict and summary, the data of a session, the
/// findings of a review and the failed entries of a check. An error: its data is not as recorded.
fn result_input(call: &PastCall, paths: &BuildPaths) -> io::Result<Input> {
    let mut body = format!("Verdict: {}\n", call.verdict.map_or("open", |v| v.as_str()));
    let said = |s: &str| if s.trim().is_empty() { String::new() } else { format!("Summary: {}\n", s.trim_end()) };
    let mut whole = paths.events();
    match call.result.as_ref().map(|r| &r.detail) {
        Some(ResultDetail::Change(ChangeDetail { summary, result, .. }) | ResultDetail::Author(AuthorDetail { summary, result, .. })) => {
            body.push_str(&said(summary));
            whole = paths.resolve(result);
            let data = call.result.as_ref().map_or(Ok(Value::Null), |r| data_of(paths, r))?;
            if !data.is_null() {
                body.push_str(&format!("Data: {data}\n"));
            }
        }
        Some(ResultDetail::Review(d)) => {
            body.push_str(&said(&d.summary));
            whole = paths.resolve(&d.result);
            if !d.findings.is_empty() {
                body.push_str("Findings:\n");
            }
            for f in &d.findings {
                let at = f.location.as_ref().map(|w| format!(" ({w})")).unwrap_or_default();
                body.push_str(&format!("- {}{at}: {}\n", f.severity, indented(&f.text, "  ")));
            }
        }
        _ => {
            for g in call.result.iter().filter_map(|r| deciding(r, &call.gates)) {
                body.push_str(&format!("- {} entry {}: {}, output in {}\n", g.gate, g.index, g.result, paths.resolve(&g.out).display()));
            }
        }
    }
    Ok(Input { title: format!("the result of `{}` ({})", call.id, call.op.as_str()), body, whole, cut: false, fenced: false })
}

/// The parts of the output of a finished command an input shows, in characters, and the most of the
/// list of changed paths.
const RUN_OUT_SHOWN: usize = 3_500;
const RUN_ERR_SHOWN: usize = 1_000;
const RUN_PATHS_SHOWN: usize = 800;

/// The last `n` characters of the output file `name` of a finished command, whether it holds more,
/// and its path.
fn run_output(paths: &BuildPaths, result: &StepResult, name: &str, n: usize) -> Result<((String, bool), PathBuf), Unfit> {
    let bad = |m: String| Unfit { cause: StopCause::ChangedFile, message: m };
    let path = crate::command::output_file(paths, result, name).map_err(bad)?;
    let (text, more) = read_tail(&path).map_err(|e| bad(format!("{} cannot be read: {e}", path.display())))?;
    let tail = tail_chars(&text, n);
    Ok(((tail.to_string(), more || tail.len() < text.len()), path))
}

/// The result of a finished command as an input: how it ended, its commit, the paths it changed and
/// the ends of its output.
fn run_input(call: &PastCall, paths: &BuildPaths, changed: &Files<'_>) -> Result<Input, Unfit> {
    let (Some(result), Some(before), Some(after)) = (&call.result, &call.before, &call.after) else {
        return unfit(StopCause::Environment, format!("the call {} has no result", call.id));
    };
    let ResultDetail::Run(d) = &result.detail else {
        return unfit(StopCause::Environment, format!("the result of {} is not that of a command", call.id));
    };
    let mut cut = false;
    let mut body = format!("Verdict: {}\nThe command {}.\nCommit after it: {}\n", result.verdict, d.ended(), after.only_commit());
    let files = changed(before.only_commit(), after.only_commit())?;
    if files.is_empty() {
        body.push_str("Changed paths: none\n");
    } else {
        let all = files.join(", ").replace('\n', " ");
        let (shown, more) = head_chars(&all, RUN_PATHS_SHOWN);
        cut |= more;
        let rest = if more {
            format!("… ({} paths in all; `git diff --name-only {} {}` lists them)", files.len(), before.only_commit(), after.only_commit())
        } else {
            String::new()
        };
        body.push_str(&format!("Changed paths: {shown}{rest}\n"));
    }
    let mut whole = PathBuf::new();
    for (name, file, n) in [("stderr", RUN_STDERR, RUN_ERR_SHOWN), ("stdout", RUN_STDOUT, RUN_OUT_SHOWN)] {
        let ((text, more), path) = run_output(paths, result, file, n)?;
        cut |= more;
        body.push_str(&stream_text(name, &text, more, &path));
        whole = path;
    }
    Ok(Input { title: format!("the result of `{}` ({})", call.id, call.op.as_str()), body, whole, cut, fenced: false })
}

/// The finished command `call` as what a change step repairs.
fn run_repair(call: &PastCall, paths: &BuildPaths) -> Result<RunRepair, Unfit> {
    let (Some(result), Some(before)) = (&call.result, &call.before) else {
        return unfit(StopCause::Environment, format!("the call {} has no result", call.id));
    };
    let ResultDetail::Run(d) = &result.detail else {
        return unfit(StopCause::Environment, format!("the result of {} is not that of a command", call.id));
    };
    let argv = call.args.get(SCRIPT).and_then(|a| a.get("argv")).and_then(Value::as_array);
    let (stdout, stdout_path) = run_output(paths, result, RUN_STDOUT, REPAIR_OUT_CAP)?;
    let (stderr, stderr_path) = run_output(paths, result, RUN_STDERR, REPAIR_OUT_CAP)?;
    Ok(RunRepair {
        call: call.id.clone(),
        argv: argv.into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        ended: d.ended(),
        start: before.only_commit().to_string(),
        commit: result.artifact_snapshot("commit").map(|s| s.only_commit().to_string()),
        stdout,
        stderr,
        stdout_path,
        stderr_path,
        call_path: paths.resolve(call.tries.last().map_or("", |t| t.dir.as_str())).join(CALL),
    })
}

/// Reads the last [`REPAIR_OUT_CAP`] characters of a file without reading all of it, and
/// whether the file holds more; bytes that are not UTF-8 become replacement characters.
fn read_tail(path: &Path) -> io::Result<(String, bool)> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    // At most four bytes per character: a longer file holds more characters than the tail.
    let want = (REPAIR_OUT_CAP as u64) * 4;
    let mut cut = false;
    if len > want {
        f.seek(SeekFrom::Start(len - want))?;
        cut = true;
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let tail = tail_chars(&text, REPAIR_OUT_CAP);
    cut |= tail.len() < text.len();
    Ok((tail.to_string(), cut))
}

/// The repair details of a step that repairs `rejecting` (its `repair_of`): the deciding
/// entry of that step's `verify.recorded` (named by its check `step.result`, else the last
/// entry run) and the tail of its output file. `None` when the log holds no gate record
/// for that step.
fn repair_from_log(events: &[Event], paths: &BuildPaths, rejecting: &StepRef) -> io::Result<Option<Repair>> {
    let same = |b: &str, a: u32| b == rejecting.block && a == rejecting.attempt;
    let record = events.iter().find_map(|e| match &e.data {
        EventData::VerifyRecorded(r) if same(&r.block, r.attempt) => Some(r),
        _ => None,
    });
    let Some(record) = record else { return Ok(None) };
    let result = events.iter().find_map(|e| match &e.data {
        EventData::StepResult(r) if same(&r.block, r.attempt) => Some(r),
        _ => None,
    });
    // An older log may have a repair of a check that passed, which no entry decided.
    let entry = result.and_then(|r| deciding(r, &record.gates)).or_else(|| record.gates.last());
    let Some(entry) = entry else { return Ok(None) };
    let out_path = paths.resolve(&entry.out);
    let (mut out_tail, mut out_cut) = read_tail(&out_path)?;
    let digest = match &entry.digest {
        None => None,
        Some(rel) => {
            let path = paths.resolve(rel);
            // A digest is small (20 failures of at most 7 short lines, 40 paths); this
            // much is enough to see whether it lists failures.
            let (whole, more) = read_head(&path, DIGEST_READ)?;
            let found = whole.lines().any(|l| l.starts_with(crate::digest::FAILURES_PREFIX));
            let (text, cut) = head_chars(&whole, DIGEST_CAP);
            Some(DigestText { text: text.to_string(), cut: cut || more, found, path })
        }
    };
    if digest.as_ref().is_some_and(|d| d.found) {
        let short = tail_chars(&out_tail, REPAIR_MIN).to_string();
        out_cut |= short.len() < out_tail.len();
        out_tail = short;
    }
    let untracked = entry.result == GateResult::Fail && entry.reason == Some(GateReason::WorktreeChanged);
    // One that only left files behind need not have written a report.
    let step_dir = Path::new(&entry.out).ancestors().nth(2).and_then(Path::to_str).filter(|_| entry.is_selected());
    let report_path = step_dir.map(|d| paths.resolve(&gate_report(d, entry.index, &entry.gate))).filter(|p| p.is_file());
    Ok(Some(Repair {
        step: rejecting.clone(),
        gate: entry.gate.clone(),
        index: entry.index,
        argv: entry.argv.clone(),
        exit: entry.exit,
        signal: entry.signal,
        digest,
        untracked,
        selected: entry.is_selected(),
        report_path,
        out_tail,
        out_cut,
        out_path,
        events_path: paths.events(),
    }))
}

/// Whether the previous attempt of `block` ended without an accepted change, so the
/// worktree may hold what it left (the `# Worktree` rerun line): its closing event is a
/// `step.interrupted` without a result (`no-result`, `driver-stopped`, `driver-lost`,
/// `spawn-failed`, `usage-limit`; `timeout` on its own) or a `step.result` `blocked`, which is
/// accepted with no worktree check. Read from the log, since an answer's
/// reopen does not change how the block's last step ended.
fn rerun_from_log(events: &[Event], block: &str) -> Rerun {
    let yes = |b: bool| if b { Rerun::Earlier } else { Rerun::No };
    events
        .iter()
        .rev()
        .find_map(|e| match &e.data {
            EventData::StepInterrupted(i) if i.block == block && i.reason == InterruptReason::Timeout => Some(Rerun::TimeLimit),
            EventData::StepInterrupted(i) if i.block == block => Some(yes(i.reason != InterruptReason::Cancelled)),
            EventData::StepResult(r) if r.block == block => Some(yes(r.verdict == Verdict::Blocked)),
            _ => None,
        })
        .unwrap_or(Rerun::No)
}

/// Reads the first `n` characters of a file without reading all of it, and whether the
/// file holds more; bytes that are not UTF-8 become replacement characters.
fn read_head(path: &Path, n: usize) -> io::Result<(String, bool)> {
    let f = File::open(path)?;
    let len = f.metadata()?.len();
    // At most four bytes per character.
    let want = (n as u64) * 4;
    let mut bytes = Vec::new();
    f.take(want).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let (head, cut) = head_chars(&text, n);
    Ok((head.to_string(), cut || len > want))
}

/// The draft the newest earlier attempt of `block` among `tries` left in its step folder when
/// it ended `blocked`; `None` when none of them left one.
fn earlier_draft(events: &[Event], paths: &BuildPaths, block: &str, tries: Range<u32>) -> io::Result<Option<Draft>> {
    let dirs = events.iter().rev().filter_map(|e| match &e.data {
        EventData::StepOpened(s) if s.block == block && tries.contains(&s.attempt) => Some(s.dir.as_str()),
        _ => None,
    });
    for dir in dirs {
        let path = paths.resolve(dir).join(crate::design::BLOCKED_DRAFT);
        match read_head(&path, DRAFT_CAP) {
            Ok((text, cut)) => return Ok(Some(Draft { text, cut, path })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// The design note at `rel` in the build folder; an error when it cannot be read, is not UTF-8 or
/// does not have this SHA-256.
pub fn note_text(paths: &BuildPaths, rel: &str, sha: &str) -> io::Result<DesignText> {
    let path = paths.resolve(rel);
    let bytes = std::fs::read(&path)?;
    if crate::sha256::hex(&bytes) != sha {
        return Err(io::Error::other(format!("{} does not match its recorded sha256", path.display())));
    }
    let text = String::from_utf8(bytes).map_err(|_| io::Error::other(format!("{} is not UTF-8", path.display())))?;
    Ok(DesignText { text, path })
}

/// The `# Files` lines of a design note: each `## Files` path with its line count at the
/// start commit, which `read_at_start` gives (`None`: not a file there).
fn file_lines(note: &str, read_at_start: impl Fn(&str) -> io::Result<Option<Vec<u8>>>) -> io::Result<Vec<FileLine>> {
    crate::design::files(note)
        .into_iter()
        .map(|e| {
            let lines = read_at_start(&e.path)?.map(|b| {
                let n = b.iter().filter(|&&c| c == b'\n').count();
                if b.last().is_some_and(|&c| c != b'\n') { n + 1 } else { n }
            });
            Ok(FileLine { path: e.path, lines })
        })
        .collect()
}

/// The gate record of `commit` a review step is briefed with: the newest `ok`
/// `verify.recorded` of that commit. `None` when the log holds none.
fn gates_from_log(events: &[Event], paths: &BuildPaths, commit: &str) -> Option<Gates> {
    events.iter().rev().find_map(|e| match &e.data {
        EventData::VerifyRecorded(r) if r.snapshot.only_commit() == commit && r.verdict == Verdict::Ok => Some(gates_of(r, paths)),
        _ => None,
    })
}

fn gates_of(r: &VerifyRecorded, paths: &BuildPaths) -> Gates {
    let line = |g: &GateEntry| GateLine {
        gate: g.gate.clone(),
        index: g.index,
        argv: g.argv.clone(),
        result: g.result,
        duration_ms: g.duration_ms,
        selected: g.is_selected().then(|| g.selected_answer()),
    };
    Gates { step: StepRef { block: r.block.clone(), attempt: r.attempt }, events_path: paths.events(), lines: r.gates.iter().map(line).collect() }
}

/// The commit a review step judged, when `r` is the result of one that accepted it.
fn accepted_commit(r: &StepResult) -> Option<&str> {
    let accepted = matches!(r.detail, ResultDetail::Review(_)) && r.verdict == Verdict::Ok;
    accepted.then(|| r.artifact_snapshot("diff-findings"))?.map(|s| s.only_commit())
}

/// The review `review` when it accepted a commit before the check `tests` ran on that commit.
fn accepted_from_log(events: &[Event], review: &StepRef, tests: &StepRef) -> Option<AcceptedReview> {
    let mut accepted = None;
    for e in events {
        match &e.data {
            EventData::StepResult(r) if r.block == review.block && r.attempt == review.attempt => accepted = accepted_commit(r),
            EventData::VerifyRecorded(r) if r.block == tests.block && r.attempt == tests.attempt => {
                let commit = accepted.filter(|c| *c == r.snapshot.only_commit())?;
                return Some(AcceptedReview { step: review.clone(), commit: commit.to_string() });
            }
            _ => {}
        }
    }
    None
}

/// The tests that failed on the commit the review before attempt `attempt` of `block` accepted:
/// the newest earlier attempt that judged a commit was `ok`, and the newest check of that commit
/// after it rejected. `None` otherwise.
fn failed_tests_from_log(events: &[Event], paths: &BuildPaths, block: &str, attempt: u32) -> Option<FailedTests> {
    let (at, reviewed) = events.iter().enumerate().rev().find_map(|(i, e)| match &e.data {
        EventData::StepResult(r) if r.block == block && r.attempt < attempt && matches!(r.verdict, Verdict::Ok | Verdict::Rejected) => Some((i, r)),
        _ => None,
    })?;
    let commit = accepted_commit(reviewed)?;
    let record = events[at..].iter().rev().find_map(|e| match &e.data {
        EventData::VerifyRecorded(r) if r.snapshot.only_commit() == commit => Some(r),
        _ => None,
    });
    let record = record.filter(|r| r.verdict == Verdict::Rejected)?;
    // A check stops at the entry that rejects.
    let entry = record.gates.last()?;
    Some(FailedTests {
        accepted: AcceptedReview { step: StepRef { block: block.to_string(), attempt: reviewed.attempt }, commit: commit.to_string() },
        gates: gates_of(record, paths),
        selected: entry.is_selected(),
        out_path: paths.resolve(&entry.out),
    })
}

/// Runs `git` with `args` in `wt`; its stdout, an error when it fails.
fn git_out(wt: &Path, args: &[&str]) -> io::Result<String> {
    let out = crate::util::git_command(wt).args(args).stderr(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("git {} failed", args.join(" "))));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The change under review: `git diff --stat <from>..<head>` and the first [`PATCH_CAP`]
/// characters of `git diff <from>..<head>`, run in the worktree `wt`. `from` is the
/// build's base commit in round 1; after a rejected round it is the last reviewed commit
/// and `whole` the build's base, for the whole-change line. The flags keep the user's git
/// settings (an external diff, colours, a text conversion) out of it.
fn diff_of(wt: &Path, from: &str, head: &str, whole: Option<&str>) -> io::Result<Diff> {
    let range = format!("{from}..{head}");
    let stat = git_out(wt, &["diff", "--no-ext-diff", "--no-color", "--no-textconv", "--stat", &range])?;
    let all = git_out(wt, &["diff", "--no-ext-diff", "--no-color", "--no-textconv", &range])?;
    let (patch, patch_cut) = head_chars(&all, PATCH_CAP);
    Ok(Diff { base: from.to_string(), head: head.to_string(), whole: whole.map(str::to_string), stat, patch: patch.to_string(), patch_cut })
}

/// The findings of the review step `rejecting` (a repair step's `repair_of`), split into
/// blocking and minor. `None` when that step has no review result in the log.
fn review_repair_from_log(events: &[Event], paths: &BuildPaths, rejecting: &StepRef) -> Option<ReviewRepair> {
    events.iter().find_map(|e| match &e.data {
        EventData::StepResult(r) if r.block == rejecting.block && r.attempt == rejecting.attempt => match &r.detail {
            ResultDetail::Review(v) => {
                let (blocking, minor) = v.findings.iter().cloned().partition(|f| f.severity == Severity::Blocking);
                Some(ReviewRepair {
                    step: rejecting.clone(),
                    commit: r.artifact_snapshot("diff-findings")?.only_commit().to_string(),
                    blocking,
                    minor,
                    result_path: paths.resolve(&v.result),
                })
            }
            _ => None,
        },
        _ => None,
    })
}

/// The previous round of the review block `block` for its attempt `attempt`: the newest
/// earlier attempt that ended `rejected`, its blocking findings, and the answer of the
/// step that repaired it (the newest `ok` result of a step opened with that `repair_of`:
/// its summary and the `data.responses` of its `result.json`). `None` in the first round.
fn earlier_findings_from_log(events: &[Event], paths: &BuildPaths, block: &str, attempt: u32) -> io::Result<Option<EarlierFindings>> {
    let rejected = events.iter().rev().find_map(|e| match &e.data {
        EventData::StepResult(r) if r.block == block && r.attempt < attempt && r.verdict == Verdict::Rejected => match &r.detail {
            ResultDetail::Review(v) => Some((r.attempt, r.artifact_snapshot("diff-findings")?.only_commit(), v)),
            _ => None,
        },
        _ => None,
    });
    let Some((rejected_attempt, commit, review)) = rejected else { return Ok(None) };
    let step = StepRef { block: block.to_string(), attempt: rejected_attempt };
    let repairs: Vec<(&str, u32)> = events
        .iter()
        .filter_map(|e| match &e.data {
            EventData::StepOpened(s) if s.repair_of.as_ref() == Some(&step) => Some((s.block.as_str(), s.attempt)),
            _ => None,
        })
        .collect();
    let answered = events.iter().rev().find_map(|e| match &e.data {
        EventData::StepResult(r) if r.verdict == Verdict::Ok && repairs.contains(&(r.block.as_str(), r.attempt)) => match &r.detail {
            ResultDetail::Change(c) => Some((StepRef { block: r.block.clone(), attempt: r.attempt }, c)),
            _ => None,
        },
        _ => None,
    });
    let reply = match answered {
        Some((s, c)) => {
            let result_path = paths.resolve(&c.result);
            let responses = match std::fs::read(&result_path) {
                Ok(bytes) => {
                    let v: serde_json::Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                    v["data"]["responses"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default()
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e),
            };
            Some(RepairReply { step: s, summary: c.summary.clone(), responses, result_path })
        }
        None => None,
    };
    Ok(Some(EarlierFindings {
        step,
        commit: commit.to_string(),
        blocking: review.findings.iter().filter(|f| f.severity == Severity::Blocking).cloned().collect(),
        reply,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Outcome, ReopenReason};
    use crate::testutil::{blocked, event, reopened};

    /// The tests that failed on an accepted commit, as the repair and the next review find them in
    /// the log.
    #[test]
    fn failed_tests_of_an_accepted_commit_are_read_from_the_log() {
        let paths = BuildPaths { dir: "/b".into() };
        let record = |attempt: u32, commit: &str, verdict: Verdict| {
            let gate = GateEntry {
                gate: "tests".into(),
                index: 0,
                repo: crate::event::MAIN_REPO.into(),
                argv: vec!["t".into()],
                result: if verdict == Verdict::Ok { GateResult::Pass } else { GateResult::Fail },
                exit: Some(1),
                signal: None,
                reason: None,
                duration_ms: 1,
                out: format!("v{attempt}.out"),
                evidence: crate::event::Evidence::Full,
                digest: None,
                selected: None,
            };
            event(EventData::VerifyRecorded(VerifyRecorded {
                block: "verify".into(),
                attempt,
                snapshot: crate::event::Snapshot::of_only_repo(commit),
                contract: None,
                evidence: crate::event::Evidence::Full,
                verdict,
                gates: vec![gate],
            }))
        };
        let review = |attempt: u32, commit: &str, verdict: Verdict| {
            let EventData::StepResult(r) = change_result("review", verdict) else { panic!() };
            event(EventData::StepResult(StepResult {
                attempt,
                artifacts: vec![crate::event::Artifact::at_snapshot("diff-findings", &crate::event::Snapshot::of_only_repo(commit))],
                detail: ResultDetail::Review(crate::event::ReviewDetail { summary: "s".into(), findings: vec![], result: "r".into() }),
                ..r
            }))
        };
        let failed = |events: &[Event], attempt| failed_tests_from_log(events, &paths, "review", attempt);
        let step = |block: &str, attempt| StepRef { block: block.into(), attempt };
        let mut log = vec![review(1, "a", Verdict::Rejected), review(2, "x", Verdict::Ok)];
        assert_eq!(failed(&log, 3), None, "no tests ran");
        log.push(record(1, "x", Verdict::Rejected));
        let f = failed(&log, 3).unwrap();
        assert_eq!(f.accepted, AcceptedReview { step: step("review", 2), commit: "x".into() });
        assert_eq!((f.gates.step, f.out_path, f.selected), (step("verify", 1), "/b/v1.out".into(), false));
        assert_eq!(failed(&log, 2), None, "the round before rejected");
        assert_eq!(failed_tests_from_log(&log, &paths, "other/review", 3), None, "another label");
        assert_eq!(accepted_from_log(&log, &step("review", 2), &step("verify", 1)).unwrap().commit, "x");
        assert_eq!(accepted_from_log(&log, &step("review", 1), &step("verify", 1)), None, "it rejected");
        let after: Vec<Event> = [record(1, "x", Verdict::Rejected), review(2, "x", Verdict::Ok)].into();
        assert_eq!(accepted_from_log(&after, &step("review", 2), &step("verify", 1)), None, "the tests came first");
        assert_eq!(failed(&after, 3), None, "the tests came first");
        log.push(record(2, "x", Verdict::Ok));
        assert_eq!(failed(&log, 3), None, "they passed since");
    }

    /// A file of the lane that is not as the script read it is not given, nor one that is gone;
    /// what names nothing of the build is the script's mistake.
    #[test]
    fn inputs_that_cannot_be_given_say_why() {
        let tmp = crate::testutil::TempDir::new("brief-given");
        let paths = BuildPaths { dir: tmp.path().to_path_buf() };
        let lane = paths.resolve(crate::layout::SCRIPT_LANE);
        std::fs::create_dir_all(&lane).unwrap();
        let file = lane.join("a.md");
        std::fs::write(&file, "as read").unwrap();
        let args = |input: Value| Map::from_iter([("inputs".to_string(), Value::Array(vec![input]))]);
        let of = |input: Value| given(&args(input), &History::default(), &paths, &lane, "steps/02-x-a1", &|_, _| Ok(vec![]));
        let named = || serde_json::json!({"file": "a.md", "sha256": crate::sha256::hex(b"as read")});
        let got = of(named()).unwrap();
        assert_eq!((got.inputs[0].body.as_str(), &got.inputs[0].whole, got.prompt), ("as read", &file, None));
        let text = of(serde_json::json!({"text": "t"})).unwrap();
        assert_eq!(text.inputs[0].whole, paths.resolve("steps/02-x-a1/call.json"));

        let cause = |input: Value| of(input).map_err(|u| (u.cause, u.message)).unwrap_err();
        std::fs::write(&file, "another").unwrap();
        assert_eq!(cause(named()), (StopCause::ChangedFile, "the input file a.md is not as the script read it".into()));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(cause(named()).0, StopCause::ChangedFile);
        assert_eq!(cause(serde_json::json!({"result": "gone"})).0, StopCause::ScriptError);
        assert_eq!(cause(serde_json::json!({"snapshot": {"main": "c"}})).0, StopCause::Refused);
        // An empty prompt and an empty list are as none.
        let empty = Map::from_iter([("prompt".to_string(), Value::from("")), ("inputs".to_string(), Value::Array(vec![]))]);
        assert_eq!(given(&empty, &History::default(), &paths, &lane, "", &|_, _| Ok(vec![])).unwrap(), Given::default());
    }

    #[test]
    fn repair_from_log_reads_the_digest_and_shortens_the_tail_when_it_found_failures() {
        use crate::event::{CheckDetail, Evidence, GateEntry, GateRef, ResultBy, StepResult, VerifyRecorded};
        let tmp = crate::testutil::TempDir::new("brief-digest");
        let paths = BuildPaths { dir: tmp.path().to_path_buf() };
        let dir = "steps/03-verify-a1";
        std::fs::create_dir_all(paths.resolve(dir).join("gates")).unwrap();
        std::fs::write(paths.resolve(&crate::layout::gate_out(dir, 0, "tests")), "o".repeat(REPAIR_OUT_CAP)).unwrap();
        let rel = crate::layout::gate_digest(dir, 0, "tests");
        let events = |reason: GateReason, digest: Option<String>| {
            let entry = GateEntry {
                gate: "tests".into(),
                index: 0,
                repo: "main".into(),
                argv: vec!["t".into()],
                result: GateResult::Fail,
                exit: Some(1),
                signal: None,
                reason: Some(reason),
                duration_ms: 1,
                out: crate::layout::gate_out(dir, 0, "tests"),
                evidence: Evidence::Full,
                digest,
                selected: None,
            };
            vec![
                event(EventData::VerifyRecorded(VerifyRecorded {
                    block: "verify".into(),
                    attempt: 1,
                    snapshot: crate::event::Snapshot::of_only_repo("c"),
                    contract: None,
                    evidence: Evidence::Full,
                    verdict: Verdict::Rejected,
                    gates: vec![entry],
                })),
                event(EventData::StepResult(StepResult {
                    block: "verify".into(),
                    kind: crate::work::BlockType::Check,
                    attempt: 1,
                    verdict: Verdict::Rejected,
                    by: ResultBy::Driver,
                    reason: None,
                    artifacts: vec![crate::event::Artifact::at_snapshot("gate-record", &crate::event::Snapshot::of_only_repo("c"))],
                    files: vec![],
                    detail: ResultDetail::Check(CheckDetail { gate: Some(GateRef { gate: "tests".into(), index: 0 }), evidence: None }),
                })),
            ]
        };
        let step = StepRef { block: "verify".into(), attempt: 1 };
        // No digest in the record: the M1 repair, the whole tail.
        let r = repair_from_log(&events(GateReason::Exit, None), &paths, &step).unwrap().unwrap();
        assert_eq!((r.digest, r.untracked, r.out_tail.len(), r.out_cut), (None, false, REPAIR_OUT_CAP, false));
        // A digest that found failures: the tail drops to its floor.
        std::fs::write(paths.resolve(&rel), "RESULT: fail exit 1\nFAILURES: 1\n1. t | -\n").unwrap();
        let r = repair_from_log(&events(GateReason::Exit, Some(rel.clone())), &paths, &step).unwrap().unwrap();
        let d = r.digest.unwrap();
        assert_eq!((d.found, d.cut, d.path), (true, false, paths.resolve(&rel)));
        assert_eq!((r.out_tail.len(), r.out_cut), (REPAIR_MIN, true));
        // A header-only digest of an untracked-only failure: the whole tail.
        std::fs::write(paths.resolve(&rel), "RESULT: fail exit 1 (worktree-changed)\nUNTRACKED: 1\n- x\n").unwrap();
        let r = repair_from_log(&events(GateReason::WorktreeChanged, Some(rel.clone())), &paths, &step).unwrap().unwrap();
        assert_eq!((r.digest.unwrap().found, r.untracked, r.out_tail.len()), (false, true, REPAIR_OUT_CAP));
    }

    #[test]
    fn earlier_drafts_design_text_and_file_lines() {
        let tmp = crate::testutil::TempDir::new("brief-draft");
        let paths = BuildPaths { dir: tmp.path().to_path_buf() };
        let opened = |n: u32, attempt: u32| {
            event(EventData::StepOpened(crate::event::StepOpened {
                n,
                block: "design".into(),
                kind: crate::work::BlockType::Author,
                op: crate::work::Work::Design,
                attempt,
                use_n: 1,
                try_n: 1,
                args_sha256: "a".into(),
                token: "t".into(),
                dir: crate::layout::step_dir(n, "design", attempt),
                runs_as: crate::work::RunsAs::Session,
                repair_of: None,
                reviewers: vec![],
                ending: None,
                line: None,
            }))
        };
        let events = [opened(2, 1), opened(3, 2), opened(4, 3)];
        assert_eq!(earlier_draft(&events, &paths, "design", 1..3).unwrap(), None);
        for (n, a, body) in [(2, 1, "one"), (3, 2, "two")] {
            let dir = paths.resolve(&crate::layout::step_dir(n, "design", a));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(crate::design::BLOCKED_DRAFT), body).unwrap();
        }
        let d = earlier_draft(&events, &paths, "design", 1..3).unwrap().unwrap();
        assert_eq!((d.text.as_str(), d.cut), ("two", false), "the newest earlier one");
        assert_eq!(earlier_draft(&events, &paths, "design", 1..2).unwrap().unwrap().text, "one");
        assert_eq!(earlier_draft(&events, &paths, "design", 1..1).unwrap(), None);
        assert_eq!(earlier_draft(&events, &paths, "design", 3..3).unwrap(), None, "the drafts of an earlier call are not this one's");

        std::fs::write(paths.resolve("design.md"), "note\n").unwrap();
        let sha = crate::sha256::hex(b"note\n");
        assert_eq!(note_text(&paths, "design.md", &sha).unwrap().text, "note\n");
        assert!(note_text(&paths, "design.md", &"0".repeat(64)).unwrap_err().to_string().contains("does not match its recorded sha256"));

        let note = "## Files\n- a.rs\n- b.rs\n- c.rs (new)\n- d.rs\n";
        let lines = file_lines(note, |p| {
            Ok(match p {
                "a.rs" => Some(b"x\ny\n".to_vec()),
                "b.rs" => Some(b"x\ny".to_vec()),
                "d.rs" => Some(vec![]),
                _ => None,
            })
        })
        .unwrap();
        let got: Vec<(&str, Option<usize>)> = lines.iter().map(|l| (l.path.as_str(), l.lines)).collect();
        assert_eq!(got, [("a.rs", Some(2)), ("b.rs", Some(2)), ("c.rs", None), ("d.rs", Some(0))]);
        let p = tmp.path().join("long");
        std::fs::write(&p, "é".repeat(10)).unwrap();
        assert_eq!(read_head(&p, 4).unwrap(), ("éééé".to_string(), true));
        assert_eq!(read_head(&p, 10).unwrap(), ("é".repeat(10), false));
    }

    fn change_result(block: &str, verdict: Verdict) -> EventData {
        EventData::StepResult(crate::event::StepResult {
            block: block.into(),
            kind: crate::work::BlockType::Change,
            attempt: 1,
            verdict,
            by: crate::event::ResultBy::Mcp,
            reason: None,
            artifacts: (verdict == Verdict::Ok)
                .then(|| crate::event::Artifact::at_snapshot("commit", &crate::event::Snapshot::of_only_repo("c")))
                .into_iter()
                .collect(),
            files: vec![crate::event::ResultFile::of("r", b"")],
            detail: ResultDetail::Change(crate::event::ChangeDetail {
                summary: "s".into(),
                question: (verdict == Verdict::Blocked).then(|| "q".to_string()),
                result: "r".into(),
            }),
        })
    }

    fn interrupted(block: &str, reason: crate::event::InterruptReason) -> EventData {
        EventData::StepInterrupted(crate::event::StepInterrupted { block: block.into(), attempt: 1, reason, exit: None, signal: None })
    }

    /// An answered `blocked` attempt may have left work in the worktree,
    /// as an attempt without a result may; an accepted or rejected one did not.
    #[test]
    fn the_rerun_line_follows_an_attempt_without_an_accepted_change() {
        use crate::event::InterruptReason as I;
        let of = |data: Vec<EventData>| rerun_from_log(&data.into_iter().map(event).collect::<Vec<_>>(), "implement");
        assert_eq!(of(vec![]), Rerun::No);
        assert_eq!(of(vec![change_result("implement", Verdict::Blocked), blocked("q"), reopened(ReopenReason::Answer, Some("a"))]), Rerun::Earlier);
        for reason in [I::NoResult, I::DriverStopped, I::DriverLost, I::SpawnFailed, I::UsageLimit] {
            assert_eq!(of(vec![interrupted("implement", reason)]), Rerun::Earlier, "{reason:?}");
        }
        assert_eq!(of(vec![interrupted("implement", I::NoResult), change_result("implement", Verdict::Ok)]), Rerun::No);
        assert_eq!(of(vec![change_result("implement", Verdict::Ok), interrupted("verify", I::DriverStopped)]), Rerun::No, "another block's ending");
        assert_eq!(of(vec![change_result("implement", Verdict::Failed)]), Rerun::No);
        // A timeout, then the record step and the time-limit reopen of the block.
        let reopen = EventData::Reopened(crate::event::Reopened {
            reason: ReopenReason::Retry,
            block: "implement".into(),
            answer: None,
            after: Some(Outcome::Limit),
            max_sessions: None,
        });
        assert_eq!(of(vec![interrupted("implement", I::Timeout), interrupted("record", I::DriverLost), reopen]), Rerun::TimeLimit);
        assert_eq!(of(vec![interrupted("implement", I::Timeout), change_result("implement", Verdict::Ok)]), Rerun::No);
    }

    #[test]
    fn tails() {
        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("ab", 3), "ab");
        assert_eq!(tail_chars("äöüß", 2), "üß");
        let tmp = crate::testutil::TempDir::new("brief-tail");
        let p = tmp.path().join("out");
        let body = format!("{}{}", "a".repeat(30_000), "b".repeat(REPAIR_OUT_CAP));
        std::fs::write(&p, body).unwrap();
        assert_eq!(read_tail(&p).unwrap(), ("b".repeat(REPAIR_OUT_CAP), true));
        std::fs::write(&p, b"ok\xff\n").unwrap();
        assert_eq!(read_tail(&p).unwrap(), ("ok\u{fffd}\n".to_string(), false));
        // Multibyte text: 6,001 characters in fewer than 24,000 bytes is still cut.
        std::fs::write(&p, "ä".repeat(REPAIR_OUT_CAP + 1)).unwrap();
        assert_eq!(read_tail(&p).unwrap(), ("ä".repeat(REPAIR_OUT_CAP), true));
        std::fs::write(&p, "ä".repeat(REPAIR_OUT_CAP)).unwrap();
        assert_eq!(read_tail(&p).unwrap(), ("ä".repeat(REPAIR_OUT_CAP), false));
    }

    #[test]
    fn the_diff_does_not_depend_on_the_settings_of_the_user() {
        let tmp = crate::testutil::TempDir::new("brief-diff");
        let (from, to) = crate::testutil::two_commits(tmp.path());
        let plain = diff_of(tmp.path(), &from, &to, None).unwrap();
        assert!(plain.patch.contains("-one\n+two\n") && plain.stat.contains("a.txt | 2 +-"), "{}{}", plain.stat, plain.patch);
        crate::testutil::odd_settings(tmp.path());
        let odd = diff_of(tmp.path(), &from, &to, None).unwrap();
        assert_eq!((odd.stat, odd.patch), (plain.stat, plain.patch));
        // Without an external program the text conversion would show.
        crate::testutil::git(tmp.path(), &["config", "--unset", "diff.external"]);
        assert!(diff_of(tmp.path(), &from, &to, None).unwrap().patch.contains("-one\n+two\n"));
    }
}
