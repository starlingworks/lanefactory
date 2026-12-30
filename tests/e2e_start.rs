//! `start-build` end to end (contract section 9, tests 1 to 4 and 8, the start rows of
//! test 11): the built binary in a temporary repository and state
//! root. The runtime is a `claude` wrapper around `tests/fixtures/fake-runtime.sh` in a
//! temporary folder that only the environment file puts on `PATH`; the fake's `FAKE_*`
//! variables arrive through that file too, so every build here also sources it and
//! looks the runtime up after sourcing. Logs are compared with the M1.1 golden logs
//! by shape: kinds and decisions, without time stamps, pids, tokens, hashes, commits and
//! absolute paths, and without `usage` events (the golden logs have none).

mod common;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::world::*;
use common::{commit_file, git};
use serde_json::{Value, json};

#[test]
fn test_1_success_through_setup_implement_verify_record() {
    let w = World::new("e2e-success", "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n");
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry to the HTTP client", "--json"]);
    let (id, v) = finished(&o, 0);
    assert!(id.starts_with("repo-add-retry-to-the-http-client-"), "{id}");
    assert_eq!((v["state"].as_str(), v["outcome"].as_str(), v["verify"].as_str()), (Some("stopped"), Some("pass"), Some("full")));
    assert_eq!(v["next"], json!([format!("git merge lanefactory/{id}")]));
    let build = w.root().join("builds").join(&id);
    let handoff = build.join("handoff.md");
    assert_eq!(v["paths"]["handoff"], handoff.to_string_lossy().as_ref());
    let text = std::fs::read_to_string(&handoff).unwrap();
    assert!(text.contains("- Outcome: pass") && text.contains("Add retry to the HTTP client"), "{text}");

    let events = w.log(&id);
    assert_like_golden(&events, "success");
    // The facts start-build recorded.
    let created = &events[0]["data"];
    let base = git(&w.repo(), &["rev-parse", "main"]);
    let profile = std::fs::read(w.repo().join(".lanefactory/profile.toml")).unwrap();
    assert_eq!(
        created["repos"],
        json!([{
            "name": "main",
            "repo": w.repo().join(".git").canonicalize().unwrap(),
            "root_commit": git(&w.repo(), &["rev-list", "--max-parents=0", "main"]),
            "target": "main",
            "base": base,
            "branch": format!("lanefactory/{id}"),
            "profile_sha256": lanefactory::sha256::hex(&profile),
        }])
    );
    for old in ["repo", "root_commit", "target", "base", "branch", "profile_sha256"] {
        assert!(created.get(old).is_none(), "{old}");
    }
    assert_eq!(created["state_root"], w.root().to_string_lossy().as_ref());
    assert_eq!(events[1]["data"]["command"], json!(["lanefactory", "start-build", "Add retry to the HTTP client", "--json"]));
    // Setup: the worktree where the MCP server looks, and one definition for `worker`.
    let wt = w.root().join("worktrees").join(&id);
    assert_eq!(events[3]["data"]["worktrees"], json!({"main": wt}));
    let key = events[3]["data"]["definitions"]["worker"].as_str().unwrap();
    assert!(w.root().join("definitions").join(key).join("definition.md").is_file());
    let session = events.iter().find(|e| e["kind"] == "session.started").unwrap();
    assert_eq!(session["data"]["definition"], key);
    let launched = ["runtime", "model", "effort"].map(|k| session["data"][k].as_str());
    assert_eq!(launched, [Some("claude-code"), Some("opus"), Some("medium")]);
    // The build files and the session's step folder.
    for f in ["goal.md", "profile.toml", "script/lane/skeleton.py", "driver.lock"] {
        assert!(build.join(f).is_file(), "{f}");
    }
    assert!(!build.join("lane.json").exists());
    let step = build.join("steps/02-implement-a1");
    for f in ["brief.md", "agents.json", "settings.json", "mcp.json", "argv.json", "stream.jsonl", "result.json"] {
        assert!(step.join(f).is_file(), "{f}");
    }
    let brief = std::fs::read_to_string(step.join("brief.md")).unwrap();
    assert!(brief.contains(&format!("Path: {}", wt.display())) && brief.contains(&format!("Start commit: {base}")), "{brief}");
    // The accepted commit is the branch head, and the build is not running any more.
    let head = git(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(v["step"], "record");
    assert_eq!(events.iter().rev().find(|e| e["kind"] == "outcome.set").unwrap()["data"]["snapshot"], json!({"main": head}));
    let shown = w.run(&["show-build", &id, "--json"]);
    let mut shown: Value = serde_json::from_str(&stdout(&shown)).unwrap();
    // Cache health from the replayed stream's two usage events (M1.5).
    let cache = shown.as_object_mut().unwrap().remove("cache").unwrap();
    let steps = shown.as_object_mut().unwrap().remove("steps").unwrap();
    let script = ["sessions", "max_sessions", "stopped", "ended"].map(|k| shown.as_object_mut().unwrap().remove(k).unwrap());
    assert_eq!((&script[0], &script[1], &script[2], &script[3]["outcome"]), (&json!(1), &json!(12), &Value::Null, &json!("pass")));
    for k in ["script", "corrections"] {
        shown.as_object_mut().unwrap().remove(k).unwrap();
    }
    let tool = ["tool", "resumed_with"].map(|k| shown.as_object_mut().unwrap().remove(k).unwrap());
    assert_eq!(tool, [json!(lanefactory::BUILD), json!([])]);
    assert_eq!(shown, v, "show-build prints the same final line, plus its lanefactory, script, steps and cache health");
    // M2 task 6: the branch commit and one entry per step.
    assert_eq!(v["commit"], head.as_str());
    let ends: Vec<(&str, &str)> = steps.as_array().unwrap().iter().map(|s| (s["block"].as_str().unwrap(), s["verdict"].as_str().unwrap())).collect();
    assert_eq!(ends, [("setup", "ok"), ("implement", "ok"), ("verify", "ok"), ("record", "ok")]);
    assert!(steps.as_array().unwrap().iter().all(|s| s["seconds"].as_f64().is_some() && s["attempt"] == 1));
    let s = &cache["sessions"][0];
    assert_eq!((s["block"].as_str(), s["attempt"].as_u64(), s["requests"].as_u64()), (Some("implement"), Some(1), Some(2)));
    assert_eq!(s["first_request"], json!({"input": 2, "cache_read": 0, "cache_write": 3553}));
    assert_eq!(s["totals"], json!({"input": 4, "cache_read": 3553, "cache_write": 3614, "output": 48}));
    assert_eq!((s["gap_s"].clone(), cache["input_side"].as_u64()), (Value::Null, Some(7171)));
    assert_eq!(cache["read_share"], json!(0.4955));
    assert_eq!(cache["sessions"].as_array().unwrap().len(), 1);
    // The launch's model and effort and the stream's final output count.
    assert_eq!((s["model"].as_str(), s["output_final"].as_u64(), cache["output"].as_u64()), (Some("opus"), Some(108), Some(108)));
    assert_eq!(s["effort"], "medium");
    // Both come from the log: without `argv.json` they are still shown.
    std::fs::remove_file(step.join("argv.json")).unwrap();
    let again: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(again["cache"], cache);
}

#[test]
fn a_class_without_an_effort_logs_null_and_passes_no_flag() {
    let w = World::new("e2e-no-effort", "[[tests]]\nrun = [\"true\"]\n[classes.worker]\neffort = \"\"\n");
    w.script("default", &ok_session());
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    let session = w.log(&id).into_iter().find(|e| e["kind"] == "session.started").unwrap();
    assert_eq!((session["data"]["model"].as_str(), session["data"].get("effort")), (Some("opus"), Some(&Value::Null)));
    let argv = std::fs::read_to_string(w.root().join("builds").join(&id).join("steps/02-implement-a1/argv.json")).unwrap();
    assert!(argv.contains("--model") && !argv.contains("--effort"), "{argv}");
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains(" (opus): first request"), "{shown}");
}

#[test]
fn test_1_human_form_prints_the_id_first_and_the_state_line_last() {
    let w = World::new("e2e-human", "[[tests]]\nrun = [\"true\"]\n");
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = stdout(&o);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 5, "{out}");
    let id = lines[0];
    assert_eq!(w.build_dirs(), [id]);
    let head = git(&w.root().join("worktrees").join(id), &["rev-parse", "HEAD"]);
    assert_eq!(lines[1], "state: stopped outcome: pass verify: full merge: none review: none holds: none");
    // M2 task 6: the branch at its commit and the handoff before the next line.
    assert_eq!(lines[2], format!("branch: lanefactory/{id} @ {}", &head[..12]));
    assert_eq!(lines[3], format!("handoff: {}", w.build(id).join("handoff.md").display()));
    assert_eq!(lines[4], format!("next: git merge lanefactory/{id}"));
    // show-build prints its lanefactory, the step lines, then the cache lines; the final line stays last.
    let shown = stdout(&w.run(&["show-build", id]));
    let got: Vec<&str> = shown.lines().collect();
    assert_eq!(got[0], format!("lanefactory: {}", lanefactory::BUILD));
    let got = &got[1..];
    assert_eq!(got.len(), 12, "{shown}");
    assert_eq!(got[0], "lane skeleton.py (script API 1), sessions 1 of 12");
    let calls = [("setup setup", ""), ("implement change", "skeleton.py:4"), ("verify check", "skeleton.py:7"), ("record record", "skeleton.py:9")];
    for (line, (call, at)) in got[1..5].iter().zip(calls) {
        assert!(line.starts_with(&format!("call: {call} a1 ok; ")) && line.ends_with(if at.is_empty() { " s" } else { at }), "{shown}");
    }
    assert!(got[5].starts_with("cache: implement a1 session ") && got[5].contains(": first request read 0 write 3553; "), "{shown}");
    // The output counts are the stream's final ones (108), not the per-message sum (48).
    assert!(got[5].contains(" output 108 in 2 requests; "), "{shown}");
    assert_eq!(got[6], "cache: build: 1 sessions, input 4 read 3553 write 3614 output 108; input-side 7171 tokens, 49.5% read from cache");
    assert_eq!(got[7], "ended: pass at call finish finish (skeleton.py:9)");
    assert_eq!(got[8..], lines[1..]);
}

#[test]
fn test_2_repair_after_a_failed_test_run() {
    // The test passes once retry.txt holds attempt 2's line.
    let w = World::new("e2e-repair", "[[tests]]\nrun = [\"sh\", \"-c\", \"echo checking; grep -q implement-a2 retry.txt\"]\n");
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    let events = w.log(&id);
    assert_like_golden(&events, "repair");
    let brief = std::fs::read_to_string(w.root().join("builds").join(&id).join("steps/04-implement-a2/brief.md")).unwrap();
    assert!(brief.contains("# Repair\n"), "{brief}");
    assert!(brief.contains("exited with code 1") && brief.contains("checking"), "{brief}");
    let first = std::fs::read_to_string(w.root().join("builds").join(&id).join("steps/02-implement-a1/brief.md")).unwrap();
    assert!(!first.contains("# Repair"));
}

#[test]
fn test_3_blocked_carries_the_question_to_the_final_line_and_the_handoff() {
    let w = World::new("e2e-blocked", "[[tests]]\nrun = [\"true\"]\n");
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": "Which retry budget should apply?"})));
    w.script("default", &s);
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(v["outcome"], "blocked");
    assert_eq!(v["question"], "Which retry budget should apply?");
    assert_eq!(v["verify"], "none");
    assert_like_golden(&w.log(&id), "blocked");
    let handoff = std::fs::read_to_string(w.root().join("builds").join(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Question: Which retry budget should apply?"), "{handoff}");
    // The human form names the question too.
    let shown = stdout(&w.run(&["show-build", &id]));
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[lines.len() - 4], "question: Which retry budget should apply?", "{shown}");
    assert!(lines[lines.len() - 3].starts_with(&format!("branch: lanefactory/{id} @ ")), "{shown}");
    assert!(lines[lines.len() - 2].starts_with("handoff: "), "{shown}");
}

#[test]
fn test_4_three_rejections_end_the_build_fail() {
    let w = World::new("e2e-rounds", "[[tests]]\nrun = [\"sh\", \"-c\", \"exit 1\"]\n");
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!((v["outcome"].as_str(), &v["limit_kind"]), (Some("fail"), &Value::Null));
    let events = w.log(&id);
    let steps = ["implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 rejected", "implement#3 ok", "verify#3 rejected"];
    assert_eq!(closed(&events)[1..7], steps);
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["origin"]["reason"], "three attempts without passing tests");
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains("\nended: fail at call fail fail (skeleton.py:10): three attempts without passing tests\n"), "{shown}");
}

/// The time limit in-process, with the session's wall-clock limit shortened to 1.5 s (the
/// profile's `step_timeout_m` is at least one minute).
#[test]
fn test_4_a_session_past_its_step_timeout_hits_the_time_limit() {
    let w = World::new("e2e-time", "[[tests]]\nrun = [\"true\"]\n");
    w.write_env_file("env.sh", "export FAKE_SLEEP=30\n"); // no script: the session only sleeps
    let vars: Vec<(OsString, OsString)> =
        vec![("PATH".into(), clean_path()), ("HOME".into(), w.path("home").into()), ("LANEFACTORY_HOME".into(), w.root().into())];
    let lookup = vars.clone();
    let env = move |k: &str| lookup.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let deps = lanefactory::driver::Deps {
        clock: &lanefactory::util::SystemClock,
        tokens: &lanefactory::util::RandomTokens,
        me: lanefactory::util::ProcessFacts::current().unwrap(),
        env: &env,
        env_vars: vars,
        cwd: w.repo(),
        tool_exe: PathBuf::from(env!("CARGO_BIN_EXE_lanefactory")),
        command: vec!["lanefactory".into(), "start-build".into(), "Add retry".into()],
        times: lanefactory::driver::Times {
            kill_grace: Duration::from_millis(500),
            step_timeout: Some(Duration::from_millis(1500)),
            ..lanefactory::driver::TIMES
        },
        merge_faults: &lanefactory::merge::no_faults,
        dies: None,
    };
    let args = lanefactory::cli::StartArgs {
        goal: lanefactory::cli::GoalSource::Text("Add retry".into()),
        lane: None,
        max_sessions: None,
        args: Default::default(),
        target: None,
        domain: None,
        no_merge: false,
        review_brief: None,
        json: true,
    };
    let t0 = Instant::now();
    let mut out = Vec::new();
    let code = lanefactory::driver::start(&args, &deps, &AtomicBool::new(false), &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, 4, "{out}");
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    let lines: Vec<&str> = out.lines().collect();
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((v["outcome"].as_str(), v["limit_kind"].as_str()), (Some("limit"), Some("time")));
    let events = w.log(lines[0]);
    assert_like_golden(&events, "limit-time");
    let limit = events.iter().find(|e| e["kind"] == "limit.hit").unwrap();
    assert_eq!(limit["data"]["value"], 90, "the profile's step_timeout_m");
}

/// One row of the gate matrix: a build whose session commits, with `tests` as the profile's
/// `[[tests]]` part; the build's final line and its log.
fn matrix_row(tag: &str, tests: &str, exit: i32) -> (Value, Vec<Value>) {
    let w = World::new(tag, tests);
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), exit);
    (v, w.log(&id))
}

fn records(events: &[Value]) -> Vec<&Value> {
    events.iter().filter(|e| e["kind"] == "verify.recorded").map(|e| &e["data"]).collect()
}

#[test]
fn test_8_exit_101_goes_back_to_implement_and_then_passes() {
    let (v, events) = matrix_row("e2e-101", "[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a2 retry.txt || exit 101\"]\n", 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    let recs = records(&events);
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0]["verdict"], "rejected");
    assert_eq!((recs[0]["gates"][0]["exit"].as_i64(), recs[0]["gates"][0]["reason"].as_str()), (Some(101), Some("exit")));
    assert_eq!(recs[1]["verdict"], "ok");
    assert_like_golden(&events, "repair");
}

/// A test command that cannot run says nothing about the change: the build stops, and a resume
/// runs the tests again without another session. `command` cannot run until the file `ready` of
/// the world exists, which `mend` makes.
fn assert_stops_and_goes_on(tag: &str, command: impl Fn(&World) -> String, reason: &str, mend: impl Fn(&World)) {
    let w = World::new(tag, "[[tests]]\nrun = [\"true\"]\n");
    w.commit_tests(&command(&w));
    w.script("default", &ok_session());
    let (id, error) = stopped(&w.run(&["start-build", "Add retry", "--json"]));
    assert!(error.contains(&format!("could not run to its end ({reason})")) && error.contains("(call verify at skeleton.py:7)"), "{error}");
    let events = w.log(&id);
    assert_eq!(closed(&events), ["setup#1 ok", "implement#1 ok", "verify#1 could-not-run"]);
    assert!(records(&events).is_empty() && !kinds(&events).contains(&"outcome.set"), "no word on the change");

    mend(&w);
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    assert_eq!(closed(&w.log(&id))[2..], ["verify#1 could-not-run", "verify#2 ok", "record#1 ok"]);
}

/// A test command that does `bad` until the file `ready` exists.
fn until_ready(w: &World, bad: &str) -> String {
    format!("[[tests]]\nrun = [\"sh\", \"-c\", \"test -e '{}' || {bad}\"]\n", w.path("ready").display())
}

fn ready(w: &World) {
    std::fs::write(w.path("ready"), "").unwrap();
}

#[test]
fn test_8_a_test_command_that_cannot_be_spawned_stops_the_build() {
    let tool = |w: &World| w.path("bin/check");
    let command = |w: &World| format!("[[tests]]\nrun = [\"{}\"]\n", tool(w).display());
    assert_stops_and_goes_on("e2e-gspawn", command, "spawn", |w| std::os::unix::fs::symlink("/bin/true", tool(w)).unwrap());
}

#[test]
fn test_8_a_timed_out_test_command_stops_the_build() {
    assert_stops_and_goes_on("e2e-gtimeout", |w| until_ready(w, "sleep 30") + "timeout_s = 1\n", "timeout", ready);
}

#[test]
fn test_8_a_signalled_test_command_stops_the_build() {
    assert_stops_and_goes_on("e2e-gsignal", |w| until_ready(w, "kill -KILL $$"), "signal", ready);
}

/// A tracked change still fails the build; new untracked files alone
/// go to repair (`tests/e2e_gate_repair.rs`).
#[test]
fn test_8_a_test_command_that_changes_a_tracked_file_fails_the_build() {
    let (v, events) = matrix_row("e2e-gchange", "[[tests]]\nrun = [\"sh\", \"-c\", \"touch stray.txt; echo x >> README\"]\n", 1);
    assert_eq!(v["outcome"], "fail");
    let recs = records(&events);
    assert_eq!((recs.len(), recs[0]["verdict"].as_str()), (1, Some("failed")));
    let gate = &recs[0]["gates"][0];
    assert_eq!((gate["result"].as_str(), gate["reason"].as_str()), (Some("error"), Some("worktree-changed")), "{gate}");
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["origin"]["reason"], "gate tests entry 0: worktree-changed");
}

/// Asserts a refusal of `start-build` in both forms with nothing created.
fn assert_start_refused(w: &World, cwd: &Path, args: &[&str], msg: &str, setup: impl Fn(&mut Command)) {
    for json in [false, true] {
        let mut all = vec!["start-build"];
        all.extend_from_slice(args);
        if json {
            all.push("--json");
        }
        let mut c = w.cmd(cwd, &all);
        setup(&mut c);
        let o = c.output().unwrap();
        assert_eq!(o.status.code(), Some(2), "{all:?}: {}", stderr(&o));
        if json {
            let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
            assert_eq!((v["schema"].as_i64(), v["exit"].as_i64()), (Some(1), Some(2)));
            assert!(v["error"].as_str().unwrap().contains(msg), "{all:?}: {v}");
        } else {
            assert!(o.stdout.is_empty(), "{all:?}");
            assert!(stderr(&o).starts_with("error: ") && stderr(&o).contains(msg), "{all:?}: {}", stderr(&o));
        }
        assert!(w.build_dirs().is_empty(), "{all:?}: nothing created");
    }
}

#[test]
fn test_11_start_refusals_create_nothing() {
    let w = World::new("e2e-refuse", "[[tests]]\nrun = [\"true\"]\n");
    let repo = w.repo();
    let none = |_: &mut Command| {};
    // Not in a repository.
    std::fs::create_dir_all(w.path("plain")).unwrap();
    assert_start_refused(&w, &w.path("plain"), &["Add retry"], "not inside a git repository", none);
    // An empty goal; a goal file that cannot be read.
    assert_start_refused(&w, &repo, &["  \n\t"], "the goal is empty", none);
    assert_start_refused(&w, &repo, &["--goal-file", "missing.md"], "cannot read the goal file", none);
    // Detached HEAD without --target.
    git(&repo, &["checkout", "-q", "--detach"]);
    assert_start_refused(&w, &repo, &["Add retry"], "HEAD is detached", none);
    git(&repo, &["checkout", "-q", "main"]);
    // Profiles that refuse, each on its own branch.
    let branch_with = |name: &str, profile: Option<&str>| {
        git(&repo, &["checkout", "-q", "-b", name, "main~1"]);
        if let Some(p) = profile {
            std::fs::create_dir_all(repo.join(".lanefactory")).unwrap();
            commit_file(&repo, ".lanefactory/profile.toml", p);
        }
        git(&repo, &["checkout", "-q", "main"]);
    };
    branch_with("noprofile", None);
    assert_start_refused(&w, &repo, &["Add retry", "--target", "noprofile"], ".lanefactory/profile.toml is missing", none);
    branch_with("badkey", Some("schema = 1\nlane = \"skeleton\"\ncolour = \"red\"\n[[tests]]\nrun = [\"true\"]\n"));
    assert_start_refused(&w, &repo, &["Add retry", "--target", "badkey"], "colour", none);
    branch_with("notests", Some("schema = 1\nlane = \"skeleton\"\n"));
    assert_start_refused(&w, &repo, &["Add retry", "--target", "notests"], "[[tests]]", none);
    branch_with("otherlane", Some("schema = 1\nlane = \"full\"\n[[tests]]\nrun = [\"true\"]\n"));
    assert_start_refused(&w, &repo, &["Add retry", "--target", "otherlane"], "unknown lane full: there is no .lanefactory/lanes/full.py at commit ", none);
    branch_with("badlane", Some("schema = 1\nlane = \"a/b\"\n[[tests]]\nrun = [\"true\"]\n"));
    assert_start_refused(&w, &repo, &["Add retry", "--target", "badlane"], "`lane` = \"a/b\" is not the name of a lane", none);
    // No environment file: the runtime must be on the inherited PATH.
    branch_with("noenv", Some("schema = 1\nlane = \"skeleton\"\n[[tests]]\nrun = [\"true\"]\n"));
    assert_start_refused(&w, &repo, &["Add retry", "--target", "noenv"], "runtime claude not found on PATH", none);
    assert_start_refused(&w, &repo, &["Add retry", "--target", "nope"], "no local branch nope", none);
    // The machine config: an unknown key refuses.
    let cfg = w.path("home/.config/lanefactory/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "colour = 1\n").unwrap();
    assert_start_refused(&w, &repo, &["Add retry"], "colour", none);
    std::fs::remove_file(&cfg).unwrap();
    // A relative LANEFACTORY_HOME.
    assert_start_refused(&w, &repo, &["Add retry"], "LANEFACTORY_HOME must be an absolute path", |c| {
        c.env("LANEFACTORY_HOME", "relative/state");
    });
    // D67: a blank review brief, and the flag given twice.
    assert_start_refused(&w, &repo, &["Add retry", "--review-brief", " \n"], "the review brief is empty", none);
    assert_start_refused(&w, &repo, &["Add retry", "--review-brief", "a", "--review-brief", "b"], "give one --review-brief or --review-brief-file", none);
    assert_start_refused(&w, &repo, &["Add retry", "--review-brief-file", "no-such-brief.md"], "cannot read the review brief file", none);
    // A usage error.
    let o = w.run(&["start-build", "a", "b"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(w.build_dirs().is_empty());
}

#[test]
fn test_11_domain_and_the_runtime_on_the_default_path() {
    // --domain names the id's first part; without an environment file the runtime found on
    // the inherited PATH is the one launched.
    let w = World::new("e2e-domain", "[[tests]]\nrun = [\"true\"]\n");
    w.commit_profile("domain = \"from-profile\"\n[[tests]]\nrun = [\"true\"]\n");
    w.script("default", &ok_session());
    let path = std::env::join_paths(std::iter::once(w.path("bin")).chain(std::env::split_paths(&clean_path()))).unwrap();
    let mut c = w.cmd(&w.repo(), &["start-build", "Add retry", "--domain", "My Svc!", "--json"]);
    // The fake's variables come from the driver's environment here: no file is sourced, so
    // they do not reach the session. The session plays no script, ends without a result
    // twice and the build stops.
    c.env("PATH", &path);
    let (id, v) = finished(&c.output().unwrap(), 1);
    assert!(id.starts_with("my-svc-add-retry-"), "{id}");
    assert_eq!(v["outcome"], Value::Null);
    let events = w.log(&id);
    assert_eq!(events[3]["data"]["verdict"], "ok", "setup needs no environment file");
    let argv: Value = serde_json::from_slice(&std::fs::read(w.root().join("builds").join(&id).join("steps/02-implement-a1/argv.json")).unwrap()).unwrap();
    assert_eq!(argv["argv"][0], w.path("bin/claude").to_string_lossy().as_ref());
    // The profile's domain when --domain is absent.
    let (id, _) = finished(&w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]).env("PATH", &path).output().unwrap(), 1);
    assert!(id.starts_with("from-profile-add-retry-"), "{id}");
}

#[test]
fn test_11_the_machine_config_env_file_beats_the_profiles() {
    // The profile names a file that does not exist; the machine config's file is used.
    let w = World::new("e2e-machine", "");
    w.commit_profile(&format!("env_file = \"{}\"\n[[tests]]\nrun = [\"true\"]\n", w.path("missing.sh").display()));
    w.write_env_file("machine.sh", "");
    w.script("default", &ok_session());
    let cfg = w.path("home/.config/lanefactory/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, format!("env_file = \"{}\"\n", w.path("machine.sh").display())).unwrap();
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    // Without the machine config the profile's missing file fails setup (outcome fail).
    std::fs::remove_file(&cfg).unwrap();
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!(v["outcome"], "fail");
    let setup = &w.log(&id)[3]["data"];
    assert_eq!(setup["verdict"], "failed");
    assert!(setup["reason"].as_str().unwrap().contains("missing.sh"), "{setup}");
}

#[test]
fn test_11_runtime_missing_on_the_sourced_path_fails_setup() {
    // With an environment file the lookup runs after sourcing; a miss closes setup
    // failed and the build ends fail.
    let w = World::new("e2e-noruntime", "[[tests]]\nrun = [\"true\"]\n");
    std::fs::remove_file(w.path("bin/claude")).unwrap();
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!(v["outcome"], "fail");
    let events = w.log(&id);
    assert_eq!(events[3]["data"]["reason"], "runtime claude not found on PATH");
    assert_eq!(
        kinds(&events),
        ["build.created", "driver.started", "step.opened", "step.result", "step.opened", "step.result", "outcome.set", "driver.released"]
    );
}

/// SIGTERM while setup's `git worktree add` waits on
/// a blocking checkout hook stops the hook, closes setup `driver-stopped`, releases the
/// build `interrupted` and exits 130.
#[test]
fn sigterm_during_a_blocking_checkout_hook_stops_setup() {
    let w = World::new("e2e-hook", "[[tests]]\nrun = [\"true\"]\n");
    let marker = w.path("hook-started");
    let hooks = w.path("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    git(&w.repo(), &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let hook = hooks.join("post-checkout");
    std::fs::write(&hook, format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child =
        w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let t0 = Instant::now();
    while !marker.exists() {
        assert!(t0.elapsed() < Duration::from_secs(20), "the hook never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: SIGTERM to the driver we started.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let t1 = Instant::now();
    let o = child.wait_with_output().unwrap();
    assert!(t1.elapsed() < Duration::from_secs(10), "{:?}", t1.elapsed());
    let (id, v) = finished(&o, 130);
    assert_eq!((v["state"].as_str(), v["outcome"].clone()), (Some("stopped"), Value::Null));
    assert_eq!(v["step"], "setup");
    let events = w.log(&id);
    assert_eq!(kinds(&events), ["build.created", "driver.started", "step.opened", "step.interrupted", "driver.released"]);
    assert_eq!(events[3]["data"]["reason"], "driver-stopped");
    assert_eq!(events[4]["data"]["reason"], "interrupted");
    let pid: i32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
    let gone = (0..200).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        // SAFETY: signal 0 only checks whether the hook still exists.
        (unsafe { libc::kill(pid, 0) }) == -1
    });
    assert!(gone, "the hook was stopped");
}

/// `[[reviewers]]` and a lane that never calls `review`: a warning, and the build runs as
/// without it. Its runtimes are looked for all the same.
#[test]
fn reviewers_on_a_lane_that_never_reviews_are_a_warning() {
    let two = "[[reviewers]]\nname = \"a\"\n[[reviewers]]\nname = \"b\"\nruntime = \"codex\"\n";
    let w = World::new("e2e-reviewers-unused", &format!("[[tests]]\nrun = [\"true\"]\n{two}"));
    w.script("default", &ok_session());
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!(w.log(&id)[3]["data"]["reason"], "runtime codex not found on PATH");
    w.codex(true);
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    let warning = "start-build: warning: lane skeleton never calls review; `[[reviewers]]` is not used\n";
    assert_eq!(stderr(&o).matches(warning).count(), 1, "{}", stderr(&o));
    assert_like_golden(&w.log(&id), "success");
}

#[test]
fn a_wrong_reviewers_key_is_refused_before_a_build() {
    let entry = |n: &str| format!("[[reviewers]]\nname = \"{n}\"\n");
    for (keys, want) in [
        (entry("a") + &entry("a"), "is used twice"),
        (entry("a") + &entry("b") + &entry("c"), "it takes 1 to 2"),
        (entry("a") + "[classes.reviewer]\nmodel = \"m\"\n", "cannot both be set"),
        (entry("a") + &entry("b") + "runtime = \"gemini\"\n", "`reviewers[1].runtime`"),
    ] {
        let w = World::new("e2e-reviewers-refused", &format!("[[tests]]\nrun = [\"true\"]\n{keys}"));
        let o = w.run(&["start-build", "Add retry", "--lane", "feature"]);
        assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
        assert!(stderr(&o).contains(want), "{want}: {}", stderr(&o));
        assert!(w.build_dirs().is_empty());
    }
}

/// A built-in lane is a script inside the binary: the default, by the profile and by `--lane`
/// alike. The build has its copy and no `lane.json`; its lane is the name.
#[test]
fn a_built_in_lane_is_a_script_however_it_is_chosen() {
    let cases = [("feature", "", None), ("direct", "lane = \"direct\"\n", None), ("skeleton", "lane = \"direct\"\n", Some("skeleton"))];
    in_parallel(&cases, |&(name, profile, flag)| {
        let w = World::new(&format!("e2e-builtin-{name}"), "");
        let text = format!("schema = 1\nmerge = false\n{profile}env_file = \"{}\"\n[[tests]]\nrun = [\"true\"]\n", w.path("env.sh").display());
        commit_file(&w.repo(), ".lanefactory/profile.toml", &text);
        w.script("default", &ok_session());
        w.script("02-design-a1", &design_session());
        w.reviews_accept();
        let mut args = vec!["start-build", "Add retry", "--review-brief", "Be quick.", "--json"];
        args.extend(flag.iter().flat_map(|f| ["--lane", f]));
        let o = w.run(&args);
        let (id, v) = finished(&o, 0);
        let review = if name == "feature" { "ok" } else { "none" };
        assert_eq!((v["lane"].as_str(), v["review"].as_str()), (Some(name), Some(review)));
        let created = &w.log(&id)[0]["data"];
        assert_eq!((created["lane"].as_str(), created["script"]["file"].as_str()), (Some(name), Some(format!("script/lane/{name}.py").as_str())));
        assert_eq!(created["max_sessions"], 12);
        let built_in = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/lanes/{name}.py"));
        let copy = std::fs::read(w.build(&id).join(format!("script/lane/{name}.py"))).unwrap();
        assert_eq!(copy, std::fs::read(built_in).unwrap());
        assert!(!w.build(&id).join("lane.json").exists());
        let warned = stderr(&o).contains(&format!("start-build: warning: lane {name} never calls review; the review brief is not used\n"));
        assert_eq!(warned, name != "feature", "{}", stderr(&o));
    });
}

/// `--max-sessions`, else the profile's `max_sessions`: the limit of a built-in as of any lane.
#[test]
fn the_session_limit_of_a_built_in_is_the_flags_else_the_profiles() {
    in_parallel(&["skeleton", "direct", "feature"], |name| {
        let w = World::new(&format!("e2e-builtin-limit-{name}"), "max_sessions = 3\n[[tests]]\nrun = [\"false\"]\n");
        w.script("default", &ok_session());
        w.script("02-design-a1", &design_session());
        for (more, limit) in [(&["--max-sessions", "2"][..], 2), (&[], 3)] {
            let args = [&["start-build", "Add retry", "--lane", name, "--json"], more].concat();
            // `skeleton` gives up after its third attempt, before it asks for a fourth session.
            let (exit, outcome) = if *name == "skeleton" && limit == 3 { (1, "fail") } else { (4, "limit") };
            let (id, v) = finished(&w.run(&args), exit);
            assert_eq!(v["outcome"], outcome, "{name}, {limit}");
            assert_eq!(v["limit_kind"], if outcome == "limit" { json!("sessions") } else { Value::Null });
            let log = w.log(&id);
            assert_eq!((&log[0]["data"]["max_sessions"], kinds(&log).iter().filter(|k| **k == "session.started").count()), (&json!(limit), limit));
        }
    });
}

/// Reviewers of the machine's file stand in where the lane may ask for a review, and are left
/// out where it cannot.
#[test]
fn the_reviewers_of_the_machine_are_those_of_every_lane_that_reviews() {
    in_parallel(&["feature", "direct"], |name| {
        let w = World::new(&format!("e2e-builtin-machine-{name}"), "[[tests]]\nrun = [\"true\"]\n");
        w.script("default", &ok_session());
        w.script("02-design-a1", &design_session());
        for reviewer in ["one", "two"] {
            w.script(&format!("05-review-a1.{reviewer}"), &review_session(&[]));
        }
        let config = w.path("home/.config/lanefactory/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[[reviewers]]\nname = \"one\"\n[[reviewers]]\nname = \"two\"\n").unwrap();
        let (id, _) = finished(&w.run(&["start-build", "Add retry", "--lane", name, "--json"]), 0);
        let frozen = std::fs::read_to_string(w.build(&id).join("profile.toml")).unwrap();
        let sessions = w.log(&id).iter().filter(|e| e["data"]["reviewer"].is_string() && e["kind"] == "session.started").count();
        assert_eq!((frozen.contains("[[reviewers]]"), sessions), if *name == "feature" { (true, 2) } else { (false, 0) }, "{frozen}");
    });
}
