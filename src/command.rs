//! The command of a lane script (`lane.run`, `docs/m2-contract.md` section 14) between its exit
//! and its record: what it changed is committed by the engine, or kept under refs and taken back.
//!
//! A run starts at the logged head with a clean worktree. The receipt, written before the branch
//! moves, is the point from which the command does not run again: a driver that finds one after a
//! crash completes the call from it ([`Execution::complete`]). Without one what still runs is stopped
//! ([`stop_leftovers`]), the leftovers are kept and taken back ([`crate::restore`]), and the command
//! runs again with the same run id.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::cancel::StopTimes;
use crate::event::{Artifact, ResultBy, ResultDetail, ResultFile, RunDetail, Snapshot, StepRef, StepResult, Verdict};
use crate::gate::CommandRun;
use crate::layout::{BuildPaths, RUN_PROCESS, RUN_RECEIPT, RUN_STDERR, RUN_STDOUT, RUNS, replace_synced, run_dir};
use crate::restore::{self, Index, Place, Restored, commit_of, git, ok, output, text};
use crate::sha256;
use crate::util::{ProcessStat, process_stat};
use crate::work::Work;

/// The variable that has the run id; a process that has it belongs to that execution.
pub const RUN_ID_VAR: &str = "LANEFACTORY_RUN_ID";
/// The variable that has the path of the build's goal file.
const GOAL_VAR: &str = "LANEFACTORY_GOAL";
/// The most of stdout the script gets, in bytes.
pub const OUTPUT_MAX: usize = 256 * 1024;
/// The most of stderr the script gets, in bytes: its end.
pub const ERRORS_MAX: usize = 8 * 1024;
/// The version of the receipt.
const RECEIPT_V: u32 = 1;

/// Where a test may end the driver as if it was killed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// The command has ended, nothing is stored.
    Ran,
    /// The commit is made, on no branch and without a receipt.
    Committed,
    /// The receipt is stored; branch and worktree are as the command left them.
    Receipt,
    /// Branch and worktree are where the call leaves them; nothing is in the log.
    Moved,
}

/// The id of one execution on purpose: the same for every try of a call after a crash or a stop,
/// another one after `--from` (which gives the call a new first step) and for other arguments.
pub fn run_id(build: &str, call: &str, first_step: u32, args_sha256: &str) -> String {
    sha256::hex(format!("{build}\n{call}\n{first_step}\n{args_sha256}").as_bytes())[..32].to_string()
}

/// An output file as the receipt has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub bytes: u64,
    pub sha256: String,
}

impl Output {
    fn of(path: &Path) -> Result<Output, String> {
        let broken = |e| format!("cannot read the output {}: {e}", path.display());
        let bytes = std::fs::metadata(path).map_err(broken)?.len();
        Ok(Output { bytes, sha256: sha256::file_hex(path).map_err(broken)? })
    }
}

/// `receipt.json`: what a finished command did, and what the call comes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub v: u32,
    pub run_id: String,
    pub call: String,
    pub args_sha256: String,
    /// The commit the command started at.
    pub start: String,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub stdout: Output,
    pub stderr: Output,
    /// The head after the call: a commit on `start`, or `start`.
    pub commit: String,
    /// What the command changed and the call does not keep.
    pub refs: Vec<String>,
}

/// `process.json`: the process a command was started as, the leader of its group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    pid: u32,
    /// As [`crate::util::process_start_time`] gives it, and its clock ticks.
    started: String,
    ticks: u64,
    session: u32,
}

impl Started {
    /// Whether the process with these facts is in the group of this command.
    fn has(&self, s: &ProcessStat) -> bool {
        let boot = |started: &str| started.rsplit_once(':').map(|(b, _)| b.to_string());
        s.pgid == self.pid && s.session == self.session && s.ticks >= self.ticks && boot(&s.started) == boot(&self.started)
    }
}

/// Whether a process with this environment is of the execution `run_id` of the build whose goal file
/// is `goal`. A build under another state root can have the same run id, but not the same goal file.
fn is_of(environ: &[u8], run_id: &str, goal: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let var = |name: &str| environ.split(|b| *b == 0).find_map(|v| v.strip_prefix(name.as_bytes())?.strip_prefix(b"="));
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    var(RUN_ID_VAR) == Some(run_id.as_bytes()) && var(GOAL_VAR).is_none_or(|g| real(Path::new(std::ffi::OsStr::from_bytes(g))) == real(goal))
}

/// The living processes of the execution `run_id` of the build with this goal file: those with its id
/// in their environment, also outside its group, and those of the group `of`.
fn processes_of(run_id: &str, goal: &Path, of: Option<&Started>) -> std::io::Result<Vec<u32>> {
    // A pid is not given to a new process while a group has it as its id: another process with the
    // pid of the leader means that the group is gone.
    let of = of.filter(|l| process_stat(l.pid).map_or(true, |s| s.started == l.started));
    let mut found = vec![];
    for entry in std::fs::read_dir("/proc")? {
        let Some(pid) = entry?.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // One that is gone by now, or has exited, writes nothing more.
        let Ok(stat) = process_stat(pid) else { continue };
        if pid <= 1 || pid == std::process::id() || matches!(stat.state, 'Z' | 'X') {
            continue;
        }
        let marked = || std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|e| is_of(&e, run_id, goal));
        if of.is_some_and(|l| l.has(&stat)) || marked() {
            found.push(pid);
        }
    }
    Ok(found)
}

/// Stops every process of the execution `run_id` of a build: TERM, the grace, KILL.
/// Whether there was one; an error when something still runs, for it could write into what comes next.
fn stop_processes(paths: &BuildPaths, run_id: &str, times: StopTimes) -> Result<bool, String> {
    // Without the file the driver died before it could write it; the environment still tells.
    let leader: Option<Started> = std::fs::read(paths.resolve(&run_dir(run_id)).join(RUN_PROCESS)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let goal = paths.goal();
    let living = || processes_of(run_id, &goal, leader.as_ref()).map_err(|e| format!("cannot see whether the command with run id {run_id} still runs: {e}"));
    let mut any = false;
    let mut left = vec![];
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let until = std::time::Instant::now() + times.grace;
        // Gone is what two looks in a row do not find: a process may start another during one.
        let mut quiet = 0;
        let mut told = vec![];
        loop {
            left = living()?;
            quiet = if left.is_empty() { quiet + 1 } else { 0 };
            if quiet == 2 || (std::time::Instant::now() >= until && !left.is_empty()) {
                break;
            }
            any |= !left.is_empty();
            for pid in &left {
                if !told.contains(pid) {
                    // SAFETY: kill only sends a signal; the pid is above 1 and was just seen.
                    unsafe { libc::kill(*pid as libc::pid_t, signal) };
                    told.push(*pid);
                }
            }
            std::thread::sleep(times.poll.min(std::time::Duration::from_millis(20)));
        }
        if left.is_empty() {
            return Ok(any);
        }
    }
    let pids = left.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
    Err(format!("the command with run id {run_id} still runs after TERM and KILL (pid {pids}); stop it before the build goes on"))
}

/// Stops what a driver that died left of each command without a receipt; one with a receipt had
/// nothing left when that was written. Gives the run ids that had something left.
pub fn stop_leftovers(paths: &BuildPaths, times: StopTimes) -> Result<Vec<String>, String> {
    let runs = paths.resolve(RUNS);
    let entries = match std::fs::read_dir(&runs) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("cannot read {}: {e}", runs.display())),
    };
    let mut stopped = vec![];
    for entry in entries {
        let dir = entry.map_err(|e| format!("cannot read {}: {e}", runs.display()))?.path();
        if dir.join(RUN_RECEIPT).exists() {
            continue;
        }
        let run_id = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if stop_processes(paths, &run_id, times)? {
            stopped.push(run_id);
        }
    }
    Ok(stopped)
}

/// One execution: which call, where, and what is to become of its changes.
pub struct Execution<'a> {
    pub place: Place<'a>,
    pub paths: &'a BuildPaths,
    /// The number of the step, for the refs.
    pub n: u32,
    pub run_id: &'a str,
    pub call: &'a str,
    pub args_sha256: &'a str,
    /// The message of the commit the script asked for.
    pub commit: Option<&'a str>,
}

/// How an execution ended.
#[derive(Debug)]
pub enum Settled {
    /// With this receipt; branch and worktree are at its commit. The refs written on the way.
    Done(Box<Receipt>, Vec<String>),
    /// The command did what only the engine may do. Everything is back at the start, and what it
    /// left is under the refs.
    Refused(String, Vec<String>),
    /// A test ended the driver.
    Died,
}

impl Execution<'_> {
    fn file(&self, name: &str) -> std::path::PathBuf {
        self.paths.resolve(&run_dir(self.run_id)).join(name)
    }

    /// Notes the process the command was started as, for a resume after a crash.
    pub fn began(&self, pid: u32) -> std::io::Result<()> {
        let s = process_stat(pid)?;
        let started = Started { pid, started: s.started, ticks: s.ticks, session: s.session };
        replace_synced(&self.file(RUN_PROCESS), &serde_json::to_vec(&started).expect("a process serialises"))
    }

    /// Stops what the command, which has ended, left running, also outside its group; to be done
    /// before [`Execution::settle`], so that nothing of it writes into the next call. Whether there
    /// was something; an error when it still runs.
    pub fn quiesce(&self, times: StopTimes) -> Result<bool, String> {
        stop_processes(self.paths, self.run_id, times)
    }

    /// The receipt of an earlier try of this execution. An error: there is one that does not fit,
    /// so something changed it, its outputs or the repository.
    pub fn receipt(&self) -> Result<Option<Receipt>, String> {
        let file = self.file(RUN_RECEIPT);
        let bad = |what: &str| format!("{} {what}", file.display());
        let bytes = match std::fs::read(&file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(bad(&format!("cannot be read: {e}"))),
        };
        let r: Receipt = serde_json::from_slice(&bytes).map_err(|e| bad(&format!("is no receipt: {e}")))?;
        let own = (r.v, r.run_id.as_str(), r.call.as_str(), r.args_sha256.as_str(), r.start.as_str());
        if own != (RECEIPT_V, self.run_id, self.call, self.args_sha256, self.place.head) {
            return Err(bad("is not the receipt of this call at this commit"));
        }
        for (name, want) in [(RUN_STDOUT, &r.stdout), (RUN_STDERR, &r.stderr)] {
            if Output::of(&self.file(name))? != *want {
                return Err(bad(&format!("does not match {name} beside it")));
            }
        }
        if r.commit != r.start {
            let line = ok(git(&self.place, &["rev-list", "--parents", "-n", "1", &r.commit])).map_err(|e| bad(&format!("names a commit that is gone: {e}")))?;
            if line != format!("{} {}", r.commit, r.start) {
                return Err(bad("names a commit that is not one on its start"));
            }
        }
        Ok(Some(r))
    }

    /// Completes the call from the receipt of an earlier try: branch and worktree, which are clean at
    /// the start, go to its commit.
    pub fn complete(&self, r: &Receipt) -> Result<(), String> {
        if r.commit != r.start {
            self.move_branch(&r.commit)?;
        }
        self.clean()
    }

    /// What becomes of the command that has just ended as `ran`, with nothing of it left running.
    pub fn settle(&self, ran: CommandRun, dies: &dyn Fn(Point) -> bool) -> Result<Settled, String> {
        let at = &self.place;
        if dies(Point::Ran) {
            return Ok(Settled::Died);
        }
        if let Some(what) = self.moved()? {
            return self.refused(&format!("{what}; only lanefactory commits and moves the branch of a build (run(commit=) has it commit)"));
        }
        let succeeded = ran.exit == Some(0) && !ran.timed_out;
        if succeeded && self.commit.is_none() {
            let changed = self.tracked_changes()?;
            if let Some(first) = changed.first() {
                let more = if changed.len() > 1 { format!(" and {} more", changed.len() - 1) } else { String::new() };
                return self.refused(&format!("changed the tracked file {first}{more} without run(commit=), which has lanefactory commit such changes"));
            }
        }
        let receipt = |commit: &str, refs: Vec<String>| -> Result<Receipt, String> {
            let r = Receipt {
                v: RECEIPT_V,
                run_id: self.run_id.into(),
                call: self.call.into(),
                args_sha256: self.args_sha256.into(),
                start: at.head.into(),
                exit: ran.exit,
                signal: ran.signal,
                timed_out: ran.timed_out,
                stdout: Output::of(&self.file(RUN_STDOUT))?,
                stderr: Output::of(&self.file(RUN_STDERR))?,
                commit: commit.into(),
                refs,
            };
            let mut bytes = serde_json::to_vec_pretty(&r).expect("a receipt serialises");
            bytes.push(b'\n');
            let file = self.file(RUN_RECEIPT);
            replace_synced(&file, &bytes).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
            Ok(r)
        };
        let message = self.commit.filter(|_| succeeded);
        if let Some(message) = message {
            let tree = self.tree("--all")?;
            let commit = if tree == ok(git(at, &["rev-parse", &format!("{}^{{tree}}", at.head)]))? {
                at.head.to_string()
            } else {
                commit_of(at, &tree, at.head, message)?
            };
            if dies(Point::Committed) {
                return Ok(Settled::Died);
            }
            let r = receipt(&commit, vec![])?;
            if dies(Point::Receipt) {
                return Ok(Settled::Died);
            }
            // The index takes the commit first, so that a file only the command staged, though it is
            // ignored, stays; and a file that is as the commit has it is not written again.
            ok(git(at, &["read-tree", &commit]))?;
            let _ = output(git(at, &["update-index", "-q", "--refresh"]));
            self.move_branch(&commit)?;
            self.clean()?;
            return Ok(if dies(Point::Moved) { Settled::Died } else { Settled::Done(Box::new(r), vec![]) });
        }
        let saved = restore::save(at, self.n, None, &|_| false)?.expect("nothing ends the driver");
        let r = receipt(at.head, saved.refs.clone())?;
        if dies(Point::Receipt) {
            return Ok(Settled::Died);
        }
        let Restored::Done(refs) = restore::go(at, self.n, saved, &|_| false)? else { unreachable!("nothing ends the driver") };
        Ok(if dies(Point::Moved) { Settled::Died } else { Settled::Done(Box::new(r), refs) })
    }

    /// What the command did to HEAD or the branch, if anything.
    fn moved(&self) -> Result<Option<String>, String> {
        let at = &self.place;
        let of = |args: &[&str]| output(git(at, args)).map(|o| if o.status.success() { text(&o) } else { String::new() });
        let branch = format!("refs/heads/{}", at.branch);
        let on = of(&["symbolic-ref", "-q", "HEAD"])?;
        Ok(if on != branch {
            let to = on.strip_prefix("refs/heads/").map_or("a detached HEAD".to_string(), |b| format!("branch {b}"));
            Some(format!("switched from the build's branch to {to}"))
        } else if of(&["rev-parse", "-q", "--verify", &format!("{branch}^{{commit}}")])? != at.head {
            Some("moved the build's branch".into())
        } else {
            None
        })
    }

    fn refused(&self, what: &str) -> Result<Settled, String> {
        let Restored::Done(refs) = restore::restore(&self.place, self.n, &|_| false)? else { unreachable!("nothing ends the driver") };
        let kept = if refs.is_empty() { "it left nothing to keep".to_string() } else { format!("what it left is kept as {}", refs.join(", ")) };
        Ok(Settled::Refused(format!("the command of {} {what}; branch and worktree are back, and {kept}", self.call), refs))
    }

    /// The tree of the start with the changes of the worktree that `git add <which>` takes.
    fn tree(&self, which: &str) -> Result<String, String> {
        let index = Index::new(&self.place, "run")?;
        ok(index.git(&self.place, &["read-tree", self.place.head]))?;
        let mut add = index.git(&self.place, &["add", which, "--", "."]);
        restore::synced(&mut add);
        ok(add)?;
        let mut write = index.git(&self.place, &["write-tree"]);
        restore::synced(&mut write);
        ok(write)
    }

    /// The files of the start that differ in the worktree or in the index.
    fn tracked_changes(&self) -> Result<Vec<String>, String> {
        let at = &self.place;
        let mut paths = restore::changed_files(at.worktree, at.head, &self.tree("--update")?)?;
        let staged = ok(git(at, &["diff-index", "--cached", "--name-only", "--no-renames", "--diff-filter=a", at.head, "--"]))?;
        paths.extend(staged.lines().map(str::to_string));
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    /// Moves the branch from the start, and from nowhere else, to `commit`, and the worktree with it.
    fn move_branch(&self, commit: &str) -> Result<(), String> {
        let at = &self.place;
        if commit != at.head {
            let mut update = git(at, &["update-ref", &format!("refs/heads/{}", at.branch), commit, at.head]);
            restore::synced(&mut update);
            ok(update)?;
        }
        ok(git(at, &["checkout", "-q", "-f", "-B", at.branch, commit])).map(|_| ())
    }

    fn clean(&self) -> Result<(), String> {
        let left = ok(git(&self.place, &["status", "--porcelain", "--untracked-files=normal"]))?;
        match left.lines().next() {
            None => Ok(()),
            Some(first) => Err(format!("the worktree {} is not clean after the command of {}: {first}", self.place.worktree.display(), self.call)),
        }
    }
}

impl Receipt {
    /// The `step.result` of `step` that this receipt, as it is on storage, comes to.
    pub fn result(&self, step: &StepRef, paths: &BuildPaths) -> Result<StepResult, String> {
        let dir = run_dir(&self.run_id);
        let receipt = format!("{dir}/{RUN_RECEIPT}");
        let sha256 = sha256::file_hex(&paths.resolve(&receipt)).map_err(|e| format!("cannot read {receipt}: {e}"))?;
        let detail = RunDetail { exit: self.exit, signal: self.signal, timed_out: self.timed_out, run_id: self.run_id.clone(), receipt: receipt.clone() };
        let file = |name: &str, o: &Output| ResultFile { path: format!("{dir}/{name}"), sha256: o.sha256.clone() };
        let made = (self.commit != self.start).then(|| Artifact::at_snapshot("commit", &Snapshot::of_only_repo(&self.commit)));
        Ok(StepResult {
            block: step.block.clone(),
            kind: Work::Run.kind(),
            attempt: step.attempt,
            verdict: if detail.ok() { Verdict::Ok } else { Verdict::Rejected },
            by: ResultBy::Driver,
            reason: None,
            artifacts: made.into_iter().collect(),
            files: vec![file(RUN_STDOUT, &self.stdout), file(RUN_STDERR, &self.stderr), ResultFile { path: receipt, sha256 }],
            detail: ResultDetail::Run(detail),
        })
    }
}

/// The file `name` of the finished command `result`, absolute; an error when it is not as recorded.
pub fn output_file(paths: &BuildPaths, result: &StepResult, name: &str) -> Result<std::path::PathBuf, String> {
    let file = result.files.iter().find(|f| f.path.rsplit('/').next() == Some(name)).ok_or_else(|| format!("the result names no {name}"))?;
    let path = paths.resolve(&file.path);
    match sha256::file_hex(&path) {
        Ok(got) if got == file.sha256 => Ok(path),
        Ok(_) => Err(format!("{} does not match its recorded sha256", path.display())),
        Err(e) => Err(format!("{} cannot be read: {e}", path.display())),
    }
}

/// The first at most `max` bytes of a file as text, cut between two characters; what is not UTF-8
/// becomes replacement characters.
pub fn head_of(path: &Path, max: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        bytes.truncate(start_of_char(&bytes, max));
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // A replacement character is longer than the byte it stands for.
    text.truncate((0..=max.min(text.len())).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0));
    Ok(text)
}

/// Where the character that holds the byte at `at` starts.
fn start_of_char(bytes: &[u8], at: usize) -> usize {
    (at.saturating_sub(3)..=at).rev().find(|i| bytes[*i] & 0xC0 != 0x80).unwrap_or(at)
}

/// The last at most `max` bytes of a file as text, as [`head_of`].
pub fn tail_of(path: &Path, max: usize) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(max as u64)))?;
    let mut bytes = Vec::new();
    file.take(max as u64).read_to_end(&mut bytes)?;
    let cut = if len > max as u64 { bytes.iter().take(3).take_while(|b| **b & 0xC0 == 0x80).count() } else { 0 };
    Ok(crate::util::tail_bytes(&String::from_utf8_lossy(&bytes[cut..]), max).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn a_run_id_is_of_the_call_its_first_step_and_its_arguments() {
        let id = run_id("b", "fix", 3, "h");
        assert_eq!((id.len(), &id), (32, &run_id("b", "fix", 3, "h")));
        for other in [run_id("c", "fix", 3, "h"), run_id("b", "fix#2", 3, "h"), run_id("b", "fix", 4, "h"), run_id("b", "fix", 3, "i")] {
            assert_ne!(other, id);
        }
    }

    /// A process belongs to a command by its group or by its environment; a leader whose pid names
    /// another process has no group any more.
    #[test]
    fn what_is_left_of_a_command_is_found() {
        use std::os::unix::process::CommandExt;
        let goal = Path::new("/build/goal.md");
        // With its own goal: as a gate of a build, this test has the goal of that build around it.
        let sleeper = |id: &str| {
            let child = std::process::Command::new("sleep").arg("60").env(RUN_ID_VAR, id).env(GOAL_VAR, goal).process_group(0).spawn().unwrap();
            // The environment of a program that was just started is there a moment later.
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !std::fs::read(format!("/proc/{}/environ", child.id())).is_ok_and(|e| is_of(&e, id, goal)) {
                assert!(std::time::Instant::now() < until, "the environment of {id} does not show");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            child
        };
        let (mut a, mut b) = (sleeper("left-a"), sleeper("left-b"));
        let s = process_stat(a.id()).unwrap();
        let leader = Started { pid: a.id(), started: s.started, ticks: s.ticks, session: s.session };
        let processes_of = |id: &str, of: Option<&Started>| super::processes_of(id, goal, of);
        assert_eq!(processes_of("left-b", None).unwrap(), [b.id()]);
        assert_eq!(processes_of("none", Some(&leader)).unwrap(), [a.id()]);
        assert_eq!(processes_of("none", Some(&Started { started: "boot:x:1".into(), ..leader.clone() })).unwrap(), Vec::<u32>::new());
        for c in [&mut a, &mut b] {
            c.kill().unwrap();
        }
        // Exited and not collected is not left.
        crate::gate::stop_group(&mut b, std::time::Duration::from_secs(5)).unwrap();
        a.wait().unwrap();
        assert_eq!(processes_of("left-b", Some(&leader)).unwrap(), Vec::<u32>::new());
    }

    /// Two state roots can have builds of one name, whose commands then share their run id.
    #[test]
    fn a_process_of_another_build_with_the_same_run_id_is_not_ours() {
        let tmp = TempDir::new("command-goal");
        let goal = tmp.path().join("goal.md");
        std::fs::write(&goal, "g").unwrap();
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("alias")).unwrap();
        let of = |vars: &str| is_of(vars.replace(' ', "\0").as_bytes(), "id", &goal);
        let here = tmp.path().display();
        assert!(of(&format!("A=1 LANEFACTORY_GOAL={here}/goal.md LANEFACTORY_RUN_ID=id ")));
        assert!(of(&format!("LANEFACTORY_RUN_ID=id LANEFACTORY_GOAL={here}/alias/goal.md ")));
        assert!(of("LANEFACTORY_RUN_ID=id "));
        assert!(!of("LANEFACTORY_RUN_ID=id LANEFACTORY_GOAL=/other/goal.md "));
        assert!(!of(&format!("LANEFACTORY_RUN_ID=id2 LANEFACTORY_GOAL={here}/goal.md ")));
    }

    #[test]
    fn a_long_output_is_cut_between_characters() {
        let tmp = TempDir::new("command-cut");
        let file = tmp.path().join("out");
        let of = |bytes: &[u8], max: usize| {
            std::fs::write(&file, bytes).unwrap();
            (head_of(&file, max).unwrap(), tail_of(&file, max).unwrap())
        };
        assert_eq!(of("aéb".as_bytes(), 4), ("aéb".into(), "aéb".into()));
        assert_eq!(of("aéb".as_bytes(), 2), ("a".into(), "b".into()));
        assert_eq!(of("aéb".as_bytes(), 3), ("aé".into(), "éb".into()));
        assert_eq!(of("😀😀".as_bytes(), 7), ("😀".into(), "😀".into()));
        assert_eq!(of(b"", 4), (String::new(), String::new()));
        // Bytes that are no text stay within the limit too.
        let (head, tail) = of(&[0xFF; 100], 10);
        assert_eq!((head.as_str(), tail.as_str()), ("\u{FFFD}\u{FFFD}\u{FFFD}", "\u{FFFD}\u{FFFD}\u{FFFD}"));
        assert_eq!(of(b"ok\xFFok", 9), ("ok\u{FFFD}ok".into(), "ok\u{FFFD}ok".into()));
    }
}
