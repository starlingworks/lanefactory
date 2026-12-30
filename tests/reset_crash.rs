//! A `lane.reset` whose driver ends as if it was killed: at each step of the way back and after
//! every event of the reset. A plain resume ends the build as the one that ran through, and
//! every commit that ever was a head can still be reached.

mod common;

use std::cell::Cell;
use std::collections::BTreeSet;

use common::git;
use common::world::*;
use lanefactory::driver::Point;
use lanefactory::restore;
use serde_json::Value;

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
const LANE: &str = "\
def main(lane):
    lane.change('a')
    a = lane.head
    lane.change('b')
    lane.reset(a)
    assert lane.head == a
    lane.check()
    lane.review()
    lane.finish()
";

/// The second change ignores a file it leaves: the way back finds it only once the rules of the
/// first are in force again.
fn world(tag: &str) -> World {
    let w = World::new(tag, GATE);
    w.script("default", &ok_session());
    w.reviews_accept();
    let mut b = ok_session();
    b.insert(3, "!echo '*.log' > .gitignore; git add .gitignore; echo ignored > x.log".into());
    w.sessions_of("b", &b);
    w
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The finished calls with their verdicts, and the outcome.
fn end(log: &[Value]) -> (Vec<String>, Value) {
    let done = of(log, "step.result").into_iter().map(|d| format!("{} {}", d["block"], d["verdict"])).collect();
    (done, of(log, "outcome.set")[0]["outcome"].clone())
}

/// Every commit that was a head is on the branch or under a ref, and so is the ignored file,
/// whose refs it returns.
fn nothing_is_lost(w: &World, id: &str, at: &str) -> Vec<String> {
    let refs = w.saved();
    let mut args = vec!["rev-list".to_string(), format!("lanefactory/{id}")];
    args.extend(refs.iter().map(|(r, _)| r.clone()));
    let kept = git(&w.repo(), &args.iter().map(String::as_str).collect::<Vec<_>>());
    let kept: BTreeSet<&str> = kept.lines().collect();
    let log = w.log(id);
    for d in of(&log, "step.result").into_iter().filter(|d| d["detail"] == "change") {
        assert!(kept.contains(commit_of(d)), "{at}: {} is lost", commit_of(d));
    }
    for d in of(&log, "head.set") {
        assert!(kept.contains(d["was"]["main"].as_str().unwrap()), "{at}");
        // What the log names is there.
        for r in d["refs"].as_array().unwrap() {
            assert!(refs.iter().any(|(name, _)| r == name), "{at}: {r}");
        }
    }
    let wt = w.root().join("worktrees").join(id);
    let holds = |r: &str| lanefactory::util::git_command(&w.repo()).args(["show", &format!("{r}:x.log")]).output().unwrap().stdout == b"ignored\n";
    let kept: Vec<&String> = refs.iter().map(|(r, _)| r).filter(|r| holds(r)).collect();
    assert!(wt.join("x.log").exists() || !kept.is_empty(), "{at}: the ignored file is lost");
    kept.into_iter().cloned().collect()
}

/// Every ref kept for a step whose reset moved the head is in the log, and `show-build` names
/// it below that reset, the ignored file too.
fn refs_are_named(w: &World, id: &str, at: &str) {
    let holds = nothing_is_lost(w, id, at);
    assert!(!holds.is_empty(), "{at}: x.log is under no ref");
    let log = w.log(id);
    let named: Vec<&str> =
        of(&log, "head.set").into_iter().chain(of(&log, "refs.saved")).flat_map(|d| d["refs"].as_array().unwrap()).map(|r| r.as_str().unwrap()).collect();
    let moved = of(&log, "head.set")[0]["refs"][0].as_str().unwrap().rsplit_once('-').unwrap().0;
    let shown = stdout(&w.run(&["show-build", id]));
    let line = shown.lines().find(|l| l.starts_with("  reset: ")).unwrap_or_else(|| panic!("{at}: {shown}"));
    for r in w.saved().iter().map(|(r, _)| r).filter(|r| r.starts_with(&format!("{moved}-"))).chain(&holds) {
        assert!(named.contains(&r.as_str()), "{at}: {r} is not in the log");
        assert!(line.contains(r.as_str()), "{at}: {r} is not in {line}");
    }
}

/// A resume that ends as the build that ran through.
fn completes(w: &World, id: &str, whole: &(Vec<String>, Value), at: &str) {
    nothing_is_lost(w, id, at);
    let o = w.run(&["resume-build", id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{at}: {}\n{}", stdout(&o), stderr(&o));
    let log = w.log(id);
    assert_eq!(&end(&log), whole, "{at}");
    let a = commit_of(of(&log, "step.result")[1]).to_string();
    let wt = w.root().join("worktrees").join(id);
    assert_eq!((git(&wt, &["rev-parse", "HEAD"]), git(&wt, &["status", "--porcelain"])), (a, String::new()), "{at}");
    assert_eq!(git(&wt, &["symbolic-ref", "HEAD"]), format!("refs/heads/lanefactory/{id}"), "{at}");
    assert_eq!(of(&log, "head.set").len(), 1, "{at}: the head moved once");
    refs_are_named(w, id, at);
}

/// The build that ran through: its end, and the numbers of the events of its reset.
fn reference() -> ((Vec<String>, Value), Vec<u64>) {
    let w = world("reset-crash-none");
    let (code, out) = w.start_here(&w.lane("lane.py", LANE), None, |_| {});
    assert_eq!(code, 0, "{out}");
    let id = w.only_build();
    let log = w.log(&id);
    refs_are_named(&w, &id, "none");
    let n = log.iter().position(|e| e["kind"] == "step.opened" && e["data"]["block"] == "reset").unwrap();
    assert_eq!(kinds(&log[n..n + 4]), ["step.opened", "head.set", "refs.saved", "step.result"]);
    (end(&log), log[n..n + 4].iter().map(|e| e["seq"].as_u64().unwrap()).collect())
}

fn points(events: &[u64]) -> Vec<Point> {
    let restore = [restore::Point::Commits, restore::Point::Saved, restore::Point::Moved].map(Point::Restore);
    // Before its first event the reset is only asked for.
    let first = events[0] - 1;
    restore.into_iter().chain((first..=*events.last().unwrap()).map(Point::Logged)).collect()
}

#[test]
fn killed_at_any_point_of_a_reset_a_plain_resume_completes_it() {
    let (whole, events) = reference();
    in_parallel(&points(&events), |&point| {
        let at = format!("{point:?}");
        let w = world("reset-crash");
        let (code, _) = w.start_here(&w.lane("lane.py", LANE), Some(&|p| p == point), |_| {});
        let id = w.only_build();
        assert_eq!(code, 1, "{at}");
        assert_ne!(w.log(&id).last().unwrap()["kind"], "driver.released", "{at}: as if killed");
        completes(&w, &id, &whole, &at);
    });
}

/// The resume is killed too, once at each step of the way back it makes.
#[test]
fn killed_again_while_it_is_completed_a_reset_still_ends() {
    let (whole, events) = reference();
    let restore = [restore::Point::Commits, restore::Point::Saved, restore::Point::Moved].map(Point::Restore);
    let cases: Vec<(Point, Point)> = points(&events).into_iter().flat_map(|a| restore.map(|b| (a, b))).collect();
    in_parallel(&cases, |&(first, second)| {
        let at = format!("{first:?}, then {second:?}");
        let w = world("reset-crash-twice");
        w.start_here(&w.lane("lane.py", LANE), Some(&|p| p == first), |_| {});
        let id = w.only_build();
        let died = Cell::new(false);
        let dies = |p: Point| {
            died.set(died.get() || p == second);
            p == second
        };
        let (code, _) = w.resume_here(&id, Some(&dies), |_| {});
        nothing_is_lost(&w, &id, &at);
        if died.get() {
            assert_eq!(code, 1, "{at}");
            completes(&w, &id, &whole, &at);
        } else {
            // Nothing was left to bring back.
            assert_eq!((code, end(&w.log(&id))), (0, whole.clone()), "{at}");
            refs_are_named(&w, &id, &at);
        }
    });
}

/// A corrected script that no longer asks for a reset which moved the head already: the build
/// stops, since the script would take another commit for head, and `--from` undoes the reset.
#[test]
fn a_reset_cut_off_after_its_event_is_not_passed_over() {
    let w = world("reset-crash-other");
    let dies = |p: Point| p == Point::Restore(restore::Point::Moved);
    assert_eq!(w.start_here(&w.lane("lane.py", LANE), Some(&dies), |_| {}).0, 1);
    let id = w.only_build();
    let other = w.lane("other.py", &LANE.replace("    lane.reset(a)\n    assert lane.head == a\n", ""));
    let o = w.run(&["resume-build", &id, "--script", &other]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let why = format!("reset has moved head and is not finished, and the lane asks for verify instead; lanefactory resume-build {id} --from reset undoes it");
    assert!(stderr(&o).contains(&why), "{}", stderr(&o));

    finished(&w.run(&["resume-build", &id, "--from", "reset", "--json"]), 0);
    let log = w.log(&id);
    let b = of(&log, "step.result").into_iter().rfind(|d| d["block"] == "b").map(commit_of).unwrap().to_string();
    assert_eq!(git(&w.repo(), &["rev-parse", &format!("lanefactory/{id}")]), b);
    nothing_is_lost(&w, &id, "undone");
}
