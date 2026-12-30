//! The `setup` block (contract sections 2 and 7): the build's worktree on branch `lanefactory/<id>` at the base commit, the
//! environment file sourced (`envfile`), the runtimes looked up when the file decides `PATH`, the
//! login of a runtime that has a check for it, and the definition snapshot of every class with
//! a model and every reviewer. The result is the [`BuildEnv`] the build's sessions and gates
//! start from; it lives in driver memory only.
//!
//! Every process setup waits on (git, the sourcing shell, a login check) runs in its own process group
//! and is stopped by the stop flag; the definition files are written to their end.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::cpus;
use crate::definition;
use crate::envfile::{self, EnvFileError};
use crate::gate;
use crate::gitlock;
use crate::launch::BuildEnv;
use crate::layout::Layout;
use crate::profile::{self, Classes, Profile, RuntimeLookup};
use crate::repo::{Repo, RepoError};
use crate::runtime::RuntimeId;
use crate::session::{self, Ended, SessionOptions};

/// What setup works from: the facts `start-build` read before the build was created.
pub struct SetupInput<'a> {
    pub layout: &'a Layout,
    pub repo: &'a Repo,
    pub build_id: &'a str,
    pub base: &'a str,
    pub profile: &'a Profile,
    pub classes: &'a Classes,
    /// The environment file in force (the machine config's, else the profile's).
    pub env_file: Option<&'a str>,
    /// `start-build`'s runtime check.
    pub runtime: &'a RuntimeLookup,
    /// `.lanefactory/primer.md` at the base commit.
    pub primer: Option<&'a [u8]>,
    /// The file map of the base commit.
    pub file_map: &'a str,
    /// The `lanefactory` executable.
    pub tool_exe: &'a Path,
    /// The driver's whole environment (the sourcing shell starts from its allowed part).
    pub driver_env: &'a [(OsString, OsString)],
    /// The time limit of the sourcing and of each login check ([`envfile::SOURCE_LIMIT`]).
    pub source_limit: Duration,
    /// An earlier try of this build's setup did not finish: what it left
    /// is taken back first.
    pub again: bool,
}

/// How setup ended.
#[derive(Debug)]
pub enum SetupEnd {
    /// Everything is in place.
    Ok(Box<BuildEnv>),
    /// `setup` closes `failed` with this reason (one line; never a value of the file).
    Failed(String),
    /// The stop flag ended a process setup waited on.
    Interrupted,
}

fn var<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsString> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// Sources the environment file in force in `worktree`, from the allowed part of `driver_env`
/// and the variables of [`cpus::server_env`], on at most `max_cpus` CPUs. The result is
/// what sessions and gates get: the file's variables, and those of `server_env` it does not set
/// (without a file these alone). The error is the [`SetupEnd`] setup ends with
/// (`Failed` or `Interrupted`); `resume-build` sources the file again the same way.
pub fn source_env_file(
    env_file: Option<&str>,
    worktree: &Path,
    driver_env: &[(OsString, OsString)],
    limit: Duration,
    max_cpus: u32,
    stop: &AtomicBool,
) -> Result<BTreeMap<String, String>, SetupEnd> {
    let mut vars: BTreeMap<String, String> = cpus::server_env(max_cpus, |k| var(driver_env, k).cloned()).into_iter().collect();
    let Some(value) = env_file else { return Ok(vars) };
    let home = var(driver_env, "HOME").map(PathBuf::from);
    let file = envfile::resolve(value, worktree, home.as_deref());
    let mut base = gate::filter_env(driver_env.iter().cloned());
    base.extend(vars.iter().map(|(k, v)| (k.into(), v.into())));
    match envfile::source(&file, worktree, &base, limit, Some(max_cpus), stop) {
        Ok(sourced) => {
            if let Some(e) = sourced.second_pass {
                eprintln!("lanefactory: setup: second sourcing: {e}; a variable it exports with an unchanged value is not passed on");
            }
            vars.extend(sourced.vars);
            Ok(vars)
        }
        Err(EnvFileError::Interrupted(_)) => Err(SetupEnd::Interrupted),
        Err(e) => {
            // The file and the status only: the file's own output may hold a value.
            if matches!(e, EnvFileError::Failed { .. }) {
                eprintln!("lanefactory: setup: {e}");
            }
            Err(SetupEnd::Failed(e.to_string()))
        }
    }
}

/// The executables of the runtimes `needed`: found by `start-build`'s check, or
/// looked up on the environment file's `PATH`, else the driver's.
fn find_runtimes(
    runtime: &RuntimeLookup,
    needed: &BTreeSet<RuntimeId>,
    env_extra: &BTreeMap<String, String>,
    driver_env: &[(OsString, OsString)],
) -> Result<BTreeMap<RuntimeId, PathBuf>, String> {
    match runtime {
        RuntimeLookup::Found(found) => Ok(found.clone()),
        RuntimeLookup::InSetup => profile::preflight_all(needed, runtime_path(env_extra, driver_env).as_deref()),
    }
}

/// The `PATH` runtimes are looked up on: the environment file's, else the driver's.
pub fn runtime_path(env_extra: &BTreeMap<String, String>, driver_env: &[(OsString, OsString)]) -> Option<OsString> {
    env_extra.get("PATH").map(OsString::from).or_else(|| var(driver_env, "PATH").cloned())
}

/// Runs the login check of every runtime in use that has one, in `worktree` and in the
/// environment its sessions get. The error is the [`SetupEnd`] setup ends with.
fn check_logins(
    runtimes: &BTreeMap<RuntimeId, PathBuf>,
    worktree: &Path,
    env_extra: &BTreeMap<String, String>,
    driver_env: &[(OsString, OsString)],
    limit: Duration,
    stop: &AtomicBool,
) -> Result<(), SetupEnd> {
    for (runtime, exe) in runtimes {
        let Some(mut cmd) = runtime.login_check(exe, env_extra, |k| var(driver_env, k).cloned()) else { continue };
        cmd.current_dir(worktree).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        session::terminate_with_parent(&mut cmd);
        let failed = |e: std::io::Error| SetupEnd::Failed(format!("cannot run {}: {e}", exe.display()));
        let mut child = cmd.spawn().map_err(failed)?;
        let opts = SessionOptions { timeout: limit, ..SessionOptions::new(0, "") };
        match session::wait_with(&mut child, &opts, stop, gate::exited, || None, || false).map_err(failed)? {
            (Ended::Stopped, _) => return Err(SetupEnd::Interrupted),
            (Ended::Exited, status) if status.success() => {}
            (Ended::Timeout, _) => return Err(SetupEnd::Failed(format!("{runtime} login check did not end within its time limit"))),
            (Ended::Exited, status) if let Some(n) = status.signal() => {
                return Err(SetupEnd::Failed(format!("{runtime} login check was ended by signal {n}")));
            }
            _ => return Err(SetupEnd::Failed(format!("{runtime} is not logged in"))),
        }
    }
    Ok(())
}

/// Runs setup.
pub fn run(input: &SetupInput<'_>, stop: &AtomicBool) -> SetupEnd {
    let worktree = input.layout.worktree(input.build_id);
    let branch = format!("lanefactory/{}", input.build_id);
    if let Some(parent) = worktree.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return SetupEnd::Failed(format!("cannot create {}: {e}", parent.display()));
    }
    // The build ends with this failure, so no resume goes on from it.
    let git_failed = |e: RepoError| {
        let kept = gitlock::shared_of(&input.repo.common_dir, &branch);
        SetupEnd::Failed(gitlock::with_notes(&e.to_string(), &kept, "start the build anew with lanefactory start-build"))
    };
    if input.again
        && let Err(e) = input.repo.worktree_undo(&branch, &worktree, input.base)
    {
        return git_failed(e);
    }
    match input.repo.worktree_add(&branch, &worktree, input.base, stop) {
        Ok(Some(())) => {}
        Ok(None) => return SetupEnd::Interrupted,
        Err(e) => return git_failed(e),
    }

    let env_extra = match source_env_file(input.env_file, &worktree, input.driver_env, input.source_limit, input.profile.max_cpus, stop) {
        Ok(vars) => vars,
        Err(end) => return end,
    };
    let runtimes = match find_runtimes(input.runtime, &input.classes.runtimes_defined(), &env_extra, input.driver_env) {
        Ok(p) => p,
        Err(why) => return SetupEnd::Failed(why),
    };
    if let Err(end) = check_logins(&runtimes, &worktree, &env_extra, input.driver_env, input.source_limit, stop) {
        return end;
    }
    let git_dirs = match input.repo.git_dirs(&worktree) {
        Ok(dirs) => dirs,
        Err(e) => return git_failed(e),
    };

    let mut definitions = BTreeMap::new();
    for (key, (class, spec)) in input.classes.definitions_of_all() {
        let Some(spec) = spec else {
            return SetupEnd::Failed(format!("unknown class {class}"));
        };
        match definition::ensure(input.layout, spec.runtime.as_str(), class, input.primer, input.file_map) {
            Ok(def) => {
                definitions.insert(key, def);
            }
            Err(e) => return SetupEnd::Failed(e.to_string()),
        }
    }

    SetupEnd::Ok(Box::new(BuildEnv {
        layout: input.layout.clone(),
        build_id: input.build_id.to_string(),
        tool_exe: input.tool_exe.to_path_buf(),
        runtimes,
        profile: input.profile.clone(),
        classes: input.classes.clone(),
        definitions,
        env_extra,
        worktree,
        git_dirs,
        extra_args: vec![],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::os::unix::fs::PermissionsExt;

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

    struct Bed {
        tmp: TempDir,
        repo: Repo,
        base: String,
        layout: Layout,
        profile: Profile,
        classes: Classes,
    }

    fn bed(tag: &str, env_file_line: &str) -> Bed {
        let tmp = TempDir::new(tag);
        let dir = tmp.path().join("repo");
        std::fs::create_dir_all(dir.join(".lanefactory")).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("env.sh"), "export FROM_FILE=1\nexport PATH=\"$PWD/bin:$PATH\"\n").unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let exe = dir.join("bin/claude");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "one"]);
        let base = git(&dir, &["rev-parse", "HEAD"]);
        let profile = Profile::parse(format!("schema = 1\nlane = \"skeleton\"\n{env_file_line}[[tests]]\nrun = [\"true\"]\n").as_bytes()).unwrap();
        let classes = Classes::resolve(&profile, &Default::default()).unwrap();
        let layout = Layout::new(tmp.path().join("state"));
        Bed { repo: Repo::discover(&dir).unwrap(), base, layout, profile, classes, tmp }
    }

    fn input<'a>(b: &'a Bed, runtime: &'a RuntimeLookup, driver_env: &'a [(OsString, OsString)], primer: Option<&'a [u8]>) -> SetupInput<'a> {
        SetupInput {
            layout: &b.layout,
            repo: &b.repo,
            build_id: "b-20261219",
            base: &b.base,
            profile: &b.profile,
            classes: &b.classes,
            env_file: b.profile.env_file.as_deref(),
            runtime,
            primer,
            file_map: "env.sh\n",
            tool_exe: Path::new("/opt/lanefactory"),
            driver_env,
            source_limit: envfile::SOURCE_LIMIT,
            again: false,
        }
    }

    fn driver_env() -> Vec<(OsString, OsString)> {
        vec![("PATH".into(), "/usr/bin:/bin".into()), ("HOME".into(), "/nonexistent-home".into()), ("SECRET".into(), "x".into())]
    }

    #[test]
    fn worktree_environment_file_runtime_on_its_path_and_definitions() {
        let b = bed("setup-ok", "env_file = \"env.sh\"\n");
        let env = driver_env();
        let end = run(&input(&b, &RuntimeLookup::InSetup, &env, None), &AtomicBool::new(false));
        let SetupEnd::Ok(e) = end else { panic!("{end:?}") };
        let wt = b.layout.worktree("b-20261219");
        assert_eq!(e.worktree, wt);
        let common = b.repo.common_dir.clone();
        assert_eq!(e.git_dirs, [common.clone(), common.join("worktrees/b-20261219")]);
        assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "lanefactory/b-20261219");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), b.base);
        assert_eq!(e.env_extra["FROM_FILE"], "1");
        assert!(!e.env_extra.contains_key("SECRET"), "the shell starts from the allowed variables");
        assert_eq!(e.runtimes, BTreeMap::from([(RuntimeId::ClaudeCode, wt.join("bin/claude"))]), "found on the file's PATH");
        assert_eq!(e.definitions.keys().collect::<Vec<_>>(), ["author", "reviewer", "scout", "worker"]);
        let key = &e.definitions["worker"].key;
        assert_eq!(*key, definition::key("claude-code", "worker", crate::texts::SHARED_RULES, b"", "env.sh\n"));
        assert!(b.layout.definition(key).join("definition.md").is_file());
    }

    #[test]
    fn failures_close_setup_with_a_reason() {
        // The runtime is not on the file's PATH (nor on the driver's).
        let b = bed("setup-noruntime", "env_file = \"env.sh\"\n");
        std::fs::remove_file(b.repo.toplevel.join("bin/claude")).unwrap();
        git(&b.repo.toplevel, &["commit", "-q", "-am", "drop"]);
        let base = git(&b.repo.toplevel, &["rev-parse", "HEAD"]);
        let b = Bed { base, ..b };
        let env = driver_env();
        match run(&input(&b, &RuntimeLookup::InSetup, &env, None), &AtomicBool::new(false)) {
            SetupEnd::Failed(why) => assert_eq!(why, "runtime claude not found on PATH"),
            other => panic!("{other:?}"),
        }

        // A missing environment file; a primer over its cap.
        let b = bed("setup-nofile", "env_file = \"missing.sh\"\n");
        match run(&input(&b, &RuntimeLookup::InSetup, &env, None), &AtomicBool::new(false)) {
            SetupEnd::Failed(why) => assert!(why.contains("missing.sh") && why.contains("does not exist"), "{why}"),
            other => panic!("{other:?}"),
        }
        let b = bed("setup-primer", "");
        let big = vec![b'x'; definition::PRIMER_CAP + 1];
        let found = RuntimeLookup::Found(BTreeMap::from([(RuntimeId::ClaudeCode, "/opt/claude".into())]));
        match run(&input(&b, &found, &env, Some(&big)), &AtomicBool::new(false)) {
            SetupEnd::Failed(why) => assert!(why.contains("more than its limit"), "{why}"),
            other => panic!("{other:?}"),
        }
        // The branch exists already (a second setup for the same id).
        match run(&input(&b, &found, &env, None), &AtomicBool::new(false)) {
            SetupEnd::Failed(why) => assert!(why.starts_with("git failed: git worktree add"), "{why}"),
            other => panic!("{other:?}"),
        }
        // Unless this is that build's setup again.
        let again = SetupInput { again: true, ..input(&b, &found, &env, None) };
        assert!(matches!(run(&again, &AtomicBool::new(false)), SetupEnd::Ok(_)));
    }

    /// The variables that keep build servers out: there with a file and without one, seen by the
    /// file while it runs, and the file's own value wins as it stands.
    #[test]
    fn the_server_variables_and_the_environment_file() {
        const NO_DAEMON: &str = "-Dorg.gradle.daemon=false";
        let tmp = TempDir::new("setup-servers");
        let mut driver = driver_env();
        driver.push(("GRADLE_OPTS".into(), "-Xmx1g".into()));
        let of = |file: Option<&str>| {
            if let Some(text) = file {
                std::fs::write(tmp.path().join("f.env"), text).unwrap();
            }
            source_env_file(file.map(|_| "f.env"), tmp.path(), &driver, envfile::SOURCE_LIMIT, 1, &AtomicBool::new(false)).unwrap()
        };
        let own = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            let gradle = format!("-Xmx1g {NO_DAEMON}");
            let defaults =
                [("MSBUILDDISABLENODEREUSE", "1"), ("UseSharedCompilation", "false"), ("GRADLE_OPTS", gradle.as_str()), ("PYTEST_XDIST_AUTO_NUM_WORKERS", "1")];
            defaults.iter().chain(pairs).map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        assert_eq!(of(None), own(&[]));
        assert_eq!(of(Some("A=1\n")), own(&[("A", "1")]));
        for (k, v) in [
            ("MSBUILDDISABLENODEREUSE", "0"),
            ("UseSharedCompilation", "true"),
            ("GRADLE_OPTS", "-Xmx2g"),
            ("GRADLE_OPTS", ""),
            ("PYTEST_XDIST_AUTO_NUM_WORKERS", "3"),
        ] {
            assert_eq!(of(Some(&format!("export {k}={v}\n"))), own(&[(k, v)]));
        }
        // What the file starts sees them each time it is sourced; TZ asks for a second time.
        driver.push(("TZ".into(), "UTC".into()));
        std::fs::write(tmp.path().join("f.env"), "printenv MSBUILDDISABLENODEREUSE GRADLE_OPTS >> seen\n").unwrap();
        source_env_file(Some("f.env"), tmp.path(), &driver, envfile::SOURCE_LIMIT, 1, &AtomicBool::new(false)).unwrap();
        let seen = std::fs::read_to_string(tmp.path().join("seen")).unwrap();
        assert_eq!(seen, format!("1\n-Xmx1g {NO_DAEMON}\n").repeat(2));
    }

    /// The login check runs in the session's environment and worktree; a failure, a check
    /// that does not end, one ended by a signal and the stop flag each end it, the first three
    /// with their own reason.
    #[test]
    fn the_login_check() {
        let tmp = TempDir::new("setup-login");
        let exe = tmp.path().join("codex");
        let script = "#!/bin/sh\n[ \"$*\" = 'login status' ] || exit 9\n[ -z \"$SECRET\" ] || exit 9\n\
                      [ \"$PWD\" = \"$WANT\" ] || exit 9\nsleep \"$NAP\"\n\
                      [ \"$CODEX_HOME\" != kill ] || kill -9 $$\nexit \"$CODEX_HOME\"\n";
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let check = |codex_home: &str, nap: &str, limit: u64, stop: bool| {
            let mut driver = driver_env();
            driver.push(("CODEX_HOME".into(), codex_home.into()));
            let extra = BTreeMap::from([("WANT".to_string(), cwd.to_str().unwrap().to_string()), ("NAP".to_string(), nap.to_string())]);
            let runtimes = BTreeMap::from([(RuntimeId::ClaudeCode, "/nonexistent".into()), (RuntimeId::Codex, exe.clone())]);
            check_logins(&runtimes, &cwd, &extra, &driver, Duration::from_millis(limit), &AtomicBool::new(stop))
        };
        assert!(check("0", "0", 20_000, false).is_ok());
        let rows = [
            ("1", "0", 20_000, "codex is not logged in"),
            ("0", "30", 200, "codex login check did not end within its time limit"),
            ("kill", "0", 20_000, "codex login check was ended by signal 9"),
        ];
        for (home, nap, limit, want) in rows {
            match check(home, nap, limit, false) {
                Err(SetupEnd::Failed(why)) => assert_eq!(why, want),
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(check("0", "30", 20_000, true), Err(SetupEnd::Interrupted)));
    }

    #[test]
    fn a_set_stop_flag_interrupts() {
        let b = bed("setup-stop", "");
        let env = driver_env();
        let found = RuntimeLookup::Found(BTreeMap::from([(RuntimeId::ClaudeCode, "/opt/claude".into())]));
        assert!(matches!(run(&input(&b, &found, &env, None), &AtomicBool::new(true)), SetupEnd::Interrupted));
        let _ = &b.tmp;
    }
}
