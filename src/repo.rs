//! Facts about the repository of the current directory (contract section 1): its identity
//! (the canonical path of the git common directory), the target branch and base commit, a
//! file at the base commit, the tracked file list, the root commit, the build's worktree
//! (stop-aware) and the executable lookup on a `PATH`. Every git query goes
//! through [`crate::util::git_command`].

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::Duration;

use crate::gate::{Gated, KILL_GRACE, POLL, exited, reap_group, stop_group};
use crate::util::git_command;

/// Why the repository facts could not be read (exit 2 for the commands).
#[derive(Debug)]
pub enum RepoError {
    /// The directory is not inside a git work tree.
    NotARepo,
    /// HEAD is detached and no `--target` was given.
    Detached,
    /// `--target` names no local branch.
    NoBranch(String),
    /// The branch has no commit yet.
    NoCommit(String),
    /// git could not be run or failed unexpectedly.
    Git(String),
}

impl fmt::Display for RepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RepoError::NotARepo => write!(f, "not inside a git repository"),
            RepoError::Detached => write!(f, "HEAD is detached; name the target branch with --target"),
            RepoError::NoBranch(b) => write!(f, "no local branch {b}"),
            RepoError::NoCommit(b) => write!(f, "branch {b} has no commit"),
            RepoError::Git(m) => write!(f, "git failed: {m}"),
        }
    }
}

impl std::error::Error for RepoError {}

fn run(cwd: &Path, args: &[&str]) -> Result<Output, RepoError> {
    git_command(cwd).args(args).stdin(Stdio::null()).output().map_err(|e| RepoError::Git(format!("cannot run git: {e}")))
}

fn first_line(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    s.lines().next().unwrap_or("").trim().to_string()
}

fn failed(args: &[&str], out: &Output) -> RepoError {
    RepoError::Git(format!("git {}: {}", args.join(" "), first_line(&out.stderr)))
}

/// The repository of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The top-level folder of the work tree the directory is in (canonical).
    pub toplevel: PathBuf,
    /// The git common directory (canonical): the repository's identity.
    pub common_dir: PathBuf,
}

impl Repo {
    /// The repository of `cwd`: `git rev-parse --show-toplevel --git-common-dir`. A
    /// directory outside a work tree (a bare repository included) is not a repository.
    pub fn discover(cwd: &Path) -> Result<Repo, RepoError> {
        let args = ["rev-parse", "--show-toplevel", "--git-common-dir"];
        let out = run(cwd, &args)?;
        if !out.status.success() {
            return Err(RepoError::NotARepo);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = text.lines();
        let (Some(top), Some(common)) = (lines.next(), lines.next()) else {
            return Err(RepoError::NotARepo);
        };
        let canon = |p: PathBuf| p.canonicalize().map_err(|e| RepoError::Git(format!("{}: {e}", p.display())));
        let toplevel = canon(PathBuf::from(top))?;
        let common = PathBuf::from(common);
        let common_dir = canon(if common.is_absolute() { common } else { cwd.join(common) })?;
        Ok(Repo { toplevel, common_dir })
    }

    /// The repository's identity as `repo` in `build.created.repos` records it.
    pub fn id(&self) -> String {
        self.common_dir.to_string_lossy().into_owned()
    }

    /// The git folders a commit in `worktree`, a work tree of this repository, writes to: the
    /// common directory and the worktree's own git directory (`git rev-parse
    /// --absolute-git-dir`), absolute.
    pub fn git_dirs(&self, worktree: &Path) -> Result<Vec<PathBuf>, RepoError> {
        let args = ["rev-parse", "--absolute-git-dir"];
        let out = run(worktree, &args)?;
        if !out.status.success() {
            return Err(failed(&args, &out));
        }
        Ok(vec![self.common_dir.clone(), PathBuf::from(first_line(&out.stdout))])
    }

    /// The current branch, `None` when HEAD is detached.
    pub fn current_branch(&self) -> Result<Option<String>, RepoError> {
        let args = ["symbolic-ref", "--quiet", "--short", "HEAD"];
        let out = run(&self.toplevel, &args)?;
        match out.status.code() {
            Some(0) => Ok(Some(first_line(&out.stdout))),
            Some(1) => Ok(None),
            _ => Err(failed(&args, &out)),
        }
    }

    /// The commit a local branch points at; `None` when the branch does not exist or has
    /// no commit.
    fn branch_commit(&self, branch: &str) -> Result<Option<String>, RepoError> {
        let rev = format!("refs/heads/{branch}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", rev.as_str()];
        let out = run(&self.toplevel, &args)?;
        match out.status.code() {
            Some(0) => Ok(Some(first_line(&out.stdout))),
            Some(1) => Ok(None),
            _ => Err(failed(&args, &out)),
        }
    }

    /// The target branch (`target`, else the current branch) and its commit, the base.
    pub fn target_and_base(&self, target: Option<&str>) -> Result<(String, String), RepoError> {
        let branch = match target {
            Some(t) => t.to_string(),
            None => self.current_branch()?.ok_or(RepoError::Detached)?,
        };
        let exists = {
            let r = format!("refs/heads/{branch}");
            let out = run(&self.toplevel, &["show-ref", "--verify", "--quiet", r.as_str()])?;
            out.status.success()
        };
        match self.branch_commit(&branch)? {
            Some(c) => Ok((branch, c)),
            None if exists || target.is_none() => Err(RepoError::NoCommit(branch)),
            None => Err(RepoError::NoBranch(branch)),
        }
    }

    /// The bytes of `path` at `commit`; `None` when the commit has no such path.
    pub fn show_at(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>, RepoError> {
        let spec = format!("{commit}:{path}");
        let args = ["rev-parse", "--verify", "--quiet", spec.as_str()];
        let out = run(&self.toplevel, &args)?;
        if !out.status.success() {
            return Ok(None);
        }
        self.blob(&first_line(&out.stdout)).map(Some)
    }

    /// The repository's root commit as seen from `commit` (`git rev-list --max-parents=0`;
    /// with several roots the last listed): the fingerprint `build.created` records.
    pub fn root_commit(&self, commit: &str) -> Result<String, RepoError> {
        let args = ["rev-list", "--max-parents=0", commit];
        let out = run(&self.toplevel, &args)?;
        if !out.status.success() {
            return Err(failed(&args, &out));
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .map(str::to_string)
            .ok_or_else(|| RepoError::Git(format!("git {}: no root commit", args.join(" "))))
    }

    /// `git worktree add -b <branch> <path> <base>`, stop-aware ([`run_stoppable`]): checkout
    /// filters and hooks may run for long. `Ok(None)` when `stop` ended it.
    pub fn worktree_add(&self, branch: &str, path: &Path, base: &str, stop: &AtomicBool) -> Result<Option<()>, RepoError> {
        let args = [OsStr::new("worktree"), OsStr::new("add"), OsStr::new("-b"), OsStr::new(branch), path.as_os_str(), OsStr::new(base)];
        let out = match run_stoppable(&self.toplevel, &args, stop).map_err(|e| RepoError::Git(format!("cannot run git: {e}")))? {
            Gated::Done(out) => out,
            Gated::Interrupted => return Ok(None),
        };
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr);
            let line = why.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Preparing")).unwrap_or("");
            return Err(RepoError::Git(format!("git worktree add ({}): {line}", out.status)));
        }
        Ok(Some(()))
    }

    /// Takes back what a [`Repo::worktree_add`] that did not end, or a setup that did not
    /// finish after it, left: the folder `path`, git's record of it and `branch`. No session
    /// has run there. A branch that is not at `base` is somebody's work: an error, and nothing
    /// is touched.
    pub fn worktree_undo(&self, branch: &str, path: &Path, base: &str) -> Result<(), RepoError> {
        let name = format!("refs/heads/{branch}");
        let tip = run(&self.toplevel, &["rev-parse", "--verify", "--quiet", &name])?;
        let tip = tip.status.success().then(|| String::from_utf8_lossy(&tip.stdout).trim().to_string());
        if tip.as_deref().is_some_and(|t| t != base) {
            return Err(RepoError::Git(format!("the branch {branch} is no longer at the base commit")));
        }
        match std::fs::remove_dir_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(RepoError::Git(format!("cannot remove {}: {e}", path.display())));
            }
            _ => {}
        }
        // This one record only: `git worktree prune` would also drop the worktrees of others whose
        // folder is away for now. Forced twice: a killed `worktree add` leaves its record locked.
        if let Some(record) = self.worktree_record(path)? {
            let args = ["worktree", "remove", "--force", "--force", record.as_str()];
            let out = run(&self.toplevel, &args)?;
            if !out.status.success() {
                return Err(failed(&args, &out));
            }
        }
        if tip.is_some() {
            let args = ["update-ref", "-d", &name, base];
            let out = run(&self.toplevel, &args)?;
            if !out.status.success() {
                return Err(failed(&args, &out));
            }
        }
        Ok(())
    }

    /// The path under which git has a record of the linked worktree `path`, whether or not the
    /// folder exists.
    fn worktree_record(&self, path: &Path) -> Result<Option<String>, RepoError> {
        let args = ["worktree", "list", "--porcelain"];
        let out = run(&self.toplevel, &args)?;
        if !out.status.success() {
            return Err(failed(&args, &out));
        }
        let real = path.parent().and_then(|p| p.canonicalize().ok()).zip(path.file_name()).map(|(p, name)| p.join(name));
        let text = String::from_utf8_lossy(&out.stdout);
        let mut listed = text.lines().filter_map(|l| l.strip_prefix("worktree "));
        Ok(listed.find(|l| Path::new(l) == path || real.as_deref() == Some(Path::new(l))).map(str::to_string))
    }

    /// The paths tracked at `commit` (`git ls-tree -r --name-only -z`), in git's order.
    /// A path that is not UTF-8 is converted lossily.
    pub fn tracked_files(&self, commit: &str) -> Result<Vec<String>, RepoError> {
        let args = ["ls-tree", "-r", "--name-only", "-z", commit];
        let out = run(&self.toplevel, &args)?;
        if !out.status.success() {
            return Err(failed(&args, &out));
        }
        Ok(out.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
    }
}

/// A file of a commit's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    /// `100644`, `100755`, `120000` (a symlink) or `160000` (a submodule).
    pub mode: String,
    pub oid: String,
    /// None for a submodule.
    pub size: Option<u64>,
    /// Relative to the folder asked for.
    pub path: String,
}

impl Repo {
    /// The files below the folder `dir` at `commit`, in git's order; none when there is no such
    /// folder.
    pub fn tree(&self, commit: &str, dir: &str) -> Result<Vec<TreeFile>, RepoError> {
        let prefix = format!("{dir}/");
        let args = ["ls-tree", "-r", "-l", "-z", "--full-tree", commit, "--", prefix.as_str()];
        let out = run(&self.toplevel, &args)?;
        if !out.status.success() {
            return Err(failed(&args, &out));
        }
        let odd = || RepoError::Git(format!("git ls-tree: an entry of {dir} that cannot be read"));
        let entry = |line: &[u8]| -> Result<TreeFile, RepoError> {
            let line = std::str::from_utf8(line).map_err(|_| RepoError::Git(format!("{dir} holds a file whose name is not UTF-8")))?;
            let (facts, path) = line.split_once('\t').ok_or_else(odd)?;
            let facts: Vec<&str> = facts.split_whitespace().collect();
            let [mode, _, oid, size] = facts[..] else { return Err(odd()) };
            let path = path.strip_prefix(&prefix).ok_or_else(odd)?.to_string();
            Ok(TreeFile { mode: mode.into(), oid: oid.into(), size: size.parse().ok(), path })
        };
        out.stdout.split(|&b| b == 0).filter(|l| !l.is_empty()).map(entry).collect()
    }

    /// The bytes of the blob `oid`.
    pub fn blob(&self, oid: &str) -> Result<Vec<u8>, RepoError> {
        let args = ["cat-file", "blob", oid];
        let out = run(&self.toplevel, &args)?;
        if out.status.success() { Ok(out.stdout) } else { Err(failed(&args, &out)) }
    }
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

/// How long the output pipes may stay open after the git process group is gone (only a
/// process that left the group can hold them).
const PIPE_GRACE: Duration = Duration::from_secs(5);

/// Runs git (through [`git_command`]) in its own process group with stdin closed and its
/// output captured, like a gate: once `stop` is set the group is stopped
/// (TERM, 5 s, KILL) and the run gives [`Gated::Interrupted`]; when git exits, whatever is
/// left of its group (a hook's background process) is killed.
pub fn run_stoppable(cwd: &Path, args: &[&OsStr], stop: &AtomicBool) -> io::Result<Gated<Output>> {
    run_group(cwd, args, stop, None)
}

/// [`run_stoppable`] for the commands of the automatic merge (M2.1 merge mechanics step
/// 11): also sent SIGTERM when the spawning thread dies (Linux parent-death signal, as a
/// gate) and stopped (TERM, 5 s, KILL) after `limit`, which is then an error of kind
/// `TimedOut`.
pub fn run_limited(cwd: &Path, args: &[&OsStr], stop: &AtomicBool, limit: Duration) -> io::Result<Gated<Output>> {
    run_group(cwd, args, stop, Some(limit))
}

fn run_group(cwd: &Path, args: &[&OsStr], stop: &AtomicBool, limit: Option<Duration>) -> io::Result<Gated<Output>> {
    let mut cmd = git_command(cwd);
    cmd.args(args);
    run_captured(cmd, stop, limit)
}

/// Runs `cmd` in its own process group with stdin closed and its output captured, until it
/// ends, `stop` is set or `limit` is over, as [`run_limited`] says of git.
pub fn run_captured(mut cmd: Command, stop: &AtomicBool, limit: Option<Duration>) -> io::Result<Gated<Output>> {
    if stop.load(Ordering::SeqCst) {
        return Ok(Gated::Interrupted);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    if limit.is_some() {
        crate::session::terminate_with_parent(&mut cmd);
    }
    let mut child = cmd.spawn()?;
    let deadline = limit.and_then(|l| std::time::Instant::now().checked_add(l));
    let stdout = read_on_thread(child.stdout.take().expect("piped"));
    let stderr = read_on_thread(child.stderr.take().expect("piped"));
    let status = loop {
        match exited(&child) {
            Ok(true) => break reap_group(&mut child)?,
            Ok(false) => {}
            Err(e) => {
                let _ = stop_group(&mut child, KILL_GRACE);
                return Err(e);
            }
        }
        if stop.load(Ordering::SeqCst) {
            stop_group(&mut child, KILL_GRACE)?;
            return Ok(Gated::Interrupted);
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            stop_group(&mut child, KILL_GRACE)?;
            let secs = limit.unwrap_or_default().as_secs_f64();
            return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{} did not finish within {secs} s", cmd.get_program().display())));
        }
        sleep(POLL);
    };
    let collect = |rx: mpsc::Receiver<io::Result<Vec<u8>>>| match rx.recv_timeout(PIPE_GRACE) {
        Ok(r) => r,
        Err(_) => Err(io::Error::other("its output stayed open after it exited")),
    };
    let stdout = collect(stdout)?;
    let stderr = collect(stderr)?;
    Ok(Gated::Done(Output { status, stdout, stderr }))
}

fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The first `<dir>/<name>` on `path` that is a regular file with an execute bit, as an
/// absolute path. Empty and relative entries of `path` are skipped; a `name` holding `/`
/// is never looked up.
pub fn find_on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    std::env::split_paths(path).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| is_executable_file(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn repo_with_commit(tmp: &TempDir) -> (PathBuf, String) {
        let dir = tmp.path().join("work");
        std::fs::create_dir_all(dir.join(".lanefactory")).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join(".lanefactory/profile.toml"), "schema = 1\n").unwrap();
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "one"]);
        let c = git(&dir, &["rev-parse", "HEAD"]);
        (dir, c)
    }

    #[test]
    fn a_folder_of_a_commit_is_read_without_the_checkout() {
        let tmp = TempDir::new("repo-tree");
        let (dir, base) = repo_with_commit(&tmp);
        let r = Repo::discover(&dir).unwrap();
        std::fs::create_dir_all(dir.join("lanes/sub dir")).unwrap();
        std::fs::write(dir.join("lanes/a.py"), "one\n").unwrap();
        std::fs::write(dir.join("lanes/sub dir/é\n.md"), b"\xff").unwrap();
        std::os::unix::fs::symlink("a.py", dir.join("lanes/link")).unwrap();
        std::fs::write(dir.join("lanes-not"), "x").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "lanes"]);
        let head = git(&dir, &["rev-parse", "HEAD"]);
        std::fs::write(dir.join("lanes/a.py"), "two\n").unwrap();
        let tree = r.tree(&head, "lanes").unwrap();
        let facts: Vec<(&str, &str, Option<u64>)> = tree.iter().map(|f| (f.path.as_str(), f.mode.as_str(), f.size)).collect();
        assert_eq!(facts, [("a.py", "100644", Some(4)), ("link", "120000", Some(4)), ("sub dir/é\n.md", "100644", Some(1))]);
        assert_eq!((r.blob(&tree[0].oid).unwrap(), r.blob(&tree[2].oid).unwrap()), (b"one\n".to_vec(), b"\xff".to_vec()));
        assert!(r.tree(&base, "lanes").unwrap().is_empty(), "no such folder");
        assert!(r.tree("nope", "lanes").is_err() && r.blob("nope").is_err());
    }

    /// Whatever point a killed `worktree add` reached, the next one works after the undo.
    #[test]
    fn an_unfinished_worktree_is_taken_back() {
        let tmp = TempDir::new("repo-undo");
        let (dir, base) = repo_with_commit(&tmp);
        let r = Repo::discover(&dir).unwrap();
        let wt = tmp.path().join("wt");
        let add = || r.worktree_add("lanefactory/b", &wt, &base, &AtomicBool::new(false)).unwrap().unwrap();
        let undo = || r.worktree_undo("lanefactory/b", &wt, &base);
        undo().unwrap();
        git(&dir, &["branch", "lanefactory/b", &base]);
        undo().unwrap();
        std::fs::create_dir(&wt).unwrap();
        std::fs::write(wt.join("half"), "").unwrap();
        undo().unwrap();
        add();
        undo().unwrap();
        // Killed while it checked out: its record is locked, the folder has no `.git` yet.
        add();
        git(&dir, &["worktree", "lock", wt.to_str().unwrap()]);
        std::fs::remove_file(wt.join(".git")).unwrap();
        undo().unwrap();
        add();
        // A commit on the branch is not setup's.
        git(&wt, &["commit", "-q", "--allow-empty", "-m", "work"]);
        assert!(undo().unwrap_err().to_string().contains("no longer at the base commit"));
        assert!(wt.join("b.txt").is_file());
    }

    /// Another worktree whose folder is away for now, as on a volume that is not mounted, keeps
    /// its record: its index and its detached HEAD.
    #[test]
    fn taking_a_worktree_back_leaves_a_missing_one_of_others_alone() {
        let tmp = TempDir::new("repo-undo-others");
        let (dir, base) = repo_with_commit(&tmp);
        let r = Repo::discover(&dir).unwrap();
        let (other, away, wt) = (tmp.path().join("other"), tmp.path().join("away"), tmp.path().join("wt"));
        git(&dir, &["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
        git(&other, &["commit", "-q", "--allow-empty", "-m", "detached"]);
        let head = git(&other, &["rev-parse", "HEAD"]);
        std::fs::write(other.join("staged.txt"), "s").unwrap();
        git(&other, &["add", "staged.txt"]);
        std::fs::rename(&other, &away).unwrap();

        r.worktree_add("lanefactory/b", &wt, &base, &AtomicBool::new(false)).unwrap().unwrap();
        r.worktree_undo("lanefactory/b", &wt, &base).unwrap();
        assert_eq!(r.worktree_record(&wt).unwrap(), None);
        assert!(!wt.exists());
        r.worktree_undo("lanefactory/b", &wt, &base).unwrap();

        std::fs::rename(&away, &other).unwrap();
        assert_eq!(git(&other, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&other, &["status", "--porcelain"]), "A  staged.txt");
    }

    #[test]
    fn discover_target_show_and_list() {
        let tmp = TempDir::new("repo");
        let (dir, c) = repo_with_commit(&tmp);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let r = Repo::discover(&dir.join("sub")).unwrap();
        assert_eq!(r.toplevel, dir.canonicalize().unwrap());
        assert_eq!(r.common_dir, dir.join(".git").canonicalize().unwrap());
        assert_eq!(r.target_and_base(None).unwrap(), ("main".to_string(), c.clone()));
        assert_eq!(r.target_and_base(Some("main")).unwrap().1, c);
        assert!(matches!(r.target_and_base(Some("nope")), Err(RepoError::NoBranch(_))));
        assert_eq!(r.show_at(&c, ".lanefactory/profile.toml").unwrap().unwrap(), b"schema = 1\n");
        assert_eq!(r.show_at(&c, ".lanefactory/missing.md").unwrap(), None);
        assert_eq!(r.tracked_files(&c).unwrap(), vec![".lanefactory/profile.toml", "b.txt"]);

        // A linked worktree has the same identity.
        let wt = tmp.path().join("wt");
        git(&dir, &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()]);
        assert_eq!(Repo::discover(&wt).unwrap().common_dir, r.common_dir);
        assert_eq!(r.git_dirs(&wt).unwrap(), [r.common_dir.clone(), r.common_dir.join("worktrees/wt")]);
        assert!(matches!(r.git_dirs(tmp.path()), Err(RepoError::Git(_))));

        git(&dir, &["checkout", "-q", "--detach"]);
        assert!(matches!(r.target_and_base(None), Err(RepoError::Detached)));
        assert_eq!(r.target_and_base(Some("main")).unwrap().1, c);
    }

    #[test]
    fn worktree_add_and_root_commit() {
        let tmp = TempDir::new("repo-wt");
        let (dir, c) = repo_with_commit(&tmp);
        let r = Repo::discover(&dir).unwrap();
        assert_eq!(r.root_commit(&c).unwrap(), c);
        let wt = tmp.path().join("state/worktrees/b-1");
        let stop = AtomicBool::new(false);
        assert_eq!(r.worktree_add("lanefactory/b-1", &wt, &c, &stop).unwrap(), Some(()));
        assert!(wt.join("b.txt").is_file());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), c);
        assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), "lanefactory/b-1");
        // The branch exists now: a second add fails with git's reason.
        let err = r.worktree_add("lanefactory/b-1", &tmp.path().join("other"), &c, &stop).unwrap_err();
        assert!(err.to_string().contains("git worktree add"), "{err}");
        assert!(!err.to_string().contains('\n'));
    }

    #[test]
    fn a_blocking_checkout_hook_is_stopped_by_the_stop_flag() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;
        let tmp = TempDir::new("repo-hook");
        let (dir, c) = repo_with_commit(&tmp);
        let marker = tmp.path().join("hook-started");
        let hooks = tmp.path().join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        // A local hooks path, so no global setting moves the hook elsewhere.
        git(&dir, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\necho $$ > '{}'\nsleep 30\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r = Repo::discover(&dir).unwrap();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let m2 = marker.clone();
        let setter = std::thread::spawn(move || {
            for _ in 0..2000 {
                if m2.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            s2.store(true, Ordering::SeqCst);
        });
        let t0 = Instant::now();
        let got = r.worktree_add("lanefactory/b-2", &tmp.path().join("wt2"), &c, &stop).unwrap();
        setter.join().unwrap();
        assert_eq!(got, None, "interrupted");
        assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
        let pid: i32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        // The hook's shell was killed with the group; its reaper (init) may take a moment.
        // SAFETY: signal 0 only checks whether the process still exists.
        let gone = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            (unsafe { libc::kill(pid, 0) }) == -1
        });
        assert!(gone, "the hook was stopped");
    }

    #[test]
    fn not_a_repository_and_unborn_branch() {
        let tmp = TempDir::new("norepo");
        assert!(matches!(Repo::discover(tmp.path()), Err(RepoError::NotARepo)));
        let dir = tmp.path().join("fresh");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        let r = Repo::discover(&dir).unwrap();
        assert!(matches!(r.target_and_base(None), Err(RepoError::NoCommit(_))));
    }

    #[test]
    fn path_lookup() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("path");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.join("tool")).unwrap();
        std::fs::write(a.join("tool"), "x").unwrap(); // not executable
        let exe = b.join("tool2");
        std::fs::write(&exe, "x").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = std::env::join_paths([a.as_os_str(), OsStr::new(""), OsStr::new("rel"), b.as_os_str()]).unwrap();
        assert_eq!(find_on_path("tool", &path), None, "a folder and a plain file do not count");
        assert_eq!(find_on_path("tool2", &path), Some(exe));
        assert_eq!(find_on_path("b/tool2", &path), None);
        assert_eq!(find_on_path("", &path), None);
    }
}
