//! The stop flag (contract section 1, exit 130): one `sigaction` handler
//! for SIGINT, SIGTERM and SIGHUP stores `true` in a static flag and does nothing else. It
//! stays installed, so a second signal changes nothing. SIGHUP (a closed terminal or a
//! dropped connection) takes the same logged stop path as SIGTERM (D45).
//!
//! The driver reads the flag at the top of every loop turn and passes it to everything that
//! waits on a process (sourcing the environment file, setup's git, sessions, gates), which
//! stop their process group (TERM, 5 s, KILL) once it is set. Children start with the
//! default dispositions again (`exec` resets handled signals).

use std::sync::atomic::{AtomicBool, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    // Only an atomic store: async-signal-safe.
    STOP.store(true, Ordering::SeqCst);
}

/// The signals that set the stop flag.
pub const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// Installs the handler for SIGINT, SIGTERM and SIGHUP (once is enough; installing again changes
/// nothing) and returns the flag it sets.
pub fn install() -> &'static AtomicBool {
    for sig in STOP_SIGNALS {
        // SAFETY: a zeroed sigaction is valid; the handler only stores to an atomic.
        // SA_RESTART lets interrupted reads, writes and waits continue; the loops that
        // matter poll the flag themselves.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
    &STOP
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signal_sets_the_flag_and_does_not_end_the_process() {
        let flag = install();
        assert!(std::ptr::eq(flag, install()), "one flag");
        // SAFETY: the handler for SIGTERM is installed above; raise delivers it to this thread.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        assert!(flag.load(Ordering::SeqCst));
        // A second signal changes nothing.
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
        assert!(flag.load(Ordering::SeqCst));
        // SIGHUP is handled like SIGTERM: the process lives on, the flag stays set.
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        assert!(flag.load(Ordering::SeqCst));
    }
}
