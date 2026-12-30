//! The state root and the build layout (contract section 2).
//!
//! ```text
//! <root>/builds/<id>/            events.jsonl driver.lock goal.md profile.toml handoff.md
//!         agents/<path>            (a copy of each agent file the profile names)
//!         script/lane/ script/helper/ script/output.log   (its lane)
//!         script-<n>/                                     (its lane from a correction on, as script/)
//!         steps/<nn>-<block>-a<attempt>/   call.json brief.md files-read.json argv.json
//!                                          handoff.md (a record step's own copy)
//!                                          stream.jsonl result.json refused.jsonl gates/<i>-<gate>.out
//!         merge/r<n>/gates/<i>-<gate>.out   (the tests of the n-th rebased commit of the merge)
//!         runs/<run id>/                   stdout.txt stderr.txt process.json receipt.json
//!                                          (a command of a lane script)
//! <root>/worktrees/<id>/
//! <root>/definitions/<key>/      definition.md inputs.json
//! ```

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Files of a build folder.
pub const EVENTS: &str = "events.jsonl";
pub const DRIVER_LOCK: &str = "driver.lock";
pub const GOAL: &str = "goal.md";
pub const PROFILE: &str = "profile.toml";
pub const HANDOFF: &str = "handoff.md";
pub const STEPS: &str = "steps";
/// The folder of the copies of agent files, each under its path in the repository.
pub const AGENTS: &str = "agents";

/// A build's copy of its lane: the lane's folder and the helper that runs it; beside them what
/// the script printed.
pub const SCRIPT_LANE: &str = "script/lane";

/// The folder of the version `version` of a build's lane, relative to the build folder, 1 being
/// the first; and in each such folder the lane's folder, the helper and the prints.
pub fn script_dir(version: u32) -> String {
    if version == 1 { "script".into() } else { format!("script-{version}") }
}
pub const LANE_DIR: &str = "lane";
pub const HELPER_DIR: &str = "helper";
pub const OUTPUT_LOG: &str = "output.log";

/// The folder of the commands of a build, and the files of each.
pub const RUNS: &str = "runs";
pub const RUN_STDOUT: &str = "stdout.txt";
pub const RUN_STDERR: &str = "stderr.txt";
pub const RUN_RECEIPT: &str = "receipt.json";
/// The process of the newest try, for a resume that finds no receipt.
pub const RUN_PROCESS: &str = "process.json";

/// The folder of the command with this run id, relative to the build folder.
pub fn run_dir(run_id: &str) -> String {
    format!("{RUNS}/{run_id}")
}

/// Files of a step folder.
/// The arguments of the step's call, canonical JSON; `step.opened` has the SHA-256.
pub const CALL: &str = "call.json";
pub const BRIEF: &str = "brief.md";
pub const FILES_READ: &str = "files-read.json";
pub const ARGV: &str = "argv.json";
pub const STREAM: &str = "stream.jsonl";
/// The runtime's standard error, kept in full beside [`STREAM`].
pub const STDERR_FILE: &str = "stderr.log";
pub const RESULT: &str = "result.json";
/// The `data` of an accepted result, in the step folder.
pub const DATA: &str = "data.json";
pub const REFUSED: &str = "refused.jsonl";
pub const GATES: &str = "gates";

/// The content of `files-read.json` in M1: not collected.
pub const FILES_READ_STUB: &str = "{\"schema\":1,\"files\":null}";

/// Why the state root could not be resolved (exit 2).
#[derive(Debug)]
pub enum RootError {
    /// `LANEFACTORY_HOME` is set but not absolute.
    HomeVarNotAbsolute(OsString),
    /// No usable `XDG_STATE_HOME` and `HOME` is unset or not absolute.
    NoHome,
    Io(PathBuf, io::Error),
}

impl fmt::Display for RootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RootError::HomeVarNotAbsolute(v) => {
                write!(f, "LANEFACTORY_HOME must be an absolute path, not {}", v.to_string_lossy())
            }
            RootError::NoHome => write!(f, "cannot find the state root: HOME is not set"),
            RootError::Io(p, e) => write!(f, "cannot create the state root {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for RootError {}

/// The state root named by the environment, not yet created: `LANEFACTORY_HOME` if set and
/// non-empty (it must be absolute), else `$XDG_STATE_HOME/lanefactory` when that is absolute,
/// else `$HOME/.local/state/lanefactory`. `get` reads one variable (injected for tests).
pub fn state_root_from_env(get: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, RootError> {
    if let Some(v) = get("LANEFACTORY_HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(&v);
        return if p.is_absolute() { Ok(p) } else { Err(RootError::HomeVarNotAbsolute(v)) };
    }
    if let Some(x) = get("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Ok(x.join("lanefactory"));
    }
    match get("HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        Some(h) => Ok(h.join(".local").join("state").join("lanefactory")),
        None => Err(RootError::NoHome),
    }
}

/// Resolves the state root once: from the environment, created if missing, canonicalised.
pub fn resolve_state_root(get: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, RootError> {
    let p = state_root_from_env(get)?;
    fs::create_dir_all(&p).map_err(|e| RootError::Io(p.clone(), e))?;
    p.canonicalize().map_err(|e| RootError::Io(p.clone(), e))
}

/// Paths under a resolved state root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn builds(&self) -> PathBuf {
        self.root.join("builds")
    }

    pub fn build(&self, id: &str) -> BuildPaths {
        BuildPaths { dir: self.builds().join(id) }
    }

    pub fn worktree(&self, id: &str) -> PathBuf {
        self.root.join("worktrees").join(id)
    }

    pub fn definition(&self, key: &str) -> PathBuf {
        self.root.join("definitions").join(key)
    }
}

/// Paths of one build folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPaths {
    pub dir: PathBuf,
}

impl BuildPaths {
    pub fn events(&self) -> PathBuf {
        self.dir.join(EVENTS)
    }
    pub fn driver_lock(&self) -> PathBuf {
        self.dir.join(DRIVER_LOCK)
    }
    pub fn goal(&self) -> PathBuf {
        self.dir.join(GOAL)
    }
    pub fn profile(&self) -> PathBuf {
        self.dir.join(PROFILE)
    }
    pub fn handoff(&self) -> PathBuf {
        self.dir.join(HANDOFF)
    }
    /// The build's copy of the agent file `path` of the repository.
    pub fn agent(&self, path: &str) -> PathBuf {
        self.dir.join(AGENTS).join(path)
    }
    /// A path named in an event relative to the build folder (`dir`, `out`, `result`, …).
    pub fn resolve(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }
}

/// The most characters of a label in a folder name.
const SAFE_MAX: usize = 100;

/// A label as it stands in a folder name: every character but letters, digits, `_` and `-`
/// is `_`, and a long one is cut. Two labels may give the same text, so a name that holds it
/// also holds the step's ordinal.
pub fn safe(label: &str) -> String {
    let keep = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    label.chars().take(SAFE_MAX).map(|c| if keep(c) { c } else { '_' }).collect()
}

/// A step folder relative to the build folder: `steps/<nn>-<block>-a<attempt>`, `nn` the
/// two-digit ordinal of the step's `step.opened` in the build, which no other step has, and
/// the label as [`safe`] gives it.
pub fn step_dir(n: u32, block: &str, attempt: u32) -> String {
    format!("{STEPS}/{n:02}-{}-a{attempt}", safe(block))
}

/// The folder of the tests of the merge's `round`-th rebased commit, relative to the build
/// folder; used as a step folder is.
pub fn merge_dir(round: usize) -> String {
    format!("merge/r{round}")
}

/// The untracked files of the build worktree before the merge's first tests, relative to the build
/// folder. It is there once tests of the merge may have run.
pub const MERGE_UNTRACKED: &str = "merge/untracked";

/// A gate output file relative to the build folder: `<step dir>/gates/<i>-<gate>.out`.
pub fn gate_out(step_dir: &str, index: u32, gate: &str) -> String {
    format!("{step_dir}/{GATES}/{index}-{gate}.out")
}

/// A gate-failure digest relative to the build folder: `<step dir>/gates/<i>-<gate>.digest.md`
/// (M2 contract section 7).
pub fn gate_digest(step_dir: &str, index: u32, gate: &str) -> String {
    format!("{step_dir}/{GATES}/{index}-{gate}.digest.md")
}

/// The report of a selected gate entry relative to the build folder:
/// `<step dir>/gates/<i>-<gate>.report.json`.
pub fn gate_report(step_dir: &str, index: u32, gate: &str) -> String {
    format!("{step_dir}/{GATES}/{index}-{gate}.report.json")
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    fs::File::open(dir)?.sync_all()
}

/// Creates `dir` (and missing parents) and syncs it, its parent and the parent of every
/// folder it created, so a step folder named by an event exists on storage before the
/// event is written (contract section 4).
pub fn create_dir_synced(dir: &Path) -> io::Result<()> {
    // The nearest ancestor that already exists; every folder entry below it is new.
    let mut existing = dir;
    while !existing.exists() {
        match existing.parent() {
            Some(p) => existing = p,
            None => break,
        }
    }
    fs::create_dir_all(dir)?;
    sync_dir(dir)?;
    let mut d = dir;
    while let Some(parent) = d.parent() {
        sync_dir(parent)?;
        if parent == existing || d == existing {
            break;
        }
        d = parent;
    }
    Ok(())
}

/// Writes `bytes` to `path` and syncs the file and its folder entry.
pub fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut f = fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_data()?;
    match path.parent() {
        Some(p) => sync_dir(p),
        None => Ok(()),
    }
}

/// Puts `bytes` at `path` whole or not at all: a file that was there stays until the new one is
/// on storage.
pub fn replace_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    write_synced(&new, bytes)?;
    rename_synced(&new, path)
}

/// Renames `from` to `to` (one file system) and syncs the folder entries of both.
pub fn rename_synced(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    for p in [to.parent(), from.parent()].into_iter().flatten() {
        sync_dir(p)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn lanefactory_home_wins_and_must_be_absolute() {
        let e = env(&[("LANEFACTORY_HOME", "/s/lanefactory-home"), ("XDG_STATE_HOME", "/x"), ("HOME", "/h")]);
        assert_eq!(state_root_from_env(e).unwrap(), PathBuf::from("/s/lanefactory-home"));
        let e = env(&[("LANEFACTORY_HOME", "rel/dir"), ("HOME", "/h")]);
        assert!(matches!(state_root_from_env(e), Err(RootError::HomeVarNotAbsolute(_))));
    }

    #[test]
    fn xdg_then_home() {
        let e = env(&[("LANEFACTORY_HOME", ""), ("XDG_STATE_HOME", "/x"), ("HOME", "/h")]);
        assert_eq!(state_root_from_env(e).unwrap(), PathBuf::from("/x/lanefactory"));
        let e = env(&[("XDG_STATE_HOME", "relative"), ("HOME", "/h")]);
        assert_eq!(state_root_from_env(e).unwrap(), PathBuf::from("/h/.local/state/lanefactory"));
        let e = env(&[]);
        assert!(matches!(state_root_from_env(e), Err(RootError::NoHome)));
    }

    #[test]
    fn resolve_creates_and_canonicalises() {
        let tmp = crate::testutil::TempDir::new("root");
        let raw = tmp.path().join("a").join("..").join("state");
        let raw_s = raw.clone().into_os_string();
        let got = resolve_state_root(|k| (k == "LANEFACTORY_HOME").then(|| raw_s.clone())).unwrap();
        assert!(got.is_dir());
        assert_eq!(got, tmp.path().canonicalize().unwrap().join("state"));
    }

    #[test]
    fn names() {
        assert_eq!(step_dir(1, "setup", 1), "steps/01-setup-a1");
        assert_eq!(step_dir(12, "implement", 3), "steps/12-implement-a3");
        assert_eq!(step_dir(3, "app/fix.b_1-X", 1), "steps/03-app_fix_b_1-X-a1");
        assert_ne!(step_dir(3, "a.b", 1), step_dir(4, "a_b", 1), "the ordinal keeps equal texts apart");
        assert_eq!(safe(&"é/".repeat(400)), "_".repeat(SAFE_MAX));
        assert_eq!(gate_out("steps/03-verify-a1", 0, "tests"), "steps/03-verify-a1/gates/0-tests.out");
        let l = Layout::new("/r");
        assert_eq!(l.build("x-1").events(), PathBuf::from("/r/builds/x-1/events.jsonl"));
        assert_eq!(l.worktree("x-1"), PathBuf::from("/r/worktrees/x-1"));
        assert_eq!(l.definition("k"), PathBuf::from("/r/definitions/k"));
    }
}
