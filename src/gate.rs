//! The gate runner and the built-in `tests` adapter (contract section 6).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::cpus::{self, CpuSet};
use crate::digest;
use crate::event::{
    Artifact, CheckDetail, Evidence, GateEntry, GateReason, GateRef, GateResult, MAIN_REPO, ResultBy, ResultDetail, ResultFile, SelectedRun, SelectedVerdict,
    Snapshot, StepResult, Verdict, VerifyRecorded,
};
use crate::layout::{BuildPaths, gate_digest, gate_out, gate_report, write_synced};
use crate::runtime::login_owner;
use crate::work::BlockType;

/// The schema version of the gate contract, passed as `LANEFACTORY_GATE_SCHEMA`.
pub const GATE_SCHEMA: u32 = 1;
/// Grace between TERM and KILL when stopping a process group.
pub const KILL_GRACE: Duration = Duration::from_secs(5);
pub(crate) const POLL: Duration = Duration::from_millis(10);

/// Whether a variable of the driver's environment reaches a gate.
pub fn env_allowed(name: &str) -> bool {
    matches!(name, "PATH" | "HOME" | "USER" | "LOGNAME" | "SHELL" | "LANG" | "TZ" | "TMPDIR" | "TERM") || name.starts_with("LC_") || name.starts_with("XDG_")
}

/// The allowed part of an environment.
pub fn filter_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    vars.into_iter().filter(|(k, _)| k.to_str().is_some_and(env_allowed)).collect()
}

/// The `LANEFACTORY_*` variables a gate gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateEnv {
    pub build: String,
    pub block: String,
    pub commit: String,
    pub base: String,
    /// Path of the build's `goal.md`.
    pub goal: PathBuf,
    /// The environment file's variables (section 7); `PATH` here replaces the driver's.
    /// Names starting `LANEFACTORY_` and the login of a runtime are not passed.
    pub extra: BTreeMap<String, String>,
    /// The driver's environment (the injected one); only its allowed part
    /// ([`env_allowed`]) reaches a gate.
    pub driver: Vec<(OsString, OsString)>,
    /// The most CPUs of the command, no variable; `None`: those of the driver.
    pub max_cpus: Option<u32>,
}

/// A gate's whole environment: the allowed part of `driver`, then `env.extra` without any
/// `LANEFACTORY_*` name and any runtime's login ([`login_owner`]), then the six gate variables.
pub fn gate_environment(driver: impl IntoIterator<Item = (OsString, OsString)>, env: &GateEnv) -> BTreeMap<OsString, OsString> {
    let mut out: BTreeMap<OsString, OsString> = filter_env(driver).into_iter().collect();
    for (k, v) in env.extra.iter().filter(|(k, _)| !k.starts_with("LANEFACTORY_") && login_owner(k).is_none()) {
        out.insert(k.into(), v.into());
    }
    let own: [(&str, OsString); 6] = [
        ("LANEFACTORY_GATE_SCHEMA", GATE_SCHEMA.to_string().into()),
        ("LANEFACTORY_BUILD", env.build.clone().into()),
        ("LANEFACTORY_BLOCK", env.block.clone().into()),
        ("LANEFACTORY_COMMIT", env.commit.clone().into()),
        ("LANEFACTORY_BASE", env.base.clone().into()),
        ("LANEFACTORY_GOAL", env.goal.clone().into()),
    ];
    for (k, v) in own {
        out.insert(k.into(), v);
    }
    out
}

/// One gate entry run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRun {
    pub result: GateResult,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub reason: Option<GateReason>,
    pub duration_ms: u64,
    /// The new untracked files the entry left when they are the only change to the
    /// worktree (`fail`, `worktree-changed`); empty otherwise.
    pub untracked: Vec<String>,
}

fn git(cwd: &Path, args: &[&str]) -> io::Result<String> {
    let out = crate::util::git_command(cwd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("git {} failed in {}", args.join(" "), cwd.display())));
    }
    String::from_utf8(out.stdout).map_err(|_| io::Error::other("git output is not UTF-8"))
}

/// HEAD and `git status --porcelain` of a working directory.
pub fn worktree_state(cwd: &Path) -> io::Result<(String, String)> {
    let head = git(cwd, &["rev-parse", "HEAD"])?.trim().to_string();
    let status = git(cwd, &["status", "--porcelain", "--untracked-files=normal"])?;
    Ok((head, status))
}

/// The paths of the new untracked files when they are the only difference between two
/// [`worktree_state`]s: same HEAD, every status line of `before` still there and every new
/// line a `??` line. `None` for any other difference (or none).
pub fn untracked_only(before: &(String, String), after: &(String, String)) -> Option<Vec<String>> {
    if before.0 != after.0 {
        return None;
    }
    let old: Vec<&str> = before.1.lines().collect();
    let new: Vec<&str> = after.1.lines().filter(|l| !old.contains(l)).collect();
    let kept = old.iter().all(|l| after.1.lines().any(|a| a == *l));
    let paths: Option<Vec<String>> = new.iter().map(|l| l.strip_prefix("?? ").map(str::to_string)).collect();
    paths.filter(|p| kept && !p.is_empty())
}

fn signal_group(pgid: u32, sig: libc::c_int) {
    // SAFETY: killpg only sends a signal; a stale group gives ESRCH, which we ignore.
    unsafe {
        libc::killpg(pgid as libc::pid_t, sig);
    }
}

/// Whether `child` has exited, without reaping it: while the leader is an unreaped zombie
/// its pid stays reserved, so signalling its process group cannot reach a reused id.
pub(crate) fn exited(child: &std::process::Child) -> io::Result<bool> {
    // SAFETY: an all-zero siginfo_t is valid; waitid only writes into it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid on our own child; WNOWAIT leaves it to `Child::wait` to reap.
    let rc = unsafe { libc::waitid(libc::P_PID, child.id() as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    if rc == -1 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(e) };
    }
    // SAFETY: waitid filled the record (si_pid stays 0 when nothing has exited).
    Ok(unsafe { info.si_pid() } != 0)
}

/// Kills what is left of `child`'s process group once `child` has exited, then reaps it.
pub(crate) fn reap_group(child: &mut std::process::Child) -> io::Result<ExitStatus> {
    signal_group(child.id(), libc::SIGKILL);
    child.wait()
}

/// Stops a process group: TERM, up to `grace` for `child` to exit, then KILL. Returns the
/// child's status.
pub fn stop_group(child: &mut std::process::Child, grace: Duration) -> io::Result<ExitStatus> {
    signal_group(child.id(), libc::SIGTERM);
    let until = Instant::now() + grace;
    while Instant::now() < until && !exited(child)? {
        sleep(POLL);
    }
    reap_group(child)
}

/// The result of a run the caller can stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gated<T> {
    Done(T),
    /// The caller's stop flag was set: the process group was stopped (TERM, grace, KILL)
    /// and nothing is to be recorded for the run.
    Interrupted,
}

impl<T> Gated<T> {
    /// The finished run, `None` when interrupted.
    pub fn done(self) -> Option<T> {
        match self {
            Gated::Done(t) => Some(t),
            Gated::Interrupted => None,
        }
    }
}

/// How a command of a gate entry ended, before anything is made of it.
struct Ran {
    /// None: it could not be started.
    status: Option<ExitStatus>,
    timed_out: bool,
    /// Processes of its group were still there [`KILL_GRACE`] after they were killed; looked at
    /// for a selected entry only.
    lives: bool,
    duration_ms: u64,
    /// What it did to the worktree.
    changed: Option<WorktreeChange>,
}

enum WorktreeChange {
    /// New untracked files are the only change.
    Untracked(Vec<String>),
    Other,
}

/// Runs `argv` for a gate entry with the variables `vars`; see [`run_gate`]. With `settle` it
/// waits for the end of the whole process group before it looks at the worktree.
fn execute(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    out: &Path,
    (vars, max_cpus): (BTreeMap<OsString, OsString>, Option<u32>),
    settle: bool,
    stop: &AtomicBool,
) -> io::Result<Gated<Ran>> {
    // Before the clock of `timeout` starts: it takes a moment.
    let set = max_cpus.and_then(cpus::pick);
    let before = worktree_state(cwd)?;
    let mut out_file = File::create(out)?;
    let started = Instant::now();
    let mut child = match spawn(argv, cwd, vars, set.as_ref(), (&out_file, &out_file))? {
        Ok(c) => c,
        Err(e) => {
            writeln!(out_file, "lanefactory: could not spawn {:?}: {e}", argv.first())?;
            out_file.sync_data()?;
            let duration_ms = started.elapsed().as_millis() as u64;
            return Ok(Gated::Done(Ran { status: None, timed_out: false, lives: false, duration_ms, changed: None }));
        }
    };
    let Some((status, timed_out)) = wait_for(&mut child, started, timeout, stop)? else {
        out_file.sync_data()?;
        return Ok(Gated::Interrupted);
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    let lives = settle && !group_ends(child.id(), KILL_GRACE);
    drop(out_file);
    detach(out)?;
    let after = worktree_state(cwd)?;
    let changed = (before != after).then(|| untracked_only(&before, &after).map_or(WorktreeChange::Other, WorktreeChange::Untracked));
    Ok(Gated::Done(Ran { status: Some(status), timed_out, lives, duration_ms, changed }))
}

/// Runs one gate entry (the one runner; later also behind `test-changes`).
/// No shell; own process group; stdin closed; stdout and stderr merged into `out`; the
/// environment of [`gate_environment`]; stopped at `timeout`; on Linux sent SIGTERM when
/// the spawning thread dies (as a session leader). HEAD and status of `cwd`
/// are compared before and after: new untracked files alone are `fail`
/// `worktree-changed`, any other change `error` `worktree-changed`. An
/// error reading them is an `Err`. Whatever is left
/// of the process group when the command exits is killed. Setting `stop` stops the group
/// and gives [`Gated::Interrupted`].
pub fn run_gate(argv: &[String], cwd: &Path, timeout: Duration, out: &Path, env: &GateEnv, stop: &AtomicBool) -> io::Result<Gated<GateRun>> {
    if stop.load(Ordering::SeqCst) {
        return Ok(Gated::Interrupted);
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    let vars = gate_environment(env.driver.iter().cloned(), env);
    let Gated::Done(ran) = execute(argv, cwd, timeout, out, (vars, env.max_cpus), false, stop)? else { return Ok(Gated::Interrupted) };
    let (code, signal) = (ran.status.and_then(|s| s.code()), ran.status.and_then(|s| s.signal()));
    let mut untracked = vec![];
    let (result, reason) = if ran.status.is_none() {
        (GateResult::Error, Some(GateReason::Spawn))
    } else if ran.timed_out {
        (GateResult::Error, Some(GateReason::Timeout))
    } else if signal.is_some() {
        (GateResult::Error, Some(GateReason::Signal))
    } else if let Some(change) = ran.changed {
        changed_worktree(change, &mut untracked)
    } else if code == Some(0) {
        (GateResult::Pass, None)
    } else {
        (GateResult::Fail, Some(GateReason::Exit))
    };
    Ok(Gated::Done(GateRun { result, exit: code, signal, reason, duration_ms: ran.duration_ms, untracked }))
}

/// The result of an entry that changed the worktree; the new files go to `untracked` when they are
/// all it did.
fn changed_worktree(change: WorktreeChange, untracked: &mut Vec<String>) -> (GateResult, Option<GateReason>) {
    let result = match change {
        WorktreeChange::Untracked(paths) => {
            *untracked = paths;
            GateResult::Fail
        }
        WorktreeChange::Other => GateResult::Error,
    };
    (result, Some(GateReason::WorktreeChanged))
}

/// Whether process group `pgid`, whose leader is reaped and whose members got SIGKILL, has no
/// member any more within `grace`. A member that only waits to be reaped has ended.
fn group_ends(pgid: u32, grace: Duration) -> bool {
    let until = Instant::now() + grace;
    loop {
        // SAFETY: signal 0 only asks whether the group exists.
        let gone = unsafe { libc::killpg(pgid as libc::pid_t, 0) } == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone || !has_live_member(pgid) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep(POLL);
    }
}

/// Whether `/proc` shows a member of process group `pgid` that is no zombie; yes when it cannot
/// be read.
fn has_live_member(pgid: u32) -> bool {
    let Ok(procs) = fs::read_dir("/proc") else { return true };
    let mut seen = false;
    for p in procs.flatten().filter(|p| p.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))) {
        let Ok(stat) = fs::read(p.path().join("stat")) else { continue };
        seen = true;
        // `pid (name) state ppid pgrp ...`; the name may hold anything.
        let stat = String::from_utf8_lossy(&stat);
        let mut fields = stat.rsplit_once(')').map_or("", |(_, rest)| rest).split_whitespace();
        let (state, group) = (fields.next(), fields.nth(1));
        if group == Some(pgid.to_string().as_str()) && !matches!(state, Some("Z" | "X")) {
            return true;
        }
    }
    !seen
}

/// The variable that names the file a selected entry's command writes its report to.
pub const GATE_OUT: &str = "LANEFACTORY_GATE_OUT";
/// The most bytes of a report.
pub const REPORT_MAX: usize = 256 * 1024;
/// The most characters of a report's summary, and of a problem, in the log.
const ONE_LINE_MAX: usize = 300;

/// The report of a selected entry (`docs/selecting-gate.md`, section 1).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    #[serde(rename = "gate_schema")]
    _schema: u32,
    verdict: SelectedVerdict,
    #[serde(deserialize_with = "crate::event::nullable")]
    tests: Option<u64>,
    summary: String,
    findings: Vec<ReportFinding>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportFinding {
    text: String,
    #[serde(rename = "where", deserialize_with = "crate::event::nullable")]
    place: Option<String>,
}

/// `s` on one line without control characters, at most [`ONE_LINE_MAX`] characters.
fn one_line(s: &str) -> String {
    let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= ONE_LINE_MAX {
        return line;
    }
    line.chars().take(ONE_LINE_MAX - 1).chain(['…']).collect()
}

/// The report in `bytes` of a command that exited with `exit`, its summary on one line; the error
/// says which rule it breaks.
fn judge_report(bytes: &[u8], exit: Option<i32>) -> Result<Report, String> {
    let invalid = |e: serde_json::Error| format!("the report is not valid: {e}");
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(invalid)?;
    let listed = |v: &serde_json::Value| v.as_array().is_none_or(|l| l.iter().all(serde_json::Value::is_object));
    if !value.is_object() || !value.get("findings").is_none_or(listed) {
        return Err("the report is not valid: the report and each finding must be an object".into());
    }
    if let Some(v) = value.get("gate_schema").filter(|v| **v != serde_json::json!(GATE_SCHEMA)) {
        return Err(format!("the report has gate_schema {v}, not {GATE_SCHEMA}"));
    }
    // The derived enum would also take an object with the word as its key.
    if let Some(v) = value.get("verdict").filter(|v| !v.is_string()) {
        return Err(format!("the report is not valid: the verdict must be a text, not {v}"));
    }
    // From the bytes again: a key given twice is lost in the value.
    let mut report: Report = serde_json::from_slice(bytes).map_err(invalid)?;
    report.summary = one_line(&report.summary);
    let verdict = report.verdict;
    let fits = if verdict == SelectedVerdict::Fail { 1 } else { 0 };
    if exit != Some(fits) {
        return Err(format!("the verdict {verdict} does not fit exit code {}", exit.map_or("none".into(), |c| c.to_string())));
    }
    if verdict != SelectedVerdict::Fail && !report.findings.is_empty() {
        return Err(format!("the report has findings with the verdict {verdict}"));
    }
    if verdict == SelectedVerdict::Pass && report.tests == Some(0) {
        return Err("the report says pass with 0 tests".into());
    }
    if report.summary.is_empty() {
        return Err("the report has an empty summary".into());
    }
    Ok(report)
}

/// Removes whatever is at `path`.
fn remove_any(path: &Path) -> io::Result<()> {
    let removed = match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    removed.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// The bytes of the report at `path`, read once and put back as a synced copy, so that what is
/// kept and hashed is what was read. The inner error says why there is none to use; what is not a
/// report file is removed.
fn take_report(path: &Path) -> io::Result<Result<Vec<u8>, String>> {
    match fs::symlink_metadata(path) {
        Err(_) => return Ok(Err("no report".into())),
        Ok(m) if !m.is_file() => {
            remove_any(path)?;
            return Ok(Err("the report is not a regular file".into()));
        }
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    let why = match File::open(path).and_then(|f| f.take(REPORT_MAX as u64 + 1).read_to_end(&mut bytes)) {
        Err(e) => Some(format!("the report cannot be read: {e}")),
        Ok(n) if n > REPORT_MAX => Some("the report is over 256 KiB".to_string()),
        Ok(_) => None,
    };
    if let Some(why) = why {
        remove_any(path)?;
        return Ok(Err(why));
    }
    let (copy, mut file) = new_beside(path)?;
    let done = file.write_all(&bytes).and_then(|()| file.sync_data()).and_then(|()| fs::rename(&copy, path));
    if done.is_err() {
        let _ = fs::remove_file(&copy);
    }
    done.map(|()| Ok(bytes))
}

/// One selected entry run: as a gate entry, what it reported, and the findings of a `fail`.
struct SelectedDone {
    /// Its process group has ended, so the file at the report path, if any, is what was judged.
    settled: bool,
    run: GateRun,
    selected: SelectedRun,
    findings: Vec<(String, Option<String>)>,
}

/// Runs a selected entry as [`run_gate`] runs a full one, with [`GATE_OUT`] naming `report`, where
/// no file is when the command starts. What it did to the worktree counts before everything else;
/// then its report, read once its whole process group has ended. A command that is broken in any
/// way is an `error`.
fn run_selected(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    (out, report): (&Path, &Path),
    env: &GateEnv,
    stop: &AtomicBool,
) -> io::Result<Gated<SelectedDone>> {
    if stop.load(Ordering::SeqCst) {
        return Ok(Gated::Interrupted);
    }
    for dir in [out.parent(), report.parent()].into_iter().flatten() {
        fs::create_dir_all(dir)?;
    }
    remove_any(report)?;
    let mut vars = gate_environment(env.driver.iter().cloned(), env);
    vars.insert(GATE_OUT.into(), report.into());
    let Gated::Done(ran) = execute(argv, cwd, timeout, out, (vars, env.max_cpus), true, stop)? else { return Ok(Gated::Interrupted) };
    if !out.exists() {
        // The command removed it; the digest and the hash need one.
        out.parent().map_or(Ok(()), fs::create_dir_all)?;
        File::create(out)?;
    }
    judge_selected(ran, report).map(Gated::Done)
}

/// What the ended command `ran` of a selected entry comes to, with its report at `report`. While a
/// process of its group lives the report is removed unread.
fn judge_selected(ran: Ran, report: &Path) -> io::Result<SelectedDone> {
    let taken = if ran.lives {
        // A live process may stand in the way of the removal; nothing reads the path after this.
        let _ = remove_any(report);
        Err("its processes did not end".to_string())
    } else {
        take_report(report)?
    };
    let (code, signal) = (ran.status.and_then(|s| s.code()), ran.status.and_then(|s| s.signal()));
    let (mut untracked, mut selected, mut findings) = (vec![], SelectedRun::default(), vec![]);
    let (result, reason) = if ran.status.is_none() {
        (GateResult::Error, Some(GateReason::Spawn))
    } else if let Some(change) = ran.changed {
        changed_worktree(change, &mut untracked)
    } else if ran.timed_out {
        (GateResult::Error, Some(GateReason::Timeout))
    } else if signal.is_some() {
        (GateResult::Error, Some(GateReason::Signal))
    } else {
        match taken.and_then(|bytes| judge_report(&bytes, code)) {
            Err(why) => {
                selected.problem = Some(one_line(&why));
                (GateResult::Error, Some(GateReason::Report))
            }
            Ok(r) => {
                selected = SelectedRun { verdict: Some(r.verdict), tests: r.tests, summary: Some(r.summary), problem: None };
                findings = r.findings.into_iter().map(|f| (f.text, f.place)).collect();
                match r.verdict {
                    SelectedVerdict::Pass => (GateResult::Pass, None),
                    SelectedVerdict::Fail => (GateResult::Fail, Some(GateReason::Exit)),
                    SelectedVerdict::Partial | SelectedVerdict::Unavailable => (GateResult::NoAnswer, None),
                }
            }
        }
    };
    let run = GateRun { result, exit: code, signal, reason, duration_ms: ran.duration_ms, untracked };
    Ok(SelectedDone { settled: !ran.lives, run, selected, findings })
}

/// Starts `argv` in `cwd` with exactly the environment `vars`: no shell, its own process group,
/// stdin closed; on Linux bound to the CPUs `set` and sent SIGTERM when the spawning thread dies.
/// The inner error: it could not be started.
fn spawn(argv: &[String], cwd: &Path, vars: BTreeMap<OsString, OsString>, set: Option<&CpuSet>, (out, err): (&File, &File)) -> io::Result<io::Result<Child>> {
    let Some((program, args)) = argv.split_first() else {
        return Ok(Err(io::Error::new(io::ErrorKind::InvalidInput, "empty argument list")));
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(vars)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone()?))
        .stderr(Stdio::from(err.try_clone()?))
        .process_group(0);
    crate::session::terminate_with_parent(&mut cmd);
    let Some(set) = set else { return Ok(cmd.spawn()) };
    cpus::limit(&mut cmd, set);
    Ok(cmd.spawn().inspect(|child| cpus::warn_unless_set(child.id(), set)))
}

/// Waits for `child` to exit and ends what is left of its group: its status, and whether it was
/// stopped at `timeout`. None: `stop` was set, and the group is stopped.
fn wait_for(child: &mut Child, started: Instant, timeout: Duration, stop: &AtomicBool) -> io::Result<Option<(ExitStatus, bool)>> {
    // No deadline when `timeout` is too large to add.
    let deadline = started.checked_add(timeout);
    loop {
        if exited(child)? {
            return Ok(Some((reap_group(child)?, false)));
        }
        if stop.load(Ordering::SeqCst) {
            stop_group(child, KILL_GRACE)?;
            return Ok(None);
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Ok(Some((stop_group(child, KILL_GRACE)?, true)));
        }
        sleep(POLL);
    }
}

/// How a command of a lane script ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandRun {
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    /// It was stopped at its time limit.
    pub timed_out: bool,
}

/// Runs a command of a lane script as [`run_gate`] runs a test, but with stdout and stderr in
/// files of their own, which start empty, and with `more` variables beside those of a test. `began`
/// gets the pid of the command, which is also its process group; its error ends the command. What it
/// did to the worktree is for the caller to see. The inner error: it could not be started.
pub fn run_command(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    (out, err): (&Path, &Path),
    (env, more): (&GateEnv, &[(&str, &str)]),
    began: &dyn Fn(u32) -> io::Result<()>,
    stop: &AtomicBool,
) -> io::Result<Gated<io::Result<CommandRun>>> {
    if stop.load(Ordering::SeqCst) {
        return Ok(Gated::Interrupted);
    }
    let mut vars = gate_environment(env.driver.iter().cloned(), env);
    vars.extend(more.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))));
    let set = env.max_cpus.and_then(cpus::pick);
    let (out_file, err_file) = (File::create(out)?, File::create(err)?);
    let started = Instant::now();
    let mut child = match spawn(argv, cwd, vars, set.as_ref(), (&out_file, &err_file))? {
        Ok(c) => c,
        Err(e) => return Ok(Gated::Done(Err(e))),
    };
    if let Err(e) = began(child.id()) {
        stop_group(&mut child, KILL_GRACE)?;
        return Err(e);
    }
    let Some((status, timed_out)) = wait_for(&mut child, started, timeout, stop)? else { return Ok(Gated::Interrupted) };
    drop((out_file, err_file));
    detach(out)?;
    detach(err)?;
    Ok(Gated::Done(Ok(CommandRun { exit: status.code(), signal: status.signal(), timed_out })))
}

/// Puts a synced copy in place of the output file: a process that left the group and still
/// holds the old one can no longer change what is hashed and kept. The copy is a file made
/// new beside it, so no other file there is touched.
fn detach(out: &Path) -> io::Result<()> {
    if !out.exists() {
        return Ok(()); // the command removed it
    }
    let (copy, mut file) = new_beside(out)?;
    let done = File::open(out).and_then(|mut from| io::copy(&mut from, &mut file)).and_then(|_| file.sync_data()).and_then(|()| fs::rename(&copy, out));
    if done.is_err() {
        let _ = fs::remove_file(&copy);
    }
    done
}

/// Creates a file beside `out` under a name no file there has.
fn new_beside(out: &Path) -> io::Result<(PathBuf, File)> {
    for n in 0u32.. {
        let mut name = out.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}-{n}.copy", std::process::id()));
        let path = out.with_file_name(name);
        match File::options().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            r => return r.map(|f| (path, f)),
        }
    }
    Err(io::Error::other("no free name for a copy"))
}

/// How a `[[tests]]` entry's output is read for the gate-failure digest (M2 contract
/// section 7, [`digest`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TestKind {
    #[default]
    Generic,
    Cargo,
}

impl TestKind {
    /// The profile word.
    pub fn as_str(self) -> &'static str {
        match self {
            TestKind::Generic => "generic",
            TestKind::Cargo => "cargo",
        }
    }

    /// The kind a profile word names.
    pub fn from_word(word: &str) -> Option<TestKind> {
        [TestKind::Generic, TestKind::Cargo].into_iter().find(|k| k.as_str() == word)
    }
}

/// One `[[tests]]` entry of the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestEntry {
    pub argv: Vec<String>,
    pub timeout_s: u64,
    pub kind: TestKind,
    /// `selected`: its command prints a report and never makes a pass.
    pub evidence: Evidence,
}

/// The `tests` adapter's run of a check step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestsRun {
    pub verdict: Verdict,
    pub gates: Vec<GateEntry>,
    /// The entry that decided; `None` on `ok` (and on a failed precondition).
    pub decided_by: Option<GateRef>,
    /// Why the step failed (only with `failed`).
    pub reason: Option<String>,
    /// The report paths of the selected entries whose process group has ended, there or not.
    pub reports: Vec<String>,
}

impl TestsRun {
    /// The output, digest and report files of the run that exist under the build folder.
    pub fn files(&self, build: &BuildPaths) -> io::Result<Vec<ResultFile>> {
        let mut files = vec![];
        let of_entries = self.gates.iter().flat_map(|g| [Some(&g.out), g.digest.as_ref()]).flatten();
        for path in of_entries.chain(&self.reports) {
            match crate::sha256::file_hex(&build.resolve(path)) {
                Ok(sha256) => files.push(ResultFile { path: path.clone(), sha256 }),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(files)
    }

    /// The check step's `verify.recorded` and `step.result` for `commit`, with its `files`.
    pub fn events(&self, block: &str, attempt: u32, commit: &str, files: Vec<ResultFile>) -> (VerifyRecorded, StepResult) {
        let snapshot = Snapshot::of_only_repo(commit);
        (
            VerifyRecorded {
                block: block.to_string(),
                attempt,
                snapshot: snapshot.clone(),
                contract: None,
                evidence: Evidence::Full,
                verdict: self.verdict,
                gates: self.gates.clone(),
            },
            StepResult {
                block: block.to_string(),
                kind: BlockType::Check,
                attempt,
                verdict: self.verdict,
                by: ResultBy::Driver,
                reason: self.reason.clone(),
                artifacts: vec![Artifact::at_snapshot("gate-record", &snapshot)],
                files,
                detail: ResultDetail::Check(CheckDetail { evidence: None, gate: self.decided_by.clone() }),
            },
        )
    }
}

/// Runs the profile's `[[tests]]` in order in `worktree`, stopping at the first full entry that does
/// not pass. An empty list, or a worktree that is not clean with HEAD = `head`, is
/// `failed` with no entry run. Output files go to `<step_dir>/gates/<i>-tests.out` under
/// the build folder; an entry that does not pass also gets its digest,
/// `<step_dir>/gates/<i>-tests.digest.md` (M2 contract section 7), named by the entry's
/// `digest`. A selected entry (`docs/selecting-gate.md`) stops the run only when it reported `fail`
/// or changed the worktree, and is skipped, its index unused, with `leave_out_selected`. Setting
/// `stop` stops the running entry and gives [`Gated::Interrupted`].
#[allow(clippy::too_many_arguments)]
pub fn run_tests(
    entries: &[TestEntry],
    worktree: &Path,
    head: &str,
    build: &BuildPaths,
    step_dir: &str,
    env: &GateEnv,
    leave_out_selected: bool,
    stop: &AtomicBool,
) -> io::Result<Gated<TestsRun>> {
    run_tests_checked(entries, worktree, head, build, step_dir, env, leave_out_selected, stop, &|| Ok(()))
}

/// [`run_tests`] that asks `unchanged` after each entry that lets the run go on, before the next
/// one starts; its error ends the run as `failed` with that reason and no deciding entry.
#[allow(clippy::too_many_arguments)]
pub fn run_tests_checked(
    entries: &[TestEntry],
    worktree: &Path,
    head: &str,
    build: &BuildPaths,
    step_dir: &str,
    env: &GateEnv,
    leave_out_selected: bool,
    stop: &AtomicBool,
    unchanged: &dyn Fn() -> Result<(), String>,
) -> io::Result<Gated<TestsRun>> {
    if entries.is_empty() {
        return Ok(Gated::Done(TestsRun {
            verdict: Verdict::Failed,
            gates: vec![],
            decided_by: None,
            reason: Some("the profile's [[tests]] list is empty".to_string()),
            reports: vec![],
        }));
    }
    let (now_head, status) = worktree_state(worktree)?;
    let precondition = if now_head != head {
        Some(format!("worktree HEAD is {now_head}, not the build head {head}"))
    } else if !status.is_empty() {
        Some("worktree is not clean".to_string())
    } else {
        None
    };
    if let Some(reason) = precondition {
        return Ok(Gated::Done(TestsRun { verdict: Verdict::Failed, gates: vec![], decided_by: None, reason: Some(reason), reports: vec![] }));
    }
    let (mut gates, mut reports) = (Vec::new(), Vec::new());
    for (i, entry) in entries.iter().enumerate() {
        let is_selected = entry.evidence == Evidence::Selected;
        if is_selected && leave_out_selected {
            continue;
        }
        let index = i as u32;
        let out = gate_out(step_dir, index, "tests");
        let (out_path, timeout) = (build.resolve(&out), Duration::from_secs(entry.timeout_s));
        let done = if is_selected {
            let report = gate_report(step_dir, index, "tests");
            let done = run_selected(&entry.argv, worktree, timeout, (&out_path, &build.resolve(&report)), env, stop)?;
            done.done().map(|d| {
                if d.settled {
                    reports.push(report);
                }
                (d.run, Some(d.selected), d.findings)
            })
        } else {
            run_gate(&entry.argv, worktree, timeout, &out_path, env, stop)?.done().map(|run| (run, None, vec![]))
        };
        let Some((run, selected, findings)) = done else { return Ok(Gated::Interrupted) };
        let digest = if matches!(run.result, GateResult::Pass | GateResult::NoAnswer) {
            None
        } else {
            let rel = gate_digest(step_dir, index, "tests");
            let ended = digest::Ended { result: run.result, exit: run.exit, signal: run.signal, reason: run.reason };
            match selected.as_ref().and_then(|s| s.summary.as_ref().map(|text| (text, s.tests))) {
                Some((summary, tests)) => {
                    write_synced(&build.resolve(&rel), digest::render_report(ended, summary, tests, &findings).as_bytes())?;
                }
                None => digest::write(&out_path, &build.resolve(&rel), entry.kind, ended, &run.untracked)?,
            }
            Some(rel)
        };
        gates.push(GateEntry {
            gate: "tests".into(),
            index,
            repo: MAIN_REPO.to_string(),
            argv: entry.argv.clone(),
            result: run.result,
            exit: run.exit,
            signal: run.signal,
            reason: run.reason,
            duration_ms: run.duration_ms,
            out,
            evidence: entry.evidence,
            digest,
            selected,
        });
        let this = Some(GateRef { gate: "tests".into(), index });
        let goes_on = || unchanged().err().map(|why| (Verdict::Failed, Some(why), None));
        let ended = match run.result {
            GateResult::Pass | GateResult::NoAnswer => goes_on(),
            GateResult::Error if is_selected && run.reason != Some(GateReason::WorktreeChanged) => goes_on(),
            GateResult::Fail => Some((Verdict::Rejected, None, this)),
            GateResult::Error => {
                let why = run.reason.map_or("error", |r| r.as_str());
                Some((Verdict::Failed, Some(format!("gate tests entry {index}: {why}")), this))
            }
        };
        let Some((verdict, reason, decided_by)) = ended else { continue };
        return Ok(Gated::Done(TestsRun { verdict, gates, decided_by, reason, reports }));
    }
    Ok(Gated::Done(TestsRun { verdict: Verdict::Ok, gates, decided_by: None, reason: None, reports }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list() {
        for ok in ["PATH", "HOME", "LC_ALL", "LC_CTYPE", "XDG_STATE_HOME", "TZ", "TERM", "TMPDIR"] {
            assert!(env_allowed(ok), "{ok}");
        }
        for no in ["CARGO_HOME", "LANEFACTORY_HOME", "SSH_AUTH_SOCK", "ANTHROPIC_API_KEY", "PATHX", "LD_PRELOAD"] {
            assert!(!env_allowed(no), "{no}");
        }
        let kept = filter_env([(OsString::from("PATH"), OsString::from("/bin")), (OsString::from("SECRET"), OsString::from("x"))]);
        assert_eq!(kept, vec![(OsString::from("PATH"), OsString::from("/bin"))]);
    }

    #[test]
    fn detaching_the_output_leaves_its_siblings_alone() {
        let dir = crate::testutil::TempDir::new("detach");
        let out = dir.path().join("0-tests.out");
        let siblings = ["0-tests.copy".to_string(), ".copy".into(), format!("0-tests.out.{}-0.copy", std::process::id())];
        for s in &siblings {
            fs::write(dir.path().join(s), "theirs").unwrap();
        }
        fs::write(&out, "ran").unwrap();
        let mut held = File::options().append(true).open(&out).unwrap();
        detach(&out).unwrap();
        held.write_all(b" and wrote more").unwrap();
        assert_eq!(fs::read_to_string(&out).unwrap(), "ran");
        for s in &siblings {
            assert_eq!(fs::read_to_string(dir.path().join(s)).unwrap(), "theirs", "{s}");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4, "the copy took the place of the output");
        fs::remove_file(&out).unwrap();
        detach(&out).unwrap();
    }

    const PASS: &str = r#"{"gate_schema": 1, "verdict": "pass", "tests": 2, "summary": "2 passed", "findings": []}"#;

    #[test]
    fn a_report_that_breaks_a_rule_is_refused_with_the_rule() {
        let ok = |text: &str, exit| judge_report(text.as_bytes(), Some(exit)).map(|r| (r.verdict, r.tests, r.summary));
        assert_eq!(ok(PASS, 0), Ok((SelectedVerdict::Pass, Some(2), "2 passed".into())));
        assert_eq!(ok(&PASS.replace("2 passed", " a\\n\\u001b b "), 0).unwrap().2, "a b", "one line, no control characters");
        assert_eq!(ok(&PASS.replace("\"tests\": 2", "\"tests\": null"), 0).unwrap().1, None);
        assert_eq!(ok(&PASS.replace("2 passed", &"x".repeat(500)), 0).unwrap().2.chars().count(), ONE_LINE_MAX);
        let fail = PASS.replace("pass\"", "fail\"");
        assert_eq!(ok(&fail, 1).unwrap().0, SelectedVerdict::Fail, "a failed build may have no finding");
        let found = fail.replace("[]", r#"[{"text": "t", "where": null}]"#);
        assert_eq!(judge_report(found.as_bytes(), Some(1)).unwrap().findings[0].text, "t");
        for word in ["partial", "unavailable"] {
            assert_eq!(ok(&PASS.replace("pass\"", &format!("{word}\"")).replace("2,", "0,"), 0).unwrap().0.as_str(), word);
        }
        for (text, exit, says) in [
            (String::new(), 0, "not valid"),
            (format!("{PASS} more"), 0, "not valid"),
            ("[1, \"pass\", 2, \"s\", []]".into(), 0, "must be an object"),
            (found.replace(r#"{"text": "t", "where": null}"#, r#"["t", null]"#), 1, "must be an object"),
            (found.replace(r#", "where": null"#, ""), 1, "where"),
            (PASS.replace("\"tests\": 2, ", ""), 0, "tests"),
            (PASS.replace("\"tests\": 2", "\"tests\": -1"), 0, "not valid"),
            (PASS.replace("\"tests\": 2", "\"tests\": 2, \"tests\": 3"), 0, "duplicate"),
            (PASS.replace("}", ", \"more\": 1}"), 0, "more"),
            (PASS.replace("pass\"", "maybe\""), 0, "maybe"),
            (fail.replace("\"fail\"", r#"{"fail": null}"#), 1, "the verdict must be a text"),
            (PASS.replace("\"pass\"", "null"), 0, "the verdict must be a text"),
            (PASS.replace("\"gate_schema\": 1", "\"gate_schema\": 2"), 0, "gate_schema 2, not 1"),
            (PASS.into(), 1, "the verdict pass does not fit exit code 1"),
            (fail.clone(), 0, "the verdict fail does not fit exit code 0"),
            (PASS.into(), 3, "does not fit exit code 3"),
            (found.replace("fail\"", "partial\""), 0, "findings with the verdict partial"),
            (PASS.replace("\"tests\": 2", "\"tests\": 0"), 0, "pass with 0 tests"),
            (PASS.replace("2 passed", " \\n "), 0, "empty summary"),
        ] {
            let why = ok(&text, exit).unwrap_err();
            assert!(why.contains(says), "{text}: {why}");
        }
    }

    /// A repository with one commit and a build folder beside it.
    fn place(tag: &str) -> (crate::testutil::TempDir, PathBuf, String, BuildPaths) {
        let tmp = crate::testutil::TempDir::new(tag);
        let work = tmp.path().join("work");
        fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(work.join("a"), "a\n").unwrap();
        git(&work, &["add", "a"]).unwrap();
        git(&work, &["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"]).unwrap();
        let head = worktree_state(&work).unwrap().0;
        let build = BuildPaths { dir: tmp.path().join("build") };
        (tmp, work, head, build)
    }

    fn entry(script: &str, evidence: Evidence) -> TestEntry {
        TestEntry { argv: ["sh", "-c", script].map(String::from).to_vec(), timeout_s: 20, kind: TestKind::Generic, evidence }
    }

    fn run(tests: &[TestEntry], (work, head, build): (&Path, &str, &BuildPaths), leave_out: bool) -> TestsRun {
        let env = GateEnv {
            build: "b".into(),
            block: "verify".into(),
            commit: head.into(),
            base: head.into(),
            goal: "/g".into(),
            extra: BTreeMap::new(),
            driver: std::env::vars_os().collect(),
            max_cpus: None,
        };
        run_tests(tests, work, head, build, "steps/03-verify-a1", &env, leave_out, &AtomicBool::new(false)).unwrap().done().unwrap()
    }

    #[test]
    fn what_an_earlier_try_left_at_the_report_path_is_not_the_answer() {
        let (_tmp, work, head, build) = place("stale-report");
        let at = (work.as_path(), head.as_str(), &build);
        let report = build.resolve(&gate_report("steps/03-verify-a1", 0, "tests"));
        let tests = [entry("[ ! -e \"$LANEFACTORY_GATE_OUT\" ] || echo stale; exit 1", Evidence::Selected), entry("true", Evidence::Full)];
        fs::create_dir_all(report.parent().unwrap()).unwrap();
        for folder in [false, true] {
            if folder {
                fs::create_dir_all(report.join("sub")).unwrap();
            } else {
                fs::write(&report, PASS.replace("pass\"", "fail\"")).unwrap();
            }
            let run = run(&tests, at, false);
            assert_eq!((run.verdict, run.gates.len()), (Verdict::Ok, 2));
            let g = &run.gates[0];
            assert_eq!((g.result, g.reason), (GateResult::Error, Some(GateReason::Report)));
            assert_eq!(g.selected.as_ref().unwrap().problem.as_deref(), Some("no report"));
            assert_eq!(fs::read_to_string(build.resolve(&g.out)).unwrap(), "", "no file was there when it started");
            assert_eq!(run.files(&build).unwrap().len(), 3, "both outputs and the digest");
        }
    }

    #[test]
    fn the_report_is_read_when_the_whole_group_has_ended() {
        let (tmp, work, head, build) = place("report-group");
        let pid = tmp.path().join("pid");
        // The child would replace the report for as long as it lives.
        let script = format!("(trap '' TERM HUP; while :; do echo x > \"$LANEFACTORY_GATE_OUT\"; done) & echo $! > '{}'; sleep 0.2; exit 0", pid.display());
        let run = run(&[entry(&script, Evidence::Selected), entry("true", Evidence::Full)], (&work, &head, &build), false);
        assert_eq!(run.gates[0].reason, Some(GateReason::Report));
        let stat = fs::read_to_string(format!("/proc/{}/stat", fs::read_to_string(&pid).unwrap().trim())).unwrap_or_default();
        assert!(stat.is_empty() || stat.contains(") Z "), "{stat}");
        // A live group is seen as one, until it ends.
        let mut child = Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        assert!(!group_ends(child.id(), Duration::from_millis(30)));
        child.kill().unwrap();
        assert!(group_ends(child.id(), KILL_GRACE), "a member that is not reaped has ended");
        child.wait().unwrap();
    }

    /// A process that survives SIGKILL cannot be made here, so the run is given.
    #[test]
    fn the_report_of_a_group_that_lives_is_removed_unread() {
        let tmp = crate::testutil::TempDir::new("report-lives");
        let report = tmp.path().join("0-tests.report.json");
        let ran = |lives, changed| {
            fs::write(&report, PASS.replace("pass\"", "fail\"")).unwrap();
            Ran { status: Some(ExitStatus::from_raw(1 << 8)), timed_out: false, lives, duration_ms: 1, changed }
        };
        let of = |d: &SelectedDone| (d.run.result, d.run.reason, d.settled);
        let d = judge_selected(ran(true, None), &report).unwrap();
        assert_eq!(of(&d), (GateResult::Error, Some(GateReason::Report), false));
        assert_eq!((d.selected.problem.as_deref(), d.selected.verdict), (Some("its processes did not end"), None));
        assert!(!report.exists());
        let d = judge_selected(ran(true, Some(WorktreeChange::Other)), &report).unwrap();
        assert_eq!(of(&d), (GateResult::Error, Some(GateReason::WorktreeChanged), false), "the worktree counts first");
        assert!(!report.exists());
        let d = judge_selected(ran(false, None), &report).unwrap();
        assert_eq!(of(&d), (GateResult::Fail, Some(GateReason::Exit), true));
        assert!(report.exists());
    }

    #[test]
    fn a_report_that_is_no_file_is_removed_and_a_kept_one_is_hashed() {
        let (_tmp, work, head, build) = place("report-kept");
        let at = (work.as_path(), head.as_str(), &build);
        let full = || entry("[ -z \"$LANEFACTORY_GATE_OUT\" ]", Evidence::Full);
        let r = run(&[entry("ln -s /etc/hostname \"$LANEFACTORY_GATE_OUT\"", Evidence::Selected), full()], at, false);
        assert_eq!(r.gates[0].selected.as_ref().unwrap().problem.as_deref(), Some("the report is not a regular file"));
        assert_eq!((r.verdict, r.files(&build).unwrap().len()), (Verdict::Ok, 3));
        let r = run(
            &[
                entry(&format!("printf '%s' '{PASS}' > \"$LANEFACTORY_GATE_OUT\"; rm \"${{LANEFACTORY_GATE_OUT%.report.json}}.out\""), Evidence::Selected),
                full(),
            ],
            at,
            false,
        );
        assert_eq!((r.gates[0].result, r.gates[0].digest.as_ref()), (GateResult::Pass, None));
        let files = r.files(&build).unwrap();
        let kept = files.iter().find(|f| f.path.ends_with("0-tests.report.json")).unwrap();
        assert_eq!(kept.sha256, crate::sha256::hex(PASS.as_bytes()));
        // Left out, the entry leaves no trace and the others keep their index.
        let r = run(&[entry("exit 1", Evidence::Selected), full()], at, true);
        assert_eq!((r.verdict, r.gates.len(), r.gates[0].index, r.reports.len()), (Verdict::Ok, 1, 1, 0));
    }

    #[test]
    fn gate_environment_takes_the_environment_file_but_not_its_lanefactory_names() {
        let env = GateEnv {
            build: "b".into(),
            block: "verify".into(),
            commit: "c".into(),
            base: "base".into(),
            goal: "/s/builds/b/goal.md".into(),
            extra: BTreeMap::from([
                ("PATH".into(), "/file/bin".into()),
                ("CARGO_HOME".into(), "/file/cargo".into()),
                ("LANEFACTORY_HOME".into(), "/elsewhere".into()),
                ("LANEFACTORY_BUILD".into(), "forged".into()),
            ]),
            driver: vec![],
            max_cpus: None,
        };
        let driver = [
            (OsString::from("PATH"), OsString::from("/driver/bin")),
            (OsString::from("HOME"), OsString::from("/h")),
            (OsString::from("LANEFACTORY_HOME"), OsString::from("/state")),
            (OsString::from("SECRET"), OsString::from("x")),
        ];
        let got = gate_environment(driver, &env);
        let get = |k: &str| got.get(&OsString::from(k)).map(|v| v.to_str().unwrap());
        assert_eq!(get("PATH"), Some("/file/bin"), "the file's PATH replaces the driver's");
        assert_eq!(get("CARGO_HOME"), Some("/file/cargo"));
        assert_eq!(get("HOME"), Some("/h"));
        assert_eq!(get("LANEFACTORY_HOME"), None, "neither from the driver nor from the file");
        assert_eq!(get("SECRET"), None);
        assert_eq!(get("LANEFACTORY_BUILD"), Some("b"));
        assert_eq!(get("LANEFACTORY_GATE_SCHEMA"), Some("1"));
        let names: Vec<_> = got.keys().filter_map(|k| k.to_str()).filter(|k| k.starts_with("LANEFACTORY_")).collect();
        assert_eq!(names.len(), 6, "{names:?}");
    }

    #[test]
    fn gate_environment_has_no_login_of_a_runtime() {
        let logins = crate::runtime::RuntimeId::ClaudeCode.login_vars();
        let mut extra: BTreeMap<String, String> = logins.iter().map(|k| (k.to_string(), "x".to_string())).collect();
        extra.insert("CARGO_HOME".into(), "/file/cargo".into());
        let (build, block, commit, base) = ("b".into(), "verify".into(), "c".into(), "base".into());
        let env = GateEnv { build, block, commit, base, goal: "/goal.md".into(), extra, driver: vec![], max_cpus: None };
        let got = gate_environment([], &env);
        let names: Vec<_> = got.keys().filter_map(|k| k.to_str()).filter(|k| !k.starts_with("LANEFACTORY_")).collect();
        assert_eq!(names, ["CARGO_HOME"]);
    }

    #[test]
    fn the_worktree_state_has_new_files_whatever_the_user_set() {
        let tmp = crate::testutil::TempDir::new("gate-untracked");
        crate::testutil::two_commits(tmp.path());
        crate::testutil::odd_settings(tmp.path());
        assert_eq!(worktree_state(tmp.path()).unwrap().1, "");
        fs::write(tmp.path().join("new"), "").unwrap();
        assert_eq!(worktree_state(tmp.path()).unwrap().1, "?? new\n");
    }
}
