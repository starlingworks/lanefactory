//! Script builds end to end (`start-build --lane FILE.py`) on the fake runtime and a real
//! `python3`: the calls and values of slice 4a, what is refused before the start, the briefs
//! of its sessions, the retry and the replacement of an unfinished call, and
//! every stop. The scenarios of a test run side by side, each in a world of its own.

mod common;

use std::path::Path;
use std::time::Duration;

use common::git;
use common::world::*;
use lanefactory::driver::Point;
use lanefactory::restore;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
/// Rejects the state with exactly one line in `retry.txt`: a line per change session.
const NOT_ONE: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 1\"]\n";

fn world(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    w.script("default", &ok_session());
    w.reviews_accept();
    w
}

/// `start-build` with the lane `text`; the build id.
fn start(w: &World, text: &str, exit: i32) -> String {
    let lane = w.lane("lane.py", text);
    let o = w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]);
    assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
    w.only_build()
}

/// A plain `resume-build` that passes.
fn resume(w: &World, id: &str) -> Value {
    finished(&w.run(&["resume-build", id, "--json"]), 0).1
}

fn opened(events: &[Value]) -> Vec<&Value> {
    events.iter().filter(|e| e["kind"] == "step.opened").map(|e| &e["data"]).collect()
}

fn json_file(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_lane_file_drives_a_build_to_a_pass() {
    let w = world("script-pass", GATE);
    // The first driver stops at the review: two sessions without a result.
    w.script("08-look-a1", &initialize());
    w.script("09-look-a2", &initialize());
    let id = start(
        &w,
        "def main(lane):\n    print('goal', lane.goal, lane.args)\n    assert lane.head == lane.base\n    \
         one = lane.change('a.b')\n    assert one.files == ['retry.txt'] and not one.unchanged and one.data is None\n    \
         assert one.commit == str(lane.head) and one.summary == 'appended to retry.txt'\n    \
         with lane.scope('in'):\n        lane.change('a_b')\n    lane.change('a_b')\n    lane.change('a.b')\n    \
         first = lane.check()\n    assert first.ok and first.failures == [] and first.call == 'verify'\n    \
         again = lane.check()\n    assert again.call == 'verify#2' and again.verdict == first.verdict and again.summary == first.summary\n    \
         found = lane.review(label='look')\n    assert found.ok and found.findings == []\n    lane.finish()\n",
        1,
    );
    assert_eq!(w.log(&id).iter().filter(|e| e["kind"] == "script.stopped").count(), 0);
    let steps: Vec<_> = opened(&w.log(&id)).iter().map(|d| d["dir"].as_str().unwrap().to_string()).collect();
    assert_eq!(
        steps[..8],
        ["01-setup-a1", "02-a_b-a1", "03-in_a_b-a1", "04-a_b-a1", "05-a_b-a2", "06-verify-a1", "07-verify-a2", "08-look-a1"].map(|s| format!("steps/{s}"))
    );
    w.script("10-look-a3", &review_session(&[]));
    resume(&w, &id);

    let log = w.log(&id);
    let steps = opened(&log);
    let of = |label: &str| steps.iter().rev().find(|d| d["block"] == label).unwrap();
    assert_eq!(steps.iter().filter(|d| d["block"] == "a.b").map(|d| d["use"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2]);
    assert_eq!((of("a_b")["line"].as_str(), of("in/a_b")["line"].as_str()), (Some("lane.py:9"), Some("lane.py:8")));
    let created = &log[0]["data"];
    assert_eq!((&created["lane"], &created["script"]), (&json!("lane.py"), &json!({"file": "script/lane/lane.py", "api": 1})));
    let started: Vec<_> = log.iter().filter(|e| e["kind"] == "script.started").collect();
    assert_eq!(started.len(), 2, "one per driver");
    assert_eq!(started[0]["data"]["sha256"], created["lane_hash"]);
    assert!(started[0]["data"]["python"].as_str().unwrap().starts_with("3."));

    // The second check ran nothing: a result of its own that points to the first.
    let result = |label: &str, attempt: u64| {
        let same = |e: &&Value| e["kind"] == "step.result" && e["data"]["block"] == label && e["data"]["attempt"] == attempt;
        &log.iter().find(same).unwrap()["data"]
    };
    let head = result("a.b", 2)["artifacts"][0]["snapshot"].clone();
    assert_eq!(result("verify", 2)["evidence"], json!({"block": "verify", "attempt": 1, "snapshot": head}));
    assert_eq!(result("verify", 1).get("evidence"), None);
    assert_eq!(log.iter().filter(|e| e["kind"] == "verify.recorded").count(), 1);
    assert!(!w.build(&id).join(steps[6]["dir"].as_str().unwrap()).join("gates").exists());

    // The arguments as sent stand apart from the engine's, also for the ending.
    let args = |label: &str| json_file(&w.build(&id).join(of(label)["dir"].as_str().unwrap()).join("call.json"));
    assert_eq!(args("a_b"), json!({"class": "worker", "role": "implement", "script": {}}));
    assert_eq!(args("record"), json!({"call": "finish", "op": "finish", "script": {}}));
    assert!(!w.build(&id).join("lane.json").exists());
    let printed = std::fs::read_to_string(w.build(&id).join("script/output.log")).unwrap();
    assert_eq!(printed, "goal Add retry {}\n".repeat(2), "prints go to a file of the build");
    assert_eq!(w.saved(), []);
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("06-verify-a1/gates/0-tests.out"), "the output of the check that ran: {handoff}");
}

#[test]
fn what_a_build_cannot_run_is_refused_before_it_exists() {
    let main = |body: &str| format!("import json\ndef main(lane):\n    lane.change()\n    {body}\n");
    let mut cases: Vec<(String, String)> = [
        ("lane.run('x', ['true'], at=lane.base)", "lane.run has no argument at"),
        ("lane.ask('x', 'why')", "unknown name lane.ask"),
        ("if lane.goal == 'rare': lane.ask('x', 'why')", "unknown name lane.ask"),
        ("lane.review(by='scout')", "lane.review has no argument by"),
        ("lane.check(at=lane.base)", "lane.check has no argument at"),
        ("lane.change(inputs=['x', lane.base])", "an input must be a result, a text or a Path, not a snapshot (lane.base)"),
        ("lane.verify()", "unknown name lane.verify"),
        ("lane.check(only=1)", "lane.check has no argument only"),
    ]
    .map(|(body, why)| (main(body), format!("lane.py:4: {why}")))
    .to_vec();
    cases.push(("def main(lane):\n    x = = 1\n".into(), "lane.py:2: syntax error".into()));
    in_parallel(&cases, |(text, why)| {
        let w = World::new("script-refused", GATE);
        let lane = w.lane("lane.py", text);
        let o = w.run(&["start-build", "Add retry", "--lane", &lane]);
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{text}: {}", stderr(&o));
        assert!(stderr(&o).contains(why.as_str()), "{why}: {}", stderr(&o));
    });

    let w = world("script-no-file", GATE);
    let refused = |lane: &str| {
        let o = w.run(&["start-build", "Add retry", "--lane", lane]);
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{}", stderr(&o));
        stderr(&o)
    };
    assert!(refused("gone.py").contains("no lane file gone.py"));
    let lane = w.fixture_lane("feature-nodesign.py");
    std::os::unix::fs::symlink("feature-nodesign.py", w.path("lanes/link.txt")).unwrap();
    assert!(refused(&lane).contains("holds a symlink"));
    std::fs::remove_file(w.path("lanes/link.txt")).unwrap();

    // Python is needed for every lane: the built-in ones are scripts too.
    let path = w.path_without_python();
    for lane in [&lane, "skeleton", "feature"] {
        let o = w.cmd(&w.repo(), &["start-build", "Add retry", "--lane", lane]).env("PATH", &path).output().unwrap();
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{lane}");
        assert!(stderr(&o).contains("lane scripts need Python 3.9 or later: python3 not found on PATH"), "{}", stderr(&o));
    }
}

/// A call the name check does not see is refused where the script reaches it. The texts of
/// Python's own errors differ between its versions, so a part of each is compared.
#[test]
fn a_hidden_call_and_an_engine_label_stop_the_build() {
    let input = "an input must be a result, a text or a Path, not Snapshot";
    let cases = [
        ("getattr(lane, 'run')('x', ['true'], at=lane.base)", "script-error", 3, "unexpected keyword argument 'at'"),
        ("other = lane\n    other.ask('x', 'why?')", "script-error", 4, "has no attribute 'ask'"),
        ("other = lane\n    other.check(at=lane.base)", "script-error", 4, "unexpected keyword argument 'at'"),
        ("given = [lane.base]\n    lane.change(inputs=given)", "script-error", 4, input),
        ("accepted(lane, inputs=(lane.head,))", "script-error", 3, input),
        ("lane.change('setup')", "refused", 3, "setup is a step of the engine; a call needs another label"),
        ("lane.check('final-check')", "refused", 3, "final-check is a step of the engine; a call needs another label"),
        ("lane.review('record')", "refused", 3, "record is a step of the engine; a call needs another label"),
    ];
    in_parallel(&cases, |(body, reason, line, why)| {
        let w = world("script-hidden", GATE);
        let id = start(&w, &format!("from lanefactory import accepted\ndef main(lane):\n    {body}\n"), 1);
        let log = w.log(&id);
        let stop = &log.iter().find(|e| e["kind"] == "script.stopped").unwrap()["data"];
        assert_eq!((stop["reason"].as_str(), stop["line"].as_str()), (Some(*reason), Some(format!("lane.py:{line}").as_str())), "{stop}");
        let message = stop["message"].as_str().unwrap();
        assert!(if *reason == "refused" { message == *why } else { message.contains(why) }, "{body}: {message}");
        assert_eq!(closed(&log), ["setup#1 ok"]);
    });
}

/// The briefs of a script's sessions over a gate repair and a review repair: their sections, and
/// that a change step may find nothing to change.
#[test]
fn a_script_gives_each_session_its_brief() {
    let w = world("script-briefs", NOT_ONE);
    w.script("06-review-a1", &review_session(&[("blocking", "the retry never stops"), ("minor", "name the constant")]));
    let (code, out) = w.start_here(&w.fixture_lane("feature-nodesign.py"), None, |_| {});
    assert_eq!(code, 0, "{out}");
    let log = w.log(&w.only_build());
    let dirs: Vec<String> = opened(&log).iter().map(|d| d["dir"].as_str().unwrap().trim_start_matches("steps/").to_string()).collect();
    assert_eq!(dirs.len(), 10, "{dirs:?}");
    let brief = |dir: &str| std::fs::read_to_string(w.build(&w.only_build()).join("steps").join(dir).join("brief.md")).ok();
    let briefs: Vec<(&str, String)> = dirs.iter().filter_map(|d| Some((d.as_str(), brief(d)?))).collect();
    let sections = |text: &str| text.lines().filter_map(|l| l.strip_prefix("# ")).map(str::to_string).collect::<Vec<_>>().join(", ");
    let got: Vec<(&str, String)> = briefs.iter().map(|(d, t)| (*d, sections(t))).collect();
    let want = [
        ("02-implement-a1", "Role, Goal, Worktree, Ending"),
        ("04-implement-a2", "Role, Goal, Repair, Worktree, Ending"),
        ("06-review-a1", "Role, Goal, Gates, Diff, Worktree, Ending"),
        ("07-implement-a3", "Role, Goal, Repair, Worktree, Ending"),
        ("09-review-a2", "Role, Goal, Gates, Diff, Earlier findings, Worktree, Ending"),
    ];
    assert_eq!(got, want.map(|(d, s)| (d, s.to_string())));
    for (dir, text) in &briefs {
        assert_eq!(text.ends_with(lanefactory::brief::ENDING_UNCHANGED), dir.contains("implement"), "{dir}: {text}");
    }
    assert!(briefs[1].1.contains("The previous attempt was rejected by the `tests` gate"), "{}", briefs[1].1);
    for i in [3, 4] {
        assert!(briefs[i].1.contains("the retry never stops"), "{}", briefs[i].1);
    }
}

/// Asks for `first` until the file `mark` exists, then for `second`.
fn branching(w: &World) -> String {
    let mark = w.path("mark");
    format!(
        "import os\ndef main(lane):\n    lane.change('before')\n    lane.change('second' if os.path.exists({mark:?}) else 'first')\n    \
         lane.check()\n    lane.review()\n    lane.finish()\n"
    )
}

/// The build stops after two sessions of `first` without a result; the first of them left a
/// commit, a tracked change and an untracked file, each if asked.
fn stopped_with_work(tag: &str, commit: bool, dirt: bool) -> (World, String) {
    let w = world(tag, GATE);
    let mut left = initialize();
    if commit {
        left.push(COMMIT.into());
    }
    if dirt {
        left.push("!echo changed >> README && echo new > new.txt".into());
    }
    w.script("03-first-a1", &left);
    w.script("04-first-a2", &initialize());
    let id = start(&w, &branching(&w), 1);
    assert_eq!(closed(&w.log(&id))[2..], ["first#1 no-result", "first#2 no-result"]);
    (w, id)
}

const WORK: [(bool, bool); 3] = [(true, false), (false, true), (true, true)];

#[test]
fn the_same_call_again_finds_its_branch_and_worktree_as_they_were() {
    in_parallel(&WORK, |&(commit, dirt)| {
        let (w, id) = stopped_with_work("script-retry", commit, dirt);
        let wt = w.root().join("worktrees").join(&id);
        let before = (git(&wt, &["rev-parse", "HEAD"]), git(&wt, &["status", "--porcelain"]));
        // The session says what it finds before it does anything.
        let mut s = initialize();
        let found = w.path("found");
        s.push(format!("!(git rev-parse HEAD; git status --porcelain) > '{}'; git checkout -q -- README; rm -f new.txt", found.display()));
        s.push(COMMIT.into());
        s.push(call(2, "result", json!({"status": "ok", "summary": "done", "commit": "@HEAD@"})));
        w.script("05-first-a3", &s);
        resume(&w, &id);
        let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        assert_eq!(words(&std::fs::read_to_string(&found).unwrap()), words(&format!("{} {}", before.0, before.1)));
        assert_eq!(before.1.is_empty(), !dirt);
        assert_eq!(w.saved(), []);
        assert_eq!(closed(&w.log(&id))[4], "first#3 ok");
        let lines = git(&w.repo(), &["show", &format!("lanefactory/{id}:retry.txt")]).lines().count();
        assert_eq!(lines, 2 + commit as usize, "the commit ahead is part of the branch");
    });
}

#[test]
fn another_call_keeps_the_work_under_refs_and_starts_at_the_head() {
    let crashes = [None, Some(restore::Point::Saved), Some(restore::Point::Moved)];
    let cases: Vec<_> = WORK.iter().flat_map(|w| crashes.map(|c| (*w, c))).collect();
    in_parallel(&cases, |&((commit, dirt), crash)| {
        let (w, id) = stopped_with_work("script-replace", commit, dirt);
        let branch = format!("lanefactory/{id}");
        let tip = git(&w.repo(), &["rev-parse", &branch]);
        let head = w.log(&id).iter().rev().find(|e| e["kind"] == "step.result").map(|e| commit_of(&e["data"]).to_string()).unwrap();
        assert_eq!(tip != head, commit);
        std::fs::write(w.path("mark"), "").unwrap();
        // The files of the call that is replaced no longer matter.
        std::fs::write(w.build(&id).join("steps/03-first-a1/call.json"), "{}").unwrap();
        if let Some(point) = crash {
            let (code, _) = w.resume_here(&id, Some(&|p| p == Point::Restore(point)), |_| {});
            assert_eq!(code, 1);
            assert!(w.log(&id).last().unwrap()["kind"] != "driver.released", "as if killed");
        }
        resume(&w, &id);

        let saved = w.saved();
        // Named by the step of the newest try, whose number no other step has.
        assert!(saved.iter().all(|(r, _)| r.starts_with(&format!("refs/lanefactory/{id}/saved/4-"))), "{saved:?}");
        let expected = if crash.is_none() { (commit as usize + dirt as usize)..=2 } else { 1..=4 };
        assert!(expected.contains(&saved.len()), "{crash:?}: {saved:?}");
        if commit {
            assert_eq!(saved[0].1, tip, "the commit ahead");
        }
        if dirt {
            let holds = |c: &str| {
                let show = |f: &str| lanefactory::util::git_command(&w.repo()).args(["show", &format!("{c}:{f}")]).output().unwrap().stdout;
                show("new.txt") == b"new\n" && show("README") == b"base\nchanged\n"
            };
            assert!(saved.iter().any(|(_, c)| holds(c)), "{saved:?}");
        }
        // The new call began at the logged head, and nothing of the old one is on the branch.
        let log = w.log(&id);
        assert!(closed(&log).contains(&"second#1 ok".to_string()));
        let text = git(&w.repo(), &["show", &format!("{branch}:retry.txt")]);
        assert_eq!(text, "02-before-a1\n05-second-a1");
        assert_eq!(git(&w.repo(), &["show", &format!("{branch}:README")]), "base");
    });
}

/// What was staged and then written or deleted again is kept beside the worktree's version.
#[test]
fn another_call_keeps_staged_work_too() {
    let crashes = [None, Some(restore::Point::Saved), Some(restore::Point::Moved)];
    in_parallel(&crashes, |&crash| {
        let w = world("script-staged", GATE);
        let mut left = initialize();
        left.push("!echo A > both.txt; echo A > gone.txt; git add both.txt gone.txt; echo B > both.txt; rm gone.txt".into());
        w.script("03-first-a1", &left);
        w.script("04-first-a2", &initialize());
        let id = start(&w, &branching(&w), 1);
        mark(&w, &id);
        if let Some(point) = crash {
            assert_eq!(w.resume_here(&id, Some(&|p| p == Point::Restore(point)), |_| {}).0, 1);
        }
        resume(&w, &id);
        let saved = w.saved();
        let show = |r: &str, f: &str| git(&w.repo(), &["show", &format!("{r}:{f}")]);
        assert!(saved.len() >= 2, "{crash:?}: {saved:?}");
        assert_eq!(show(&saved[0].1, "both.txt"), "B", "{crash:?}");
        assert_eq!((show(&saved[1].1, "both.txt"), show(&saved[1].1, "gone.txt")), ("A".into(), "A".into()), "{crash:?}");
        assert_eq!(git(&w.repo(), &["show", &format!("lanefactory/{id}:retry.txt")]), "02-before-a1\n05-second-a1");
    });
}

/// `finish` is no call that counts.
#[test]
fn a_script_with_as_many_calls_as_allowed_still_ends() {
    let w = world("script-most-calls", GATE);
    let (code, out) = w.start_here(&w.lane("lane.py", PLAIN), None, |d| d.times.calls_max = 3);
    assert_eq!(code, 0, "{out}");
}

/// How a build stops, and what makes it go on.
struct Stop {
    name: &'static str,
    /// `MARK` stands for the path of a file that does not exist yet, as a Python text.
    lane: &'static str,
    tests: &'static str,
    /// Before the start.
    before: fn(&World),
    with: fn(&mut lanefactory::driver::Deps<'_>),
    /// Before a second run that stops, if the start does not.
    then: Option<fn(&World, &str)>,
    reason: &'static str,
    call: Option<&'static str>,
    line: Option<&'static str>,
    message: &'static str,
    /// What the user repairs before the plain resume.
    repair: fn(&World, &str),
}

fn mark(w: &World, _: &str) {
    std::fs::write(w.path("mark"), "").unwrap();
}

fn nothing(_: &World) {}

/// A lane that stops once by an exception, until `mark` exists.
const RAISES: &str = "import os\ndef main(lane):\n    lane.change('two' if os.path.exists(MARK2) else 'one')\n    \
    if not os.path.exists(MARK):\n        raise ValueError('no mark')\n    lane.check()\n    lane.review()\n    lane.finish()\n";
const PLAIN: &str = "def main(lane):\n    lane.change()\n    lane.check()\n    lane.review()\n    lane.finish()\n";

fn stops() -> Vec<Stop> {
    let base = Stop {
        name: "error",
        lane: RAISES,
        tests: GATE,
        before: nothing,
        with: |_| {},
        then: None,
        reason: "script-error",
        call: Some("one"),
        line: Some("lane.py:5"),
        message: "ValueError: no mark",
        repair: mark,
    };
    vec![
        Stop {
            name: "error before any call",
            lane: "import os\ndef main(lane):\n    if not os.path.exists(MARK):\n        raise ValueError('no mark')\n    lane.change()\n    \
                   lane.check()\n    lane.review()\n    lane.finish()\n",
            call: None,
            line: Some("lane.py:4"),
            ..base
        },
        Stop {
            name: "error at the import",
            lane: "import os\nif not os.path.exists(MARK):\n    raise ValueError('no mark')\ndef main(lane):\n    lane.change()\n    \
                   lane.check()\n    lane.review()\n    lane.finish()\n",
            call: None,
            line: Some("lane.py:3"),
            ..base
        },
        Stop {
            name: "ends before its finished calls",
            lane: "import os\ndef main(lane):\n    lane.change()\n    if os.path.exists(MARK2):\n        return\n    lane.check()\n    \
                   if not os.path.exists(MARK):\n        raise ValueError('no mark')\n    lane.review()\n    lane.finish()\n",
            then: Some(|w, _| std::fs::write(w.path("mark2"), "").unwrap()),
            reason: "replay-mismatch",
            call: Some("verify"),
            line: Some("lane.py:6"),
            message: "verify",
            repair: |w, id| {
                std::fs::remove_file(w.path("mark2")).unwrap();
                mark(w, id);
            },
            ..base
        },
        Stop {
            name: "mismatch",
            then: Some(|w, _| std::fs::write(w.path("mark2"), "").unwrap()),
            reason: "replay-mismatch",
            call: Some("two"),
            line: Some("lane.py:3"),
            message: "the script asks for two (change) where the finished call one (change) is recorded",
            repair: |w, id| {
                std::fs::remove_file(w.path("mark2")).unwrap();
                mark(w, id);
            },
            ..base
        },
        Stop {
            name: "changed file",
            then: Some(|w, id| {
                let file = w.build(id).join("steps/02-one-a1/result.json");
                std::fs::rename(&file, w.path("kept")).unwrap();
                std::fs::write(&file, "{}").unwrap();
            }),
            reason: "changed-file",
            call: Some("one"),
            line: Some("lane.py:3"),
            message: "steps/02-one-a1/result.json does not match the SHA-256 in the log",
            repair: |w, id| {
                std::fs::rename(w.path("kept"), w.build(id).join("steps/02-one-a1/result.json")).unwrap();
                mark(w, id);
            },
            ..base
        },
        Stop {
            name: "refused finish",
            lane: "import os\ndef main(lane):\n    lane.change()\n    lane.check()\n    if os.path.exists(MARK):\n        lane.review()\n    lane.finish()\n",
            reason: "refused",
            call: Some("finish"),
            line: Some("lane.py:7"),
            message: "no review of the final commit",
            ..base
        },
        Stop {
            name: "returned",
            lane: "import os\ndef main(lane):\n    lane.change()\n    lane.check()\n    if os.path.exists(MARK):\n        lane.review()\n        lane.finish()\n",
            call: Some("verify"),
            line: Some("lane.py:4"),
            message: "main returned without lane.finish()",
            ..base
        },
        Stop {
            name: "missing command",
            lane: PLAIN,
            tests: "[[tests]]\nrun = [\"TOOL\"]\n",
            reason: "environment",
            call: Some("verify"),
            line: Some("lane.py:3"),
            message: "could not run to its end (spawn)",
            repair: |w, _| tool(w, "exit 0"),
            ..base
        },
        Stop {
            name: "killed command",
            lane: PLAIN,
            tests: "[[tests]]\nrun = [\"TOOL\"]\n",
            before: |w| tool(w, "kill -9 $$"),
            reason: "environment",
            call: Some("verify"),
            line: Some("lane.py:3"),
            message: "could not run to its end (signal)",
            repair: |w, _| tool(w, "exit 0"),
            ..base
        },
        Stop {
            name: "slow command",
            lane: PLAIN,
            tests: "[[tests]]\nrun = [\"TOOL\"]\ntimeout_s = 1\n",
            before: |w| tool(w, "sleep 60"),
            reason: "environment",
            call: Some("verify"),
            line: Some("lane.py:3"),
            message: "could not run to its end (timeout)",
            repair: |w, _| tool(w, "exit 0"),
            ..base
        },
        Stop {
            name: "no runtime",
            lane: PLAIN,
            before: |w| w.runtime(false),
            with: |d| d.times.spawn_waits = [Duration::ZERO; 3],
            reason: "environment",
            call: Some("implement"),
            line: Some("lane.py:2"),
            message: "the runtime of implement attempt 1 could not be started",
            repair: |w, _| w.runtime(true),
            ..base
        },
        Stop {
            name: "runtime gone",
            then: Some(|w, id| {
                mark(w, id);
                std::fs::rename(w.path("bin/claude"), w.path("bin/away")).unwrap();
            }),
            reason: "environment",
            call: Some("review"),
            line: Some("lane.py:7"),
            message: "runtime claude not found on PATH",
            repair: |w, _| std::fs::rename(w.path("bin/away"), w.path("bin/claude")).unwrap(),
            ..base
        },
        Stop {
            name: "environment file gone",
            then: Some(|w, id| {
                mark(w, id);
                std::fs::rename(w.path("env.sh"), w.path("away.sh")).unwrap();
            }),
            reason: "environment",
            call: Some("verify"),
            line: Some("lane.py:6"),
            message: "does not exist",
            repair: |w, _| std::fs::rename(w.path("away.sh"), w.path("env.sh")).unwrap(),
            ..base
        },
        Stop {
            name: "no brief",
            lane: PLAIN,
            // A folder stands where the brief of the review goes.
            before: |w| {
                let line = "!mkdir -p \"$(dirname \"$FAKE_MCP_DIR\")\"/state/builds/*/steps && cd \"$(dirname \"$FAKE_MCP_DIR\")\"/state/builds/*/steps \
                            && mkdir -p 04-review-a1/brief.md";
                let mut s = ok_session();
                s.insert(3, line.into());
                w.script("default", &s);
            },
            reason: "environment",
            call: Some("review"),
            line: Some("lane.py:4"),
            message: "cannot write brief.md",
            repair: |_, _| {},
            ..base
        },
        Stop {
            name: "no request",
            lane: "import os\ndef main(lane):\n    lane.change()\n    while not os.path.exists(MARK):\n        pass\n    lane.check()\n    \
                   lane.review()\n    lane.finish()\n",
            with: |d| d.times.request_timeout = Duration::from_secs(1),
            call: Some("implement"),
            line: Some("lane.py:3"),
            message: "the script made no request for 1 s, after implement (lane.py:3)",
            ..base
        },
        Stop {
            name: "too many calls",
            lane: PLAIN,
            with: |d| d.times.calls_max = 2,
            reason: "calls",
            call: Some("review"),
            line: Some("lane.py:4"),
            message: "the script made more than 2 calls",
            repair: |_, _| {},
            ..base
        },
        base,
    ]
}

/// The profile's test command that [`stops`] breaks and repairs.
fn tool(w: &World, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let new = w.path("bin/tool.new");
    std::fs::write(&new, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&new, w.path("bin/tool")).unwrap();
}

#[test]
fn every_stop_says_where_and_a_plain_resume_goes_on() {
    in_parallel(&stops(), |s| {
        let w = world("script-stop", "");
        w.commit_tests(&s.tests.replace("TOOL", w.path("bin/tool").to_str().unwrap()));
        (s.before)(&w);
        let text = |p: &str| format!("{:?}", w.path(p).to_str().unwrap());
        let lane = w.lane("lane.py", &s.lane.replace("MARK2", &text("mark2")).replace("MARK", &text("mark")));
        let (mut code, mut out) = w.start_here(&lane, None, s.with);
        let id = w.only_build();
        if let Some(then) = s.then {
            assert_eq!(code, 1, "{}: {out}", s.name);
            then(&w, &id);
            (code, out) = w.resume_here(&id, None, s.with);
        }
        let log = w.log(&id);
        assert_eq!(code, 1, "{}: {out}", s.name);
        assert!(log.iter().all(|e| e["kind"] != "outcome.set"), "{}", s.name);
        let [.., stop, released] = &log[..] else { panic!("{log:?}") };
        assert_eq!((stop["kind"].as_str(), &released["data"]["reason"]), (Some("script.stopped"), &json!("error")), "{}", s.name);
        let d = &stop["data"];
        assert_eq!((d["reason"].as_str(), d["call"].as_str(), d["line"].as_str()), (Some(s.reason), s.call, s.line), "{}: {d}", s.name);
        assert!(d["message"].as_str().unwrap().contains(s.message), "{}: {d}", s.name);

        let last: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        let error = last["error"].as_str().unwrap_or_else(|| panic!("{last}"));
        let at = match s.call {
            Some(call) => format!("(call {call} at {})", s.line.unwrap()),
            None => format!("(at {})", s.line.unwrap()),
        };
        let resume_with = format!("lanefactory resume-build {id}");
        let corrected = format!("a corrected lane goes on with {resume_with} --script FILE.py");
        for part in [s.message, &at, &resume_with, &corrected] {
            assert!(error.contains(part), "{}: {part} in {error}", s.name);
        }
        let failed = log.iter().filter(|e| e["kind"] == "step.result" && e["data"]["verdict"] == "failed").count();
        assert_eq!(failed, 0, "{}: a stop is no failed call", s.name);

        let changes = |id: &str| w.log(id).iter().filter(|e| e["kind"] == "step.result" && e["data"]["type"] == "change").count();
        (s.repair)(&w, &id);
        let v = resume(&w, &id);
        assert_eq!((v["outcome"].as_str(), changes(&id)), (Some("pass"), 1), "{}: no finished session runs twice", s.name);
        assert_eq!(processes_gone_from(w.tmp.path()), Vec::<i64>::new(), "{}", s.name);
    });
}

#[test]
fn ctrl_c_ends_the_script_and_the_session() {
    // Not in the dry run before the start, where there is no build yet.
    let computing = "import os\ndef main(lane):\n    lane.change()\n    while os.listdir(BUILDS) and not os.path.exists(MARK):\n        pass\n    \
                     lane.check()\n    lane.review()\n    lane.finish()\n";
    in_parallel(&[("computes", computing), ("session", PLAIN)], |(name, text)| {
        let w = world("script-ctrl-c", GATE);
        if *name == "session" {
            let mut s = initialize();
            s.push(format!("!touch '{}'; exec sleep 300", w.path("running").display()));
            w.script("02-implement-a1", &s);
        }
        let mark_path = w.path("mark");
        let builds = w.root().join("builds");
        std::fs::create_dir_all(&builds).unwrap();
        let quoted = |p: &Path| format!("{:?}", p.to_str().unwrap());
        let lane = w.lane("lane.py", &text.replace("MARK", &quoted(&mark_path)).replace("BUILDS", &quoted(&builds)));
        let child = w.spawn_start(&["Add retry", "--lane", &lane, "--json"]);
        let id = w.wait_for_build();
        wait_until("the point of the interrupt", || match *name {
            "session" => w.path("running").exists().then_some(()),
            _ => w.log_now(&id).iter().any(|e| e["kind"] == "step.result" && e["data"]["type"] == "change").then_some(()),
        });
        assert!(!processes_in(w.tmp.path()).is_empty());
        // A script that computes is not given time to end by itself.
        std::thread::sleep(Duration::from_millis(200));
        let t0 = std::time::Instant::now();
        signal(child.id(), libc::SIGINT);
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(130), "{name}: {}", stderr(&o));
        if *name == "computes" {
            assert!(t0.elapsed() < Duration::from_millis(1500), "{:?}", t0.elapsed());
        }
        assert_eq!(processes_gone_from(w.tmp.path()), Vec::<i64>::new(), "{name}");
        let log = w.log(&id);
        assert_eq!(log.last().unwrap()["data"]["reason"], "interrupted", "{name}");
        assert!(log.iter().all(|e| e["kind"] != "script.stopped"), "{name}: an interrupt is no stop of the script");
        mark(&w, &id);
        resume(&w, &id);
    });
}

#[test]
fn a_build_runs_its_own_copy_of_the_lane() {
    let w = world("script-frozen", GATE);
    let text = format!(
        "import os\nfrom words import LABEL\ndef main(lane):\n    lane.change(LABEL)\n    if not os.path.exists({:?}):\n        raise ValueError('stop')\n    \
         lane.check()\n    lane.review()\n    lane.finish()\n",
        w.path("mark").to_str().unwrap()
    );
    let lanes = w.path("lanes");
    std::fs::create_dir_all(&lanes).unwrap();
    std::fs::write(lanes.join("words.py"), "LABEL = 'one'\n").unwrap();
    // The first session breaks the lane it was started from.
    let mut s = ok_session();
    s.insert(3, format!("!echo 'x = = 1' > '{0}/lane.py'; rm '{0}/words.py'", lanes.display()));
    w.script("02-one-a1", &s);
    let id = start(&w, &text, 1);
    assert_eq!(closed(&w.log(&id)), ["setup#1 ok", "one#1 ok"]);
    mark(&w, &id);

    let copy = w.build(&id).join("script/lane/words.py");
    let helper = w.build(&id).join("script/helper/lanefactory.py");
    for file in [&copy, &helper] {
        let good = std::fs::read(file).unwrap();
        std::fs::write(file, [&good[..], b"\n"].concat()).unwrap();
        let before = w.log(&id);
        let o = w.run(&["resume-build", &id]);
        assert_eq!((o.status.code(), w.log(&id)), (Some(1), before), "nothing is written");
        assert!(stderr(&o).contains("copy of its lane (script/) does not match lane_hash"), "{}", stderr(&o));
        std::fs::write(file, good).unwrap();
    }
    resume(&w, &id);
}

/// With the ending in the log a resume needs no script, nor Python, a runtime or the
/// environment file.
#[test]
fn an_admitted_ending_is_finished_without_the_script() {
    let w = world("script-ending", GATE);
    let ended = |p: Point| {
        let Point::Logged(_) = p else { return false };
        w.log(&w.only_build()).last().is_some_and(|e| e["kind"] == "step.opened" && e["data"]["block"] == "record")
    };
    let lane = w.lane("lane.py", "def main(lane):\n    lane.change()\n    lane.fail('not today')\n");
    assert_eq!(w.start_here(&lane, Some(&ended), |_| {}).0, 1);
    let id = w.only_build();
    let request = json_file(&w.build(&id).join("steps/03-record-a1/call.json"));
    assert_eq!(request, json!({"call": "fail", "op": "fail", "script": {"reason": "not today"}}));
    // Nor what no step is left for.
    std::fs::remove_file(w.path("bin/claude")).unwrap();
    std::fs::remove_file(w.path("env.sh")).unwrap();
    let o = w.cmd(&w.repo(), &["resume-build", &id, "--json"]).env("PATH", w.path_without_python()).output().unwrap();
    let (_, v) = finished(&o, 1);
    assert_eq!(v["outcome"], "fail");
    let log = w.log(&id);
    assert_eq!(log.iter().filter(|e| e["kind"] == "script.started").count(), 1);
    let again = opened(&log).pop().unwrap().clone();
    assert_eq!((again["dir"].as_str(), again["line"].as_str()), (Some("steps/04-record-a2"), Some("lane.py:3")));
    assert_eq!(json_file(&w.build(&id).join("steps/04-record-a2/call.json")), request);
    let set = &log.iter().find(|e| e["kind"] == "outcome.set").unwrap()["data"];
    assert_eq!(set["origin"], json!({"block": "implement", "attempt": 1, "verdict": "ok", "reason": "not today"}));
}

/// A driver that ended at the record step's `step.opened`, or after its result: the review the
/// pass rests on is compared again before the build goes on, without the script.
#[test]
fn a_changed_review_stops_an_admitted_pass() {
    in_parallel(&["step.opened", "step.result"], |&kind| {
        let w = world("script-ending-changed", GATE);
        let ended = |p: Point| {
            let Point::Logged(_) = p else { return false };
            w.log(&w.only_build()).last().is_some_and(|e| e["kind"] == kind && e["data"]["block"] == "record")
        };
        assert_eq!(w.start_here(&w.lane("lane.py", PLAIN), Some(&ended), |_| {}).0, 1);
        let id = w.only_build();
        let file = w.build(&id).join("steps/04-review-a1/result.json");
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, "{}").unwrap();
        let count = |kind: &str| w.log(&id).iter().filter(|e| e["kind"] == kind).count();
        let records = count("step.opened");
        let o = w.run(&["resume-build", &id]);
        assert_eq!(o.status.code(), Some(1), "{kind}: {}", stderr(&o));
        assert!(stderr(&o).contains("(call review at lane.py:4)"), "{kind}: {}", stderr(&o));
        let log = w.log(&id);
        let [.., stop, released] = &log[..] else { panic!("{log:?}") };
        assert_eq!((stop["data"]["reason"].as_str(), &released["data"]["reason"]), (Some("changed-file"), &json!("error")), "{kind}");
        let message = "call review: steps/04-review-a1/result.json does not match the SHA-256 in the log";
        assert_eq!(stop["data"]["message"], message, "{kind}");
        assert_eq!((count("step.opened"), count("outcome.set")), (records, 0), "{kind}");

        std::fs::write(&file, good).unwrap();
        assert_eq!(resume(&w, &id)["outcome"], "pass", "{kind}");
        assert_eq!(count("script.started"), 1, "{kind}: the script is not needed");
    });
}

#[test]
fn a_broken_python_and_a_cancel_need_no_script() {
    let w = world("script-no-python", GATE);
    let id = start(&w, &RAISES.replace("MARK2", "'/none'").replace("MARK", "'/none'"), 1);
    let path = w.path_without_python();
    let o = w.cmd(&w.repo(), &["resume-build", &id]).env("PATH", &path).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("python3 not found on PATH"), "{}", stderr(&o));
    let stop = w.log(&id).iter().rev().find(|e| e["kind"] == "script.stopped").unwrap()["data"].clone();
    assert_eq!(stop["reason"], "environment");
    // The label the retry names is the newest step's: the script was not asked.
    assert_eq!(w.log(&id).iter().find(|e| e["kind"] == "reopened").unwrap()["data"]["block"], "one");
    let o = w.cmd(&w.repo(), &["cancel-build", &id, "--json"]).env("PATH", &path).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let last = w.log(&id).pop().unwrap()["data"].clone();
    assert_eq!((last["outcome"].as_str(), &last["after"]), (Some("cancelled"), &Value::Null));
}

/// A review before any check, the engine's own check at `finish`, and both its answers.
#[test]
fn a_finish_without_a_check_gets_the_engines_own() {
    in_parallel(&[(GATE, 0, "pass"), ("[[tests]]\nrun = [\"false\"]\n", 1, "fail")], |&(tests, exit, outcome)| {
        let w = world("script-final-check", tests);
        let lane = w.lane("lane.py", "def main(lane):\n    lane.change()\n    lane.review()\n    lane.finish()\n");
        let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), exit);
        assert_eq!(v["outcome"], outcome);
        let steps: Vec<String> = closed(&w.log(&id)).iter().map(|s| s.split(' ').next().unwrap().to_string()).collect();
        assert_eq!(steps, ["setup#1", "implement#1", "review#1", "final-check#1", "record#1"]);
        let brief = std::fs::read_to_string(w.build(&id).join("steps/03-review-a1/brief.md")).unwrap();
        assert!(brief.contains("\n# Gates\n\nNo passed run of the full test suite is recorded"), "{brief}");
    });
}

#[test]
fn a_failed_session_raises_and_a_question_keeps_its_call() {
    let fail = |w: &World, step: &str| {
        let mut s = initialize();
        s.push(call(2, "result", json!({"status": "fail", "summary": "no idea"})));
        w.script(step, &s);
    };
    let w = world("script-failed", GATE);
    fail(&w, "02-implement-a1");
    let lane = w.lane("lane.py", PLAIN);
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), 1);
    assert_eq!(v["outcome"], "fail");
    let set = w.log(&id).iter().find(|e| e["kind"] == "outcome.set").unwrap()["data"].clone();
    assert_eq!(set["origin"], json!({"block": "implement", "attempt": 1, "verdict": "failed", "reason": "no idea"}));

    let w = world("script-caught", GATE);
    fail(&w, "02-first-a1");
    let id = start(
        &w,
        "from lanefactory import Failed\ndef main(lane):\n    try:\n        lane.change('first')\n    except Failed as e:\n        \
         assert str(e) == 'no idea' and lane.head == lane.base\n    lane.change('second')\n    lane.check()\n    lane.review()\n    lane.finish()\n",
        0,
    );
    assert_eq!(closed(&w.log(&id))[1..3], ["first#1 failed", "second#1 ok"]);

    let w = world("script-blocked", GATE);
    let mut s = initialize();
    s.push("!echo half > half.txt".into());
    s.push(call(2, "result", json!({"status": "blocked", "summary": "unsure", "question": "Which?"})));
    w.script("02-implement-a1", &s);
    let lane = w.lane("lane.py", PLAIN);
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), 3);
    assert_eq!((v["outcome"].as_str(), v["question"].as_str()), (Some("blocked"), Some("Which?")));
    let mut s = ok_session();
    s.insert(3, "!test \"$(cat half.txt)\" = half && rm half.txt".into());
    w.script("04-implement-a2", &s);
    finished(&w.run(&["resume-build", &id, "--answer", "This one", "--json"]), 0);
    let log = w.log(&id);
    assert_eq!(closed(&log)[1..4], ["implement#1 blocked", "record#1 ok", "implement#2 ok"]);
    assert_eq!(w.saved(), [], "the work of the call that asked stays in the worktree");
}
