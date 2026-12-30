//! `driver.lock` (contract section 2): the driver holds `flock(LOCK_EX)`
//! on it for its whole life; `cancel-build` must obtain the same lock; `show-build` probes
//! with a non-blocking shared lock released at once.
//!
//! The file is opened close-on-exec (std's default), so no session or gate inherits the
//! descriptor. There is no stale lock: the kernel drops it with the process and the empty
//! file stays. The state root must be on a local file system.

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long `start-build` and `cancel-build` retry a busy lock (a `show-build` probe holds
/// a shared lock for an instant).
pub const LOCK_WAIT: Duration = Duration::from_secs(1);
/// The retry interval within [`LOCK_WAIT`].
pub const LOCK_POLL: Duration = Duration::from_millis(50);

/// Why the lock was not obtained.
#[derive(Debug)]
pub enum LockError {
    /// Another process holds the lock (a driver, or a probe that outlasted the wait).
    Busy,
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Busy => write!(f, "the build is locked by another process"),
            LockError::Io(e) => write!(f, "driver.lock: {e}"),
        }
    }
}

impl std::error::Error for LockError {}

/// The held exclusive lock. It is never unlocked explicitly: hold the value for as long
/// as the lock must be held (the driver: until the process ends).
#[derive(Debug)]
pub struct DriverLock {
    _file: File,
}

impl DriverLock {
    /// Opens (creating if missing) and locks `path` `LOCK_EX|LOCK_NB`, retrying a busy
    /// lock every [`LOCK_POLL`] for up to `wait`.
    pub fn acquire(path: &Path, wait: Duration) -> Result<DriverLock, LockError> {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).map_err(LockError::Io)?;
        let until = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(DriverLock { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= until {
                        return Err(LockError::Busy);
                    }
                    sleep(LOCK_POLL);
                }
                Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(TryLockError::Error(e)) => return Err(LockError::Io(e)),
            }
        }
    }
}

/// Whether a driver holds `path`: `LOCK_SH|LOCK_NB`, released at once. A missing file
/// means no driver.
pub fn probe_running(path: &Path) -> io::Result<bool> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    loop {
        match file.try_lock_shared() {
            Ok(()) => {
                file.unlock()?;
                return Ok(false);
            }
            Err(TryLockError::WouldBlock) => return Ok(true),
            Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn probe_sees_a_held_lock_and_a_second_acquire_is_busy() {
        let tmp = TempDir::new("lock");
        let p = tmp.path().join("driver.lock");
        assert!(!probe_running(&p).unwrap(), "missing file: no driver");
        assert!(!p.exists(), "the probe creates nothing");
        let held = DriverLock::acquire(&p, Duration::ZERO).unwrap();
        assert!(probe_running(&p).unwrap());
        let t = Instant::now();
        assert!(matches!(DriverLock::acquire(&p, Duration::from_millis(200)), Err(LockError::Busy)));
        assert!(t.elapsed() >= Duration::from_millis(200));
        drop(held);
        // A process another test forks at this moment holds a copy of the descriptor until
        // its exec closes it (close-on-exec), and the lock with it: allow that instant.
        let t = Instant::now();
        while probe_running(&p).unwrap() {
            assert!(t.elapsed() < Duration::from_secs(1), "the lock is released with its holder");
            sleep(Duration::from_millis(10));
        }
        assert!(p.exists(), "the empty file stays");
        DriverLock::acquire(&p, LOCK_WAIT).unwrap();
    }

    #[test]
    fn acquire_is_retried_through_a_probe() {
        let tmp = TempDir::new("lock-retry");
        let p = tmp.path().join("driver.lock");
        std::fs::write(&p, b"").unwrap();
        // A reader holding the shared lock a little longer than a probe would.
        let f = File::open(&p).unwrap();
        f.lock_shared().unwrap();
        let releaser = std::thread::spawn(move || {
            sleep(Duration::from_millis(150));
            drop(f);
        });
        let t = Instant::now();
        DriverLock::acquire(&p, LOCK_WAIT).unwrap();
        assert!(t.elapsed() >= Duration::from_millis(100));
        releaser.join().unwrap();
    }

    #[test]
    fn a_child_process_does_not_keep_the_lock() {
        let tmp = TempDir::new("lock-child");
        let p = tmp.path().join("driver.lock");
        let held = DriverLock::acquire(&p, Duration::ZERO).unwrap();
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        drop(held);
        // Another test thread may fork at this moment: its child shares the descriptor
        // until it execs (close-on-exec), so allow a short while for that.
        let until = Instant::now() + Duration::from_secs(1);
        let mut free = !probe_running(&p).unwrap();
        while !free && Instant::now() < until {
            sleep(Duration::from_millis(10));
            free = !probe_running(&p).unwrap();
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(free, "the child inherited the lock descriptor");
    }
}
