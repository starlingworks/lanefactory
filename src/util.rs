//! Small shared pieces: hex, time stamps, the injectable clock and token source, and
//! facts about this process (pid, start time, host) that events record.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `git --no-optional-locks -C <cwd>` with every `GIT_*` variable of this process removed
/// from the child's environment, so `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the
/// like inherited from a hook or a shell cannot point git at another repository, and a
/// read-only query never rewrites the index. The login variables of every runtime are removed
/// too: the tool's own processes inside a session inherit that session's (D98).
///
/// The child runs in its own process group with stdin closed, so a terminal Ctrl-C, which
/// goes to the driver's whole foreground group, reaches only the driver:
/// a short query finishes and the driver takes its logged stop path.
pub fn git_command(cwd: &std::path::Path) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(k);
        }
    }
    for name in crate::runtime::RuntimeId::ALL.iter().flat_map(|r| r.login_vars()) {
        cmd.env_remove(name);
    }
    cmd.arg("--no-optional-locks").arg("-C").arg(cwd);
    cmd.stdin(std::process::Stdio::null()).process_group(0);
    cmd
}

/// The cap on captured process output copied into an event, in bytes (contract section 3).
pub const EVENT_OUTPUT_CAP: usize = 64 * 1024;

/// The last at most `n` bytes of `s`, starting on a character boundary.
pub fn tail_bytes(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut at = s.len() - n;
    while !s.is_char_boundary(at) {
        at += 1;
    }
    &s[at..]
}

/// Process output as it enters an event: its first line, cut to its last
/// [`EVENT_OUTPUT_CAP`] bytes (in M1.4 only the `setup` failure reason).
pub fn event_line(s: &str) -> &str {
    tail_bytes(s.lines().next().unwrap_or(""), EVENT_OUTPUT_CAP)
}

/// A text of several lines as it enters an event: all of them, cut to its last
/// [`EVENT_OUTPUT_CAP`] bytes.
pub fn event_text(s: &str) -> &str {
    tail_bytes(s, EVENT_OUTPUT_CAP)
}

/// Lowercase hex of `bytes`.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// Days since 1970-01-01 to a proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A proleptic Gregorian (year, month, day) to days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Milliseconds since the epoch of a time stamp in the form [`rfc3339_ms`] writes
/// (`YYYY-MM-DDTHH:MM:SS.mmmZ`); `None` for any other form.
pub fn parse_rfc3339_ms(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() != 24 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'.' || b[23] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = ts.get(r)?;
        t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse().ok())?
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s, ms) = (num(11..13)?, num(14..16)?, num(17..19)?, num(20..23)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let days = days_from_civil(y, mo as u32, d as u32);
    Some(((days * 86_400 + h * 3600 + mi * 60 + s) * 1000) + ms)
}

/// RFC 3339 UTC with milliseconds, for example `2026-12-19T10:00:00.000Z`.
pub fn rfc3339_ms(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let secs = d.as_secs() as i64;
    let (y, mo, da) = civil_from_days(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    format!("{y:04}-{mo:02}-{da:02}T{:02}:{:02}:{:02}.{:03}Z", sod / 3600, (sod / 60) % 60, sod % 60, d.subsec_millis())
}

/// The local calendar date of `t` as `YYYYMMDD` (the build id date, contract section 8).
pub fn local_date_yyyymmdd(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() as i64;
    // The C time type is inferred from localtime_r's parameter.
    let c_secs = secs as _;
    // SAFETY: localtime_r writes only into `tm`, which we own; `c_secs` lives for the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&c_secs, &mut tm).is_null() };
    if !ok {
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        return format!("{y:04}{m:02}{d:02}");
    }
    format!("{:04}{:02}{:02}", tm.tm_year as i64 + 1900, tm.tm_mon + 1, tm.tm_mday)
}

/// The source of event time stamps; injected so golden logs regenerate byte for byte.
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// The real clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// A test clock: starts at `start` and advances by `step` on every reading.
pub struct StepClock {
    start: SystemTime,
    step: Duration,
    calls: AtomicU64,
}

impl StepClock {
    pub fn new(start: SystemTime, step: Duration) -> Self {
        Self { start, step, calls: AtomicU64::new(0) }
    }

    /// 2026-12-19T09:00:00.000Z, one second per reading.
    pub fn golden() -> Self {
        Self::new(UNIX_EPOCH + Duration::from_secs(1_797_670_800), Duration::from_secs(1))
    }
}

impl Clock for StepClock {
    fn now(&self) -> SystemTime {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.start + self.step * n as u32
    }
}

/// The source of step tokens (128 random bits, hex); injected for golden logs.
pub trait TokenSource: Send + Sync {
    fn token(&self) -> String;
}

/// Tokens from the kernel's random source.
pub struct RandomTokens;

impl TokenSource for RandomTokens {
    fn token(&self) -> String {
        let mut buf = [0u8; 16];
        let filled = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok();
        if !filled {
            // SAFETY: getrandom writes at most buf.len() bytes into buf.
            let n = unsafe { libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
            assert_eq!(n, 16, "no random source available");
        }
        to_hex(&buf)
    }
}

/// Test tokens: `000…01`, `000…02`, …
#[derive(Default)]
pub struct CountingTokens {
    next: AtomicU64,
}

impl TokenSource for CountingTokens {
    fn token(&self) -> String {
        let n = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        format!("{n:032x}")
    }
}

/// Facts about the running process that `driver.started` and `session.started` record;
/// injected for golden logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessFacts {
    pub pid: u32,
    /// Process start time, as [`process_start_time`] gives it.
    pub started: String,
    pub host: String,
}

impl ProcessFacts {
    /// The facts of this process.
    pub fn current() -> std::io::Result<Self> {
        let pid = std::process::id();
        Ok(Self { pid, started: process_start_time(pid)?, host: hostname() })
    }
}

/// The start time of process `pid` as `boot:<boot id>:<ticks since boot>`. Comparing this
/// string with a recorded one tells whether a pid still names the same process (the
/// representation is left to the implementer, contract section 10).
pub fn process_start_time(pid: u32) -> std::io::Result<String> {
    process_stat(pid).map(|s| s.started)
}

/// What `/proc/<pid>/stat` says of a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStat {
    /// `Z` for one that has exited and is not collected yet.
    pub state: char,
    pub pgid: u32,
    pub session: u32,
    /// As [`process_start_time`] gives it.
    pub started: String,
    /// The clock ticks of `started`.
    pub ticks: u64,
}

/// The facts of process `pid`; an error when there is none.
pub fn process_stat(pid: u32) -> std::io::Result<ProcessStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // Field 2 (comm) may hold spaces and parentheses; the fields after the last ')' are fixed.
    let after = stat.rsplit_once(')').map(|(_, rest)| rest).ok_or_else(|| std::io::Error::other("unreadable /proc stat"))?;
    // After ')' come field 3 (state) onward; starttime is field 22, so index 19 here.
    let fields: Vec<&str> = after.split_whitespace().collect();
    let number = |i: usize| fields.get(i).and_then(|f| f.parse::<u64>().ok()).ok_or_else(|| std::io::Error::other("unreadable /proc stat"));
    let ticks = number(19)?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_else(|_| "unknown".to_string());
    Ok(ProcessStat {
        state: fields[0].chars().next().unwrap_or('?'),
        pgid: number(2)? as u32,
        session: number(3)? as u32,
        started: format!("boot:{boot}:{ticks}"),
        ticks,
    })
}

/// The host name, or `unknown`.
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_stamps_parse_back() {
        for secs in [0u64, 951_782_400, 1_766_102_400, 1_798_675_199, 4_102_444_800] {
            let t = UNIX_EPOCH + Duration::from_millis(secs * 1000 + 789);
            assert_eq!(parse_rfc3339_ms(&rfc3339_ms(t)), Some(secs as i64 * 1000 + 789), "{secs}");
        }
        assert_eq!(parse_rfc3339_ms("2026-12-19T10:00:00.000Z"), Some(1_797_674_400_000));
        for bad in ["", "2026-12-19T10:00:00Z", "2026-13-19T10:00:00.000Z", "2026-12-19 10:00:00.000Z", "2026-12-19T10:0a:00.000Z"] {
            assert_eq!(parse_rfc3339_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn git_gets_no_login_of_a_runtime() {
        let cmd = git_command(std::path::Path::new("/"));
        let removed: Vec<_> = cmd.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_str().unwrap()).collect();
        for k in crate::runtime::RuntimeId::ClaudeCode.login_vars() {
            assert!(removed.contains(k), "{k}");
        }
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(rfc3339_ms(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_798_102_800_123);
        assert_eq!(rfc3339_ms(t), "2026-12-24T09:00:00.123Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert_eq!(rfc3339_ms(leap), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn tail_bytes_cuts_on_a_character_boundary() {
        assert_eq!(tail_bytes("abcdef", 3), "def");
        assert_eq!(tail_bytes("ab", 3), "ab");
        assert_eq!(tail_bytes("", 0), "");
        // "é" is two bytes: a cut inside it moves forward to the next character.
        assert_eq!(tail_bytes("aéé", 3), "é");
        assert_eq!(tail_bytes("aéé", 4), "éé");
        assert_eq!(tail_bytes("€", 2), "");
        let big = format!("{}{}", "x".repeat(10), "ü".repeat(EVENT_OUTPUT_CAP));
        let t = tail_bytes(&big, EVENT_OUTPUT_CAP);
        assert!(t.len() <= EVENT_OUTPUT_CAP && t.chars().all(|c| c == 'ü'));
        assert_eq!(event_line("first\nsecond\n"), "first");
        assert_eq!(event_line(""), "");
        assert_eq!(event_text("first\nsecond\n"), "first\nsecond\n");
        assert_eq!(event_text(&"y\n".repeat(EVENT_OUTPUT_CAP)).len(), EVENT_OUTPUT_CAP);
        assert_eq!(event_line(&"y".repeat(EVENT_OUTPUT_CAP + 5)).len(), EVENT_OUTPUT_CAP);
    }

    #[test]
    fn step_clock_advances() {
        let c = StepClock::new(UNIX_EPOCH, Duration::from_millis(1500));
        assert_eq!(rfc3339_ms(c.now()), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_ms(c.now()), "1970-01-01T00:00:01.500Z");
    }

    #[test]
    fn tokens_are_128_bit_hex() {
        let t = RandomTokens.token();
        assert_eq!(t.len(), 32);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(t, RandomTokens.token());
        let c = CountingTokens::default();
        assert_eq!(c.token(), "00000000000000000000000000000001");
    }

    #[test]
    fn own_start_time_is_stable() {
        let pid = std::process::id();
        let a = process_start_time(pid).unwrap();
        assert_eq!(a, process_start_time(pid).unwrap());
        assert!(a.starts_with("boot:"));
    }

    #[test]
    fn local_date_is_eight_digits() {
        let d = local_date_yyyymmdd(SystemTime::now());
        assert_eq!(d.len(), 8);
        assert!(d.bytes().all(|b| b.is_ascii_digit()));
    }
}
