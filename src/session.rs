//! One runtime session for a session step (contract sections 3 and 7): open the step,
//! write the runtime's launch files and `argv.json`, spawn the runtime in the build's worktree in
//! its own process group with its stream in `stream.jsonl`, append `session.started` (the
//! spawn and that append are one critical section of the log), wait for exit,
//! the wall-clock step timeout, the stop flag, an output file past its size limit or, for
//! a runtime that does not stop on its accepted result, the grace after that result, parse
//! the stream into `usage` events, and close the step with `step.interrupted` if no result
//! closed it.

use std::fmt;
use std::fs::File;
use std::io::{self, BufReader};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::chooser::{Call, Ending};
use crate::cpus;
use crate::event::{EventData, InterruptReason, SessionStarted, StepOpened, StepRef, Usage, UsageStop};
use crate::fold::Fold;
use crate::gate::{KILL_GRACE, POLL, exited, reap_group, stop_group};
use crate::launch::SessionSpec;
use crate::layout::{ARGV, BuildPaths, CALL, FILES_READ, FILES_READ_STUB, STDERR_FILE, STREAM, create_dir_synced, write_synced};
use crate::log::{self, AppendError, GuardError};
use crate::reducer;
use crate::replay::{args_sha256, canonical_args};
use crate::rules;
use crate::runtime::{Launch, RuntimeId, StreamSummary, UsageLimit};
use crate::util::{Clock, process_start_time};
use crate::work::{RunsAs, Work};
use serde_json::{Map, Value};

/// The build a session belongs to: its folder and the event clock.
#[derive(Clone, Copy)]
pub struct BuildCtx<'a> {
    pub paths: &'a BuildPaths,
    pub clock: &'a dyn Clock,
}

impl BuildCtx<'_> {
    fn append<F>(&self, guard: F) -> Result<log::Appended, AppendError>
    where
        F: FnOnce(&Fold) -> Result<Vec<EventData>, GuardError>,
    {
        log::append(&self.paths.events(), self.clock, guard)
    }
}

/// Creates the folder of a step about to open, inside the critical section of its
/// `step.opened`: synced, with the call's arguments in `call.json` and, for a session step,
/// the stub of `files-read.json` (`files: null`, not collected).
fn prepare_step(ctx: BuildCtx<'_>, s: &StepOpened, call: &Call) -> io::Result<()> {
    let dir = ctx.paths.resolve(&s.dir);
    create_dir_synced(&dir)?;
    write_synced(&dir.join(CALL), canonical_args(&call.args).as_bytes())?;
    if s.runs_as == RunsAs::Session {
        write_synced(&dir.join(FILES_READ), FILES_READ_STUB.as_bytes())?;
    }
    Ok(())
}

/// Opens the step of `call` ([`reducer::open_call`]) with its folder.
pub fn open_call(ctx: BuildCtx<'_>, call: &Call, token: &str) -> Result<StepOpened, AppendError> {
    open_with(ctx, call, |f| reducer::open_call(f, call, token))
}

/// Opens the step of the engine's own check ([`reducer::open_final_check`]) with its folder.
pub fn open_final_check(ctx: BuildCtx<'_>, token: &str) -> Result<StepOpened, AppendError> {
    open_with(ctx, &rules::final_check(), |f| reducer::open_final_check(f, token))
}

fn open_with(ctx: BuildCtx<'_>, call: &Call, guard: impl FnOnce(&Fold) -> Result<StepOpened, log::Refusal>) -> Result<StepOpened, AppendError> {
    let mut opened = None;
    ctx.append(|f| {
        let s = guard(f)?;
        prepare_step(ctx, &s, call)?;
        opened = Some(s.clone());
        Ok(vec![EventData::StepOpened(s)])
    })?;
    Ok(opened.expect("the guard ran"))
}

/// Opens the record step, with its folder: of `ending`, admitted here
/// ([`reducer::admit_ending`]), or again of the ending already admitted
/// ([`reducer::reopen_record`]).
pub fn open_record(ctx: BuildCtx<'_>, ending: Option<&Ending>, token: &str) -> Result<StepOpened, AppendError> {
    let mut opened = None;
    ctx.append(|f| {
        let (events, args) = match ending {
            Some(e) => (reducer::admit_ending(f, e, token)?, reducer::ending_call(e).args),
            None => {
                let args = recorded_args(ctx, f)?;
                (vec![EventData::StepOpened(reducer::reopen_record(f, &args, token)?)], args)
            }
        };
        if let Some(EventData::StepOpened(s)) = events.last() {
            prepare_step(ctx, s, &reducer::record_call(&s.block, &args))?;
            opened = Some(s.clone());
        }
        Ok(events)
    })?;
    Ok(opened.expect("the guard opened the record step"))
}

/// The arguments of the newest record step, from its `call.json`; it is read only when the log
/// says that there are any.
fn recorded_args(ctx: BuildCtx<'_>, f: &Fold) -> io::Result<Map<String, Value>> {
    let none = Map::new();
    let newest = f.steps.iter().rev().find(|s| s.op == Work::Record);
    let Some(s) = newest.filter(|s| s.args_sha256 != args_sha256(&none)) else { return Ok(none) };
    let path = ctx.paths.resolve(&s.dir).join(CALL);
    let bytes = std::fs::read(&path)?;
    if crate::sha256::hex(&bytes) != s.args_sha256 {
        return Err(io::Error::other(format!("{} does not match the SHA-256 in the log", path.display())));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// The size limit of a session's `stream.jsonl`.
pub const STREAM_LIMIT: u64 = 512 * 1024 * 1024;
/// The size limit of a session's `stderr.log`.
pub const STDERR_LIMIT: u64 = 64 * 1024 * 1024;

/// How long a session may outlive its accepted result when its runtime does not stop on
/// it ([`RuntimeId::stops_on_result`](crate::runtime::RuntimeId::stops_on_result)).
pub const RESULT_GRACE: Duration = Duration::from_secs(120);
/// How often the log is read for that accepted result.
const RESULT_POLL: Duration = Duration::from_millis(250);

/// Limits and recorded facts of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    /// `step_timeout_m`, recorded as the `limit.hit` `time` value.
    pub step_timeout_m: u64,
    /// The wall-clock limit; `step_timeout_m` minutes unless a test shortens it.
    pub timeout: Duration,
    /// Grace between TERM and KILL when the group is stopped.
    pub kill_grace: Duration,
    /// From the accepted result to the stop of a session that does not stop itself
    /// ([`RESULT_GRACE`] unless a test shortens it).
    pub result_grace: Duration,
    /// Past this many bytes in `stream.jsonl` the group is stopped ([`STREAM_LIMIT`]
    /// unless a test shortens it).
    pub stream_limit: u64,
    /// Past this many bytes in `stderr.log` the group is stopped ([`STDERR_LIMIT`]).
    pub stderr_limit: u64,
    /// The definition key, recorded in `session.started`.
    pub definition: String,
    /// The path of the agent file whose text the session got, recorded there too.
    pub agent: Option<String>,
    /// The most CPUs of the session; `None`: those of the driver.
    pub max_cpus: Option<u32>,
}

impl SessionOptions {
    pub fn new(step_timeout_m: u64, definition: impl Into<String>) -> Self {
        Self {
            step_timeout_m,
            timeout: Duration::from_secs(step_timeout_m.saturating_mul(60)),
            kill_grace: KILL_GRACE,
            result_grace: RESULT_GRACE,
            stream_limit: STREAM_LIMIT,
            stderr_limit: STDERR_LIMIT,
            definition: definition.into(),
            agent: None,
            max_cpus: None,
        }
    }
}

/// How the session process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It exited by itself; what was left of its group was killed.
    Exited,
    /// The step timeout: the group was stopped (TERM, grace, KILL).
    Timeout,
    /// The stop flag: the group was stopped (TERM, grace, KILL), or never started.
    Stopped,
    /// `stream.jsonl` or `stderr.log` passed its size limit: the group was stopped and the
    /// step closes `no-result` (a runaway stream is a session without a result).
    OutputLimit,
    /// It outlived its accepted result by [`SessionOptions::result_grace`]: the group was
    /// stopped; the step is closed already, or the reviewer's review recorded.
    AfterResult,
}

/// How the step was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// Something else closed it while the session ran (in M1 the MCP server's accepted
    /// `result`).
    Elsewhere,
    /// This module appended `step.interrupted` with this reason.
    Interrupted(InterruptReason),
}

/// How one session ended, whatever it means for its step.
#[derive(Debug, Clone)]
pub struct SessionEnd {
    /// The session's pid (= its process group id); `None` when the stop flag was set
    /// before the spawn.
    pub pid: Option<u32>,
    pub ended: Ended,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub stream: StreamSummary,
    /// `usage` events written (repeats skipped).
    pub usage_written: usize,
}

impl SessionEnd {
    /// The account's usage limit in the session's stream, unless the step timeout or the
    /// driver stopped the session: those keep their own reasons.
    pub fn usage_limit(&self) -> Option<&UsageLimit> {
        match self.ended {
            Ended::Exited | Ended::OutputLimit | Ended::AfterResult => self.stream.usage_limit.as_ref(),
            Ended::Timeout | Ended::Stopped => None,
        }
    }
}

/// What a `limit.hit` `usage` records of a session's limit.
pub fn usage_stop(runtime: RuntimeId, limit: &UsageLimit) -> UsageStop {
    UsageStop { runtime: Some(runtime), message: limit.message.clone(), resets: limit.resets.clone() }
}

/// What one session did.
#[derive(Debug, Clone)]
pub struct SessionRun {
    /// The session's pid (= its process group id); `None` when the stop flag was set
    /// before the spawn.
    pub pid: Option<u32>,
    pub ended: Ended,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub stream: StreamSummary,
    /// `usage` events written (repeats skipped).
    pub usage_written: usize,
    pub closed: Closed,
    /// The fold after the last append.
    pub fold: Fold,
}

/// Why a session could not be run. Except where noted the step stays open and the
/// caller decides how to close it.
#[derive(Debug)]
pub enum SessionError {
    /// The launch spec failed [`crate::runtime::SessionInput::validate`]; nothing was written or appended.
    Invalid(String),
    /// The runtime could not be spawned; nothing was appended and the step is open.
    Spawn(io::Error),
    /// Writing the launch files or reading the stream failed. If the session was running
    /// its group has been stopped.
    Io(io::Error),
    /// An append failed (log error, refusal). If the session was running its group has
    /// been stopped.
    Append(AppendError),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Invalid(why) => write!(f, "invalid launch spec: {why}"),
            SessionError::Spawn(e) => write!(f, "could not start the runtime: {e}"),
            SessionError::Io(e) => write!(f, "session I/O error: {e}"),
            SessionError::Append(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<AppendError> for SessionError {
    fn from(e: AppendError) -> Self {
        SessionError::Append(e)
    }
}

impl From<io::Error> for SessionError {
    fn from(e: io::Error) -> Self {
        SessionError::Io(e)
    }
}

/// `argv.json`: the program, its arguments, the working directory and the *names* of the
/// environment variables (values may hold credentials from the environment file and are
/// never written).
fn argv_json(spec: &SessionSpec, launch: &Launch) -> Vec<u8> {
    let argv: Vec<String> =
        std::iter::once(spec.exe.as_os_str()).chain(launch.args.iter().map(|a| a.as_os_str())).map(|a| a.to_string_lossy().into_owned()).collect();
    let v = serde_json::json!({
        "schema": 1,
        "argv": argv,
        "cwd": spec.input.worktree.to_string_lossy(),
        "env": launch.env.keys().collect::<Vec<_>>(),
    });
    let mut b = serde_json::to_vec(&v).expect("JSON values serialise");
    b.push(b'\n');
    b
}

/// Runs one session for the open step `step` and closes the step if nothing else did:
/// `no-result` after an exit or an output file past its limit, `usage-limit` instead (with
/// `limit.hit` `usage`) when its stream shows the account's usage limit, `timeout` (with `limit.hit` `time`) after the step timeout,
/// `driver-stopped` after the stop flag. `env` reads the driver's environment
/// (`HOME`, `USER`, `PATH`).
pub fn run_step(
    ctx: BuildCtx<'_>,
    step: &StepRef,
    spec: &SessionSpec,
    opts: &SessionOptions,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    stop: &AtomicBool,
) -> Result<SessionRun, SessionError> {
    let end = run_one(ctx, step, spec, opts, env, stop)?;
    let (closed, fold) = close(ctx, step, &end, spec.runtime, opts)?;
    Ok(SessionRun { pid: end.pid, ended: end.ended, exit: end.exit, signal: end.signal, stream: end.stream, usage_written: end.usage_written, closed, fold })
}

/// Runs one session for the open step `step` up to its `usage` events and leaves the step
/// as it is. In a step with reviewers the session is that of `spec.input.reviewer`.
pub fn run_one(
    ctx: BuildCtx<'_>,
    step: &StepRef,
    spec: &SessionSpec,
    opts: &SessionOptions,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    stop: &AtomicBool,
) -> Result<SessionEnd, SessionError> {
    let input = &spec.input;
    input.validate().map_err(SessionError::Invalid)?;
    // Refuse before spawning what session.started would refuse after it, and a spec
    // written for another step folder or token than the open step's.
    let snap = log::read(&ctx.paths.events()).map_err(AppendError::Log)?;
    let reviewer = input.reviewer.as_deref();
    let why = match &snap.fold.open {
        Some(o) if o.block == step.block && o.attempt == step.attempt && o.takes_session(reviewer) => {
            let dir = ctx.paths.resolve(&o.dir);
            let dir = reviewer.map_or(dir.clone(), |r| dir.join(r));
            (dir != input.step_dir || o.token != input.token)
                .then(|| format!("the launch spec names another step folder or token than step {} attempt {}", step.block, step.attempt))
        }
        _ => Some(format!("step {} attempt {} is not an open session step without a session", step.block, step.attempt)),
    };
    if let Some(why) = why {
        return Err(AppendError::Refused(crate::log::Refusal(why)).into());
    }
    if stop.load(Ordering::SeqCst) {
        return Ok(SessionEnd { pid: None, ended: Ended::Stopped, exit: None, signal: None, stream: StreamSummary::default(), usage_written: 0 });
    }
    // Launch files and argv.json, then the output files.
    let launch = spec.runtime.launch(input, env);
    create_dir_synced(&input.step_dir)?;
    for (path, bytes) in &launch.files {
        write_synced(path, bytes)?;
    }
    write_synced(&input.step_dir.join(ARGV), &argv_json(spec, &launch))?;
    let stream_path = input.step_dir.join(STREAM);
    let stream_file = File::create(&stream_path)?;
    let stderr_file = File::create(input.step_dir.join(STDERR_FILE))?;

    // Chosen before the log is locked: it takes a moment.
    let set = opts.max_cpus.and_then(cpus::pick);
    let mut cmd = Command::new(&spec.exe);
    cmd.args(&launch.args)
        .current_dir(&input.worktree)
        .env_clear()
        .envs(&launch.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stream_file.try_clone()?))
        .stderr(Stdio::from(stderr_file))
        .process_group(0);
    terminate_with_parent(&mut cmd);
    if let Some(set) = &set {
        cpus::limit(&mut cmd, set);
    }
    let grace = opts.kill_grace;

    // Spawn and session.started in one critical section of the log: a runtime
    // that calls `result` at once waits for the append lock, so its result is accepted only
    // after session.started. The leader is not reaped before its start time is read; if
    // the registration fails, the group is stopped.
    let session = |pid: u32, started: String| SessionStarted {
        block: step.block.clone(),
        attempt: step.attempt,
        pid,
        pgid: pid,
        started,
        prefix_hash: launch.prefix_hash.clone(),
        definition: opts.definition.clone(),
        runtime: spec.runtime,
        model: input.model.clone(),
        effort: input.effort.clone(),
        reviewer: input.reviewer.clone(),
        agent: opts.agent.clone(),
    };
    let mut spawned: Option<Child> = None;
    let mut spawn_error: Option<io::Error> = None;
    let registered = ctx.append(|f| -> Result<Vec<EventData>, GuardError> {
        // The guard first, so nothing is spawned for a step that takes no session.
        reducer::session_started(f, session(0, String::new()))?;
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                spawn_error = Some(e);
                return Ok(vec![]);
            }
        };
        let pid = child.id();
        spawned = Some(child);
        let started = process_start_time(pid)?;
        Ok(reducer::session_started(f, session(pid, started))?)
    });
    if let Some(e) = spawn_error {
        return Err(SessionError::Spawn(e));
    }
    let mut child = match (registered, spawned) {
        (Ok(_), Some(child)) => child,
        (Err(e), Some(mut child)) => {
            stop_group(&mut child, grace)?;
            return Err(e.into());
        }
        (Err(e), None) => return Err(e.into()),
        (Ok(_), None) => unreachable!("the guard either spawned or recorded the spawn error"),
    };
    let pid = child.id();
    if let Some(set) = &set {
        cpus::warn_unless_set(pid, set);
    }

    // An unreadable log says nothing here; the appends below report it.
    let closed = || log::read(&ctx.paths.events()).is_ok_and(|s| has_result(&s.fold, step, reviewer));
    let watch = !spec.runtime.stops_on_result();
    let (ended, status) = wait(&mut child, opts, stop, &input.step_dir, || watch && closed())?;
    stream_file.sync_data()?;
    let summary = spec.runtime.parse_stream(BufReader::new(File::open(&stream_path)?))?;

    let session_id = summary.session_id.clone().unwrap_or_default();
    let usage: Vec<Usage> = summary
        .usage
        .iter()
        .map(|m| Usage {
            block: step.block.clone(),
            attempt: step.attempt,
            session_id: session_id.clone(),
            message_id: m.message_id.clone(),
            input: m.input,
            cache_read: m.cache_read,
            cache_write: m.cache_write,
            output: m.output,
            reviewer: input.reviewer.clone(),
        })
        .collect();
    let usage_written = ctx.append(|f| Ok(reducer::usages(f, usage)?))?.events.len();

    Ok(SessionEnd { pid: Some(pid), ended, exit: status.code(), signal: status.signal(), stream: summary, usage_written })
}

/// Waits for the session to exit, the step timeout, the stop flag, an output file of
/// `step_dir` past its size limit or the grace after `closed` first holds.
fn wait(child: &mut Child, opts: &SessionOptions, stop: &AtomicBool, step_dir: &Path, closed: impl Fn() -> bool) -> io::Result<(Ended, ExitStatus)> {
    let files = [(step_dir.join(STREAM), opts.stream_limit), (step_dir.join(STDERR_FILE), opts.stderr_limit)];
    let over = || {
        files.iter().find_map(|(path, limit)| {
            let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            (len > *limit).then(|| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                format!("{name} passed its limit of {limit} bytes")
            })
        })
    };
    wait_with(child, opts, stop, exited, over, closed)
}

/// [`wait`] with the exit and size checks given; an error from the exit check stops the
/// group before it is returned. A size check that names a file stops the group and
/// prints one line on the driver's stderr. `closed` is asked every [`RESULT_POLL`] until
/// it holds; [`SessionOptions::result_grace`] later the group is stopped.
pub(crate) fn wait_with(
    child: &mut Child,
    opts: &SessionOptions,
    stop: &AtomicBool,
    mut exited: impl FnMut(&Child) -> io::Result<bool>,
    over_limit: impl Fn() -> Option<String>,
    closed: impl Fn() -> bool,
) -> io::Result<(Ended, ExitStatus)> {
    // No deadline when the timeout is too large to add.
    let deadline = Instant::now().checked_add(opts.timeout);
    let mut next_look = Instant::now();
    let mut closed_at: Option<Instant> = None;
    loop {
        match exited(child) {
            Ok(true) => return Ok((Ended::Exited, reap_group(child)?)),
            Ok(false) => {}
            Err(e) => {
                let _ = stop_group(child, opts.kill_grace);
                return Err(e);
            }
        }
        if stop.load(Ordering::SeqCst) {
            return Ok((Ended::Stopped, stop_group(child, opts.kill_grace)?));
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok((Ended::Timeout, stop_group(child, opts.kill_grace)?));
        }
        if let Some(why) = over_limit() {
            eprintln!("lanefactory: {why}; the session (pid {}) was stopped", child.id());
            return Ok((Ended::OutputLimit, stop_group(child, opts.kill_grace)?));
        }
        match closed_at {
            Some(at) if at.elapsed() >= opts.result_grace => {
                return Ok((Ended::AfterResult, stop_group(child, opts.kill_grace)?));
            }
            None if Instant::now() >= next_look => {
                closed_at = closed().then(Instant::now);
                next_look = Instant::now() + RESULT_POLL;
            }
            _ => {}
        }
        sleep(POLL);
    }
}

/// Linux: the child is sent SIGTERM when the thread that spawned it dies (D45),
/// so a driver killed outright does not leave its session running
/// with no step timeout. `PR_SET_PDEATHSIG` is set between fork and exec; if the parent
/// died before that, `getppid` no longer names it and the child terminates itself. The
/// signal follows the spawning *thread*, so the driver spawns from the thread that waits.
/// Other platforms: nothing.
#[cfg(target_os = "linux")]
pub fn terminate_with_parent(cmd: &mut Command) {
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: the closure runs in the forked child before exec and calls only
    // async-signal-safe functions (prctl, getppid, raise); it allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }
}

/// Other platforms: nothing.
#[cfg(not(target_os = "linux"))]
pub fn terminate_with_parent(_cmd: &mut Command) {}

/// Whether `step` is the open step.
fn is_open(fold: &Fold, step: &StepRef) -> bool {
    fold.open.as_ref().is_some_and(|o| o.block == step.block && o.attempt == step.attempt)
}

/// Whether the session of `step` has its accepted result: the step is closed or, in a step
/// with reviewers, the review of `reviewer` is recorded.
fn has_result(fold: &Fold, step: &StepRef, reviewer: Option<&str>) -> bool {
    !is_open(fold, step) || reviewer.is_some_and(|r| fold.open.as_ref().is_some_and(|o| o.reviews.contains_key(r)))
}

/// Appends `step.interrupted` for `step` if it is still open.
fn close(ctx: BuildCtx<'_>, step: &StepRef, end: &SessionEnd, runtime: RuntimeId, opts: &SessionOptions) -> Result<(Closed, Fold), AppendError> {
    let limit = end.usage_limit();
    let reason = match end.ended {
        _ if limit.is_some() => InterruptReason::UsageLimit,
        // After a result the step is closed and nothing is appended.
        Ended::Exited | Ended::OutputLimit | Ended::AfterResult => InterruptReason::NoResult,
        Ended::Timeout => InterruptReason::Timeout,
        Ended::Stopped => InterruptReason::DriverStopped,
    };
    let done = ctx.append(|f| {
        if !is_open(f, step) {
            return Ok(vec![]);
        }
        Ok(match limit {
            Some(l) => reducer::usage_limited(f, step, end.exit, end.signal, usage_stop(runtime, l))?,
            None => reducer::interrupt(f, step, reason, end.exit, end.signal, opts.step_timeout_m)?,
        })
    })?;
    let closed = if done.events.is_empty() { Closed::Elsewhere } else { Closed::Interrupted(reason) };
    Ok((closed, done.fold))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_json_names_the_environment_and_holds_no_value() {
        let env = crate::launch::BuildEnv::for_tests("/state", "b", "/wt", "/opt/claude", "/opt/lanefactory").with_env_extra([("PATH", "/env/bin")]);
        let opened = crate::event::StepOpened {
            n: 2,
            block: "implement".into(),
            kind: crate::work::BlockType::Change,
            op: crate::work::Work::Change,
            attempt: 1,
            use_n: 1,
            try_n: 1,
            args_sha256: "a".into(),
            token: "t0k".into(),
            dir: "steps/02-implement-a1".into(),
            runs_as: RunsAs::Session,
            repair_of: None,
            reviewers: vec![],
            ending: None,
            line: None,
        };
        let spec = crate::launch::build_spec(&env, &opened).unwrap();
        let launch = Launch {
            files: vec![],
            args: vec!["-p".into(), "hi".into()],
            env: spec.runtime.launch(&spec.input, |k| (k == "HOME").then(|| "/h".into())).env,
            prefix_hash: String::new(),
        };
        assert_eq!(
            String::from_utf8(argv_json(&spec, &launch)).unwrap(),
            "{\"argv\":[\"/opt/claude\",\"-p\",\"hi\"],\"cwd\":\"/wt\",\"env\":[\"BASH_DEFAULT_TIMEOUT_MS\",\"BASH_MAX_TIMEOUT_MS\",\
             \"CLAUDE_CODE_AUTO_COMPACT_WINDOW\",\"CLAUDE_CODE_DISABLE_AUTO_MEMORY\",\"FORCE_PROMPT_CACHING_5M\",\"GIT_CONFIG_COUNT\",\"GIT_CONFIG_KEY_0\",\"GIT_CONFIG_VALUE_0\",\"HOME\",\"LANG\",\"PATH\",\"TERM\"],\"schema\":1}\n"
        );
    }

    #[test]
    fn a_failing_wait_stops_the_group() {
        let mut child = Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        let mut o = SessionOptions::new(20, "");
        o.kill_grace = Duration::from_millis(200);
        let err = wait_with(&mut child, &o, &AtomicBool::new(false), |_| Err(io::Error::other("injected")), || None, || false).unwrap_err();
        assert_eq!(err.to_string(), "injected");
        let status = child.try_wait().unwrap().expect("the session was stopped and reaped");
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    /// On Linux the child gets SIGTERM when the thread that spawned it
    /// ends (the death of the driver, seen from the child).
    #[cfg(target_os = "linux")]
    #[test]
    fn the_child_is_terminated_when_its_spawning_thread_dies() {
        let mut child = std::thread::spawn(|| {
            let mut cmd = Command::new("sleep");
            cmd.arg("30").process_group(0);
            terminate_with_parent(&mut cmd);
            cmd.spawn().unwrap()
        })
        .join()
        .unwrap();
        let t0 = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if t0.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                panic!("the child outlived its spawning thread");
            }
            sleep(Duration::from_millis(20));
        };
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn output_past_a_limit_stops_the_group() {
        let tmp = crate::testutil::TempDir::new("session-limit");
        let dir = tmp.path();
        let mut o = SessionOptions::new(20, "");
        o.kill_grace = Duration::from_millis(200);
        o.stderr_limit = 1000;
        assert_eq!((SessionOptions::new(20, "").stream_limit, STDERR_LIMIT), (512 << 20, 64 << 20));
        let script = format!("yes e | head -c 4000 > {}/stderr.log; sleep 30", dir.display());
        let mut child = Command::new("sh").arg("-c").arg(script).process_group(0).spawn().unwrap();
        let t0 = Instant::now();
        let (ended, status) = wait(&mut child, &o, &AtomicBool::new(false), dir, || false).unwrap();
        assert_eq!(ended, Ended::OutputLimit);
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    }
}
