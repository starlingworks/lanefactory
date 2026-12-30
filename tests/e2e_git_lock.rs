//! A git lock file that a killed git command left in the build worktree's own git folder: a driver
//! removes it when nothing of the build is left that could hold it, and names it when it stays.
//! Locks anywhere else are never touched.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};

use common::git;
use common::world::*;
use serde_json::json;

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";

/// The path git itself uses for `name` in the worktree or checkout `dir`.
fn lock_path(dir: &Path, name: &str) -> PathBuf {
    PathBuf::from(git(dir, &["rev-parse", "--path-format=absolute", "--git-path", name]))
}

/// A build that stopped after two sessions without a result; every later session is a good one.
fn stopped_build(tag: &str) -> (World, String, PathBuf) {
    let w = World::new(tag, GATE);
    for step in ["02-implement-a1", "03-implement-a2"] {
        w.script(step, &initialize());
    }
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, _) = finished(&o, 1);
    assert!(!stderr(&o).contains("git lock file"), "{}", stderr(&o));
    let wt = worktree(&w, &id);
    (w, id, wt)
}

fn resume(w: &World, id: &str) -> Output {
    w.run(&["resume-build", id, "--json"])
}

fn removed_line(path: &Path) -> String {
    format!("lanefactory: removed the git lock file {} (no process of the build is left that could hold it)\n", path.display())
}

/// What a message says of a lock that stays.
fn assert_names(text: &str, path: &Path, id: &str) {
    assert!(text.contains(&format!("the git lock file {} is there (", path.display())), "{text}");
    assert!(text.contains(&format!("remove it, then run lanefactory resume-build {id}")), "{text}");
}

fn sessions(w: &World, id: &str) -> usize {
    kinds(&w.log(id)).iter().filter(|k| **k == "session.started").count()
}

/// Ends the process with the test.
struct Holder(Child);

impl Holder {
    fn in_dir(dir: &Path) -> Holder {
        Holder(Command::new("sleep").arg("300").current_dir(dir).spawn().unwrap())
    }

    fn end(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.end();
    }
}

#[test]
fn a_lock_of_a_dead_process_is_removed_and_the_build_passes() {
    let (w, id, wt) = stopped_build("lock-stale");
    let locks = ["index.lock", "HEAD.lock"].map(|n| lock_path(&wt, n));
    for l in &locks {
        std::fs::write(l, "").unwrap();
    }
    let o = resume(&w, &id);
    let (_, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    for l in &locks {
        assert_eq!(stderr(&o).matches(&removed_line(l)).count(), 1, "{}", stderr(&o));
        assert!(!l.exists());
    }
}

#[test]
fn without_a_lock_nothing_is_said() {
    let (w, id, _) = stopped_build("lock-none");
    let o = resume(&w, &id);
    assert_eq!(finished(&o, 0).1["outcome"], "pass");
    assert!(!stderr(&o).contains("lock"), "{}", stderr(&o));
}

#[test]
fn a_lock_that_a_living_process_may_hold_stays_and_stops_the_build() {
    let (w, id, wt) = stopped_build("lock-held");
    let lock = lock_path(&wt, "index.lock");
    std::fs::write(&lock, "held").unwrap();
    let mut holder = Holder::in_dir(&wt);
    let before = sessions(&w, &id);
    let (_, error) = stopped(&resume(&w, &id));
    assert_names(&error, &lock, &id);
    assert!(error.contains(&format!("process {} may hold it", holder.0.id())), "{error}");
    assert_eq!(std::fs::read_to_string(&lock).unwrap(), "held");
    assert_eq!(sessions(&w, &id), before, "no session was started");
    let last = w.log(&id).into_iter().rfind(|e| e["kind"] == "script.stopped").unwrap();
    assert_eq!(last["data"]["reason"], "environment");

    holder.end();
    let o = resume(&w, &id);
    assert_eq!(finished(&o, 0).1["outcome"], "pass");
    assert!(stderr(&o).contains(&removed_line(&lock)), "{}", stderr(&o));
}

/// Whatever is not the build worktree's own is as it was, also while the driver removes that.
#[test]
fn locks_outside_the_build_worktree_are_never_touched() {
    let (w, id, wt) = stopped_build("lock-others");
    let other = w.path("other");
    git(&w.repo(), &["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
    let own = lock_path(&wt, "index.lock");
    let foreign = [
        lock_path(&w.repo(), "index.lock"),
        lock_path(&w.repo(), "HEAD.lock"),
        lock_path(&other, "index.lock"),
        lock_path(&other, "HEAD.lock"),
        lock_path(&wt, "config.lock"),
    ];
    for l in foreign.iter().chain([&own]) {
        std::fs::write(l, "mine").unwrap();
    }
    let times: Vec<_> = foreign.iter().map(|l| l.metadata().unwrap().modified().unwrap()).collect();
    let o = resume(&w, &id);
    assert_eq!(finished(&o, 0).1["outcome"], "pass", "{}", stderr(&o));
    assert_eq!(stderr(&o).matches("removed the git lock file").count(), 1, "{}", stderr(&o));
    assert!(!own.exists());
    for (l, t) in foreign.iter().zip(times) {
        assert_eq!(std::fs::read_to_string(l).unwrap(), "mine", "{}", l.display());
        assert_eq!(l.metadata().unwrap().modified().unwrap(), t, "{}", l.display());
    }
}

/// The session cannot commit: twice without a result, and the reason names the file.
#[test]
fn the_lock_of_the_build_branch_stays_and_the_stop_names_it() {
    let (w, id, wt) = stopped_build("lock-branch");
    let lock = lock_path(&wt, &format!("refs/heads/lanefactory/{id}.lock"));
    std::fs::write(&lock, "").unwrap();
    let o = resume(&w, &id);
    finished(&o, 1);
    let said = stderr(&o);
    let halt = said.lines().find(|l| l.contains("ended twice in a row without a result")).unwrap_or_else(|| panic!("{said}"));
    assert_names(halt, &lock, &id);
    assert!(lock.exists());

    std::fs::remove_file(&lock).unwrap();
    assert_eq!(finished(&resume(&w, &id), 0).1["outcome"], "pass");
}

/// A git write of the driver itself fails on a lock that no look removes.
#[test]
fn a_failed_git_command_of_the_driver_names_the_lock() {
    let (w, id, wt) = stopped_build("lock-driver");
    let base = git(&wt, &["rev-parse", "HEAD"]);
    git(&wt, &["checkout", "-q", "--detach"]);
    let lock = lock_path(&wt, &format!("refs/heads/lanefactory/{id}.lock"));
    std::fs::write(&lock, "").unwrap();
    // The branch moves only by git's own hand; a rewind has to write it.
    let o = w.run(&["resume-build", &id, "--from", "implement", "--json"]);
    let (_, error) = stopped(&o);
    assert_names(&error, &lock, &id);
    assert_eq!(error.matches("the git lock file").count(), 1, "{error}");
    assert!(lock.exists());
    assert_eq!(git(&w.repo(), &["rev-parse", &format!("lanefactory/{id}")]), base);
}

/// The driver was killed and its session, which ignores SIGTERM, still works in the worktree: it is
/// stopped before the look, so that its lock counts as one of a dead process.
#[test]
fn what_a_killed_driver_left_running_is_stopped_before_the_look() {
    let w = World::new("lock-killed", GATE);
    w.write_env_file("env.sh", "export FAKE_SLEEP=300\nexport FAKE_IGNORE_TERM=1\n");
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let session = wait_until("session.started", || w.log_now(&id).into_iter().find(|e| e["kind"] == "session.started")?["data"]["pid"].as_i64());
    let wt = worktree(&w, &id);
    wait_until("the session in the worktree", || processes_in(&wt).contains(&session).then_some(()));
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    let lock = lock_path(&wt, "index.lock");
    std::fs::write(&lock, "").unwrap();
    w.write_env_file("env.sh", "");
    w.script("default", &ok_session());
    let o = resume(&w, &id);
    assert_eq!(finished(&o, 0).1["outcome"], "pass");
    let said = stderr(&o);
    assert!(said.contains(&removed_line(&lock)), "{said}");
    assert!(gone(session));
}

#[test]
fn a_directory_in_the_place_of_a_lock_is_reported_and_kept() {
    let (w, id, wt) = stopped_build("lock-dir");
    let lock = lock_path(&wt, "index.lock");
    std::fs::create_dir(&lock).unwrap();
    std::fs::write(lock.join("inside"), "x").unwrap();
    let (_, error) = stopped(&resume(&w, &id));
    assert_names(&error, &lock, &id);
    assert!(error.contains("it is a directory"), "{error}");
    assert_eq!(std::fs::read_to_string(lock.join("inside")).unwrap(), "x");
}

/// Within one driver: the next try of a step whose session left a lock starts without it.
#[test]
fn a_lock_left_by_a_session_without_a_result_does_not_stop_the_next_try() {
    let w = World::new("lock-session", GATE);
    let mut dies = initialize();
    dies.push("!touch \"$(git rev-parse --git-path index.lock)\"".into());
    w.script("02-implement-a1", &dies);
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    assert_eq!(closed(&w.log(&id))[..3], ["setup#1 ok", "implement#1 no-result", "implement#2 ok"]);
    let lock = lock_path(&worktree(&w, &id), "index.lock");
    assert!(stderr(&o).contains(&removed_line(&lock)), "{}", stderr(&o));
}

/// The driver commits what the command changed, for which it needs the index.
#[test]
fn a_lock_left_by_a_command_does_not_stop_the_commit_of_its_changes() {
    let w = World::new("lock-run", GATE);
    let leaves = "echo x > retry.txt; touch \"$(git rev-parse --git-path index.lock)\"";
    let lane = w.lane(
        "lane.py",
        &format!("def main(lane):\n    r = lane.run('add', ['sh', '-c', {leaves:?}], commit='Add')\n    lane.finish(review=False, report=r.files)\n"),
    );
    let o = w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    let lock = lock_path(&worktree(&w, &id), "index.lock");
    assert!(stderr(&o).contains(&removed_line(&lock)), "{}", stderr(&o));
    let ending = w.log(&id).into_iter().rfind(|e| e["kind"] == "step.opened").unwrap()["data"]["ending"].clone();
    assert_eq!(ending["report"], json!(["retry.txt"]));
}

/// The way back to the head before an ending needs the index too: after `lane.fail()`, and after a
/// final check that failed.
#[test]
fn a_lock_left_by_a_test_does_not_stop_the_ending() {
    let leaves = "echo x >> README.md; git add README.md; touch \"$(git rev-parse --git-path index.lock)\"; exit 1";
    let gate = format!("[[tests]]\nrun = [\"sh\", \"-c\", {leaves:?}]\n");
    for (tag, rest) in [("lock-fail", "lane.check()\n    lane.fail('the tests fail')"), ("lock-final", "lane.finish(review=False)")] {
        let w = World::new(tag, &gate);
        w.script("default", &ok_session());
        let lane = w.lane("lane.py", &format!("def main(lane):\n    lane.change()\n    {rest}\n"));
        let o = w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]);
        let (id, v) = finished(&o, 1);
        assert_eq!(v["outcome"], "fail", "{tag}: {}", stderr(&o));
        let wt = worktree(&w, &id);
        assert!(stderr(&o).contains(&removed_line(&lock_path(&wt, "index.lock"))), "{tag}: {}", stderr(&o));
        assert_eq!(git(&wt, &["status", "--porcelain"]), "", "{tag}");
    }
}

/// The driver died while git made the branch: the setup of the next one fails on the lock, with
/// or without the branch, and says what to do. No resume follows a setup that failed.
#[test]
fn a_setup_that_fails_on_the_lock_of_the_branch_names_it() {
    for branch in [false, true] {
        let w = World::new(&format!("lock-setup-{branch}"), GATE);
        let at_setup = |p| matches!(p, lanefactory::driver::Point::Logged(3));
        w.start_here("", Some(&at_setup), |_| {});
        let id = w.only_build();
        assert_eq!(kinds(&w.log(&id)).last(), Some(&"step.opened"));
        if branch {
            git(&w.repo(), &["branch", &format!("lanefactory/{id}")]);
        }
        let lock = lock_path(&w.repo(), &format!("refs/heads/lanefactory/{id}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(&lock, "mine").unwrap();
        let (code, out) = w.resume_here(&id, None, |_| {});
        assert_eq!(code, 1, "{out}");
        let events = w.log(&id);
        assert_eq!(closed(&events)[..2], ["setup#1 driver-lost", "setup#2 failed"]);
        let failed = events.iter().find(|e| e["kind"] == "step.result").unwrap();
        let reason = failed["data"]["reason"].as_str().unwrap();
        assert!(reason.starts_with("git failed: "), "{reason}");
        assert!(reason.contains(&format!("the git lock file {} is there (", lock.display())), "{reason}");
        assert!(reason.contains("remove it, then start the build anew with lanefactory start-build"), "{reason}");
        assert!(!reason.contains("resume-build"), "{reason}");
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "mine");
    }
}
