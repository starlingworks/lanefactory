//! The record block (M1 contract section 3, "Record step"): by command,
//! no session. It writes `handoff.md` from the log (goal title, outcome, lanefactory, origin block,
//! verdict and reason, review status, design path, head commit, the review brief (D67),
//! commits and diff stat,
//! gate record, review rounds, open findings, questions and answers, corrections, paths) and closes its
//! step `ok` with the file's SHA-256 and the outcome. The file is written and synced inside the append, before the event
//! that names it. A build that goes on after its ending gets another handoff: every record step
//! keeps its own in its step folder, and `handoff.md` of the build folder is the newest. The end
//! of a merge attempt adds a section to that one ([`add_merge`]), and a later lanefactory that goes
//! on after the record step is named in it ([`renew_tools`]); the record step's own copy keeps the
//! bytes its event names.

use crate::event::{
    Artifact, Event, EventData, GateEntry, GateReason, GateResult, LOG_VERSION, RecordDetail, ResultBy, ResultDetail, Severity, Snapshot, StepRef, StepResult,
    Verdict, finding_counts,
};
use crate::fold::{Fold, MergeState, StepFact};
use crate::history::{kept_events, lost_events};
use crate::layout::{BuildPaths, HANDOFF, Layout, create_dir_synced, replace_synced};
use crate::log::{self, AppendError, Appended, GuardError, Refusal};
use crate::reducer;
use crate::report::{StepLine, ToolLine, hanging};
use crate::util::Clock;
use crate::work::{BlockType, Work};
use std::io;
use std::path::PathBuf;

fn or_none(s: Option<&str>) -> &str {
    s.unwrap_or("none")
}

/// What the handoff is written from besides the fold.
#[derive(Debug, Clone)]
pub struct HandoffInput<'a> {
    /// The goal bytes as given (`goal.md`).
    pub goal: &'a str,
    /// The build's events so far (review rounds, findings, questions and answers).
    pub events: &'a [Event],
    /// `git log --format='%h %s' <base>..<head>` and `git diff --stat <base>..<head>`;
    /// `None` when git could not give them.
    pub commits: Option<(String, String)>,
    /// Of a build that its script ended: the call that did, `finish`, `done` or `fail`, and
    /// its `file:line`.
    pub ended_by: Option<(String, Option<String>)>,
}

/// The longest goal title in the handoff, in characters.
const TITLE_MAX: usize = 200;

/// A text on one line: newlines become spaces.
fn one_line(s: &str) -> String {
    s.trim_end().replace('\n', " ")
}

/// The handoff of a folded build with an admitted ending; `None` without one
/// or the build has no `build.created`.
pub fn handoff_text(fold: &Fold, input: &HandoffInput<'_>) -> Option<String> {
    let goal = input.goal;
    let b = fold.build.as_ref()?;
    let p = fold.ending.as_ref()?;
    let layout = Layout::new(&b.state_root);
    let paths = layout.build(&b.id);
    let mut s = format!("# Handoff: {}\n\n", b.id);
    s.push_str("Written by the record step from the build's log.\n\n");
    let title: String = goal.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().chars().take(TITLE_MAX).collect();
    s.push_str(&format!("- Goal: {title}\n"));
    s.push_str(&format!("- Outcome: {}\n", p.outcome));
    s.push_str(&format!("- {}\n", ToolLine::of(b, input.events).human()));
    let attempt = p.origin.attempt.map(|a| a.to_string());
    let verdict = p.origin.verdict.map(|v| v.to_string());
    s.push_str(&format!("- Origin: block {}, attempt {}, verdict {}\n", p.origin.block, or_none(attempt.as_deref()), or_none(verdict.as_deref())));
    if let Some(r) = &p.origin.reason {
        s.push_str(&format!("- Reason: {}\n", hanging(r)));
    }
    if let Some((call, line)) = &input.ended_by {
        let at = line.as_ref().map(|l| format!(" at {l}")).unwrap_or_default();
        s.push_str(&format!("- Ended by: {call}{at}\n"));
    }
    if let Some(t) = &p.summary {
        s.push_str(&format!("- Summary: {}\n", one_line(t)));
    }
    if let Some(q) = &p.question {
        s.push_str(&format!("- Question: {}\n", q.replace('\n', " ")));
    }
    if let Some(k) = p.limit_kind {
        s.push_str(&format!("- Limit: {k}\n"));
    }
    if let Some(u) = fold.usage_stop() {
        s.push_str(&format!("- Usage limit: {u}\n"));
    }
    s.push_str(&format!("- Review: {}\n", fold.review_status()));
    if fold.head_untested() {
        s.push_str("- Tests: none (the full tests did not run on the head commit)\n");
    }
    if let Some(note) = fold.artifact("note").and_then(|a| a.path.as_ref()) {
        s.push_str(&format!("- Design: {}\n", paths.resolve(note).display()));
    }
    s.push_str(&format!("- Head commit: {}\n", or_none(fold.head.as_ref().map(Snapshot::only_commit))));
    let repo = b.only_repo();
    s.push_str(&format!("- Branch: {} (target {}, base {})\n", repo.branch, repo.target, repo.base));

    s.push_str("\n## Goal\n\n");
    s.push_str(goal);
    if !goal.ends_with('\n') {
        s.push('\n');
    }
    // D67: the bar the review was held to.
    if let Some(r) = &b.review_brief {
        s.push_str("\n## Review brief\n\n");
        s.push_str(r);
        s.push('\n');
    }

    if let Some(r) = &p.report {
        let text = serde_json::to_string_pretty(r).expect("a report serialises");
        s.push_str(&format!("\n## Report\n\n```json\n{text}\n```\n"));
    }

    s.push_str("\n## Gate record\n\n");
    // After a `reset` the newest check and review need not be those of the head.
    let of_head = fold.checks.iter().rev().find(|c| Some(&c.snapshot) == fold.head.as_ref());
    match of_head.or(fold.checks.last()) {
        Some(step) => {
            // A check that ran nothing points to the step that did.
            let ran = fold
                .steps
                .iter()
                .find(|s| s.block == step.block && s.attempt == step.attempt)
                .and_then(|s| match &s.result.as_ref()?.detail {
                    ResultDetail::Check(c) => c.evidence.as_ref().map(|e| (e.block.clone(), e.attempt)),
                    _ => None,
                })
                .unwrap_or_else(|| (step.block.clone(), step.attempt));
            let out = input.events.iter().rev().find_map(|e| match &e.data {
                EventData::VerifyRecorded(r) if r.block == ran.0 && r.attempt == ran.1 => r.gates.last(),
                _ => None,
            });
            let out = out.map(|g| paths.resolve(&g.out).to_string_lossy().into_owned());
            s.push_str(&format!("- Commit {}, verdict {}, output {}\n", step.snapshot.only_commit(), step.verdict, or_none(out.as_deref())));
        }
        None => s.push_str("- None: no test run was recorded.\n"),
    }
    s.push_str(&selected_lines(fold));

    s.push_str("\n## Commits\n\n");
    match &input.commits {
        Some((log, _)) if log.trim().is_empty() => s.push_str("- None: the branch has no commit after the base.\n"),
        Some((log, stat)) => {
            for l in log.lines() {
                s.push_str(&format!("- {l}\n"));
            }
            s.push_str("\n```text\n");
            s.push_str(stat.trim_end());
            s.push_str("\n```\n");
        }
        None => s.push_str("- Not available: git could not list them.\n"),
    }

    let rounds: Vec<(&StepResult, &crate::event::ReviewDetail)> = input
        .events
        .iter()
        .filter_map(|e| match &e.data {
            EventData::StepResult(r) => match &r.detail {
                ResultDetail::Review(v) => Some((r, v)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    // The reviewers of the steps with several, also of those that ended without a result:
    // what one of them recorded there is in no `step.result`.
    let steps = crate::report::steps_of(fold, input.events);
    let with_reviewers = steps.iter().filter(|x| !x.reviewers.is_empty());
    let mark = |block: &str, attempt: u32| {
        let dropped = steps.iter().any(|x| x.dropped && x.block == block && x.attempt == attempt);
        if dropped { ", dropped" } else { "" }
    };
    let push_reviewers = |s: &mut String, x: &StepLine| {
        for r in &x.reviewers {
            s.push_str(&format!("  - {}\n", r.human()));
        }
    };
    if !rounds.is_empty() || with_reviewers.clone().next().is_some() {
        s.push_str("\n## Review rounds\n\n");
        for (r, v) in &rounds {
            // A failed review records no findings; it ended the build at the head it was given.
            let commit = r.artifact_snapshot("diff-findings").or(fold.head.as_ref()).map(Snapshot::only_commit);
            let (blocking, minor) = finding_counts(&v.findings);
            s.push_str(&format!(
                "- Attempt {}: commit {}, {}, {blocking} blocking and {minor} minor findings{}\n",
                r.attempt,
                or_none(commit),
                r.verdict,
                mark(&r.block, r.attempt),
            ));
            if let Some(x) = with_reviewers.clone().find(|x| x.block == r.block && x.attempt == r.attempt) {
                push_reviewers(&mut s, x);
            }
        }
        for x in with_reviewers.filter(|x| x.verdict.as_deref() == Some("interrupted")) {
            s.push_str(&format!("- Attempt {}: ended without a result ({}){}\n", x.attempt, or_none(x.reason.as_deref()), mark(&x.block, x.attempt)));
            push_reviewers(&mut s, x);
        }
    }
    let mut kept = rounds.iter().rev().filter(|(r, _)| mark(&r.block, r.attempt).is_empty());
    // A build that ends `done` left the commit that others were about ([`Fold::reported_review`]).
    let newest = kept.clone().next().filter(|_| fold.reported_review().is_some());
    if let Some((newest, last)) = kept.find(|(r, _)| r.artifact_snapshot("diff-findings") == fold.head.as_ref()).or(newest) {
        // The newest round's findings stay open: its minor ones, and its blocking ones
        // when it rejected.
        let open: Vec<&crate::event::Finding> = last.findings.iter().filter(|f| f.severity == Severity::Minor || newest.verdict == Verdict::Rejected).collect();
        if !open.is_empty() {
            s.push_str("\n## Open findings\n\n");
            for f in open {
                let at = f.location.as_deref().map(|w| format!(" ({w})")).unwrap_or_default();
                let who = f.reviewer.as_ref().map(|r| format!(" from {r}")).unwrap_or_default();
                s.push_str(&format!("- {}{who}: {}{at}\n", f.severity, one_line(&f.text)));
            }
        }
    }

    s.push_str("\n## Calls\n\n");
    for l in crate::report::human_steps(&steps).lines() {
        match l.strip_prefix("  ") {
            Some(reviewer) => s.push_str(&format!("  - {reviewer}\n")),
            None => s.push_str(&format!("- {}\n", l.strip_prefix("call: ").unwrap_or(l))),
        }
    }

    let corrections = crate::report::corrections(input.events);
    if !corrections.is_empty() {
        s.push_str("\n## Corrections\n\n");
        s.push_str("The lane was corrected while the build ran. Calls marked `dropped` no longer count; a call marked `kept` has the result of its first arguments.\n\n");
        if let Some(file) = fold.script_file() {
            s.push_str(&format!("- In force: {file} version {}\n", fold.script_version()));
        }
        for c in &corrections {
            s.push_str(&format!("- {}\n", c.human()));
        }
    }

    let answers = crate::brief::answers_from_log(&kept_events(fold, input.events));
    let lost = crate::brief::answers_from_log(&lost_events(fold, input.events));
    if !answers.is_empty() || !lost.is_empty() {
        s.push_str("\n## Questions and answers\n\n");
        let marked = answers.iter().map(|a| (a, "")).chain(lost.iter().map(|a| (a, " (dropped)")));
        for (a, mark) in marked {
            s.push_str(&format!("- Question{mark}: {}\n  Answer: {}\n", one_line(&a.question), one_line(&a.answer)));
        }
    }

    s.push_str("\n## Paths\n\n");
    s.push_str(&format!("- Build folder: {}\n", paths.dir.display()));
    s.push_str(&format!("- Log: {}\n", paths.events().display()));
    s.push_str(&format!("- Worktree: {}\n", layout.worktree(&b.id).display()));
    Some(s)
}

/// What the gate record says of selected entries, nothing when no closed check ran one: a line for
/// each of their runs, one for each later check they stayed out of, and one when the full tests
/// passed a commit such an entry had rejected.
fn selected_lines(fold: &Fold) -> String {
    let mut s = String::new();
    let mut spent: Option<(&StepFact, &GateEntry)> = None;
    let name = |x: &StepFact| format!("{} attempt {}", x.block, x.attempt);
    let checks = fold.steps.iter().filter(|x| !x.gates.is_empty()).filter_map(|x| Some((x, x.result.as_ref()?)));
    for (step, result) in checks {
        let commit = or_none(result.artifact_snapshot("gate-record").map(Snapshot::only_commit));
        let dropped = if step.dropped { ", dropped" } else { "" };
        for g in step.gates.iter().filter(|g| g.is_selected()) {
            let run = g.selected.clone().unwrap_or_default();
            let mut said = match (g.reason, &run.problem) {
                (Some(GateReason::WorktreeChanged), _) if g.result == GateResult::Fail => "left new untracked files in the worktree".into(),
                (Some(GateReason::WorktreeChanged), _) => "changed the worktree".into(),
                (Some(reason), Some(problem)) => format!("no result ({reason}: {problem})"),
                _ => g.selected_answer(),
            };
            if let Some(n) = run.tests {
                said.push_str(&format!(", {n} tests"));
            }
            said.push_str(&format!(", {}.{} s", g.duration_ms / 1000, (g.duration_ms % 1000) / 100));
            if let Some(summary) = &run.summary {
                said.push_str(&format!(": {summary}"));
            }
            s.push_str(&format!("- Selected tests, {}{dropped}, entry {}, commit {commit}: {said}\n", name(step), g.index));
        }
        if let Some((since, by)) = spent {
            let why = if by.reason == Some(GateReason::WorktreeChanged) { "changed the worktree" } else { "rejected the check" };
            s.push_str(&format!("- Selected tests stayed out of {}{dropped}: entry {} {why} in {}\n", name(step), by.index, name(since)));
            let rejected = since.result.as_ref().filter(|r| r.verdict == Verdict::Rejected).and_then(|r| r.artifact_snapshot("gate-record"));
            if result.verdict == Verdict::Ok && rejected.is_some() && rejected == result.artifact_snapshot("gate-record") {
                s.push_str(&format!(
                    "- The full tests passed commit {commit} in {}, the very commit the selected tests had rejected in {}\n",
                    name(step),
                    name(since)
                ));
            }
        }
        spent = spent.or_else(|| step.deciding().filter(|g| g.is_selected()).map(|g| (step, g)));
    }
    s
}

/// The record step's `step.result` for a handoff with these bytes.
pub fn result(step: &StepRef, fold: &Fold, handoff: &[u8]) -> Option<StepResult> {
    let p = fold.ending.as_ref()?;
    Some(StepResult {
        block: step.block.clone(),
        kind: BlockType::Op,
        attempt: step.attempt,
        verdict: Verdict::Ok,
        by: ResultBy::Driver,
        reason: None,
        artifacts: vec![Artifact::file("handoff", HANDOFF, handoff)],
        files: vec![],
        detail: ResultDetail::Record(RecordDetail { outcome: p.outcome }),
    })
}

/// The copy of a record step's handoff in its folder `dir`.
fn own_copy(paths: &BuildPaths, dir: &str) -> PathBuf {
    paths.resolve(dir).join(HANDOFF)
}

/// Gives the record step whose handoff `handoff.md` is, by the SHA-256 in the log, its own copy
/// if it has none: builds made before there were such copies.
fn keep_earlier(paths: &BuildPaths, fold: &Fold) -> io::Result<()> {
    let bytes = match std::fs::read(paths.handoff()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let sha256 = crate::sha256::hex(&bytes);
    let wrote_it = |s: &&StepFact| {
        let artifacts = s.result.iter().flat_map(|r| &r.artifacts);
        s.op == Work::Record && artifacts.into_iter().any(|a| a.kind == "handoff" && a.sha256.as_ref() == Some(&sha256))
    };
    let Some(step) = fold.steps.iter().rev().find(wrote_it) else { return Ok(()) };
    let copy = own_copy(paths, &step.dir);
    if copy.exists() {
        return Ok(());
    }
    create_dir_synced(&paths.resolve(&step.dir))?;
    replace_synced(&copy, &bytes)
}

/// Runs the open record step `step`: in one append, writes its handoff into its folder and as
/// `handoff.md` (synced) and closes the step.
pub fn run(paths: &BuildPaths, clock: &dyn Clock, step: &StepRef, input: &HandoffInput<'_>) -> Result<Appended, AppendError> {
    log::append(&paths.events(), clock, |f| -> Result<_, GuardError> {
        let text = handoff_text(f, input).ok_or_else(|| Refusal("no ending is admitted for the record step".into()))?;
        let r = result(step, f, text.as_bytes()).expect("the ending checked above");
        let events = reducer::close_result(f, None, r)?;
        keep_earlier(paths, f)?;
        if let Some(open) = &f.open {
            create_dir_synced(&paths.resolve(&open.dir))?;
            replace_synced(&own_copy(paths, &open.dir), text.as_bytes())?;
        }
        replace_synced(&paths.handoff(), text.as_bytes())?;
        Ok(events)
    })
}

/// The handoff's section on an ended merge attempt.
fn merge_section(paths: &BuildPaths, m: &MergeState) -> String {
    let mut s = format!("\n## Merge\n\n- Status: {}\n", m.status().as_str());
    let commit = m.ended.as_ref().and_then(|e| e.commit.as_ref());
    s.push_str(&format!("- Target: {}{}\n", m.target, commit.map(|c| format!(" at {c}")).unwrap_or_default()));
    for t in &m.tested {
        let why = t.why().map(|r| format!(" ({})", one_line(&r))).unwrap_or_default();
        let shown = match (&t.same_tree, t.gates.last()) {
            (Some(same), _) => format!(", same tree as {same}"),
            (None, Some(g)) => format!("{why}, output {}", paths.resolve(g.digest.as_ref().unwrap_or(&g.out)).display()),
            (None, None) => why,
        };
        s.push_str(&format!("- Tests on the rebased commit {}: {}{shown}\n", t.commit, t.verdict));
    }
    if let Some(r) = m.merged_untested() {
        s.push_str(&format!("- Tests on the rebased commit {r}: none (the merged tree was not tested)\n"));
    }
    if !m.moved.is_empty() {
        s.push_str(&format!("- Target moved during the tests: {}\n", crate::report::times(m.moved.len())));
    }
    s
}

/// `text`, a handoff, with `line` as its line on the lanefactory; one of an older lanefactory has
/// none and gets it after the outcome. Only the list before the first section is looked at.
fn with_tools(text: &str, line: &str) -> String {
    let head = text.find("\n## ").map_or(text.len(), |i| i + 1);
    let at = |start: &str| {
        let from = text[..head].find(&format!("\n{start}"))? + 1;
        Some((from, from + text[from..].find('\n').map_or(text.len() - from, |i| i + 1)))
    };
    let (from, to) = match (at("- lanefactory: "), at("- Outcome: ")) {
        (Some(own), _) => own,
        (None, Some((_, end))) => (end, end),
        (None, None) => return text.to_string(),
    };
    format!("{}- {line}\n{}", &text[..from], &text[to..])
}

/// The newest record step's own copy of its handoff, and that text with the lanefactory line as the
/// log and `new`, events about to be appended, have it. `None` without a copy. Runs inside an
/// append, so the log is read without its lock.
fn renewed(paths: &BuildPaths, fold: &Fold, new: &[Event]) -> io::Result<Option<(String, String)>> {
    keep_earlier(paths, fold)?;
    let Some(step) = fold.steps.iter().rev().find(|s| s.op == Work::Record && s.result.is_some()) else { return Ok(None) };
    let own = match std::fs::read(own_copy(paths, &step.dir)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => String::from_utf8_lossy(&r?).into_owned(),
    };
    let Some(b) = &fold.build else { return Ok(None) };
    let mut events = log::scan(&std::fs::read(paths.events())?).map_err(|e| io::Error::other(e.to_string()))?.events;
    events.extend_from_slice(new);
    let text = with_tools(&own, &ToolLine::of(b, &events).human());
    Ok(Some((own, text)))
}

/// Writes `handoff.md` again when the record step's own copy does not name every lanefactory of the
/// log: another one went on after the record step. It runs inside the append of `outcome.set`.
pub fn renew_tools(paths: &BuildPaths, fold: &Fold) -> io::Result<()> {
    match renewed(paths, fold, &[])? {
        Some((own, text)) if own != text => replace_synced(&paths.handoff(), text.as_bytes()),
        _ => Ok(()),
    }
}

/// Writes `handoff.md` again, as the record step's own copy, with the lanefactory line renewed, and
/// the section on the merge attempt that `events` end. It runs inside the append of those events. Nothing is written without a
/// handoff, or for events the fold does not take: their append fails.
pub fn add_merge(paths: &BuildPaths, fold: &Fold, events: &[EventData]) -> io::Result<()> {
    let mut after = fold.clone();
    let mut new = Vec::new();
    for d in events {
        let e = Event { v: LOG_VERSION, seq: after.last_seq + 1, ts: String::new(), data: d.clone() };
        if after.apply(&e).is_err() {
            return Ok(());
        }
        new.push(e);
    }
    let Some(m) = &after.merge else { return Ok(()) };
    let Some((_, text)) = renewed(paths, fold, &new)? else { return Ok(()) };
    replace_synced(&paths.handoff(), (text + &merge_section(paths, m)).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::{Call, CallArgs, Ending};
    use crate::event::{AdmittedEnding, BuildCreated, EventData, Origin, Outcome, ReviewPolicy};
    use crate::util::StepClock;

    #[test]
    fn writes_the_handoff_and_closes_the_record_step() {
        let tmp = crate::testutil::TempDir::new("record");
        let root = tmp.path().to_string_lossy().into_owned();
        let paths = Layout::new(tmp.path()).build("b-1");
        std::fs::create_dir_all(&paths.dir).unwrap();
        let clock = StepClock::golden();
        let created = BuildCreated { state_root: root, ..crate::testutil::created("b-1") };
        log::create(&paths.events(), &clock, |f| reducer::create(f, created)).unwrap();
        let step = StepRef { block: "record".into(), attempt: 1 };
        // No ending: refused, no file.
        let input = |goal| HandoffInput { goal, events: &[], commits: None, ended_by: None };
        assert!(matches!(run(&paths, &clock, &step, &input("goal")), Err(AppendError::Refused(_))));
        assert!(!paths.handoff().exists());

        // A failed setup ends the build `fail`.
        let token = "t".to_string();
        log::append(&paths.events(), &clock, |f| {
            let call = Call::new("setup", Work::Setup, &CallArgs::default());
            Ok::<_, GuardError>(vec![EventData::StepOpened(reducer::open_call(f, &call, &token)?)])
        })
        .unwrap();
        let failed = StepResult {
            block: "setup".into(),
            kind: BlockType::Op,
            attempt: 1,
            verdict: Verdict::Failed,
            by: ResultBy::Driver,
            reason: Some("runtime claude not found on PATH".into()),
            artifacts: vec![],
            files: vec![],
            detail: ResultDetail::Setup(crate::event::SetupDetail { worktrees: Default::default(), definitions: Default::default() }),
        };
        log::append(&paths.events(), &clock, |f| Ok::<_, GuardError>(reducer::close_result(f, None, failed)?)).unwrap();
        let ending = Ending {
            label: "record".into(),
            outcome: Outcome::Fail,
            origin: Origin { block: "setup".into(), attempt: Some(1), verdict: Some(Verdict::Failed), reason: Some("runtime claude not found on PATH".into()) },
            question: None,
            limit: None,
            review_policy: ReviewPolicy::Required,
            asked: None,
        };
        log::append(&paths.events(), &clock, |f| Ok::<_, GuardError>(reducer::admit_ending(f, &ending, &token)?)).unwrap();
        let done = run(&paths, &clock, &step, &input("Add retry\n")).unwrap();
        let text = std::fs::read_to_string(paths.handoff()).unwrap();
        for want in [
            "# Handoff: b-1",
            "- Goal: Add retry\n- Outcome: fail\n- lanefactory: t\n- Origin: ",
            "- Origin: block setup, attempt 1, verdict failed",
            "- Reason: runtime claude not found on PATH",
            "- Review: unreviewed\n- Head commit: base",
            "## Commits\n\n- Not available: git could not list them.\n",
            "## Goal\n\nAdd retry\n",
            "- None: no test run was recorded.",
            "- Worktree: ",
        ] {
            assert!(text.contains(want), "{want:?} in\n{text}");
        }
        let EventData::StepResult(r) = &done.events[0].data else { panic!() };
        let ResultDetail::Record(d) = &r.detail else { panic!() };
        assert_eq!((r.kind, d.outcome), (BlockType::Op, Outcome::Fail));
        assert_eq!(r.artifacts, [Artifact::file("handoff", "handoff.md", text.as_bytes())]);
        assert_eq!(done.fold.artifacts.keys().collect::<Vec<_>>(), ["handoff"], "setup recorded nothing");
        assert!(done.fold.record_closed);

        // Resumed by another lanefactory, twice: named once.
        let me = crate::util::ProcessFacts { pid: 1, started: "s".into(), host: "h".into() };
        for _ in 0..2 {
            log::append(&paths.events(), &clock, |f| Ok::<_, GuardError>(reducer::driver_started(f, &me, vec![], "t2")?)).unwrap();
        }
        let snap = log::read(&paths.events()).unwrap();
        let text = handoff_text(&snap.fold, &HandoffInput { events: &snap.events, ..input("goal") }).unwrap();
        assert!(text.contains("\n- lanefactory: t; resumed with t2\n"), "{text}");
        assert!(text.contains("\n## Calls\n\n- setup"), "{text}");
    }

    #[test]
    fn the_lanefactory_line_is_renewed_in_the_list_only() {
        let goal = "\n## Goal\n\n- Outcome: x\n- lanefactory: goal\n";
        let line = "lanefactory: a; resumed with b";
        let want = format!("# Handoff: b\n\n- Goal: g\n- Outcome: pass\n- {line}\n- Origin: o\n{goal}");
        for own in ["- lanefactory: a\n", ""] {
            let text = format!("# Handoff: b\n\n- Goal: g\n- Outcome: pass\n{own}- Origin: o\n{goal}");
            assert_eq!(with_tools(&text, line), want);
        }
        assert_eq!(with_tools(goal, line), goal, "no list, no line");
    }

    #[test]
    fn every_admitted_ending_records_the_handoff() {
        let step = StepRef { block: "record".into(), attempt: 1 };
        for outcome in [Outcome::Pass, Outcome::Fail, Outcome::Blocked, Outcome::Limit] {
            let origin = Origin { block: "verify".into(), attempt: None, verdict: None, reason: None };
            let ending = AdmittedEnding {
                outcome,
                origin,
                limit_kind: None,
                question: None,
                review_policy: ReviewPolicy::Required,
                merge: true,
                report: None,
                summary: None,
            };
            let fold = Fold { ending: Some(ending), ..Fold::default() };
            let r = result(&step, &fold, b"text").unwrap();
            assert_eq!((r.verdict, r.artifacts), (Verdict::Ok, vec![Artifact::file("handoff", "handoff.md", b"text")]), "{outcome}");
        }
    }
}
