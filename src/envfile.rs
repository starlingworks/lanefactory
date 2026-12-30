//! The environment file (contract section 7, "Environment file"): sourced with `sh` in the
//! worktree; every variable it assigns or exports, whatever the value, is added to the
//! environment of each session and gate of the build. Values are never logged or written
//! (they may hold credentials).
//!
//! A shell does not tell an inherited variable from one exported again with the same value.
//! So the file is sourced a second time when such variables are left, with their export
//! marks removed first: under `set -a` a mark that is back was set by the file.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::cpus::{self, CpuSet};
use crate::gate::{KILL_GRACE, POLL, exited, reap_group, stop_group};

/// Variables the shell maintains itself; never taken from the file.
const SHELL_OWN: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];
/// Every session and gate gets the driver's value of these anyway, and the commands the
/// file runs need them: an unchanged one is not looked for in the second sourcing.
/// The same holds for the variables of [`cpus::server_env`].
const ALWAYS_PASSED: &[&str] = &["PATH", "HOME", "USER"];
const SPLIT: &str = "--lanefactory-env-split--";
/// How long sourcing (both times together) may take before it is stopped (`setup` passes this).
pub const SOURCE_LIMIT: Duration = Duration::from_secs(60);

/// Why sourcing failed (`setup` `failed`). It names the file and the status only: the
/// script's own output may hold a value of the file, so it is not even read.
#[derive(Debug)]
pub enum EnvFileError {
    Missing(PathBuf),
    /// The sourcing `sh` exited non-zero or by a signal.
    Failed {
        path: PathBuf,
        status: String,
    },
    Io(PathBuf, std::io::Error),
    /// A variable's name or value is not UTF-8.
    NotUtf8(PathBuf),
    /// An entry of the environment has no `=` or a name that is not
    /// `[A-Za-z_][A-Za-z0-9_]*`.
    BadName(PathBuf),
    /// Sourcing took longer than its limit; the process group was stopped.
    Timeout(PathBuf),
    /// The stop flag was set; the process group was stopped.
    Interrupted(PathBuf),
}

impl fmt::Display for EnvFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnvFileError::Missing(p) => write!(f, "env_file {} does not exist", p.display()),
            EnvFileError::Failed { path, status } => write!(f, "sourcing env_file {} failed ({status})", path.display()),
            EnvFileError::Io(p, e) => write!(f, "cannot source env_file {}: {e}", p.display()),
            EnvFileError::NotUtf8(p) => write!(f, "env_file {} sets a variable that is not UTF-8", p.display()),
            EnvFileError::BadName(p) => write!(f, "env_file {} sets a variable whose name is not a shell name", p.display()),
            EnvFileError::Timeout(p) => write!(f, "sourcing env_file {} took longer than its time limit", p.display()),
            EnvFileError::Interrupted(p) => write!(f, "sourcing env_file {} was interrupted", p.display()),
        }
    }
}

impl std::error::Error for EnvFileError {}

/// The file a configured `env_file` value names: `~/` expands to `home`, a relative path
/// resolves against the worktree.
pub fn resolve(value: &str, worktree: &Path, home: Option<&Path>) -> PathBuf {
    match (value.strip_prefix("~/"), home) {
        (Some(rest), Some(h)) => h.join(rest),
        _ => worktree.join(value),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BadEntry {
    NotUtf8,
    Name,
}

fn shell_name(k: &str) -> bool {
    let mut b = k.bytes();
    b.next().is_some_and(|c| c == b'_' || c.is_ascii_alphabetic()) && b.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

fn parse_env0(bytes: &[u8]) -> Result<BTreeMap<String, String>, BadEntry> {
    let mut m = BTreeMap::new();
    for entry in bytes.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let s = std::str::from_utf8(entry).map_err(|_| BadEntry::NotUtf8)?;
        match s.split_once('=') {
            Some((k, v)) if shell_name(k) => m.insert(k.to_string(), v.to_string()),
            _ => return Err(BadEntry::Name),
        };
    }
    Ok(m)
}

/// Reads `r` to its end on a thread.
fn read_on_thread<R: Read + Send + 'static>(mut r: R) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = tx.send(r.read_to_end(&mut b).map(|_| b));
    });
    rx
}

/// What [`source`] gives.
#[derive(Debug)]
pub struct Sourced {
    /// Every variable the file set, with its value after the first sourcing.
    pub vars: BTreeMap<String, String>,
    /// Why the second sourcing failed: `vars` then lacks the variables the file sets to the
    /// value they had.
    pub second_pass: Option<EnvFileError>,
}

/// The exported variables of the shell before and after one sourcing.
struct Pass {
    before: BTreeMap<String, String>,
    after: BTreeMap<String, String>,
}

/// Sources `file` with `sh` (`set -a`, so plain assignments count too) in `worktree`,
/// starting from `base` (the driver's allowed variables), and returns every variable the
/// file assigned or exported. All values come from the first sourcing. When a variable of
/// `base` is unchanged after it, the file is sourced a second time to learn whether it set
/// that variable; a failure there is no error ([`Sourced::second_pass`]). Whatever the file
/// prints is thrown away. Each shell runs in its own process group, stopped when both
/// together took `limit` or when `stop` is set; what is left of the group when the shell
/// exits is killed. A missing file, a non-zero exit or a name that is not a shell name is
/// an error. With `max_cpus` each shell is bound to that many CPUs, chosen before `limit` starts.
pub fn source(
    file: &Path,
    worktree: &Path,
    base: &[(OsString, OsString)],
    limit: Duration,
    max_cpus: Option<u32>,
    stop: &AtomicBool,
) -> Result<Sourced, EnvFileError> {
    if !file.is_file() {
        return Err(EnvFileError::Missing(file.to_path_buf()));
    }
    let set = max_cpus.and_then(cpus::pick);
    // No deadline when `limit` is too large to add.
    let deadline = Instant::now().checked_add(limit);
    let Pass { before, after } = run_pass(file, worktree, base, &[], deadline, set.as_ref(), stop)?;
    let (unchanged, mut vars): (BTreeMap<_, _>, BTreeMap<_, _>) =
        after.into_iter().filter(|(k, _)| !SHELL_OWN.contains(&k.as_str())).partition(|(k, v)| before.get(k) == Some(v));
    let candidates: Vec<&str> = unchanged.keys().map(String::as_str).filter(|k| !ALWAYS_PASSED.contains(k) && !cpus::is_server_name(k)).collect();
    if candidates.is_empty() {
        return Ok(Sourced { vars, second_pass: None });
    }
    let marked = match run_pass(file, worktree, base, &candidates, deadline, set.as_ref(), stop) {
        Ok(pass) => pass.after,
        Err(e @ EnvFileError::Interrupted(_)) => return Err(e),
        Err(e) => return Ok(Sourced { vars, second_pass: Some(e) }),
    };
    for k in candidates.into_iter().filter(|k| marked.contains_key(*k)) {
        vars.insert(k.to_string(), unchanged[k].clone());
    }
    Ok(Sourced { vars, second_pass: None })
}

/// One sourcing in a fresh `sh`. The variables `unmark` (shell names) keep their values but
/// are not exported when the file starts.
fn run_pass(
    file: &Path,
    worktree: &Path,
    base: &[(OsString, OsString)],
    unmark: &[&str],
    deadline: Option<Instant>,
    set: Option<&CpuSet>,
    stop: &AtomicBool,
) -> Result<Pass, EnvFileError> {
    let io_err = |e: io::Error| EnvFileError::Io(file.to_path_buf(), e);
    // Only `unset` takes the mark off in every `sh`. The names are checked, and no value is
    // in the script's text.
    let mut strip: String = unmark.iter().map(|k| format!("lf_t_=${k}; unset {k}; {k}=$lf_t_; ")).collect();
    if !strip.is_empty() {
        strip = format!("{{ {strip}unset lf_t_; }} && ");
    }
    // `env` is resolved before sourcing: the file may replace PATH. `lf_env_` is set
    // before `set -a`, so it is not exported and not in the second dump.
    let script = format!("lf_env_=$(command -v env) && \"$lf_env_\" -0 && printf '\\0{SPLIT}\\0' && {strip}set -a && . \"$1\" >&2 && \"$lf_env_\" -0");
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(script)
        .arg("sh")
        .arg(file)
        .current_dir(worktree)
        .env_clear()
        .envs(base.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(set) = set {
        cpus::limit(&mut cmd, set);
    }
    let mut child = cmd.spawn().map_err(io_err)?;
    if let Some(set) = set {
        cpus::warn_unless_set(child.id(), set);
    }
    let stdout = read_on_thread(child.stdout.take().expect("piped"));
    let status = loop {
        match exited(&child) {
            Ok(true) => break reap_group(&mut child).map_err(io_err)?,
            Ok(false) => {}
            Err(e) => {
                let _ = stop_group(&mut child, KILL_GRACE);
                return Err(io_err(e));
            }
        }
        if stop.load(Ordering::SeqCst) {
            let _ = stop_group(&mut child, KILL_GRACE);
            return Err(EnvFileError::Interrupted(file.to_path_buf()));
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = stop_group(&mut child, KILL_GRACE);
            return Err(EnvFileError::Timeout(file.to_path_buf()));
        }
        sleep(POLL);
    };
    // The group is gone; only a process that left it can still hold a pipe.
    let collect = |rx: mpsc::Receiver<io::Result<Vec<u8>>>| {
        let left = deadline.map_or(Duration::MAX, |d| d.saturating_duration_since(Instant::now()));
        match rx.recv_timeout(left.max(Duration::from_secs(1))) {
            Ok(r) => r.map_err(io_err),
            Err(_) => Err(EnvFileError::Timeout(file.to_path_buf())),
        }
    };
    let out = collect(stdout)?;
    if !status.success() {
        return Err(EnvFileError::Failed { path: file.to_path_buf(), status: status.to_string() });
    }
    let marker = format!("\0{SPLIT}\0");
    let at = out.windows(marker.len()).position(|w| w == marker.as_bytes()).ok_or_else(|| io_err(io::Error::other("unreadable sh output")))?;
    let parse = |b: &[u8]| {
        parse_env0(b).map_err(|e| match e {
            BadEntry::NotUtf8 => EnvFileError::NotUtf8(file.to_path_buf()),
            BadEntry::Name => EnvFileError::BadName(file.to_path_buf()),
        })
    };
    Ok(Pass { before: parse(&out[..at])?, after: parse(&out[at + marker.len()..])? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn base() -> Vec<(OsString, OsString)> {
        vec![("PATH".into(), "/usr/bin:/bin".into()), ("HOME".into(), "/h".into()), ("KEEP".into(), "same".into())]
    }

    fn run(file: &Path, wt: &Path) -> Result<BTreeMap<String, String>, EnvFileError> {
        let got = source(file, wt, &base(), SOURCE_LIMIT, None, &AtomicBool::new(false))?;
        assert!(got.second_pass.is_none(), "{:?}", got.second_pass);
        Ok(got.vars)
    }

    /// The result of a file with this text, from `base()` and `more`.
    fn vars_of(text: &str, more: &[(&str, &str)]) -> BTreeMap<String, String> {
        let tmp = TempDir::new("envfile-forms");
        let file = tmp.path().join("f.env");
        std::fs::write(&file, text).unwrap();
        let mut base = base();
        base.extend(more.iter().map(|(k, v)| (k.into(), v.into())));
        let got = source(&file, tmp.path(), &base, SOURCE_LIMIT, None, &AtomicBool::new(false)).unwrap();
        assert!(got.second_pass.is_none(), "{:?}", got.second_pass);
        got.vars
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn an_export_with_the_value_it_had_is_kept() {
        const RUN: (&str, &str) = ("XDG_RUNTIME_DIR", "/run/a b'$x\"\n*");
        let default = "export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/d}\"\n";
        assert_eq!(vars_of(default, &[RUN]), map(&[RUN]));
        assert_eq!(vars_of(default, &[]), map(&[("XDG_RUNTIME_DIR", "/d")]));
        assert_eq!(vars_of(default, &[("XDG_RUNTIME_DIR", "")]), map(&[("XDG_RUNTIME_DIR", "/d")]));
        for text in [
            "export XDG_RUNTIME_DIR\n",
            "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR\n",
            "XDG_RUNTIME_DIR=\"$XDG_RUNTIME_DIR\"\nexport XDG_RUNTIME_DIR\n",
            "[ -z \"$XDG_RUNTIME_DIR\" ] || export XDG_RUNTIME_DIR\n",
        ] {
            assert_eq!(vars_of(text, &[RUN, ("LANG", "C"), ("TZ", "UTC")]), map(&[RUN]), "{text}");
        }
        let both = format!("export PATH=\"/x:$PATH\"\nexport NEW=\"${{NEW:-n}}\"\n{default}");
        assert_eq!(vars_of(&both, &[RUN]), map(&[("PATH", "/x:/usr/bin:/bin"), ("NEW", "n"), RUN]));
    }

    #[test]
    fn a_variable_the_file_does_not_set_is_not_kept() {
        let more = [("TZ", "Asia/Tokyo"), ("LANG", "C"), ("XDG_DATA_HOME", "/data")];
        assert_eq!(vars_of("export A=1\n", &more), map(&[("A", "1")]));
        // A use, or a default that does not apply, sets nothing.
        assert_eq!(vars_of(": \"${TZ:=UTC}\"\nB=${LANG:-x}\n", &more), map(&[("B", "C")]));
        assert_eq!(vars_of("[ -n \"$TZ\" ] || export TZ=UTC\nunset LANG\n", &more), map(&[]));
    }

    /// The limits the contract and the guide name.
    #[test]
    fn unchanged_variables_that_are_not_recognised() {
        let tz = [("TZ", "UTC")];
        assert_eq!(vars_of("if printenv TZ >/dev/null; then export TZ; fi\n", &tz), map(&[]));
        assert_eq!(vars_of("if [ -n \"$TZ\" ]; then export TZ; fi\n", &tz), map(&tz));
        assert_eq!(vars_of("set +a\nTZ=UTC\n", &tz), map(&[]));
        assert_eq!(vars_of("set +a\nexport TZ=UTC\n", &tz), map(&tz));
    }

    #[test]
    fn a_file_that_sources_another_file() {
        let tmp = TempDir::new("envfile-nested");
        let wt = tmp.path();
        std::fs::write(wt.join("inner.env"), "export KEEP\nexport INNER=1\n").unwrap();
        std::fs::write(wt.join("outer.env"), ". ./inner.env\nOUTER=$INNER\n").unwrap();
        assert_eq!(run(&wt.join("outer.env"), wt).unwrap(), map(&[("INNER", "1"), ("KEEP", "same"), ("OUTER", "1")]));
    }

    /// A file that adds a line to `runs` each time it is sourced.
    fn counting(wt: &Path, rest: &str) -> PathBuf {
        let file = wt.join("count.env");
        std::fs::write(&file, format!("echo run >> runs\nexport N=\"$(wc -l < runs | tr -d ' ')\"\n{rest}")).unwrap();
        file
    }

    #[test]
    fn a_second_sourcing_that_fails_leaves_the_first_result() {
        let tmp = TempDir::new("envfile-second");
        let wt = tmp.path();
        let file = counting(wt, "export KEEP\necho \"s3cr3t-value $KEEP\" >&2\n[ \"$N\" -lt 2 ]\n");
        let got = source(&file, wt, &base(), SOURCE_LIMIT, None, &AtomicBool::new(false)).unwrap();
        assert_eq!(got.vars, map(&[("N", "1")]));
        let text = got.second_pass.expect("the second sourcing failed").to_string();
        assert!(text.contains(file.to_str().unwrap()) && text.contains("exit status: 1"), "{text}");
        assert!(!text.contains("s3cr3t-value") && !text.contains("same"), "{text}");
    }

    #[test]
    fn both_sourcings_share_the_limit() {
        let tmp = TempDir::new("envfile-second-slow");
        let wt = tmp.path();
        let file = counting(wt, "[ \"$N\" -lt 2 ] || sleep 30\n");
        let t0 = Instant::now();
        let got = source(&file, wt, &base(), Duration::from_secs(2), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(got.vars, map(&[("N", "1")]));
        assert!(matches!(got.second_pass, Some(EnvFileError::Timeout(_))), "{:?}", got.second_pass);
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    }

    #[test]
    fn sourced_again_only_for_an_unchanged_variable_and_values_are_the_firsts() {
        let tmp = TempDir::new("envfile-count");
        let wt = tmp.path();
        let file = counting(wt, "");
        let runs = || std::fs::read_to_string(wt.join("runs")).unwrap().lines().count();
        let few = &base()[..2]; // PATH and HOME
        let got = source(&file, wt, few, SOURCE_LIMIT, None, &AtomicBool::new(false)).unwrap();
        assert_eq!((got.vars, runs()), (map(&[("N", "1")]), 1));
        std::fs::remove_file(wt.join("runs")).unwrap();
        assert_eq!((run(&file, wt).unwrap(), runs()), (map(&[("N", "1")]), 2));
    }

    #[test]
    fn assigned_and_exported_variables_only() {
        let tmp = TempDir::new("envfile");
        let wt = tmp.path();
        std::fs::write(wt.join("lf.env"), "export PATH=\"/tools/bin:$PATH\"\nPLAIN=1\nKEEP=same\ncd /\nexport SPACED='a b'\n").unwrap();
        let got = run(&resolve("lf.env", wt, None), wt).unwrap();
        let want = BTreeMap::from([
            ("KEEP".to_string(), "same".to_string()),
            ("PATH".to_string(), "/tools/bin:/usr/bin:/bin".to_string()),
            ("PLAIN".to_string(), "1".to_string()),
            ("SPACED".to_string(), "a b".to_string()),
        ]);
        assert_eq!(got, want);
    }

    #[test]
    fn missing_and_failing_files() {
        let tmp = TempDir::new("envfile2");
        let wt = tmp.path();
        assert!(matches!(run(&wt.join("nope.env"), wt), Err(EnvFileError::Missing(_))));
        std::fs::write(wt.join("bad.env"), "echo broken >&2\nfalse\n").unwrap();
        match run(&wt.join("bad.env"), wt) {
            Err(EnvFileError::Failed { path, status }) => {
                assert_eq!((path, status.as_str()), (wt.join("bad.env"), "exit status: 1"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn printed_output_is_not_a_variable() {
        let tmp = TempDir::new("envfile-print");
        let wt = tmp.path();
        std::fs::write(wt.join("p.env"), "echo hello\necho X=1\nexport FOO=bar\nexport PATH=\"/t:$PATH\"\n").unwrap();
        let got = run(&wt.join("p.env"), wt).unwrap();
        let want = BTreeMap::from([("FOO".to_string(), "bar".to_string()), ("PATH".to_string(), "/t:/usr/bin:/bin".to_string())]);
        assert_eq!(got, want);
    }

    #[test]
    fn invalid_variable_names_are_errors() {
        for bad in [&b"A\nB=1\0"[..], b"A%B=1\0", b"1A=1\0", b"NOEQUALS\0", b"=1\0"] {
            assert!(parse_env0(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        assert_eq!(parse_env0(b"A_1=x=y\0_B=\0").unwrap().len(), 2);
    }

    #[test]
    fn a_file_that_replaces_path_can_be_sourced() {
        let tmp = TempDir::new("envfile-path");
        let wt = tmp.path();
        std::fs::write(wt.join("p.env"), "PATH=/nonexistent\n").unwrap();
        let got = run(&wt.join("p.env"), wt).unwrap();
        assert_eq!(got, BTreeMap::from([("PATH".to_string(), "/nonexistent".to_string())]));
    }

    #[test]
    fn error_text_carries_no_script_output() {
        let tmp = TempDir::new("envfile-secret");
        let wt = tmp.path();
        std::fs::write(wt.join("s.env"), "KEY= s3cr3t-value\n").unwrap();
        let err = run(&wt.join("s.env"), wt).unwrap_err();
        assert!(matches!(err, EnvFileError::Failed { .. }), "{err:?}");
        assert!(!format!("{err} {err:?}").contains("s3cr3t-value"), "{err:?}");
    }

    #[test]
    fn sourcing_is_stopped_at_the_limit_and_by_the_stop_flag() {
        let tmp = TempDir::new("envfile-slow");
        let wt = tmp.path();
        std::fs::write(wt.join("slow.env"), "sleep 30\n").unwrap();
        let t0 = Instant::now();
        let err = source(&wt.join("slow.env"), wt, &base(), Duration::from_millis(300), None, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(err, EnvFileError::Timeout(_)), "{err:?}");
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        let t0 = Instant::now();
        let err = source(&wt.join("slow.env"), wt, &base(), SOURCE_LIMIT, None, &AtomicBool::new(true)).unwrap_err();
        assert!(matches!(err, EnvFileError::Interrupted(_)), "{err:?}");
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_background_process_does_not_hold_sourcing() {
        let tmp = TempDir::new("envfile-bg");
        let wt = tmp.path();
        std::fs::write(wt.join("bg.env"), "sleep 30 &\nexport A=1\n").unwrap();
        let t0 = Instant::now();
        let got = run(&wt.join("bg.env"), wt).unwrap();
        assert_eq!(got, BTreeMap::from([("A".to_string(), "1".to_string())]));
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    #[test]
    fn path_resolution() {
        let wt = Path::new("/wt");
        assert_eq!(resolve("~/x.env", wt, Some(Path::new("/h"))), PathBuf::from("/h/x.env"));
        assert_eq!(resolve("cfg/x.env", wt, Some(Path::new("/h"))), PathBuf::from("/wt/cfg/x.env"));
        assert_eq!(resolve("/abs.env", wt, None), PathBuf::from("/abs.env"));
    }
}
