//! A correction whose driver ends as if it was killed: after each of its steps (version stored,
//! refs written, uncommitted work saved, event written, branch and worktree moved) and at every
//! event after it. Before the event `corrected` the build is as if it was never corrected; from
//! it on a plain resume ends as the correction that ran through. No commit is lost. The last test
//! cuts the log inside the append of the event and its `reopened`.

mod common;

use std::collections::BTreeSet;

use common::world::*;
use common::{commit_file, git};
use lanefactory::cli::ResumeArgs;
use lanefactory::driver::Point;
use lanefactory::restore;
use serde_json::Value;

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
const REST: &str = "    lane.check()\n    lane.review()\n    lane.finish()\n";

/// Which options a correction has.
#[derive(Debug, Clone, Copy, PartialEq)]
enum How {
    Script,
    From,
    All,
}

impl How {
    /// The driver's points in this correction before its event, and after it.
    fn points(self) -> (Vec<Point>, Vec<Point>) {
        let saving = [Point::Restore(restore::Point::Commits), Point::Restore(restore::Point::Saved)];
        let moving = [Point::Corrected, Point::Restore(restore::Point::Moved), Point::Back];
        match self {
            How::Script => (vec![Point::Stored], vec![Point::Corrected]),
            How::From => (saving.to_vec(), moving.to_vec()),
            How::All => ([&[Point::Stored], &saving[..]].concat(), moving.to_vec()),
        }
    }
}

/// A build that stopped after two changes, and the correction of it.
struct Stopped {
    w: World,
    id: String,
    args: ResumeArgs,
    /// Every commit there was, and those that must stay reachable.
    commits: BTreeSet<String>,
    /// The log when it stopped.
    log: Vec<u8>,
}

fn change(label: &str, prompt: &str) -> String {
    format!("    lane.change('{label}', prompt='{prompt}')\n")
}

fn reachable(w: &World, id: &str) -> BTreeSet<String> {
    let mut args = vec!["rev-list".to_string(), format!("lanefactory/{id}")];
    args.extend(w.saved().into_iter().map(|(r, _)| r));
    git(&w.repo(), &args.iter().map(String::as_str).collect::<Vec<_>>()).lines().map(str::to_string).collect()
}

impl Stopped {
    fn new(how: How) -> Stopped {
        let w = World::new("correct-crash", GATE);
        w.script("default", &ok_session());
        w.reviews_accept();
        let mark = w.path("mark");
        // With --from alone the lane itself has to go on, once `mark` is there.
        let stops = format!("    if not __import__('os').path.exists({:?}): raise ValueError('oops')\n", mark.to_str().unwrap());
        let main = |body: &[&str]| format!("def main(lane):\n{}", body.concat());
        let two = change("two", "Second.");
        let lane = w.lane("lane.py", &main(&[&change("one", "First."), &two, &stops, REST]));
        let (code, out) = w.start_here(&lane, None, |_| {});
        assert_eq!(code, 1, "{out}");
        let id = w.only_build();
        let mut args = ResumeArgs { build: Some(id.clone()), json: true, ..Default::default() };
        if how != How::From {
            let one = change("one", if how == How::All { "First, but better." } else { "First." });
            args.script = Some(w.lane("fixed.py", &main(&[&one, &two, REST])));
        }
        if how != How::Script {
            args.from = Some("two".into());
            let wt = w.root().join("worktrees").join(&id);
            commit_file(&wt, "later.txt", "later\n");
            std::fs::write(wt.join("later.txt"), "staged\n").unwrap();
            git(&wt, &["add", "later.txt"]);
            std::fs::write(wt.join("new.txt"), "new\n").unwrap();
        }
        args.keep_changed = how == How::All;
        let commits = reachable(&w, &id);
        let log = std::fs::read(w.build(&id).join("events.jsonl")).unwrap();
        Stopped { w, id, args, commits, log }
    }

    fn log_now(&self) -> Vec<u8> {
        std::fs::read(self.w.build(&self.id).join("events.jsonl")).unwrap()
    }

    /// The correction with a driver that ends at `dies`; whether it did.
    fn correct(&self, dies: &Dies<'_>) -> (i32, bool) {
        let died = std::cell::Cell::new(false);
        let watched = |p: Point| {
            let d = dies(p);
            died.set(died.get() || d);
            d
        };
        let (code, _) = self.w.resume_with(self.args.clone(), Some(&watched), |_| {});
        (code, died.get())
    }

    fn mark(&self) {
        std::fs::write(self.w.path("mark"), "").unwrap();
    }

    /// A plain `resume-build` of the binary, which is to end with `exit`.
    fn resume(&self, exit: i32) {
        let o = self.w.run(&["resume-build", &self.id, "--json"]);
        assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
    }

    /// Nothing is lost: the lines of the log, every commit, and the uncommitted work.
    fn all_is_kept(&self, how: How, at: &str) {
        assert!(self.log_now().starts_with(&self.log), "{at}");
        assert!(self.commits.is_subset(&reachable(&self.w, &self.id)), "{at}: a commit is lost");
        if how != How::Script {
            for (file, text) in [("new.txt", "new\n"), ("later.txt", "staged\n"), ("later.txt", "later\n")] {
                let holds = |r: &str| {
                    let o = lanefactory::util::git_command(&self.w.repo()).args(["show", &format!("{r}:{file}")]).output().unwrap();
                    o.stdout == text.as_bytes()
                };
                assert!(self.w.saved().iter().any(|(r, _)| holds(r)), "{at}: {file} is lost");
            }
        }
    }

    /// What every correction of this kind ends with: the calls that count with their verdicts and
    /// marks, the outcome, and the files of the head.
    fn end(&self) -> (Vec<String>, Value, String) {
        let v: Value = serde_json::from_str(&stdout(&self.w.run(&["show-build", &self.id, "--json"]))).unwrap();
        let counts = |s: &&Value| s["dropped"] != true && s["verdict"] != "interrupted";
        let calls = v["steps"].as_array().unwrap().iter().filter(counts);
        let calls = calls.map(|s| format!("{} {} {}", s["block"], s["verdict"], s["kept"] == true)).collect();
        let files = git(&self.w.repo(), &["ls-tree", "-r", "--name-only", &format!("lanefactory/{}", self.id)]);
        (calls, v["outcome"].clone(), files)
    }

    /// The changes on the branch by label.
    fn changes(&self) -> Vec<String> {
        let text = git(&self.w.repo(), &["show", &format!("lanefactory/{}:retry.txt", self.id)]);
        text.lines().map(|l| l.split('-').nth(1).unwrap().to_string()).collect()
    }

    /// The number of sessions of the first change, which no correction here repeats.
    fn first_ran_once(&self) {
        let log = self.w.log(&self.id);
        assert_eq!(log.iter().filter(|e| e["kind"] == "session.started" && e["data"]["block"] == "one").count(), 1);
    }
}

/// A correction that ran through: how it ends, and the length of its log.
fn reference(how: How) -> ((Vec<String>, Value, String), usize) {
    let s = Stopped::new(how);
    s.mark();
    let (code, died) = s.correct(&|_| false);
    assert_eq!((code, died), (0, false), "{how:?}");
    s.all_is_kept(how, "none");
    assert_eq!(s.changes(), ["one", "two"], "{how:?}");
    let end = s.end();
    assert_eq!(end.1, "pass");
    (end, s.w.log(&s.id).len())
}

fn corrected(s: &Stopped) -> usize {
    s.w.log(&s.id).iter().filter(|e| e["kind"] == "corrected").count()
}

const HOW: [How; 3] = [How::Script, How::From, How::All];

#[test]
fn killed_before_its_event_a_correction_was_never_asked() {
    let ends = HOW.map(|h| reference(h).0);
    let cases: Vec<(usize, Point)> = (0..3).flat_map(|i| HOW[i].points().0.into_iter().map(move |p| (i, p))).collect();
    in_parallel(&cases, |&(i, point)| {
        let (how, at) = (HOW[i], format!("{:?} at {point:?}", HOW[i]));
        let s = Stopped::new(how);
        let wt = s.w.root().join("worktrees").join(&s.id);
        let state = || (git(&wt, &["rev-parse", "HEAD"]), git(&wt, &["status", "--porcelain"]));
        let before = state();
        assert_eq!(s.correct(&|p| p == point), (1, true), "{at}");
        assert_eq!(s.log_now(), s.log, "{at}: the log is as before");
        assert_eq!(state(), before, "{at}: so are branch and worktree");

        // The build goes on as without it: the old lane stops where it did.
        let steps = |s: &Stopped| s.w.log(&s.id).iter().filter(|e| e["kind"] == "step.opened").count();
        let opened = steps(&s);
        s.resume(1);
        let log = s.w.log(&s.id);
        let stop = &log.iter().rev().find(|e| e["kind"] == "script.stopped").unwrap()["data"];
        assert_eq!((stop["reason"].as_str(), steps(&s), corrected(&s)), (Some("script-error"), opened, 0), "{at}");

        // Given again, the correction ends as the one that was not killed.
        s.mark();
        assert_eq!(s.correct(&|_| false), (0, false), "{at}");
        assert_eq!((s.end(), corrected(&s)), (ends[i].clone(), 1), "{at}");
        s.first_ran_once();
        s.all_is_kept(how, &at);
    });
}

#[test]
fn killed_after_its_event_a_plain_resume_completes_the_correction() {
    let ends = HOW.map(|h| reference(h).0);
    let cases: Vec<(usize, Point)> = (0..3).flat_map(|i| HOW[i].points().1.into_iter().map(move |p| (i, p))).collect();
    in_parallel(&cases, |&(i, point)| {
        let (how, at) = (HOW[i], format!("{:?} at {point:?}", HOW[i]));
        let s = Stopped::new(how);
        s.mark();
        assert_eq!(s.correct(&|p| p == point), (1, true), "{at}");
        assert_eq!(corrected(&s), 1, "{at}");
        s.all_is_kept(how, &at);
        s.resume(0);
        assert_eq!((s.end(), corrected(&s)), (ends[i].clone(), 1), "{at}");
        assert_eq!(s.changes(), ["one", "two"], "{at}");
        s.first_ran_once();
        s.all_is_kept(how, &at);
    });
}

/// What the next driver finds and keeps, and what the dead one kept without saying so, is in the
/// log and the reports, each ref once.
#[test]
fn refs_written_after_the_event_are_shown_after_a_crash_too() {
    let points = [Point::Corrected, Point::Restore(restore::Point::Moved), Point::Back];
    in_parallel(&points, |&point| {
        let at = format!("{point:?}");
        let s = Stopped::new(How::From);
        s.mark();
        assert_eq!(s.correct(&|p| p == point), (1, true), "{at}");
        let wt = s.w.root().join("worktrees").join(&s.id);
        std::fs::write(wt.join("late.txt"), "late\n").unwrap();
        // Once more, with a driver that dies when the way back is done.
        if point == Point::Corrected {
            let again = ResumeArgs { build: Some(s.id.clone()), json: true, ..Default::default() };
            assert_eq!(s.w.resume_with(again, Some(&|p| p == Point::Restore(restore::Point::Moved)), |_| {}).0, 1, "{at}");
        }
        s.resume(0);
        let v: Value = serde_json::from_str(&stdout(&s.w.run(&["show-build", &s.id, "--json"]))).unwrap();
        let mut shown: Vec<&str> = v["corrections"][0]["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
        shown.sort_unstable();
        let saved = s.w.saved();
        assert_eq!(shown, saved.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>(), "{at}");
        let handoff = std::fs::read_to_string(s.w.build(&s.id).join("handoff.md")).unwrap();
        assert!(shown.iter().all(|r| handoff.contains(r)), "{at}: {handoff}");
        s.all_is_kept(How::From, &at);
    });
}

/// At every event from the correction on, the ones that keep a result included.
#[test]
fn killed_at_any_later_event_a_plain_resume_ends_the_same() {
    let ends = HOW.map(reference);
    let cases: Vec<(usize, u64)> = (0..3)
        .flat_map(|i| {
            let from = Stopped::new(HOW[i]).w;
            let from = from.log(&from.only_build()).len();
            (from + 1..ends[i].1).map(move |n| (i, n as u64))
        })
        .collect();
    assert!(cases.len() > 30, "{}", cases.len());
    in_parallel(&cases, |&(i, n)| {
        let (how, at) = (HOW[i], format!("{:?} at event {n}", HOW[i]));
        let s = Stopped::new(how);
        s.mark();
        let (_, died) = s.correct(&|p| matches!(p, Point::Logged(m) if m >= n));
        let ended = s.w.log(&s.id).iter().any(|e| e["kind"] == "outcome.set");
        assert!(died || ended, "{at}");
        if !ended {
            s.resume(0);
        }
        assert_eq!((s.end(), corrected(&s)), (ends[i].0.clone(), 1), "{at}");
        s.first_ran_once();
        s.all_is_kept(how, &at);
    });
}

/// The one append of `corrected` and `reopened` cut between the two lines, and inside the second:
/// the answer and the new session limit of the command are not lost.
#[test]
fn a_log_cut_after_the_correction_keeps_the_answer_and_the_session_limit() {
    let cases: Vec<(bool, usize)> = [false, true].into_iter().flat_map(|answers| [0, 1, 40].map(|torn| (answers, torn))).collect();
    in_parallel(&cases, |&(answers, torn)| {
        let at = format!("answer {answers}, {torn} bytes of reopened");
        let w = World::new("correct-cut", GATE);
        w.script("default", &ok_session());
        w.reviews_accept();
        if answers {
            let mut asks = initialize();
            asks.push(call(2, "result", serde_json::json!({"status": "blocked", "summary": "unsure", "question": "Which port?"})));
            w.script("03-two-a1", &asks);
        }
        let lane = |rest: &str| format!("def main(lane):\n{}{}{rest}", change("one", "First."), change("two", "Second."));
        let limit = if answers { "9" } else { "1" };
        let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", &lane(REST)), "--max-sessions", limit, "--json"]);
        assert_eq!(o.status.code(), Some(if answers { 3 } else { 4 }), "{at}: {}", stderr(&o));
        let id = w.only_build();
        let args = ResumeArgs {
            build: Some(id.clone()),
            script: Some(w.lane("fixed.py", &lane(&format!("    # fixed\n{REST}")))),
            answer: answers.then(|| lanefactory::cli::AnswerSource::Text("Port 8080.".into())),
            max_sessions: Some(20),
            json: true,
            ..Default::default()
        };
        assert_eq!(w.resume_with(args, Some(&|p| p == Point::Corrected), |_| {}).0, 1, "{at}");
        let path = w.build(&id).join("events.jsonl");
        let log = std::fs::read(&path).unwrap();
        let last = log[..log.len() - 1].iter().rposition(|b| *b == b'\n').unwrap() + 1;
        assert!(String::from_utf8_lossy(&log[last..]).contains(r#""kind":"reopened""#), "{at}");
        std::fs::write(&path, &log[..last + torn]).unwrap();

        let shown = stdout(&w.run(&["show-build", &id]));
        assert!(shown.contains(&format!("lanefactory resume-build {id}\n")), "{at}: {shown}");
        let o = w.run(&["resume-build", &id, "--json"]);
        assert_eq!(o.status.code(), Some(0), "{at}: {}\n{}", stdout(&o), stderr(&o));
        let events = w.log(&id);
        let reopened: Vec<&Value> = events.iter().filter(|e| e["kind"] == "reopened").map(|e| &e["data"]).collect();
        assert_eq!(reopened.len(), 1, "{at}");
        assert_eq!((reopened[0]["max_sessions"].as_u64(), reopened[0]["answer"].as_str()), (Some(20), answers.then_some("Port 8080.")), "{at}");
        if answers {
            let opened = events.iter().rfind(|e| e["kind"] == "step.opened" && e["data"]["block"] == "two").unwrap();
            let brief = w.build(&id).join(opened["data"]["dir"].as_str().unwrap()).join("brief.md");
            assert!(std::fs::read_to_string(brief).unwrap().contains("Port 8080."), "{at}");
        }
    });
}
