//! The best-effort automatic merge after a pass and its reconciliation (M2 contract
//! section 12, "Merge mechanics"). Names: V the verified commit, T the target tip pinned at the start,
//! R the build tip after the rebase, M the merge commit.
//!
//! [`attempt`] runs once, in the driver that set the outcome `pass` of a build created with
//! `merge`: the preconditions (else `not-merged` with nothing touched), `merge.started`,
//! the rebase in the build's own worktree when T is not an ancestor of V and, in a build created
//! with `merge_tests`, the profile's full tests on R there (`merge.tested`), again on a target that
//! moved meanwhile (`merge.moved`, at most [`TEST_ROUNDS`] times), M by `git commit-tree`, `merge.prepared`, the publication by compare-and-swap of the target ref or
//! by `git merge --ff-only` in the clean checkout that holds the target, `merge.ended`. Any
//! failure restores the build branch to V and records `not-merged`; a restoration that
//! cannot be verified records nothing, so the attempt stays `attempting` until
//! [`reconcile`] (run by `resume-build` and `cancel-build` under the driver lock) ends it.
//! Nothing is ever aborted or reset in a checkout that is not the build's own worktree.
//!
//! Every git command runs through [`crate::repo::run_limited`]: own process group, the
//! Linux parent-death signal, [`GIT_LIMIT`] each. The driver's stop flag stops a command of
//! the attempt (a failure, so the branch is restored), except the publication command,
//! which may move the target; the publication, the question whether the target holds M
//! after a failed publication, the restoration and the reconciliation ignore it so that
//! they finish within their limits.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::event::{
    Event, EventData, GateReason, MAIN_REPO, MergeEnded, MergeMoved, MergePrepared, MergeStarted, MergeTested, ResultDetail, ResultFile, StepResult, Verdict,
};
use crate::fold::Fold;
use crate::gate::{Gated, TestsRun};
use crate::layout::{BuildPaths, MERGE_UNTRACKED, create_dir_synced, merge_dir, replace_synced};
use crate::log::{self, GuardError, Refusal};
use crate::record;
use crate::reducer;
use crate::repo::run_limited;
use crate::util::{Clock, event_line};

/// The limit of each git command of the merge (step 11).
pub const GIT_LIMIT: Duration = Duration::from_secs(60);

/// How many rebased commits one attempt tests while the target keeps moving.
pub const TEST_ROUNDS: usize = 3;

/// Where a test injects a fault into the merge ([`crate::driver::Deps::merge_faults`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// After `merge.started`, before any mutation.
    Started,
    /// The rebase command.
    Rebase,
    /// After a rebase that failed, before its `git rebase --abort`.
    RebaseFailed,
    /// After the rebase (or none needed), before the merge commit is made.
    Rebased,
    /// Before the tests on the rebased commit run.
    Tests,
    /// After `merge.tested`.
    Tested,
    /// After `merge.moved`, before the branch goes back to V for the next round.
    Moved,
    /// The `git commit-tree` command.
    CommitTree,
    /// After `merge.prepared`, before the publication.
    Prepared,
    /// The publication command (`git update-ref` or `git merge --ff-only`).
    Publish,
    /// After a publication that succeeded, before `merge.ended`.
    Published,
    /// The `git reset --hard` of the restoration.
    Restore,
}

/// An injected fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The command at this point fails without running (at a point without a command,
    /// nothing happens).
    Fail,
    /// The command at this point runs, then reports failure, as a command cut short after
    /// it took effect (only at [`Point::Publish`]).
    FailAfter,
    /// The driver stops here as if it had died: nothing further runs or is appended.
    Die,
}

/// No fault anywhere: the real build.
pub fn no_faults(_: Point) -> Option<Fault> {
    None
}

/// How an attempt or a reconciliation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// `merge.ended` merged; `rebased` as recorded.
    Merged { rebased: bool },
    /// `merge.ended` not merged, the build branch verified at V.
    NotMerged,
    /// The restoration could not be verified: nothing was appended and the attempt stays
    /// open; the reason.
    Unfinished(String),
    /// An injected driver death ([`Fault::Die`]).
    Died,
}

/// Runs the profile's full tests on a rebased commit, with its output in this folder of the build
/// folder: the run and its files. The last argument is asked after each entry that passed, before the
/// next one: its error ends the run. The error: the runner itself failed.
pub type RunTests<'a> = &'a dyn Fn(&str, &str, &dyn Fn() -> Result<(), String>) -> Result<Gated<(TestsRun, Vec<ResultFile>)>, String>;

/// What an attempt needs.
pub struct Ctx<'a> {
    /// The build's `events.jsonl`.
    pub log: &'a Path,
    pub clock: &'a dyn Clock,
    /// The build's own worktree.
    pub worktree: &'a Path,
    pub id: &'a str,
    /// The build branch (`lanefactory/<id>`).
    pub branch: &'a str,
    pub target: &'a str,
    /// The driver's stop flag.
    pub stop: &'a AtomicBool,
    pub limit: Duration,
    pub faults: &'a dyn Fn(Point) -> Option<Fault>,
    /// Whether a rebased commit is merged only after its tests passed (`build.created.merge_tests`).
    pub test_rebased: bool,
    pub tests: RunTests<'a>,
}

/// Why an attempt has no commit to publish.
enum Halt {
    /// A step failed: the branch goes back to V and the attempt ends not merged.
    Failed(String),
    /// The attempt has ended.
    Ended(Ended),
    /// The log cannot be appended to.
    Log(String),
}

/// A stop flag that is never set: the restoration and the reconciliation run to their end.
static NEVER: AtomicBool = AtomicBool::new(false);

/// The paths, under a worktree's git directory, whose presence means a Git operation is in
/// progress there.
const IN_PROGRESS: [&str; 6] = ["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG"];

/// The files, under a worktree's git directory, that name the branch a rebase or a bisect
/// started on (`refs/heads/<b>` for a rebase, `<b>` for a bisect).
const OPERATION_HEADS: [&str; 3] = ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START"];

fn first_line(b: &[u8]) -> String {
    String::from_utf8_lossy(b).lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// The git runner of the merge: [`run_limited`] with a stop flag and a limit.
struct Git<'a> {
    stop: &'a AtomicBool,
    limit: Duration,
}

impl Git<'_> {
    fn run(&self, cwd: &Path, args: &[&str]) -> Result<Output, String> {
        let os: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let name = args.first().copied().unwrap_or("");
        match run_limited(cwd, &os, self.stop, self.limit) {
            Ok(Gated::Done(o)) => Ok(o),
            Ok(Gated::Interrupted) => Err(format!("git {name} was stopped")),
            Err(e) => Err(format!("git {name}: {e}")),
        }
    }

    /// The command's trimmed stdout when it exits 0, else an error with git's first line.
    fn ok(&self, cwd: &Path, args: &[&str]) -> Result<String, String> {
        let o = self.run(cwd, args)?;
        if !o.status.success() {
            return Err(format!("git {} failed: {}", args.first().copied().unwrap_or(""), first_line(&o.stderr)));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    /// `git merge-base --is-ancestor a b`: exit 0 yes, 1 no, anything else an error.
    fn is_ancestor(&self, cwd: &Path, a: &str, b: &str) -> Result<bool, String> {
        let o = self.run(cwd, &["merge-base", "--is-ancestor", a, b])?;
        match o.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(format!("git merge-base failed: {}", first_line(&o.stderr))),
        }
    }

    /// The commit a ref names, `None` when it names none.
    fn tip(&self, cwd: &Path, refname: &str) -> Option<String> {
        self.ok(cwd, &["rev-parse", "--verify", "--quiet", &format!("{refname}^{{commit}}")]).ok().filter(|s| !s.is_empty())
    }

    /// The commit a ref names: `Ok(None)` when Git says it names none (exit 1), an error
    /// when Git could not answer.
    fn tip_checked(&self, cwd: &Path, refname: &str) -> Result<Option<String>, String> {
        let o = self.run(cwd, &["rev-parse", "--verify", "--quiet", &format!("{refname}^{{commit}}")])?;
        match o.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())),
            Some(1) => Ok(None),
            _ => Err(format!("git rev-parse failed: {}", first_line(&o.stderr))),
        }
    }

    /// Whether `target_ref` holds `m` (`m` is an ancestor of its tip); a target ref that
    /// names no commit holds nothing.
    fn holds(&self, cwd: &Path, target_ref: &str, m: &str) -> Result<bool, String> {
        match self.tip_checked(cwd, target_ref)? {
            None => Ok(false),
            Some(_) => self.is_ancestor(cwd, m, target_ref),
        }
    }

    /// The paths of `names` under the git directory of the worktree at `cwd`.
    fn git_paths(&self, cwd: &Path, names: &[&str]) -> Result<Vec<PathBuf>, String> {
        let mut args = vec!["rev-parse"];
        for p in names {
            args.extend(["--git-path", p]);
        }
        let out = self.ok(cwd, &args)?;
        let paths: Vec<PathBuf> = out
            .lines()
            .map(|p| {
                let p = Path::new(p);
                if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) }
            })
            .collect();
        if paths.len() != names.len() {
            return Err("git rev-parse --git-path gave an unexpected answer".into());
        }
        Ok(paths)
    }

    /// The Git operations in progress in the worktree at `cwd` ([`IN_PROGRESS`]).
    fn in_progress(&self, cwd: &Path) -> Result<Vec<&'static str>, String> {
        let paths = self.git_paths(cwd, &IN_PROGRESS)?;
        Ok(IN_PROGRESS.iter().zip(paths).filter(|(_, p)| p.symlink_metadata().is_ok()).map(|(name, _)| *name).collect())
    }

    /// Whether a rebase or a bisect in the worktree at `cwd` (both detach HEAD) started on
    /// `target`: Git counts the branch as in use there.
    fn operates_on(&self, cwd: &Path, target: &str) -> Result<bool, String> {
        let full = format!("refs/heads/{target}");
        for p in self.git_paths(cwd, &OPERATION_HEADS)? {
            match std::fs::read_to_string(&p) {
                Ok(s) if s.trim() == full || s.trim() == target => return Ok(true),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
            }
        }
        Ok(false)
    }

    /// The untracked files of the worktree at `cwd` that are not ignored, each ended by a NUL.
    fn untracked(&self, cwd: &Path) -> Result<Vec<u8>, String> {
        let o = self.run(cwd, &["ls-files", "-z", "--others", "--exclude-standard"])?;
        if !o.status.success() {
            return Err(format!("git ls-files failed: {}", first_line(&o.stderr)));
        }
        Ok(o.stdout)
    }

    /// The worktree at `cwd` has its symbolic HEAD on `branch_ref`, its tip at `tip`, no
    /// tracked change and no Git operation in progress (steps 2 and 8).
    fn ready(&self, cwd: &Path, branch_ref: &str, tip: &str) -> Result<(), String> {
        let head = self.ok(cwd, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|_| format!("HEAD of {} is not on a branch", cwd.display()))?;
        if head != branch_ref {
            return Err(format!("HEAD of {} is on {head}, not {branch_ref}", cwd.display()));
        }
        if self.ok(cwd, &["rev-parse", "HEAD"])? != tip {
            return Err(format!("{branch_ref} is not at {tip} in {}", cwd.display()));
        }
        if !self.ok(cwd, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
            return Err(format!("{} has tracked changes", cwd.display()));
        }
        let ops = self.in_progress(cwd)?;
        if !ops.is_empty() {
            return Err(format!("a Git operation is in progress in {} ({})", cwd.display(), ops.join(", ")));
        }
        Ok(())
    }
}

/// The worktrees `git worktree list --porcelain` shows on `target_ref`.
pub fn worktrees_on(porcelain: &str, target_ref: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current: Option<&str> = None;
    for line in porcelain.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            current = Some(p);
        } else if line.strip_prefix("branch ") == Some(target_ref)
            && let Some(p) = current
        {
            out.push(PathBuf::from(p));
        }
    }
    out
}

/// The worktrees `git worktree list --porcelain` shows on a detached HEAD.
pub fn detached_worktrees(porcelain: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current: Option<&str> = None;
    for line in porcelain.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            current = Some(p);
        } else if line == "detached"
            && let Some(p) = current
        {
            out.push(PathBuf::from(p));
        }
    }
    out
}

/// The build's worktree, as its setup step recorded it.
pub fn worktree_of(events: &[Event]) -> Option<PathBuf> {
    events.iter().find_map(|e| match &e.data {
        EventData::StepResult(StepResult { verdict: Verdict::Ok, detail: ResultDetail::Setup(d), .. }) => d.worktrees.get(MAIN_REPO).map(PathBuf::from),
        _ => None,
    })
}

fn append(log: &Path, clock: &dyn Clock, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, Refusal>) -> Result<(), String> {
    log::append(log, clock, guard).map(|_| ()).map_err(|e| format!("cannot append to the build log: {e}"))
}

/// Appends the `merge.ended` that `guard` gives; the same append writes the handoff's section on
/// the merge.
fn append_ending(log: &Path, clock: &dyn Clock, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, Refusal>) -> Result<(), String> {
    let paths = BuildPaths { dir: log.parent().unwrap_or(Path::new("")).to_path_buf() };
    let with_handoff = |f: &Fold| -> Result<_, GuardError> {
        let events = guard(f)?;
        record::add_merge(&paths, f, &events)?;
        Ok(events)
    };
    log::append(log, clock, with_handoff).map(|_| ()).map_err(|e| format!("cannot append to the build log: {e}"))
}

/// The `merge.ended` of the one repository, whose target now holds `commit`.
fn merged(rebased: bool, commit: &str) -> MergeEnded {
    MergeEnded { repo: MAIN_REPO.to_string(), merged: true, rebased, commit: Some(commit.to_string()), tool: None }
}

fn not_merged() -> MergeEnded {
    MergeEnded { repo: MAIN_REPO.to_string(), merged: false, rebased: false, commit: None, tool: None }
}

/// The one stderr line of a restoration that could not be verified (step 10).
fn unfinished_line(id: &str, why: &str) {
    eprintln!(
        "lanefactory: the merge attempt of build {id} could not be undone ({why}); it stays attempting until lanefactory resume-build {id} or lanefactory cancel-build {id} finishes it"
    );
}

/// Step 10 (and step 12): the build branch and worktree back at V. A rebase left in
/// progress in the build's own worktree (a driver that died during it) is aborted first;
/// then, with the symbolic HEAD rechecked to be the build branch, `git reset --hard V`;
/// then the tip, the HEAD and the absence of any operation in progress are verified.
/// Once tests of the merge may have run (`before`, the file [`MERGE_UNTRACKED`], is there), what
/// they did to the build worktree is undone too: a bisect or a `git am` ends, HEAD goes back on the
/// build branch, and the untracked files that `before` does not name are removed.
/// A failure names an `index.lock` left in the build worktree (a git command stopped by the
/// limit or the stop flag can leave it), which only a manual removal clears.
fn restore(wt: &Path, branch: &str, v: &str, before: &Path, limit: Duration, faults: &dyn Fn(Point) -> Option<Fault>) -> Result<(), String> {
    restore_steps(wt, branch, v, before, limit, faults).map_err(|e| {
        let lock = Git { stop: &NEVER, limit }.git_paths(wt, &["index.lock"]).ok().and_then(|p| p.into_iter().next()).filter(|p| p.exists());
        match lock {
            Some(p) => format!("{e}; remove {} if no git command is running there", p.display()),
            None => e,
        }
    })
}

fn restore_steps(wt: &Path, branch: &str, v: &str, before: &Path, limit: Duration, faults: &dyn Fn(Point) -> Option<Fault>) -> Result<(), String> {
    let g = Git { stop: &NEVER, limit };
    let before = match std::fs::read(before) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", before.display())),
    };
    if !wt.is_dir() {
        return Err(format!("the build worktree {} is gone", wt.display()));
    }
    let ops = g.in_progress(wt)?;
    if ops.iter().any(|o| o.starts_with("rebase-")) {
        let _ = g.run(wt, &["rebase", "--abort"]);
    }
    // `git rebase --abort` refuses a `git am` in progress.
    if before.is_some() && ops.contains(&"rebase-apply") && g.in_progress(wt)?.contains(&"rebase-apply") {
        let _ = g.run(wt, &["am", "--quit"]);
    }
    let branch_ref = format!("refs/heads/{branch}");
    let on_branch = || g.ok(wt, &["symbolic-ref", "--quiet", "HEAD"]).is_ok_and(|h| h == branch_ref);
    if before.is_some() && !on_branch() {
        // Another worktree on the branch would have it moved under its feet.
        if let Some(w) = worktrees_on(&g.ok(wt, &["worktree", "list", "--porcelain"])?, &branch_ref).first() {
            return Err(format!("{branch} is checked out in {}", w.display()));
        }
        g.ok(wt, &["symbolic-ref", "HEAD", &branch_ref])?;
    }
    if !on_branch() {
        return Err(format!("HEAD of the build worktree is not on {branch}"));
    }
    if faults(Point::Restore) == Some(Fault::Fail) {
        return Err("git reset failed: injected".into());
    }
    g.ok(wt, &["reset", "--hard", "--quiet", v])?;
    if let Some(before) = before {
        remove_new(&g, wt, &before)?;
        // Last, as its checkout fails on what the reset and the removal clear; it stays at HEAD.
        if ops.contains(&"BISECT_LOG") {
            let _ = g.run(wt, &["bisect", "reset", "HEAD"]);
        }
    }
    g.ready(wt, &branch_ref, v)
}

/// The most passes of [`remove_new`], far more than files that hide each other need: a process the
/// tests left that goes on writing files must not keep the merge there for ever.
const REMOVAL_PASSES: usize = 100;

/// Removes the untracked files that `before` (as [`Git::untracked`] gives them) does not name and
/// the folders this leaves empty. Of a new repository inside the worktree, which Git shows as one
/// path, only `.git` goes at first: its other files are then judged one by one, as some may have
/// been there before and ignored ones stay. As a removal can bring such files to light, and those a
/// new `.gitignore` hid, this goes on until there is nothing to remove.
fn remove_new(g: &Git<'_>, wt: &Path, before: &[u8]) -> Result<(), String> {
    let kept: BTreeSet<&[u8]> = before.split(|b| *b == 0).collect();
    for _ in 0..REMOVAL_PASSES {
        let mut removed_any = false;
        for rel in g.untracked(wt)?.split(|b| *b == 0).filter(|p| !p.is_empty() && !kept.contains(p)) {
            let (path, removed) = match rel.strip_suffix(b"/") {
                Some(repo) => {
                    let path = wt.join(OsStr::from_bytes(repo)).join(".git");
                    let is_dir = path.symlink_metadata().is_ok_and(|m| m.is_dir());
                    let removed = if is_dir { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
                    (path, removed)
                }
                None => {
                    let path = wt.join(OsStr::from_bytes(rel));
                    let removed = std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
                    (path, removed)
                }
            };
            removed.map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
            removed_any = true;
            for dir in path.ancestors().skip(1).take_while(|d| *d != wt) {
                if std::fs::remove_dir(dir).is_err() {
                    break;
                }
            }
        }
        if !removed_any {
            return Ok(());
        }
    }
    Err(format!("untracked files keep coming up in {}", wt.display()))
}

impl Ctx<'_> {
    fn git(&self) -> Git<'_> {
        Git { stop: self.stop, limit: self.limit }
    }

    fn append(&self, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, Refusal>) -> Result<(), String> {
        append(self.log, self.clock, guard)
    }

    fn append_ending(&self, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, Refusal>) -> Result<(), String> {
        append_ending(self.log, self.clock, guard)
    }

    fn dies(&self, p: Point) -> bool {
        (self.faults)(p) == Some(Fault::Die)
    }

    fn fails(&self, p: Point) -> bool {
        (self.faults)(p) == Some(Fault::Fail)
    }

    /// [`Fault::FailAfter`] at the publication: the command `what` ran, then failed.
    fn failed_after(&self, what: &str) -> Result<(), String> {
        if (self.faults)(Point::Publish) == Some(Fault::FailAfter) {
            return Err(format!("{what} failed after it ran: injected"));
        }
        Ok(())
    }

    fn restore(&self, v: &str) -> Result<(), String> {
        restore(self.worktree, self.branch, v, &self.log.with_file_name(MERGE_UNTRACKED), self.limit, self.faults)
    }

    /// A failed step: the stderr line, the restoration (step 10), then `merge.ended` not
    /// merged, or nothing when the restoration cannot be verified.
    fn fail(&self, why: &str, v: &str) -> Result<Ended, String> {
        eprintln!("lanefactory: not merged into {}: {why}", self.target);
        match self.restore(v) {
            Ok(()) => {
                self.append_ending(|f| reducer::merge_ended(f, not_merged()))?;
                Ok(Ended::NotMerged)
            }
            Err(e) => {
                unfinished_line(self.id, &e);
                Ok(Ended::Unfinished(e))
            }
        }
    }

    /// Rebases the build branch, at V, onto `t`: the new tip.
    fn rebase(&self, t: &str) -> Result<String, Halt> {
        let g = self.git();
        let rebased = if self.fails(Point::Rebase) {
            Err("git rebase failed: injected".to_string())
        } else {
            g.ok(self.worktree, &["rebase", "--no-update-refs", "--quiet", t])
        };
        if let Err(why) = rebased {
            if self.dies(Point::RebaseFailed) {
                return Err(Halt::Ended(Ended::Died));
            }
            let _ = Git { stop: &NEVER, limit: self.limit }.run(self.worktree, &["rebase", "--abort"]);
            return Err(Halt::Failed(why));
        }
        let branch_ref = format!("refs/heads/{}", self.branch);
        let head = g.ok(self.worktree, &["symbolic-ref", "--quiet", "HEAD"]).ok().filter(|h| *h == branch_ref);
        head.and_then(|_| g.tip(self.worktree, &branch_ref)).ok_or_else(|| Halt::Failed("the build branch cannot be read after the rebase".into()))
    }

    /// Steps 4 and 5: the tip T to publish onto and the commit R to merge there, `v` itself when
    /// the pinned `t` is its ancestor, else rebased onto T. With [`Ctx::test_rebased`] R then has a tree
    /// that passed the tests, and a target that moved during them is not published onto: V is
    /// rebased and tested again.
    fn tip_to_merge(&self, v: &str, mut t: String) -> Result<(String, String), Halt> {
        let g = self.git();
        let log = Halt::Log;
        let tree = |c: &str| g.ok(self.worktree, &["rev-parse", &format!("{c}^{{tree}}")]).map_err(Halt::Failed);
        let needs_rebase = !g.is_ancestor(self.worktree, &t, v).map_err(Halt::Failed)?;
        // What is there at V belongs to no test.
        let untracked = if needs_rebase && self.test_rebased { g.untracked(self.worktree).map_err(Halt::Failed)? } else { vec![] };
        // The commits whose tree passed.
        let mut passed: Vec<(String, String)> = vec![];
        let mut round = 1;
        loop {
            let r = if needs_rebase { self.rebase(&t)? } else { v.to_string() };
            if self.dies(Point::Rebased) {
                return Err(Halt::Ended(Ended::Died));
            }
            // Step 5: nothing to merge.
            if r == t {
                self.append_ending(|f| reducer::merge_ended(f, merged(false, &t))).map_err(log)?;
                return Err(Halt::Ended(Ended::Merged { rebased: false }));
            }
            if !needs_rebase || !self.test_rebased {
                return Ok((t, r));
            }
            if passed.is_empty() {
                passed.push((v.to_string(), tree(v)?));
            }
            let r_tree = tree(&r)?;
            let same = passed.iter().find(|(_, t)| *t == r_tree).map(|(c, _)| c.clone());
            self.test(&r, same, round, &untracked)?;
            passed.push((r.clone(), r_tree));
            let now = g.tip_checked(self.worktree, &format!("refs/heads/{}", self.target)).map_err(Halt::Failed)?;
            let now = now.ok_or_else(|| Halt::Failed(format!("the target branch {} is gone", self.target)))?;
            if now == t {
                return Ok((t, r));
            }
            let moved = MergeMoved { repo: MAIN_REPO.to_string(), t: now.clone() };
            self.append(|f| reducer::merge_moved(f, moved)).map_err(log)?;
            if self.dies(Point::Moved) {
                return Err(Halt::Ended(Ended::Died));
            }
            if round == TEST_ROUNDS {
                return Err(Halt::Failed(format!("the target moved during the tests {TEST_ROUNDS} times")));
            }
            (t, round) = (now, round + 1);
            if let Err(e) = self.restore(v) {
                unfinished_line(self.id, &e);
                return Err(Halt::Ended(Ended::Unfinished(e)));
            }
        }
    }

    /// `merge.tested` of the rebased commit `r`: without a run when `same_tree` has its tree and
    /// passed, else of the tests. An error unless it passed. `untracked`, the files that were there
    /// before, is on storage before a test starts, for the restoration of a driver that died.
    fn test(&self, r: &str, same_tree: Option<String>, round: usize, untracked: &[u8]) -> Result<(), Halt> {
        let short = r.get(..12).unwrap_or(r);
        let mut tested =
            MergeTested { repo: MAIN_REPO.to_string(), commit: r.to_string(), verdict: Verdict::Ok, reason: None, gates: vec![], files: vec![], same_tree };
        if tested.same_tree.is_none() {
            if self.dies(Point::Tests) {
                return Err(Halt::Ended(Ended::Died));
            }
            let before = self.log.with_file_name(MERGE_UNTRACKED);
            create_dir_synced(before.parent().unwrap_or(Path::new("")))
                .and_then(|()| replace_synced(&before, untracked))
                .map_err(|e| Halt::Failed(format!("cannot write {}: {e}", before.display())))?;
            let at_r = self.git().untracked(self.worktree).map_err(Halt::Failed)?;
            let unchanged = || self.as_before(r, &at_r).map_err(|why| event_line(&format!("{}: {why}", GateReason::WorktreeChanged.as_str())).to_string());
            match (self.tests)(r, &merge_dir(round), &unchanged) {
                Ok(Gated::Interrupted) => return Err(Halt::Failed(format!("the tests on the rebased commit {short} were stopped"))),
                Ok(Gated::Done((run, files))) => {
                    if run.verdict != Verdict::Ok {
                        tested.verdict = Verdict::Failed;
                        tested.reason = run.reason.filter(|_| run.decided_by.is_none());
                    }
                    (tested.gates, tested.files) = (run.gates, files);
                }
                Err(why) => (tested.verdict, tested.reason) = (Verdict::Failed, Some(event_line(&why).to_string())),
            }
        }
        let why = (tested.verdict != Verdict::Ok).then(|| {
            let how = match tested.decided_by() {
                Some(g) => format!("{} entry {} ({})", g.gate, g.index, g.reason.map_or("error", |r| r.as_str())),
                None => tested.reason.clone().unwrap_or_default(),
            };
            let see = tested.output().map(|p| format!("; see {}", self.log.with_file_name(p).display())).unwrap_or_default();
            format!("the tests did not pass on the rebased commit {short}: {how}{see}")
        });
        self.append(|f| reducer::merge_tested(f, tested)).map_err(Halt::Log)?;
        if self.dies(Point::Tested) {
            return Err(Halt::Ended(Ended::Died));
        }
        why.map_or(Ok(()), |why| Err(Halt::Failed(why)))
    }

    /// What the runner of the tests does not see: it compares the commit and the status, not the
    /// branch HEAD is on. The worktree must be on the build branch at `r`, with the untracked
    /// files `untracked`.
    fn as_before(&self, r: &str, untracked: &[u8]) -> Result<(), String> {
        let g = Git { stop: &NEVER, limit: self.limit };
        g.ready(self.worktree, &format!("refs/heads/{}", self.branch), r)?;
        let now = g.untracked(self.worktree)?;
        let (before, now): (BTreeSet<_>, BTreeSet<_>) = (untracked.split(|b| *b == 0).collect(), now.split(|b| *b == 0).collect());
        match before.symmetric_difference(&now).next() {
            Some(p) => Err(format!("untracked files changed in {} ({})", self.worktree.display(), String::from_utf8_lossy(p))),
            None => Ok(()),
        }
    }

    /// Step 8: compare-and-swap of the target ref when no worktree holds it, else
    /// `git merge --ff-only M` in the one worktree that holds it, once that worktree is
    /// checked to be on the target at T and clean. A target a rebase or a bisect started
    /// on in a worktree (HEAD detached there) is held by it. The publication
    /// command itself ignores the stop flag (only the limit applies): once it runs, the
    /// target may move, and a stop must not cut it short.
    fn publish(&self, t: &str, m: &str) -> Result<(), String> {
        let g = self.git();
        let target_ref = format!("refs/heads/{}", self.target);
        let list = g.ok(self.worktree, &["worktree", "list", "--porcelain"])?;
        for w in detached_worktrees(&list) {
            // A worktree whose folder is gone (prunable) has nothing in progress.
            if w.is_dir() && g.operates_on(&w, self.target)? {
                return Err(format!("a rebase or bisect of {} is in progress in {}", self.target, w.display()));
            }
        }
        let publisher = Git { stop: &NEVER, limit: self.limit };
        match worktrees_on(&list, &target_ref).as_slice() {
            [] => {
                if self.fails(Point::Publish) {
                    return Err("git update-ref failed: injected".into());
                }
                let msg = format!("lanefactory: merge {}", self.branch);
                publisher.ok(self.worktree, &["update-ref", "-m", &msg, &target_ref, m, t])?;
                self.failed_after("git update-ref")
            }
            [w] => {
                g.ready(w, &target_ref, t)?;
                if self.fails(Point::Publish) {
                    return Err("git merge failed: injected".into());
                }
                publisher.ok(w, &["merge", "--ff-only", "--quiet", m])?;
                self.failed_after("git merge")
            }
            _ => Err(format!("{} is checked out in more than one worktree", self.target)),
        }
    }
}

/// One merge attempt for the verified commit `v` (steps 2 to 10). `Err` only when the log
/// cannot be appended to.
pub fn attempt(c: &Ctx<'_>, v: &str) -> Result<Ended, String> {
    let g = c.git();
    let target_ref = format!("refs/heads/{}", c.target);
    let branch_ref = format!("refs/heads/{}", c.branch);
    // Step 2: the preconditions; T pinned.
    let t = g.tip(c.worktree, &target_ref);
    let started = MergeStarted { repo: MAIN_REPO.to_string(), target: c.target.to_string(), t: t.clone(), v: v.to_string() };
    let ready = match &t {
        Some(_) => g.ready(c.worktree, &branch_ref, v),
        None => Err(format!("the target branch {} cannot be read", c.target)),
    };
    if let Err(why) = ready {
        c.append_ending(|f| reducer::merge_refused(f, started))?;
        eprintln!("lanefactory: not merged into {}: {why}", c.target);
        return Ok(Ended::NotMerged);
    }
    let pinned = t.expect("checked");
    // Step 3.
    c.append(|f| reducer::merge_started(f, started))?;
    if c.dies(Point::Started) {
        return Ok(Ended::Died);
    }
    // Steps 4 and 5, with the tests on a rebased commit when the build has them.
    let (t, r) = match c.tip_to_merge(v, pinned) {
        Ok(tips) => tips,
        Err(Halt::Failed(why)) => return c.fail(&why, v),
        Err(Halt::Ended(ended)) => return Ok(ended),
        Err(Halt::Log(e)) => {
            let _ = c.restore(v);
            return Err(e);
        }
    };
    // Step 6: M by plumbing, parents T and R, R's tree; signed when commit.gpgsign is true.
    let made = (|| -> Result<String, String> {
        let tree = g.ok(c.worktree, &["rev-parse", &format!("{r}^{{tree}}")])?;
        let sign = g.run(c.worktree, &["config", "--bool", "--get", "commit.gpgsign"])?;
        let sign = sign.status.success() && String::from_utf8_lossy(&sign.stdout).trim() == "true";
        if c.fails(Point::CommitTree) {
            return Err("git commit-tree failed: injected".into());
        }
        let msg = format!("Merge {}", c.branch);
        let mut args = vec!["commit-tree"];
        if sign {
            args.push("-S");
        }
        args.extend([tree.as_str(), "-p", t.as_str(), "-p", r.as_str(), "-m", msg.as_str()]);
        let m = g.ok(c.worktree, &args)?;
        if m.is_empty() { Err("git commit-tree gave no commit".into()) } else { Ok(m) }
    })();
    let m = match made {
        Ok(m) => m,
        Err(why) => return c.fail(&why, v),
    };
    // Step 7.
    if let Err(e) = c.append(|f| reducer::merge_prepared(f, MergePrepared { repo: MAIN_REPO.to_string(), r: r.clone(), m: m.clone() })) {
        let _ = c.restore(v);
        return Err(e);
    }
    if c.dies(Point::Prepared) {
        return Ok(Ended::Died);
    }
    // Step 8. A publication that failed may still have moved the target (a command cut
    // short by the limit after the ref moved, as `post-merge` runs after it): the target
    // is asked whether it holds M before anything is undone.
    if let Err(why) = c.publish(&t, &m) {
        match (Git { stop: &NEVER, limit: c.limit }).holds(c.worktree, &target_ref, &m) {
            Ok(false) => return c.fail(&why, v),
            Ok(true) => eprintln!("lanefactory: {why}; {} holds the merge commit all the same", c.target),
            Err(e) => {
                let why = format!("{why}; whether {} holds the merge commit cannot be read: {e}", c.target);
                unfinished_line(c.id, &why);
                return Ok(Ended::Unfinished(why));
            }
        }
    }
    if c.dies(Point::Published) {
        return Ok(Ended::Died);
    }
    // Step 9: the build branch stays at R.
    let rebased = r != v;
    c.append_ending(|f| reducer::merge_ended(f, merged(rebased, &m)))?;
    Ok(Ended::Merged { rebased })
}

/// Step 12: ends an open attempt (`merge.started` without `merge.ended`) from the log and
/// Git alone, without definitions, runtime or environment file. With `merge.prepared` and
/// M an ancestor of the target tip: merged. Otherwise the restoration of step 10 and not
/// merged; a restoration that cannot be verified appends nothing ([`Ended::Unfinished`]).
/// The `merge.ended` names this lanefactory when another one created the build.
/// `Err` only when the log cannot be appended to.
pub fn reconcile(
    log: &Path,
    clock: &dyn Clock,
    fold: &Fold,
    events: &[Event],
    limit: Duration,
    faults: &dyn Fn(Point) -> Option<Fault>,
) -> Result<Ended, String> {
    let (Some(b), Some(st)) = (fold.build.as_ref(), fold.merge.as_ref().filter(|m| m.ended.is_none())) else {
        return Err("internal error: no open merge attempt to reconcile".into());
    };
    let repo = b.only_repo();
    if let Some(p) = &st.prepared {
        let g = Git { stop: &NEVER, limit };
        let target_ref = format!("refs/heads/{}", st.target);
        match g.holds(Path::new(&repo.repo), &target_ref, &p.m) {
            Ok(true) => {
                let rebased = p.r != st.v;
                append_ending(log, clock, |f| reducer::merge_reconciled(f, merged(rebased, &p.m), crate::BUILD))?;
                return Ok(Ended::Merged { rebased });
            }
            Ok(false) => {}
            Err(why) => {
                unfinished_line(&b.id, &why);
                return Ok(Ended::Unfinished(why));
            }
        }
    }
    let Some(wt) = worktree_of(events) else {
        let why = "the build's setup recorded no worktree".to_string();
        unfinished_line(&b.id, &why);
        return Ok(Ended::Unfinished(why));
    };
    // A build worktree that is gone leaves nothing to restore when the build branch is at
    // V or gone too.
    if !wt.exists() {
        let g = Git { stop: &NEVER, limit };
        let branch_ref = format!("refs/heads/{}", repo.branch);
        let why = match g.tip_checked(Path::new(&repo.repo), &branch_ref) {
            Ok(None) => None,
            Ok(Some(tip)) if tip == st.v => None,
            Ok(Some(tip)) => Some(format!("the build worktree {} is gone and {} is at {tip}, not at {}", wt.display(), repo.branch, st.v)),
            Err(e) => Some(e),
        };
        if let Some(why) = why {
            unfinished_line(&b.id, &why);
            return Ok(Ended::Unfinished(why));
        }
        append_ending(log, clock, |f| reducer::merge_reconciled(f, not_merged(), crate::BUILD))?;
        return Ok(Ended::NotMerged);
    }
    match restore(&wt, &repo.branch, &st.v, &log.with_file_name(MERGE_UNTRACKED), limit, faults) {
        Ok(()) => {
            append_ending(log, clock, |f| reducer::merge_reconciled(f, not_merged(), crate::BUILD))?;
            Ok(Ended::NotMerged)
        }
        Err(why) => {
            unfinished_line(&b.id, &why);
            Ok(Ended::Unfinished(why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_on_the_target() {
        let list = "worktree /r\nHEAD aaa\nbranch refs/heads/main\n\nworktree /s/wt/b\nHEAD bbb\nbranch refs/heads/lanefactory/b\n\nworktree /t\nHEAD ccc\ndetached\n\nworktree /bare\nbare\n";
        assert_eq!(worktrees_on(list, "refs/heads/main"), [PathBuf::from("/r")]);
        assert_eq!(worktrees_on(list, "refs/heads/lanefactory/b"), [PathBuf::from("/s/wt/b")]);
        assert!(worktrees_on(list, "refs/heads/dev").is_empty());
        assert!(worktrees_on(list, "refs/heads/mai").is_empty(), "the whole ref name");
        assert_eq!(detached_worktrees(list), [PathBuf::from("/t")]);
        assert!(detached_worktrees("worktree /r\nHEAD aaa\nbranch refs/heads/main\n").is_empty());
    }

    #[test]
    fn no_faults_in_a_real_build() {
        for p in [Point::Started, Point::Rebase, Point::Publish, Point::Restore] {
            assert_eq!(no_faults(p), None);
        }
        assert_eq!(GIT_LIMIT, Duration::from_secs(60));
    }
}
