//! Builds in memory, through the reducer's guards and the fold, with no file and no process:
//! what every step gives is chosen at its choice points. `tests/script_routes.rs` runs lane
//! scripts so, with a real Python.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use super::{BASE, GOAL, ID, TempDir, world};
use lanefactory::chooser::{Chooser, Next};
use lanefactory::event::*;
use lanefactory::history::History;
use lanefactory::layout::BuildPaths;
use lanefactory::script::{HelperDir, Python, RUNNER};
use lanefactory::scriptchooser::{Script, ScriptChooser};
use lanefactory::sha256;

/// Gives a driver its chooser.
pub type Make<'a> = dyn Fn() -> Box<dyn Chooser + 'a> + 'a;

/// How a choice point goes: what the step's session or check gives, or how it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The default: go on, `ok`.
    Ok,
    /// A change that leaves the head where it is (every finding disputed).
    Disputed,
    Rejected,
    Failed,
    Blocked,
    NoResult,
    Timeout,
    Usage,
    /// The driver is stopped, then the build resumed.
    Stopped,
    /// The driver is gone with the step open; resuming closes it.
    Lost,
    /// As `Lost`, before the session's `session.started`.
    LostEarly,
    SpawnFailed,
    /// A time or usage stop whose `limit.hit` was torn off the log.
    TornTimeout,
    TornUsage,
    /// Before a step opens: the build stops and is resumed (twice).
    Pause,
    PauseTwice,
}

pub use Choice::*;

const PAUSES: &[Choice] = &[Ok, Pause, PauseTwice];

/// What a step of this kind can do, the default first.
pub fn choices(block: &str, repairs: bool) -> &'static [Choice] {
    match block {
        // A build stopped during setup is not resumed.
        "setup" => &[Ok, Failed],
        "verify" => &[Ok, Rejected, Failed, Stopped, Lost],
        "review" => &[Ok, Rejected, Failed, NoResult, Timeout, Usage, Stopped, Lost, LostEarly, SpawnFailed, TornTimeout, TornUsage],
        "record" => &[Ok, Stopped, Lost],
        _ if repairs => &[Ok, Disputed, Failed, Blocked, NoResult, Timeout, Usage, Stopped, Lost, LostEarly, SpawnFailed, TornTimeout, TornUsage],
        _ => &[Ok, Failed, Blocked, NoResult, Timeout, Usage, Stopped, Lost, LostEarly, SpawnFailed, TornTimeout, TornUsage],
    }
}

fn step_ref(s: &StepOpened) -> StepRef {
    StepRef { block: s.block.clone(), attempt: s.attempt }
}

/// The engine under the routes: the log in memory, its fold, and who says what comes next.
mod engine {
    use super::*;
    use lanefactory::chooser::Chooser;
    use lanefactory::fold::Fold;
    use lanefactory::history::History;
    use lanefactory::log::Refusal;
    use lanefactory::reducer::{self, Next};
    use lanefactory::rules::{self, Ruled};

    pub struct Engine<'a> {
        make: &'a Make<'a>,
        chooser: Box<dyn Chooser + 'a>,
        /// The arguments of every step, as its `call.json` would have them.
        args: Vec<serde_json::Map<String, serde_json::Value>>,
        pub events: Vec<Event>,
        pub fold: Fold,
    }

    impl<'a> Engine<'a> {
        pub fn new(make: &'a Make<'a>, created: BuildCreated) -> Engine<'a> {
            let mut e = Engine { make, chooser: make(), args: vec![], events: vec![], fold: Fold::default() };
            e.append(|f| reducer::create(f, created));
            e
        }

        pub fn append(&mut self, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, Refusal>) {
            for data in guard(&self.fold).unwrap_or_else(|r| panic!("refused: {}", r.0)) {
                self.push(data);
            }
        }

        pub fn push(&mut self, data: EventData) {
            let event = Event { v: LOG_VERSION, seq: self.events.len() as u64 + 1, ts: String::new(), data };
            self.fold.apply(&event).unwrap_or_else(|m| panic!("{:?}: {m}", event.data));
            self.events.push(event);
        }

        fn history(&self) -> History {
            History::of(&self.fold, |s| Result::Ok(self.args[s.n as usize - 1].clone())).unwrap()
        }

        fn choose(&self) -> lanefactory::chooser::Next {
            self.chooser.next(&self.history())
        }

        /// Goes on to the next open step; none once the build has its outcome.
        pub fn open_next(&mut self) -> Option<StepOpened> {
            loop {
                match reducer::next(&self.fold) {
                    next @ (Next::Choose | Next::Record) => {
                        let args;
                        if next == Next::Record {
                            // As `call.json` of the record step before has them.
                            let before = self.fold.steps.iter().rev().find(|s| s.op == lanefactory::work::Work::Record);
                            args = before.map(|s| self.args[s.n as usize - 1].clone()).unwrap_or_default();
                            self.append(|f| Result::Ok(vec![EventData::StepOpened(reducer::reopen_record(f, &args, "t")?)]));
                        } else {
                            match rules::settle(&self.fold, self.choose()) {
                                Ruled::Call(c) => {
                                    self.append(|f| Result::Ok(vec![EventData::StepOpened(reducer::open_call(f, &c, "t")?)]));
                                    args = c.args;
                                }
                                Ruled::End(e) => {
                                    self.append(|f| reducer::admit_ending(f, &e, "t"));
                                    args = reducer::ending_call(&e).args;
                                }
                                Ruled::Halt(_) => {
                                    self.append(|f| reducer::driver_released(f, 1, ReleaseReason::Error));
                                    self.reopen(None);
                                    continue;
                                }
                                other => panic!("{other:?}"),
                            }
                        }
                        self.args.push(args);
                        let Some(EventData::StepOpened(s)) = self.events.last().map(|e| &e.data) else { panic!("no step opened") };
                        return Some(s.clone());
                    }
                    Next::SetOutcome => self.append(reducer::set_outcome),
                    Next::Done(_) => return None,
                    other => panic!("{other:?}"),
                }
            }
        }

        pub fn reopen(&mut self, answer: Option<&str>) {
            // As the driver: a script is not asked for a resume.
            let newest = || self.fold.steps.last().unwrap().block.clone();
            let at = reducer::needs_chooser(&self.fold).then(|| self.history().unfinished.map_or_else(newest, |c| c.label));
            self.append(|f| reducer::reopen(f, answer, at.as_deref(), None));
            // The next driver has a chooser of its own.
            self.chooser = (self.make)();
        }

        /// The outcome a record step records.
        pub fn ending(&self) -> Outcome {
            self.fold.ending.as_ref().expect("an ending").outcome
        }
    }

    /// The `step.result` of `s`.
    pub fn result(s: &StepOpened, verdict: Verdict, artifacts: Vec<Artifact>, detail: ResultDetail) -> StepResult {
        StepResult {
            block: s.block.clone(),
            kind: s.kind,
            attempt: s.attempt,
            verdict,
            by: ResultBy::Driver,
            reason: (verdict == Verdict::Failed).then(|| "gave up".to_string()),
            artifacts,
            files: match &detail {
                ResultDetail::Change(d) => vec![ResultFile::of(&d.result, b"")],
                ResultDetail::Design(d) => vec![ResultFile::of(&d.result, b"")],
                ResultDetail::Review(d) => vec![ResultFile::of(&d.result, b"")],
                _ => vec![],
            },
            detail,
        }
    }
}

use engine::Engine;

/// A lane script as the builds here run it: what makes its choosers.
pub struct LaneScript {
    file: PathBuf,
    /// The session limit of its builds.
    sessions: u32,
    python: Python,
    helper: HelperDir,
    /// The build folder, with the note every design of these builds gives.
    build: TempDir,
}

/// One script for all drivers of a build.
struct Kept(Rc<ScriptChooser<'static>>);

impl Chooser for Kept {
    fn next(&self, history: &History) -> Next {
        self.0.next(history)
    }
}

impl LaneScript {
    pub fn new(file: &Path, sessions: u32) -> LaneScript {
        let build = TempDir::new("routes");
        std::fs::write(build.path().join("design.md"), "note").unwrap();
        let python = Python::find(std::env::var_os("PATH").as_deref()).unwrap();
        LaneScript { file: file.to_path_buf(), sessions, python, helper: HelperDir::write().unwrap(), build }
    }

    fn chooser(&self) -> ScriptChooser<'static> {
        let files = Box::new(|_: &str, _: &str| Result::Ok(vec!["a".to_string()]));
        let mut script = Script::new(self.helper.path(RUNNER), self.file.clone(), GOAL, Snapshot::of_only_repo(BASE), files);
        script.python = Some(self.python.clone());
        script.build = BuildPaths { dir: self.build.path().to_path_buf() };
        ScriptChooser::new(script)
    }

    fn created(&self) -> BuildCreated {
        let name = self.file.file_name().unwrap().to_str().unwrap();
        BuildCreated {
            id: ID.into(),
            lane: name.into(),
            lane_hash: sha256::hex(b""),
            repos: vec![RepoEntry {
                name: MAIN_REPO.into(),
                repo: "/repo/.git".into(),
                root_commit: BASE.into(),
                target: "main".into(),
                base: BASE.into(),
                branch: format!("lanefactory/{ID}"),
                profile_sha256: sha256::hex(b""),
            }],
            state_root: "/state".into(),
            goal_sha256: sha256::hex(b""),
            tool: "test".into(),
            merge: false,
            merge_tests: false,
            review_first: false,
            review_brief: None,
            agents: vec![],
            script: Some(ScriptFile { file: format!("script/lane/{name}"), api: 1 }),
            max_sessions: Some(self.sessions),
            args: Default::default(),
        }
    }
}

/// Closes the open step `s` as `choice` says; true when the build has stopped and is resumed.
fn close(e: &mut Engine<'_>, s: &StepOpened, choice: Choice) -> bool {
    let session = s.runs_as == lanefactory::work::RunsAs::Session;
    if session && !matches!(choice, LostEarly | SpawnFailed) {
        let started = SessionStarted {
            block: s.block.clone(),
            attempt: s.attempt,
            pid: 1,
            pgid: 1,
            started: "boot".into(),
            prefix_hash: String::new(),
            definition: String::new(),
            runtime: lanefactory::runtime::RuntimeId::ClaudeCode,
            model: "m".into(),
            effort: None,
            reviewer: None,
            agent: None,
        };
        e.push(EventData::SessionStarted(started));
    }
    let interrupted = |e: &mut Engine<'_>, reason, torn: bool| {
        e.append(|f| {
            let mut out = lanefactory::reducer::interrupt(f, &step_ref(s), reason, None, None, 30)?;
            if torn {
                out.truncate(1);
            }
            Result::Ok(out)
        })
    };
    let verdict = match choice {
        Ok | Disputed => Verdict::Ok,
        Rejected => Verdict::Rejected,
        Failed => Verdict::Failed,
        Blocked => Verdict::Blocked,
        NoResult => {
            interrupted(e, InterruptReason::NoResult, false);
            return false;
        }
        Timeout | TornTimeout => {
            interrupted(e, InterruptReason::Timeout, choice == TornTimeout);
            return choice == TornTimeout;
        }
        Usage | TornUsage => {
            interrupted(e, InterruptReason::UsageLimit, choice == TornUsage);
            return choice == TornUsage;
        }
        Stopped => {
            interrupted(e, InterruptReason::DriverStopped, false);
            return true;
        }
        SpawnFailed => {
            interrupted(e, InterruptReason::SpawnFailed, false);
            return true;
        }
        Lost | LostEarly => return true,
        Pause | PauseTwice => unreachable!("a pause closes no step"),
    };
    let head = e.fold.head.clone().unwrap();
    let ok = verdict == Verdict::Ok;
    let path = format!("{}/result.json", s.dir);
    let question = (verdict == Verdict::Blocked).then(|| format!("question {}?", s.n));
    let (artifacts, detail) = match s.block.as_str() {
        "setup" => (vec![], ResultDetail::Setup(SetupDetail { worktrees: BTreeMap::new(), definitions: BTreeMap::new() })),
        "design" => {
            let note = ok.then(|| Artifact::file("note", "design.md", b"note"));
            (note.into_iter().collect(), ResultDetail::Design(DesignDetail { summary: "s".into(), question, result: path }))
        }
        "implement" => {
            let to = if choice == Disputed { head } else { Snapshot::of_only_repo(&format!("{:040x}", s.n)) };
            let commit = ok.then(|| Artifact::at_snapshot("commit", &to));
            (commit.into_iter().collect(), ResultDetail::Change(ChangeDetail { summary: "s".into(), question, result: path }))
        }
        "review" => {
            let blocking = Finding { severity: Severity::Blocking, text: "no".into(), location: None, reviewer: None };
            let findings = if verdict == Verdict::Rejected { vec![blocking] } else { vec![] };
            let judged = (verdict != Verdict::Failed).then(|| Artifact::at_snapshot("diff-findings", &head));
            (judged.into_iter().collect(), ResultDetail::Review(ReviewDetail { summary: "s".into(), findings, result: path }))
        }
        "record" => (vec![Artifact::file("handoff", "handoff.md", b"h")], ResultDetail::Record(RecordDetail { outcome: e.ending() })),
        // A check that could not run has no result, and the build stops.
        "verify" if verdict == Verdict::Failed => {
            interrupted(e, InterruptReason::CouldNotRun, false);
            e.append(|f| lanefactory::reducer::driver_released(f, 1, ReleaseReason::Error));
            return true;
        }
        "verify" => {
            let (result, exit, reason) = match verdict {
                Verdict::Ok => (GateResult::Pass, Some(0), None),
                _ => (GateResult::Fail, Some(1), Some(GateReason::Exit)),
            };
            let entry = GateEntry {
                gate: "tests".into(),
                index: 0,
                repo: MAIN_REPO.into(),
                argv: vec!["true".into()],
                result,
                exit,
                signal: None,
                reason,
                duration_ms: 1,
                out: format!("{}/gates/0-tests.out", s.dir),
                evidence: Evidence::Full,
                digest: None,
                selected: None,
            };
            let record = VerifyRecorded {
                block: s.block.clone(),
                attempt: s.attempt,
                snapshot: head.clone(),
                contract: None,
                evidence: Evidence::Full,
                verdict,
                gates: vec![entry],
            };
            let detail = ResultDetail::Check(CheckDetail { gate: None, evidence: None });
            let r = engine::result(s, verdict, vec![Artifact::at_snapshot("gate-record", &head)], detail);
            e.append(|f| lanefactory::reducer::close_check(f, record, r));
            return false;
        }
        other => panic!("no result for {other}"),
    };
    let r = engine::result(s, verdict, artifacts, detail);
    e.append(|f| lanefactory::reducer::close_result(f, None, r));
    false
}

/// A check of a commit that passed before runs nothing: its result names
/// the step with the evidence. False for any other step.
fn repeats(e: &mut Engine<'_>, s: &StepOpened) -> bool {
    let head = e.fold.head.clone();
    let Some(evidence) = e.fold.verified.iter().rev().find(|v| Some(&v.snapshot) == head.as_ref()).cloned() else { return false };
    if s.block != "verify" {
        return false;
    }
    let artifacts = vec![Artifact::at_snapshot("gate-record", &evidence.snapshot)];
    let detail = ResultDetail::Check(CheckDetail { gate: None, evidence: Some(evidence) });
    let r = engine::result(s, Verdict::Ok, artifacts, detail);
    e.append(|f| lanefactory::reducer::close_repeated_check(f, r));
    true
}

/// One build: its log, and what each of its choice points offered.
pub struct Build {
    pub events: Vec<Event>,
    pub offered: Vec<&'static [Choice]>,
}

/// Runs one build of `lane`; `pick` decides at each choice point, given its number and what
/// it offers. A resumed build starts its script anew if `fresh`, as a driver does; otherwise
/// one script serves all its drivers: starting Python is what takes the time here.
pub fn run(lane: &LaneScript, fresh: bool, mut pick: impl FnMut(usize, &'static [Choice]) -> Choice) -> Build {
    let kept = Rc::new(lane.chooser());
    let make = || -> Box<dyn Chooser> { if fresh { Box::new(lane.chooser()) } else { Box::new(Kept(kept.clone())) } };
    let mut e = Engine::new(&make, lane.created());
    let mut offered = vec![];
    let mut choose = |choices: &'static [Choice]| {
        offered.push(choices);
        pick(offered.len() - 1, choices)
    };
    loop {
        // A build is resumed only after setup, and not once it has an ending to record.
        if e.fold.setup_closed && e.fold.outcome.is_none() {
            let pauses = match choose(PAUSES) {
                Pause => 1,
                PauseTwice => 2,
                _ => 0,
            };
            for _ in 0..pauses {
                e.reopen(None);
            }
        }
        let Some(s) = e.open_next() else {
            // The outcome is set: an ending that can go on does.
            match e.fold.outcome {
                Some(Outcome::Blocked) => e.reopen(Some("do it")),
                Some(Outcome::Limit) if e.fold.resumable_limit() => e.reopen(None),
                _ => return Build { events: e.events, offered },
            }
            continue;
        };
        // A repeated check can only pass.
        if repeats(&mut e, &s) {
            choose(&[Ok]);
            continue;
        }
        let choice = choose(choices(&s.block, s.repair_of.is_some()));
        if close(&mut e, &s, choice) {
            e.reopen(None);
        }
    }
}

/// The route a log tells.
pub fn route(events: &[Event]) -> String {
    parts(events).join(", ")
}

/// Its parts, one for each step closed, stop, resume and limit, and one for the outcome.
pub fn parts(events: &[Event]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut opened = String::new();
    for e in events {
        match &e.data {
            EventData::StepOpened(s) => {
                opened = format!("{}#{}", s.block, s.attempt);
                if let Some(r) = &s.repair_of {
                    opened += &format!("<{}#{}", r.block, r.attempt);
                }
            }
            EventData::StepResult(r) => {
                let same = r.artifact_snapshot("commit").is_some_and(|s| s.only_commit() != format!("{:040x}", steps(events, e.seq)));
                out.push(match r.verdict {
                    Verdict::Ok if same => format!("{opened} disputed"),
                    Verdict::Ok => opened.clone(),
                    v => format!("{opened} {v}"),
                });
            }
            EventData::StepInterrupted(r) => out.push(format!("{opened} {}", r.reason)),
            EventData::Reopened(r) => {
                out.push(format!("{} {}", if r.answer.is_some() { "answer" } else { "resume" }, r.block));
            }
            EventData::DriverReleased(_) => out.push("stop".into()),
            EventData::LimitHit(l) => out.push(format!("hit {} {} {}", l.limit_kind, l.block, l.value)),
            EventData::OutcomeSet(o) => {
                let origin = o.origin.as_ref().unwrap();
                let mut s = format!("= {} {}/{} from {}", o.outcome, o.verify, o.review, origin.block);
                for part in [
                    origin.attempt.map(|a| format!("#{a}")),
                    origin.verdict.map(|v| format!(" {v}")),
                    origin.reason.as_ref().map(|r| format!(" ({r})")),
                    o.limit_kind.map(|k| format!(" limit {k}")),
                    o.question.as_ref().map(|q| format!(" \"{q}\"")),
                ] {
                    s += &part.unwrap_or_default();
                }
                out.push(s);
            }
            _ => {}
        }
    }
    out
}

/// The number of steps opened up to `seq`: a change's commit is named after it.
fn steps(events: &[Event], seq: u64) -> usize {
    events.iter().filter(|e| e.seq <= seq && matches!(e.data, EventData::StepOpened(_))).count()
}

/// `work` on every item in parallel, given its number too; the results in the order of the items.
fn each<T: Sync, R: Send>(items: &[T], work: impl Fn(usize, &T) -> R + Sync) -> Vec<R> {
    let slots: Vec<(usize, &T, Mutex<Option<R>>)> = items.iter().enumerate().map(|(i, t)| (i, t, Mutex::new(None))).collect();
    world::in_parallel(&slots, |(i, item, slot)| *slot.lock().unwrap() = Some(work(*i, item)));
    slots.into_iter().map(|(_, _, slot)| slot.into_inner().unwrap().expect("every item is worked on")).collect()
}

/// Whether the build with this number starts its script anew at each resume.
fn fresh(i: usize) -> bool {
    i.is_multiple_of(4)
}

/// Every build with up to `depth` choices that are not the default: first the one without any,
/// then those with one, and so on. What a build can vary is known once it has run, so each
/// number of choices is a round of its own.
pub fn enumerate(lane: &LaneScript, depth: usize) -> Vec<Build> {
    let mut all = vec![];
    let mut round: Vec<Vec<(usize, Choice)>> = vec![vec![]];
    for left in (0..=depth).rev() {
        let ran = each(&round, |n, fixed| run(lane, fresh(n), |i, _| fixed.iter().find(|(at, _)| *at == i).map_or(Ok, |(_, c)| *c)));
        let next = round.iter().zip(&ran).flat_map(|(fixed, build)| further(fixed, build));
        round = if left > 0 { next.collect() } else { vec![] };
        all.extend(ran);
    }
    all
}

/// The choices `fixed` of `build` with one more behind them, in each way there is.
fn further(fixed: &[(usize, Choice)], build: &Build) -> Vec<Vec<(usize, Choice)>> {
    let from = fixed.last().map_or(0, |(at, _)| at + 1);
    let mut out = vec![];
    for (at, choices) in build.offered.iter().enumerate().skip(from) {
        // Two pauses in a row only as the one choice that is not the default, or mixed.
        for c in choices[1..].iter().filter(|c| fixed.is_empty() || **c != PauseTwice) {
            out.push([fixed, &[(at, *c)]].concat());
        }
    }
    out
}

/// Builds with many choices that are not the default, from a fixed random sequence.
pub fn mixed(lane: &LaneScript, count: u64) -> Vec<Build> {
    let seeds: Vec<u64> = (1..=count).collect();
    each(&seeds, |n, seed| {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        run(lane, fresh(n), |i, offered| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Every build ends: from here on all goes well.
            if i >= 40 || x % 100 < 45 { Ok } else { offered[(x >> 32) as usize % offered.len()] }
        })
    })
}

/// A build that gives `choice` the first `times` it is offered, only by `block` if given.
pub fn always(lane: &LaneScript, fresh: bool, block: Option<&str>, choice: Choice, times: usize) -> Build {
    let mut left = times;
    run(lane, fresh, |_, offered| {
        if left > 0 && offered.contains(&choice) && block.is_none_or(|b| offered == choices(b, false)) {
            left -= 1;
            return choice;
        }
        Ok
    })
}

/// The builds of `lane` whose routes are recorded: every one with up to `depth` choices that are
/// not the default, those that repeat one choice, and `count` mixed ones; those that go the same
/// way once.
pub fn suite(lane: &LaneScript, depth: usize, count: u64) -> Vec<Build> {
    let mut builds = enumerate(lane, depth);
    let mut repeated: Vec<(Option<&str>, Choice, usize)> = vec![];
    for choice in [Rejected, Disputed, Blocked, NoResult, Timeout, Usage, Stopped, Lost, LostEarly, SpawnFailed, TornTimeout, TornUsage] {
        repeated.extend([3, 8].map(|times| (None, choice, times)));
    }
    for block in ["verify", "review"] {
        repeated.extend((2..=8).map(|times| (Some(block), Rejected, times)));
    }
    builds.extend(each(&repeated, |n, (block, choice, times)| always(lane, fresh(n), *block, *choice, *times)));
    builds.extend(mixed(lane, count));
    let mut seen = std::collections::BTreeSet::new();
    builds.retain(|b| seen.insert(route(&b.events)));
    builds
}
