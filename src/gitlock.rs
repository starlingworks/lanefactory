//! Git lock files that a killed git command left (contract section 14, "Git lock files").
//!
//! The locks of the build worktree's own git folder ([`OWN`]) are removed once no process is left
//! that could hold them. Those of the shared git folder, the ref lock of the build's branch among
//! them, may belong to a git command of the user, which nothing marks: they are only named.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::util::git_command;

/// The locks that may be removed, when they are in the git folder of a linked worktree.
const OWN: [&str; 2] = ["index.lock", "HEAD.lock"];

/// How long a look waits for a git command that is just finishing.
pub const LOCK_WAIT: Duration = Duration::from_secs(2);

/// How often a waiting look looks again.
const POLL: Duration = Duration::from_millis(100);

/// A lock file that is there and stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub path: PathBuf,
    /// Why it is not removed.
    pub reason: String,
    /// Where no git command may run when the user removes it.
    place: String,
}

impl Kept {
    /// How every message about this file starts.
    fn named(&self) -> String {
        format!("the git lock file {} is there", self.path.display())
    }

    /// What a message says of it: the file, why it stays and what to do, at last `then`.
    pub fn note(&self, then: &str) -> String {
        format!("{} ({}); when no git command runs in {}, remove it, then {then}", self.named(), self.reason, self.place)
    }
}

/// How a build that stopped goes on, for [`Kept::note`].
pub fn resume(id: &str) -> String {
    format!("run lanefactory resume-build {id}")
}

/// `why` with the note of each of `kept` that it does not have yet.
pub fn with_notes(why: &str, kept: &[Kept], then: &str) -> String {
    let mut text = why.to_string();
    for k in kept.iter().filter(|k| !why.contains(&k.named())) {
        text.push_str("; ");
        text.push_str(&k.note(then));
    }
    text
}

/// The locks of the shared git folder that a git command for the branch `branch` may fail on.
fn shared_names(branch: &str) -> [String; 3] {
    [format!("refs/heads/{branch}.lock"), "packed-refs.lock".into(), "config.lock".into()]
}

/// Those of `paths`, in the shared git folder `common_dir`, that are there.
fn shared_there(paths: &[PathBuf], common_dir: &Path) -> Vec<Kept> {
    let there = paths.iter().filter(|p| p.symlink_metadata().is_ok());
    let kept = |p: &PathBuf| Kept {
        path: p.clone(),
        reason: "lanefactory removes none in the shared git folder, where other git commands work too".into(),
        place: format!("the repository {}", common_dir.display()),
    };
    there.map(kept).collect()
}

/// The shared locks that are there, for a build that has no worktree yet.
pub fn shared_of(common_dir: &Path, branch: &str) -> Vec<Kept> {
    shared_there(&shared_names(branch).map(|n| common_dir.join(n)), common_dir)
}

/// Whether git's folder `git_dir` of a linked worktree is that of `worktree`, a canonical path: its
/// `gitdir` file names the `.git` there. Another checkout's `.git`, copied or linked into the
/// worktree, leads to a folder that names another place.
fn leads_back(git_dir: &Path, worktree: &Path) -> Result<bool, String> {
    let file = git_dir.join("gitdir");
    let text = std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let back = git_dir.join(OsStr::from_bytes(text.trim_ascii_end()));
    // Not the file itself resolved: it may be a link to the other one.
    let folder = back.parent().and_then(|p| std::fs::canonicalize(p).ok());
    Ok(back.file_name() == Some(OsStr::new(".git")) && folder.as_deref() == Some(worktree))
}

/// Where the lock files of a build worktree are.
#[derive(Debug)]
pub struct Locks {
    /// Canonical, as are the folders of the paths in `own`.
    worktree: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    own: Vec<PathBuf>,
    shared: Vec<PathBuf>,
}

impl Locks {
    /// Those of the build worktree `worktree` with the branch `branch`, as git names them.
    pub fn of(worktree: &Path, branch: &str) -> Result<Locks, String> {
        let real = |p: &Path| std::fs::canonicalize(p).map_err(|e| format!("cannot resolve {}: {e}", p.display()));
        if worktree.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
            return Err(format!("{} is a link", worktree.display()));
        }
        let shared = shared_names(branch);
        let names: Vec<&str> = OWN.into_iter().chain(shared.iter().map(String::as_str)).collect();
        let mut cmd = git_command(worktree);
        cmd.args(["rev-parse", "--show-toplevel", "--absolute-git-dir", "--git-common-dir"]);
        for name in &names {
            cmd.args(["--git-path", name]);
        }
        let out = cmd.output().map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!("git rev-parse failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let paths: Vec<PathBuf> = out.stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(|l| worktree.join(OsStr::from_bytes(l))).collect();
        if paths.len() != 3 + names.len() {
            return Err("git rev-parse gave an unexpected answer".into());
        }
        let (worktree, git_dir, common_dir) = (real(worktree)?, real(&paths[1])?, real(&paths[2])?);
        // A worktree that lost its `.git` file would show the locks of a repository around it.
        if real(&paths[0])? != worktree {
            return Err(format!("{} is not the top of a worktree", worktree.display()));
        }
        if git_dir != common_dir && !leads_back(&git_dir, &worktree)? {
            return Err(format!("the git folder {} belongs to another worktree", git_dir.display()));
        }
        let mut locks = Locks { worktree, git_dir, common_dir, own: vec![], shared: vec![] };
        for (i, path) in paths.into_iter().skip(3).enumerate() {
            let parent = path.parent().and_then(|p| std::fs::canonicalize(p).ok());
            if i < OWN.len() && locks.git_dir != locks.common_dir && parent.as_ref() == Some(&locks.git_dir) {
                locks.own.push(locks.git_dir.join(OWN[i]));
            } else {
                locks.shared.push(path);
            }
        }
        Ok(locks)
    }

    /// Removes each own lock that no living process of the build with the goal file `goal` could
    /// hold, with a line on stderr; gives those that stay. When one may be held, waits up to `wait`
    /// for that to end, or until `stop`. The processes `engine` do not count: the driver and the
    /// interpreter of its lane script.
    pub fn look(&self, engine: &[u32], goal: &Path, wait: Duration, stop: &AtomicBool) -> Vec<Kept> {
        let until = Instant::now() + wait;
        let goal = std::fs::canonicalize(goal).unwrap_or_else(|_| goal.to_path_buf());
        let mut kept = vec![];
        for path in &self.own {
            loop {
                let reason = match self.try_remove(path, engine, &goal) {
                    Tried::Absent => break,
                    Tried::Removed => {
                        eprintln!("lanefactory: removed the git lock file {} (no process of the build is left that could hold it)", path.display());
                        break;
                    }
                    Tried::Kept(reason) => reason,
                    Tried::Held(_) if Instant::now() < until && !stop.load(Ordering::SeqCst) => {
                        std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
                        continue;
                    }
                    Tried::Held(reason) => reason,
                };
                kept.push(self.kept_own(path, reason));
                break;
            }
        }
        kept
    }

    fn try_remove(&self, path: &Path, engine: &[u32], goal: &Path) -> Tried {
        let found = match regular(path) {
            Ok(Some(found)) => found,
            Ok(None) => return Tried::Absent,
            Err(reason) => return Tried::Kept(reason),
        };
        // Twice, as a process may start another one during the first scan and end.
        for _ in 0..2 {
            match self.holder(path, engine, goal) {
                Ok(None) => {}
                Ok(Some(pid)) => return Tried::Held(format!("process {pid} may hold it")),
                Err(e) => return Tried::Kept(format!("cannot see whether a process may hold it: {e}")),
            }
        }
        match regular(path) {
            Ok(Some(now)) if now == found => {}
            Ok(Some(_)) => return Tried::Held("it has just changed".into()),
            Ok(None) => return Tried::Absent,
            Err(reason) => return Tried::Kept(reason),
        }
        match std::fs::remove_file(path) {
            Ok(()) => Tried::Removed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Tried::Absent,
            Err(e) => Tried::Kept(format!("it cannot be removed: {e}")),
        }
    }

    /// A living process that could hold the own lock `path`: one that works in the worktree or its
    /// git folder, that has the build's goal file in its environment, or that has the file open. Not
    /// one of `engine`; other children of the driver count, since as PID 1 it is given orphans. A
    /// process whose entries cannot be read is not counted.
    fn holder(&self, path: &Path, engine: &[u32], goal: &Path) -> std::io::Result<Option<u32>> {
        for entry in std::fs::read_dir("/proc")? {
            let entry = entry?;
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let proc = entry.path();
            let Ok(status) = std::fs::read(proc.join("status")) else { continue };
            let status = String::from_utf8_lossy(&status);
            let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)).map_or("", str::trim);
            if engine.contains(&pid) || field("State:").starts_with(['Z', 'X']) {
                continue;
            }
            let works_here = || std::fs::read_link(proc.join("cwd")).is_ok_and(|c| c.starts_with(&self.worktree) || c.starts_with(&self.git_dir));
            let of_build = || std::fs::read(proc.join("environ")).is_ok_and(|e| has_goal(&e, goal));
            let has_open =
                || std::fs::read_dir(proc.join("fd")).is_ok_and(|fds| fds.flatten().any(|f| std::fs::read_link(f.path()).is_ok_and(|to| to == path)));
            if works_here() || of_build() || has_open() {
                return Ok(Some(pid));
            }
        }
        Ok(None)
    }

    fn kept_own(&self, path: &Path, reason: String) -> Kept {
        Kept { path: path.to_path_buf(), reason, place: self.worktree.display().to_string() }
    }

    /// The locks of the shared folder that are there.
    pub fn shared(&self) -> Vec<Kept> {
        shared_there(&self.shared, &self.common_dir)
    }

    /// Every watched lock that is there now, for a message; none is touched.
    pub fn there(&self) -> Vec<Kept> {
        let mut kept = vec![];
        for path in &self.own {
            match regular(path) {
                Ok(None) => {}
                Ok(Some(_)) => kept.push(self.kept_own(path, "a git command was killed, or still runs".into())),
                Err(reason) => kept.push(self.kept_own(path, reason)),
            }
        }
        kept.extend(self.shared());
        kept
    }
}

/// What one try to remove a lock came to.
enum Tried {
    Absent,
    Removed,
    /// For good.
    Kept(String),
    /// For now.
    Held(String),
}

/// Which file a look saw: device, inode, size, modification time.
type Seen = (u64, u64, u64, (i64, i64));

/// The regular file `path` of this user, none when there is nothing; else why it is left alone.
fn regular(path: &Path) -> Result<Option<Seen>, String> {
    let m = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("it cannot be looked at: {e}")),
    };
    let kind = m.file_type();
    if !kind.is_file() {
        let what = if kind.is_dir() { "a directory" } else { "no regular file" };
        return Err(format!("it is {what}"));
    }
    // SAFETY: geteuid only reads.
    if m.uid() != unsafe { libc::geteuid() } {
        return Err("it belongs to another user".into());
    }
    match std::fs::File::open(path) {
        Ok(_) => Ok(Some((m.dev(), m.ino(), m.size(), (m.mtime(), m.mtime_nsec())))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("it cannot be read: {e}")),
    }
}

/// Whether an environment has the goal file `goal`, a canonical path, as `LANEFACTORY_GOAL`.
fn has_goal(environ: &[u8], goal: &Path) -> bool {
    let of = environ.split(|b| *b == 0).find_map(|v| v.strip_prefix(b"LANEFACTORY_GOAL="));
    of.map(|g| Path::new(OsStr::from_bytes(g))).is_some_and(|g| g == goal || std::fs::canonicalize(g).is_ok_and(|g| g == goal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{TempDir, git, two_commits};
    use std::process::{Child, Command};

    struct World {
        tmp: TempDir,
        locks: Locks,
    }

    impl World {
        fn new() -> World {
            let tmp = TempDir::new("gitlock");
            let repo = tmp.path().join("repo");
            std::fs::create_dir(&repo).unwrap();
            two_commits(&repo);
            let wt = tmp.path().join("wt");
            git(&repo, &["worktree", "add", "-q", "-b", "lanefactory/b", wt.to_str().unwrap()]);
            std::fs::write(tmp.path().join("goal.md"), "goal").unwrap();
            let locks = Locks::of(&wt, "lanefactory/b").unwrap();
            World { tmp, locks }
        }

        fn goal(&self) -> PathBuf {
            self.tmp.path().join("goal.md")
        }

        fn index(&self) -> &Path {
            &self.locks.own[0]
        }

        fn look(&self, wait: Duration) -> Vec<Kept> {
            self.locks.look(&[], &self.goal(), wait, &AtomicBool::new(false))
        }

        fn reasons(&self) -> Vec<String> {
            self.look(Duration::ZERO).into_iter().map(|k| k.reason).collect()
        }

        /// The index lock stays while `cmd` runs, by its pid, and goes after it.
        fn held_by(&self, cmd: &mut Command) {
            std::fs::write(self.index(), "").unwrap();
            let mut child = Ends(cmd.arg("60").spawn().unwrap());
            // Its folder and environment are there once it is the program.
            let comm = format!("/proc/{}/comm", child.0.id());
            while std::fs::read_to_string(&comm).unwrap().trim() != "sleep" {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(self.reasons(), [format!("process {} may hold it", child.0.id())]);
            assert!(self.index().exists());
            // As the interpreter of the script it is not counted.
            assert_eq!(self.locks.holder(self.index(), &[child.0.id()], &self.goal()).unwrap(), None);
            // Exited and not collected yet: a zombie.
            child.0.kill().unwrap();
            let stat = || crate::util::process_stat(child.0.id()).unwrap().state;
            while stat() != 'Z' {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(self.reasons().is_empty());
            assert!(!self.index().exists());
        }
    }

    struct Ends(Child);

    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn the_paths_are_those_of_git() {
        let w = World::new();
        let (own, common) = (&w.locks.git_dir, &w.locks.common_dir);
        assert_eq!(w.locks.own, [own.join("index.lock"), own.join("HEAD.lock")]);
        let shared: Vec<PathBuf> = ["refs/heads/lanefactory/b.lock", "packed-refs.lock", "config.lock"].iter().map(|n| common.join(n)).collect();
        assert_eq!(w.locks.shared, shared);
        assert!(own.starts_with(common.join("worktrees")));
    }

    #[test]
    fn an_absent_lock_is_nothing_and_a_stale_one_goes() {
        let w = World::new();
        assert!(w.look(Duration::ZERO).is_empty() && w.locks.there().is_empty());
        for l in &w.locks.own {
            std::fs::write(l, "").unwrap();
        }
        assert_eq!(w.locks.there().len(), 2);
        assert!(w.look(Duration::ZERO).is_empty());
        assert!(w.locks.there().is_empty());
    }

    #[test]
    fn what_is_no_readable_regular_file_stays() {
        use std::os::unix::fs::PermissionsExt;
        let w = World::new();
        std::fs::create_dir(w.index()).unwrap();
        assert_eq!(w.reasons(), ["it is a directory"]);
        std::fs::remove_dir(w.index()).unwrap();
        let target = w.tmp.path().join("target");
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, w.index()).unwrap();
        assert_eq!(w.reasons(), ["it is no regular file"]);
        std::fs::remove_file(w.index()).unwrap();
        assert!(target.exists());
        std::fs::write(w.index(), "").unwrap();
        std::fs::set_permissions(w.index(), std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root can read it all the same.
        if std::fs::File::open(w.index()).is_err() {
            assert!(w.reasons()[0].starts_with("it cannot be read: "));
            assert!(w.index().exists());
        }
    }

    #[test]
    fn nothing_is_removed_in_a_folder_that_is_shared() {
        let w = World::new();
        let repo = w.tmp.path().join("repo");
        let locks = Locks::of(&repo, "main").unwrap();
        assert!(locks.own.is_empty());
        let lock = repo.join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();
        assert!(locks.look(&[], &w.goal(), Duration::ZERO, &AtomicBool::new(false)).is_empty());
        assert!(lock.exists());
        assert_eq!(locks.there().len(), 1);
        // A folder inside a worktree is no build worktree.
        let below = w.tmp.path().join("wt/below");
        std::fs::create_dir(&below).unwrap();
        assert!(Locks::of(&below, "lanefactory/b").unwrap_err().contains("not the top"));
    }

    /// The build's worktree with the `.git` of another checkout in it: git then names the locks of
    /// that one.
    #[test]
    fn the_git_folder_of_another_checkout_is_refused() {
        let w = World::new();
        let (wt, other) = (w.tmp.path().join("wt"), w.tmp.path().join("other"));
        git(&w.tmp.path().join("repo"), &["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
        let of = || Locks::of(&wt, "lanefactory/b");
        let mine = std::fs::read(wt.join(".git")).unwrap();
        // Git may write the way back relative to its folder.
        std::fs::write(w.locks.git_dir.join("gitdir"), "../../../../wt/.git\n").unwrap();
        assert_eq!(of().unwrap().own, w.locks.own);

        std::fs::copy(other.join(".git"), wt.join(".git")).unwrap();
        assert!(of().unwrap_err().contains("belongs to another worktree"));
        std::fs::remove_file(wt.join(".git")).unwrap();
        std::os::unix::fs::symlink(other.join(".git"), wt.join(".git")).unwrap();
        assert!(of().unwrap_err().contains("belongs to another worktree"));
        std::fs::remove_file(wt.join(".git")).unwrap();
        std::fs::write(wt.join(".git"), mine).unwrap();
        assert!(of().is_ok());
        // The whole folder is a link to the other checkout.
        std::fs::rename(&wt, w.tmp.path().join("away")).unwrap();
        std::os::unix::fs::symlink(&other, &wt).unwrap();
        assert!(of().unwrap_err().contains("is a link"));
    }

    #[test]
    fn a_process_that_works_in_the_worktree_or_its_git_folder_may_hold_a_lock() {
        let w = World::new();
        w.held_by(Command::new("sleep").current_dir(&w.locks.worktree));
        w.held_by(Command::new("sleep").current_dir(&w.locks.git_dir));
    }

    #[test]
    fn a_process_with_the_goal_of_the_build_may_hold_a_lock() {
        let w = World::new();
        w.held_by(Command::new("sleep").current_dir("/").env("LANEFACTORY_GOAL", w.goal()));
        assert!(!has_goal(b"LANEFACTORY_GOAL=/other/goal.md\0", &w.goal()));
        assert!(!has_goal(b"A=1\0", &w.goal()));
    }

    #[test]
    fn a_process_that_has_the_file_open_may_hold_it() {
        let w = World::new();
        w.held_by(Command::new("sh").current_dir("/").env("LOCK", w.index()).args(["-c", "exec sleep \"$0\" < \"$LOCK\""]));
    }

    #[test]
    fn a_look_waits_for_a_command_that_is_finishing() {
        let w = World::new();
        std::fs::write(w.index(), "").unwrap();
        let _child = Ends(Command::new("sleep").arg("60").current_dir(&w.locks.worktree).spawn().unwrap());
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(250));
                std::fs::remove_file(w.index()).unwrap();
            });
            assert!(w.look(Duration::from_secs(20)).is_empty());
        });
        // The stop flag ends the wait.
        std::fs::write(w.index(), "").unwrap();
        let t0 = Instant::now();
        let kept = w.locks.look(&[], &w.goal(), Duration::from_secs(20), &AtomicBool::new(true));
        assert_eq!(kept.len(), 1);
        assert!(t0.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_note_is_added_once() {
        let k = Kept { path: "/g/index.lock".into(), reason: "it is a directory".into(), place: "/wt".into() };
        let once = with_notes("git failed", std::slice::from_ref(&k), &resume("b"));
        assert_eq!(
            once,
            "git failed; the git lock file /g/index.lock is there (it is a directory); when no git command runs in /wt, remove it, then run lanefactory resume-build b"
        );
        assert_eq!(with_notes(&once, &[k], &resume("b")), once);
    }
}
