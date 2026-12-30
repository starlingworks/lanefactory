//! The append protocol (contract section 4): every append is one critical section under
//! `flock(LOCK_EX)` on `events.jsonl`; readers take `LOCK_SH`.
//!
//! A writer reads and checks the whole log, folds it, evaluates its guard, drops only an
//! incomplete final suffix, writes its events with one `write`, `fdatasync`s (and syncs
//! the folder while the log has no complete line), and only then releases the lock. If
//! the write or the sync fails, the file is cut back to its length before the write while
//! the lock is still held, so no caller sees events whose append returned an error.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::event::{Event, EventData, LOG_VERSION, LineError, OLDEST_READABLE_VERSION};
use crate::fold::Fold;
use crate::util::{Clock, rfc3339_ms};

/// A log that cannot be read or appended to.
#[derive(Debug)]
pub enum LogError {
    Io(io::Error),
    /// A complete line fails to parse, breaks the sequence or the fold's rules.
    Corrupt {
        line: usize,
        detail: String,
    },
    /// A complete line carries a `v` higher than this binary knows.
    Newer {
        line: usize,
        v: u64,
    },
    /// A complete line carries the `v` of an older lanefactory; such a log is not read.
    Older {
        line: usize,
        v: u64,
    },
}

impl LogError {
    /// The refusal of line `line` (1-based).
    fn at(line: usize, e: LineError) -> LogError {
        match e {
            LineError::Newer(v) => LogError::Newer { line, v },
            LineError::Older(v) => LogError::Older { line, v },
            LineError::Corrupt(detail) => LogError::Corrupt { line, detail },
        }
    }
}

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::Io(e) => write!(f, "log I/O error: {e}"),
            LogError::Corrupt { line, detail } => write!(f, "log corrupt at line {line}: {detail}"),
            LogError::Newer { line, v } => {
                write!(f, "written by a newer lanefactory (log version {v} at line {line})")
            }
            LogError::Older { line, v } => {
                write!(f, "written by an older lanefactory (log version {v} at line {line}); this version reads only log version {LOG_VERSION}")
            }
        }
    }
}

impl std::error::Error for LogError {}

impl From<io::Error> for LogError {
    fn from(e: io::Error) -> Self {
        LogError::Io(e)
    }
}

/// A guard said no; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a guard stopped an append.
#[derive(Debug)]
pub enum GuardError {
    /// The operation is not allowed on this state (`refused: …`).
    Refused(Refusal),
    /// The guard's own I/O failed, for example creating a step folder.
    Io(io::Error),
}

impl From<Refusal> for GuardError {
    fn from(r: Refusal) -> Self {
        GuardError::Refused(r)
    }
}

impl From<io::Error> for GuardError {
    fn from(e: io::Error) -> Self {
        GuardError::Io(e)
    }
}

/// Why an append wrote nothing.
#[derive(Debug)]
pub enum AppendError {
    Log(LogError),
    Refused(Refusal),
    /// The guard produced events the fold would reject: a bug in the caller.
    Invalid(String),
}

impl fmt::Display for AppendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppendError::Log(e) => e.fmt(f),
            AppendError::Refused(r) => write!(f, "refused: {r}"),
            AppendError::Invalid(m) => write!(f, "internal error: events rejected by the fold: {m}"),
        }
    }
}

impl std::error::Error for AppendError {}

impl From<LogError> for AppendError {
    fn from(e: LogError) -> Self {
        AppendError::Log(e)
    }
}

impl From<io::Error> for AppendError {
    fn from(e: io::Error) -> Self {
        AppendError::Log(LogError::Io(e))
    }
}

/// The checked content of a log.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub events: Vec<Event>,
    pub fold: Fold,
    /// Length of the complete lines in bytes.
    pub complete_len: u64,
    /// Length of the incomplete suffix in bytes (ignored by readers).
    pub torn_len: u64,
}

/// Step 2 of the protocol on bytes already read: split, parse, check `v`, kind and the
/// sequence of every complete line, and fold them.
pub fn scan(bytes: &[u8]) -> Result<Snapshot, LogError> {
    let complete_len = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let mut events = Vec::new();
    let mut fold = Fold::default();
    // The complete lines, each without its '\n'.
    let lines = match bytes[..complete_len].split_last() {
        Some((_, body)) => body.split(|&b| b == b'\n').collect::<Vec<_>>(),
        None => vec![],
    };
    for (i, line) in lines.into_iter().enumerate() {
        let n = i + 1;
        let event = Event::parse_line(line).map_err(|e| LogError::at(n, e))?;
        debug_assert!((OLDEST_READABLE_VERSION..=LOG_VERSION).contains(&event.v));
        if event.seq != n as u64 {
            return Err(LogError::Corrupt { line: n, detail: format!("seq {} where {n} was expected", event.seq) });
        }
        fold.apply(&event).map_err(|detail| LogError::Corrupt { line: n, detail })?;
        events.push(event);
    }
    Ok(Snapshot { events, fold, complete_len: complete_len as u64, torn_len: (bytes.len() - complete_len) as u64 })
}

/// Reads a log as a reader: `LOCK_SH`, step 2, the incomplete suffix ignored, nothing
/// truncated.
pub fn read(path: &Path) -> Result<Snapshot, LogError> {
    let mut f = File::open(path)?;
    lock(&f, false)?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let snap = scan(&bytes);
    f.unlock()?;
    snap
}

/// The result of a successful append.
#[derive(Debug, Clone)]
pub struct Appended {
    /// The events written (empty when the guard asked for none).
    pub events: Vec<Event>,
    /// The fold after them.
    pub fold: Fold,
}

/// Takes `flock` on `f`, exclusive or shared, again after a signal interrupted the wait.
fn lock(f: &File, exclusive: bool) -> io::Result<()> {
    loop {
        let r = if exclusive { f.lock() } else { f.lock_shared() };
        match r {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

/// One append (contract section 4) to an existing log. `guard` sees the fold of the
/// complete lines and returns the events to write, a refusal, or an I/O error of its own.
/// It runs inside the lock, so it may also create and sync the step folders its events
/// name. A guard may also spawn a session there ([`crate::session`]): the spawn, the leader's
/// start time and `session.started` are one critical section, so the `result` of a fast
/// runtime waits for the lock and finds its session in the log. Time stamps come from
/// `clock`, one reading per event. A missing log is an I/O error; only [`create`] makes the
/// file.
pub fn append<F, E>(path: &Path, clock: &dyn Clock, guard: F) -> Result<Appended, AppendError>
where
    F: FnOnce(&Fold) -> Result<Vec<EventData>, E>,
    E: Into<GuardError>,
{
    append_to(path, false, clock, guard)
}

/// [`append`] that creates the log if it is missing: the `build.created` path.
pub fn create<F, E>(path: &Path, clock: &dyn Clock, guard: F) -> Result<Appended, AppendError>
where
    F: FnOnce(&Fold) -> Result<Vec<EventData>, E>,
    E: Into<GuardError>,
{
    append_to(path, true, clock, guard)
}

fn append_to<F, E>(path: &Path, create: bool, clock: &dyn Clock, guard: F) -> Result<Appended, AppendError>
where
    F: FnOnce(&Fold) -> Result<Vec<EventData>, E>,
    E: Into<GuardError>,
{
    // 1. Open read-write, close-on-exec (std's default), not in append mode; lock.
    let mut f = OpenOptions::new().read(true).write(true).create(create).open(path)?;
    lock(&f, true)?;
    // 2. Read and check the whole file.
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let snap = scan(&bytes)?;
    // 3. The guard on the folded state.
    let data = guard(&snap.fold).map_err(|e| match e.into() {
        GuardError::Refused(r) => AppendError::Refused(r),
        GuardError::Io(e) => AppendError::Log(LogError::Io(e)),
    })?;
    if data.is_empty() {
        if create && snap.complete_len == 0 {
            sync_parent(path)?;
        }
        return Ok(Appended { events: vec![], fold: snap.fold });
    }
    let mut fold = snap.fold;
    let mut events = Vec::with_capacity(data.len());
    let mut buf = String::new();
    for (i, d) in data.into_iter().enumerate() {
        let e = Event { v: LOG_VERSION, seq: fold.last_seq + 1, ts: rfc3339_ms(clock.now()), data: d };
        fold.apply(&e).map_err(|m| AppendError::Invalid(format!("event {} ({}): {m}", i + 1, e.data.kind())))?;
        buf.push_str(&e.to_line());
        events.push(e);
    }
    // 4. Drop only the incomplete suffix.
    if snap.torn_len > 0 {
        f.set_len(snap.complete_len)?;
    }
    // 5. One write at the end of the complete lines. 6. Durable before anyone acts on it.
    // On a failure of either, cut the file back while the lock is held: a short write
    // may have left whole lines, and after a failed sync the lines are visible to every
    // other process although this caller is told they were not written.
    let written = f.seek(SeekFrom::Start(snap.complete_len)).and_then(|_| f.write_all(buf.as_bytes())).and_then(|()| f.sync_data());
    if let Err(e) = written {
        let _ = f.set_len(snap.complete_len).and_then(|()| f.sync_data());
        return Err(e.into());
    }
    // The folder entry of a log with no complete line before this write may not be on
    // storage yet (also when its creator died before syncing it).
    if snap.complete_len == 0 {
        sync_parent(path)?;
    }
    f.unlock()?;
    Ok(Appended { events, fold })
}

fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => fs::File::open(p)?.sync_all(),
        _ => fs::File::open(".")?.sync_all(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    #[test]
    fn the_append_lock_is_a_flock() {
        // flock(2) and fcntl locks do not conflict on Linux, so a held std lock that
        // blocks a direct flock proves the lock is a flock on the file.
        let tmp = crate::testutil::TempDir::new("flock");
        let path = tmp.path().join("events.jsonl");
        let held = File::create(&path).unwrap();
        held.lock().unwrap();
        let other = File::open(&path).unwrap();
        // SAFETY: flock on a descriptor we own.
        let rc = unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        assert_eq!(rc, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EWOULDBLOCK));
        held.unlock().unwrap();
        let rc = unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        assert_eq!(rc, 0);
    }

    #[test]
    fn a_signal_during_a_contended_lock_does_not_fail_it() {
        use std::os::unix::thread::JoinHandleExt;
        extern "C" fn noop(_: libc::c_int) {}
        // SAFETY: a no-op handler for SIGUSR1 without SA_RESTART, so a blocked flock
        // returns EINTR; nothing else in the test binary uses SIGUSR1.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = noop as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            assert_eq!(libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut()), 0);
        }
        let tmp = crate::testutil::TempDir::new("eintr");
        let path = tmp.path().join("events.jsonl");
        let held = File::create(&path).unwrap();
        held.lock().unwrap();
        let p = path.clone();
        let waiter = std::thread::spawn(move || lock(&File::open(&p).unwrap(), true));
        std::thread::sleep(std::time::Duration::from_millis(100));
        for _ in 0..5 {
            // SAFETY: the waiter is blocked in flock until `held` is unlocked below.
            unsafe { libc::pthread_kill(waiter.as_pthread_t(), libc::SIGUSR1) };
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        held.unlock().unwrap();
        waiter.join().unwrap().unwrap();
    }

    #[test]
    fn scan_splits_complete_lines_and_suffix() {
        let s = scan(b"").unwrap();
        assert_eq!((s.events.len(), s.complete_len, s.torn_len), (0, 0, 0));
        let s = scan(b"{\"v\":1").unwrap();
        assert_eq!((s.events.len(), s.complete_len, s.torn_len), (0, 0, 6));
        assert!(matches!(scan(b"\n"), Err(LogError::Corrupt { line: 1, .. })));
    }
}
