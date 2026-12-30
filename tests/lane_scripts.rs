//! Lane scripts on the fake engine, with a real `python3`: the example lanes of
//! `docs/lane-scripts.md` stopped at every point of every call and resumed, edited scripts
//! over finished calls, and scripts that break in every way the host has to survive.

mod common;

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{TempDir, fixture};
use lanefactory::event::Snapshot;
use lanefactory::fakeengine::{Canned, FakeEngine};
use lanefactory::replay::{self, CallRecord, CallState, MemRecords, Records, Request};
use lanefactory::script::Python;
use lanefactory::scripthost::{self, EndKind, Engine, Init, Options, Performed, Point, Prints, RunEnd, Stop, StopReason};
use serde_json::{Value, json};

fn python() -> Python {
    static P: OnceLock<Python> = OnceLock::new();
    P.get_or_init(|| Python::find(std::env::var_os("PATH").as_deref()).expect("python3")).clone()
}

fn options<'a>() -> Options<'a> {
    Options { python: Some(python()), timeout: Duration::from_secs(60), ..Options::default() }
}

fn base() -> Snapshot {
    Snapshot::of_only_repo(common::BASE)
}

fn init(args: Value) -> Init {
    Init { goal: "the goal".into(), args: args.as_object().unwrap().clone(), base: base(), head: base(), review_first: false }
}

fn engine() -> FakeEngine {
    FakeEngine::new(&base(), &base())
}

/// Runs `work` for every item, on as many threads as there are processors.
fn in_parallel<T: Sync>(items: &[T], work: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(items.len());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, Ordering::SeqCst)) {
                    work(item);
                }
            });
        }
    });
}

/// A lane file in a folder of its own.
struct Script {
    dir: TempDir,
    file: PathBuf,
}

impl Script {
    fn new(text: &str) -> Script {
        Script::named("lane.py", text)
    }

    fn named(name: &str, text: &str) -> Script {
        let dir = TempDir::new("lane-script");
        let file = dir.path().join(name);
        std::fs::write(&file, text).unwrap();
        Script { dir, file }
    }

    fn prints(&self) -> PathBuf {
        self.dir.path().join("prints.log")
    }

    /// One run with the prints in a file; on fresh records.
    fn run(&self) -> RunEnd {
        let options = Options { prints: Prints::File(self.prints()), ..options() };
        scripthost::run(&self.file, &init(json!({})), &mut MemRecords::default(), &mut engine(), &options)
    }
}

fn stopped(end: RunEnd) -> Stop {
    match end {
        RunEnd::Stopped(s) => s,
        other => panic!("not stopped: {other:?}"),
    }
}

fn ended(kind: EndKind, review: Option<&str>, summary: &str) -> RunEnd {
    RunEnd::Ended { kind, review: review.map(str::to_string), summary: summary.into() }
}

// ---- the example lanes ----

struct Scenario {
    name: &'static str,
    lane: &'static str,
    args: Value,
    canned: Vec<(&'static str, Canned)>,
    end: EndKind,
    review: Option<&'static str>,
}

fn rejects() -> Canned {
    Canned::Fields(json!({"ok": false}))
}

fn scenarios() -> Vec<Scenario> {
    let package = || json!({"package": "serde"});
    let parts = |ids: &[&str]| {
        let parts: Vec<Value> = ids.iter().map(|i| json!({"id": i, "paths": [format!("src/{i}.rs")]})).collect();
        ("list-parts", Canned::Fields(json!({"output": Value::from(parts).to_string()})))
    };
    let s = |name, lane, args, canned, end, review| Scenario { name, lane, args, canned, end, review };
    vec![
        s("feature ok", "feature.py", json!({}), vec![], EndKind::Pass, Some("ok")),
        s("feature repaired", "feature.py", json!({}), vec![("verify", rejects()), ("review", rejects())], EndKind::Pass, Some("ok")),
        s("feature rejected", "feature.py", json!({}), vec![("review", rejects()), ("review#2", rejects()), ("review#3", rejects())], EndKind::Fail, None),
        s("feature without an agent", "feature.py", json!({}), vec![("implement", Canned::Failed("cannot".into()))], EndKind::Fail, None),
        s("direct ok", "direct.py", json!({}), vec![], EndKind::Pass, Some("none")),
        s("direct repaired", "direct.py", json!({}), vec![("verify", rejects())], EndKind::Pass, Some("none")),
        s("upgrade ok", "upgrade.py", package(), vec![], EndKind::Pass, Some("ok")),
        s("upgrade repaired", "upgrade.py", package(), vec![("verify", rejects()), ("review", rejects())], EndKind::Pass, Some("ok")),
        s("upgrade up to date", "upgrade.py", package(), vec![("update", Canned::Fields(json!({"files": []})))], EndKind::Done, None),
        s("migrate ok", "migrate.py", json!({}), vec![parts(&["billing", "orders"])], EndKind::Pass, Some("ok")),
        s(
            "migrate with dropped parts",
            "migrate.py",
            json!({}),
            vec![
                parts(&["billing", "orders", "users"]),
                ("billing/quick", rejects()),
                ("orders/quick", rejects()),
                ("orders/quick#2", rejects()),
                ("users/implement", Canned::Failed("no idea".into())),
                ("whole/review", rejects()),
            ],
            EndKind::Pass,
            Some("ok"),
        ),
        s(
            "migrate with nothing left",
            "migrate.py",
            json!({}),
            vec![parts(&["billing"]), ("billing/implement", Canned::Failed("no idea".into()))],
            EndKind::Done,
            None,
        ),
    ]
}

impl Scenario {
    fn engine(&self) -> FakeEngine {
        let mut e = engine();
        for (call, canned) in &self.canned {
            e.can(call, canned.clone());
        }
        e
    }

    fn run(&self, records: &mut MemRecords, engine: &mut FakeEngine, options: &Options<'_>) -> RunEnd {
        scripthost::run(&fixture("lanes").join(self.lane), &init(self.args.clone()), records, engine, options)
    }
}

#[test]
fn example_lanes_end_the_same_when_stopped_anywhere_and_resumed() {
    // The uninterrupted run of each scenario gives its points: four per performed call.
    let mut work = Vec::new();
    for s in scenarios() {
        let (mut records, mut engine) = (MemRecords::default(), s.engine());
        let points = Cell::new(0);
        let count = |_: Point, _: &str| {
            points.set(points.get() + 1);
            false
        };
        let end = s.run(&mut records, &mut engine, &Options { stop: Some(&count), ..options() });
        match &end {
            RunEnd::Ended { kind, review, .. } => assert_eq!((*kind, review.as_deref()), (s.end, s.review), "{}", s.name),
            RunEnd::Stopped(stop) => panic!("{}: {stop:?}", s.name),
        }
        // A `Failed` that nobody catches ends the build without an ending call.
        assert!(engine.effects.values().all(|n| *n == 1), "{}", s.name);
        assert_eq!(points.get(), records.calls.len() * 4, "{}", s.name);
        work.push((s, records, end, points.get()));
    }
    let jobs: Vec<(usize, usize)> = work.iter().enumerate().flat_map(|(i, w)| (0..w.3).map(move |at| (i, at))).collect();
    in_parallel(&jobs, |&(i, at)| {
        let (s, whole, end, _) = &work[i];
        let (mut records, mut engine) = (MemRecords::default(), s.engine());
        let seen = Cell::new(0);
        let hit = RefCell::new(None);
        let stop = |point: Point, call: &str| {
            seen.set(seen.get() + 1);
            if seen.get() == at + 1 {
                hit.replace(Some((point, call.to_string())));
            }
            seen.get() == at + 1
        };
        let first = stopped(s.run(&mut records, &mut engine, &Options { stop: Some(&stop), ..options() }));
        let (point, call) = hit.take().unwrap();
        let here = format!("{} stopped at {point:?} of {call}", s.name);
        assert_eq!((first.reason, first.call.as_deref()), (StopReason::Interrupted, Some(call.as_str())), "{here}");
        let open = records.calls.last().filter(|c| c.state == CallState::Open).map(|c| c.call.clone());
        assert_eq!(open.is_some(), matches!(point, Point::Opened | Point::Performed), "{here}");

        // A resumed build is a new process: its engine knows only the records.
        let before = std::mem::replace(&mut engine, s.engine()).effects;
        assert_eq!(s.run(&mut records, &mut engine, &options()), *end, "{here}");
        assert_eq!(records, *whole, "{here}");
        for c in &whole.calls {
            let n = [&before, &engine.effects].iter().filter_map(|e| e.get(&c.call)).sum::<u32>();
            let again = point == Point::Performed && c.call == call;
            assert_eq!(n, if again { 2 } else { 1 }, "{here}: effects of {}", c.call);
        }

        // An ended build answers everything from its records.
        let effects = engine.effects.clone();
        if at % 8 == 0 {
            assert_eq!(s.run(&mut records, &mut engine, &options()), *end, "{here}");
            assert_eq!(engine.effects, effects, "{here}");
        }
    });
}

#[test]
fn calls_carry_ids_arguments_and_lines() {
    let s = &scenarios()[10];
    let mut records = MemRecords::default();
    s.run(&mut records, &mut s.engine(), &options());
    let ids: Vec<&str> = records.calls.iter().map(|c| c.call.as_str()).collect();
    assert_eq!(
        ids,
        [
            "list-parts",
            "billing/implement",
            "billing/quick",
            "billing/implement#2",
            "billing/quick#2",
            "orders/implement",
            "orders/quick",
            "orders/implement#2",
            "orders/quick#2",
            "orders/reset",
            "users/implement",
            "users/reset",
            "whole/verify",
            "whole/review",
            "whole/implement",
            "whole/verify#2",
            "whole/review#2",
            "finish"
        ]
    );
    let by_id = |id: &str| records.calls.iter().find(|c| c.call == id).unwrap();
    assert_eq!(by_id("billing/quick").line.as_deref(), Some("migrate.py:32"));
    // The call is in the helper's `accepted`; the line is the lane's.
    assert_eq!(by_id("whole/review").line.as_deref(), Some("migrate.py:25"));
    let recipe = lanefactory::sha256::hex(&std::fs::read(fixture("lanes/recipe.md")).unwrap());
    assert_eq!(
        Value::Object(by_id("whole/implement").args.clone()),
        json!({"inputs": [{"file": "recipe.md", "sha256": recipe}, {"result": "list-parts"}], "repair": {"result": "whole/review"}})
    );
    assert_eq!(by_id("whole/verify").args.len(), 0, "arguments at their default are not sent");
    assert_eq!(by_id("orders/reset").args["to"], json!(by_id("billing/quick#2").outcome().unwrap().head));
    assert_eq!(by_id("finish").args["report"]["done"], json!(["billing"]));
}

/// `feature` and `accepted` in both orders: which calls are made, that only rejected reviews count
/// as rounds, and that changes stay bounded when the tests keep failing.
#[test]
fn the_order_of_review_and_tests_is_the_builds() {
    let own = |call: &str| Script::new(&format!("from lanefactory import accepted\ndef main(lane):\n    r = {call}\n    lane.finish(report=r.call)\n"));
    let run = |file: &Path, review_first: bool, canned: &[&str]| {
        let (mut records, mut engine) = (MemRecords::default(), engine());
        canned.iter().for_each(|c| engine.can(c, rejects()));
        let end = scripthost::run(file, &Init { review_first, ..init(json!({})) }, &mut records, &mut engine, &options());
        let RunEnd::Ended { kind, summary, .. } = end else { panic!("{end:?}") };
        let calls: Vec<String> = records.calls.iter().map(|c| c.call.clone()).filter(|c| !["design", "finish", "fail"].contains(&c.as_str())).collect();
        (calls.join(" "), kind, summary)
    };
    let feature = fixture("lanes/feature.py");
    let ok = |calls: &str| (calls.to_string(), EndKind::Pass, String::new());
    let (helper, present) = (own("accepted(lane)"), own("(lane.change('first'), accepted(lane, change_first=False))[1]"));
    for file in [&feature, &helper.file] {
        assert_eq!(run(file, false, &[]), ok("implement verify review"));
        assert_eq!(run(file, true, &[]), ok("implement review verify"));
        assert_eq!(run(file, false, &["verify", "review"]), ok("implement verify implement#2 verify#2 review implement#3 verify#3 review#2"));
        assert_eq!(run(file, true, &["review", "verify"]), ok("implement review implement#2 review#2 verify implement#3 review#3 verify#2"));
        // Two rejected reviews and two failed test runs are not three rounds.
        let mixed = ["review", "verify", "review#3", "verify#2"];
        assert_eq!(run(file, true, &mixed).1, EndKind::Pass);
    }
    let (calls, kind, why) = run(&feature, true, &["review", "review#2", "review#3"]);
    assert_eq!((calls.as_str(), kind), ("implement review implement#2 review#2 implement#3 review#3", EndKind::Fail));
    assert_eq!(why, "three reviews rejected the change");
    let failing = ["verify", "verify#2", "verify#3", "verify#4", "verify#5"];
    let (calls, kind, why) = run(&feature, true, &failing);
    assert_eq!((calls.matches("implement").count(), calls.matches("review").count(), kind), (5, 5, EndKind::Fail));
    assert_eq!(why, "five attempts without an accepted change");
    let (_, kind, why) = run(&own("accepted(lane, tries=2)").file, true, &failing);
    assert_eq!((kind, why.as_str()), (EndKind::Fail, "not accepted after 0 rejected reviews; newest result: verify#2"));
    let (_, kind, why) = run(&own("accepted(lane, rounds=1)").file, true, &["review"]);
    assert_eq!((kind, why.as_str()), (EndKind::Fail, "not accepted after 1 rejected reviews; newest result: review"));
    assert_eq!(run(&present.file, true, &["verify"]), ok("first review verify implement review#2 verify#2"));
    assert_eq!(run(&present.file, false, &["verify"]), ok("first verify implement verify#2 review"));
}

// ---- edited scripts and changed files ----

const THREE: &str = "\
def main(lane):
    lane.run('one', ['a'])
    found = lane.run('two', ['b'], timeout_s=5)
    lane.change(prompt='Do it', inputs=[found])
    lane.check()
    lane.finish(review=False)
";

/// The records of THREE stopped before `verify`, and the engine that made them.
fn three_calls() -> (MemRecords, FakeEngine) {
    let (mut records, mut engine) = (MemRecords::default(), engine());
    engine.can("two", Canned::Fields(json!({"output": "found\n"})));
    let stop = |_: Point, call: &str| call == "verify";
    let end = scripthost::run(&Script::new(THREE).file, &init(json!({})), &mut records, &mut engine, &Options { stop: Some(&stop), ..options() });
    assert_eq!(stopped(end).reason, StopReason::Interrupted);
    assert_eq!(records.calls.len(), 3);
    (records, engine)
}

/// Resumes the records of [`three_calls`] with an edited script.
fn resume(text: &str, records: &mut MemRecords, engine: &mut FakeEngine, keep_changed: bool) -> RunEnd {
    let options = Options { keep_changed, ..options() };
    scripthost::run(&Script::new(text).file, &init(json!({})), records, engine, &options)
}

#[test]
fn an_edit_before_finished_work_stops_and_names_the_call() {
    let without_two = "\
def main(lane):
    lane.run('one', ['a'])
    lane.change(prompt='Do it')
";
    let only_one = "\
def main(lane):
    lane.run('one', ['a'])
";
    let cases: [(String, &str, Option<&str>, &str); 5] = [
        (THREE.replace("timeout_s=5", "timeout_s=9"), "two", Some("lane.py:3"), "the finished call two is asked for with other arguments: timeout_s"),
        (without_two.into(), "implement", Some("lane.py:3"), "the script asks for implement (change) where the finished call two (run) is recorded"),
        (
            THREE.replace("    found =", "    lane.check('early')\n    found ="),
            "early",
            Some("lane.py:3"),
            "the script asks for early (check) where the finished call two (run) is recorded",
        ),
        (only_one.into(), "two", None, "the script ended before the finished call two (run)"),
        (
            format!("{only_one}    lane.done('enough')\n"),
            "done",
            Some("lane.py:3"),
            "the script asks for done (done) where the finished call two (run) is recorded",
        ),
    ];
    in_parallel(&cases, |(text, call, line, message)| {
        let (mut records, mut engine) = three_calls();
        let (before, effects) = (records.clone(), engine.effects.clone());
        let stop = stopped(resume(text, &mut records, &mut engine, false));
        assert_eq!(stop.reason, StopReason::ReplayMismatch, "{stop:?}");
        assert_eq!((stop.call.as_deref(), stop.line.as_deref(), stop.message.as_str()), (Some(*call), *line, *message));
        assert_eq!((&records, &engine.effects), (&before, &effects), "nothing new was done");
    });
}

#[test]
fn a_changed_or_missing_result_file_stops() {
    let edits: [fn(&mut MemRecords); 2] = [
        |r| {
            r.files.insert("two/output.txt".into(), b"other\n".to_vec());
        },
        |r| {
            r.files.remove("two/output.txt");
        },
    ];
    in_parallel(&edits, |edit| {
        let (mut records, mut engine) = three_calls();
        edit(&mut records);
        let stop = stopped(resume(THREE, &mut records, &mut engine, false));
        assert_eq!((stop.reason, stop.call.as_deref()), (StopReason::ReplayMismatch, Some("two")));
        assert_eq!(stop.message, "the result file two/output.txt of the finished call two is missing or changed");
        assert_eq!(engine.effects.len(), 3);
    });
}

#[test]
fn keep_changed_answers_the_edited_call_from_its_record() {
    let (mut records, mut engine) = three_calls();
    let edited = THREE.replace("timeout_s=5", "timeout_s=9");
    assert_eq!(resume(&edited, &mut records, &mut engine, true), ended(EndKind::Pass, Some("none"), ""));
    let kept: Vec<&str> = records.calls.iter().filter(|c| c.kept).map(|c| c.call.as_str()).collect();
    assert_eq!(kept, ["two"]);
    assert_eq!(engine.effects["two"], 1);
}

#[test]
fn rewind_goes_on_from_the_named_call() {
    let (mut records, mut engine) = three_calls();
    let r = replay::rewind(records.calls(), "two", &base()).unwrap();
    assert_eq!((r.keep, &r.head, r.dropped), (1, &base(), vec!["two".to_string(), "implement".to_string()]));
    records.truncate(r.keep).unwrap();
    let edited = THREE.replace("timeout_s=5", "timeout_s=9");
    assert_eq!(resume(&edited, &mut records, &mut engine, false), ended(EndKind::Pass, Some("none"), ""));
    assert_eq!((engine.effects["one"], engine.effects["two"], engine.effects["implement"]), (1, 2, 2));
    assert!(replay::rewind(records.calls(), "two", &base()).is_err(), "not after a pass");
}

#[test]
fn a_review_that_was_rewound_away_is_no_evidence() {
    let reviewed = THREE.replace("lane.finish(review=False)", "lane.review()\n    lane.finish()");
    let (mut records, mut engine) = three_calls();
    let stop = |_: Point, call: &str| call == "finish";
    let options = Options { stop: Some(&stop), ..options() };
    stopped(scripthost::run(&Script::new(&reviewed).file, &init(json!({})), &mut records, &mut engine, &options));
    assert_eq!(records.calls.last().unwrap().call, "review");

    // The same engine goes on, without the review it once made.
    let r = replay::rewind(records.calls(), "review", &base()).unwrap();
    records.truncate(r.keep).unwrap();
    let stop = stopped(resume(&THREE.replace("review=False", ""), &mut records, &mut engine, false));
    assert_eq!((stop.reason, stop.call.as_deref()), (StopReason::Refused, Some("finish")));
    assert!(stop.message.contains("needs a review"), "{}", stop.message);
    assert_eq!(resume(&reviewed, &mut records, &mut engine, false), ended(EndKind::Pass, Some("ok"), ""));
}

#[test]
fn an_open_call_runs_with_the_arguments_given_now_or_is_dropped() {
    let open = THREE.replace("lane.check()", "lane.review('verify')");
    let edits = [("lane.review('verify', prompt='Look')", "verify"), ("lane.review('other')", "other")];
    in_parallel(&edits, |(new, call)| {
        let (mut records, mut engine) = three_calls();
        let stop = |point: Point, _: &str| point == Point::Performed;
        let options = Options { stop: Some(&stop), ..options() };
        stopped(scripthost::run(&Script::new(&open).file, &init(json!({})), &mut records, &mut engine, &options));
        assert_eq!(records.calls[3].state, CallState::Open);

        assert_eq!(resume(&THREE.replace("lane.check()", new), &mut records, &mut engine, false), ended(EndKind::Pass, Some("none"), ""));
        let ids: Vec<&str> = records.calls.iter().map(|c| c.call.as_str()).collect();
        assert_eq!(ids, ["one", "two", "implement", call, "finish"]);
        assert_eq!(records.calls[3].args.contains_key("prompt"), *call == "verify");
    });
}

#[test]
fn a_refused_finish_goes_on_with_a_corrected_script() {
    let (mut records, mut engine) = three_calls();
    let stop = stopped(resume(&THREE.replace("review=False", ""), &mut records, &mut engine, false));
    assert_eq!((stop.reason, stop.call.as_deref(), stop.line.as_deref()), (StopReason::Refused, Some("finish"), Some("lane.py:6")));
    assert!(stop.message.contains("lane.review()"), "{}", stop.message);
    let fixed = THREE.replace("lane.finish(review=False)", "lane.review()\n    lane.finish()");
    assert_eq!(resume(&fixed, &mut records, &mut engine, false), ended(EndKind::Pass, Some("ok"), ""));
}

// ---- scripts that break ----

/// The process that wrote its id as the first print is gone.
fn assert_gone(prints: &Path) {
    let text = std::fs::read_to_string(prints).unwrap();
    let pid: i32 = text.lines().next().and_then(|l| l.parse().ok()).unwrap_or_else(|| panic!("no process id: {text}"));
    // SAFETY: signal 0 only asks whether the process exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "process {pid} is still there");
}

#[test]
fn broken_scripts_stop_with_their_place_and_leave_no_process() {
    // The body of main after its first line, which prints the process id (line 3).
    let cases: [(&str, Option<&str>, &str); 13] = [
        ("lane.check()\n    {}['x']", Some("lane.py:5"), "KeyError: 'x'"),
        ("return", None, "main returned without lane.finish(), lane.done() or lane.fail()"),
        ("sys.exit(3)", Some("lane.py:4"), "SystemExit: 3"),
        ("os._exit(3)", None, "the script ended early, before its first call (exit status: 3)"),
        ("lane.check()\n    os._exit(0)", None, "the script ended early, after verify (lane.py:4) (exit status: 0)"),
        ("lane.finish(report={'a', 'b'})", Some("lane.py:4"), "LaneError: report holds a set; use texts, numbers, lists and dicts"),
        ("lane.change(inputs={'a', 'b'})", Some("lane.py:4"), "LaneError: inputs must be a list, not set"),
        ("import subprocess\n    subprocess.run(['true'])", Some("lane.py:5"), "LaneError: a lane must not start a process; use lane.run()"),
        ("os.system('true')", Some("lane.py:4"), "LaneError: a lane must not start a process; use lane.run()"),
        (
            "import socket\n    socket.socket().connect(('127.0.0.1', 9))",
            Some("lane.py:5"),
            "LaneError: a lane must not open a network connection; use lane.run()",
        ),
        ("lane.author('plan', schema={'type': 'object', 'maxItems': 3})", Some("lane.py:4"), "LaneError: unknown schema key 'maxItems'"),
        ("lane.change(prompt='x' * 8001)", Some("lane.py:4"), "LaneError: prompt has 8001 characters"),
        ("os.write(lane._exchange.__self__.requests, b'[1]\\n')\n    lane.check()", None, "the script sent a line that is not a JSON object"),
    ];
    in_parallel(&cases, |(body, line, message)| {
        let s = Script::new(&format!("import os, sys\ndef main(lane):\n    print(os.getpid())\n    {body}\n"));
        let stop = stopped(s.run());
        assert_eq!(stop.reason, StopReason::ScriptError, "{body}: {stop:?}");
        assert_eq!(stop.line.as_deref(), *line, "{body}: {stop:?}");
        assert!(stop.message.starts_with(message), "{body}: {stop:?}");
        assert_gone(&s.prints());
    });
}

#[test]
fn a_file_opened_for_writing_is_a_script_mistake() {
    let s = Script::new("def main(lane):\n    p = __file__ + '.out'\n    open(p, 'w')\n");
    let stop = stopped(s.run());
    assert_eq!(stop.line.as_deref(), Some("lane.py:3"));
    assert!(stop.message.starts_with("LaneError: a lane must not write files"), "{}", stop.message);
    assert!(!s.dir.path().join("lane.py.out").exists());
}

#[test]
fn a_script_that_does_not_load_is_reported_at_its_line() {
    let cases = [
        ("def main(lane):\n    x = = 1\n", "lane.py:2", "SyntaxError: "),
        ("import json\nimport no_such_module\n", "lane.py:2", "ModuleNotFoundError: "),
        ("import beside\n", "beside.py:1", "SyntaxError: "),
    ];
    in_parallel(&cases, |(text, line, message)| {
        let s = Script::new(text);
        std::fs::write(s.dir.path().join("beside.py"), "def broken(\n").unwrap();
        let stop = stopped(s.run());
        assert_eq!((stop.reason, stop.line.as_deref()), (StopReason::ScriptError, Some(*line)));
        assert!(stop.message.starts_with(message), "{}", stop.message);
    });
}

#[test]
fn a_script_that_hangs_is_killed() {
    // A handler for the end signals makes sure that only the kill ends it.
    let s = Script::new(
        "import os, signal, time\ndef main(lane):\n    print(os.getpid())\n    signal.signal(signal.SIGTERM, signal.SIG_IGN)\n    \
         lane.check()\n    while True:\n        time.sleep(1)\n",
    );
    let options = Options { timeout: Duration::from_secs(3), prints: Prints::File(s.prints()), ..options() };
    let stop = stopped(scripthost::run(&s.file, &init(json!({})), &mut MemRecords::default(), &mut engine(), &options));
    assert_eq!(stop.reason, StopReason::ScriptError);
    assert_eq!(stop.message, "the script made no request for 3 s, after verify (lane.py:5)");
    assert_gone(&s.prints());
}

#[test]
fn too_many_calls_and_too_long_lines_are_refused() {
    let many = Script::new("def main(lane):\n    while True:\n        lane.check()\n");
    let stop = stopped(many.run());
    assert_eq!((stop.reason, stop.call.as_deref()), (StopReason::Limit, Some("verify#501")));
    let long = Script::new("def main(lane):\n    lane.fail('x' * (4 * 1024 * 1024))\n");
    let stop = stopped(long.run());
    assert_eq!((stop.reason, stop.message.as_str()), (StopReason::ScriptError, "the script sent a line of more than 4 MiB before its first call"));
}

#[test]
fn a_panic_in_the_engine_leaves_no_process() {
    struct Panics;
    impl Engine for Panics {
        fn perform(&mut self, _: &Request, _: &Snapshot, _: &[CallRecord]) -> Performed {
            panic!("on purpose")
        }
    }
    let s = Script::new("import os\ndef main(lane):\n    print(os.getpid())\n    lane.check()\n");
    let options = Options { prints: Prints::File(s.prints()), ..options() };
    let run = || scripthost::run(&s.file, &init(json!({})), &mut MemRecords::default(), &mut Panics, &options);
    assert!(catch_unwind(AssertUnwindSafe(run)).is_err());
    assert_gone(&s.prints());
}

#[test]
fn a_stop_by_the_engine_cannot_be_caught_as_an_error() {
    let s = Script::new("def main(lane):\n    try:\n        lane.check()\n    except Exception:\n        lane.done('hidden')\n");
    let (mut records, mut engine) = (MemRecords::default(), engine());
    engine.can("verify", Canned::Stop(StopReason::Environment, "cargo is missing".into()));
    let stop = stopped(scripthost::run(&s.file, &init(json!({})), &mut records, &mut engine, &options()));
    assert_eq!((stop.reason, stop.message.as_str(), stop.call.as_deref()), (StopReason::Environment, "cargo is missing", Some("verify")));
    assert_eq!(records.calls[0].state, CallState::Open, "a plain resume tries the call again");
}

// ---- prints, values and names of files ----

#[test]
fn prints_stay_out_of_the_protocol() {
    let s = Script::new(
        "import os, sys\ndef main(lane):\n    print('{\"call\": 1}')\n    os.write(1, b'raw\\n')\n    lane.check()\n    \
         print('end', repr(sys.stdin.read()))\n    lane.done('fine')\n",
    );
    assert_eq!(s.run(), ended(EndKind::Done, None, "fine"));
    assert_eq!(std::fs::read_to_string(s.prints()).unwrap(), "{\"call\": 1}\nraw\nend ''\n");
}

#[test]
fn a_lane_sees_its_values_and_results() {
    let s = Script::new(
        "\
from lanefactory import Failed
def main(lane):
    assert (lane.goal, lane.args) == ('the goal', {'k': 'v'})
    assert lane.head == lane.base and str(lane.base) == lane.base['main']
    done = lane.change()
    assert str(lane.head) == done.commit != str(lane.base) and done.files == ['changed.txt']
    assert (done.call, done.verdict, done.summary) == ('implement', 'ok', '')
    try:
        lane.change()
    except Failed as why:
        assert str(why) == 'no idea' and str(lane.head) == done.commit
    assert lane.author('plan').data == {'steps': [1, 2]}
    with lane.scope('part'):
        assert lane.run('look', ['ls']).call == 'part/look'
    assert lane.design(prompt='p', inputs=['a text', done]).note
    lane.reset(lane.base)
    lane.done('all seen')
",
    );
    let (mut records, mut engine) = (MemRecords::default(), engine());
    engine.can("implement#2", Canned::Failed("no idea".into()));
    engine.can("plan", Canned::Fields(json!({"data": {"steps": [1, 2]}})));
    // The second run gets the same values from the records.
    for _ in 0..2 {
        let end = scripthost::run(&s.file, &init(json!({"k": "v"})), &mut records, &mut engine, &options());
        assert_eq!(end, ended(EndKind::Done, None, "all seen"));
    }
    assert!(engine.effects.values().all(|n| *n == 1));
    // Each input form has its own tag, so none can pass for another.
    let design = records.calls.iter().find(|c| c.call == "design").unwrap();
    assert_eq!(Value::Object(design.args.clone()), json!({"prompt": "p", "inputs": [{"text": "a text"}, {"result": "implement"}]}));
}

#[test]
fn numbers_are_the_same_in_a_replay() {
    let s = Script::new("def main(lane):\n    lane.change(prompt=repr(lane.author('plan').data))\n    lane.fail('no')\n");
    let (mut records, mut engine) = (MemRecords::default(), engine());
    let numbers = [0.9385958677423489, 0.1, 1.0 / 3.0, 2.0f64.sqrt(), 1e-300 / 7.0];
    engine.can("plan", Canned::Fields(json!({"data": numbers})));
    for _ in 0..2 {
        let end = scripthost::run(&s.file, &init(json!({})), &mut records, &mut engine, &options());
        assert_eq!(end, ended(EndKind::Fail, None, "no"));
    }
}

#[test]
fn the_lanes_folder_shadows_no_standard_module() {
    let text = "import json, helper_beside\ndef main(lane):\n    lane.done(json.dumps([helper_beside.X]))\n";
    in_parallel(&["json.py", "lane.py"], |name| {
        let s = Script::named(name, text);
        std::fs::write(s.dir.path().join("helper_beside.py"), "X = 1\n").unwrap();
        for module in ["json.py", "bisect.py", "traceback.py"] {
            if module != *name {
                std::fs::write(s.dir.path().join(module), "raise RuntimeError('shadowed')\n").unwrap();
            }
        }
        assert_eq!(s.run(), ended(EndKind::Done, None, "[1]"), "{name}");
        assert!(!s.dir.path().join("__pycache__").exists());
    });
}

#[test]
fn an_input_file_must_lie_beside_the_script() {
    let s = Script::new("from pathlib import Path\ndef main(lane):\n    lane.change(inputs=[Path('../other.md')])\n");
    let stop = stopped(s.run());
    assert_eq!(stop.message, "LaneError: the input file ../other.md is not in the script's folder");
}
