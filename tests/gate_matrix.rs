//! The gate runner and the `tests` adapter (contract section 6; section 9, test 8): the
//! matrix row by row on a real git worktree, and exit 101 through verify to implement
//! and back to a pass, replayed through the reducer.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use lanefactory::event::*;
use lanefactory::gate::{GateEnv, Gated, TestEntry, TestKind, run_gate, run_tests};
use lanefactory::layout::{Layout, gate_out};
use lanefactory::reducer;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=lanefactory-test", "-c", "user.email=lanefactory-test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A temp folder holding a git repository with one commit (`check.sh` exiting `code`)
/// and a build folder.
struct Repo {
    tmp: TempDir,
    work: PathBuf,
}

impl Repo {
    fn new(tag: &str, code: i32) -> Self {
        let tmp = TempDir::new(tag);
        let work = tmp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("check.sh"), format!("exit {code}\n")).unwrap();
        git(&work, &["add", "check.sh"]);
        git(&work, &["commit", "-q", "-m", "initial"]);
        Self { tmp, work }
    }

    fn head(&self) -> String {
        git(&self.work, &["rev-parse", "HEAD"])
    }

    fn commit_check(&self, code: i32) -> String {
        std::fs::write(self.work.join("check.sh"), format!("exit {code}\n")).unwrap();
        git(&self.work, &["commit", "-q", "-am", "change"]);
        self.head()
    }

    fn env(&self) -> GateEnv {
        GateEnv {
            build: ID.into(),
            block: "verify".into(),
            commit: self.head(),
            base: BASE.into(),
            goal: self.tmp.path().join("goal.md"),
            extra: Default::default(),
            driver: lanefactory::gate::filter_env(std::env::vars_os()),
            max_cpus: None,
        }
    }

    fn out(&self, name: &str) -> PathBuf {
        self.tmp.path().join("outs").join(name)
    }

    fn run(&self, argv: &[&str], timeout: Duration) -> (lanefactory::gate::GateRun, String) {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let out = self.out(&format!("{}.out", argv.join("_").replace('/', "_").chars().take(40).collect::<String>()));
        let run = run_gate(&argv, &self.work, timeout, &out, &self.env(), &NO_STOP).unwrap().done().unwrap();
        (run, std::fs::read_to_string(&out).unwrap_or_default())
    }
}

const T: Duration = Duration::from_secs(20);
/// A stop flag nobody sets.
static NO_STOP: AtomicBool = AtomicBool::new(false);

#[test]
fn row_spawn_failure() {
    let r = Repo::new("spawn", 0);
    let (run, out) = r.run(&["/nonexistent/lanefactory-no-such-command"], T);
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::Spawn)));
    assert_eq!((run.exit, run.signal), (None, None));
    assert!(out.contains("could not spawn"), "{out}");
    let (run, _) = r.run(&[], T);
    assert_eq!(run.reason, Some(GateReason::Spawn));
}

#[test]
fn row_timeout_stops_the_whole_group() {
    let r = Repo::new("timeout", 0);
    let pidfile = r.tmp.path().join("grandchild.pid");
    let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
    let started = Instant::now();
    let (run, _) = r.run(&["sh", "-c", &script], Duration::from_millis(500));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::Timeout)));
    assert_eq!((run.exit, run.signal), (None, Some(15)));
    assert_gone(&pidfile);
}

#[test]
fn a_process_that_left_the_group_cannot_change_the_kept_output() {
    let r = Repo::new("left-group", 0);
    let done = r.tmp.path().join("late.done");
    let script = format!("setsid sh -c 'sleep 1; echo late; touch {}' & sleep 0.3; echo early", done.display());
    let out = r.out("left.out");
    let argv: Vec<String> = ["sh", "-c", &script].map(String::from).into();
    let run = run_gate(&argv, &r.work, T, &out, &r.env(), &NO_STOP).unwrap().done().unwrap();
    assert_eq!(run.result, GateResult::Pass);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done.exists() {
        assert!(Instant::now() < deadline, "the late writer never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "early\n");
    assert_eq!(std::fs::read_dir(out.parent().unwrap()).unwrap().count(), 1, "no copy left");
}

/// The process whose pid is in `pidfile` is gone (or a zombie) within 3 s.
fn assert_gone(pidfile: &Path) {
    let pid = std::fs::read_to_string(pidfile).unwrap().trim().to_string();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Path::new(&format!("/proc/{pid}/stat")).exists() && !is_zombie(&pid) {
        assert!(Instant::now() < deadline, "grandchild {pid} survived the group stop");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_child_that_ignores_term_is_killed_after_the_grace() {
    let r = Repo::new("ignore-term", 0);
    let started = Instant::now();
    let (run, _) = r.run(&["sh", "-c", "trap '' TERM; sleep 30"], Duration::from_millis(300));
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(5) && took < Duration::from_secs(15), "{took:?}");
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::Timeout)));
    assert_eq!((run.exit, run.signal), (None, Some(9)));
}

#[test]
fn background_children_do_not_survive_a_normal_exit() {
    let r = Repo::new("orphan", 0);
    let pidfile = r.tmp.path().join("orphan.pid");
    let script = format!("sleep 30 & echo $! > {}; exit 0", pidfile.display());
    let (run, _) = r.run(&["sh", "-c", &script], T);
    assert_eq!((run.result, run.exit), (GateResult::Pass, Some(0)));
    assert_gone(&pidfile);
}

#[test]
fn a_stop_flag_interrupts_a_running_gate() {
    let r = Repo::new("stop", 0);
    let pidfile = r.tmp.path().join("stopped.pid");
    let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
    let argv: Vec<String> = ["sh", "-c", &script].iter().map(|s| s.to_string()).collect();
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let got = std::thread::scope(|sc| {
        sc.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::SeqCst);
        });
        run_gate(&argv, &r.work, T, &r.out("stop.out"), &r.env(), &stop).unwrap()
    });
    assert_eq!(got, Gated::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_gone(&pidfile);
    // A flag already set runs nothing, also through the adapter.
    let build = Layout::new(r.tmp.path()).build(ID);
    let run = run_tests(&[entry(0)], &r.work, &r.head(), &build, "steps/03-verify-a1", &r.env(), false, &stop).unwrap();
    assert_eq!(run, Gated::Interrupted);
    assert!(!build.resolve("steps/03-verify-a1/gates/0-tests.out").exists());
}

#[test]
fn a_huge_timeout_does_not_overflow() {
    let r = Repo::new("huge-timeout", 0);
    let (run, _) = r.run(&["sh", "-c", "exit 0"], Duration::from_secs(u64::MAX));
    assert_eq!(run.result, GateResult::Pass);
}

/// Run as a child process by `git_queries_ignore_git_location_variables`; a no-op otherwise.
#[test]
fn git_env_child() {
    let (Some(work), Ok(head)) = (std::env::var_os("LANEFACTORY_TEST_WORKTREE"), std::env::var("LANEFACTORY_TEST_HEAD")) else {
        return;
    };
    let work = PathBuf::from(work);
    let (got, status) = lanefactory::gate::worktree_state(&work).unwrap();
    assert_eq!(got, head, "HEAD of the named worktree, not of GIT_DIR");
    assert_eq!(status, "");
    assert!(lanefactory::slug::git_branch_exists(&work, "main").unwrap());
    assert!(!lanefactory::slug::git_branch_exists(&work, "only-in-other").unwrap());
}

#[test]
fn git_queries_ignore_git_location_variables() {
    let r = Repo::new("git-env", 0);
    let other = Repo::new("git-env-other", 3);
    git(&other.work, &["branch", "only-in-other"]);
    assert_ne!(r.head(), other.head());
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "git_env_child", "--test-threads=1", "--nocapture"])
        .env("LANEFACTORY_TEST_WORKTREE", &r.work)
        .env("LANEFACTORY_TEST_HEAD", r.head())
        .env("GIT_DIR", other.work.join(".git"))
        .env("GIT_WORK_TREE", &other.work)
        .env("GIT_INDEX_FILE", other.work.join(".git/index"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn is_zombie(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map(|s| s.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))).unwrap_or(true)
}

#[test]
fn row_signal() {
    let r = Repo::new("signal", 0);
    let (run, _) = r.run(&["sh", "-c", "kill -KILL $$"], T);
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::Signal)));
    assert_eq!((run.exit, run.signal), (None, Some(9)));
}

/// Test 7 of the M2 contract at the runner: new untracked files alone are `fail`
/// `worktree-changed` with their paths, whatever the exit code; a tracked change or a
/// moved HEAD stays `error`.
#[test]
fn row_worktree_changed() {
    let r = Repo::new("changed", 0);
    let (run, _) = r.run(&["sh", "-c", "echo x > untracked-file; mkdir -p cache; echo y > cache/a"], T);
    assert_eq!((run.result, run.reason, run.exit), (GateResult::Fail, Some(GateReason::WorktreeChanged), Some(0)));
    assert_eq!(run.untracked, ["cache/", "untracked-file"]);
    let r = Repo::new("changed-exit", 0);
    let (run, _) = r.run(&["sh", "-c", "echo x > untracked-file; exit 3"], T);
    assert_eq!((run.result, run.reason, run.exit), (GateResult::Fail, Some(GateReason::WorktreeChanged), Some(3)));
    let r = Repo::new("changed-tracked", 0);
    let (run, _) = r.run(&["sh", "-c", "echo x > untracked-file; echo 'exit 1' > check.sh"], T);
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::WorktreeChanged)));
    assert!(run.untracked.is_empty());
    let r = Repo::new("changed-deleted", 0);
    let (run, _) = r.run(&["rm", "check.sh"], T);
    assert_eq!((run.result, run.reason), (GateResult::Error, Some(GateReason::WorktreeChanged)));
    let r = Repo::new("changed-head", 0);
    let (run, _) = r.run(&["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", "sneaky"], T);
    assert_eq!(run.reason, Some(GateReason::WorktreeChanged));
}

#[test]
fn rows_exit_zero_and_exit_101() {
    let r = Repo::new("exits", 0);
    let (run, _) = r.run(&["sh", "-c", "exit 0"], T);
    assert_eq!((run.result, run.reason, run.exit), (GateResult::Pass, None, Some(0)));
    let (run, _) = r.run(&["sh", "-c", "exit 101"], T);
    assert_eq!((run.result, run.reason, run.exit), (GateResult::Fail, Some(GateReason::Exit), Some(101)));
    // The known limit: a wrapper turns "command not found" into exit 127, a rejection.
    let (run, _) = r.run(&["sh", "-c", "lanefactory-no-such-command-xyz"], T);
    assert_eq!((run.result, run.exit), (GateResult::Fail, Some(127)));
}

#[test]
fn environment_stdin_and_merged_output() {
    let r = Repo::new("env", 0);
    let (run, out) = r.run(&["sh", "-c", "env; echo to-stderr >&2; cat"], T);
    assert_eq!(run.result, GateResult::Pass, "stdin is closed, so cat ends: {out}");
    assert!(out.contains("LANEFACTORY_GATE_SCHEMA=1"), "{out}");
    assert!(out.contains(&format!("LANEFACTORY_BUILD={ID}")));
    assert!(out.contains("LANEFACTORY_BLOCK=verify"));
    assert!(out.contains(&format!("LANEFACTORY_COMMIT={}", r.head())));
    assert!(out.contains(&format!("LANEFACTORY_BASE={BASE}")));
    assert!(out.contains("LANEFACTORY_GOAL=/"));
    assert!(out.contains("to-stderr"), "stderr is merged into out");
    assert!(!out.contains("CARGO_"), "variables outside the allow-list do not reach a gate: {out}");
}

#[test]
fn environment_file_variables_reach_a_gate_with_its_path_but_no_lanefactory_names() {
    let r = Repo::new("env-file", 0);
    let bin = r.tmp.path().join("file-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("only-on-file-path");
    std::fs::write(&tool, "#!/bin/sh\necho tool-ran\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let mut env = r.env();
    env.extra =
        [("PATH", path.as_str()), ("FROM_FILE", "1"), ("LANEFACTORY_HOME", "/forged")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let out = r.out("env-file.out");
    let argv: Vec<String> = ["sh", "-c", "env; only-on-file-path"].iter().map(|s| s.to_string()).collect();
    let run = run_gate(&argv, &r.work, T, &out, &env, &NO_STOP).unwrap().done().unwrap();
    let out = std::fs::read_to_string(&out).unwrap();
    assert_eq!(run.result, GateResult::Pass, "{out}");
    assert!(out.contains("tool-ran") && out.contains(&format!("PATH={path}\n")), "{out}");
    assert!(out.contains("FROM_FILE=1\n"), "{out}");
    assert!(!out.contains("LANEFACTORY_HOME"), "{out}");
}

fn entry(code: i32) -> TestEntry {
    TestEntry { argv: vec!["sh".into(), "-c".into(), format!("exit {code}")], timeout_s: 20, kind: TestKind::Generic, evidence: Evidence::Full }
}

#[test]
fn adapter_runs_entries_in_order_and_stops_at_the_first_that_does_not_pass() {
    let r = Repo::new("adapter", 0);
    let build = Layout::new(r.tmp.path()).build(ID);
    let head = r.head();
    let run = run_tests(&[entry(0), entry(101), entry(0)], &r.work, &head, &build, "steps/03-verify-a1", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!(run.verdict, Verdict::Rejected);
    assert_eq!(run.gates.len(), 2);
    assert_eq!(run.decided_by, Some(GateRef { gate: "tests".into(), index: 1 }));
    assert_eq!(run.gates[1].out, "steps/03-verify-a1/gates/1-tests.out");
    assert!(build.resolve(&run.gates[1].out).is_file());

    // Task 4: the entry that did not pass has a digest; a passing one has none.
    assert_eq!(run.gates[0].digest, None);
    assert_eq!(run.gates[1].digest.as_deref(), Some("steps/03-verify-a1/gates/1-tests.digest.md"));
    let digest = std::fs::read_to_string(build.resolve(run.gates[1].digest.as_deref().unwrap())).unwrap();
    assert_eq!(digest, "RESULT: fail exit 101\n");

    let run = run_tests(&[entry(0), entry(0)], &r.work, &head, &build, "steps/04-verify-a2", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!((run.verdict, run.gates.len(), run.decided_by.clone()), (Verdict::Ok, 2, None));
    assert!(run.gates.iter().all(|g| g.digest.is_none()));

    let timeout = TestEntry { argv: vec!["sleep".into(), "30".into()], timeout_s: 1, kind: TestKind::Generic, evidence: Evidence::Full };
    let run = run_tests(&[timeout], &r.work, &head, &build, "steps/05-verify-a3", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!(run.verdict, Verdict::Failed);
    assert_eq!(run.reason.as_deref(), Some("gate tests entry 0: timeout"));
    let digest = std::fs::read_to_string(build.resolve("steps/05-verify-a3/gates/0-tests.digest.md")).unwrap();
    assert_eq!(digest, "RESULT: error signal 15 (timeout)\n");
}

/// Through the adapter: untracked files alone reject the step (to repair)
/// and the digest lists them after the failures' header; a tracked change fails it.
#[test]
fn adapter_rejects_untracked_files_and_fails_a_tracked_change() {
    let r = Repo::new("adapter-untracked", 0);
    let build = Layout::new(r.tmp.path()).build(ID);
    let head = r.head();
    let stray = TestEntry {
        argv: vec!["sh".into(), "-c".into(), "touch stray.txt; echo 'error: boom'; echo '  at lib/a.py:7'".into()],
        timeout_s: 20,
        kind: TestKind::Generic,
        evidence: Evidence::Full,
    };
    let run = run_tests(&[stray], &r.work, &head, &build, "steps/03-verify-a1", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!((run.verdict, run.reason.clone()), (Verdict::Rejected, None));
    assert_eq!((run.gates[0].result, run.gates[0].reason), (GateResult::Fail, Some(GateReason::WorktreeChanged)));
    let digest = std::fs::read_to_string(build.resolve(run.gates[0].digest.as_deref().unwrap())).unwrap();
    assert_eq!(digest, "RESULT: fail exit 0 (worktree-changed)\nUNTRACKED: 1\n- stray.txt\nFAILURES: 1\n1. error: boom | lib/a.py:7\n     at lib/a.py:7\n");
    std::fs::remove_file(r.work.join("stray.txt")).unwrap();
    let tracked =
        TestEntry { argv: vec!["sh".into(), "-c".into(), "echo more >> check.sh".into()], timeout_s: 20, kind: TestKind::Generic, evidence: Evidence::Full };
    let run = run_tests(&[tracked], &r.work, &head, &build, "steps/04-verify-a2", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!((run.verdict, run.reason.as_deref()), (Verdict::Failed, Some("gate tests entry 0: worktree-changed")));
    let digest = std::fs::read_to_string(build.resolve(run.gates[0].digest.as_deref().unwrap())).unwrap();
    assert_eq!(digest, "RESULT: error exit 0 (worktree-changed)\n");
}

#[test]
fn adapter_with_no_entries_fails() {
    let r = Repo::new("no-entries", 0);
    let build = Layout::new(r.tmp.path()).build(ID);
    let run = run_tests(&[], &r.work, &r.head(), &build, "steps/03-verify-a1", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!(run.verdict, Verdict::Failed);
    assert!(run.gates.is_empty());
    assert_eq!(run.reason.as_deref(), Some("the profile's [[tests]] list is empty"));
}

#[test]
fn adapter_needs_a_clean_worktree_at_head() {
    let r = Repo::new("precondition", 0);
    let build = Layout::new(r.tmp.path()).build(ID);
    let run = run_tests(&[entry(0)], &r.work, BASE, &build, "steps/03-verify-a1", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!(run.verdict, Verdict::Failed);
    assert!(run.gates.is_empty());
    std::fs::write(r.work.join("dirty"), "x").unwrap();
    let run = run_tests(&[entry(0)], &r.work, &r.head(), &build, "steps/03-verify-a1", &r.env(), false, &NO_STOP).unwrap().done().unwrap();
    assert_eq!((run.verdict, run.reason.as_deref()), (Verdict::Failed, Some("worktree is not clean")));
}

/// Test 8 as replay: a test command exits 101, the step is `rejected`, the build goes to
/// `implement`, whose repair attempt makes it exit 0; verify passes and the build passes.
#[test]
fn exit_101_through_verify_to_implement_then_pass() {
    let h = Harness::new("exit101");
    let repo = Repo::new("exit101-repo", 101);
    let tests = [TestEntry { argv: vec!["sh".into(), "check.sh".into()], timeout_s: 20, kind: TestKind::Generic, evidence: Evidence::Full }];

    h.create();
    h.driver_started();
    h.setup_ok();
    let c1 = repo.head();
    h.implement(Verdict::Ok, Some(&c1), None);

    let run_verify = |expect: Verdict| {
        let s = h.open_step("verify");
        let head = h.fold().head.unwrap().only_commit().to_string();
        let env = GateEnv { commit: head.clone(), ..repo.env() };
        let run = run_tests(&tests, &repo.work, &head, &h.paths, &s.dir, &env, false, &NO_STOP).unwrap().done().unwrap();
        assert_eq!(run.verdict, expect);
        let (rec, res) = run.events(&s.block, s.attempt, &head, vec![]);
        h.append(|f| reducer::close_check(f, rec, res));
        s
    };
    let v1 = run_verify(Verdict::Rejected);
    let f = h.fold();
    assert_eq!(h.finished(), ["setup", "implement", "verify"]);
    let g = f.artifact("gate-record").unwrap();
    assert_eq!((g.block.as_str(), g.attempt), (v1.block.as_str(), v1.attempt));
    assert_eq!(f.checks.last().map(|c| (&c.snapshot, c.verdict)), Some((&Snapshot::of_only_repo(&c1), Verdict::Rejected)));

    let c2 = repo.commit_check(0);
    let s = h.repair("verify", &c2);
    assert_eq!(s.repair_of, Some(StepRef { block: "verify".into(), attempt: 1 }));
    let v2 = run_verify(Verdict::Ok);
    let record = h.open_step_with("finish", serde_json::json!({"review": false}));
    // The handoff's gate record: commit and verdict from the fold, the output from the log.
    let events = lanefactory::log::read(&h.paths.events()).unwrap().events;
    let input = lanefactory::record::HandoffInput { goal: "g", events: &events, commits: None, ended_by: None };
    let text = lanefactory::record::handoff_text(&h.fold(), &input).unwrap();
    let out = gate_out(&v2.dir, 0, "tests");
    let line = format!("- Commit {c2}, verdict ok, output {FAKE_ROOT}/builds/{ID}/{out}\n");
    assert!(text.contains(&line), "{line} in\n{text}");
    h.close_record(&record);
    h.set_outcome();
    let f = h.fold();
    assert_eq!(f.outcome, Some(Outcome::Pass));
    assert_eq!(f.verify_level(), VerifyLevel::Full);
    assert_eq!(f.head, Some(Snapshot::of_only_repo(&c2)));
    let rec = f.outcome_set.unwrap();
    assert_eq!(rec.origin.unwrap().block, "verify");
}
