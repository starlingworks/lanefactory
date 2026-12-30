//! `cancel-build` (contract section 3):
//! with `driver.lock` held, first finish a merge attempt a dead driver left open (M2.1
//! merge mechanics step 12), then stop every recorded session of the build's newest step
//! with one, each if it is still the same process, then record `cancelled` in one append. A
//! merge is never undone.
//!
//! `cancel-build` is not the session's parent, so it cannot wait for the leader and the
//! group id may be reused once the leader is gone. The stop routine therefore rechecks the
//! recorded identity (pid and process start time) before every signal and abandons the
//! escalation as soon as the leader disappears or changes. Group members that outlive a
//! dead leader are not reaped (known limit); a session's `usage` is not parsed.

use std::io;
use std::time::Duration;

use crate::builds::{self, LoadError, Loaded};
use crate::cli::CmdError;
use crate::event::{EventData, Outcome, SessionStarted};
use crate::layout::Layout;
use crate::lock::{DriverLock, LockError};
use crate::log::{self, AppendError, Snapshot};
use crate::merge;
use crate::reducer;
use crate::report::FinalLine;
use crate::util::Clock;

/// Process facts and signalling, injected so tests can change a process's identity during
/// the grace period.
pub trait ProcessControl {
    /// The start time of `pid` as [`crate::util::process_start_time`] gives it; `None`
    /// when no such process exists.
    fn start_time(&self, pid: u32) -> Option<String>;
    /// Sends `sig` to process group `pgid`.
    fn signal_group(&self, pgid: u32, sig: i32) -> io::Result<()>;
    fn sleep(&self, d: Duration);
}

/// The real processes of this machine.
pub struct RealProcesses;

impl ProcessControl for RealProcesses {
    fn start_time(&self, pid: u32) -> Option<String> {
        crate::util::process_start_time(pid).ok()
    }

    fn signal_group(&self, pgid: u32, sig: i32) -> io::Result<()> {
        // SAFETY: killpg only sends a signal; callers never pass a group id below 2.
        if unsafe { libc::killpg(pgid as libc::pid_t, sig) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The TERM-to-KILL grace and the interval at which the leader's identity is rechecked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopTimes {
    pub grace: Duration,
    pub poll: Duration,
}

/// The stop times `cancel-build` uses: 5 s grace, checked every 100 ms.
pub const STOP_TIMES: StopTimes = StopTimes { grace: Duration::from_secs(5), poll: Duration::from_millis(100) };

/// What the stop routine did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// The recorded leader is not running (gone, or its pid names another process):
    /// nothing was signalled.
    NotRunning,
    /// TERM was sent and the leader went away within the grace; no KILL.
    Terminated,
    /// The leader was still the recorded process at the end of the grace: KILL was sent.
    Killed,
}

fn same_process(s: &SessionStarted, procs: &dyn ProcessControl) -> bool {
    // A pid or group id below 2 would signal this process's own group or every process.
    s.pid > 1 && s.pgid > 1 && procs.start_time(s.pid).as_deref() == Some(s.started.as_str())
}

/// Stops a recorded session's process group from a process that is not its parent:
/// identity check, TERM, identity polled through the grace, identity check, KILL.
pub fn stop_recorded(s: &SessionStarted, procs: &dyn ProcessControl, times: StopTimes) -> Stopped {
    if !same_process(s, procs) {
        return Stopped::NotRunning;
    }
    if procs.signal_group(s.pgid, libc::SIGTERM).is_err() {
        // The group is gone (ESRCH) or not ours to signal: nothing to escalate.
        return Stopped::Terminated;
    }
    let mut waited = Duration::ZERO;
    while waited < times.grace {
        let step = times.poll.min(times.grace - waited).max(Duration::from_millis(1));
        procs.sleep(step);
        waited += step;
        if !same_process(s, procs) {
            return Stopped::Terminated;
        }
    }
    if !same_process(s, procs) {
        return Stopped::Terminated;
    }
    let _ = procs.signal_group(s.pgid, libc::SIGKILL);
    Stopped::Killed
}

/// Whether a recorded session's leader is still the recorded process after the stop
/// routine: its identity polled every `times.poll` for up to `times.grace` (KILL may take a
/// moment to land). `resume-build` refuses while it is.
pub fn still_running(s: &SessionStarted, procs: &dyn ProcessControl, times: StopTimes) -> bool {
    let mut waited = Duration::ZERO;
    loop {
        if !same_process(s, procs) {
            return false;
        }
        if waited >= times.grace {
            return true;
        }
        let step = times.poll.max(Duration::from_millis(1));
        procs.sleep(step);
        waited += step;
    }
}

/// The sessions of the newest step that has one, in the order they started, whether or not
/// the step is still open (a runtime may outlive its accepted result). More than
/// one in a step with several reviewers.
pub fn sessions_to_stop(snap: &Snapshot) -> Vec<&SessionStarted> {
    let sessions = || {
        snap.events.iter().filter_map(|e| match &e.data {
            EventData::SessionStarted(s) => Some(s),
            _ => None,
        })
    };
    let Some(last) = sessions().next_back() else { return vec![] };
    sessions().filter(|s| s.block == last.block && s.attempt == last.attempt).collect()
}

/// The session as the messages name it: its block, attempt and reviewer.
pub fn session_name(s: &SessionStarted) -> String {
    let who = s.reviewer.as_ref().map(|r| format!(" reviewer {r}")).unwrap_or_default();
    format!("{} attempt {}{who}", s.block, s.attempt)
}

/// The pid of the newest `driver.started`.
pub fn last_driver_pid(snap: &Snapshot) -> Option<u32> {
    snap.events.iter().rev().find_map(|e| match &e.data {
        EventData::DriverStarted(d) => Some(d.pid),
        _ => None,
    })
}

/// What `cancel-build` needs from outside.
pub struct Deps<'a> {
    pub clock: &'a dyn Clock,
    pub procs: &'a dyn ProcessControl,
    pub stop: StopTimes,
    pub lock_wait: Duration,
}

/// A load error as a command error: a refusal (exit 2) for no such build, a build of a TOML
/// lane or a log of an older version, else an I/O or log error (exit 1).
pub fn load_error(e: LoadError) -> CmdError {
    if e.is_refusal() { CmdError::refused(e.to_string()) } else { CmdError::io(e.to_string()) }
}

/// What `resume-build` and `cancel-build` begin with: `driver.lock` taken, the build `id` loaded.
/// A build of a TOML lane is refused before its folder is touched, whoever holds the lock.
pub fn lock_and_load(layout: &Layout, id: &str, wait: Duration) -> Result<(DriverLock, Loaded), CmdError> {
    let paths = layout.build(id);
    if !builds::valid_id(id) || !paths.events().is_file() {
        return Err(CmdError::refused(format!("no such build {id}")));
    }
    if let Err(e @ LoadError::TomlLane(_)) = builds::load_to_change(layout, id) {
        return Err(load_error(e));
    }
    let lock = match DriverLock::acquire(&paths.driver_lock(), wait) {
        Ok(l) => l,
        Err(LockError::Busy) => {
            let pid = builds::load(layout, id).ok().and_then(|l| last_driver_pid(&l.snap));
            return Err(CmdError::refused(match pid {
                Some(p) => format!("a driver holds the build (pid {p})"),
                None => "a driver holds the build".to_string(),
            }));
        }
        Err(LockError::Io(e)) => return Err(CmdError::io(format!("driver.lock: {e}"))),
    };
    Ok((lock, builds::load_to_change(layout, id).map_err(load_error)?))
}

/// Cancels build `id`: the final line on success, else the error with its exit code
/// (2: no such build, one of an older lanefactory, or a driver holds it; 1: I/O or log
/// error).
pub fn run(layout: &Layout, id: &str, deps: &Deps<'_>) -> Result<FinalLine, CmdError> {
    let (_lock, mut loaded) = lock_and_load(layout, id, deps.lock_wait)?;
    let paths = layout.build(id);
    // M2.1 merge mechanics step 12, first thing and without any session dependency. A
    // restoration that cannot be verified leaves the attempt open (its stderr line says
    // so) and the cancel goes on.
    if loaded.snap.fold.merge_open() {
        let snap = &loaded.snap;
        merge::reconcile(&paths.events(), deps.clock, &snap.fold, &snap.events, merge::GIT_LIMIT, &merge::no_faults).map_err(CmdError::io)?;
        loaded = builds::load(layout, id).map_err(load_error)?;
    }
    let fold = &loaded.snap.fold;
    if fold.outcome == Some(Outcome::Cancelled) {
        return Ok(FinalLine::of(fold, false).expect("loaded build has build.created"));
    }
    for s in sessions_to_stop(&loaded.snap) {
        match stop_recorded(s, deps.procs, deps.stop) {
            Stopped::NotRunning => {}
            how => eprintln!(
                "cancel-build: stopped the session of {} (process group {}, {})",
                session_name(s),
                s.pgid,
                if how == Stopped::Killed { "killed" } else { "terminated" }
            ),
        }
    }
    match crate::command::stop_leftovers(&paths, deps.stop) {
        Ok(runs) => runs.iter().for_each(|run| eprintln!("cancel-build: stopped what was left of the command with run id {run}")),
        Err(why) => eprintln!("cancel-build: {why}"),
    }
    let appended = log::append(&paths.events(), deps.clock, reducer::cancel).map_err(|e| match e {
        AppendError::Log(e) => CmdError::io(e.to_string()),
        other => CmdError::io(other.to_string()),
    })?;
    Ok(FinalLine::of(&appended.fold, false).expect("cancelled build has build.created"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A scripted process table: `identity[i]` is what the i-th identity check sees.
    struct Script {
        identity: RefCell<Vec<Option<String>>>,
        signals: RefCell<Vec<(u32, i32)>>,
        slept: RefCell<Duration>,
        signal_fails: bool,
    }

    impl Script {
        fn new(identity: &[Option<&str>]) -> Self {
            Script {
                identity: RefCell::new(identity.iter().rev().map(|s| s.map(str::to_string)).collect()),
                signals: RefCell::new(vec![]),
                slept: RefCell::new(Duration::ZERO),
                signal_fails: false,
            }
        }
    }

    impl ProcessControl for Script {
        fn start_time(&self, _pid: u32) -> Option<String> {
            let mut v = self.identity.borrow_mut();
            // The last scripted answer repeats.
            if v.len() > 1 { v.pop().unwrap() } else { v[0].clone() }
        }
        fn signal_group(&self, pgid: u32, sig: i32) -> io::Result<()> {
            self.signals.borrow_mut().push((pgid, sig));
            if self.signal_fails {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        }
        fn sleep(&self, d: Duration) {
            *self.slept.borrow_mut() += d;
        }
    }

    fn session(pid: u32) -> SessionStarted {
        SessionStarted {
            block: "implement".into(),
            attempt: 1,
            pid,
            pgid: pid,
            started: "boot:x:100".into(),
            prefix_hash: "h".into(),
            definition: "d".into(),
            runtime: crate::runtime::RuntimeId::ClaudeCode,
            model: "m".into(),
            effort: None,
            reviewer: None,
            agent: None,
        }
    }

    const T: StopTimes = StopTimes { grace: Duration::from_millis(500), poll: Duration::from_millis(100) };
    const ME: Option<&str> = Some("boot:x:100");

    #[test]
    fn another_process_on_the_pid_is_never_signalled() {
        for first in [None, Some("boot:x:999"), Some("boot:y:100")] {
            let p = Script::new(&[first]);
            assert_eq!(stop_recorded(&session(4000), &p, T), Stopped::NotRunning);
            assert!(p.signals.borrow().is_empty());
        }
    }

    #[test]
    fn low_pids_are_never_signalled() {
        for pid in [0, 1] {
            let p = Script::new(&[ME]);
            assert_eq!(stop_recorded(&session(pid), &p, T), Stopped::NotRunning);
            assert!(p.signals.borrow().is_empty());
        }
    }

    #[test]
    fn leader_that_exits_in_the_grace_gets_no_kill() {
        // Check before TERM, two polls still alive, then gone.
        let p = Script::new(&[ME, ME, ME, None]);
        assert_eq!(stop_recorded(&session(4000), &p, T), Stopped::Terminated);
        assert_eq!(*p.signals.borrow(), [(4000, libc::SIGTERM)]);
        assert_eq!(*p.slept.borrow(), Duration::from_millis(300));
    }

    #[test]
    fn identity_change_during_the_grace_abandons_the_escalation() {
        // The leader was reaped and its pid reused by another process.
        let p = Script::new(&[ME, ME, Some("boot:x:777")]);
        assert_eq!(stop_recorded(&session(4000), &p, T), Stopped::Terminated);
        assert_eq!(*p.signals.borrow(), [(4000, libc::SIGTERM)]);
    }

    #[test]
    fn leader_alive_through_the_grace_is_killed() {
        let p = Script::new(&[ME]);
        assert_eq!(stop_recorded(&session(4000), &p, T), Stopped::Killed);
        assert_eq!(*p.signals.borrow(), [(4000, libc::SIGTERM), (4000, libc::SIGKILL)]);
        assert_eq!(*p.slept.borrow(), T.grace);
    }

    #[test]
    fn failed_term_does_not_escalate() {
        let mut p = Script::new(&[ME]);
        p.signal_fails = true;
        assert_eq!(stop_recorded(&session(4000), &p, T), Stopped::Terminated);
        assert_eq!(p.signals.borrow().len(), 1);
    }

    #[test]
    fn real_processes_stop_a_live_group() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        let pid = child.id();
        let mut s = session(pid);
        s.started = crate::util::process_start_time(pid).unwrap();
        // Reap the child as soon as it exits, as init would for an orphan.
        let waiter = std::thread::spawn(move || child.wait().unwrap());
        assert_eq!(stop_recorded(&s, &RealProcesses, STOP_TIMES), Stopped::Terminated);
        let status = waiter.join().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn the_sessions_of_the_newest_step_with_one_are_stopped() {
        let started = |block: &str, attempt, pid, reviewer: Option<&str>| {
            let s = SessionStarted { block: block.into(), attempt, reviewer: reviewer.map(str::to_string), ..session(pid) };
            crate::event::Event { v: crate::event::LOG_VERSION, seq: 1, ts: "t".into(), data: EventData::SessionStarted(s) }
        };
        let pids = |events: Vec<crate::event::Event>| {
            let snap = Snapshot { events, fold: Default::default(), complete_len: 0, torn_len: 0 };
            sessions_to_stop(&snap).iter().map(|s| (s.pid, session_name(s))).collect::<Vec<_>>()
        };
        assert_eq!(pids(vec![]), []);
        let mut events = vec![started("implement", 1, 1, None), started("review", 1, 2, Some("a")), started("review", 1, 3, Some("b"))];
        let got = pids(events.clone());
        assert_eq!(got, [(2, "review attempt 1 reviewer a".to_string()), (3, "review attempt 1 reviewer b".to_string())]);
        events.push(started("implement", 2, 4, None));
        assert_eq!(pids(events), [(4, "implement attempt 2".to_string())]);
    }
}
