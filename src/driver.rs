//! `start-build` (contract sections 1 to 3): read and check everything before anything is created, claim
//! the build id, take `driver.lock`, append `build.created` and `driver.started`, then drive
//! the build in the foreground: fold, ask the chooser what comes next and run it, until the
//! record step has closed and the outcome is set. An admitted ending is finished without
//! asking again.
//!
//! The stop flag is checked before the id claim and immediately before `build.created`
//! (a stop there exits 130 with the claimed folder removed), at the top of every
//! loop turn, and by everything that waits on a process. After `build.created` an
//! interruption is logged: `step.interrupted` `driver-stopped` for an open step, then
//! `driver.released` `interrupted`, exit 130.
//!
//! A session that cannot be spawned is retried in the same open step after 1 s, 4 s and
//! 16 s; the waits poll the stop flag. After the fourth failed try the step
//! closes `spawn-failed`, `driver.released` `error`, exit 1.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::agentfile::{self, AgentFiles};
use crate::brief::{self, AgentText, StepKind};
use crate::brief_sources::{BuildFacts, Sources, Unfit};
use crate::builds;
use crate::cancel::{self, ProcessControl, StopTimes};
use crate::checklane;
use crate::chooser::{Call, CallArgs, Chooser, Ending, Next as Answer, SCRIPT};
use crate::cli::{AnswerSource, Args, CmdError, GoalSource, ResumeArgs, StartArgs, check_answer, error_json, human_final};
use crate::command::{self, Execution, Settled};
use crate::definition::{self, PRIMER_PATH};
use crate::envfile;
use crate::event::{
    AgentCopy, Artifact, BuildCreated, CheckDetail, CheckEvidence, EventData, GateReason, InterruptReason, MAIN_REPO, Origin, Outcome, ReleaseReason,
    RepoEntry, ResetDetail, ResultBy, ResultDetail, ScriptFile, ScriptStopped, ScriptVersion, SetupDetail, StepOpened, StepRef, StepResult, StopCause, Verdict,
};
use crate::fold::{Closed, Fold};
use crate::gate::{self, Gated, KILL_GRACE};
use crate::gitlock::{self, Locks};
use crate::history::{History, call_id, continues_at, kept_events};
use crate::launch::{self, BuildEnv};
use crate::layout::{
    BuildPaths, GATES, HELPER_DIR, LANE_DIR, Layout, OUTPUT_LOG, RUN_STDERR, RUN_STDOUT, SCRIPT_LANE, create_dir_synced, resolve_state_root, run_dir,
    script_dir, write_synced,
};
use crate::lock::{self, DriverLock};
use crate::log::{self, AppendError, Appended, GuardError, Refusal, Snapshot};
use crate::merge;
use crate::profile::{self, Classes, MachineConfig, Profile, RuntimeLookup};
use crate::reducer::{self, Correction, Next};
use crate::repo::Repo;
use crate::report::{FinalLine, ending_request, exit_code, start_build_exit};
use crate::restore::{self, Place, Restored, Saved};
use crate::reviewers::{self, Joined, Over, ReviewerSession};
use crate::rules::{self, Ruled};
use crate::script::{self, FrozenScript, LANES, Python, RUNNER};
use crate::scriptchooser::{self, RunArgs, Script, ScriptChooser};
use crate::scripthost::{self, Prints, Stop};
use crate::session::{self, BuildCtx, SessionError};
use crate::setup::{self, SetupEnd, SetupInput};
use crate::sha256;
use crate::slug;
use crate::util::{self, Clock, ProcessFacts, TokenSource};
use crate::work::{BlockType, Work};

/// The profile's path in the repository, read at the base commit.
pub const PROFILE_PATH: &str = ".lanefactory/profile.toml";

/// Waits the driver uses; tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Times {
    /// TERM-to-KILL grace when a session is stopped.
    pub kill_grace: Duration,
    /// Replaces the profile's step timeout as the wall-clock limit of a session (the
    /// recorded `limit.hit` value stays `step_timeout_m`); `None` in a real build.
    pub step_timeout: Option<Duration>,
    /// The environment file's sourcing limit.
    pub source_limit: Duration,
    /// The waits before the three spawn retries.
    pub spawn_waits: [Duration; 3],
    /// The limit of each git command of the automatic merge (M2.1 merge mechanics step 11).
    pub merge_git_limit: Duration,
    /// How long a lane script may run without a request.
    pub request_timeout: Duration,
    /// The most calls of a build.
    pub calls_max: usize,
    /// How long a look at the git lock files waits while a process may hold one.
    pub lock_wait: Duration,
}

/// The waits before the spawn retries of a real build: 1 s, 4 s, 16 s (D38).
pub const SPAWN_WAITS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(4), Duration::from_secs(16)];

/// How often a spawn wait looks at the stop flag.
const STOP_POLL: Duration = Duration::from_millis(100);

/// The waits of a real build.
pub const TIMES: Times = Times {
    kill_grace: KILL_GRACE,
    step_timeout: None,
    source_limit: envfile::SOURCE_LIMIT,
    spawn_waits: SPAWN_WAITS,
    merge_git_limit: merge::GIT_LIMIT,
    request_timeout: scripthost::REQUEST_TIMEOUT,
    calls_max: scripthost::CALLS_MAX,
    lock_wait: gitlock::LOCK_WAIT,
};

/// Where a test may end the driver as if it was killed: nothing more is written, and the
/// script ends with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// Between two steps of the driver, with this many events in the log.
    Logged(u64),
    /// While the worktree goes back to the logged head, also in a correction.
    Restore(restore::Point),
    /// Between the end of a command of the script and its record.
    Run(command::Point),
    /// In a correction: the new version of the lane is stored.
    Stored,
    /// In a correction: its event is written, branch and worktree are as they were.
    Corrected,
    /// In a correction: branch and worktree are where it goes back to.
    Back,
}

/// How the spawn retries of one session step ended.
#[derive(Debug)]
pub(crate) enum Retried<T> {
    /// A try that spawned (whatever happened after), or an error other than a spawn error,
    /// which is not retried.
    Done(Result<T, SessionError>),
    /// Every try failed to spawn.
    GaveUp,
    /// The stop flag was set during a wait.
    Stopped,
}

/// Sleeps for `d` unless the stop flag is set first, looking at it every 100 ms; true when
/// stopped.
fn stoppable_wait(d: Duration, stop: &AtomicBool) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(STOP_POLL));
    }
}

/// One first try plus one retry after each of `waits`. Only a spawn error is retried
/// (every spawn error alike); `failed` hears of each with its 1-based try number. A stop
/// during a wait ends the retries.
fn with_spawn_retries<T>(
    waits: &[Duration],
    stop: &AtomicBool,
    mut try_once: impl FnMut() -> Result<T, SessionError>,
    mut failed: impl FnMut(usize, &std::io::Error),
) -> Retried<T> {
    for n in 1..=waits.len() + 1 {
        match try_once() {
            Err(SessionError::Spawn(e)) => failed(n, &e),
            other => return Retried::Done(other),
        }
        if let Some(&d) = waits.get(n - 1)
            && stoppable_wait(d, stop)
        {
            return Retried::Stopped;
        }
    }
    Retried::GaveUp
}

/// [`with_spawn_retries`] around the session of `what` whose folder is `dir`: each failed
/// try is one line on the driver's stderr and in the folder's `stderr.log`.
pub(crate) fn retry_spawns<T>(waits: &[Duration], stop: &AtomicBool, dir: &Path, what: &str, try_once: impl FnMut() -> Result<T, SessionError>) -> Retried<T> {
    let tries = waits.len() + 1;
    let mut lines = String::new();
    with_spawn_retries(waits, stop, try_once, |n, e| {
        let line = format!("lanefactory: could not start {what} (try {n} of {tries}): {e}\n");
        eprint!("{line}");
        // Each try recreates stderr.log; it keeps every failed try's line.
        lines.push_str(&line);
        let _ = std::fs::write(dir.join(crate::layout::STDERR_FILE), lines.as_bytes());
    })
}

/// What `start-build` needs from outside, injected for tests.
pub struct Deps<'a> {
    pub clock: &'a dyn Clock,
    pub tokens: &'a dyn TokenSource,
    /// This process, as `driver.started` records it.
    pub me: ProcessFacts,
    /// Reads one variable of the driver's environment.
    pub env: &'a (dyn Fn(&str) -> Option<OsString> + Sync),
    /// The driver's whole environment (the environment file is sourced from its allowed
    /// part).
    pub env_vars: Vec<(OsString, OsString)>,
    /// The current directory: its repository is the build's.
    pub cwd: PathBuf,
    /// The `lanefactory` executable sessions start as `mcp-server` and `hook-result`.
    pub tool_exe: PathBuf,
    /// The argument list `driver.started` records.
    pub command: Vec<String>,
    pub times: Times,
    /// Faults injected into the automatic merge ([`merge::no_faults`] in the binary): a
    /// failing git command or a driver that dies at a [`merge::Point`] (M2.1 tests).
    pub merge_faults: &'a dyn Fn(merge::Point) -> Option<merge::Fault>,
    /// Whether the driver ends at a [`Point`]; none in the binary.
    pub dies: Option<&'a dyn Fn(Point) -> bool>,
}

/// A build that is not created yet: everything read and checked before it is (steps 1 to 4 of
/// the flow). Only [`prepare`] makes one; a resume has the log and the frozen files instead.
struct NewBuild {
    p: Prepared,
    domain: String,
    /// The session limit the build is created with.
    max_sessions: u32,
    root_commit: String,
    goal_bytes: Vec<u8>,
    /// What the build freezes: the committed profile, with the machine config's reviewers
    /// when they apply ([`profile::with_machine_reviewers`]).
    profile_bytes: Vec<u8>,
    /// The agent files the profile names, by path, read once from the base commit.
    agent_bytes: Vec<(String, Vec<u8>)>,
}

/// What a driver works with, whether it started the build or resumes it.
struct Prepared {
    layout: Layout,
    repo: Repo,
    target: String,
    base: String,
    goal: String,
    /// The frozen profile.
    profile: Profile,
    /// What the agent files the profile names say, by path. They are read once, at a start
    /// from the base commit and at a resume from the build's copies.
    agents: AgentFiles,
    /// The script that drives the build.
    script: ScriptLane,
    classes: Classes,
    env_file: Option<String>,
    runtime: RuntimeLookup,
    primer: Option<Vec<u8>>,
    file_map: String,
    /// Whether the build merges after a pass: not `--no-merge` and the profile's `merge`,
    /// frozen in `build.created` (merge mechanics step 1).
    merge: bool,
    /// What the lane script sees as `lane.args`, frozen in `build.created`.
    args: Args,
    /// The `--review-brief` text, frozen in `build.created` (D67).
    review_brief: Option<String>,
    /// Whether a change is reviewed before the full tests run on it, frozen in `build.created`
    /// (D92): a resume takes it from there and never from the profile.
    review_first: bool,
}

/// The lane script of a build.
struct ScriptLane {
    /// The version, 1 in a new build ([`script_dir`]).
    version: u32,
    /// The file's name in its folder.
    file: String,
    /// What a new build records as its lane: the name of a built-in, else `file`.
    name: String,
    /// `lane_hash`, or the hash of a later version.
    hash: String,
    /// What is still to be written into the build folder; none when it is there.
    copy: Option<FrozenScript>,
    /// As found before the build was created; a resume looks when the script starts.
    python: Option<Python>,
}

impl ScriptLane {
    /// The built-in lane `name`, if there is one. It is part of this binary and tested with it,
    /// so it is not checked here.
    fn builtin(name: &str, deps: &Deps<'_>) -> Result<Option<ScriptLane>, CmdError> {
        let Some(copy) = FrozenScript::builtin(name) else { return Ok(None) };
        let python = Python::find((deps.env)("PATH").as_deref()).map_err(CmdError::refused)?;
        Ok(Some(ScriptLane { name: name.to_string(), ..ScriptLane::new(copy, python) }))
    }

    fn new(copy: FrozenScript, python: Python) -> ScriptLane {
        ScriptLane { version: 1, file: copy.file.clone(), name: copy.file.clone(), hash: copy.hash(), copy: Some(copy), python: Some(python) }
    }

    /// Reads the lane file `file` as given on the command line of `command`, and checks it
    /// ([`ScriptLane::check`]).
    fn read(file: &str, (goal, args): (&str, &Args), command: &str, deps: &Deps<'_>, stop: &AtomicBool) -> Result<ScriptLane, CmdError> {
        let path = deps.cwd.join(file);
        if !path.is_file() {
            return Err(CmdError::refused(format!("no lane file {file}")));
        }
        ScriptLane::check(FrozenScript::read(&path).map_err(CmdError::refused)?, file, (goal, args), command, deps, stop)
    }

    /// Checks the lane as the build will have it: what the name check finds refuses, what the
    /// dry run finds is a warning on stderr.
    fn check(copy: FrozenScript, shown: &str, (goal, args): (&str, &Args), command: &str, deps: &Deps<'_>, stop: &AtomicBool) -> Result<ScriptLane, CmdError> {
        let python = Python::find((deps.env)("PATH").as_deref()).map_err(CmdError::refused)?;
        let dir = copy.unpack().map_err(|e| CmdError::refused(format!("cannot check {shown}: {e}")))?;
        let file = dir.path(&copy.file);
        checklane::check_names(&file, shown, &python, stop).map_err(|e| if e.exit == 130 { e } else { CmdError::refused(e.message) })?;
        let timeout = checklane::TIMEOUT.min(deps.times.request_timeout);
        let run = checklane::dry_run(&file, goal, args, python.clone(), Prints::Discard, timeout, stop);
        if stop.load(Ordering::SeqCst) {
            return Err(checklane::interrupted());
        }
        for p in run.problems {
            eprintln!("{command}: warning: {p}");
        }
        Ok(ScriptLane::new(copy, python))
    }
}

impl Prepared {
    /// The chooser of the build, for its folder `paths`.
    fn script_chooser<'a>(&'a self, paths: &BuildPaths, deps: &'a Deps<'_>, stop: &'a AtomicBool) -> ScriptChooser<'a> {
        let lane = &self.script;
        let reviewers = self.classes.reviewers.iter().map(|(name, _)| name.clone()).collect();
        let files = |from: &str, to: &str| restore::changed_files(&self.repo.toplevel, from, to);
        let dir = paths.resolve(&script_dir(lane.version));
        let runner = dir.join(HELPER_DIR).join(RUNNER);
        let base = crate::event::Snapshot::of_only_repo(&self.base);
        ScriptChooser::new(Script {
            python: lane.python.clone(),
            path: (deps.env)("PATH"),
            args: checklane::script_args(&self.args),
            review_first: self.review_first,
            sha256: lane.hash.clone(),
            prints: Prints::File(dir.join(OUTPUT_LOG)),
            reviewers,
            build: paths.clone(),
            timeout: deps.times.request_timeout,
            calls_max: deps.times.calls_max,
            stop: Some(stop),
            ..Script::new(runner, dir.join(LANE_DIR).join(&lane.file), &self.goal, base, Box::new(files))
        })
    }
}

fn refused<E: fmt::Display>(e: E) -> CmdError {
    CmdError::refused(e.to_string())
}

/// Whether the value of `--lane` is a lane file and no stored name.
pub fn is_lane_file(lane: &str) -> bool {
    lane.ends_with(".py")
}

/// The agent files of a build, parsed, by path.
fn parse_agents(files: &[(String, Vec<u8>)]) -> Result<AgentFiles, CmdError> {
    files.iter().map(|(path, bytes)| Ok((path.clone(), agentfile::parse(path, bytes).map_err(refused)?))).collect()
}

/// Steps 1 to 4: state root, repository, target and base, goal, profile, machine config,
/// lane, agent files, classes, runtime check, and the base commit's primer and file list. Every error is
/// a refusal (exit 2); nothing is created but the state root. A stop while a lane script is
/// checked is exit 130.
fn prepare(args: &StartArgs, deps: &Deps<'_>, stop: &AtomicBool) -> Result<NewBuild, CmdError> {
    let root = resolve_state_root(|k| (deps.env)(k)).map_err(refused)?;
    let repo = Repo::discover(&deps.cwd).map_err(refused)?;
    let (target, base) = repo.target_and_base(args.target.as_deref()).map_err(refused)?;

    let read = |from: &GoalSource, what: &str| -> Result<String, CmdError> {
        let bytes = match from {
            GoalSource::Text(t) => t.clone().into_bytes(),
            GoalSource::File(f) => {
                let p = deps.cwd.join(f);
                std::fs::read(&p).map_err(|e| CmdError::refused(format!("cannot read the {what} file {}: {e}", p.display())))?
            }
        };
        let text = String::from_utf8(bytes).map_err(|_| CmdError::refused(format!("the {what} is not UTF-8")))?;
        if text.trim().is_empty() {
            return Err(CmdError::refused(format!("the {what} is empty")));
        }
        Ok(text)
    };
    let goal = read(&args.goal, "goal")?;
    let goal_bytes = goal.clone().into_bytes();
    let review_brief = match &args.review_brief {
        Some(b) => Some(read(b, "review brief")?.trim().to_string()),
        None => None,
    };

    let mut profile_bytes = repo
        .show_at(&base, PROFILE_PATH)
        .map_err(refused)?
        .ok_or_else(|| CmdError::refused(format!("{PROFILE_PATH} is missing at the base commit of {target}")))?;
    let mut profile = Profile::parse(&profile_bytes).map_err(refused)?;
    let machine = MachineConfig::load(|k| (deps.env)(k)).map_err(refused)?;
    // `--lane` wins over the profile's `lane`, whose default is `feature`.
    // A name is a lane of the repository at the base commit, else a built-in.
    let lane_name = args.lane.as_deref().unwrap_or(&profile.lane);
    let script = if is_lane_file(lane_name) {
        ScriptLane::read(lane_name, (&goal, &args.args), "start-build", deps, stop)?
    } else if let Some(copy) = FrozenScript::at(&repo, &base, lane_name).map_err(CmdError::refused)? {
        let shown = format!("{LANES}/{}", copy.file);
        let instead = if script::LANE_NAMES.contains(&lane_name) { format!(", instead of the built-in lane {lane_name}") } else { String::new() };
        let script = ScriptLane::check(copy, &shown, (&goal, &args.args), "start-build", deps, stop)?;
        eprintln!("start-build: lane {lane_name} from {shown} at {base}{instead}");
        script
    } else {
        let builtin = ScriptLane::builtin(lane_name, deps)?;
        builtin.ok_or_else(|| CmdError::refused(checklane::unknown(&repo, lane_name, &base, &target)))?
    };
    let may_review = script.copy.as_ref().is_none_or(FrozenScript::may_review);
    if !may_review {
        // D67: such a lane runs; what is for a review is unused, with a warning.
        let unused = [(review_brief.is_some(), "the review brief"), (!profile.reviewers.is_empty(), "`[[reviewers]]`")];
        for (_, what) in unused.iter().filter(|(given, _)| *given) {
            eprintln!("start-build: warning: lane {lane_name} never calls review; {what} is not used");
        }
    }
    // The machine config's reviewers are frozen with the profile: a resume reads only that.
    if let Some(frozen) = profile::with_machine_reviewers(&profile_bytes, &profile, &machine, may_review).map_err(refused)? {
        (profile_bytes, profile) = frozen;
    }
    let mut agent_bytes = Vec::new();
    for (at, path) in profile.agent_paths() {
        let bytes = repo.show_at(&base, path).map_err(refused)?;
        agent_bytes.push((path.to_string(), bytes.ok_or_else(|| refused(profile::agent_missing(&at, path, &base, &target)))?));
    }
    let agents = parse_agents(&agent_bytes)?;
    let classes = Classes::resolve(&profile, &agents).map_err(refused)?;
    let env_file = profile::effective_env_file(&machine, &profile).map(str::to_string);
    let path = (deps.env)("PATH");
    let runtime = profile::runtime_check(&classes.runtimes_defined(), env_file.is_some(), path.as_deref()).map_err(refused)?;

    let primer = repo.show_at(&base, PRIMER_PATH).map_err(refused)?;
    let file_map = definition::file_map(&repo.tracked_files(&base).map_err(refused)?);
    let root_commit = repo.root_commit(&base).map_err(refused)?;
    let domain = slug::domain(args.domain.as_deref(), profile.domain.as_deref(), &repo.toplevel);
    let merge = !args.no_merge && profile.merge;
    let max_sessions = args.max_sessions.unwrap_or(profile.max_sessions);
    let review_first = profile.quick_check.is_some();
    for line in classes.agent_lines(&profile, &base) {
        eprintln!("start-build: {line}");
    }
    let p = Prepared {
        layout: Layout::new(root),
        repo,
        target,
        base,
        goal,
        profile,
        agents,
        script,
        classes,
        env_file,
        runtime,
        primer,
        file_map,
        merge,
        args: args.args.clone(),
        review_brief,
        review_first,
    };
    Ok(NewBuild { p, domain, max_sessions, root_commit, goal_bytes, profile_bytes, agent_bytes })
}

/// A claimed build folder with `driver.lock` held (step 5).
struct Claimed {
    id: String,
    paths: BuildPaths,
    /// Held until the process ends (never unlocked).
    _lock: DriverLock,
}

impl Claimed {
    /// Removes the claimed folder, best effort (nothing is kept before `build.created`).
    fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.paths.dir);
    }
}

/// Step 5: the build id claimed (its folder created), `driver.lock` taken, `goal.md`,
/// `profile.toml`, the agent files and the copy of the lane script written. A failure removes
/// the claimed folder (exit 2).
fn claim(new: &NewBuild, deps: &Deps<'_>) -> Result<Claimed, CmdError> {
    let p = &new.p;
    let builds = p.layout.builds();
    std::fs::create_dir_all(&builds).map_err(|e| CmdError::refused(format!("cannot create {}: {e}", builds.display())))?;
    let date = util::local_date_yyyymmdd(deps.clock.now());
    let (id, dir) = slug::claim_id(&builds, &new.domain, &slug::slug(&p.goal), &date, |b| slug::git_branch_exists(&p.repo.toplevel, b)).map_err(refused)?;
    let paths = BuildPaths { dir };
    let files = || -> Result<DriverLock, CmdError> {
        let lock = DriverLock::acquire(&paths.driver_lock(), lock::LOCK_WAIT).map_err(refused)?;
        let write = |path: PathBuf, bytes: &[u8]| write_synced(&path, bytes).map_err(|e| CmdError::refused(format!("cannot write {}: {e}", path.display())));
        write(paths.goal(), &new.goal_bytes)?;
        write(paths.profile(), &new.profile_bytes)?;
        for (path, bytes) in &new.agent_bytes {
            let copy = paths.agent(path);
            let dir = copy.parent().unwrap_or(&paths.dir);
            create_dir_synced(dir).map_err(|e| CmdError::refused(format!("cannot create {}: {e}", dir.display())))?;
            write(copy, bytes)?;
        }
        if let Some(copy) = &p.script.copy {
            copy.write(&paths).map_err(|e| CmdError::refused(format!("cannot copy the lane into {}: {e}", paths.dir.display())))?;
        }
        Ok(lock)
    };
    match files() {
        Ok(lock) => Ok(Claimed { id, paths, _lock: lock }),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&paths.dir);
            Err(e)
        }
    }
}

/// How `create` ended without a build.
enum NotCreated {
    /// The stop flag was set just before `build.created` (exit 130).
    Stopped,
    /// The append failed (exit 1).
    Error(String),
}

/// Step 6: `build.created`, unless the stop flag is set (checked immediately before the
/// append). Either way without a build the claimed folder is removed.
fn create(new: &NewBuild, c: Claimed, deps: &Deps<'_>, stop: &AtomicBool) -> Result<(Claimed, Appended), NotCreated> {
    let p = &new.p;
    if stop.load(Ordering::SeqCst) {
        c.discard();
        return Err(NotCreated::Stopped);
    }
    let data = BuildCreated {
        id: c.id.clone(),
        lane: p.script.name.clone(),
        lane_hash: p.script.hash.clone(),
        repos: vec![RepoEntry {
            name: MAIN_REPO.to_string(),
            repo: p.repo.id(),
            root_commit: new.root_commit.clone(),
            target: p.target.clone(),
            base: p.base.clone(),
            branch: format!("lanefactory/{}", c.id),
            profile_sha256: sha256::hex(&new.profile_bytes),
        }],
        state_root: p.layout.root.to_string_lossy().into_owned(),
        goal_sha256: sha256::hex(&new.goal_bytes),
        tool: crate::BUILD.to_string(),
        merge: p.merge,
        merge_tests: p.merge && p.profile.merge_tests,
        review_first: p.review_first,
        review_brief: p.review_brief.clone(),
        max_sessions: Some(new.max_sessions),
        args: p.args.clone(),
        agents: p.agents.values().map(|a| AgentCopy { path: a.path.clone(), sha256: a.sha256.clone(), left_out: a.left_out.clone() }).collect(),
        script: Some(ScriptFile { file: format!("{SCRIPT_LANE}/{}", p.script.file), api: scripthost::API }),
    };
    match log::create(&c.paths.events(), deps.clock, |f| reducer::create(f, data)) {
        Ok(a) => Ok((c, a)),
        Err(e) => {
            c.discard();
            Err(NotCreated::Error(format!("cannot create the build log: {e}")))
        }
    }
}

/// Writes the final line to `out`, as one JSON object or in the human form.
fn write_final(out: &mut dyn Write, f: &FinalLine, json: bool) {
    let text = if json { format!("{}\n", f.to_json()) } else { human_final(f) };
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Writes an error: the object to `out` with `--json`, else `error: <msg>` on stderr.
fn write_error(out: &mut dyn Write, msg: &str, exit: i32, json: bool) {
    let line = msg.lines().next().unwrap_or("");
    if json {
        let _ = writeln!(out, "{}", error_json(line, exit));
        let _ = out.flush();
    } else {
        eprintln!("error: {line}");
    }
}

/// `start-build`: the exit code. Stdout gets the build id as its first line once the build
/// exists, then the final line (or the error object with `--json`).
pub fn start(args: &StartArgs, deps: &Deps<'_>, stop: &AtomicBool, out: &mut dyn Write) -> i32 {
    let new = match prepare(args, deps, stop) {
        Ok(new) => new,
        Err(e) if e.exit == 130 => {
            eprintln!("lanefactory: interrupted before the build was created");
            return 130;
        }
        Err(e) => {
            write_error(out, &e.message, e.exit, args.json);
            return e.exit;
        }
    };
    if stop.load(Ordering::SeqCst) {
        eprintln!("lanefactory: interrupted before the build was created");
        return 130;
    }
    let claimed = match claim(&new, deps) {
        Ok(c) => c,
        Err(e) => {
            write_error(out, &e.message, e.exit, args.json);
            return e.exit;
        }
    };
    let (claimed, _created) = match create(&new, claimed, deps, stop) {
        Ok(x) => x,
        Err(NotCreated::Stopped) => {
            eprintln!("lanefactory: interrupted before the build was created");
            return 130;
        }
        Err(NotCreated::Error(m)) => {
            write_error(out, &m, 1, args.json);
            return 1;
        }
    };
    let _ = writeln!(out, "{}", claimed.id);
    let _ = out.flush();
    let p = new.p;
    let script = p.script_chooser(&claimed.paths, deps, stop);
    let mut d = Driver { p: &p, c: &claimed, deps, script, stop, json: args.json, out, env: None, env_due: false, saved: None };
    d.drive()
}

/// How `resume-build` stops the sessions of the build's newest step with one before it
/// continues: the processes and stop times of `cancel-build`, injected for tests.
pub struct Stopper<'a> {
    pub procs: &'a dyn ProcessControl,
    pub times: StopTimes,
}

/// The answer's text: `--answer` as checked when parsed, `--answer-file` read from the
/// current directory and checked the same way.
fn answer_text(args: &ResumeArgs, cwd: &Path) -> Result<Option<String>, CmdError> {
    match &args.answer {
        None => Ok(None),
        Some(AnswerSource::Text(t)) => Ok(Some(t.clone())),
        Some(AnswerSource::File(f)) => {
            let p = cwd.join(f);
            let bytes = std::fs::read(&p).map_err(|e| CmdError::refused(format!("cannot read the answer file {}: {e}", p.display())))?;
            let text = String::from_utf8(bytes).map_err(|_| CmdError::refused("the answer file is not UTF-8"))?;
            check_answer(&text).map(Some).map_err(CmdError::refused)
        }
    }
}

/// The build `resume-build` works on: BUILD, else the one build of the current
/// directory's repository with no outcome or `blocked` (one whose log cannot be read
/// counts, so it is refused by name).
fn resume_id(build: Option<&str>, layout: &Layout, cwd: &Path) -> Result<String, CmdError> {
    if let Some(b) = build {
        return Ok(b.to_string());
    }
    let repo = Repo::discover(cwd).map_err(refused)?;
    let refs = builds::list(layout, &repo.id()).map_err(|e| CmdError::refused(format!("builds: {e}")))?;
    match builds::resumable_ones(layout, &refs).as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(CmdError::refused("no stopped or blocked build for this repository")),
        many => Err(CmdError::refused(format!("several stopped or blocked builds for this repository ({}); name one", many.join(", ")))),
    }
}

/// Whether `refs/heads/<branch>` exists in `repo`.
fn branch_exists(repo: &Repo, branch: &str) -> Result<bool, CmdError> {
    let r = format!("refs/heads/{branch}");
    let out = util::git_command(&repo.toplevel)
        .args(["show-ref", "--verify", "--quiet", r.as_str()])
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| CmdError::refused(format!("cannot run git: {e}")))?;
    Ok(out.status.success())
}

/// How `resume-build` got ready.
enum Resumable {
    Ready(Box<ResumeReady>),
    /// The stop flag was set.
    Stopped,
    /// The build had an open merge attempt, which was reconciled (M2.1 merge mechanics
    /// step 12); nothing else is done.
    Reconciled {
        id: String,
        line: Box<FinalLine>,
        ended: merge::Ended,
    },
}

/// What `resume-build` has read, checked and rebuilt before it appends anything.
struct ResumeReady {
    p: Prepared,
    c: Claimed,
    env: Option<Box<BuildEnv>>,
    answer: Option<String>,
    /// The label a plain retry reopens, when the log does not say.
    at: Option<String>,
    /// What is corrected; the new version of the lane is then in `p`, with its copy.
    correction: Option<Correction>,
}

/// The `setup` step's `ok` result, when the build has one.
fn setup_result(events: &[crate::event::Event]) -> Option<SetupDetail> {
    events.iter().find_map(|e| match &e.data {
        EventData::StepResult(StepResult { verdict: Verdict::Ok, detail: ResultDetail::Setup(d), .. }) => Some(d.clone()),
        _ => None,
    })
}

/// The questions and answers the build already holds, the pending
/// question and `answer` together are at most [`crate::fold::ANSWERS_TOTAL_MAX`]
/// characters, so every brief can carry them in full; else a refusal.
fn answers_total_check(events: &[crate::event::Event], fold: &Fold, answer: &str, id: &str) -> Result<(), CmdError> {
    let chars = |s: &str| s.chars().count();
    let earlier: usize = brief::answers_from_log(events).iter().map(|a| chars(&a.question) + chars(&a.answer)).sum();
    let question = fold.outcome_set.as_ref().and_then(|s| s.question.as_deref()).map_or(0, chars);
    let total = earlier + question + chars(answer);
    if total > crate::fold::ANSWERS_TOTAL_MAX {
        let left = crate::fold::ANSWERS_TOTAL_MAX.saturating_sub(earlier + question);
        let shorter = if left > 0 { format!("give an answer of at most {left} characters, or ") } else { String::new() };
        return Err(CmdError::refused(format!(
            "the build's questions and answers would have {total} characters, more than the limit of {}; \
             {shorter}cancel the build with lanefactory cancel-build {id} and start a new one",
            crate::fold::ANSWERS_TOTAL_MAX
        )));
    }
    Ok(())
}

/// `resume-build` up to its first append: the answer; the
/// build; `driver.lock`; the log; the state checks of the reopen guard; the resume loader,
/// which rebuilds the launch context from the build's recorded facts (its frozen goal,
/// profile and lane, the worktree and definition keys `setup` recorded) and resolves the
/// classes again; the stop routine of `cancel-build` on the sessions of the newest step with one. Every failure is a refusal (exit 2)
/// with nothing written, except a log error (exit 1). A build with an open merge attempt
/// (M2.1) is only reconciled, right after the log is read, before and without the loader.
fn resume_prepare(args: &ResumeArgs, deps: &Deps<'_>, stopper: &Stopper<'_>, stop: &AtomicBool) -> Result<Resumable, CmdError> {
    let answer = answer_text(args, &deps.cwd)?;
    let root = resolve_state_root(|k| (deps.env)(k)).map_err(refused)?;
    let layout = Layout::new(root);
    let id = resume_id(args.build.as_deref(), &layout, &deps.cwd)?;
    let (lock, loaded) = cancel::lock_and_load(&layout, &id, lock::LOCK_WAIT)?;
    let paths = layout.build(&id);
    // What a correction needs of the build's state, before its files are read and its script is
    // checked; the version is only looked at again once it is known.
    let mut correction = args.corrects().then(|| Correction {
        script: args.script.as_ref().map(|file| ScriptVersion {
            version: loaded.snap.fold.script_version() + 1,
            file: file.clone(),
            sha256: String::new(),
            api: scripthost::API,
        }),
        from: args.from.clone(),
        keep_changed: args.keep_changed,
        refs: vec![],
    });
    let correctable = |fold: &Fold, c: &Option<Correction>| match c {
        Some(c) => reducer::correct(fold, c, answer.as_deref(), args.max_sessions).map(|_| ()).map_err(|r| CmdError::refused(r.0)),
        None => Ok(()),
    };
    correctable(&loaded.snap.fold, &correction)?;
    let script = builds::load_to_continue(&loaded).map_err(cancel::load_error)?;
    // M2.1 merge mechanics step 12: an attempt a dead driver left open is finished from
    // the log and Git alone, whatever the outcome; no step runs and the merge is not tried
    // again.
    if loaded.snap.fold.merge_open() {
        let snap = &loaded.snap;
        let ended =
            merge::reconcile(&paths.events(), deps.clock, &snap.fold, &snap.events, deps.times.merge_git_limit, deps.merge_faults).map_err(CmdError::io)?;
        let fold = builds::load(&layout, &id).map_err(cancel::load_error)?.snap.fold;
        let line = FinalLine::of(&fold, false).ok_or_else(|| CmdError::io("internal error: no build.created"))?;
        return Ok(Resumable::Reconciled { id, line: Box::new(line), ended });
    }
    let fold = &loaded.snap.fold;
    // Where a plain retry continues, when the log does not say.
    let reopened_at = |fold: &Fold| (answer.is_none() && !args.corrects() && reducer::needs_chooser(fold)).then(|| continues_at(fold));
    let mut at = reopened_at(fold);
    // The reopen guard's state checks, before anything else is read or stopped.
    if !args.corrects() {
        reducer::reopen(fold, answer.as_deref(), at.as_deref(), args.max_sessions).map_err(|r| CmdError::refused(r.0))?;
    }
    if let Some(a) = &answer {
        answers_total_check(&kept_events(fold, &loaded.snap.events), fold, a, &id)?;
    }
    let build = fold.build.clone().ok_or_else(|| CmdError::refused(format!("no such build {id}")))?;

    let entry = build.only_repo();

    // The resume loader.
    let read_checked = |path: PathBuf, sha: &str| -> Result<Vec<u8>, CmdError> {
        let bytes = std::fs::read(&path).map_err(|e| CmdError::refused(format!("cannot read {}: {e}", path.display())))?;
        if sha256::hex(&bytes) != sha {
            return Err(CmdError::refused(format!("{} does not match the build's log", path.display())));
        }
        Ok(bytes)
    };
    let goal = String::from_utf8(read_checked(paths.goal(), &build.goal_sha256)?).map_err(|_| CmdError::refused("the goal is not UTF-8"))?;
    let profile = Profile::parse(&read_checked(paths.profile(), &entry.profile_sha256)?).map_err(refused)?;
    let mut agent_bytes = Vec::new();
    for a in &build.agents {
        agent_bytes.push((a.path.clone(), read_checked(paths.agent(&a.path), &a.sha256)?));
    }
    let agents = parse_agents(&agent_bytes)?;
    let classes = Classes::resolve(&profile, &agents).map_err(refused)?;
    let machine = MachineConfig::load(|k| (deps.env)(k)).map_err(refused)?;
    let env_file = profile::effective_env_file(&machine, &profile).map(str::to_string);
    // The runtimes are looked up, and the environment file is sourced, only before a step that
    // needs them ([`Driver::ready`]): what is broken then is a stop of the script, not a refusal.
    let gone = |what: String| CmdError::refused(format!("{what}; cancel the build with lanefactory cancel-build {id} and start a new one"));
    let setup = setup_result(&loaded.snap.events);
    let (repo, env) = match &setup {
        Some(d) => {
            let wt = PathBuf::from(d.worktrees.get(MAIN_REPO).ok_or_else(|| gone("setup recorded no worktree".into()))?);
            if !wt.is_dir() {
                return Err(gone(format!("the build's worktree {} is gone", wt.display())));
            }
            let repo = Repo::discover(&wt).map_err(|e| gone(format!("the build's worktree {}: {e}", wt.display())))?;
            if repo.id() != entry.repo {
                return Err(gone(format!("the worktree {} is not one of the build's repository {}", wt.display(), entry.repo)));
            }
            let mut definitions = std::collections::BTreeMap::new();
            for (class, key) in &d.definitions {
                let file = layout.definition(key).join(definition::DEFINITION_FILE);
                let body = std::fs::read_to_string(&file).map_err(|e| gone(format!("the definition of class {class} is missing ({}: {e})", file.display())))?;
                definitions.insert(class.clone(), definition::Definition { key: key.clone(), body });
            }
            let git_dirs = repo.git_dirs(&wt).map_err(refused)?;
            let env = BuildEnv {
                layout: layout.clone(),
                build_id: id.clone(),
                tool_exe: deps.tool_exe.clone(),
                runtimes: Default::default(),
                profile: profile.clone(),
                classes: classes.clone(),
                definitions,
                env_extra: Default::default(),
                worktree: wt,
                git_dirs,
                extra_args: vec![],
            };
            (repo, Some(Box::new(env)))
        }
        // Setup failed, and only the record step is left, or it runs again: both need the repository alone.
        None => {
            let repo = Repo::discover(&deps.cwd).map_err(refused)?;
            if repo.id() != entry.repo {
                return Err(CmdError::refused(format!("run resume-build inside the build's repository {}", entry.repo)));
            }
            (repo, None)
        }
    };
    if !branch_exists(&repo, &entry.target)? {
        return Err(CmdError::refused(format!("the target branch {} is gone", entry.target)));
    }
    if setup.is_some() && !branch_exists(&repo, &entry.branch)? {
        return Err(gone(format!("the build branch {} is gone", entry.branch)));
    }

    // What a setup that runs again puts into the definitions, as at the start.
    let (mut primer, mut file_map) = (None, String::new());
    if !fold.setup_closed {
        primer = repo.show_at(&entry.base, PRIMER_PATH).map_err(refused)?;
        file_map = definition::file_map(&repo.tracked_files(&entry.base).map_err(refused)?);
    }

    // The new version of the lane, checked as at a start.
    let corrected = match &args.script {
        Some(file) => match ScriptLane::read(file, (&goal, &build.args), "resume-build", deps, stop) {
            Ok(s) => Some(ScriptLane { version: script::next_version(&paths, fold.script_version(), &s.hash), ..s }),
            Err(e) if e.exit == 130 => return Ok(Resumable::Stopped),
            Err(e) => return Err(e),
        },
        None => None,
    };
    if let (Some(c), Some(s)) = (&mut correction, &corrected) {
        c.script = Some(ScriptVersion { version: s.version, file: s.file.clone(), sha256: s.hash.clone(), api: scripthost::API });
    }

    // The sessions of the newest step with one are stopped, even if that step is
    // closed; then none of them may still run.
    let sessions = cancel::sessions_to_stop(&loaded.snap);
    for s in &sessions {
        let how = cancel::stop_recorded(s, stopper.procs, stopper.times);
        if how != cancel::Stopped::NotRunning {
            eprintln!(
                "resume-build: stopped the session of {} (process group {}, {})",
                cancel::session_name(s),
                s.pgid,
                if how == cancel::Stopped::Killed { "killed" } else { "terminated" }
            );
        }
    }
    for s in sessions {
        if cancel::still_running(s, stopper.procs, stopper.times) {
            return Err(CmdError::refused(format!(
                "the session of {} (pid {}) is still running after TERM and KILL; stop it, then run resume-build again",
                cancel::session_name(s),
                s.pid
            )));
        }
    }
    // The same for what is left of a command: nothing may write in the worktree once it is brought back.
    for run in command::stop_leftovers(&paths, stopper.times).map_err(CmdError::refused)? {
        eprintln!("resume-build: stopped what was left of the command with run id {run}");
    }
    if stop.load(Ordering::SeqCst) {
        return Ok(Resumable::Stopped);
    }
    // A session may have given its result before it was stopped, which closed the step.
    let now = builds::load(&layout, &id).map_err(cancel::load_error)?.snap.fold;
    if now.last_seq != fold.last_seq {
        at = reopened_at(&now);
        correctable(&now, &correction)?;
    }
    let p = Prepared {
        layout,
        repo,
        target: entry.target.clone(),
        base: entry.base.clone(),
        goal,
        profile,
        agents,
        script: corrected.unwrap_or(ScriptLane {
            version: script.version,
            name: script.file.clone(),
            file: script.file,
            hash: script.hash,
            copy: None,
            python: None,
        }),
        classes,
        env_file,
        runtime: RuntimeLookup::InSetup,
        primer,
        file_map,
        merge: build.merge,
        args: build.args.clone(),
        review_brief: build.review_brief.clone(),
        review_first: build.review_first,
    };
    Ok(Resumable::Ready(Box::new(ResumeReady { p, c: Claimed { id, paths, _lock: lock }, env, answer, at, correction })))
}

/// What a correction does before its event: stores the new version of the lane, then keeps
/// under refs what the build leaves behind, whose names go into `c`. Nothing of the build changes
/// by it, so a crash up to here leaves it as if it was never corrected. `Err(None)`: a test
/// ended the driver.
fn before_corrected(
    p: &Prepared,
    paths: &BuildPaths,
    worktree: Option<&Path>,
    c: &mut Correction,
    (answer, max_sessions): (Option<&str>, Option<u32>),
    deps: &Deps<'_>,
) -> Result<Option<Saved>, Option<String>> {
    let dies = |p| deps.dies.is_some_and(|d| d(p));
    if let Some(copy) = &p.script.copy {
        copy.store(paths, p.script.version).map_err(|e| format!("cannot store the lane in {}: {e}", paths.dir.display()))?;
        if dies(Point::Stored) {
            return Err(None);
        }
    }
    let fold = log::read(&paths.events()).map_err(|e| e.to_string())?.fold;
    let events = reducer::correct(&fold, c, answer, max_sessions).map_err(|r| r.0)?;
    let back = events.iter().find_map(|e| match e {
        EventData::Corrected(d) => d.back.as_ref(),
        _ => None,
    });
    let (Some(back), Some(worktree), Some(b)) = (back, worktree, &fold.build) else { return Ok(None) };
    let place = Place { worktree, build: &b.id, branch: &b.only_repo().branch, head: back.head.only_commit() };
    let saved = restore::save(&place, fold.steps_opened, Some(back.was.only_commit()), &|p| dies(Point::Restore(p)))?.ok_or(None)?;
    c.refs = saved.refs.clone();
    Ok(Some(saved))
}

/// `resume-build` (M2 contract section 1): the exit code. Refusals print the error only;
/// once the reopen is appended, stdout gets the build id as its first line, then the
/// driver loop runs as in `start-build` and the final line (or the error object with
/// `--json`) comes last.
pub fn resume(args: &ResumeArgs, deps: &Deps<'_>, stopper: &Stopper<'_>, stop: &AtomicBool, out: &mut dyn Write) -> i32 {
    let ready = match resume_prepare(args, deps, stopper, stop) {
        Ok(Resumable::Ready(r)) => *r,
        Ok(Resumable::Stopped) => {
            eprintln!("lanefactory: interrupted before the build was resumed");
            return 130;
        }
        Ok(Resumable::Reconciled { id, line, ended }) => {
            if let merge::Ended::Unfinished(why) = ended {
                write_error(out, &format!("the merge attempt of build {id} could not be finished: {why}"), 1, args.json);
                return 1;
            }
            let _ = writeln!(out, "{id}");
            write_final(out, &line, args.json);
            return start_build_exit(line.outcome).unwrap_or(0);
        }
        Err(e) => {
            write_error(out, &e.message, e.exit, args.json);
            return e.exit;
        }
    };
    let ResumeReady { p, c, env, answer, at, mut correction } = ready;
    let mut saved = None;
    if let Some(k) = &mut correction {
        let worktree = env.as_ref().map(|e| e.worktree.as_path());
        match before_corrected(&p, &c.paths, worktree, k, (answer.as_deref(), args.max_sessions), deps) {
            Ok(s) => saved = s,
            Err(None) => return 1,
            Err(Some(why)) => {
                write_error(out, &format!("build {} is not corrected: {why}", c.id), 1, args.json);
                return 1;
            }
        }
    }
    let reopened = log::append(&c.paths.events(), deps.clock, |f| match &correction {
        Some(k) => reducer::correct(f, k, answer.as_deref(), args.max_sessions),
        None => reducer::reopen(f, answer.as_deref(), at.as_deref(), args.max_sessions),
    });
    match reopened {
        Ok(_) => {}
        Err(AppendError::Refused(r)) => {
            write_error(out, &r.0, 2, args.json);
            return 2;
        }
        Err(e) => {
            write_error(out, &format!("cannot append to the build log: {e}"), 1, args.json);
            return 1;
        }
    }
    if correction.is_some() && deps.dies.is_some_and(|d| d(Point::Corrected)) {
        return 1;
    }
    let _ = writeln!(out, "{}", c.id);
    let _ = out.flush();
    let script = p.script_chooser(&c.paths, deps, stop);
    let env_due = env.is_some();
    let mut d = Driver { p: &p, c: &c, deps, script, stop, json: args.json, out, env, env_due, saved };
    d.drive()
}

/// Names on stderr the refs that keep `what`, and the size of each large one.
fn say_kept(at: &Place<'_>, what: &str, refs: &[String]) {
    for r in refs {
        eprintln!("lanefactory: kept {what} as {r}");
    }
    // Only a note: the refs are there, whatever git says of their size.
    for (r, bytes) in restore::large(at, refs).unwrap_or_default() {
        let size = bytes as f64 / f64::from(1 << 20);
        eprintln!("lanefactory: {r} holds {size:.1} MiB; when nobody needs it, delete it with git update-ref -d {r}");
    }
}

/// Where a script stopped: the call and its `file:line`, each when known.
type At = (Option<String>, Option<String>);

/// The arguments of a session step.
struct StepArgs<'a> {
    engine: &'a CallArgs,
    /// What the script sent, and the calls it can name.
    asked: &'a serde_json::Map<String, serde_json::Value>,
    history: &'a History,
}

/// What a step decided.
enum Flow {
    Continue,
    Exit(i32),
}

/// The running build.
struct Driver<'a> {
    p: &'a Prepared,
    c: &'a Claimed,
    deps: &'a Deps<'a>,
    /// Says what comes next; it owns the running script.
    script: ScriptChooser<'a>,
    stop: &'a AtomicBool,
    json: bool,
    out: &'a mut dyn Write,
    /// Made by a successful setup.
    env: Option<Box<BuildEnv>>,
    /// Whether the environment file still has to be sourced into `env` ([`Driver::ready`]).
    env_due: bool,
    /// What the correction this driver starts with kept before its event.
    saved: Option<Saved>,
}

impl Driver<'_> {
    fn ctx(&self) -> BuildCtx<'_> {
        BuildCtx { paths: &self.c.paths, clock: self.deps.clock }
    }

    fn append<F>(&self, guard: F) -> Result<Appended, AppendError>
    where
        F: FnOnce(&Fold) -> Result<Vec<EventData>, GuardError>,
    {
        log::append(&self.c.paths.events(), self.deps.clock, guard)
    }

    fn read(&self) -> Result<Snapshot, String> {
        log::read(&self.c.paths.events()).map_err(|e| e.to_string())
    }

    /// `driver.started`, then the loop. Every error from here on is exit 1.
    fn drive(&mut self) -> i32 {
        let me = self.deps.me.clone();
        let command = self.deps.command.clone();
        if let Err(e) = self.append(|f| Ok(reducer::driver_started(f, &me, command, crate::BUILD)?)) {
            return self.fail(&e.to_string());
        }
        // A resume has stopped what was left of the build before it got here.
        if let Some(why) = self.look_at_locks() {
            // A stop ended the wait.
            let ended = if self.stop.load(Ordering::SeqCst) {
                self.release(ReleaseReason::Interrupted, 130)
            } else {
                self.log_stop(StopCause::Environment, (None, None), &why).map(|text| self.end_failed(&text))
            };
            return ended.unwrap_or_else(|m| self.fail(&m));
        }
        match self.finish_correction() {
            Ok(None) => {}
            Ok(Some(Flow::Continue)) => {}
            Ok(Some(Flow::Exit(code))) => return code,
            Err(m) => return self.fail(&m),
        }
        loop {
            match self.turn() {
                Ok(Flow::Continue) => {}
                Ok(Flow::Exit(code)) => return code,
                Err(m) => return self.fail(&m),
            }
        }
    }

    /// Brings branch and worktree to where a correction in the log goes back to, when no step
    /// opened since: by the driver that wrote it, or by the next one after a crash, which first
    /// keeps again what it finds there. Refs written on the way that the correction does not name
    /// go into the log (`refs.saved`).
    fn finish_correction(&mut self) -> Result<Option<Flow>, String> {
        let fold = self.read()?.fold;
        let (Some(back), Some(b)) = (&fold.back, &fold.build) else { return Ok(None) };
        let n = fold.steps_opened;
        let place = Place { worktree: &self.build_env()?.worktree, build: &self.c.id, branch: &b.only_repo().branch, head: back.head.only_commit() };
        let dies = |p| self.deps.dies.is_some_and(|d| d(Point::Restore(p)));
        let restored = match &self.saved {
            Some(saved) => restore::go(&place, n, saved.clone(), &dies),
            None => restore::restore(&place, n, &dies),
        };
        match restored {
            Ok(Restored::Done(refs)) => {
                say_kept(&place, "what the build left behind", &refs);
                // After a crash also those of the driver that died.
                let all = if self.saved.is_some() { refs } else { restore::refs_since(&place, n, &back.refs)? };
                self.append(|f| Ok(reducer::refs_saved(f, all)?)).map_err(|e| e.to_string())?;
                Ok(self.deps.dies.is_some_and(|d| d(Point::Back)).then_some(Flow::Exit(1)))
            }
            Ok(Restored::Died) => Ok(Some(Flow::Exit(1))),
            Err(why) => self.script_stopped(StopCause::Environment, (None, None), &why).map(Some),
        }
    }

    /// One loop turn.
    fn turn(&mut self) -> Result<Flow, String> {
        let snap = self.read()?;
        if self.died()? {
            return Ok(Flow::Exit(1));
        }
        if self.stop.load(Ordering::SeqCst) && snap.fold.open.is_none() {
            return self.release(ReleaseReason::Interrupted, 130).map(Flow::Exit);
        }
        let next = reducer::next(&snap.fold);
        // With an ending in the log the script is not asked again, but what the ending rests on
        // still has to be as the log has it.
        if matches!(next, Next::Record | Next::SetOutcome)
            && let Err(c) = History::compare(&snap.fold, &self.c.paths)
        {
            return self.script_stopped(StopCause::ChangedFile, (Some(c.call), c.line), &c.message);
        }
        match next {
            Next::Choose => self.choose(&snap),
            Next::Record => self.run_record(None, &snap),
            Next::SetOutcome => {
                let set = self
                    .append(|f| {
                        let events = reducer::set_outcome(f)?;
                        // The driver that wrote the handoff may have been another lanefactory.
                        crate::record::renew_tools(&self.c.paths, f)?;
                        Ok(events)
                    })
                    .map_err(|e| e.to_string())?;
                if self.died()? {
                    return Ok(Flow::Exit(1));
                }
                let code = exit_code(&set.fold).ok_or("internal error: the outcome has no exit code")?;
                // M2.1: the one merge attempt, by the driver that set the pass, with the
                // selection frozen in `build.created`; its result never changes the exit.
                if set.fold.outcome == Some(Outcome::Pass)
                    && set.fold.build.as_ref().is_some_and(|b| b.merge)
                    && set.fold.ending.as_ref().is_some_and(|e| e.merge)
                    && self.merge(&set.fold)? == merge::Ended::Died
                {
                    eprintln!("lanefactory: the driver stopped during the merge (injected)");
                    return Ok(Flow::Exit(1));
                }
                self.release(ReleaseReason::Finished, code).map(Flow::Exit)
            }
            Next::Resolve(s) => Err(format!("internal error: step {} attempt {} is open at the top of the loop", s.block, s.attempt)),
            Next::Done(o) => Err(format!("internal error: the outcome {o} is already set")),
            Next::Create => Err("internal error: the build has no build.created".into()),
        }
    }

    /// The automatic merge of the verified commit (of `outcome.set.snapshot`) into the target
    /// ([`merge::attempt`]). Only in a build created with `merge_tests` is a rebased commit tested
    /// first, as a check would, without the selected entries.
    fn merge(&self, fold: &Fold) -> Result<merge::Ended, String> {
        let b = fold.build.as_ref().ok_or("internal error: no build.created")?;
        let v = fold.outcome_set.as_ref().map(|s| s.snapshot.only_commit()).ok_or("internal error: no outcome.set")?;
        let wt = self.build_env()?.worktree.clone();
        let log = self.c.paths.events();
        let tests = |commit: &str, dir: &str, unchanged: &dyn Fn() -> Result<(), String>| {
            let env = self.build_env()?;
            let mut genv = env.gate_env("merge", commit, &self.p.base, &self.deps.env_vars);
            // A resumed build sources its environment file at its first step, which there
            // was none of when only the ending was left.
            if self.env_due {
                match setup::source_env_file(
                    self.p.env_file.as_deref(),
                    &env.worktree,
                    &self.deps.env_vars,
                    self.deps.times.source_limit,
                    env.profile.max_cpus,
                    self.stop,
                ) {
                    Ok(vars) => genv.extra = vars,
                    Err(SetupEnd::Interrupted) => return Ok(Gated::Interrupted),
                    Err(SetupEnd::Failed(why)) => return Err(why),
                    Err(SetupEnd::Ok(_)) => unreachable!("sourcing ends with variables or an error"),
                }
            }
            let gates = self.c.paths.resolve(dir).join(GATES);
            create_dir_synced(&gates).map_err(|e| format!("cannot create {}: {e}", gates.display()))?;
            let run = gate::run_tests_checked(&self.p.profile.tests, &env.worktree, commit, &self.c.paths, dir, &genv, true, self.stop, unchanged)
                .map_err(|e| format!("gate runner: {e}"))?;
            let Gated::Done(run) = run else { return Ok(Gated::Interrupted) };
            let files = run.files(&self.c.paths).map_err(|e| format!("cannot read the gate output: {e}"))?;
            Ok(Gated::Done((run, files)))
        };
        let c = merge::Ctx {
            log: &log,
            clock: self.deps.clock,
            worktree: &wt,
            id: &b.id,
            branch: &b.only_repo().branch,
            target: &b.only_repo().target,
            stop: self.stop,
            limit: self.deps.times.merge_git_limit,
            faults: self.deps.merge_faults,
            test_rebased: b.merge_tests,
            tests: &tests,
        };
        merge::attempt(&c, v)
    }

    /// `driver.released` with `reason`, then the final line; returns `code`.
    fn release(&mut self, reason: ReleaseReason, code: i32) -> Result<i32, String> {
        let pid = self.deps.me.pid;
        let done = self.append(|f| Ok(reducer::driver_released(f, pid, reason)?)).map_err(|e| e.to_string())?;
        let f = FinalLine::of(&done.fold, false).ok_or("internal error: no build.created")?;
        write_final(self.out, &f, self.json);
        Ok(code)
    }

    /// An error of the driver, which names the git lock files that are there ([`Driver::end_failed`]).
    fn fail(&mut self, msg: &str) -> i32 {
        // Only the first line is shown.
        let msg = self.name_locks(msg.lines().next().unwrap_or(""));
        self.end_failed(&msg)
    }

    /// The error path: best-effort `driver.released` `error`, then the error (exit 1).
    fn end_failed(&mut self, msg: &str) -> i32 {
        let pid = self.deps.me.pid;
        let _ = self.append(|f| Ok(reducer::driver_released(f, pid, ReleaseReason::Error)?));
        write_error(self.out, msg, 1, self.json);
        1
    }

    fn interrupt(&self, step: &StepRef, reason: InterruptReason) -> Result<(), String> {
        let t = self.p.profile.step_timeout_m;
        self.append(|f| Ok(reducer::interrupt(f, step, reason, None, None, t)?)).map(|_| ()).map_err(|e| e.to_string())
    }

    /// The lock files of the build worktree; none before the setup, or when git cannot say.
    fn locks(&self) -> Option<Locks> {
        Locks::of(&self.env.as_ref()?.worktree, &format!("lanefactory/{}", self.c.id)).ok()
    }

    /// Removes the git lock files a dead process of the build left ([`Locks::look`]); what to say
    /// of those that stay, if any. Called when nothing of a step runs any more.
    fn look_at_locks(&self) -> Option<String> {
        let kept = self.look(&self.locks()?);
        let notes: Vec<String> = kept.iter().map(|k| k.note(&gitlock::resume(&self.c.id))).collect();
        (!notes.is_empty()).then(|| notes.join("; "))
    }

    fn look(&self, locks: &Locks) -> Vec<gitlock::Kept> {
        let engine: Vec<u32> = [std::process::id()].into_iter().chain(self.script.pid()).collect();
        locks.look(&engine, &self.c.paths.goal(), self.deps.times.lock_wait, self.stop)
    }

    /// `why` with what to do about each git lock file that is there.
    fn name_locks(&self, why: &str) -> String {
        self.locks().map_or_else(|| why.to_string(), |l| gitlock::with_notes(why, &l.there(), &gitlock::resume(&self.c.id)))
    }

    /// Asks the chooser what comes next and does what the engine's rules make of the answer
    /// ([`rules::settle`]).
    fn choose(&mut self, snap: &Snapshot) -> Result<Flow, String> {
        let (history, open) = match History::compare(&snap.fold, &self.c.paths) {
            Ok(h) => h,
            Err(c) => return self.script_stopped(StopCause::ChangedFile, (Some(c.call), c.line), &c.message),
        };
        if self.script.needs_start(&history) {
            match self.script.start() {
                Ok(s) => self.append(|f| Ok(reducer::script_started(f, s)?)).map(|_| ()).map_err(|e| e.to_string())?,
                Err(s) => return self.stopped_by(s),
            }
            if self.died()? {
                return Ok(Flow::Exit(1));
            }
        }
        let answer = self.script.next(&history);
        // Before anything is done about the request that came after them.
        let kept = self.script.take_kept();
        if !kept.is_empty() {
            self.append(|f| Ok(reducer::calls_kept(f, kept)?)).map_err(|e| e.to_string())?;
            if self.died()? {
                return Ok(Flow::Exit(1));
            }
        }
        if let (Answer::Stop(_), Some(s)) = (&answer, self.script.stopped()) {
            return self.stopped_by(s);
        }
        let ruled = rules::settle(&snap.fold, answer);
        // The files of the unfinished call matter once the script asks for it again.
        if let (Ruled::Call(call), Some(c)) = (&ruled, open)
            && history.unfinished.as_ref().is_some_and(|u| u.label == call.label && u.op == call.op)
        {
            return self.script_stopped(StopCause::ChangedFile, (Some(c.call), c.line), &c.message);
        }
        let works = match &ruled {
            Ruled::Call(call) => call.op != Work::Setup,
            Ruled::FinalCheck => true,
            // Before the way back to the head, as in `go_back`.
            Ruled::End(ending) => ending.asked.is_some(),
            Ruled::Halt(_) | Ruled::Refuse(_) => false,
        };
        if works && let Some(why) = self.look_at_locks() {
            // A stop ended the wait: the next turn ends the driver.
            return if self.stop.load(Ordering::SeqCst) { Ok(Flow::Continue) } else { self.broken(&why) };
        }
        if let Some(end) = self.go_back(&ruled, &history, snap)? {
            return Ok(end);
        }
        match ruled {
            Ruled::Call(call) => self.run_call(&call, snap, &history),
            Ruled::End(ending) => self.run_record(Some(&ending), snap),
            Ruled::FinalCheck => {
                if let Some(end) = self.ready(None)? {
                    return Ok(end);
                }
                let step = session::open_final_check(self.ctx(), &self.deps.tokens.token()).map_err(|e| e.to_string())?;
                let sref = StepRef { block: step.block.clone(), attempt: step.attempt };
                if self.died()? {
                    return Ok(Flow::Exit(1));
                }
                self.run_check(&step, &sref, snap)
            }
            // As after `spawn-failed`: no outcome, and a plain resume continues.
            Ruled::Halt(why) => {
                // What the sessions may have failed on.
                let kept = self.locks().map_or(vec![], |l| {
                    let mut kept = self.look(&l);
                    kept.extend(l.shared());
                    kept
                });
                let why = gitlock::with_notes(&why, &kept, &gitlock::resume(&self.c.id));
                eprintln!("lanefactory: {why}");
                self.release(ReleaseReason::Error, 1).map(Flow::Exit)
            }
            Ruled::Refuse(why) => {
                let at = self.asked();
                self.script_stopped(StopCause::Refused, at, &why)
            }
        }
    }

    /// Whether a test ends the driver here ([`Deps::dies`]).
    fn died(&self) -> Result<bool, String> {
        let Some(dies) = self.deps.dies else { return Ok(false) };
        Ok(dies(Point::Logged(self.read()?.fold.last_seq)))
    }

    /// Before anything but the unfinished session call again: brings the branch and the
    /// worktree back to the logged head ([`restore::restore`]). Only once the script has said
    /// what comes next: an ending the engine reads from the log (a question, a limit) leaves
    /// them for the call that goes on after it. The refs written while the way back of a reset
    /// is finished go into the log (`refs.saved`).
    fn go_back(&mut self, next: &Ruled, history: &History, snap: &Snapshot) -> Result<Option<Flow>, String> {
        let again = |call: &Call| {
            matches!(call.op, Work::Design | Work::Author | Work::Change | Work::Review)
                && history.unfinished.as_ref().is_some_and(|c| c.label == call.label && c.op == call.op)
        };
        let keeps = match next {
            Ruled::Call(call) => call.op == Work::Setup || again(call),
            Ruled::End(ending) => ending.asked.is_none(),
            Ruled::FinalCheck => false,
            Ruled::Halt(_) | Ruled::Refuse(_) => true,
        };
        if keeps {
            return Ok(None);
        }
        let left_by = history.unfinished.as_ref().and_then(|c| c.tries.last()).map(|t| t.n);
        let n = left_by.or(snap.fold.steps.last().map(|s| s.n)).unwrap_or(0);
        let head = snap.fold.head.as_ref().ok_or("internal error: no head")?.only_commit();
        let branch = format!("lanefactory/{}", self.c.id);
        let place = Place { worktree: &self.build_env()?.worktree, build: &self.c.id, branch: &branch, head };
        let dies = |p| self.deps.dies.is_some_and(|d| d(Point::Restore(p)));
        match restore::restore(&place, n, &dies) {
            Ok(Restored::Done(refs)) => {
                say_kept(&place, &format!("what step {n} left beyond the log"), &refs);
                if snap.fold.reset_cut_off() {
                    // Also those of a driver that died on this way.
                    let all = restore::refs_since(&place, n, &[])?;
                    let late = self.append(|f| Ok(reducer::refs_saved(f, all)?)).map_err(|e| e.to_string())?;
                    if !late.events.is_empty() && self.died()? {
                        return Ok(Some(Flow::Exit(1)));
                    }
                }
                Ok(None)
            }
            Ok(Restored::Died) => Ok(Some(Flow::Exit(1))),
            Err(why) => self.broken(&why).map(Some),
        }
    }

    /// A stop of the script itself; an interrupted one is the driver's.
    fn stopped_by(&mut self, s: Stop) -> Result<Flow, String> {
        match scriptchooser::cause(s.reason) {
            Some(cause) => self.script_stopped(cause, (s.call, s.line), &s.message),
            None => self.release(ReleaseReason::Interrupted, 130).map(Flow::Exit),
        }
    }

    /// The call and the line of the script's newest request, each when known.
    fn asked(&self) -> At {
        let (call, line) = self.script.asked().unzip();
        (call, line.flatten())
    }

    /// Something outside the script is broken, at the call it asked for.
    fn broken(&mut self, why: &str) -> Result<Flow, String> {
        let at = self.asked();
        self.script_stopped(StopCause::Environment, at, why)
    }

    /// The end of a driver whose build stops without an ending: `script.stopped`,
    /// `driver.released` `error` and one line that says where, and how to go on (exit 1).
    fn script_stopped(&mut self, reason: StopCause, at: At, why: &str) -> Result<Flow, String> {
        let text = self.log_stop(reason, at, why)?;
        Ok(Flow::Exit(self.end_failed(&text)))
    }

    /// Appends `script.stopped`; the text says where the script stopped and how to go on. A stop
    /// for the environment names the git lock files that are there.
    fn log_stop(&self, reason: StopCause, (call, line): At, why: &str) -> Result<String, String> {
        let why = if reason == StopCause::Environment { self.name_locks(why) } else { why.to_string() };
        let message = why.split_whitespace().collect::<Vec<_>>().join(" ");
        let at = match (&call, &line) {
            (Some(c), Some(l)) => format!(" (call {c} at {l})"),
            (Some(c), None) => format!(" (call {c})"),
            (None, Some(l)) => format!(" (at {l})"),
            (None, None) => String::new(),
        };
        let resume = format!("lanefactory resume-build {}", self.c.id);
        let parted = self.script.parted().filter(|_| reason == StopCause::ReplayMismatch);
        let go_on = match parted {
            Some(p) => {
                let keep = if p.arguments {
                    format!(", or {resume} --keep-changed, which keeps the results of finished calls whose arguments changed")
                } else {
                    String::new()
                };
                format!("continue with {resume} --from {}, which drops that call and everything after it{keep}", p.call)
            }
            None => format!("continue with {resume}"),
        };
        let text = format!("{message}{at}; {go_on}; a corrected lane goes on with {resume} --script FILE.py");
        let data = ScriptStopped { reason, call, line, message };
        self.append(|f| Ok(reducer::script_stopped(f, data)?)).map_err(|e| format!("{text}; and the log does not have it: {e}"))?;
        Ok(text)
    }

    fn run_call(&mut self, call: &Call, snap: &Snapshot, history: &History) -> Result<Flow, String> {
        let args = CallArgs::of(&call.args)?;
        // Setup is the engine's own call.
        let none = serde_json::Map::new();
        let asked = call.args.get(SCRIPT).and_then(serde_json::Value::as_object).unwrap_or(&none);
        let args = StepArgs { engine: &args, asked, history };
        let needs = match call.op {
            Work::Setup | Work::Record => None,
            Work::Check => self.passed_before(snap).is_none().then_some(None),
            Work::Run => Some(None),
            Work::Reset => None,
            Work::Design | Work::Author | Work::Change | Work::Review => Some(Some(args.engine)),
        };
        if let Some(sessions) = needs
            && let Some(end) = self.ready(sessions)?
        {
            return Ok(end);
        }
        let step = session::open_call(self.ctx(), call, &self.deps.tokens.token()).map_err(|e| e.to_string())?;
        let sref = StepRef { block: step.block.clone(), attempt: step.attempt };
        if self.died()? {
            return Ok(Flow::Exit(1));
        }
        match step.op {
            Work::Check if self.passed_before(snap).is_some() => self.repeat_check(&sref, snap),
            Work::Setup => self.run_setup(&sref),
            Work::Design => self.run_session(&step, &args, &sref, snap, StepKind::Design),
            Work::Author => self.run_session(&step, &args, &sref, snap, StepKind::Author),
            Work::Change => self.run_session(&step, &args, &sref, snap, StepKind::Change),
            Work::Check => self.run_check(&step, &sref, snap),
            Work::Review if !step.reviewers.is_empty() => self.run_reviewers(&step, &args, &sref, snap),
            Work::Review => self.run_session(&step, &args, &sref, snap, StepKind::Review),
            Work::Run => self.run_command(&step, &args, &sref, snap),
            Work::Reset => self.run_reset(&step, call, &sref, snap),
            Work::Record => Err("internal error: a call opened a record step".into()),
        }
    }

    /// What a resumed build has not looked at when it started, before the step that
    /// needs it opens: the environment file, and for a step with `sessions` their runtimes. A
    /// failure is a stop at the call the script asked for.
    fn ready(&mut self, sessions: Option<&CallArgs>) -> Result<Option<Flow>, String> {
        let Some(env) = self.env.as_mut() else { return Ok(None) };
        if self.env_due {
            match setup::source_env_file(
                self.p.env_file.as_deref(),
                &env.worktree,
                &self.deps.env_vars,
                self.deps.times.source_limit,
                env.profile.max_cpus,
                self.stop,
            ) {
                Ok(vars) => env.env_extra = vars,
                Err(SetupEnd::Interrupted) => return self.release(ReleaseReason::Interrupted, 130).map(|c| Some(Flow::Exit(c))),
                Err(SetupEnd::Failed(why)) => return self.broken(&why).map(Some),
                Err(SetupEnd::Ok(_)) => unreachable!("sourcing ends with variables or an error"),
            }
            self.env_due = false;
        }
        let Some(args) = sessions else { return Ok(None) };
        let path = setup::runtime_path(&env.env_extra, &self.deps.env_vars);
        for runtime in env.classes.runtimes_of(args.class.as_deref(), &args.reviewers) {
            if env.runtimes.contains_key(&runtime) {
                continue;
            }
            match runtime.preflight(path.as_deref()) {
                Ok(exe) => env.runtimes.insert(runtime, exe),
                Err(why) => return self.broken(&why).map(Some),
            };
        }
        Ok(None)
    }

    /// The record step: of `ending`, admitted with it, or again of the ending the log has.
    fn run_record(&mut self, ending: Option<&Ending>, snap: &Snapshot) -> Result<Flow, String> {
        let known = ending.map(|e| (e.outcome, &e.origin)).or(snap.fold.ending.as_ref().map(|e| (e.outcome, &e.origin)));
        let (outcome, origin) = known.ok_or("internal error: no ending to record")?;
        if outcome == Outcome::Pass {
            self.recheck_after_review(origin, snap)?;
        }
        let step = session::open_record(self.ctx(), ending, &self.deps.tokens.token()).map_err(|e| e.to_string())?;
        if self.died()? {
            return Ok(Flow::Exit(1));
        }
        let input = crate::record::HandoffInput { goal: &self.p.goal, events: &snap.events, commits: self.commits(snap), ended_by: self.ended_by(&step)? };
        let sref = StepRef { block: step.block, attempt: step.attempt };
        crate::record::run(&self.c.paths, self.deps.clock, &sref, &input).map_err(|e| e.to_string())?;
        Ok(Flow::Continue)
    }

    /// The call that ended the build, from the `call.json` of its record step; none for an
    /// ending of the engine's own.
    fn ended_by(&self, step: &StepOpened) -> Result<Option<(String, Option<String>)>, String> {
        Ok(ending_request(&self.c.paths, step)?.map(|(call, _)| (call, step.line.clone())))
    }

    /// Before the record step of a build heading for `pass` on a review's
    /// verdict, the review session has exited; HEAD must still be on the build's branch,
    /// the branch tip at the verified commit and the worktree clean. Otherwise the review
    /// left a Git-visible change after its result and the driver stops with an error
    /// (exit 1, no outcome), never a `pass`.
    fn recheck_after_review(&self, origin: &Origin, snap: &Snapshot) -> Result<(), String> {
        let f = &snap.fold;
        let step = f.steps.iter().find(|s| s.block == origin.block && Some(s.attempt) == origin.attempt);
        if step.is_none_or(|s| s.op != Work::Review) {
            return Ok(());
        }
        let (Some(build), Some(head)) = (f.build.as_ref(), f.head.as_ref()) else {
            return Err("internal error: a pass without a build or head".into());
        };
        let wt = &self.build_env()?.worktree;
        crate::mcp::review_checks(wt, &build.only_repo().branch, head.only_commit()).map_err(|r| {
            format!("after the review session of step {} attempt {} exited: {}; the build does not pass", origin.block, origin.attempt.unwrap_or(0), r.0)
        })
    }

    /// The checks of an author step's `ok` again, now that its session has exited. What it left
    /// after its result stops the driver with an error (exit 1, no outcome); the result stands,
    /// and the next driver keeps what is there under a ref before it goes on.
    fn recheck_after_author(&self, sref: &StepRef) -> Result<(), String> {
        let f = self.read()?.fold;
        let step = f.steps.iter().rev().find(|s| s.block == sref.block && s.attempt == sref.attempt);
        if !matches!(step.and_then(|s| s.closed.as_ref()), Some(Closed::Result { verdict: Verdict::Ok, .. })) {
            return Ok(());
        }
        let (Some(build), Some(head)) = (f.build.as_ref(), f.head.as_ref()) else {
            return Err("internal error: a finished step without a build or head".into());
        };
        let wt = &self.build_env()?.worktree;
        crate::mcp::author_checks(wt, &build.only_repo().branch, head.only_commit()).map_err(|r| {
            let resume = format!("lanefactory resume-build {}", self.c.id);
            format!(
                "after the session of step {} attempt {} exited: {}; its result is kept, and {resume} goes on after putting what was left under a ref",
                sref.block, sref.attempt, r.0
            )
        })
    }

    /// The handoff's commits and diff stat ([`commits_of`] from the base to the head).
    fn commits(&self, snap: &Snapshot) -> Option<(String, String)> {
        commits_of(&self.p.repo.toplevel, &self.p.base, snap.fold.head.as_ref()?.only_commit())
    }

    fn run_setup(&mut self, sref: &StepRef) -> Result<Flow, String> {
        let input = SetupInput {
            layout: &self.p.layout,
            repo: &self.p.repo,
            build_id: &self.c.id,
            base: &self.p.base,
            profile: &self.p.profile,
            classes: &self.p.classes,
            env_file: self.p.env_file.as_deref(),
            runtime: &self.p.runtime,
            primer: self.p.primer.as_deref(),
            file_map: &self.p.file_map,
            tool_exe: &self.deps.tool_exe,
            driver_env: &self.deps.env_vars,
            source_limit: self.deps.times.source_limit,
            again: sref.attempt > 1,
        };
        let result = |verdict: Verdict, reason: Option<String>, detail: SetupDetail| StepResult {
            block: sref.block.clone(),
            kind: BlockType::Op,
            attempt: sref.attempt,
            verdict,
            by: ResultBy::Driver,
            reason,
            artifacts: vec![],
            files: vec![],
            detail: ResultDetail::Setup(detail),
        };
        let r = match setup::run(&input, self.stop) {
            SetupEnd::Interrupted => {
                self.interrupt(sref, InterruptReason::DriverStopped)?;
                return Ok(Flow::Continue);
            }
            SetupEnd::Failed(why) => {
                let reason = util::event_line(&why).to_string();
                result(Verdict::Failed, Some(reason), SetupDetail { worktrees: Default::default(), definitions: Default::default() })
            }
            SetupEnd::Ok(env) => {
                let detail = SetupDetail {
                    worktrees: [(MAIN_REPO.to_string(), env.worktree.to_string_lossy().into_owned())].into(),
                    definitions: env.definitions.iter().map(|(c, d)| (c.clone(), d.key.clone())).collect(),
                };
                self.env = Some(env);
                result(Verdict::Ok, None, detail)
            }
        };
        self.append(|f| Ok(reducer::close_result(f, None, r)?)).map_err(|e| e.to_string())?;
        Ok(Flow::Continue)
    }

    fn build_env(&self) -> Result<&BuildEnv, String> {
        self.env.as_deref().ok_or_else(|| "internal error: no setup result in this driver".to_string())
    }

    /// The lane's folder in the build's copy, in the version in force.
    fn lane_dir(&self) -> PathBuf {
        self.c.paths.resolve(&script_dir(self.p.script.version)).join(LANE_DIR)
    }

    /// What the sessions of a step need before their spawn: the brief of each, with the text
    /// of its agent file ([`launch::agent_of`]), written to the `brief.md` of its folder, and its
    /// launch spec and options. `reviewers` has the reviewer of each (one session with `None` in
    /// a step without several).
    fn session_launches(
        &self,
        step: &StepOpened,
        args: &StepArgs<'_>,
        snap: &Snapshot,
        kind: StepKind,
        reviewers: &[Option<&str>],
    ) -> Result<Vec<(launch::SessionSpec, session::SessionOptions)>, Unfit> {
        let env = self.build_env()?;
        let class = args.engine.class.as_deref();
        let agent = |&reviewer: &Option<&str>| {
            let file = launch::agent_of(env, step, class, reviewer).map_err(|e| e.to_string())?;
            Ok(file.map(|a| AgentText { path: &a.path, text: &a.text }))
        };
        let agents = reviewers.iter().map(agent).collect::<Result<Vec<_>, String>>()?;
        let build = BuildFacts {
            id: &self.c.id,
            goal: &self.p.goal,
            base: &self.p.base,
            review_brief: self.p.review_brief.as_deref(),
            review_first: self.p.review_first,
            quick_check: self.p.profile.quick_check.as_deref(),
            paths: &self.c.paths,
            repo: &self.p.repo,
            lane_dir: &self.lane_dir(),
            worktree: &env.worktree,
        };
        let texts = Sources::new(build, snap, args.history).briefs(step, args.engine, args.asked, kind, &agents)?;
        let mut out = Vec::new();
        for (&reviewer, text) in reviewers.iter().zip(&texts) {
            let spec = launch::build_spec_for(env, step, class, reviewer).map_err(|e| e.to_string())?;
            let mut opts = launch::session_options_for(env, step, class, reviewer).map_err(|e| e.to_string())?;
            opts.kill_grace = self.deps.times.kill_grace;
            if let Some(t) = self.deps.times.step_timeout {
                opts.timeout = t;
            }
            let dir = &spec.input.step_dir;
            create_dir_synced(dir).and_then(|()| brief::write(dir, text)).map_err(|e| format!("cannot write brief.md: {e}"))?;
            out.push((spec, opts));
        }
        Ok(out)
    }

    /// A session step: the brief, then one session with the spawn retries.
    fn run_session(&mut self, step: &StepOpened, args: &StepArgs<'_>, sref: &StepRef, snap: &Snapshot, kind: StepKind) -> Result<Flow, String> {
        let (spec, opts) = match self.session_launches(step, args, snap, kind, &[None]) {
            Ok(mut l) => l.remove(0),
            Err(u) => return self.could_not_run(sref, u.cause, &u.message),
        };
        let envf = self.deps.env;
        let ended = retry_spawns(&self.deps.times.spawn_waits, self.stop, &spec.input.step_dir, "the runtime", || {
            session::run_step(self.ctx(), sref, &spec, &opts, envf, self.stop)
        });
        match ended {
            Retried::Done(Ok(_)) if kind == StepKind::Author => self.recheck_after_author(sref).map(|()| Flow::Continue),
            Retried::Done(Ok(_)) => Ok(Flow::Continue),
            Retried::Done(Err(e)) => Err(e.to_string()),
            Retried::Stopped => {
                self.interrupt(sref, InterruptReason::DriverStopped)?;
                Ok(Flow::Continue)
            }
            Retried::GaveUp => self.spawn_failed(sref),
        }
    }

    /// A review step with several reviewers: the brief for each, their sessions at the same
    /// time, then the join closes the step in one append once every session is over. The
    /// step's own `result.json` is written before the event, as the MCP server's is.
    fn run_reviewers(&mut self, step: &StepOpened, args: &StepArgs<'_>, sref: &StepRef, snap: &Snapshot) -> Result<Flow, String> {
        let wanted: Vec<_> = step.reviewers.iter().map(|r| Some(r.as_str())).collect();
        let launches = match self.session_launches(step, args, snap, StepKind::Review, &wanted) {
            Ok(l) => l,
            Err(u) => return self.could_not_run(sref, u.cause, &u.message),
        };
        let sessions: Vec<ReviewerSession> =
            step.reviewers.iter().zip(launches).map(|(name, (spec, opts))| ReviewerSession { name: name.clone(), spec, opts }).collect();
        let over = reviewers::run(self.ctx(), sref, &sessions, &self.deps.times.spawn_waits, self.deps.env, self.stop).map_err(|e| e.to_string())?;
        let joinable: Vec<(&str, Over, bool)> = step.reviewers.iter().zip(&over).map(|(name, (o, limit))| (name.as_str(), *o, limit.is_some())).collect();
        let stopped = self.stop.load(Ordering::SeqCst);
        let limit = self.p.profile.step_timeout_m;
        let file = self.c.paths.resolve(&step.dir).join(crate::layout::RESULT);
        let mut gave_up = false;
        self.append(|f| {
            let o = f.open.as_ref().ok_or_else(|| Refusal("the review step is not open".into()))?;
            match reviewers::join(stopped, &joinable, &o.reviews) {
                // Closed below, with the driver's message.
                Joined::Interrupted { reason: InterruptReason::SpawnFailed, .. } => {
                    gave_up = true;
                    Ok(vec![])
                }
                Joined::UsageLimit { index, exit, signal } => {
                    let usage = over[index].1.clone().unwrap_or_default();
                    let stop = session::usage_stop(sessions[index].spec.runtime, &usage);
                    Ok(reducer::usage_limited(f, sref, exit, signal, stop)?)
                }
                Joined::Interrupted { reason, exit, signal } => Ok(reducer::interrupt(f, sref, reason, exit, signal, limit)?),
                Joined::Result(verdict) => {
                    let (result, bytes) = reviewers::joined_result(o, verdict);
                    let events = reducer::close_result(f, None, result)?;
                    write_synced(&file, &bytes)?;
                    Ok(events)
                }
            }
        })
        .map_err(|e| e.to_string())?;
        if gave_up { self.spawn_failed(sref) } else { Ok(Flow::Continue) }
    }

    /// A session that could not be spawned in any try: the step closes
    /// `spawn-failed`, `driver.released` `error`, the final line, exit 1. The build stays
    /// restartable: no step open, the next try is the block's, branch and worktree kept.
    /// `script.stopped` is logged too; only one started with a lane file prints the
    /// error in place of the final line.
    fn spawn_failed(&mut self, sref: &StepRef) -> Result<Flow, String> {
        let tries = self.deps.times.spawn_waits.len() + 1;
        eprintln!("lanefactory: gave up after {tries} tries; step {} attempt {} closed spawn-failed", sref.block, sref.attempt);
        self.interrupt(sref, InterruptReason::SpawnFailed)?;
        let why = format!("the runtime of {} attempt {} could not be started", sref.block, sref.attempt);
        if self.read()?.fold.build.is_none_or(|b| is_lane_file(&b.lane)) {
            return self.broken(&why);
        }
        let text = self.log_stop(StopCause::Environment, self.asked(), &why)?;
        eprintln!("lanefactory: {text}");
        self.release(ReleaseReason::Error, 1).map(Flow::Exit)
    }

    /// A step that could not run, most often for something outside the
    /// script: closed without a result, so that the call runs again when the build goes on.
    fn could_not_run(&mut self, sref: &StepRef, cause: StopCause, why: &str) -> Result<Flow, String> {
        self.interrupt(sref, InterruptReason::CouldNotRun)?;
        let at = self.asked();
        self.script_stopped(cause, at, why)
    }

    /// The check that passed the head before.
    fn passed_before(&self, snap: &Snapshot) -> Option<CheckEvidence> {
        let head = snap.fold.head.as_ref().filter(|h| snap.fold.passed_check(h))?;
        snap.fold.verified.iter().rev().find(|e| e.snapshot == *head).cloned()
    }

    /// A check of a commit that passed before: no command runs, and the result names the
    /// step that has the evidence.
    fn repeat_check(&mut self, sref: &StepRef, snap: &Snapshot) -> Result<Flow, String> {
        let evidence = self.passed_before(snap).ok_or("internal error: no passed check of the head")?;
        let result = StepResult {
            block: sref.block.clone(),
            kind: BlockType::Check,
            attempt: sref.attempt,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![Artifact::at_snapshot("gate-record", &evidence.snapshot)],
            files: vec![],
            detail: ResultDetail::Check(CheckDetail { gate: None, evidence: Some(evidence) }),
        };
        self.append(|f| Ok(reducer::close_repeated_check(f, result)?)).map_err(|e| e.to_string())?;
        Ok(Flow::Continue)
    }

    /// A command of the script (`lane.run`): completed from its receipt when an earlier try got that
    /// far, else run at the logged head, where [`Driver::go_back`] has brought branch and worktree.
    fn run_command(&mut self, step: &StepOpened, args: &StepArgs<'_>, sref: &StepRef, snap: &Snapshot) -> Result<Flow, String> {
        let StepArgs { asked, history, .. } = *args;
        let run = RunArgs::of(asked)?;
        let call = call_id(&step.block, step.use_n);
        let args_sha256 = crate::replay::args_sha256(asked);
        let unfinished = history.unfinished.as_ref().filter(|c| c.id == call && c.op == step.op);
        // Only the tries since the arguments last changed are of this execution; the hash is that of the log.
        let same = unfinished.into_iter().flat_map(|c| c.tries.iter().rev()).take_while(|t| t.args_sha256 == step.args_sha256);
        let first = same.last().map_or(step.n, |t| t.n);
        let run_id = command::run_id(&self.c.id, &call, first, &args_sha256);
        let env = self.build_env()?;
        let head = snap.fold.head.as_ref().ok_or("internal error: no head")?.only_commit();
        let branch = format!("lanefactory/{}", self.c.id);
        let place = Place { worktree: &env.worktree, build: &self.c.id, branch: &branch, head };
        let paths = &self.c.paths;
        let this = Execution { place, paths, n: step.n, run_id: &run_id, call: &call, args_sha256: &args_sha256, commit: run.commit.as_deref() };
        let receipt = match this.receipt() {
            Ok(Some(r)) => match this.complete(&r) {
                Ok(()) => r,
                Err(why) => return self.could_not_run(sref, StopCause::Environment, &why),
            },
            Err(why) => return self.could_not_run(sref, StopCause::ChangedFile, &why),
            Ok(None) => {
                let dir = paths.resolve(&run_dir(&run_id));
                let (out, err) = (dir.join(RUN_STDOUT), dir.join(RUN_STDERR));
                let genv = env.gate_env(&step.block, head, &self.p.base, &self.deps.env_vars);
                let more = [("LANEFACTORY_CALL", call.as_str()), (command::RUN_ID_VAR, run_id.as_str())];
                let timeout = Duration::from_secs(run.timeout_s);
                let ran = create_dir_synced(&dir)
                    .and_then(|()| gate::run_command(&run.argv, &env.worktree, timeout, (&out, &err), (&genv, &more), &|pid| this.began(pid), self.stop));
                // Its group has ended; what it moved out of that could still write into the next call.
                let left = this.quiesce(cancel::STOP_TIMES);
                if left == Ok(true) {
                    eprintln!("lanefactory: stopped what {call} left running");
                }
                let ran = match ran {
                    Err(e) => return self.could_not_run(sref, StopCause::Environment, &format!("the command of {call}: {e}")),
                    Ok(Gated::Interrupted) => {
                        if let Err(why) = &left {
                            eprintln!("lanefactory: {why}");
                        }
                        self.interrupt(sref, InterruptReason::DriverStopped)?;
                        return Ok(Flow::Continue);
                    }
                    Ok(Gated::Done(Err(e))) => {
                        let why = format!("the command {} of {call} could not be started: {e}", run.argv[0]);
                        return self.could_not_run(sref, StopCause::Environment, &why);
                    }
                    Ok(Gated::Done(Ok(ran))) => ran,
                };
                if let Err(why) = left {
                    return self.could_not_run(sref, StopCause::Environment, &why);
                }
                // Before the git writes that follow.
                if let Some(why) = self.look_at_locks() {
                    if self.stop.load(Ordering::SeqCst) {
                        self.interrupt(sref, InterruptReason::DriverStopped)?;
                        return Ok(Flow::Continue);
                    }
                    return self.could_not_run(sref, StopCause::Environment, &why);
                }
                match this.settle(ran, &|p| self.deps.dies.is_some_and(|d| d(Point::Run(p)))) {
                    Ok(Settled::Done(r, refs)) => {
                        say_kept(&this.place, &format!("what {call} changed"), &refs);
                        *r
                    }
                    Ok(Settled::Refused(why, refs)) => {
                        say_kept(&this.place, &format!("what {call} left"), &refs);
                        return self.could_not_run(sref, StopCause::Refused, &why);
                    }
                    Ok(Settled::Died) => return Ok(Flow::Exit(1)),
                    Err(why) => return self.could_not_run(sref, StopCause::Environment, &why),
                }
            }
        };
        let result = receipt.result(sref, paths)?;
        self.append(|f| Ok(reducer::close_result(f, None, result)?)).map_err(|e| e.to_string())?;
        Ok(Flow::Continue)
    }

    /// A `lane.reset`: the head of the log moves to `T`, then branch and worktree, which
    /// [`Driver::go_back`] has brought to the head so far. That head is under a ref before the log
    /// leaves it. Wherever this ends early, the reset is asked for again: before `head.set` it
    /// starts anew, after it `go_back` finishes the way and the head is `T` already.
    fn run_reset(&mut self, step: &StepOpened, call: &Call, sref: &StepRef, snap: &Snapshot) -> Result<Flow, String> {
        let head = snap.fold.head.as_ref().ok_or("internal error: no head")?;
        let to = rules::reset_target(&snap.fold, call)?;
        if to != *head {
            let branch = format!("lanefactory/{}", self.c.id);
            // Of its own, so that the stops below may borrow the driver.
            let worktree = self.build_env()?.worktree.clone();
            let place = Place { worktree: &worktree, build: &self.c.id, branch: &branch, head: to.only_commit() };
            let deps = self.deps;
            let dies = |p| deps.dies.is_some_and(|d| d(Point::Restore(p)));
            let saved = match restore::save(&place, step.n, Some(head.only_commit()), &dies) {
                Ok(Some(saved)) => saved,
                Ok(None) => return Ok(Flow::Exit(1)),
                Err(why) => return self.could_not_run(sref, StopCause::Environment, &why),
            };
            let refs = saved.refs.clone();
            self.append(|f| Ok(reducer::set_head(f, sref, &to, refs)?)).map_err(|e| e.to_string())?;
            if self.died()? {
                return Ok(Flow::Exit(1));
            }
            match restore::go(&place, step.n, saved, &dies) {
                Ok(Restored::Done(refs)) => {
                    say_kept(&place, &format!("what {} left behind", call_id(&step.block, step.use_n)), &refs);
                    let late = self.append(|f| Ok(reducer::refs_saved(f, refs)?)).map_err(|e| e.to_string())?;
                    if !late.events.is_empty() && self.died()? {
                        return Ok(Flow::Exit(1));
                    }
                }
                Ok(Restored::Died) => return Ok(Flow::Exit(1)),
                Err(why) => return self.could_not_run(sref, StopCause::Environment, &why),
            }
        }
        let result = StepResult {
            block: sref.block.clone(),
            kind: step.kind,
            attempt: sref.attempt,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![],
            files: vec![],
            detail: ResultDetail::Reset(ResetDetail { to }),
        };
        self.append(|f| Ok(reducer::close_result(f, None, result)?)).map_err(|e| e.to_string())?;
        Ok(Flow::Continue)
    }

    fn run_check(&mut self, step: &StepOpened, sref: &StepRef, snap: &Snapshot) -> Result<Flow, String> {
        let env = self.build_env()?;
        let head = snap.fold.head.as_ref().ok_or("internal error: no head")?.only_commit();
        let genv = env.gate_env(&step.block, head, &self.p.base, &self.deps.env_vars);
        let leave_out = snap.fold.selected_spent().is_some();
        let run = gate::run_tests(&self.p.profile.tests, &env.worktree, head, &self.c.paths, &step.dir, &genv, leave_out, self.stop)
            .map_err(|e| format!("gate runner: {e}"))?;
        match run {
            Gated::Interrupted => self.interrupt(sref, InterruptReason::DriverStopped)?,
            Gated::Done(run) => {
                let unable = |r: GateReason| matches!(r, GateReason::Spawn | GateReason::Signal | GateReason::Timeout);
                if let Some(g) = run.gates.last().filter(|g| !g.is_selected() && g.reason.is_some_and(unable)) {
                    let how = g.reason.map_or("error", |r| r.as_str());
                    let out = self.c.paths.resolve(&g.out);
                    let why = format!("the check command {} could not run to its end ({how}); see {}", g.argv.join(" "), out.display());
                    return self.could_not_run(sref, StopCause::Environment, &why);
                }
                let files = run.files(&self.c.paths).map_err(|e| format!("cannot read the gate output: {e}"))?;
                let (rec, res) = run.events(&step.block, step.attempt, head, files);
                self.append(|f| Ok(reducer::close_check(f, rec, res)?)).map_err(|e| e.to_string())?;
            }
        }
        Ok(Flow::Continue)
    }
}

/// `git log` and `git diff --stat` between two commits, `None` when git cannot give them.
fn commits_of(repo: &Path, from: &str, to: &str) -> Option<(String, String)> {
    let range = format!("{from}..{to}");
    let git = |args: &[&str]| -> Option<String> {
        let out = crate::util::git_command(repo).args(args).stderr(std::process::Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    Some((git(&["log", "--no-color", "--no-show-signature", "--format=%h %s", &range])?, git(&["diff", "--no-ext-diff", "--no-color", "--stat", &range])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use crate::util::{CountingTokens, StepClock};
    use std::path::Path;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// A repository with a profile whose environment file is configured (so no runtime is
    /// looked up before the build), and a state root.
    fn world(tag: &str) -> (TempDir, PathBuf, PathBuf) {
        let tmp = TempDir::new(tag);
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".lanefactory")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(PROFILE_PATH), "schema = 1\nlane = \"skeleton\"\nenv_file = \"env.sh\"\n[[tests]]\nrun = [\"true\"]\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        let state = tmp.path().join("state");
        (tmp, repo, state)
    }

    fn run_start(repo: &Path, state: &Path, stop: &AtomicBool) -> (i32, String) {
        run_with(repo, state, |deps| {
            let args = StartArgs {
                goal: GoalSource::Text("Add retry".into()),
                lane: None,
                args: Default::default(),
                max_sessions: None,
                target: None,
                domain: Some("api".into()),
                no_merge: false,
                review_brief: None,
                json: true,
            };
            let mut out = Vec::new();
            let code = start(&args, deps, stop, &mut out);
            (code, String::from_utf8(out).unwrap())
        })
    }

    /// `f` with the dependencies of a driver in `repo`.
    fn run_with<T>(repo: &Path, state: &Path, f: impl FnOnce(&Deps<'_>) -> T) -> T {
        let st = state.as_os_str().to_owned();
        let env = move |k: &str| match k {
            "LANEFACTORY_HOME" => Some(st.clone()),
            "PATH" => std::env::var_os("PATH"),
            _ => None,
        };
        let deps = Deps {
            clock: &StepClock::golden(),
            tokens: &CountingTokens::default(),
            me: ProcessFacts { pid: 1, started: "s".into(), host: "h".into() },
            env: &env,
            env_vars: vec![],
            cwd: repo.to_path_buf(),
            tool_exe: "/opt/lanefactory".into(),
            command: vec!["lanefactory".into(), "start-build".into()],
            times: TIMES,
            merge_faults: &merge::no_faults,
            dies: None,
        };
        f(&deps)
    }

    /// [`world`] with a runtime on the path of the environment file, so setup passes. No
    /// call of these tests starts it.
    fn world_with_runtime(tag: &str) -> (TempDir, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let (tmp, repo, state) = world(tag);
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("claude"), "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = tmp.path().join("env.sh");
        std::fs::write(&env, format!("export PATH=\"{}:$PATH\"\n", bin.display())).unwrap();
        let profile = std::fs::read_to_string(repo.join(PROFILE_PATH)).unwrap();
        let profile = profile.replace("env_file = \"env.sh\"", &format!("env_file = \"{}\"\nmerge = false", env.display()));
        std::fs::write(repo.join(PROFILE_PATH), profile).unwrap();
        git(&repo, &["commit", "-q", "-am", "two"]);
        (tmp, repo, state)
    }

    /// A lane that runs the check `smoke` and then asks for a pass, though nothing changed.
    const SMOKE: &str = "def main(lane):\n    lane.check('smoke')\n    lane.finish(review=False)\n";

    /// The arguments of a `start-build` with the lane [`SMOKE`], written beside the repository.
    fn smoke(repo: &Path) -> StartArgs {
        let lanes = repo.with_file_name("lanes");
        std::fs::create_dir_all(&lanes).unwrap();
        std::fs::write(lanes.join("smoke.py"), SMOKE).unwrap();
        let lane = Some(lanes.join("smoke.py").to_string_lossy().into_owned());
        StartArgs {
            goal: GoalSource::Text("Add retry".into()),
            lane,
            args: Default::default(),
            max_sessions: None,
            target: None,
            domain: None,
            no_merge: false,
            review_brief: None,
            json: true,
        }
    }

    fn only_build(state: &Path) -> String {
        let mut dirs = std::fs::read_dir(state.join("builds")).unwrap();
        dirs.next().unwrap().unwrap().file_name().into_string().unwrap()
    }

    /// The other passes a lane may ask for are in `tests/e2e_rules.rs`: they need a change.
    #[test]
    fn an_empty_pass_stops_the_build_without_an_outcome() {
        let (_tmp, repo, state) = world_with_runtime("drv-empty-pass");
        let (code, out) = run_with(&repo, &state, |deps| {
            let mut out = Vec::new();
            let code = start(&smoke(&repo), deps, &AtomicBool::new(false), &mut out);
            (code, String::from_utf8(out).unwrap())
        });
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("the build does not pass: nothing changed since the base commit"), "{out}");
        let snap = log::read(&Layout::new(&state).build(&only_build(&state)).events()).unwrap();
        assert_eq!((snap.fold.outcome, snap.fold.ending.is_none(), snap.fold.open.is_none()), (None, true, true));
        let kinds: Vec<&str> = snap.events.iter().map(|e| e.data.kind()).collect();
        let check = ["step.opened", "verify.recorded", "step.result"];
        let setup = ["build.created", "driver.started", "step.opened", "step.result", "script.started"];
        assert_eq!(kinds, [&setup[..], &check, &["script.stopped", "driver.released"]].concat());
        let stopped = snap.events.iter().find_map(|e| match &e.data {
            EventData::ScriptStopped(s) => Some((s.reason, s.call.as_deref(), s.line.as_deref())),
            _ => None,
        });
        assert_eq!(stopped, Some((StopCause::Refused, Some("finish"), Some("smoke.py:3"))));
    }

    /// The sessions of one step get the same brief but for the agent text of each.
    #[test]
    fn an_agent_text_is_in_the_brief_of_its_session_only() {
        let (_tmp, repo, state) = world_with_runtime("drv-agent");
        let profile = std::fs::read_to_string(repo.join(PROFILE_PATH)).unwrap();
        std::fs::write(repo.join(PROFILE_PATH), format!("{profile}[[reviewers]]\nname = \"a\"\n[[reviewers]]\nname = \"b\"\nagent = \"r.md\"\n")).unwrap();
        std::fs::write(repo.join("r.md"), "---\nname: r\ndescription: d\n---\n\nTimes are in milliseconds.\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "three"]);
        run_with(&repo, &state, |deps| {
            let stop = AtomicBool::new(false);
            let new = prepare(&smoke(&repo), deps, &stop).unwrap_or_else(|e| panic!("{}", e.message));
            let c = claim(&new, deps).unwrap();
            let (c, _) = create(&new, c, deps, &stop).ok().unwrap();
            let p = new.p;
            let mut out = Vec::new();
            let script = p.script_chooser(&c.paths, deps, &stop);
            let mut d = Driver { p: &p, c: &c, deps, script, stop: &stop, json: true, out: &mut out, env: None, env_due: false, saved: None };
            d.append(|f| Ok(reducer::driver_started(f, &deps.me, vec![], crate::BUILD)?)).unwrap();
            assert!(matches!(d.turn(), Ok(Flow::Continue)), "setup");
            let engine = CallArgs { role: Some("review".into()), class: Some("reviewer".into()), ..CallArgs::default() };
            let step = StepOpened {
                n: 2,
                block: "review".into(),
                kind: BlockType::Review,
                op: Work::Review,
                attempt: 1,
                use_n: 1,
                try_n: 1,
                args_sha256: "a".into(),
                token: "t".into(),
                dir: crate::layout::step_dir(2, "review", 1),
                runs_as: crate::work::RunsAs::Session,
                repair_of: None,
                reviewers: vec!["a".into(), "b".into()],
                ending: None,
                line: None,
            };
            let snap = d.read().unwrap();
            let (asked, history) = (serde_json::Map::new(), History::compare(&snap.fold, &c.paths).unwrap().0);
            let args = StepArgs { engine: &engine, asked: &asked, history: &history };
            let launches = d.session_launches(&step, &args, &snap, StepKind::Review, &[Some("a"), Some("b")]).map_err(|u| u.message).unwrap();
            let [a, b] = [0, 1].map(|i: usize| std::fs::read_to_string(launches[i].0.input.step_dir.join("brief.md")).unwrap());
            assert!(!a.contains("# Agent"), "{a}");
            let (from, to) = (b.find("\n# Agent\n").unwrap(), b.find("\n# Goal\n").unwrap());
            assert!(b[from..to].ends_with("\n<agent>\nTimes are in milliseconds.\n</agent>\n"), "{b}");
            assert_eq!(format!("{}{}", &b[..from], &b[to..]), a);
        });
    }

    fn spawn_error() -> SessionError {
        SessionError::Spawn(std::io::Error::from_raw_os_error(libc::ENOENT))
    }

    #[test]
    fn spawn_waits_of_a_real_build() {
        assert_eq!(TIMES.spawn_waits.map(|d| d.as_secs()), [1, 4, 16]);
    }

    #[test]
    fn four_spawn_errors_give_up_after_the_three_waits() {
        let waits = [Duration::from_millis(20), Duration::from_millis(40), Duration::from_millis(80)];
        let (mut calls, mut heard) = (0, vec![]);
        let t0 = std::time::Instant::now();
        let r = with_spawn_retries::<()>(
            &waits,
            &AtomicBool::new(false),
            || {
                calls += 1;
                Err(spawn_error())
            },
            |n, e| heard.push((n, e.raw_os_error())),
        );
        assert!(matches!(r, Retried::GaveUp), "{r:?}");
        assert_eq!(calls, 4);
        assert_eq!(heard, (1..=4).map(|n| (n, Some(libc::ENOENT))).collect::<Vec<_>>());
        assert!(t0.elapsed() >= Duration::from_millis(140), "every wait is slept: {:?}", t0.elapsed());
    }

    #[test]
    fn a_retry_that_spawns_ends_the_retries() {
        let mut calls = 0;
        let r = with_spawn_retries(
            &[Duration::ZERO; 3],
            &AtomicBool::new(false),
            || {
                calls += 1;
                if calls < 3 { Err(spawn_error()) } else { Ok(calls) }
            },
            |_, _| {},
        );
        assert!(matches!(r, Retried::Done(Ok(3))), "{r:?}");
    }

    #[test]
    fn an_error_other_than_a_spawn_error_is_not_retried() {
        let mut calls = 0;
        let r = with_spawn_retries::<()>(
            &[Duration::ZERO; 3],
            &AtomicBool::new(false),
            || {
                calls += 1;
                Err(SessionError::Io(std::io::Error::other("disk full")))
            },
            |_, _| panic!("not a spawn error"),
        );
        assert!(matches!(r, Retried::Done(Err(SessionError::Io(_)))), "{r:?}");
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_stop_during_a_wait_ends_the_retries_within_the_poll() {
        let stop = AtomicBool::new(false);
        let mut calls = 0;
        let t0 = std::time::Instant::now();
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                stop.store(true, Ordering::SeqCst);
            });
            with_spawn_retries::<()>(
                &[Duration::from_secs(30); 3],
                &stop,
                || {
                    calls += 1;
                    Err(spawn_error())
                },
                |_, _| {},
            )
        });
        assert!(matches!(r, Retried::Stopped), "{r:?}");
        assert_eq!(calls, 1);
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_stop_before_the_id_claim_creates_nothing() {
        let (_tmp, repo, state) = world("drv-stop-claim");
        let (code, out) = run_start(&repo, &state, &AtomicBool::new(true));
        assert_eq!((code, out.as_str()), (130, ""));
        assert!(!state.join("builds").exists(), "no build folder");
    }

    #[test]
    fn a_stop_just_before_build_created_removes_the_claim() {
        let (_tmp, repo, state) = world("drv-stop-create");
        let st = state.as_os_str().to_owned();
        let env = move |k: &str| match k {
            "LANEFACTORY_HOME" => Some(st.clone()),
            "PATH" => std::env::var_os("PATH"),
            _ => None,
        };
        let deps = Deps {
            clock: &StepClock::golden(),
            tokens: &CountingTokens::default(),
            me: ProcessFacts { pid: 1, started: "s".into(), host: "h".into() },
            env: &env,
            env_vars: vec![],
            cwd: repo.clone(),
            tool_exe: "/opt/lanefactory".into(),
            command: vec![],
            times: TIMES,
            merge_faults: &merge::no_faults,
            dies: None,
        };
        let args = StartArgs {
            goal: GoalSource::Text("Add retry".into()),
            lane: None,
            args: Default::default(),
            max_sessions: None,
            target: None,
            domain: None,
            no_merge: false,
            review_brief: None,
            json: false,
        };
        let new = prepare(&args, &deps, &AtomicBool::new(false)).unwrap();
        let c = claim(&new, &deps).unwrap();
        let dir = c.paths.dir.clone();
        assert!(dir.join("goal.md").is_file() && dir.join("driver.lock").is_file());
        assert!(matches!(create(&new, c, &deps, &AtomicBool::new(true)), Err(NotCreated::Stopped)));
        assert!(!dir.exists(), "the claimed folder is removed");
        assert_eq!(std::fs::read_dir(state.join("builds")).unwrap().count(), 0);
        // Not stopped: build.created is written with the facts read before.
        let c = claim(&new, &deps).unwrap();
        let (c, a) = create(&new, c, &deps, &AtomicBool::new(false)).ok().unwrap();
        let b = a.fold.build.unwrap();
        assert_eq!(b.id, c.id);
        assert_eq!((b.repos.len(), b.only_repo().name.as_str()), (1, "main"));
        assert_eq!(b.only_repo().root_commit, git(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(b.only_repo().base, b.only_repo().root_commit);
        assert_eq!(b.goal_sha256, sha256::hex(b"Add retry"));
        assert_eq!(std::fs::read(c.paths.goal()).unwrap(), b"Add retry");
        assert!(c.id.starts_with("repo-add-retry-"), "{}", c.id);
    }

    #[test]
    fn the_commits_of_the_handoff_do_not_depend_on_the_settings_of_the_user() {
        let tmp = TempDir::new("handoff-commits");
        let (from, to) = crate::testutil::two_commits(tmp.path());
        let plain = commits_of(tmp.path(), &from, &to).unwrap();
        assert!(plain.0.ends_with(" two\n") && plain.1.contains("a.txt | 2 +-"), "{plain:?}");
        crate::testutil::odd_settings(tmp.path());
        assert_eq!(commits_of(tmp.path(), &from, &to).unwrap(), plain);
    }
}
