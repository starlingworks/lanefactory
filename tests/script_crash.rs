//! A script lane with two scopes and a loop (`two-scopes.py`), and the lane of a repository with
//! parts, prompts, an input file and `accepted` (`parts.py`, chosen by the profile), its driver
//! ended as if it was killed at every event of the log, and once by SIGKILL between the commit
//! of a session and its result. Resumed, the build ends as the one that ran through: no finished
//! session runs twice and no commit is lost.
//!
//! "At event n" is exact: the log has n events when the build is resumed. The driver reads its
//! clock for each event it appends, so a clock that does not come back ends it before event
//! n + 1. That event is the session's own if it is a result: then the session is killed after
//! its commit, before it calls `result`. The events of one append are one write, which a crash
//! can cut: there the log is cut after event n.

mod common;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use common::world::*;
use common::{commit_file, git};
use lanefactory::util::{Clock, SystemClock};
use serde_json::{Value, json};

/// Rejects the state after the second change session: the second scope repairs once.
const NOT_TWO: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 2\"]\n";

/// Rejects the first change session: a lane without a review repairs once.
const NOT_ONE: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 1\"]\n";

/// Accepts the update of `bump.py`, made once.
const ONE_LINE: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < version.txt) -eq 1\"]\n";

/// The work of a change session: as many lines as the build has changes with this one, so that
/// a retry which finds the commit of a lost session has nothing to add. Notes the commit in the
/// file `made`.
fn work(w: &World) -> String {
    format!(
        "!n=$(cat {log} | grep -c '\"detail\":\"change\"'); seq $((n + 1)) > retry.txt; git add retry.txt; git diff --cached --quiet || \
         git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m \"$FAKE_STEP\"; git rev-parse HEAD >> '{made}'",
        log = log_of(w),
        made = w.path("made").display()
    )
}

/// The log of the one build, as a pattern for the shell.
fn log_of(w: &World) -> String {
    format!("'{}'/builds/*/events.jsonl", w.root().display())
}

/// The lane that is killed.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Of {
    TwoScopes,
    /// `parts.py` in the repository, named by the profile.
    Repository,
    /// `planned.py`, whose parts are the list an author returned.
    Planned,
    /// `bump.py`, a command with `commit` and a session only when the tests reject.
    Bump,
    /// `migrate.py`, whose parts a command lists; one of them fails and is reset.
    Migrate,
    /// `attempts.py`, two attempts from the base of which an author picks one.
    Attempts,
    /// A built-in lane by its name: `feature` with a repair, `direct` and `skeleton`.
    BuiltIn(&'static str),
}

impl Of {
    /// What `--lane` gets; nothing for the lane of the profile.
    fn lane(self, w: &World) -> String {
        match self {
            Of::TwoScopes => w.fixture_lane("two-scopes.py"),
            Of::Repository => String::new(),
            Of::Planned => w.fixture_lane("planned.py"),
            Of::Bump => w.fixture_lane("bump.py"),
            Of::Migrate => {
                w.fixture_lane("recipe.md");
                w.fixture_lane("migrate.py")
            }
            Of::Attempts => w.fixture_lane("attempts.py"),
            Of::BuiltIn(name) => name.into(),
        }
    }
}

/// A world whose sessions end without a word before their result once the log has as many
/// events as the file `die` says.
fn world(tag: &str, of: Of) -> World {
    let tests = match of {
        Of::Bump => ONE_LINE,
        Of::BuiltIn("direct" | "skeleton") => NOT_ONE,
        _ => NOT_TWO,
    };
    let w = World::new(tag, tests);
    if of == Of::Bump {
        std::fs::write(w.path("made"), "").unwrap();
    }
    if of == Of::Repository {
        w.commit_parts("parts");
        let profile = format!("schema = 1\nlane = \"parts\"\nmerge = false\nenv_file = \"{}\"\n{NOT_TWO}", w.path("env.sh").display());
        commit_file(&w.repo(), ".lanefactory/profile.toml", &profile);
    }
    if of == Of::Migrate {
        let parts = r#"[{"id": "billing", "paths": ["b/"]}, {"id": "orders", "paths": ["o/"]}, {"id": "users", "paths": ["u/"]}]"#;
        // Whatever the sessions of the part `orders` commit, it does not pass.
        let quick = "case $LANEFACTORY_CALL in orders/*) echo 'orders is broken'; exit 1;; esac";
        for (name, body) in [("list-call-sites", format!("echo '{parts}'")), ("quick-check", quick.to_string())] {
            let file = w.repo().join("scripts").join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            commit_file(&w.repo(), &format!("scripts/{name}"), &std::fs::read_to_string(&file).unwrap());
        }
    }
    let die = w.path("die");
    let gate = format!("![ ! -e '{0}' ] || [ $(cat {1} | wc -l) -lt $(cat '{0}') ] || exit 86", die.display(), log_of(&w));
    let mut s = ok_session();
    s[3] = work(&w);
    s.insert(4, gate.clone());
    w.script("default", &s);
    let mut plan = initialize();
    plan.push(call(1, "brief", json!({})));
    plan.push(gate.clone());
    plan.push(call(2, "result", json!({"status": "ok", "summary": "two parts", "data": {"parts": ["app/", "lib/"]}})));
    if of == Of::Planned {
        w.sessions_of("plan", &plan);
    }
    let mut judge = initialize();
    judge.push(call(1, "brief", json!({})));
    judge.push(gate.clone());
    judge.push(call(2, "result", json!({"status": "ok", "summary": "the small one", "data": {"best": "small"}})));
    if of == Of::Attempts {
        w.sessions_of("judge", &judge);
    }
    let mut review = review_session(&[]);
    review.insert(3, gate.clone());
    // Only those of the lane: every world has its own files.
    let reviews: &[&str] = match of {
        Of::TwoScopes | Of::Attempts => &["review"],
        Of::Repository => &["app_review", "lib_review", "whole"],
        Of::Planned => &["part-1_review", "part-2_review", "whole"],
        Of::Bump => &[],
        Of::Migrate => &["whole_review"],
        Of::BuiltIn(_) => &[],
    };
    for label in reviews {
        w.sessions_of(label, &review);
    }
    if of == Of::BuiltIn("feature") {
        let mut design = design_session();
        design.insert(4, gate);
        w.sessions_of("design", &design);
        // The first change is rejected, whichever attempt of the review it is: the session adds
        // its last line to its own script.
        let findings = [("reject", &[("blocking", "the retry never stops")][..]), ("accept", &[])];
        for (name, findings) in findings {
            w.script(name, &review_session(findings)[3..]);
        }
        let mine = w.path("scripts");
        review.pop();
        review.push(format!("!f=accept; [ $(wc -l < retry.txt) -ne 1 ] || f=reject; cat '{0}'/$f >> '{0}'/$FAKE_STEP", mine.display()));
        w.sessions_of("review", &review);
    }
    w
}

/// Ends the thread that asks for the time of event `n + 1`.
struct Dying {
    builds: PathBuf,
    n: usize,
}

struct Killed;

impl Clock for Dying {
    fn now(&self) -> std::time::SystemTime {
        let builds = std::fs::read_dir(&self.builds).into_iter().flatten().flatten();
        let events: usize = builds.map(|b| std::fs::read_to_string(b.path().join("events.jsonl")).map_or(0, |t| t.lines().count())).sum();
        if events >= self.n {
            std::panic::resume_unwind(Box::new(Killed));
        }
        SystemClock.now()
    }
}

/// `start-build` in a thread that dies at event `n`; its sessions get the signal of a driver
/// that is gone. Leaves the log with exactly `n` events.
fn start_and_die_at(w: &World, of: Of, n: usize) -> (String, Vec<Value>) {
    std::fs::write(w.path("die"), n.to_string()).unwrap();
    let lane = of.lane(w);
    let clock: &'static Dying = Box::leak(Box::new(Dying { builds: w.root().join("builds"), n }));
    let ended = std::thread::scope(|s| s.spawn(|| w.start_here(&lane, None, |d| d.clock = clock)).join());
    assert!(ended.is_err_and(|e| e.is::<Killed>()), "event {n}: the driver dies there");
    // The signal reaches the leader of a session only: end what is left of its group.
    wait_until("the end of the session", || {
        let left = processes_in(w.tmp.path());
        for &pid in &left {
            let command = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            assert!(!command.contains("lane_runner"), "event {n}: the script ends with its driver");
            // SAFETY: kill(2) on a process that works in this test's own folder.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        left.is_empty().then_some(())
    });
    std::fs::remove_file(w.path("die")).unwrap();
    let id = w.only_build();
    let log = w.log(&id);
    if log.len() != n {
        // The usage of one session, or a check with its gate record.
        let one_write = match log[n - 1]["kind"].as_str().unwrap() {
            "usage" => log[n..].iter().all(|e| e["kind"] == "usage"),
            "verify.recorded" => log.len() == n + 1 && log[n]["kind"] == "step.result",
            _ => false,
        };
        assert!(one_write, "event {n}: {:?}", kinds(&log[n - 1..]));
        let file = w.build(&id).join("events.jsonl");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.split_inclusive('\n').take(n).collect::<String>()).unwrap();
    }
    let log = w.log(&id);
    assert_eq!(log.len(), n, "event {n}");
    (id, log)
}

/// Label and op of every finished call, in order, with its verdict.
fn finished_calls(log: &[Value]) -> Vec<String> {
    let steps = log.iter().filter(|e| e["kind"] == "step.result" && e["data"]["verdict"] != "blocked");
    steps.map(|e| format!("{} {} {}", e["data"]["block"], e["data"]["detail"], e["data"]["verdict"])).collect()
}

/// The ending without what differs from build to build.
fn ending(log: &[Value]) -> Value {
    let mut set = log.iter().find(|e| e["kind"] == "outcome.set").unwrap()["data"].clone();
    set["snapshot"].take();
    set["origin"]["attempt"].take();
    set
}

/// Every commit a session made is on the build branch or below a saved ref.
fn no_commit_is_lost(w: &World, id: &str) {
    let made = std::fs::read_to_string(w.path("made")).unwrap();
    let mut args = vec!["rev-list".to_string(), format!("lanefactory/{id}")];
    args.extend(w.saved().into_iter().map(|(r, _)| r));
    let kept = git(&w.repo(), &args.iter().map(String::as_str).collect::<Vec<_>>());
    let kept: BTreeSet<&str> = kept.lines().collect();
    for commit in made.lines() {
        assert!(kept.contains(commit), "{commit} is lost");
    }
}

/// A build of the lane that runs through.
fn reference(of: Of) -> Vec<Value> {
    let w = world("crash-none", of);
    let (code, out) = w.start_here(&of.lane(&w), None, |_| {});
    assert_eq!(code, 0, "{out}");
    no_commit_is_lost(&w, &w.only_build());
    w.log(&w.only_build())
}

#[test]
fn killed_at_every_event_the_build_ends_as_the_one_that_ran_through() {
    killed_at_every_event(Of::TwoScopes, 10);
}

#[test]
fn a_repository_lane_killed_at_every_event_ends_as_the_one_that_ran_through() {
    killed_at_every_event(Of::Repository, 11);
}

/// Its list is data of a session: every run of the script gets the same one from the build.
#[test]
fn a_lane_over_the_list_of_an_author_killed_at_every_event_ends_as_the_one_that_ran_through() {
    killed_at_every_event(Of::Planned, 12);
}

/// The command that updates makes one commit however often its driver dies, and no session runs
/// when the tests pass.
#[test]
fn an_upgrade_without_a_session_killed_at_every_event_ends_as_the_one_that_ran_through() {
    killed_at_every_event(Of::Bump, 4);
}

/// A part that committed twice and still fails is caught and reset; the others go on.
#[test]
fn a_migration_with_a_part_that_fails_killed_at_every_event_ends_as_the_one_that_ran_through() {
    killed_at_every_event(Of::Migrate, 14);
}

#[test]
fn two_attempts_and_a_judge_killed_at_every_event_end_as_the_ones_that_ran_through() {
    killed_at_every_event(Of::Attempts, 12);
}

/// `feature` with a repair after its review, one after its tests and a second review; the others
/// with a repair after their tests.
#[test]
fn the_built_in_lanes_killed_at_every_event_end_as_the_ones_that_ran_through() {
    killed_at_every_event(Of::BuiltIn("feature"), 11);
    killed_at_every_event(Of::BuiltIn("direct"), 6);
    killed_at_every_event(Of::BuiltIn("skeleton"), 6);
}

/// `count` is the number of steps of the build that runs through.
fn killed_at_every_event(of: Of, count: usize) {
    let whole = reference(of);
    let calls = finished_calls(&whole);
    assert_eq!(calls.len(), count, "{calls:#?}");
    let kinds_of = |log: &[Value]| kinds(log).iter().map(|k| k.to_string()).collect::<Vec<_>>();
    // The last event is the release, after which there is nothing to resume.
    let points: Vec<usize> = (1..whole.len()).collect();
    in_parallel(&points, |&n| {
        let w = world("crash-at", of);
        let (id, before) = start_and_die_at(&w, of, n);
        if of == Of::Repository {
            // The build has its own copy: what the repository says now is of no matter.
            w.commit_lane("parts.py", "def main(lane):\n    lane.fail('another lane')\n");
        }
        assert_eq!(kinds_of(&before), kinds_of(&whole[..n]), "event {n}");

        let o = w.run(&["resume-build", &id, "--json"]);
        if before.iter().any(|e| e["kind"] == "outcome.set") {
            assert_eq!((o.status.code(), ending(&w.log(&id))), (Some(2), ending(&whole)), "event {n}: the build has ended");
            return;
        }
        assert_eq!(o.status.code(), Some(0), "event {n}: {}\n{}", stdout(&o), stderr(&o));
        let log = w.log(&id);
        assert_eq!(finished_calls(&log), calls, "event {n}");
        assert_eq!(ending(&log), ending(&whole), "event {n}");
        // A step keeps its folder for itself.
        let dirs: Vec<&Value> = log.iter().filter(|e| e["kind"] == "step.opened").map(|e| &e["data"]["dir"]).collect();
        assert_eq!(dirs.iter().map(|d| d.as_str().unwrap()).collect::<BTreeSet<_>>().len(), dirs.len(), "event {n}");
        no_commit_is_lost(&w, &id);
        if of == Of::Bump {
            assert!(log.iter().all(|e| e["kind"] != "session.started"), "event {n}");
            let branch = format!("lanefactory/{id}");
            assert_eq!(git(&w.repo(), &["log", "--format=%s", &format!("main..{branch}")]), "Update the version", "event {n}");
            assert_eq!(git(&w.repo(), &["show", &format!("{branch}:version.txt")]), "2", "event {n}");
            let report = |log: &[Value]| {
                let step = log.iter().rev().find(|e| e["kind"] == "step.opened").unwrap();
                step["data"]["ending"]["report"]["output"].clone()
            };
            assert_eq!((report(&log), report(&whole)), (json!("updated\n"), json!("updated\n")), "event {n}");
        }
        if let Some(kept) = match of {
            // `orders` made lines 2 and 3; `users` began where `billing` ended.
            Of::Migrate => Some(("4", 2, 1)),
            // The attempt that was not picked is not on the branch.
            Of::Attempts => Some(("1", 1, 2)),
            _ => None,
        } {
            let branch = format!("lanefactory/{id}");
            let lines = git(&w.repo(), &["show", &format!("{branch}:retry.txt")]).lines().last().unwrap().to_string();
            let commits = git(&w.repo(), &["rev-list", "--count", &format!("main..{branch}")]);
            let moved = log.iter().filter(|e| e["kind"] == "head.set").count();
            assert_eq!((lines.as_str(), commits, moved), (kept.0, kept.1.to_string(), kept.2), "event {n}");
            let report = |log: &[Value]| log.iter().rev().find(|e| e["kind"] == "step.opened").unwrap()["data"]["ending"]["report"].clone();
            assert_eq!(report(&log), report(&whole), "event {n}");
        }
        if of == Of::Planned {
            // Given again only when the log had no result of it.
            let had = finished_calls(&before);
            let again = log[n..].iter().filter(|e| e["kind"] == "session.started").map(|e| &e["data"]["block"]);
            let planned_again = again.into_iter().any(|b| b == "plan");
            assert_eq!(planned_again, had.len() < 2, "event {n}");
        }
    });
}

#[test]
fn killed_between_a_commit_and_its_result_the_build_keeps_the_commit() {
    let whole = finished_calls(&reference(Of::TwoScopes));
    let w = world("crash-kill", Of::TwoScopes);
    // The second scope's change commits, says so, and never gives its result.
    let mut s = initialize();
    s.push(work(&w));
    s.push(format!("!touch '{}'; exec sleep 300", w.path("committed").display()));
    w.script("04-lib_core_fix-a1", &s);
    let mut child = w.spawn_start(&["Add retry", "--lane", &w.fixture_lane("two-scopes.py"), "--json"]);
    wait_until("the commit", || w.path("committed").exists().then_some(()));
    signal(child.id(), libc::SIGKILL);
    child.wait().unwrap();
    let id = w.only_build();
    let session = w.log(&id).iter().rev().find(|e| e["kind"] == "session.started").unwrap()["data"]["pid"].as_i64().unwrap();
    let leader_gone = becomes_gone(session);
    // The parent-death signal reaches the session's leader only: end the rest of its group.
    // SAFETY: killpg on the group of the session this test started.
    unsafe { libc::killpg(session as libc::pid_t, libc::SIGKILL) };
    assert!(leader_gone, "the session's leader ends with its driver");
    assert_eq!(processes_gone_from(w.tmp.path()), Vec::<i64>::new(), "the script ends with its driver");
    let ahead = std::fs::read_to_string(w.path("made")).unwrap().lines().last().unwrap().to_string();

    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    let log = w.log(&id);
    assert_eq!(closed(&log)[3..5], ["lib.core/fix#1 driver-lost", "lib.core/fix#2 ok"]);
    // The retry went on from the commit and had nothing to add.
    assert!(git(&w.repo(), &["rev-list", v["commit"].as_str().unwrap()]).lines().any(|c| c == ahead));
    assert_eq!(w.saved(), []);
    no_commit_is_lost(&w, &id);
    assert_eq!(finished_calls(&log), whole);
}
