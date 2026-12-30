//! `start-build` on its failure paths, end to end (contract section 9, tests 9 and 11): spawn retries and
//! `spawn-failed`, exit 130 after SIGINT or SIGTERM during a session, a gate, a spawn wait
//! and after an accepted result, reruns after `no-result`, driver exclusion against
//! `cancel-build`, the environment that reaches sessions and gates, and a log error after
//! `build.created`. The world is the one of `e2e_start.rs` (`common::world`).

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::world::*;
use serde_json::{Value, json};

/// `driver::start` in this process with the spawn waits given: (exit code, stdout).
fn start_in_process(w: &World, spawn_waits: [Duration; 3]) -> (i32, String) {
    let vars: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), clean_path()),
        ("HOME".into(), w.path("home").into()),
        ("LANEFACTORY_HOME".into(), w.root().into()),
        ("LC_LANEFACTORY_PROBE".into(), "injected".into()),
    ];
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
        command: vec!["lanefactory".into(), "start-build".into(), "Add retry".into(), "--json".into()],
        times: lanefactory::driver::Times { spawn_waits, ..lanefactory::driver::TIMES },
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
    let mut out = Vec::new();
    let code = lanefactory::driver::start(&args, &deps, &AtomicBool::new(false), &mut out);
    (code, String::from_utf8(out).unwrap())
}

/// The id line and the final line object of an in-process run's stdout.
fn id_and_final(out: &str) -> (String, Value) {
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    (lines[0].to_string(), serde_json::from_str(lines[1]).unwrap())
}

/// A runtime found by the lookup that cannot be spawned is tried four times in
/// one open step; the step closes `spawn-failed`, the driver releases `error` and exits 1
/// with the final line; the build is restartable by `cancel-build` and a new `start-build`.
#[test]
fn n1_a_runtime_that_cannot_be_spawned_is_tried_four_times() {
    let w = World::new("e2e-spawnfail", "[[tests]]\nrun = [\"true\"]\n");
    w.script("default", &ok_session());
    w.runtime(false);
    let waits = [Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(40)];
    let (code, out) = start_in_process(&w, waits);
    assert_eq!(code, 1, "{out}");
    let (id, v) = id_and_final(&out);
    assert_eq!((v["state"].as_str(), v["outcome"].clone(), v["step"].as_str()), (Some("stopped"), Value::Null, Some("implement")));
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));
    let events = without_script(&w.log(&id));
    assert_eq!(
        kinds(&events),
        ["build.created", "driver.started", "step.opened", "step.result", "step.opened", "step.interrupted", "script.stopped", "driver.released"]
    );
    assert_eq!(events[5]["data"], json!({"block": "implement", "attempt": 1, "reason": "spawn-failed", "exit": null, "signal": null}));
    assert_eq!((&events[6]["data"]["call"], &events[7]["data"]["reason"]), (&json!("implement"), &json!("error")));
    // Every try wrote the launch files of the one step; stderr.log names each failed try.
    let step = w.build(&id).join("steps/02-implement-a1");
    assert!(step.join("argv.json").is_file() && step.join("mcp.json").is_file());
    let errors = std::fs::read_to_string(step.join("stderr.log")).unwrap();
    let tries: Vec<&str> = errors.lines().collect();
    assert_eq!(tries.len(), 4, "{errors}");
    for (n, line) in tries.iter().enumerate() {
        assert!(line.starts_with(&format!("lanefactory: could not start the runtime (try {} of 4): ", n + 1)), "{line}");
    }

    // Restartable: a valid log, no step open, no outcome; the worktree and branch are kept.
    let snap = lanefactory::log::read(&w.build(&id).join("events.jsonl")).unwrap();
    assert!(snap.fold.open.is_none());
    assert_eq!(snap.fold.outcome, None);
    assert!(w.root().join("worktrees").join(&id).is_dir());
    let shown = w.run(&["show-build", &id, "--json"]);
    assert_eq!(shown.status.code(), Some(0));
    let shown: Value = serde_json::from_str(&stdout(&shown)).unwrap();
    for (key, value) in v.as_object().unwrap() {
        assert_eq!(&shown[key], value, "{key}");
    }
    let (cache, steps) = (&shown["cache"], &shown["steps"]);
    assert_eq!(cache["sessions"], json!([]), "a runtime that never started is no session");
    // M2 task 6: the step lines name the interruption.
    assert_eq!((steps[1]["block"].as_str(), steps[1]["verdict"].as_str()), (Some("implement"), Some("interrupted")));
    assert_eq!(steps[1]["reason"], "spawn-failed");
    // The restart path of M1: cancel-build, then a new start-build.
    let cancelled = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(cancelled.status.code(), Some(0), "{}", stderr(&cancelled));
    assert_eq!(serde_json::from_str::<Value>(&stdout(&cancelled)).unwrap()["state"], "closed");
    w.runtime(true);
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
}

/// The other side, a retry that succeeds: the runtime becomes spawnable
/// during the first wait; the next try starts the session in the same step and the build
/// passes with one attempt and one session for implement.
#[test]
fn n1_a_retry_that_spawns_continues_the_build() {
    let w = World::new("e2e-spawnretry", "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n");
    w.script("default", &ok_session());
    w.runtime(false);
    let (code, out, saw_failure) = std::thread::scope(|s| {
        let fixer = s.spawn(|| {
            let id = w.wait_for_build();
            let log = w.build(&id).join("steps/02-implement-a1/stderr.log");
            wait_until("the first failed try", || std::fs::read_to_string(&log).ok().filter(|t| t.contains("(try 1 of 4)")).map(|_| ()));
            w.runtime(true);
            true
        });
        let (code, out) = start_in_process(&w, [Duration::from_secs(2); 3]);
        (code, out, fixer.join().unwrap())
    });
    assert!(saw_failure);
    assert_eq!(code, 0, "{out}");
    let (id, v) = id_and_final(&out);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert_like_golden(&events, "success");
    let implement_opens = events.iter().filter(|e| e["kind"] == "step.opened" && e["data"]["block"] == "implement").count();
    assert_eq!(implement_opens, 1, "the retries stay in one step");
    assert_eq!(kinds(&events).iter().filter(|k| **k == "session.started").count(), 1);
}

/// The events of a build stopped by a signal: exit 130, the final line with state
/// `stopped` and outcome null, and the last event `driver.released` `interrupted`.
fn assert_stopped(o: &std::process::Output, w: &World, step: &str) -> Vec<Value> {
    let (id, v) = finished(o, 130);
    assert_eq!((v["state"].as_str(), v["outcome"].clone(), v["step"].as_str()), (Some("stopped"), Value::Null, Some(step)));
    let events = w.log(&id);
    let last = events.last().unwrap();
    assert_eq!((last["kind"].as_str(), last["data"]["reason"].as_str()), (Some("driver.released"), Some("interrupted")));
    let wt = w.root().join("worktrees").join(&id);
    // The driver kills the group and waits for the leader only: poll briefly for the rest.
    assert_eq!(processes_gone_from(&wt), Vec::<i64>::new(), "no process of the build is left in its worktree");
    events.into_iter().filter(|e| e["kind"] != "usage").collect()
}

/// A gate run by an in-process driver gets the allowed part of the injected
/// driver environment (`Deps.env_vars`), not this test process's environment.
#[test]
fn n1_gates_take_the_injected_driver_environment() {
    let w = World::new("e2e-gate-deps-env", "[[tests]]\nrun = [\"true\"]\n");
    let gate_env = w.path("gate.env");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"env > '{}'\"]\n", gate_env.display()));
    w.script("default", &ok_session());
    let (code, out) = start_in_process(&w, [Duration::ZERO; 3]);
    assert_eq!(code, 0, "{out}");
    let text = std::fs::read_to_string(&gate_env).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"LC_LANEFACTORY_PROBE=injected"), "{text}");
    let home = format!("HOME={}", w.path("home").display());
    assert!(lines.contains(&home.as_str()), "{text}");
}

/// SIGTERM while a session runs stops its group (a background child included), closes
/// the step `driver-stopped` and exits 130.
#[test]
fn n2_sigterm_during_a_session() {
    let w = World::new("e2e-sig-session", "[[tests]]\nrun = [\"true\"]\n");
    let child_pid = w.path("child.pid");
    w.write_env_file("env.sh", &format!("export FAKE_SLEEP=30\nexport FAKE_CHILD=\"{}\"\n", child_pid.display()));
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    wait_until("session.started", || w.log_now(&id).iter().any(|e| e["kind"] == "session.started").then_some(()));
    let bg: i64 = wait_until("the session's child", || std::fs::read_to_string(&child_pid).ok()?.trim().parse().ok());
    signal(driver.id(), libc::SIGTERM);
    let t0 = Instant::now();
    let o = driver.wait_with_output().unwrap();
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    let events = assert_stopped(&o, &w, "implement");
    let n = events.len();
    assert_eq!(kinds(&events[n - 3..]), ["session.started", "step.interrupted", "driver.released"]);
    assert_eq!(events[n - 2]["data"]["reason"], "driver-stopped");
    assert_eq!(events[n - 2]["data"]["signal"], libc::SIGTERM);
    assert!(gone(events[n - 3]["data"]["pid"].as_i64().unwrap()), "the session leader is gone");
    assert!(becomes_gone(bg), "the session's background child is gone");
}

/// SIGHUP (a closed terminal) takes the SIGTERM path: the session's group
/// is stopped, the step closed `driver-stopped`, exit 130.
#[test]
fn n2_sighup_during_a_session() {
    let w = World::new("e2e-sighup-session", "[[tests]]\nrun = [\"true\"]\n");
    let child_pid = w.path("child.pid");
    w.write_env_file("env.sh", &format!("export FAKE_SLEEP=30\nexport FAKE_CHILD=\"{}\"\n", child_pid.display()));
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    wait_until("session.started", || w.log_now(&id).iter().any(|e| e["kind"] == "session.started").then_some(()));
    let bg: i64 = wait_until("the session's child", || std::fs::read_to_string(&child_pid).ok()?.trim().parse().ok());
    signal(driver.id(), libc::SIGHUP);
    let o = driver.wait_with_output().unwrap();
    let events = assert_stopped(&o, &w, "implement");
    let n = events.len();
    assert_eq!(kinds(&events[n - 3..]), ["session.started", "step.interrupted", "driver.released"]);
    assert_eq!(events[n - 2]["data"]["reason"], "driver-stopped");
    assert!(gone(events[n - 3]["data"]["pid"].as_i64().unwrap()), "the session leader is gone");
    assert!(becomes_gone(bg), "the session's background child is gone");
}

/// On Linux: a driver killed outright (SIGKILL, no handler runs) still
/// takes its session leader with it through the parent-death signal; the build is then
/// closed with `cancel-build`.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_driver_takes_its_session_leader_with_it() {
    let w = World::new("e2e-pdeathsig", "[[tests]]\nrun = [\"true\"]\n");
    w.write_env_file("env.sh", "export FAKE_SLEEP=30\n");
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let session =
        wait_until("session.started", || w.log_now(&id).into_iter().find(|e| e["kind"] == "session.started").map(|e| e["data"]["pid"].as_i64().unwrap()));
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    let leader_gone = becomes_gone(session);
    // The signal reaches the leader only: the fake runtime's foreground `sleep` stays in the
    // group (its id stays reserved while it lives), so end it here.
    // SAFETY: killpg on the group of the session this test started.
    unsafe { libc::killpg(session as libc::pid_t, libc::SIGKILL) };
    assert!(leader_gone, "the session leader ends with its driver");
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// On Linux: a gate gets the same parent-death signal as a session leader, so
/// a driver killed outright during a gate takes the gate with it.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_driver_takes_its_gate_with_it() {
    let w = World::new("e2e-gate-pdeathsig", "[[tests]]\nrun = [\"true\"]\n");
    let marker = w.path("gate.pid");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"echo $$ > '{}'; exec sleep 30\"]\n", marker.display()));
    w.script("default", &ok_session());
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let gate: i64 = wait_until("the gate", || std::fs::read_to_string(&marker).ok()?.trim().parse().ok());
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    let gate_gone = becomes_gone(gate);
    if !gate_gone {
        // SAFETY: kill(2) on the gate this test started.
        unsafe { libc::kill(gate as libc::pid_t, libc::SIGKILL) };
    }
    assert!(gate_gone, "the gate ends with its driver");
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

/// SIGINT while a gate runs stops the gate's group, closes the check step
/// `driver-stopped` without a gate record and exits 130.
#[test]
fn n2_sigint_during_a_gate() {
    let w = World::new("e2e-sig-gate", "[[tests]]\nrun = [\"true\"]\n");
    let marker = w.path("gate.pid");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"echo $$ > '{}'; exec sleep 30\"]\n", marker.display()));
    w.script("default", &ok_session());
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let gate: i64 = wait_until("the gate", || std::fs::read_to_string(&marker).ok()?.trim().parse().ok());
    signal(driver.id(), libc::SIGINT);
    let o = driver.wait_with_output().unwrap();
    let events = assert_stopped(&o, &w, "verify");
    let n = events.len();
    assert_eq!(kinds(&events[n - 3..]), ["step.opened", "step.interrupted", "driver.released"]);
    assert_eq!((events[n - 3]["data"]["block"].as_str(), events[n - 2]["data"]["reason"].as_str()), (Some("verify"), Some("driver-stopped")));
    assert!(!kinds(&events).contains(&"verify.recorded"));
    assert!(becomes_gone(gate), "the gate is gone");
}

/// A terminal Ctrl-C reaches the driver's whole process
/// group. One of the driver's own short git queries (the worktree state after a gate entry)
/// is running when SIGINT goes to the group; it is in its own group, so it finishes, and the
/// driver still exits 130 with the build released `interrupted`, not 1 with a git error.
#[test]
fn n2_sigint_to_the_driver_group_during_a_git_query() {
    let w = World::new("e2e-sig-git", "[[tests]]\nrun = [\"true\"]\n");
    let armed = w.path("git.armed");
    let slow = w.path("git.pid");
    // The gate arms the wrapper; the next git call (the driver's state after the entry)
    // records its pid and sleeps before running the real git.
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"touch '{}'\"]\n", armed.display()));
    w.script("default", &ok_session());
    let real_git = std::env::split_paths(&clean_path()).map(|d| d.join("git")).find(|p| p.is_file()).expect("git on PATH");
    let wrap = w.path("gitwrap");
    std::fs::create_dir_all(&wrap).unwrap();
    let script =
        format!("#!/bin/sh\nif rm '{}' 2>/dev/null; then echo $$ > '{}'; sleep 2; fi\nexec '{}' \"$@\"\n", armed.display(), slow.display(), real_git.display());
    std::fs::write(wrap.join("git"), script).unwrap();
    std::fs::set_permissions(wrap.join("git"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", wrap.display(), clean_path().to_string_lossy());
    let mut cmd = w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]);
    cmd.env("PATH", &path).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let driver = std::os::unix::process::CommandExt::process_group(&mut cmd, 0).spawn().unwrap();
    let git: i64 = wait_until("the slow git query", || std::fs::read_to_string(&slow).ok()?.trim().parse().ok());
    // SAFETY: killpg(2) on the process group this test created for the driver.
    assert_eq!(unsafe { libc::killpg(driver.id() as i32, libc::SIGINT) }, 0);
    let o = driver.wait_with_output().unwrap();
    let events = assert_stopped(&o, &w, "verify");
    assert!(!kinds(&events).contains(&"outcome.set"), "{:?}", kinds(&events));
    assert!(becomes_gone(git));
}

/// SIGTERM during the 4 s wait before the second spawn retry ends the wait
/// within its 100 ms poll; the step closes `driver-stopped` without a session.
#[test]
fn n2_sigterm_during_a_spawn_wait() {
    let w = World::new("e2e-sig-wait", "[[tests]]\nrun = [\"true\"]\n");
    w.runtime(false);
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let log = w.build(&id).join("steps/02-implement-a1/stderr.log");
    // After the second try fails the driver waits 4 s.
    wait_until("the second failed try", || std::fs::read_to_string(&log).ok().filter(|t| t.contains("(try 2 of 4)")).map(|_| ()));
    signal(driver.id(), libc::SIGTERM);
    let t0 = Instant::now();
    let o = driver.wait_with_output().unwrap();
    // Well under the 4 s wait, with room for a loaded machine.
    assert!(t0.elapsed() < Duration::from_millis(3500), "the wait polls the stop flag: {:?}", t0.elapsed());
    let events = without_script(&assert_stopped(&o, &w, "implement"));
    assert_eq!(kinds(&events), ["build.created", "driver.started", "step.opened", "step.result", "step.opened", "step.interrupted", "driver.released"]);
    assert_eq!(events[5]["data"]["reason"], "driver-stopped");
    assert!(!std::fs::read_to_string(&log).unwrap().contains("(try 3 of 4)"));
}

/// SIGTERM after the session's result was accepted, while the runtime still runs: the
/// session is stopped, nothing more closes the step, no next step opens, and the driver
/// releases `interrupted` (exit 130) with no step open.
#[test]
fn n2_sigterm_after_an_accepted_result() {
    let w = World::new("e2e-sig-between", "[[tests]]\nrun = [\"true\"]\n");
    w.write_env_file("env.sh", "export FAKE_SLEEP=30\n");
    w.script("default", &ok_session());
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    wait_until("the accepted result", || w.log_now(&id).iter().any(|e| e["kind"] == "step.result" && e["data"]["block"] == "implement").then_some(()));
    signal(driver.id(), libc::SIGTERM);
    let o = driver.wait_with_output().unwrap();
    let events = without_script(&assert_stopped(&o, &w, "implement"));
    assert_eq!(
        kinds(&events),
        ["build.created", "driver.started", "step.opened", "step.result", "step.opened", "session.started", "step.result", "driver.released"]
    );
    assert_eq!(events[6]["data"]["verdict"], "ok");
}

/// Test 9: one session ending without a result reruns the block as a new attempt.
#[test]
fn test_9_one_no_result_reruns_the_block() {
    let w = World::new("e2e-rerun", "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n");
    w.script("02-implement-a1", &initialize());
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert_like_golden(&events, "no-result-rerun");
    let rerun = events.iter().find(|e| e["kind"] == "step.interrupted").unwrap();
    assert_eq!((rerun["data"]["reason"].as_str(), rerun["data"]["exit"].as_i64()), (Some("no-result"), Some(0)));
    // The rerun's brief says an earlier attempt ended without an accepted change; the first
    // attempt's brief does not.
    let brief = |dir: &str| std::fs::read_to_string(w.build(&id).join("steps").join(dir).join("brief.md")).unwrap();
    let (first, second) = (brief("02-implement-a1"), brief("03-implement-a2"));
    assert!(!first.contains("An earlier attempt"), "{first}");
    let start = events.iter().find(|e| e["kind"] == "build.created").unwrap()["data"]["repos"][0]["base"].as_str().unwrap().to_string();
    let sentence = format!(
        "An earlier attempt of this step ended without an accepted change and may have left changes or commits: \
         check `git status` and `git log {start}..HEAD` before you start.\n"
    );
    assert!(second.contains(&format!("Start commit: {start}\n{sentence}")), "{second}");
}

/// Test 9: two in a row stop the build without an outcome (exit 1); it names the step folder.
#[test]
fn test_9_two_no_results_in_a_row_stop_the_build() {
    let w = World::new("e2e-twice", "[[tests]]\nrun = [\"true\"]\n");
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 1);
    assert_eq!((&v["outcome"], &v["question"]), (&serde_json::Value::Null, &serde_json::Value::Null));
    assert!(stderr(&o).contains("step implement ended twice in a row without a result; see steps/03-implement-a2"), "{}", stderr(&o));
    assert_like_golden(&w.log(&id), "no-result-stopped");
}

/// Test 9, driver exclusion: `cancel-build` is refused while the driver runs; after the
/// driver is killed with SIGKILL its session (which does not hold the lock) is still
/// alive, `cancel-build` succeeds and stops it. The runtime ignores SIGTERM here, so the
/// parent-death signal (Linux) does not end it first.
#[test]
fn test_9_cancel_is_refused_while_the_driver_runs_and_reaps_after_a_kill() {
    let w = World::new("e2e-exclusion", "[[tests]]\nrun = [\"true\"]\n");
    let child_pid = w.path("child.pid");
    w.write_env_file("env.sh", &format!("export FAKE_SLEEP=300\nexport FAKE_IGNORE_TERM=1\nexport FAKE_CHILD=\"{}\"\n", child_pid.display()));
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let session =
        wait_until("session.started", || w.log_now(&id).into_iter().find(|e| e["kind"] == "session.started").map(|e| e["data"]["pid"].as_i64().unwrap()));
    let bg: i64 = wait_until("the session's child", || std::fs::read_to_string(&child_pid).ok()?.trim().parse().ok());

    for json in [false, true] {
        let mut args = vec!["cancel-build", id.as_str()];
        if json {
            args.push("--json");
        }
        let o = w.run(&args);
        assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
        let msg = format!("a driver holds the build (pid {})", driver.id());
        if json {
            assert_eq!(serde_json::from_str::<Value>(&stdout(&o)).unwrap(), json!({"schema": 1, "error": msg, "exit": 2}));
        } else {
            assert_eq!(stderr(&o), format!("error: {msg}\n"));
        }
    }
    let shown = w.run(&["show-build", &id, "--json"]);
    assert_eq!(serde_json::from_str::<Value>(&stdout(&shown)).unwrap()["state"], "running");

    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    assert!(!gone(session) && !gone(bg), "the session outlives its driver");
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!((v["state"].as_str(), v["outcome"].as_str()), (Some("closed"), Some("cancelled")));
    assert!(becomes_gone(session), "the session leader is gone");
    assert!(becomes_gone(bg), "the session's background child is gone");
    let events = w.log(&id);
    let n = events.len();
    assert_eq!(kinds(&events[n - 2..]), ["step.interrupted", "outcome.set"]);
    assert_eq!(events[n - 2]["data"]["reason"], "cancelled");
}

/// End to end: the session gets the environment file's variables and
/// the shell caps; the gate gets the file's variables but none of its `LANEFACTORY_*`
/// names; the file's `PATH` replaces the driver's in both; no value reaches a build file.
#[test]
fn n7_the_environment_file_reaches_sessions_and_gates_but_no_build_file() {
    const SECRET: &str = "s3cr3t-value-7f1c";
    let w = World::new("e2e-env", "[[tests]]\nrun = [\"true\"]\n");
    let gate_env = w.path("gate.env");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"env > '{}'\"]\n", gate_env.display()));
    let rec = w.path("rec");
    std::fs::create_dir_all(&rec).unwrap();
    let file_path = format!("{}:{}", w.path("bin").display(), clean_path().to_string_lossy());
    w.write_env_file(
        "env.sh",
        &format!(
            "export PATH=\"{file_path}\"\nexport LF_TEST_SECRET={SECRET}\nexport LANEFACTORY_HOME=/elsewhere\n\
             export BASH_MAX_TIMEOUT_MS=5\nexport FAKE_RECORD=\"{}\"\n",
            rec.display()
        ),
    );
    w.script("default", &ok_session());
    let marker_path = format!("{}:/lanefactory-driver-path-marker", clean_path().to_string_lossy());
    let o = w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]).env("PATH", &marker_path).output().unwrap();
    let (id, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");

    let vars = |text: &str| -> Vec<(String, String)> { text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let get = |vs: &[(String, String)], k: &str| vs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let session = vars(&std::fs::read_to_string(rec.join("env")).unwrap());
    assert_eq!(get(&session, "LF_TEST_SECRET").as_deref(), Some(SECRET));
    assert_eq!(get(&session, "PATH"), Some(file_path.clone()));
    assert_eq!(get(&session, "BASH_DEFAULT_TIMEOUT_MS").as_deref(), Some("200000"));
    assert_eq!(get(&session, "BASH_MAX_TIMEOUT_MS").as_deref(), Some("200000"), "the driver's cap wins");
    assert_eq!(get(&session, "LANEFACTORY_HOME"), None);
    let gate = vars(&std::fs::read_to_string(&gate_env).unwrap());
    assert_eq!(get(&gate, "LF_TEST_SECRET").as_deref(), Some(SECRET));
    assert_eq!(get(&gate, "PATH"), Some(file_path));
    assert_eq!(get(&gate, "LANEFACTORY_HOME"), None);
    assert_eq!(get(&gate, "LANEFACTORY_BUILD"), Some(id.clone()));

    // No file under the state root holds the value.
    let mut stack = vec![w.root()];
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                files += 1;
                assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{} holds the value", p.display());
            }
        }
    }
    assert!(files > 20, "{files} files checked");
}

/// What the environment file exports with the driver's own value reaches a Claude Code
/// session and a test command; a driver variable it does not name reaches no session.
#[test]
fn n7_an_export_with_the_drivers_own_value_reaches_the_session() {
    let w = World::new("e2e-env-same", "[[tests]]\nrun = [\"true\"]\n");
    let gate_env = w.path("gate.env");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"-c\", \"env > '{}'\"]\n", gate_env.display()));
    let rec = w.path("rec");
    std::fs::create_dir_all(&rec).unwrap();
    w.write_env_file("env.sh", &format!("export FAKE_RECORD=\"{}\"\nexport XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/elsewhere}}\"\n", rec.display()));
    w.script("default", &ok_session());
    let mut c = w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]);
    let o = c.env("XDG_RUNTIME_DIR", "/run/lf-probe").env("XDG_DATA_HOME", "/lf-unnamed").output().unwrap();
    let (_, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    assert!(!stderr(&o).contains("second sourcing"), "{}", stderr(&o));
    let session = std::fs::read_to_string(rec.join("env")).unwrap();
    assert!(session.lines().any(|l| l == "XDG_RUNTIME_DIR=/run/lf-probe"), "{session}");
    assert!(!session.contains("XDG_DATA_HOME") && !session.contains("/lf-unnamed"), "{session}");
    let gate = std::fs::read_to_string(&gate_env).unwrap();
    assert!(gate.lines().any(|l| l == "XDG_RUNTIME_DIR=/run/lf-probe"), "{gate}");
}

/// A file that fails only when it is sourced the second time does not fail the build: one
/// line on stderr says so, without the value or the file's output.
#[test]
fn n7_a_failed_second_sourcing_is_a_warning() {
    let w = World::new("e2e-env-second", "[[tests]]\nrun = [\"true\"]\n");
    let (rec, runs) = (w.path("rec"), w.path("runs"));
    std::fs::create_dir_all(&rec).unwrap();
    w.write_env_file(
        "env.sh",
        &format!(
            "export FAKE_RECORD=\"{}\"\nexport XDG_RUNTIME_DIR\necho \"dir $XDG_RUNTIME_DIR\" >&2\n\
             echo run >> \"{runs}\"\n[ \"$(wc -l < \"{runs}\")\" -lt 2 ]\n",
            rec.display(),
            runs = runs.display()
        ),
    );
    w.script("default", &ok_session());
    let o = w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]).env("XDG_RUNTIME_DIR", "/run/lf-probe").output().unwrap();
    let (_, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    let err = stderr(&o);
    let warned: Vec<&str> = err.lines().filter(|l| l.contains("second sourcing")).collect();
    assert_eq!(warned.len(), 1, "{err}");
    assert!(warned[0].contains(w.path("env.sh").to_str().unwrap()) && warned[0].contains("exit status: 1"), "{err}");
    assert!(!err.contains("/run/lf-probe"), "{err}");
    let session = std::fs::read_to_string(rec.join("env")).unwrap();
    assert!(!session.contains("XDG_RUNTIME_DIR"), "the first sourcing's result: {session}");
}

/// A file that fails when it is first sourced fails `setup`. The recorded reason and stderr
/// name the file and the status, never a value or what the file printed.
#[test]
fn n7_a_failed_first_sourcing_shows_no_value() {
    const SECRET: &str = "s3cr3t-value-91be";
    let w = World::new("e2e-env-first", "[[tests]]\nrun = [\"true\"]\n");
    w.write_env_file("env.sh", &format!("export TOKEN={SECRET}\necho \"printed $TOKEN\" >&2\necho \"$TOKEN\"\nfalse\n"));
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let id = w.build_dirs().remove(0);
    let want = format!("sourcing env_file {} failed (exit status: 1)", w.path("env.sh").display());
    let log = w.log(&id);
    let reasons: Vec<&str> = log.iter().filter_map(|e| e["data"]["reason"].as_str()).collect();
    assert!(reasons.contains(&want.as_str()), "{log:?}");
    let err = stderr(&o);
    assert!(err.contains(&want), "{err}");
    for text in [err, stdout(&o), std::fs::read_to_string(w.build(&id).join("events.jsonl")).unwrap()] {
        assert!(!text.contains(SECRET) && !text.contains("printed"), "{text}");
    }
}

/// Test 11, exit 1 after the build exists: a session that breaks the log leaves the driver
/// with a log error; it prints the error object after the id line.
#[test]
fn test_11_a_log_error_after_build_created_exits_1() {
    let w = World::new("e2e-logerror", "[[tests]]\nrun = [\"true\"]\n");
    let mut s = initialize();
    s.push("!printf 'not json\\n' >> \"../../builds/$(basename \"$PWD\")/events.jsonl\"".into());
    w.script("default", &s);
    let o = w.run(&["start-build", "Add retry", "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let out = stdout(&o);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert_eq!(w.build_dirs(), [lines[0]]);
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((v["schema"].as_i64(), v["exit"].as_i64()), (Some(1), Some(1)));
    assert!(v["error"].as_str().unwrap().contains("corrupt"), "{v}");
    // Without --json the error goes to stderr as one line.
    let w = World::new("e2e-logerror-plain", "[[tests]]\nrun = [\"true\"]\n");
    w.script("default", &s);
    let o = w.run(&["start-build", "Add retry"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(stdout(&o).lines().count(), 1, "only the id line");
    assert!(stderr(&o).lines().any(|l| l.starts_with("error: ") && l.contains("corrupt")), "{}", stderr(&o));
}
