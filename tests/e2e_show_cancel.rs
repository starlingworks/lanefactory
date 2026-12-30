//! `show-build` and `cancel-build` end to end (contract section 9, test 5 and the
//! show and cancel rows of test 11): the built binary in a temporary repository and state
//! root, with logs placed there from the golden fixtures or written by the harness.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::*;
use lanefactory::event::{Artifact, ChangeDetail, ResultBy, ResultDetail, ResultFile, SessionStarted, Snapshot, StepResult, Verdict};
use lanefactory::reducer;
use lanefactory::work::BlockType;
use serde_json::Value;

/// A repository with one commit and a state root, side by side in one temp folder.
struct World {
    tmp: TempDir,
}

impl World {
    fn new(tag: &str) -> Self {
        let tmp = TempDir::new(tag);
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README", "base\n");
        std::fs::create_dir_all(tmp.path().join("state")).unwrap();
        World { tmp }
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().join("state").canonicalize().unwrap()
    }

    fn repo_id(&self) -> String {
        self.repo().join(".git").canonicalize().unwrap().to_string_lossy().into_owned()
    }

    /// `lanefactory <args>` in `cwd` with the state root as `LANEFACTORY_HOME`.
    fn run_in(&self, cwd: &Path, args: &[&str]) -> Output {
        lf(cwd, args).env("LANEFACTORY_HOME", self.root()).output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_in(&self.repo(), args)
    }

    /// Places the first `lines` lines of a golden log as build `ID`, its repository and
    /// state root replaced by this world's, with the copy of its lane.
    fn place_golden(&self, name: &str, lines: usize) -> PathBuf {
        let text = std::fs::read_to_string(fixture(&format!("golden/{name}.jsonl"))).unwrap();
        let root = self.root().to_string_lossy().into_owned();
        let mut out = String::new();
        for l in text.lines().take(lines) {
            out.push_str(&l.replace("\"/repo/.git\"", &Value::String(self.repo_id()).to_string()).replace(FAKE_ROOT, &root));
            out.push('\n');
        }
        let dir = self.root().join("builds").join(ID);
        std::fs::create_dir_all(&dir).unwrap();
        write_script(&dir);
        std::fs::write(dir.join("events.jsonl"), out).unwrap();
        dir
    }
}

/// The binary with a clean git environment and no inherited state-root variables.
fn lf(cwd: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lanefactory"));
    c.current_dir(cwd)
        .args(args)
        .env_remove("LANEFACTORY_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CEILING_DIRECTORIES", std::env::temp_dir());
    c
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8(o.stderr.clone()).unwrap()
}

/// The one JSON object on stdout.
fn json(o: &Output) -> Value {
    let s = stdout(o);
    assert_eq!(s.lines().count(), 1, "one line on stdout: {s:?}");
    serde_json::from_str(&s).unwrap()
}

/// Asserts a refusal in both forms: `error: <msg>` on stderr, and the object with `--json`.
fn assert_refused(w: &World, cwd: &Path, args: &[&str], exit: i32, msg: &str) {
    let o = w.run_in(cwd, args);
    assert_eq!(o.status.code(), Some(exit), "{args:?}: {}", stderr(&o));
    assert!(o.stdout.is_empty(), "{args:?}: nothing on stdout");
    let e = stderr(&o);
    assert!(e.starts_with("error: ") && e.contains(msg), "{args:?}: {e}");
    let mut with_json = args.to_vec();
    with_json.push("--json");
    let o = w.run_in(cwd, &with_json);
    assert_eq!(o.status.code(), Some(exit));
    let v = json(&o);
    assert_eq!(v["schema"], 1);
    assert_eq!(v["exit"], exit);
    assert!(v["error"].as_str().unwrap().contains(msg), "{v}");
    assert_eq!(v.as_object().unwrap().len(), 3, "no build object: {v}");
}

fn without_ts(line: &str) -> Value {
    let mut v: Value = serde_json::from_str(line).unwrap();
    v.as_object_mut().unwrap().remove("ts");
    v
}

#[test]
fn test_5_crash_after_record_show_then_cancel() {
    let w = World::new("e2e-crash");
    let dir = w.place_golden("crash-after-record", 12);

    let o = w.run(&["show-build", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v = json(&o);
    assert_eq!(v["build"], ID);
    assert_eq!(v["state"], "stopped");
    assert_eq!(v["outcome"], Value::Null);
    assert_eq!(v["verify"], "full");
    assert_eq!(v["step"], "record");
    assert_eq!(v["next"], serde_json::json!([format!("lanefactory resume-build {ID}")]));
    assert_eq!(v["paths"]["handoff"], dir.join("handoff.md").to_string_lossy().as_ref());
    assert_eq!(v["cache"]["sessions"][0]["requests"], 0, "the golden log has no usage events");
    assert_eq!(v["cache"]["sessions"][0]["ended"], "2026-12-19T09:00:06.000Z");
    assert!(!dir.join("steps").exists(), "model and effort come from the log, not from argv.json");
    assert_eq!((v["cache"]["sessions"][0]["model"].as_str(), v["cache"]["sessions"][0]["effort"].as_str()), (Some("opus"), Some("medium")));
    let o = w.run(&["show-build", ID]);
    assert_eq!(
        stdout(&o),
        format!(
            "lanefactory: 0.0.0-test\n\
             lane lane.py (script API 1), sessions 1 of 12\n\
             call: setup setup a1 ok; 1.0 s\n\
             call: implement change a1 ok; 2.0 s; lane.py:3\n\
             call: verify check a1 ok; 2.0 s; lane.py:4\n\
             call: record record a1 ok; 1.0 s; lane.py:6\n\
             cache: implement a1 session none (opus medium): no usage recorded; gap none\n\
             cache: build: 1 sessions, input 0 read 0 write 0 output 0; input-side 0 tokens, none read from cache\n\
             state: stopped outcome: none verify: full merge: none review: none holds: none\n\
             branch: lanefactory/{ID} @ 222222222222\n\
             handoff: {}\n\
             next: lanefactory resume-build {ID}\n",
            dir.join("handoff.md").display()
        )
    );
    let before = std::fs::read(dir.join("events.jsonl")).unwrap();
    assert!(!dir.join("driver.lock").exists(), "show-build creates nothing");

    // cancel-build (the one open build of the repository): the ending's outcome, then cancelled.
    let o = w.run(&["cancel-build", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v = json(&o);
    assert_eq!((v["state"].as_str(), v["outcome"].as_str()), (Some("closed"), Some("cancelled")));
    assert_eq!(v["next"], serde_json::json!([]));
    let after = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(after.as_bytes().starts_with(&before));
    let golden = std::fs::read_to_string(fixture("golden/crash-after-record.jsonl")).unwrap();
    let got: Vec<_> = after.lines().skip(12).map(without_ts).collect();
    let want: Vec<_> = golden.lines().skip(12).map(without_ts).collect();
    assert_eq!(got, want);

    // A second cancel writes nothing and still exits 0.
    let o = w.run(&["cancel-build", ID]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        stdout(&o),
        format!(
            "state: closed outcome: cancelled verify: full merge: none review: none holds: none\n\
             branch: lanefactory/{ID} @ 222222222222\n\
             handoff: {}\n",
            dir.join("handoff.md").display()
        )
    );
    assert_eq!(std::fs::read_to_string(dir.join("events.jsonl")).unwrap(), after);
    // No build of the repository is open any more.
    assert_refused(&w, &w.repo(), &["cancel-build"], 2, "no open build");
}

#[test]
fn show_refusals_and_newest_selection() {
    let w = World::new("e2e-show");
    assert_refused(&w, &w.repo(), &["show-build"], 2, "no build for this repository");
    let elsewhere = w.tmp.path().join("plain");
    std::fs::create_dir_all(&elsewhere).unwrap();
    assert_refused(&w, &elsewhere, &["show-build"], 2, "not inside a git repository");
    assert_refused(&w, &w.repo(), &["show-build", "nope-20261219"], 2, "no such build nope-20261219");
    assert_refused(&w, &w.repo(), &["show-build", "../x"], 2, "no such build");
    assert_refused(&w, &w.repo(), &["show-build", "a", "b"], 2, "at most one BUILD");

    // Newest by build.created ts; a build of another repository is not chosen.
    w.place_golden("success", 3);
    let other = w.root().join("builds").join("zz-other-20261219");
    std::fs::create_dir_all(&other).unwrap();
    write_script(&other);
    let first = std::fs::read_to_string(fixture("golden/success.jsonl")).unwrap();
    let line = first.lines().next().unwrap().replace(ID, "zz-other-20261219").replace("2026-12-19T09:00:00.000Z", "2026-12-20T09:00:00.000Z");
    std::fs::write(other.join("events.jsonl"), format!("{line}\n")).unwrap();
    let o = w.run(&["show-build", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(json(&o)["build"], ID);
    // The other repository's build can still be named.
    assert_eq!(w.run(&["show-build", "zz-other-20261219"]).status.code(), Some(0));
}

#[test]
fn corrupt_and_newer_logs() {
    let w = World::new("e2e-corrupt");
    let dir = w.place_golden("success", 3);
    let ev = dir.join("events.jsonl");
    let good = std::fs::read_to_string(&ev).unwrap();
    std::fs::write(&ev, format!("{good}not json\n")).unwrap();
    assert_refused(&w, &w.repo(), &["show-build", ID], 2, "log corrupt at line 4");
    assert_refused(&w, &w.repo(), &["cancel-build", ID], 1, "log corrupt at line 4");
    let newer = good.lines().nth(2).unwrap().replacen("{\"v\":4,\"seq\":3", "{\"v\":9,\"seq\":4", 1);
    std::fs::write(&ev, format!("{good}{newer}\n")).unwrap();
    assert_refused(&w, &w.repo(), &["show-build", ID], 2, "written by a newer lanefactory");
    // A torn tail is ignored by readers.
    std::fs::write(&ev, format!("{good}{{\"v\":4,")).unwrap();
    assert_eq!(w.run(&["show-build", ID]).status.code(), Some(0));
}

/// `lane_hash` covers the build's copy of its lane. Only going on reads it: a copy
/// with any other byte is refused by `resume-build`, before it writes anything, while
/// `show-build` prints the build from its log alone, with or without the copy.
#[test]
fn a_changed_lane_is_refused_by_resume_and_not_read_by_show() {
    let w = World::new("e2e-changed-lane");
    let dir = w.place_golden("limit-time", 99);
    let log = std::fs::read(dir.join("events.jsonl")).unwrap();
    let show = || {
        let o = w.run(&["show-build", ID, "--json"]);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        json(&o)
    };
    let shown = show();
    assert_eq!((shown["lane"].as_str(), shown["outcome"].as_str()), (Some("skeleton"), Some("limit")));

    let lane = dir.join("script/lane/lane.py");
    std::fs::write(&lane, format!("{LANE}\n")).unwrap();
    assert_refused(&w, &w.repo(), &["resume-build", ID], 1, "the build's copy of its lane (script/) does not match lane_hash");
    assert_eq!(show(), shown);

    std::fs::remove_dir_all(dir.join("script")).unwrap();
    assert_refused(&w, &w.repo(), &["resume-build", ID], 1, "the build's copy of its lane: cannot read ");
    assert_eq!(show(), shown);
    assert_eq!(w.run(&["show-build", ID]).status.code(), Some(0));
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), log, "nothing written");

    // The log alone names the build's lane: with a copy of the hash it has, the resume gets past
    // it, to the goal this folder does not have.
    let was = write_script(&dir);
    std::fs::write(&lane, format!("{LANE}\n")).unwrap();
    let paths = lanefactory::layout::BuildPaths { dir: dir.clone() };
    let is = lanefactory::script::folder_hash(&paths, 1).unwrap();
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains(&was) && is != was);
    std::fs::write(dir.join("events.jsonl"), log.replace(&was, &is)).unwrap();
    assert_refused(&w, &w.repo(), &["resume-build", ID], 2, "goal.md");
    let mut want = shown;
    want["script"]["sha256"] = is.into();
    assert_eq!(show(), want);
}

#[test]
fn cancel_selection_and_a_held_lock() {
    let w = World::new("e2e-cancel");
    assert_refused(&w, &w.repo(), &["cancel-build"], 2, "no open build for this repository");
    assert_refused(&w, &w.repo(), &["cancel-build", "nope"], 2, "no such build nope");
    let dir = w.place_golden("success", 3);
    // A second open build of the same repository.
    let second = w.root().join("builds").join("second-20261219");
    std::fs::create_dir_all(&second).unwrap();
    write_script(&second);
    let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap().replace(ID, "second-20261219");
    std::fs::write(second.join("events.jsonl"), text).unwrap();
    assert_refused(&w, &w.repo(), &["cancel-build"], 2, &format!("several open builds for this repository ({ID}, second-20261219)"));

    // A driver holds the build: refused, naming the pid of its driver.started.
    let lock = std::fs::File::create(dir.join("driver.lock")).unwrap();
    lock.lock().unwrap();
    let o = w.run(&["show-build", ID, "--json"]);
    let v = json(&o);
    assert_eq!((v["state"].as_str(), v["next"].clone()), (Some("running"), serde_json::json!([])));
    let t = std::time::Instant::now();
    assert_refused(&w, &w.repo(), &["cancel-build", ID], 2, "a driver holds the build (pid 4242)");
    assert!(t.elapsed() >= std::time::Duration::from_secs(1), "the busy lock was retried");
    let before = std::fs::read(dir.join("events.jsonl")).unwrap();
    drop(lock);
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), before, "nothing written while refused");

    // Released: the open setup step is closed `cancelled`, then the outcome.
    let o = w.run(&["cancel-build", ID]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let log = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let tail: Vec<Value> = log.lines().skip(3).map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(tail.len(), 2);
    assert_eq!((tail[0]["kind"].as_str(), tail[0]["data"]["reason"].as_str()), (Some("step.interrupted"), Some("cancelled")));
    assert_eq!((tail[1]["data"]["outcome"].as_str(), tail[1]["data"]["by"].as_str()), (Some("cancelled"), Some("cancel-build")));
    // Now only the second build is open, so it is the default.
    let o = w.run(&["cancel-build", "--json"]);
    assert_eq!(json(&o)["build"], "second-20261219");
}

#[test]
fn state_root_resolution() {
    let w = World::new("e2e-root");
    let o = lf(&w.repo(), &["show-build"]).env("LANEFACTORY_HOME", "rel/state").output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("LANEFACTORY_HOME must be an absolute path"));
    let o = lf(&w.repo(), &["show-build", "--json"]).env("LANEFACTORY_HOME", "rel/state").output().unwrap();
    assert_eq!(json(&o)["exit"], 2);

    // XDG_STATE_HOME, then HOME: the root is created there; LANEFACTORY_HOME wins over both.
    let xdg = w.tmp.path().join("xdg");
    let home = w.tmp.path().join("home");
    let o = lf(&w.repo(), &["show-build"]).env("XDG_STATE_HOME", &xdg).env("HOME", &home).output().unwrap();
    assert!(stderr(&o).contains("no build for this repository"));
    assert!(xdg.join("lanefactory").is_dir());
    assert!(!home.join(".local").exists());
    let o = lf(&w.repo(), &["show-build"]).env("XDG_STATE_HOME", "relative").env("HOME", &home).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(home.join(".local/state/lanefactory").is_dir());
    w.place_golden("success", 3);
    let o = lf(&w.repo(), &["show-build"]).env("LANEFACTORY_HOME", w.root()).env("XDG_STATE_HOME", &xdg).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// The runtime may stay alive after its result was accepted; with the driver
/// gone, `cancel-build` stops it because its recorded pid and start time still match.
#[test]
fn cancel_stops_a_session_that_outlived_its_accepted_result() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let w = World::new("e2e-a2");
    let h = Harness::new("e2e-a2-build");
    h.create();
    h.driver_started();
    h.setup_ok();
    let s = h.open_step("implement");
    let child = Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
    let pid = child.id();
    let data = SessionStarted {
        block: s.block.clone(),
        attempt: s.attempt,
        pid,
        pgid: pid,
        started: lanefactory::util::process_start_time(pid).unwrap(),
        prefix_hash: "h".into(),
        definition: "d".into(),
        runtime: lanefactory::runtime::RuntimeId::ClaudeCode,
        model: "opus".into(),
        effort: None,
        reviewer: None,
        agent: None,
    };
    h.append(|f| reducer::session_started(f, data));
    let result = StepResult {
        block: s.block.clone(),
        kind: BlockType::Change,
        attempt: s.attempt,
        verdict: Verdict::Ok,
        by: ResultBy::Mcp,
        reason: None,
        artifacts: vec![Artifact::at_snapshot("commit", &Snapshot::of_only_repo(C1))],
        files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
        detail: ResultDetail::Change(ChangeDetail { summary: "done".into(), question: None, result: format!("{}/result.json", s.dir) }),
    };
    let token = s.token.clone();
    h.append(|f| reducer::close_result(f, Some(&token), result));
    assert!(h.fold().open.is_none(), "the step is closed");

    // Reap the session as init would once its driver is gone.
    let mut child = child;
    let waiter = std::thread::spawn(move || child.wait().unwrap());
    let o = lf(&w.repo(), &["cancel-build", ID, "--json"]).env("LANEFACTORY_HOME", h.tmp.path()).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(json(&o)["outcome"], "cancelled");
    assert!(stderr(&o).contains("stopped the session of implement attempt 1"));
    assert_eq!(waiter.join().unwrap().signal(), Some(libc::SIGTERM));
}

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";

/// `show-build` and the handoff of script builds: the calls in order with their results and
/// lines, and why the build stopped.
#[test]
fn show_build_of_a_script_lists_the_calls_and_says_why_it_stopped() {
    let w = world::World::new("show-script", GATE);
    w.script("default", &world::ok_session());
    w.sessions_of("review", &world::review_session(&[]));
    let mark = w.path("mark");
    w.commit_lane(
        "mine.py",
        &format!(
            "import os\ndef main(lane):\n    with lane.scope('app'):\n        lane.change('fix')\n    lane.check()\n    lane.check()\n    \
             if not os.path.exists({:?}):\n        raise ValueError('no mark')\n    lane.review()\n    lane.finish()\n",
            mark.to_str().unwrap()
        ),
    );
    assert_eq!(w.run(&["start-build", "Add retry", "--lane", "mine", "--json"]).status.code(), Some(1));
    let id = w.only_build();
    let show = |json: bool| world::stdout(&w.run(if json { &["show-build", "--json"] } else { &["show-build"] }));
    let human = show(false);
    // The times are left out.
    let calls = |text: &str| -> Vec<String> {
        let lines = text.lines().filter(|l| l.starts_with("call: "));
        lines.map(|l| l.split("; ").enumerate().filter(|(i, _)| *i != 1).map(|(_, p)| p).collect::<Vec<_>>().join("; ")).collect()
    };
    let mut want = vec![
        "call: setup setup a1 ok",
        "call: app/fix change a1 ok; mine.py:4",
        "call: verify check a1 ok; mine.py:5",
        "call: verify#2 check a1 ok; mine.py:6",
    ];
    assert_eq!(calls(&human), want, "{human}");
    let head = human.lines().position(|l| l == "lane mine.py (script API 1), sessions 1 of 12").unwrap();
    assert!(human.lines().nth(head + 1).unwrap().starts_with("call: setup"), "{human}");
    assert!(human.contains("stopped: script-error at call verify#2 (mine.py:8): ValueError: no mark\n"), "{human}");
    assert!(human.contains(&format!("resume-build {id}")), "{human}");
    let v: Value = serde_json::from_str(&show(true)).unwrap();
    assert_eq!((&v["sessions"], &v["max_sessions"]), (&serde_json::json!(1), &serde_json::json!(12)));
    assert_eq!((&v["ended"], human.contains("ended: ")), (&Value::Null, false));
    assert_eq!(v["stopped"], serde_json::json!({"reason": "script-error", "call": "verify#2", "line": "mine.py:8", "message": "ValueError: no mark"}));
    let last = v["steps"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&last["call"], &last["op"], &last["line"]), (&serde_json::json!("verify#2"), &serde_json::json!("check"), &serde_json::json!("mine.py:6")));

    std::fs::write(&mark, "").unwrap();
    world::finished(&w.run(&["resume-build", &id, "--json"]), 0);
    want.push("call: review review a1 ok; mine.py:9");
    let human = show(false);
    assert_eq!(calls(&human)[..5], want[..], "{human}");
    assert!(!human.contains("stopped: script"), "{human}");
    assert!(human.contains("\nended: pass at call finish finish (mine.py:10)\n"), "{human}");
    let v: Value = serde_json::from_str(&show(true)).unwrap();
    assert_eq!(v["stopped"], Value::Null);
    assert_eq!(v["ended"], serde_json::json!({"outcome": "pass", "call": "finish", "op": "finish", "line": "mine.py:10", "reason": null}));
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Ended by: finish at mine.py:10\n"), "{handoff}");
    let listed = &handoff[handoff.find("\n## Calls\n\n").unwrap()..];
    for call in ["- app/fix change a1 ok; ", "- verify#2 check a1 ok; ", "; mine.py:9\n"] {
        assert!(listed.contains(call), "{call}: {listed}");
    }
}

/// A new build names the lanefactory that runs it as `--version` does, in the log, `show-build` and
/// the handoff.
#[test]
fn a_new_build_names_the_lanefactory_that_ran_it() {
    let w = world::World::new("show-tool", GATE);
    w.script("default", &world::ok_session());
    let version = world::stdout(&w.run(&["--version"]));
    let tool = version.trim_end().strip_prefix("lanefactory ").unwrap();
    let (id, _) = world::finished(&w.run(&["start-build", "Add retry", "--lane", "skeleton", "--json"]), 0);
    let events = w.log(&id);
    assert_eq!((&events[0]["kind"], &events[0]["data"]["tool"]), (&serde_json::json!("build.created"), &serde_json::json!(tool)));
    let started: Vec<_> = events.iter().filter(|e| e["kind"] == "driver.started").collect();
    assert_eq!((started.len(), started[0]["data"].get("tool")), (1, None), "the same one is not named again");

    let human = world::stdout(&w.run(&["show-build"]));
    assert_eq!(human.lines().next(), Some(format!("lanefactory: {tool}").as_str()), "{human}");
    let v: Value = serde_json::from_str(&world::stdout(&w.run(&["show-build", "--json"]))).unwrap();
    assert_eq!((&v["tool"], &v["resumed_with"]), (&serde_json::json!(tool), &serde_json::json!([])));
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains(&format!("\n- lanefactory: {tool}\n")), "{handoff}");
}

/// The request that ended a script build is named with its scopes, line and reason. Without a
/// `call.json` as the log has it, the rest is still shown.
#[test]
fn show_build_names_the_request_that_ended_a_script_build() {
    let show = |w: &world::World| -> (String, Value) {
        let v = serde_json::from_str(&world::stdout(&w.run(&["show-build", "--json"]))).unwrap();
        (world::stdout(&w.run(&["show-build"])), v)
    };
    let w = world::World::new("show-fail", GATE);
    w.commit_lane("mine.py", "def main(lane):\n    with lane.scope('parser'):\n        lane.fail('missing grammar')\n");
    let (id, _) = world::finished(&w.run(&["start-build", "Add retry", "--lane", "mine", "--json"]), 1);
    let (human, v) = show(&w);
    assert!(human.contains("\nended: fail at call parser/fail fail (mine.py:3): missing grammar\n"), "{human}");
    let mut want = serde_json::json!({"outcome": "fail", "call": "parser/fail", "op": "fail", "line": "mine.py:3", "reason": "missing grammar"});
    assert_eq!(v["ended"], want);

    std::fs::write(w.build(&id).join("steps/02-record-a1/call.json"), "{}").unwrap();
    let (human, v) = show(&w);
    assert!(human.contains("\nended: fail (mine.py:3): missing grammar\n"), "{human}");
    (want["call"], want["op"]) = (Value::Null, Value::Null);
    assert_eq!(v["ended"], want);

    let w = world::World::new("show-done", GATE);
    w.commit_lane("mine.py", "def main(lane):\n    with lane.scope('app'):\n        lane.done('nothing to do')\n");
    world::finished(&w.run(&["start-build", "Add retry", "--lane", "mine", "--json"]), 0);
    let (human, v) = show(&w);
    assert!(human.contains("\nended: done at call app/done done (mine.py:3)\n"), "{human}");
    assert_eq!(v["ended"], serde_json::json!({"outcome": "done", "call": "app/done", "op": "done", "line": "mine.py:3", "reason": null}));

    // The limit is the engine's own ending.
    let w = world::World::new("show-limit", GATE);
    w.script("default", &world::ok_session());
    w.commit_lane("mine.py", "def main(lane):\n    lane.change()\n    lane.review()\n    lane.finish()\n");
    world::finished(&w.run(&["start-build", "Add retry", "--lane", "mine", "--max-sessions", "1", "--json"]), 4);
    let (human, v) = show(&w);
    assert!(human.contains("\nended: limit\n"), "{human}");
    assert_eq!(v["ended"], serde_json::json!({"outcome": "limit", "call": null, "op": null, "line": null, "reason": null}));
}
