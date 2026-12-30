//! A build whose checks have a selected `[[tests]]` entry, its driver ended as if it was killed at
//! every event of the log, and stopped and killed while the selected command runs. Resumed, the
//! build ends as the one that ran through: the same checks ran the same entries, and the entry that
//! rejected once stays out. How a driver dies "at event n" is told in `script_crash.rs`.

mod common;

use std::path::PathBuf;

use common::world::*;
use lanefactory::util::{Clock, SystemClock};
use serde_json::{Value, json};

/// The selected entry passes at the first change, rejects at the second and is left out from then
/// on; the full one wants four lines. While the file `hang` is there the selected command waits.
fn world(tag: &str) -> World {
    let w = World::new(tag, "[[tests]]\nrun = [\"true\"]\n");
    let report = |verdict: &str| json!({"gate_schema": 1, "verdict": verdict, "tests": 1, "summary": verdict, "findings": []});
    let script = format!(
        "while [ -e '{0}' ]; do echo x > '{1}'; sleep 0.05; done\n\
         if [ $(wc -l < retry.txt) -eq 1 ]; then echo '{2}' > \"$LANEFACTORY_GATE_OUT\"; exit 0; fi\n\
         echo '{3}' > \"$LANEFACTORY_GATE_OUT\"; exit 1\n",
        w.path("hang").display(),
        w.path("runs").display(),
        report("pass"),
        report("fail"),
    );
    std::fs::write(w.path("selected.sh"), script).unwrap();
    w.commit_tests(&format!(
        "[[tests]]\nrun = [\"sh\", \"{}\"]\nevidence = \"selected\"\n\n[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ge 4\"]\n",
        w.path("selected.sh").display()
    ));
    let log = format!("'{}'/builds/*/events.jsonl", w.root().display());
    let mut s = ok_session();
    // As many lines as the build has finished changes with this one, whatever a lost session left.
    s[3] = format!(
        "!n=$(cat {log} | grep -c '\"detail\":\"change\"'); seq $((n + 1)) > retry.txt; git add retry.txt; git diff --cached --quiet || \
         git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m \"$FAKE_STEP\""
    );
    // The session dies before its result when the log has as many events as the file `die` says.
    s.insert(4, format!("![ ! -e '{0}' ] || [ $(cat {log} | wc -l) -lt $(cat '{0}') ] || exit 86", w.path("die").display()));
    w.script("default", &s);
    w
}

/// Of every closed check: its verdict and its entries, each with what decided and was reported.
fn checks(events: &[Value]) -> Vec<Value> {
    let closed = |d: &Value| events.iter().any(|e| e["kind"] == "step.result" && e["data"]["block"] == d["block"] && e["data"]["attempt"] == d["attempt"]);
    let entry = |g: &Value| json!([g["index"], g["result"], g["reason"], g["selected"]]);
    let records = events.iter().filter(|e| e["kind"] == "verify.recorded").map(|e| &e["data"]).filter(|d| closed(d));
    records.map(|d| json!([d["verdict"], d["gates"].as_array().unwrap().iter().map(entry).collect::<Vec<_>>()])).collect()
}

/// The checks, the finished calls and the outcome.
fn end(events: &[Value]) -> (Vec<Value>, Vec<String>, Value) {
    let finished = events.iter().filter(|e| e["kind"] == "step.result").map(|e| format!("{} {}", e["data"]["block"], e["data"]["verdict"]));
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap_or_else(|| panic!("no outcome: {events:#?}"));
    (checks(events), finished.collect(), json!([set["data"]["outcome"], set["data"]["verify"]]))
}

fn reference() -> Vec<Value> {
    let w = world("selected-crash-none");
    let (code, out) = w.start_here("direct", None, |_| {});
    assert_eq!(code, 0, "{out}");
    let log = w.log(&w.only_build());
    let entries: Vec<usize> = checks(&log).iter().map(|c| c[1].as_array().unwrap().len()).collect();
    assert_eq!(entries, [2, 1, 1, 1], "a pass, the one rejection, and two checks without it: {:#?}", checks(&log));
    log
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

/// A build whose driver dies at event `n`; the log is left with exactly `n` events.
fn die_at(w: &World, n: usize) -> String {
    std::fs::write(w.path("die"), n.to_string()).unwrap();
    let clock: &'static Dying = Box::leak(Box::new(Dying { builds: w.root().join("builds"), n }));
    let ended = std::thread::scope(|s| s.spawn(|| w.start_here("direct", None, |d| d.clock = clock)).join());
    assert!(ended.is_err_and(|e| e.is::<Killed>()), "event {n}: the driver dies there");
    wait_until("the end of what it started", || {
        let left = processes_in(w.tmp.path());
        // SAFETY: kill(2) on processes that work in this test's own folder.
        left.iter().for_each(|&pid| unsafe { _ = libc::kill(pid as libc::pid_t, libc::SIGKILL) });
        left.is_empty().then_some(())
    });
    std::fs::remove_file(w.path("die")).unwrap();
    let id = w.only_build();
    // The events of one append are one write, which a crash can cut.
    let file = w.build(&id).join("events.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.split_inclusive('\n').take(n).collect::<String>()).unwrap();
    assert_eq!(w.log(&id).len(), n);
    id
}

#[test]
fn killed_at_every_event_the_build_ends_as_the_one_that_ran_through() {
    let whole = reference();
    let points: Vec<usize> = (1..whole.len()).collect();
    in_parallel(&points, |&n| {
        let w = world("selected-crash-at");
        let id = die_at(&w, n);
        let ended = w.log(&id).iter().any(|e| e["kind"] == "outcome.set");
        let o = w.run(&["resume-build", &id, "--json"]);
        assert_eq!(o.status.code(), Some(if ended { 2 } else { 0 }), "event {n}: {}\n{}", stdout(&o), stderr(&o));
        assert_eq!(end(&w.log(&id)), end(&whole), "event {n}");
    });
}

#[test]
fn stopped_or_killed_inside_a_selected_entry_the_build_ends_the_same() {
    let whole = reference();
    in_parallel(&[libc::SIGTERM, libc::SIGKILL], |&sig| {
        let w = world("selected-crash-inside");
        std::fs::write(w.path("hang"), "").unwrap();
        let driver = w.spawn_start(&["Add retry", "--lane", "direct", "--json"]);
        wait_until("the selected command", || w.path("runs").exists().then_some(()));
        signal(driver.id(), sig);
        let o = driver.wait_with_output().unwrap();
        assert_eq!(o.status.code(), (sig == libc::SIGTERM).then_some(130), "{}", stderr(&o));
        let id = w.only_build();
        assert_eq!(processes_gone_from(&w.root().join("worktrees").join(&id)), Vec::<i64>::new(), "the command ends with its driver");
        assert!(checks(&w.log(&id)).is_empty(), "nothing is recorded of the entry that was cut off");
        std::fs::remove_file(w.path("hang")).unwrap();
        let o = w.run(&["resume-build", &id, "--json"]);
        assert_eq!(o.status.code(), Some(0), "{}\n{}", stdout(&o), stderr(&o));
        assert_eq!(end(&w.log(&id)), end(&whole));
    });
}
