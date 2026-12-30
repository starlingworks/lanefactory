//! The history of a build as its chooser sees it ([`crate::chooser`]): the calls in order with
//! their arguments, results and tries, and the call that has not finished, if any.
//!
//! A call is one use of a label. It is finished by a result `ok`, `rejected` or `failed`; a
//! try that asked a question or left no result is followed by another try of the same call.
//! The record step belongs to the ending, not to the calls, and the engine's own check of the
//! final commit ([`crate::rules::FINAL_CHECK`]) is no call either: neither is in the history.
//!
//! What a correction dropped is in the log and not in the history: the history,
//! and the events [`kept_events`] gives, are what decides and informs.

use std::borrow::Cow;

use serde_json::{Map, Value};

use crate::event::{CallKept, Event, EventData, GateEntry, LimitHit, Reopened, ResultFile, Snapshot, StepResult, Verdict};
use crate::fold::{Closed, Fold, StepFact};
use crate::layout::{BuildPaths, CALL};
use crate::rules::is_final_check;
use crate::sha256;
use crate::work::Work;

/// One step of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Try {
    /// The ordinal of the step in the build.
    pub n: u32,
    /// The count of opens of the label.
    pub attempt: u32,
    /// The SHA-256 of its `call.json`, as in the log.
    pub args_sha256: String,
    /// The step folder, relative to the build folder.
    pub dir: String,
    /// How it ended; none while it is open.
    pub closed: Option<Closed>,
    /// The `reopened` events between this step and the next call.
    pub reopened: Vec<Reopened>,
}

/// A call the build made.
#[derive(Debug, Clone, PartialEq)]
pub struct PastCall {
    /// The label, `<label>#<n>` from its second use on.
    pub id: String,
    pub label: String,
    /// Which use of the label, dropped calls not counted.
    pub use_n: u32,
    pub op: Work,
    pub args: Map<String, Value>,
    pub args_sha256: String,
    /// `ok`, `rejected` or `failed`; none while the call has not finished.
    pub verdict: Option<Verdict>,
    /// The result files of the newest try, with the SHA-256 the log has. An unfinished call
    /// has the reviews recorded in it.
    pub files: Vec<ResultFile>,
    /// The head before the call, and after it once finished.
    pub before: Option<Snapshot>,
    pub after: Option<Snapshot>,
    pub tries: Vec<Try>,
    /// Of the newest try: where a script asked for it, the gate entries its check ran, and its
    /// result.
    pub line: Option<String>,
    pub gates: Vec<GateEntry>,
    pub result: Option<StepResult>,
    /// The other arguments a corrected script may ask for the finished call with.
    pub kept: Vec<CallKept>,
}

/// A file of the history that is not as the log has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub call: String,
    /// Where a script asked for the call.
    pub line: Option<String>,
    pub message: String,
}

/// What a chooser decides from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    pub finished: Vec<PastCall>,
    /// The newest call when it has not finished. A call dropped for another one is in
    /// neither.
    pub unfinished: Option<PastCall>,
    /// The number of steps with a session, those of dropped calls included.
    pub sessions: u32,
    pub head: Option<Snapshot>,
    /// The limit the build stands at.
    pub limit: Option<LimitHit>,
    /// Whether a finished call keeps its result when it is asked for with other arguments
    /// ([`Fold::waives`]).
    pub waives: bool,
}

/// The id of the `use_n`-th call of `label`.
pub fn call_id(label: &str, use_n: u32) -> String {
    if use_n > 1 { format!("{label}#{use_n}") } else { label.to_string() }
}

/// Whether a step is one of the engine that is no call: the record step and its own check of
/// the final commit.
fn is_engines(s: &StepFact) -> bool {
    s.op == Work::Record || is_final_check(&s.block, s.op)
}

/// What a step is to the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Of a finished call or of the engine itself.
    Kept,
    /// Of the newest call, which has not finished.
    Unfinished,
    /// Of a call dropped for another one: a new call or the engine's own check opened after it.
    Dropped,
}

fn parts(steps: &[StepFact]) -> Vec<Part> {
    let mut parts = vec![Part::Kept; steps.len()];
    for (i, s) in steps.iter().enumerate() {
        if s.op != Work::Record && s.try_n == 1 {
            parts[..i].iter_mut().filter(|p| **p == Part::Unfinished).for_each(|p| *p = Part::Dropped);
        }
        if is_engines(s) {
            continue;
        }
        parts[i] = Part::Unfinished;
        if s.closed.as_ref().is_some_and(Closed::finishes) {
            parts[..=i].iter_mut().filter(|p| **p == Part::Unfinished).for_each(|p| *p = Part::Kept);
        }
    }
    parts
}

/// The steps of the kept history without those of a call dropped for another one. A step that a
/// correction dropped still ended the unfinished call before it, which does not come back.
fn kept(steps: &[StepFact]) -> impl Iterator<Item = (&StepFact, Part)> {
    steps.iter().zip(parts(steps)).filter(|(s, p)| *p != Part::Dropped && !s.dropped)
}

/// The first step of the call `id` of the kept history, finished or not.
pub fn first_step<'a>(fold: &'a Fold, id: &str) -> Option<&'a StepFact> {
    kept(&fold.steps).map(|(s, _)| s).find(|s| s.try_n == 1 && !is_engines(s) && call_id(&s.block, s.use_n) == id)
}

/// The history without the arguments of its calls: no file is read.
pub fn outline(fold: &Fold) -> History {
    let none = |_: &StepFact, _| Ok::<_, std::convert::Infallible>(Map::new());
    match History::made(fold, none) {
        Ok(h) => h,
        Err(never) => match never {},
    }
}

/// The label a plain retry names: the unfinished call's, else the newest
/// kept step's, and the setup of a build without a step. The script is not asked: it may well
/// go on with another call.
pub fn continues_at(fold: &Fold) -> String {
    let unfinished = outline(fold).unfinished.map(|c| c.label);
    unfinished.or_else(|| fold.kept_steps().next_back().map(|s| s.block.clone())).unwrap_or_else(|| crate::rules::SETUP.into())
}

/// For each event whether a correction dropped it: what follows the opening of a dropped step,
/// up to the next step or to a correction that goes back. One that does not leaves the newest
/// call as it is: the answer that `resume-build --script --answer` gives after it belongs to the
/// question before it. `events` are those the fold was made from.
fn dropped_events(fold: &Fold, events: &[Event]) -> Vec<bool> {
    let mut dropped = false;
    let of = |e: &Event| {
        match &e.data {
            EventData::StepOpened(s) => dropped = fold.steps.get(s.n as usize - 1).is_some_and(|s| s.dropped),
            EventData::Corrected(c) if c.back.is_some() => dropped = false,
            _ => {}
        }
        dropped
    };
    events.iter().map(of).collect()
}

/// The events without those a correction dropped.
pub fn kept_events<'a>(fold: &Fold, events: &'a [Event]) -> Cow<'a, [Event]> {
    if fold.steps.iter().all(|s| !s.dropped) {
        return Cow::Borrowed(events);
    }
    let dropped = dropped_events(fold, events);
    Cow::Owned(events.iter().zip(dropped).filter(|(_, d)| !d).map(|(e, _)| e.clone()).collect())
}

/// The events a correction dropped, for the reports.
pub fn lost_events(fold: &Fold, events: &[Event]) -> Vec<Event> {
    events.iter().zip(dropped_events(fold, events)).filter(|(_, d)| *d).map(|(e, _)| e.clone()).collect()
}

impl History {
    /// The history of a folded build: reads the `call.json` and result files of every step and
    /// compares them with the SHA-256 in the log. The error names the call and the file that
    /// differs. The files of a dropped call no longer matter and are not read. (An artifact is
    /// compared where it is read: a later step may replace it.) A difference in the files of the
    /// unfinished call comes beside the history: it matters only when the script asks for that
    /// call again.
    pub fn compare(fold: &Fold, paths: &BuildPaths) -> Result<(History, Option<Changed>), Changed> {
        let changed = |s: &StepFact, what: String| {
            let call = call_id(&s.block, s.use_n);
            Changed { message: format!("call {call}: {what}"), call, line: s.line.clone() }
        };
        let unreadable = |s: &StepFact, path: &str, e| changed(s, format!("cannot read {path}: {e}"));
        let same = |s: &StepFact, path: &str, got: String, want: &str| {
            if got == want { Ok(()) } else { Err(changed(s, format!("{path} does not match the SHA-256 in the log"))) }
        };
        let files = |s: &StepFact| -> Result<(), Changed> {
            for f in &s.files {
                let got = sha256::file_hex(&paths.resolve(&f.path)).map_err(|e| unreadable(s, &f.path, e))?;
                same(s, &f.path, got, &f.sha256)?;
            }
            Ok(())
        };
        let args = |s: &StepFact| -> Result<Map<String, Value>, Changed> {
            let path = format!("{}/{CALL}", s.dir);
            let bytes = std::fs::read(paths.resolve(&path)).map_err(|e| unreadable(s, &path, e))?;
            same(s, &path, sha256::hex(&bytes), &s.args_sha256)?;
            serde_json::from_slice(&bytes).map_err(|e| changed(s, format!("{path}: {e}")))
        };
        let mut open = None;
        for (s, part) in kept(&fold.steps) {
            match (files(s), part) {
                (Err(c), Part::Unfinished) => open = open.or(Some(c)),
                (r, _) => r?,
            }
        }
        let open = std::cell::RefCell::new(open);
        let history = History::made(fold, |s, part| match (args(s), part) {
            (Err(c), Part::Unfinished) => {
                open.borrow_mut().get_or_insert(c);
                Ok(Map::new())
            }
            (r, _) => r,
        })?;
        Ok((history, open.into_inner()))
    }

    /// The history with the arguments of each step from `args`, no file read here.
    pub fn of(fold: &Fold, args: impl Fn(&StepFact) -> Result<Map<String, Value>, String>) -> Result<History, String> {
        History::made(fold, |s, _| args(s))
    }

    fn made<E>(fold: &Fold, args: impl Fn(&StepFact, Part) -> Result<Map<String, Value>, E>) -> Result<History, E> {
        let mut calls: Vec<PastCall> = vec![];
        for (s, part) in kept(&fold.steps) {
            let args = args(s, part)?;
            if is_engines(s) {
                if let Some(t) = calls.last_mut().and_then(|c| c.tries.last_mut()) {
                    t.reopened.extend(s.reopened.iter().cloned());
                }
                continue;
            }
            if s.try_n == 1 {
                calls.push(PastCall {
                    id: call_id(&s.block, s.use_n),
                    label: s.block.clone(),
                    use_n: s.use_n,
                    op: s.op,
                    args: Map::new(),
                    args_sha256: String::new(),
                    verdict: None,
                    files: vec![],
                    before: s.before.clone(),
                    after: None,
                    tries: vec![],
                    line: None,
                    gates: vec![],
                    result: None,
                    kept: vec![],
                });
            }
            let c = calls.last_mut().expect("pushed above");
            (c.args, c.args_sha256) = (args, s.args_sha256.clone());
            c.files = s.files.clone();
            c.after = s.after.clone();
            (c.line, c.gates, c.result) = (s.line.clone(), s.gates.clone(), s.result.clone());
            c.kept = s.kept.clone();
            c.verdict = match &s.closed {
                Some(end @ Closed::Result { verdict, .. }) if end.finishes() => Some(*verdict),
                _ => None,
            };
            c.tries.push(Try {
                n: s.n,
                attempt: s.attempt,
                args_sha256: s.args_sha256.clone(),
                dir: s.dir.clone(),
                closed: s.closed.clone(),
                reopened: s.reopened.clone(),
            });
        }
        let unfinished = calls.pop_if(|c| c.verdict.is_none());
        Ok(History { finished: calls, unfinished, sessions: fold.sessions, head: fold.head.clone(), limit: fold.limit.clone(), waives: fold.waives })
    }

    /// Every call in order, the unfinished one last.
    pub fn calls(&self) -> impl Iterator<Item = &PastCall> {
        self.finished.iter().chain(&self.unfinished)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chooser::{Call, CallArgs};
    use crate::event::{ResultBy, ResultDetail, SetupDetail, StepResult};
    use crate::layout::Layout;
    use crate::log;
    use crate::reducer;
    use crate::session::{BuildCtx, open_call};
    use crate::util::StepClock;

    /// A finished setup call with one result file: a changed or missing `call.json` or
    /// result file is an error that names the call and the file.
    #[test]
    fn a_file_changed_after_its_event_is_named() {
        let tmp = crate::testutil::TempDir::new("history");
        let paths = Layout::new(tmp.path()).build("b-1");
        std::fs::create_dir_all(&paths.dir).unwrap();
        let clock = StepClock::golden();
        let created = crate::testutil::created("b-1");
        log::create(&paths.events(), &clock, |f| reducer::create(f, created)).unwrap();
        let mut call = Call::new("setup", Work::Setup, &CallArgs::default());
        call.args.insert("note".into(), "a key the engine does not know".into());
        let s = open_call(BuildCtx { paths: &paths, clock: &clock }, &call, "t").unwrap();
        let out = format!("{}/out.txt", s.dir);
        std::fs::write(paths.resolve(&out), "made\n").unwrap();
        let result = StepResult {
            block: "setup".into(),
            kind: s.kind,
            attempt: 1,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![],
            files: vec![ResultFile::of(&out, b"made\n")],
            detail: ResultDetail::Setup(SetupDetail { worktrees: Default::default(), definitions: Default::default() }),
        };
        let fold = log::append(&paths.events(), &clock, |f| reducer::close_result(f, None, result)).unwrap().fold;

        let read = || match History::compare(&fold, &paths) {
            Ok((h, None)) => Ok(h),
            Ok((_, Some(c))) | Err(c) => Err(c.message),
        };
        let h = read().unwrap();
        assert_eq!((h.finished[0].id.as_str(), &h.finished[0].args), ("setup", &call.args));
        assert_eq!(h.finished[0].files, [ResultFile::of(&out, b"made\n")]);

        for path in [format!("{}/{CALL}", s.dir), out] {
            let file = paths.resolve(&path);
            let good = std::fs::read(&file).unwrap();
            std::fs::write(&file, [&good[..], b" "].concat()).unwrap();
            assert_eq!(read().unwrap_err(), format!("call setup: {path} does not match the SHA-256 in the log"));
            std::fs::remove_file(&file).unwrap();
            let gone = read().unwrap_err();
            assert!(gone.starts_with(&format!("call setup: cannot read {path}: ")), "{gone}");
            std::fs::write(&file, good).unwrap();
            assert!(read().is_ok());
        }

        // The files of the unfinished call come apart, those of a dropped one do not count.
        let ctx = BuildCtx { paths: &paths, clock: &clock };
        let mut check = Call::new("smoke", Work::Check, &CallArgs::default());
        check.line = Some("lane.py:4".into());
        let s = open_call(ctx, &check, "t").unwrap();
        let step = crate::event::StepRef { block: s.block.clone(), attempt: s.attempt };
        let stopped = |f: &Fold| reducer::interrupt(f, &step, crate::event::InterruptReason::DriverStopped, None, None, 90);
        let fold = log::append(&paths.events(), &clock, stopped).unwrap().fold;
        std::fs::write(paths.resolve(&format!("{}/{CALL}", s.dir)), "{\"a\":1}").unwrap();
        let (h, open) = History::compare(&fold, &paths).unwrap();
        assert_eq!(h.unfinished.unwrap().id, "smoke");
        let open = open.unwrap();
        assert_eq!((open.call.as_str(), open.line.as_deref()), ("smoke", Some("lane.py:4")));
        assert_eq!(open.message, "call smoke: steps/02-smoke-a1/call.json does not match the SHA-256 in the log");
        open_call(ctx, &Call::new("other", Work::Check, &CallArgs::default()), "t").unwrap();
        let fold = log::read(&paths.events()).unwrap().fold;
        let (h, open) = History::compare(&fold, &paths).unwrap();
        assert_eq!((h.unfinished.unwrap().id.as_str(), open), ("other", None));
    }
}
