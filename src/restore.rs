//! The way back to the logged head (`docs/lane-scripts.md` section 17),
//! when what comes next is not the unfinished session call again: extra commits and
//! uncommitted work are first kept under refs of the build, then the branch and the worktree
//! go back.
//!
//! The worktree and the index are kept apart where they differ: what was staged and then
//! changed or deleted again is in the index alone.
//!
//! The refs are `refs/lanefactory/<build>/saved/<n>-<k>`: `n` the ordinal of the step that
//! left the work, `k` the first free number. A ref is only ever added, so a repeat after a
//! crash at any point loses nothing; at worst the same work is kept twice.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::util::git_command;

/// The worktree of a build and where it has to be.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub worktree: &'a Path,
    pub build: &'a str,
    pub branch: &'a str,
    /// The logged head.
    pub head: &'a str,
}

/// Where a test may end the driver as if it was killed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// The refs of commits are written, the uncommitted work is not yet looked at.
    Commits,
    /// The refs are written.
    Saved,
    /// The branch and the tracked files are back, untracked ones not yet removed.
    Moved,
}

/// How [`restore`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restored {
    /// Branch and worktree are at the head; the refs written on the way.
    Done(Vec<String>),
    /// A test ended the driver.
    Died,
}

/// What [`save`] kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// The refs written.
    pub refs: Vec<String>,
    /// The branch and the worktree are at the head already.
    there: bool,
    /// The tree of the uncommitted work, if there was any.
    work: Option<String>,
}

/// Brings the branch and the worktree of `at` back to its head: [`save`], then [`go`].
pub fn restore(at: &Place<'_>, n: u32, dies: &dyn Fn(Point) -> bool) -> Result<Restored, String> {
    match save(at, n, None, dies)? {
        Some(saved) => go(at, n, saved, dies),
        None => Ok(Restored::Died),
    }
}

/// Keeps under refs what the step `n` left on the branch and in the worktree and the head of
/// `at` does not have, and with it the commit `was`, the head so far, when the build leaves it.
/// Nothing else is touched. None: a test ended the driver.
pub fn save(at: &Place<'_>, n: u32, was: Option<&str>, dies: &dyn Fn(Point) -> bool) -> Result<Option<Saved>, String> {
    let branch_ref = format!("refs/heads/{}", at.branch);
    let on_branch = output(git(at, &["symbolic-ref", "-q", "HEAD"]))?;
    let on_branch = on_branch.status.success() && text(&on_branch) == branch_ref;
    // A command may have deleted the branch; `go` makes it again.
    let tip = output(git(at, &["rev-parse", "-q", "--verify", &format!("{branch_ref}^{{commit}}")]))?;
    let tip = if tip.status.success() { text(&tip) } else { String::new() };
    // HEAD may stand on a branch that has no commit yet.
    let commit = output(git(at, &["rev-parse", "-q", "--verify", "HEAD^{commit}"]))?;
    let commit = if commit.status.success() { text(&commit) } else { at.head.to_string() };
    let dirty = !status(at)?.is_empty();

    let mut refs = Refs { at, n, refs: vec![] };
    let mut kept: Vec<&str> = vec![at.head];
    for c in was.into_iter().chain([tip.as_str(), commit.as_str()]).filter(|c| !c.is_empty()) {
        if !kept.contains(&c) {
            refs.save(c)?;
            kept.push(c);
        }
    }
    if on_branch && tip == at.head && !dirty {
        return Ok(Some(Saved { refs: refs.refs, there: true, work: None }));
    }
    if dies(Point::Commits) {
        return Ok(None);
    }
    let mut kept = None;
    if dirty {
        let before = ok(git(at, &["rev-parse", &format!("{commit}^{{tree}}")]))?;
        let work = worktree_tree(at, &commit)?;
        if work != before {
            refs.save(&commit_of(at, &work, &commit, "Uncommitted work of a call that was replaced")?)?;
        }
        // What was staged and then changed or deleted again is in the index alone.
        if let Some(staged) = index_tree(at)?.filter(|t| *t != before && *t != work) {
            refs.save(&commit_of(at, &staged, &commit, "Staged work of a call that was replaced")?)?;
        }
        kept = Some(work);
    }
    if dies(Point::Saved) {
        return Ok(None);
    }
    Ok(Some(Saved { refs: refs.refs, there: false, work: kept }))
}

/// Moves the branch and the worktree of `at` to its head, after [`save`]; files the head ignores
/// stay as they are.
pub fn go(at: &Place<'_>, n: u32, saved: Saved, dies: &dyn Fn(Point) -> bool) -> Result<Restored, String> {
    let Saved { refs, there, work } = saved;
    if there {
        return Ok(Restored::Done(refs));
    }
    let mut refs = Refs { at, n, refs };
    // A rebase a session left half done would keep the branch from moving.
    let _ = output(git(at, &["rebase", "--quit"]));
    ok(git(at, &["checkout", "-q", "-f", "-B", at.branch, at.head]))?;
    if dies(Point::Moved) {
        return Ok(Restored::Died);
    }
    // With the ignore rules of the head back, what only the call's own rules ignored is an
    // untracked file like any other.
    if has_unsaved(at, work.as_deref())? {
        let rest = worktree_tree(at, at.head)?;
        refs.save(&commit_of(at, &rest, at.head, "Files only a call that was replaced ignored")?)?;
    }
    ok(git(at, &["clean", "-q", "-f", "-d"]))?;
    let left = status(at)?;
    if let Some(first) = left.lines().next() {
        return Err(format!(
            "the worktree {} cannot be cleaned: {first} is left (git clean keeps a nested repository); move or delete it",
            at.worktree.display()
        ));
    }
    Ok(Restored::Done(refs.refs))
}

/// From this many bytes on a saved ref is named with its size.
pub const LARGE: u64 = 1024 * 1024;

/// The refs among `refs` whose files beyond the head of `at` have at least [`LARGE`] bytes, each
/// with that number.
pub fn large(at: &Place<'_>, refs: &[String]) -> Result<Vec<(String, u64)>, String> {
    let mut out = vec![];
    for r in refs {
        let objects = ok(git(at, &["rev-list", "--objects", "--no-object-names", r, "--not", at.head]))?;
        let sizes = bytes(git(at, &["cat-file", "--batch-check=%(objecttype) %(objectsize)"]), format!("{objects}\n").as_bytes())?;
        let blobs = String::from_utf8_lossy(&sizes).lines().filter_map(|l| l.strip_prefix("blob ")?.parse::<u64>().ok()).sum();
        if blobs >= LARGE {
            out.push((r.clone(), blobs));
        }
    }
    Ok(out)
}

/// The changed paths between two commits.
pub type Files<'a> = dyn Fn(&str, &str) -> Result<Vec<String>, String> + 'a;

/// The paths that differ between two commits of the repository of `worktree`, as git names
/// them.
pub fn changed_files(worktree: &Path, from: &str, to: &str) -> Result<Vec<String>, String> {
    if from == to {
        return Ok(vec![]);
    }
    let mut cmd = git_command(worktree);
    cmd.args(["diff", "--name-only", "--no-renames", "-z", from, to, "--"]);
    let out = output(cmd)?;
    if !out.status.success() {
        return Err(failed("diff", &out));
    }
    Ok(out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

/// Whether `commit` is `head` or one of its ancestors; false when git cannot say.
pub fn is_in(worktree: &Path, commit: &str, head: &str) -> bool {
    let mut cmd = git_command(worktree);
    cmd.args(["merge-base", "--is-ancestor", commit, head]);
    commit == head || output(cmd).is_ok_and(|o| o.status.success())
}

/// Writes refs, one after the other.
struct Refs<'a> {
    at: &'a Place<'a>,
    n: u32,
    refs: Vec<String>,
}

/// What the names of the refs with work left after step `n` start with.
fn prefix(at: &Place<'_>, n: u32) -> String {
    format!("refs/lanefactory/{}/saved/{n}-", at.build)
}

/// The numbers of the refs there are for step `n`, in order.
fn numbers(at: &Place<'_>, n: u32) -> Result<Vec<u32>, String> {
    let base = prefix(at, n);
    let all = ok(git(at, &["for-each-ref", "--format=%(refname)", &format!("refs/lanefactory/{}/saved/", at.build)]))?;
    let mut numbers: Vec<u32> = all.lines().filter_map(|r| r.strip_prefix(&base)?.parse().ok()).collect();
    numbers.sort_unstable();
    Ok(numbers)
}

/// The refs for step `n` that are newer than the first of `known`, in the order they were
/// written; all of them when `known` is empty.
pub fn refs_since(at: &Place<'_>, n: u32, known: &[String]) -> Result<Vec<String>, String> {
    let base = prefix(at, n);
    let first = known.first().and_then(|r| r.strip_prefix(&base)?.parse::<u32>().ok()).unwrap_or(0);
    Ok(numbers(at, n)?.into_iter().filter(|k| *k > first).map(|k| format!("{base}{k}")).collect())
}

impl Refs<'_> {
    /// Adds a ref to `commit` under the next free number.
    fn save(&mut self, commit: &str) -> Result<(), String> {
        let name = format!("{}{}", prefix(self.at, self.n), numbers(self.at, self.n)?.last().unwrap_or(&0) + 1);
        // The empty old value: the ref must not exist.
        ok(kept(git(self.at, &["update-ref", &name, commit, ""])))?;
        self.refs.push(name);
        Ok(())
    }
}

/// Where the stages of a path with a conflict go in the tree of the index, by their number.
const UNMERGED: &str = ".lanefactory-unmerged";

/// Whether the worktree has an untracked file, not ignored, that the tree `kept` has not.
fn has_unsaved(at: &Place<'_>, kept: Option<&str>) -> Result<bool, String> {
    let untracked = bytes(git(at, &["ls-files", "-z", "--others", "--exclude-standard"]), b"")?;
    let kept = match kept {
        Some(tree) => bytes(git(at, &["ls-tree", "-r", "-z", "--name-only", tree]), b"")?,
        None => vec![],
    };
    let kept: HashSet<&[u8]> = kept.split(|b| *b == 0).collect();
    // A nested repository is listed as a folder, `name/`.
    Ok(untracked.split(|b| *b == 0).any(|p| !kept.contains(p.strip_suffix(b"/").unwrap_or(p)) && !p.is_empty()))
}

/// The tree of the worktree: `parent` with the tracked changes, the untracked files that are
/// not ignored and the ignored ones that are staged, made with an index of its own.
fn worktree_tree(at: &Place<'_>, parent: &str) -> Result<String, String> {
    let index = Index::new(at, "work")?;
    ok(index.git(at, &["read-tree", parent]))?;
    ok(kept(index.git(at, &["add", "--all", "--", "."])))?;
    // The checkout removes a staged file although it is ignored.
    let staged = bytes(git(at, &["ls-files", "-z", "--cached", "--ignored", "--exclude-standard"]), b"")?;
    let mut there = vec![];
    for path in staged.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let file = at.worktree.join(OsStr::from_bytes(path));
        if std::fs::symlink_metadata(file).is_ok_and(|m| !m.is_dir()) {
            there.extend_from_slice(path);
            there.push(0);
        }
    }
    if !there.is_empty() {
        let add = ["--literal-pathspecs", "add", "-f", "--pathspec-from-file=-", "--pathspec-file-nul"];
        bytes(kept(index.git(at, &add)), &there)?;
    }
    ok(kept(index.git(at, &["write-tree"])))
}

/// The tree of the worktree's own index, none without one. A path with a conflict has no
/// place in a tree: its stages go below [`UNMERGED`].
fn index_tree(at: &Place<'_>) -> Result<Option<String>, String> {
    let index = Index::new(at, "staged")?;
    match std::fs::copy(git_dir(at)?.join("index"), &index.0) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot copy the index of the worktree: {e}")),
    }
    let mut moved = vec![];
    // Each entry: `<mode> <object> <stage>\t<path>`.
    for entry in bytes(index.git(at, &["ls-files", "-u", "-z"]), b"")?.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let tab = entry.iter().position(|b| *b == b'\t').ok_or("git ls-files gave an entry without a path")?;
        let (facts, path) = (String::from_utf8_lossy(&entry[..tab]).into_owned(), &entry[tab + 1..]);
        let [mode, object, stage] = facts.split(' ').collect::<Vec<_>>()[..] else {
            return Err(format!("git ls-files gave the entry {facts}"));
        };
        // Mode 0 takes the path out, all its stages.
        moved.extend_from_slice(format!("0 {} 0\t", "0".repeat(object.len())).as_bytes());
        moved.extend_from_slice(path);
        moved.extend_from_slice(format!("\0{mode} {object} 0\t{UNMERGED}/{stage}/").as_bytes());
        moved.extend_from_slice(path);
        moved.push(0);
    }
    if !moved.is_empty() {
        bytes(index.git(at, &["update-index", "-z", "--index-info"]), &moved)?;
    }
    ok(kept(index.git(at, &["write-tree"]))).map(Some)
}

/// A commit of `tree` on `parent`.
pub(crate) fn commit_of(at: &Place<'_>, tree: &str, parent: &str, message: &str) -> Result<String, String> {
    let mut cmd = git(at, &["commit-tree", tree, "-p", parent, "-m", message]);
    for who in ["AUTHOR", "COMMITTER"] {
        cmd.env(format!("GIT_{who}_NAME"), "lanefactory").env(format!("GIT_{who}_EMAIL"), "lanefactory@localhost");
    }
    ok(kept(cmd))
}

/// `cmd`, [`synced`]: a receipt or the log names what it writes.
fn kept(mut cmd: Command) -> Command {
    synced(&mut cmd);
    cmd
}

/// Has git sync the objects and refs `cmd` writes: a receipt names them before the log does.
pub(crate) fn synced(cmd: &mut Command) {
    cmd.env("GIT_CONFIG_COUNT", "1").env("GIT_CONFIG_KEY_0", "core.fsync").env("GIT_CONFIG_VALUE_0", "objects,reference");
}

fn git_dir(at: &Place<'_>) -> Result<PathBuf, String> {
    ok(git(at, &["rev-parse", "--absolute-git-dir"])).map(PathBuf::from)
}

/// The path of a temporary index, removed on drop.
pub(crate) struct Index(PathBuf);

impl Index {
    pub(crate) fn new(at: &Place<'_>, what: &str) -> Result<Index, String> {
        Ok(Index(git_dir(at)?.join(format!("lanefactory-{what}-{}.index", std::process::id()))))
    }

    /// [`git`] on this index.
    pub(crate) fn git(&self, at: &Place<'_>, args: &[&str]) -> Command {
        let mut cmd = git(at, args);
        cmd.env("GIT_INDEX_FILE", &self.0);
        cmd
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = OsString::from(&self.0);
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

/// A git command in the worktree that runs no hook a session may have left.
pub(crate) fn git(at: &Place<'_>, args: &[&str]) -> Command {
    let mut cmd = git_command(at.worktree);
    cmd.args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"]).args(args.iter().map(OsStr::new));
    cmd
}

fn status(at: &Place<'_>) -> Result<String, String> {
    ok(git(at, &["status", "--porcelain", "--untracked-files=normal"]))
}

pub(crate) fn output(mut cmd: Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).output().map_err(|e| format!("cannot run git: {e}"))
}

pub(crate) fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// The stdout of a command that must succeed, given `input`.
fn bytes(mut cmd: Command, input: &[u8]) -> Result<Vec<u8>, String> {
    let run = |e: std::io::Error| format!("cannot run git: {e}");
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(run)?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let out = std::thread::scope(|s| {
        // Beside the reading: git may answer before it has read everything. One that ends early
        // shows in its status.
        s.spawn(move || stdin.write_all(input));
        child.wait_with_output()
    });
    let out = out.map_err(run)?;
    if out.status.success() { Ok(out.stdout) } else { Err(failed("on an index", &out)) }
}

/// The trimmed stdout of a command that must succeed.
pub(crate) fn ok(cmd: Command) -> Result<String, String> {
    let name = cmd.get_args().skip_while(|a| *a != "core.fsmonitor=false").nth(1).map(|a| a.to_string_lossy().into_owned());
    let out = output(cmd)?;
    if out.status.success() { Ok(text(&out)) } else { Err(failed(&name.unwrap_or_default(), &out)) }
}

fn failed(name: &str, out: &Output) -> String {
    let why = String::from_utf8_lossy(&out.stderr);
    format!("git {name} failed: {}", why.lines().next().unwrap_or("no message"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(dir: &Path, args: &[&str]) -> String {
        let mut cmd = git_command(dir);
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.args(["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"]).args(args);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        text(&out)
    }

    /// A repository on the build branch with one commit, `a.txt` and an ignore rule.
    fn world() -> (TempDir, String) {
        let tmp = TempDir::new("restore");
        let dir = tmp.path();
        run(dir, &["init", "-q", "-b", "lanefactory/b"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        run(dir, &["add", "."]);
        run(dir, &["commit", "-qm", "base"]);
        let head = run(dir, &["rev-parse", "HEAD"]);
        (tmp, head)
    }

    fn place<'a>(dir: &'a Path, head: &'a str) -> Place<'a> {
        Place { worktree: dir, build: "b", branch: "lanefactory/b", head }
    }

    fn at_head(dir: &Path, head: &str) {
        assert_eq!(run(dir, &["rev-parse", "refs/heads/lanefactory/b"]), head);
        assert_eq!(run(dir, &["symbolic-ref", "HEAD"]), "refs/heads/lanefactory/b");
        assert_eq!(run(dir, &["status", "--porcelain"]), "");
    }

    /// A commit ahead, a tracked change and an untracked file.
    fn leave_work(dir: &Path) -> String {
        std::fs::write(dir.join("b.txt"), "two\n").unwrap();
        run(dir, &["add", "b.txt"]);
        run(dir, &["commit", "-qm", "ahead"]);
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        std::fs::create_dir_all(dir.join("new")).unwrap();
        std::fs::write(dir.join("new/c.txt"), "three\n").unwrap();
        std::fs::write(dir.join("x.log"), "ignored\n").unwrap();
        run(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn work_is_kept_under_refs_before_the_head_comes_back() {
        let (tmp, head) = world();
        let dir = tmp.path();
        assert_eq!(restore(&place(dir, &head), 1, &|_| false), Ok(Restored::Done(vec![])), "nothing to do");
        let ahead = leave_work(dir);
        let Restored::Done(refs) = restore(&place(dir, &head), 4, &|_| false).unwrap() else { panic!("died") };
        assert_eq!(refs, ["refs/lanefactory/b/saved/4-1", "refs/lanefactory/b/saved/4-2"]);
        at_head(dir, &head);
        assert_eq!(run(dir, &["rev-parse", &refs[0]]), ahead);
        assert_eq!(run(dir, &["rev-parse", &format!("{}^", refs[1])]), ahead);
        assert_eq!(run(dir, &["show", &format!("{}:a.txt", refs[1])]), "changed");
        assert_eq!(run(dir, &["show", &format!("{}:new/c.txt", refs[1])]), "three");
        assert!(dir.join("x.log").is_file(), "an ignored file stays");
        assert!(!run(dir, &["ls-tree", "-r", "--name-only", &refs[1]]).contains("x.log"));
    }

    /// A rewind leaves the logged head behind too, and saving alone moves nothing.
    #[test]
    fn the_head_that_is_left_is_kept_beside_later_work() {
        let (tmp, head) = world();
        let dir = tmp.path();
        std::fs::write(dir.join("b.txt"), "one\n").unwrap();
        run(dir, &["add", "."]);
        run(dir, &["commit", "-qm", "logged"]);
        let was = run(dir, &["rev-parse", "HEAD"]);
        let ahead = leave_work(dir);
        let saved = save(&place(dir, &head), 5, Some(&was), &|_| false).unwrap().unwrap();
        let of = |r: &str| run(dir, &["rev-parse", r]);
        assert_eq!((saved.refs.len(), of(&saved.refs[0]), of(&saved.refs[1])), (3, was, ahead.clone()));
        assert_eq!(run(dir, &["show", &format!("{}:a.txt", saved.refs[2])]), "changed");
        assert_eq!((of("HEAD"), std::fs::read_to_string(dir.join("a.txt")).unwrap()), (ahead, "changed\n".into()));
        let refs = saved.refs.clone();
        assert_eq!(go(&place(dir, &head), 5, saved, &|_| false), Ok(Restored::Done(refs)));
        at_head(dir, &head);
    }

    #[test]
    fn a_repeat_after_a_crash_loses_nothing() {
        for point in [Point::Commits, Point::Saved, Point::Moved] {
            let (tmp, head) = world();
            let dir = tmp.path();
            let ahead = leave_work(dir);
            assert_eq!(restore(&place(dir, &head), 4, &|p| p == point), Ok(Restored::Died));
            assert!(matches!(restore(&place(dir, &head), 4, &|_| false), Ok(Restored::Done(_))));
            at_head(dir, &head);
            assert_eq!(run(dir, &["rev-parse", "refs/lanefactory/b/saved/4-1"]), ahead, "never moved");
            // Ended before the work was looked at, the repeat keeps the commit once more first.
            let work = format!("refs/lanefactory/b/saved/4-{}", if point == Point::Commits { 3 } else { 2 });
            assert_eq!(run(dir, &["show", &format!("{work}:a.txt")]), "changed");
            assert_eq!(run(dir, &["show", &format!("{work}:new/c.txt")]), "three");
        }
    }

    /// `both.txt` staged and written again, `gone.txt` and the ignored `gone.log` staged and
    /// deleted, `kept.log` ignored, staged and written again.
    fn stage_work(dir: &Path) {
        for f in ["both.txt", "gone.txt", "gone.log", "kept.log"] {
            std::fs::write(dir.join(f), "staged\n").unwrap();
        }
        run(dir, &["add", "-f", "both.txt", "gone.txt", "gone.log", "kept.log"]);
        std::fs::write(dir.join("both.txt"), "later\n").unwrap();
        std::fs::write(dir.join("kept.log"), "later\n").unwrap();
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        std::fs::remove_file(dir.join("gone.log")).unwrap();
    }

    #[test]
    fn staged_work_is_kept_beside_the_worktree_also_after_a_crash() {
        for crash in [None, Some(Point::Saved), Some(Point::Moved)] {
            let (tmp, head) = world();
            let dir = tmp.path();
            stage_work(dir);
            if crash.is_some() {
                assert_eq!(restore(&place(dir, &head), 4, &|p| Some(p) == crash), Ok(Restored::Died));
            }
            assert!(matches!(restore(&place(dir, &head), 4, &|_| false), Ok(Restored::Done(_))));
            at_head(dir, &head);
            let show = |k: u32, f: &str| run(dir, &["show", &format!("refs/lanefactory/b/saved/4-{k}:{f}")]);
            assert_eq!((show(1, "both.txt"), show(1, "kept.log")), ("later".into(), "later".into()), "{crash:?}");
            for f in ["both.txt", "gone.txt", "gone.log", "kept.log"] {
                assert_eq!(show(2, f), "staged", "{crash:?} {f}");
            }
        }
        // Staged and deleted: the worktree itself has nothing to keep.
        let (tmp, head) = world();
        std::fs::write(tmp.path().join("gone.txt"), "staged\n").unwrap();
        run(tmp.path(), &["add", "gone.txt"]);
        std::fs::remove_file(tmp.path().join("gone.txt")).unwrap();
        assert!(matches!(restore(&place(tmp.path(), &head), 4, &|_| false), Ok(Restored::Done(r)) if r.len() == 1));
        assert_eq!(run(tmp.path(), &["show", "refs/lanefactory/b/saved/4-1:gone.txt"]), "staged");
    }

    /// The call's own `.gitignore`, committed or not, hides a file from the first save.
    #[test]
    fn what_only_the_replaced_call_ignored_is_kept_too() {
        for commit in [false, true] {
            for crash in [None, Some(Point::Saved), Some(Point::Moved)] {
                let (tmp, head) = world();
                let dir = tmp.path();
                std::fs::write(dir.join(".gitignore"), "*.log\nscratch/\n").unwrap();
                if commit {
                    run(dir, &["commit", "-qam", "ignore"]);
                }
                std::fs::create_dir(dir.join("scratch")).unwrap();
                std::fs::write(dir.join("scratch/notes.txt"), "notes\n").unwrap();
                std::fs::write(dir.join("x.log"), "ignored\n").unwrap();
                if crash.is_some() {
                    assert_eq!(restore(&place(dir, &head), 4, &|p| Some(p) == crash), Ok(Restored::Died));
                }
                assert!(matches!(restore(&place(dir, &head), 4, &|_| false), Ok(Restored::Done(_))));
                at_head(dir, &head);
                assert!(!dir.join("scratch").exists() && dir.join("x.log").is_file());
                let refs = run(dir, &["for-each-ref", "--format=%(refname)", "refs/lanefactory/b/saved/"]);
                let holds = |r: &str| run(dir, &["ls-tree", "-r", "--name-only", r]).lines().any(|f| f == "scratch/notes.txt");
                assert!(refs.lines().any(holds), "commit {commit}, {crash:?}: {refs}");
            }
        }
    }

    #[test]
    fn the_stages_of_a_conflict_are_kept() {
        let (tmp, head) = world();
        let dir = tmp.path();
        run(dir, &["checkout", "-q", "-b", "other"]);
        std::fs::write(dir.join("a.txt"), "theirs\n").unwrap();
        run(dir, &["commit", "-qam", "theirs"]);
        run(dir, &["checkout", "-q", "lanefactory/b"]);
        std::fs::write(dir.join("a.txt"), "ours\n").unwrap();
        run(dir, &["commit", "-qam", "ours"]);
        let mut merge = git_command(dir);
        merge.args(["-c", "user.name=t", "-c", "user.email=t@localhost", "merge", "-q", "other"]);
        assert!(!merge.output().unwrap().status.success(), "a conflict");
        let Restored::Done(refs) = restore(&place(dir, &head), 2, &|_| false).unwrap() else { panic!("died") };
        at_head(dir, &head);
        assert_eq!(refs.len(), 3, "the commit, the worktree, the index");
        let stage = |n: u32| run(dir, &["show", &format!("{}:{UNMERGED}/{n}/a.txt", refs[2])]);
        assert_eq!([stage(1), stage(2), stage(3)], ["one", "ours", "theirs"]);
        assert!(run(dir, &["show", &format!("{}:a.txt", refs[1])]).contains("<<<<<<<"));
    }

    #[test]
    fn a_detached_head_and_a_branch_left_elsewhere_are_kept_too() {
        let (tmp, head) = world();
        let dir = tmp.path();
        run(dir, &["checkout", "-q", "--detach"]);
        std::fs::write(dir.join("d.txt"), "d\n").unwrap();
        run(dir, &["add", "."]);
        run(dir, &["commit", "-qm", "detached"]);
        let detached = run(dir, &["rev-parse", "HEAD"]);
        assert!(matches!(restore(&place(dir, &head), 7, &|_| false), Ok(Restored::Done(r)) if r.len() == 1));
        at_head(dir, &head);
        assert_eq!(run(dir, &["rev-parse", "refs/lanefactory/b/saved/7-1"]), detached);
        assert_eq!(changed_files(dir, &head, &detached).unwrap(), ["d.txt"]);
        assert_eq!(changed_files(dir, &head, &head).unwrap(), Vec::<String>::new());
        assert!(changed_files(dir, &head, "nothing").unwrap_err().starts_with("git diff failed: "));
    }
}
