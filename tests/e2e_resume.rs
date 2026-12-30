//! `resume-build` end to end (M2 contract section 10, test 8; M2 task 5) with the fake runtime: answers after a blocked implement and a blocked
//! design (the new session's brief carries `# Answers`, and `# Draft` for the design);
//! continuing after an interrupt, after `spawn-failed` and after a killed driver (the
//! orphan step closed `driver-lost`); the stop routine on the newest recorded session (a
//! TERM-ignoring runtime, an accepted result with a live process, a process that outlives
//! the routine); the log prefixes around the record step, `outcome.set` and the reopen;
//! two concurrent resumes; the resume loader (another current directory, an edited
//! profile, primer and environment file, a missing definition, a build stopped during
//! setup); every refusal, with nothing written; and a build stopped at
//! the time limit continued by plain `resume-build` with the work its session left, while
//! a build out of attempts stays ended.

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::world::*;
use common::{commit_file, git};
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";

fn resume(w: &World, args: &[&str]) -> std::process::Output {
    let mut all = vec!["resume-build"];
    all.extend_from_slice(args);
    w.run(&all)
}

/// A refusal: exit 2, the message on stderr, nothing on stdout.
fn refused(o: &std::process::Output, text: &str) {
    assert_eq!(o.status.code(), Some(2), "stdout {}\nstderr {}", stdout(o), stderr(o));
    assert_eq!(stdout(o), "");
    assert!(stderr(o).contains(text), "want {text:?} in {}", stderr(o));
}

fn events_bytes(w: &World, id: &str) -> Vec<u8> {
    std::fs::read(w.build(id).join("events.jsonl")).unwrap()
}

fn brief(w: &World, id: &str, step: &str) -> String {
    std::fs::read_to_string(w.build(id).join("steps").join(step).join("brief.md")).unwrap()
}

fn opened(events: &[Value]) -> Vec<String> {
    events.iter().filter(|e| e["kind"] == "step.opened").map(|e| format!("{}-a{}", e["data"]["block"].as_str().unwrap(), e["data"]["attempt"])).collect()
}

/// The events from the last `reopened` on, without those of usage and of the script's start.
fn from_reopen(events: &[Value]) -> Vec<Value> {
    let at = events.iter().rposition(|e| e["kind"] == "reopened").expect("a reopened event");
    without_script(&events[at..]).into_iter().filter(|e| e["kind"] != "usage").collect()
}

/// A session that reads its brief and reports `blocked` with `question`.
fn blocked_session(question: &str) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": question})));
    s
}

/// The driver's environment of an in-process run.
fn vars(w: &World) -> Vec<(OsString, OsString)> {
    vec![("PATH".into(), clean_path()), ("HOME".into(), w.path("home").into()), ("LANEFACTORY_HOME".into(), w.root().into())]
}

/// `driver::resume` in this process with the processes and stop times given: (exit code,
/// stdout).
fn resume_in_process(w: &World, args: lanefactory::cli::ResumeArgs, procs: &dyn lanefactory::cancel::ProcessControl, grace: Duration) -> (i32, String) {
    let vars = vars(w);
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
        command: vec!["lanefactory".into(), "resume-build".into()],
        times: lanefactory::driver::TIMES,
        merge_faults: &lanefactory::merge::no_faults,
        dies: None,
    };
    let stopper = lanefactory::driver::Stopper { procs, times: lanefactory::cancel::StopTimes { grace, poll: Duration::from_millis(20) } };
    let mut out = Vec::new();
    let code = lanefactory::driver::resume(&args, &deps, &stopper, &AtomicBool::new(false), &mut out);
    (code, String::from_utf8(out).unwrap())
}

fn args(build: &str, answer: Option<&str>) -> lanefactory::cli::ResumeArgs {
    lanefactory::cli::ResumeArgs {
        build: Some(build.to_string()),
        answer: answer.map(|a| lanefactory::cli::AnswerSource::Text(a.to_string())),
        max_sessions: None,
        json: true,
        ..Default::default()
    }
}

fn id_and_final(out: &str) -> (String, Value) {
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    (lines[0].to_string(), serde_json::from_str(lines[1]).unwrap())
}

/// A skeleton build whose implement session asks a question: blocked, exit 3.
fn blocked_build(w: &World) -> String {
    w.script("default", &blocked_session("Go on?"));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id} --answer \"…\"")]));
    id
}

#[test]
fn an_answer_after_a_blocked_implement_reopens_it_with_the_answer_in_its_brief() {
    let w = World::new("resume-answer-implement", TESTS);
    w.script("02-implement-a1", &blocked_session("Which file holds the retry count?"));
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(v["question"], "Which file holds the retry count?");
    let human = w.run(&["show-build", &id]);
    assert!(stdout(&human).ends_with(&format!("next: lanefactory resume-build {id} --answer \"…\"\n")), "{}", stdout(&human));
    let before = events_bytes(&w, &id);

    // Without the answer it is refused, naming the exact command.
    refused(&resume(&w, &[&id]), &format!("waits for an answer (Which file holds the retry count?); run lanefactory resume-build {id} --answer \"…\""));
    assert_eq!(events_bytes(&w, &id), before);

    let (rid, v) = finished(&resume(&w, &[&id, "--answer", "  retry.txt  ", "--json"]), 0);
    assert_eq!(rid, id);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    assert_eq!(v["next"], json!([format!("git merge lanefactory/{id}")]));
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "record-a1", "implement-a2", "verify-a1", "record-a2"]);
    let tail = from_reopen(&events);
    assert_eq!(tail[0]["data"], json!({"reason": "answer", "block": "implement", "answer": "retry.txt", "after": "blocked"}));
    assert_eq!(kinds(&tail)[..3], ["reopened", "driver.started", "step.opened"]);
    assert_eq!(tail[2]["data"]["attempt"], 2);
    let b = brief(&w, &id, "04-implement-a2");
    assert!(b.contains("# Answers\n"), "{b}");
    assert!(b.contains("Which file holds the retry count?") && b.contains("retry.txt"), "{b}");
    // A `blocked` change step may have left work behind.
    assert!(b.contains("An earlier attempt of this step ended without an accepted change"), "{b}");
    // An ended build is not resumed.
    refused(&resume(&w, &[&id]), &format!("build {id} ended pass"));
    refused(&resume(&w, &[]), "no stopped or blocked build for this repository");
}

#[test]
fn an_answer_after_a_blocked_design_carries_the_answers_and_the_draft_in_the_feature_lane_by_default() {
    let w = World::new("resume-answer-design", TESTS);
    // A profile without `lane`: the feature lane is the default.
    commit_file(&w.repo(), ".lanefactory/profile.toml", &format!("schema = 1\nenv_file = \"{}\"\n{TESTS}", w.path("env.sh").display()));
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    design.push(format!("!mkdir -p .lanefactory && printf '%s\\n' '## Problem' 'Half done.' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": "Which port?"})));
    w.script("02-design-a1", &design);
    let note = [
        "## Problem",
        "Requests fail.",
        "",
        "## Approach",
        "Retry.",
        "",
        "## Files",
        "- README",
        "- retry.txt (new)",
        "",
        "## Acceptance",
        "- tried three times",
        "",
        "## Out of scope",
        "Backoff.",
    ];
    let quoted: Vec<String> = note.iter().map(|l| format!("'{l}'")).collect();
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    design.push(format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {DRAFT_PATH}", quoted.join(" ")));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("04-design-a2", &design);
    let mut review = initialize();
    review.push(call(1, "brief", json!({})));
    review.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": []})));
    w.script("07-review-a1", &review);
    w.script("default", &ok_session());

    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!((v["lane"].as_str(), v["question"].as_str()), (Some("feature"), Some("Which port?")));
    let answer = w.path("answer.txt");
    std::fs::write(&answer, "Port 8080.\n").unwrap();
    let (_, v) = finished(&resume(&w, &["--answer-file", answer.to_str().unwrap(), "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "design-a1", "record-a1", "design-a2", "implement-a1", "verify-a1", "review-a1", "record-a2"]);
    assert_eq!(from_reopen(&events)[0]["data"]["answer"], "Port 8080.");
    let b = brief(&w, &id, "04-design-a2");
    let heads: Vec<&str> = b.lines().filter(|l| l.starts_with("# ")).collect();
    assert!(heads.contains(&"# Answers") && heads.iter().any(|h| h.starts_with("# Draft")), "{heads:?}");
    assert!(b.contains("Which port?") && b.contains("Port 8080.") && b.contains("Half done."), "{b}");
    // Later steps carry the answers too.
    assert!(brief(&w, &id, "05-implement-a1").contains("Port 8080."));
}

#[test]
fn continue_after_an_interrupt_reruns_the_step_and_a_second_interrupt_continues_again() {
    let w = World::new("resume-interrupt", TESTS);
    w.write_env_file("env.sh", "export FAKE_SLEEP=30\n");
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    wait_until("session.started", || w.log_now(&id).iter().any(|e| e["kind"] == "session.started").then_some(()));
    signal(driver.id(), libc::SIGTERM);
    let (_, v) = finished(&driver.wait_with_output().unwrap(), 130);
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));
    refused(&resume(&w, &[&id, "--answer", "x"]), &format!("has no question to answer (no outcome is set); run lanefactory resume-build {id}"));

    // The first resume is interrupted too (exit 130).
    let mut cmd = w.cmd(&w.repo(), &["resume-build", &id, "--json"]);
    let child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    wait_until("the second session", || (w.log_now(&id).iter().filter(|e| e["kind"] == "session.started").count() == 2).then_some(()));
    signal(child.id(), libc::SIGTERM);
    let (_, v) = finished(&child.wait_with_output().unwrap(), 130);
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));

    // The environment file is sourced again: without the sleep the next session commits.
    w.write_env_file("env.sh", "");
    w.script("default", &ok_session());
    let (_, v) = finished(&resume(&w, &["--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "implement-a2", "implement-a3", "verify-a1", "record-a1"]);
    let reopens: Vec<&Value> = events.iter().filter(|e| e["kind"] == "reopened").map(|e| &e["data"]).collect();
    assert_eq!(reopens, [&json!({"reason": "retry", "block": "implement", "answer": null, "after": null}); 2]);
    let interrupted: Vec<&str> = events.iter().filter(|e| e["kind"] == "step.interrupted").map(|e| e["data"]["reason"].as_str().unwrap()).collect();
    assert_eq!(interrupted, ["driver-stopped", "driver-stopped"]);
    // The rerun's brief asks for `git status` first.
    for step in ["03-implement-a2", "04-implement-a3"] {
        assert!(brief(&w, &id, step).contains("An earlier attempt of this step ended without an accepted change"), "{step}");
    }
}

/// A log from before the commit was in it has the bare version: it is shown as it is, and a resume
/// names the lanefactory that goes on.
#[test]
fn a_resume_by_another_lanefactory_is_named() {
    let w = World::new("resume-tool", TESTS);
    let id = blocked_build(&w);
    let log = w.build(&id).join("events.jsonl");
    let text = std::fs::read_to_string(&log).unwrap();
    let version = stdout(&w.run(&["--version"]));
    let tool = version.trim_end().strip_prefix("lanefactory ").unwrap();
    let old = env!("CARGO_PKG_VERSION");
    let aged = text.replacen(&format!("\"tool\":\"{tool}\""), &format!("\"tool\":\"{old}\""), 1);
    assert_ne!(aged, text);
    std::fs::write(&log, &aged).unwrap();
    let first = |w: &World| stdout(&w.run(&["show-build", &id])).lines().next().unwrap().to_string();
    assert_eq!(first(&w), format!("lanefactory: {old}"));
    assert_eq!((&show(&w, &id)["tool"], &show(&w, &id)["resumed_with"]), (&json!(old), &json!([])));

    w.script("default", &ok_session());
    finished(&resume(&w, &[&id, "--answer", "yes", "--json"]), 0);
    assert!(events_bytes(&w, &id).starts_with(aged.as_bytes()), "what was in the log stays");
    let events = w.log(&id);
    let started: Vec<_> = events.iter().filter(|e| e["kind"] == "driver.started").map(|e| e["data"].get("tool").cloned()).collect();
    assert_eq!(started, [None, Some(json!(tool))]);
    assert_eq!(first(&w), format!("lanefactory: {old}; resumed with {tool}"));
    assert_eq!((&show(&w, &id)["tool"], &show(&w, &id)["resumed_with"]), (&json!(old), &json!([tool])));
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains(&format!("\n- lanefactory: {old}; resumed with {tool}\n")), "{handoff}");
}

#[test]
fn continue_after_spawn_failed() {
    let w = World::new("resume-spawnfail", TESTS);
    w.script("default", &ok_session());
    w.runtime(false);
    let vars = vars(&w);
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
        command: vec![],
        times: lanefactory::driver::Times { spawn_waits: [Duration::ZERO; 3], ..lanefactory::driver::TIMES },
        merge_faults: &lanefactory::merge::no_faults,
        dies: None,
    };
    let start = lanefactory::cli::StartArgs {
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
    assert_eq!(lanefactory::driver::start(&start, &deps, &AtomicBool::new(false), &mut out), 1);
    let (id, v) = id_and_final(&String::from_utf8(out).unwrap());
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));
    // A resume that cannot start it either ends with the same final line.
    let (code, out) = w.resume_here(&id, None, |d| d.times.spawn_waits = [Duration::ZERO; 3]);
    assert_eq!((code, id_and_final(&out)), (1, (id.clone(), v)));
    let log = w.log(&id);
    let [.., stop, released] = &log[..] else { panic!("{log:?}") };
    assert_eq!((stop["kind"].as_str(), &released["data"]["reason"]), (Some("script.stopped"), &json!("error")));
    w.runtime(true);
    let (_, v) = finished(&resume(&w, &[&id, "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "implement-a2", "implement-a3", "verify-a1", "record-a1"]);
    assert_eq!(from_reopen(&events)[0]["data"], json!({"reason": "retry", "block": "implement", "answer": null, "after": null}));
    assert!(brief(&w, &id, "04-implement-a3").contains("An earlier attempt of this step ended without an accepted change"));
}

/// With a TERM-ignoring runtime: the driver is killed outright while its
/// session runs; the parent-death TERM is ignored, so the session outlives its driver.
/// `resume-build` closes the orphan step `driver-lost`, stops the session (TERM, grace,
/// KILL) and continues.
#[test]
fn continue_after_a_killed_driver_closes_the_orphan_step_and_stops_a_term_ignoring_session() {
    let w = World::new("resume-killed", TESTS);
    let child_pid = w.path("child.pid");
    w.write_env_file("env.sh", &format!("export FAKE_SLEEP=300\nexport FAKE_IGNORE_TERM=1\nexport FAKE_CHILD=\"{}\"\n", child_pid.display()));
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let session =
        wait_until("session.started", || w.log_now(&id).into_iter().find(|e| e["kind"] == "session.started").map(|e| e["data"]["pid"].as_i64().unwrap()));
    let bg: i64 = wait_until("the session's child", || std::fs::read_to_string(&child_pid).ok()?.trim().parse().ok());
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!gone(session), "the session outlives its driver");
    let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(shown["next"], json!([format!("lanefactory resume-build {id}")]));

    w.write_env_file("env.sh", "");
    w.script("default", &ok_session());
    let (code, out) = resume_in_process(&w, args(&id, None), &lanefactory::cancel::RealProcesses, Duration::from_millis(300));
    assert_eq!(code, 0, "{out}");
    assert!(becomes_gone(session) && becomes_gone(bg), "the session's group is gone");
    let events = w.log(&id);
    let tail = from_reopen(&events);
    let before: Vec<&Value> = events.iter().filter(|e| e["kind"] == "step.interrupted").collect();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["data"], json!({"block": "implement", "attempt": 1, "reason": "driver-lost", "exit": null, "signal": null}));
    let at = events.iter().position(|e| e["kind"] == "step.interrupted").unwrap();
    assert_eq!(events[at + 1]["kind"], "reopened", "driver-lost and reopened are one append");
    assert_eq!(tail[0]["data"]["block"], "implement");
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "implement-a2", "verify-a1", "record-a1"]);
}

/// The runtime is still alive after its result was accepted (its step is
/// closed); the stop routine still applies to it before the build continues.
#[test]
fn an_accepted_result_with_a_live_session_is_stopped_before_the_build_continues() {
    let w = World::new("resume-live-after-result", TESTS);
    w.write_env_file("env.sh", "export FAKE_SLEEP=300\nexport FAKE_IGNORE_TERM=1\n");
    w.script("default", &ok_session());
    let mut driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    wait_until("the accepted result", || w.log_now(&id).iter().any(|e| e["kind"] == "step.result" && e["data"]["block"] == "implement").then_some(()));
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    let session = w.log(&id).into_iter().find(|e| e["kind"] == "session.started").unwrap()["data"]["pid"].as_i64().unwrap();
    assert!(!gone(session));
    w.write_env_file("env.sh", "");
    let (code, out) = resume_in_process(&w, args(&id, None), &lanefactory::cancel::RealProcesses, Duration::from_millis(300));
    assert_eq!(code, 0, "{out}");
    assert!(becomes_gone(session));
    let events = w.log(&id);
    assert!(!kinds(&events).contains(&"step.interrupted"), "no step was open");
    assert_eq!(from_reopen(&events)[0]["data"]["block"], "implement", "the newest step: the script says what is next");
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "verify-a1", "record-a1"]);
}

/// The leader's identity as recorded, whatever is signalled (a process that outlives TERM
/// and KILL, as one that is not ours to signal would).
struct Immortal(String);

impl lanefactory::cancel::ProcessControl for Immortal {
    fn start_time(&self, _pid: u32) -> Option<String> {
        Some(self.0.clone())
    }
    fn signal_group(&self, _pgid: u32, _sig: i32) -> std::io::Result<()> {
        Ok(())
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

#[test]
fn a_session_alive_after_the_stop_routine_refuses_the_resume() {
    let w = World::new("resume-immortal", TESTS);
    let id = blocked_build(&w);
    let before = events_bytes(&w, &id);
    let started = w.log(&id).into_iter().rev().find(|e| e["kind"] == "session.started").unwrap()["data"]["started"].as_str().unwrap().to_string();
    let (code, out) = resume_in_process(&w, args(&id, Some("go on")), &Immortal(started), Duration::from_millis(100));
    assert_eq!(code, 2, "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(v["error"].as_str().unwrap().contains("is still running after TERM and KILL"), "{v}");
    assert_eq!(events_bytes(&w, &id), before);
}

/// The prefixes of a blocked build's log around the record step and
/// `outcome.set`; each is continued (no answer) to the same blocked outcome.
#[test]
fn every_log_prefix_around_the_record_step_and_the_outcome_continues_to_the_outcome() {
    let w = World::new("resume-prefixes", TESTS);
    let id = blocked_build(&w);
    let text = String::from_utf8(events_bytes(&w, &id)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let kind_at = |i: usize| serde_json::from_str::<Value>(lines[i]).unwrap()["kind"].as_str().unwrap().to_string();
    let record_open = lines.iter().rposition(|l| l.contains("\"kind\":\"step.opened\"")).unwrap();
    let set = lines.iter().position(|l| l.contains("\"kind\":\"outcome.set\"")).unwrap();
    assert_eq!((kind_at(record_open + 1), kind_at(set - 1)), ("step.result".into(), "step.result".into()));
    // (prefix length, whether the record step is left open, whether it closed)
    for (n, open, closed) in [(record_open, false, false), (record_open + 1, true, false), (set, false, true)] {
        let prefix: String = lines[..n].iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(w.build(&id).join("events.jsonl"), &prefix).unwrap();
        refused(&resume(&w, &[&id, "--answer", "x"]), "has no question to answer");
        let (_, v) = finished(&resume(&w, &[&id, "--json"]), 3);
        assert_eq!(v["question"], "Go on?");
        let events = w.log(&id);
        let got = kinds(&events[n..]);
        let mut want = vec![];
        if open {
            want.push("step.interrupted");
        }
        want.extend(["reopened", "driver.started"]);
        if !closed {
            want.extend(["step.opened", "step.result"]);
        }
        want.extend(["outcome.set", "driver.released"]);
        assert_eq!(got, want, "prefix {n}");
        let block = if n == record_open { "implement" } else { "record" };
        assert_eq!(events[n + usize::from(open)]["data"], json!({"reason": "retry", "block": block, "answer": null, "after": null}));
    }
}

#[test]
fn two_concurrent_resumes_one_runs_the_other_is_refused() {
    let w = World::new("resume-concurrent", TESTS);
    let id = blocked_build(&w);
    // The answered session holds the build until the release file exists, which is
    // written only once one resume has exited (no race with a sleep).
    let release = w.path("release");
    w.write_env_file("env.sh", &format!("export FAKE_WAIT_FOR=\"{}\"\n", release.display()));
    w.script("default", &ok_session());
    let spawn = || {
        w.cmd(&w.repo(), &["resume-build", &id, "--answer", "go"]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    };
    let (mut a, mut b) = (spawn(), spawn());
    wait_until("one resume to exit", || (a.try_wait().unwrap().is_some() || b.try_wait().unwrap().is_some()).then_some(()));
    std::fs::write(&release, "").unwrap();
    let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
    let mut codes = [a.status.code(), b.status.code()];
    codes.sort();
    assert_eq!(codes, [Some(0), Some(2)], "{} / {}", stderr(&a), stderr(&b));
    let loser = if a.status.code() == Some(2) { &a } else { &b };
    assert!(stderr(loser).contains("a driver holds the build"), "{}", stderr(loser));
    assert_eq!(kinds(&w.log(&id)).iter().filter(|k| **k == "reopened").count(), 1);
}

/// The loader rebuilds the build from what it recorded. The resume runs from
/// outside the repository, after the profile and primer changed on the target branch:
/// the frozen profile and the recorded definition are used. A missing definition is a refusal
/// with nothing written; a broken environment file stops the build, which can be resumed.
#[test]
fn the_loader_uses_the_recorded_build_and_refuses_what_it_cannot_rebuild() {
    let w = World::new("resume-loader", TESTS);
    let id = blocked_build(&w);
    let definition = w.log(&id).into_iter().find(|e| e["kind"] == "session.started").unwrap()["data"]["definition"].clone();
    // A profile whose tests always fail, and a primer, on the target branch.
    w.commit_tests("[[tests]]\nrun = [\"false\"]\n");
    commit_file(&w.repo(), ".lanefactory/primer.md", "Run the tests with make.\n");
    w.script("default", &ok_session());
    let before = events_bytes(&w, &id);

    let defs = w.root().join("definitions");
    let key = definition.as_str().unwrap();
    std::fs::rename(defs.join(key), defs.join("moved")).unwrap();
    refused(&resume(&w, &[&id, "--answer", "go on"]), "the definition of class worker is missing");
    assert_eq!(events_bytes(&w, &id), before);
    std::fs::rename(defs.join("moved"), defs.join(key)).unwrap();

    let elsewhere = w.path("home");
    w.write_env_file("env.sh", "exit 3\n");
    let o = w.cmd(&elsewhere, &["resume-build", &id, "--answer", "go on", "--json"]).output().unwrap();
    assert!(stopped(&o).1.contains("env.sh failed"), "{}", stdout(&o));
    w.write_env_file("env.sh", "");
    let o = w.cmd(&elsewhere, &["resume-build", &id, "--json"]).output().unwrap();
    let (_, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass", "the frozen profile's tests ran");
    let events = w.log(&id);
    let defs: Vec<&Value> = events.iter().filter(|e| e["kind"] == "session.started").map(|e| &e["data"]["definition"]).collect();
    assert_eq!(defs.len(), 2);
    assert!(defs.iter().all(|d| **d == definition), "the recorded definition, not one with the new primer");
}

/// Setup is run again.
#[test]
fn a_build_stopped_during_setup_runs_setup_again() {
    let w = World::new("resume-setup", TESTS);
    let id = blocked_build(&w);
    let text = String::from_utf8(events_bytes(&w, &id)).unwrap();
    let prefix: String = text.lines().take(3).map(|l| format!("{l}\n")).collect();
    assert!(prefix.lines().last().unwrap().contains("\"block\":\"setup\""), "{prefix}");
    std::fs::write(w.build(&id).join("events.jsonl"), &prefix).unwrap();
    let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(shown["next"], json!([format!("lanefactory resume-build {id}")]));
    let (_, v) = finished(&resume(&w, &[&id, "--json"]), 3);
    assert_eq!(v["question"], "Go on?");
    assert_eq!(opened(&w.log(&id)), ["setup-a1", "setup-a2", "implement-a1", "record-a1"]);
}

#[test]
fn every_refusal_writes_nothing() {
    let w = World::new("resume-refusals", TESTS);
    // Usage, before any build is looked at.
    for (a, text) in [
        (vec!["--answer", "a", "--answer-file", "f"], "give one --answer or --answer-file"),
        (vec!["--answer", "   "], "the answer is empty"),
        (vec!["a", "b"], "takes at most one BUILD"),
        (vec!["--force"], "unknown option --force"),
    ] {
        let o = resume(&w, &a);
        assert_eq!(o.status.code(), Some(2), "{a:?}");
        assert!(stderr(&o).contains(text), "{a:?}: {}", stderr(&o));
    }
    let long = "é".repeat(2001);
    let o = resume(&w, &["--answer", &long, "--json"]);
    let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
    assert_eq!(v, json!({"schema": 1, "error": "the answer has 2001 characters, more than the limit of 2000", "exit": 2}));
    assert_eq!(o.status.code(), Some(2));
    refused(&resume(&w, &[]), "no stopped or blocked build for this repository");
    refused(&resume(&w, &["nope"]), "no such build nope");

    let id = blocked_build(&w);
    let before = events_bytes(&w, &id);
    let file = w.path("long.txt");
    std::fs::write(&file, "x".repeat(2001)).unwrap();
    refused(&resume(&w, &[&id, "--answer-file", file.to_str().unwrap()]), "more than the limit of 2000");
    refused(&resume(&w, &[&id, "--answer-file", "missing.txt"]), "cannot read the answer file");
    assert_eq!(events_bytes(&w, &id), before);

    // A second blocked build: the default needs a name.
    let second = blocked_build(&w);
    refused(
        &resume(&w, &["--answer", "a"]),
        &format!("several stopped or blocked builds for this repository ({}); name one", {
            let mut ids = [id.clone(), second.clone()];
            ids.sort();
            ids.join(", ")
        }),
    );
    // A cancelled build.
    assert_eq!(w.run(&["cancel-build", &second]).status.code(), Some(0));
    let cancelled = events_bytes(&w, &second);
    refused(&resume(&w, &[&second, "--answer", "a"]), &format!("build {second} ended cancelled"));
    assert_eq!(events_bytes(&w, &second), cancelled);

    // A target branch that is gone.
    git(&w.repo(), &["branch", "other"]);
    let (third, _) = finished(&w.run(&["start-build", "Add retry", "--target", "other", "--json"]), 3);
    git(&w.repo(), &["branch", "-D", "other"]);
    let third_before = events_bytes(&w, &third);
    refused(&resume(&w, &[&third, "--answer", "a"]), "the target branch other is gone");
    assert_eq!(events_bytes(&w, &third), third_before);
    assert_eq!(events_bytes(&w, &id), before);
}

const NOTE: &[&str] = &[
    "## Problem",
    "Requests fail.",
    "",
    "## Approach",
    "Retry.",
    "",
    "## Files",
    "- README",
    "- retry.txt (new)",
    "",
    "## Acceptance",
    "- tried three times",
    "",
    "## Out of scope",
    "Backoff.",
];

/// A design session that writes the note and reports `ok`.
fn design_session() -> Vec<String> {
    let quoted: Vec<String> = NOTE.iter().map(|l| format!("'{l}'")).collect();
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {DRAFT_PATH}", quoted.join(" ")));
    s.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    s
}

/// A review session that reports `ok` with `findings` (rejected with a blocking one).
fn review_session(findings: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": findings})));
    s
}

fn blocking(text: &str) -> Value {
    json!({"severity": "blocking", "text": text, "where": "retry.txt:1"})
}

/// A feature-lane world: the design session scripted, every other session committing.
fn feature_world(tag: &str) -> World {
    let w = World::new(tag, TESTS);
    w.script("02-design-a1", &design_session());
    w.script("default", &ok_session());
    w
}

fn start_feature(w: &World) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", "feature", "--json"])
}

fn result_of<'a>(events: &'a [Value], block: &str, attempt: u64) -> &'a Value {
    events
        .iter()
        .find(|e| e["kind"] == "step.result" && e["data"]["block"] == block && e["data"]["attempt"] == attempt)
        .map(|e| &e["data"])
        .unwrap_or_else(|| panic!("no result of {block} a{attempt}"))
}

/// The stored design note no longer matches its hash when the build is resumed.
/// The build stops before the session and says why, and stops so again until the note is back.
#[test]
fn an_edited_design_note_stops_the_build_until_it_is_as_it_was() {
    let w = feature_world("resume-prespawn-error");
    w.script("03-implement-a1", &blocked_session("Which file?"));
    let (id, v) = finished(&start_feature(&w), 3);
    let note = w.build(&id).join("steps/02-design-a1/design.md");
    assert_eq!(v["paths"]["design"], note.to_str().unwrap());
    let text = std::fs::read(&note).unwrap();
    std::fs::write(&note, "## Problem\nEdited by hand.\n").unwrap();

    let o = resume(&w, &[&id, "--answer", "retry.txt", "--json"]);
    let (rid, error) = stopped(&o);
    assert_eq!(rid, id);
    assert!(error.contains("does not match its recorded sha256"), "{error}");
    assert_eq!(stopped(&resume(&w, &[&id, "--json"])), (rid, error));
    let sessions = |w: &World| w.log(&id).iter().filter(|e| e["kind"] == "session.started").count();
    assert_eq!(sessions(&w), 2, "no session for a step it could not be given to");
    assert!(!w.log(&id).last().unwrap()["data"]["outcome"].is_string());

    std::fs::write(&note, text).unwrap();
    w.script("default", &ok_session());
    w.reviews_accept();
    let (_, v) = finished(&resume(&w, &[&id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), sessions(&w)), (Some("pass"), 4));
}

/// An answer that would take the build's questions and answers over
/// their total is refused with nothing written, before the reopen.
#[test]
fn an_answer_beyond_the_answers_total_is_refused() {
    let w = World::new("resume-answers-total", TESTS);
    let long = |c: &str| c.repeat(lanefactory::mcp::QUESTION_MAX);
    w.script("02-implement-a1", &blocked_session(&long("q")));
    w.script("04-implement-a2", &blocked_session(&long("r")));
    w.script("default", &ok_session());
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    let (_, v) = finished(&resume(&w, &[&id, "--answer", &long("a"), "--json"]), 3);
    assert_eq!(v["question"], long("r"));
    let before = events_bytes(&w, &id);
    refused(
        &resume(&w, &[&id, "--answer", "go"]),
        &format!(
            "the build's questions and answers would have 6002 characters, more than the limit of 6000; \
             cancel the build with lanefactory cancel-build {id} and start a new one"
        ),
    );
    assert_eq!(events_bytes(&w, &id), before);
}

/// A driver interrupted during a review repair; the resumed repair keeps
/// its `repair_of`, its brief keeps the findings and the rebuttal's count, and a
/// rebuttal with the unchanged commit is accepted.
#[test]
fn an_interrupted_review_repair_continues_with_its_findings_and_takes_a_rebuttal() {
    let w = feature_world("resume-review-repair");
    w.script("05-review-a1", &review_session(json!([blocking("The count is wrong."), blocking("Not logged.")])));
    let mut slow = initialize();
    slow.push(call(1, "brief", json!({})));
    slow.push("!sleep 30".into());
    w.script("06-implement-a2", &slow);
    let mut rebut = initialize();
    rebut.push(call(1, "brief", json!({})));
    rebut.push("!true".into());
    let answers = ["Three is right.", "Logging is out of scope."];
    rebut.push(call(2, "result", json!({"status": "ok", "summary": "both are wrong", "commit": "@HEAD@", "data": {"responses": answers}})));
    w.script("07-implement-a3", &rebut);
    w.script("09-review-a2", &review_session(json!([])));

    let driver = w.spawn_start(&["Add retry", "--lane", "feature", "--json"]);
    let id = w.wait_for_build();
    wait_until("the repair session", || {
        w.log_now(&id).iter().any(|e| e["kind"] == "session.started" && e["data"]["block"] == "implement" && e["data"]["attempt"] == 2).then_some(())
    });
    signal(driver.id(), libc::SIGTERM);
    finished(&driver.wait_with_output().unwrap(), 130);

    let (_, v) = finished(&resume(&w, &[&id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        ["setup-a1", "design-a1", "implement-a1", "verify-a1", "review-a1", "implement-a2", "implement-a3", "verify-a2", "review-a2", "record-a1"]
    );
    let repair_of: Vec<&Value> =
        events.iter().filter(|e| e["kind"] == "step.opened" && e["data"]["block"] == "implement").map(|e| &e["data"]["repair_of"]).collect();
    let rejected = json!({"block": "review", "attempt": 1});
    assert_eq!(repair_of, [&Value::Null, &rejected, &rejected]);
    assert_eq!(commit_of(result_of(&events, "implement", 3)), commit_of(result_of(&events, "implement", 1)), "the rebuttal keeps the commit");
    let b = brief(&w, &id, "07-implement-a3");
    assert!(b.contains("1. The count is wrong.\n") && b.contains("2. Not logged.\n"), "{b}");
    assert!(b.contains("`data` `{\"responses\": [...]}`: 2 strings"), "{b}");
    assert!(b.contains("An earlier attempt of this step ended without an accepted change"), "{b}");
    let review = brief(&w, &id, "09-review-a2");
    assert!(review.contains("# Earlier findings\n") && review.contains("2. Logging is out of scope.\n"), "{review}");
}

/// A review repair that ends `blocked` after writing a file is
/// answered; the new attempt still repairs the review (its findings in `# Repair`), carries
/// the answer and is told to look at what the blocked attempt left.
#[test]
fn an_answered_blocked_review_repair_keeps_the_findings_and_names_the_work_left_behind() {
    let w = feature_world("resume-blocked-repair");
    w.script("05-review-a1", &review_session(json!([blocking("No test for three tries.")])));
    let mut blocked = initialize();
    blocked.push(call(1, "brief", json!({})));
    blocked.push("!echo half > half.txt".into());
    blocked.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": "Unit or integration test?"})));
    w.script("06-implement-a2", &blocked);
    let mut repair = initialize();
    repair.push(call(1, "brief", json!({})));
    repair.push("!rm half.txt".into());
    repair.push(COMMIT.into());
    repair.push(call(2, "result", json!({"status": "ok", "summary": "added the test", "commit": "@HEAD@"})));
    w.script("08-implement-a3", &repair);
    w.script("10-review-a2", &review_session(json!([])));

    let (id, v) = finished(&start_feature(&w), 3);
    assert_eq!(v["question"], "Unit or integration test?");
    let (_, v) = finished(&resume(&w, &[&id, "--answer", "A unit test.", "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        ["setup-a1", "design-a1", "implement-a1", "verify-a1", "review-a1", "implement-a2", "record-a1", "implement-a3", "verify-a2", "review-a2", "record-a2"]
    );
    let reopened_step = events.iter().filter(|e| e["kind"] == "step.opened").nth(7).unwrap();
    assert_eq!(reopened_step["data"]["repair_of"], json!({"block": "review", "attempt": 1}));
    let b = brief(&w, &id, "08-implement-a3");
    assert!(b.contains("# Answers\n") && b.contains("Unit or integration test?") && b.contains("A unit test."), "{b}");
    assert!(b.contains("1. No test for three tries.\n"), "{b}");
    assert!(b.contains("An earlier attempt of this step ended without an accepted change"), "{b}");
}

/// A review that ends twice without a result stops the build without an outcome; a plain
/// resume runs the review again.
#[test]
fn a_review_ending_twice_without_a_result_is_resumed_and_runs_again() {
    let w = feature_world("resume-review-noresult");
    let mut silent = initialize();
    silent.push(call(1, "brief", json!({})));
    w.script("05-review-a1", &silent);
    w.script("06-review-a2", &silent);
    w.script("07-review-a3", &review_session(json!([])));
    let (id, v) = finished(&start_feature(&w), 1);
    assert_eq!((&v["outcome"], &v["question"]), (&Value::Null, &Value::Null));
    let (_, v) = finished(&resume(&w, &[&id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "design-a1", "implement-a1", "verify-a1", "review-a1", "review-a2", "review-a3", "record-a1"]);
    assert!(!brief(&w, &id, "07-review-a3").contains("# Answers"));
}

/// A review that ends `fail` ends the build `fail`, which is not resumed.
#[test]
fn a_review_that_fails_ends_the_build_and_is_not_resumed() {
    let w = feature_world("resume-review-fail");
    let mut fail = initialize();
    fail.push(call(1, "brief", json!({})));
    fail.push(call(2, "result", json!({"status": "fail", "summary": "cannot read the diff"})));
    w.script("05-review-a1", &fail);
    let (id, v) = finished(&start_feature(&w), 1);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str(), v["verify"].as_str()), (Some("fail"), Some("unreviewed"), Some("full")));
    assert_eq!(v["next"], json!([format!("lanefactory cancel-build {id}")]));
    let r = result_of(&w.log(&id), "review", 1).clone();
    assert_eq!((r["verdict"].as_str(), r["reason"].as_str()), (Some("failed"), Some("cannot read the diff")));
    refused(&resume(&w, &[&id]), &format!("build {id} ended fail"));
}

/// A session that runs past its step timeout (shortened to 1.5 s in this
/// process) ends the build `limit` `time`, exit 4, with `next:` resume then cancel; plain
/// `resume-build` (the default pick) reopens the block with the rerun line and its time
/// limit sentence, the file the stopped session left uncommitted is still in the worktree,
/// and the build passes. A build out of attempts is not resumed.
#[test]
fn a_build_stopped_at_the_time_limit_continues_with_plain_resume_and_keeps_the_work() {
    // A world whose builds merge: the resumed pass merges once.
    let w = World::merging("resume-time-limit", TESTS);
    let mut slow = initialize();
    slow.push(call(1, "brief", json!({})));
    slow.push("!echo half > work.txt".into());
    slow.push("!sleep 30".into());
    w.script("02-implement-a1", &slow);
    let mut finish = initialize();
    finish.push(call(1, "brief", json!({})));
    finish.push("!git add work.txt".into());
    finish.push(COMMIT.into());
    finish.push(call(2, "result", json!({"status": "ok", "summary": "finished the half", "commit": "@HEAD@"})));
    w.script("04-implement-a2", &finish);
    let vars = vars(&w);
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
        command: vec![],
        times: lanefactory::driver::Times {
            kill_grace: Duration::from_millis(500),
            // Room for the fake session to write `work.txt` on a loaded machine;
            // its `sleep 30` still outlives the limit.
            step_timeout: Some(Duration::from_secs(5)),
            ..lanefactory::driver::TIMES
        },
        merge_faults: &lanefactory::merge::no_faults,
        dies: None,
    };
    let start = lanefactory::cli::StartArgs {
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
    assert_eq!(lanefactory::driver::start(&start, &deps, &AtomicBool::new(false), &mut out), 4);
    let (id, v) = id_and_final(&String::from_utf8(out).unwrap());
    assert_eq!((v["outcome"].as_str(), v["limit_kind"].as_str()), (Some("limit"), Some("time")));
    let next = json!([format!("lanefactory resume-build {id}"), format!("lanefactory cancel-build {id}")]);
    assert_eq!(v["next"], next);
    let human = stdout(&w.run(&["show-build", &id]));
    assert!(human.ends_with(&format!("next: lanefactory resume-build {id}\nnext: lanefactory cancel-build {id}\n")), "{human}");
    let wt = w.root().join("worktrees").join(&id);
    assert_eq!(std::fs::read_to_string(wt.join("work.txt")).unwrap(), "half\n", "the worktree is kept");
    refused(&resume(&w, &[&id, "--answer", "x"]), &format!("stopped at the time limit and has no question to answer; run lanefactory resume-build {id}"));

    let (rid, v) = finished(&resume(&w, &["--json"]), 0);
    assert_eq!(rid, id);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str()), (Some("pass"), Some("full")));
    assert_eq!(v["merge"], "merged");
    assert_eq!(v["merge_commit"], git(&w.repo(), &["rev-parse", "main"]).as_str());
    let events = w.log(&id);
    assert_eq!(events.iter().filter(|e| e["kind"] == "merge.started").count(), 1);
    assert_eq!(opened(&events), ["setup-a1", "implement-a1", "record-a1", "implement-a2", "verify-a1", "record-a2"]);
    let tail = from_reopen(&events);
    assert_eq!(tail[0]["data"], json!({"reason": "retry", "block": "implement", "answer": null, "after": "limit"}));
    assert_eq!(kinds(&tail)[..3], ["reopened", "driver.started", "step.opened"]);
    assert_eq!(events.iter().filter(|e| e["kind"] == "limit.hit").count(), 1);
    let b = brief(&w, &id, "04-implement-a2");
    assert!(
        b.contains("An earlier attempt of this step ended without an accepted change")
            && b.contains("before you start. It was stopped at the time limit; commit working parts early.\n"),
        "{b}"
    );
    let committed = git(&wt, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(committed.lines().any(|l| l == "work.txt"), "{committed}");
    refused(&resume(&w, &[&id]), &format!("build {id} ended pass"));

    // A build out of attempts has ended: cancel only, and no default pick.
    let r = World::new("resume-out-of-attempts", "[[tests]]\nrun = [\"sh\", \"-c\", \"exit 1\"]\n");
    r.script("default", &ok_session());
    let (ended, v) = finished(&r.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!((v["outcome"].as_str(), v["next"].clone()), (Some("fail"), json!([format!("lanefactory cancel-build {ended}")])));
    let before = events_bytes(&r, &ended);
    refused(&resume(&r, &[&ended]), &format!("build {ended} ended fail"));
    refused(&resume(&r, &[]), "no stopped or blocked build for this repository");
    assert_eq!(events_bytes(&r, &ended), before);
}

/// The gate of the cut builds: the first change fails it, the second passes.
const TWO_LINES: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ge 2\"]\n";

/// Runs `f` for each of `cases` on as many threads as the machine has cores.
fn in_parallel<T: Sync>(cases: &[T], f: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::SeqCst)) {
                    f(case);
                }
            });
        }
    });
}

/// A world whose sessions act by the block of their step, whatever its number and attempt.
fn world_by_block(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    let note = "## Problem\\nFlaky.\\n\\n## Approach\\nRetry.\\n\\n## Files\\n- README\\n\\n## Acceptance\\n- three tries\\n\\n## Out of scope\\nBackoff.\\n";
    let mut design = initialize();
    design.push(call(1, "brief", json!({})));
    design.push(format!("!mkdir -p .lanefactory && printf '{note}' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    let mut review = initialize();
    review.push(call(1, "brief", json!({})));
    let findings = json!([{"severity": "minor", "text": "tidy", "where": "retry.txt:1"}]);
    review.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": findings})));
    for n in 2..16 {
        for a in 1..4 {
            w.script(&format!("{n:02}-design-a{a}"), &design);
            w.script(&format!("{n:02}-review-a{a}"), &review);
        }
    }
    w.script("default", &ok_session());
    w
}

/// Puts the finished build `id` back to where a driver that died right after event `n` left
/// it: the log, the step folders, the branch at the newest recorded commit, and no file
/// that only a later event names.
fn cut(w: &World, id: &str, n: usize) {
    let build = w.build(id);
    let text = String::from_utf8(events_bytes(w, id)).unwrap();
    let kept: String = text.lines().take(n).map(|l| format!("{l}\n")).collect();
    std::fs::write(build.join("events.jsonl"), kept).unwrap();
    let events = w.log(id);
    let steps: Vec<&str> = events.iter().filter(|e| e["kind"] == "step.opened").map(|e| e["data"]["dir"].as_str().unwrap()).collect();
    for d in std::fs::read_dir(build.join("steps")).unwrap() {
        let d = d.unwrap();
        if !steps.contains(&format!("steps/{}", d.file_name().to_str().unwrap()).as_str()) {
            std::fs::remove_dir_all(d.path()).unwrap();
        }
    }
    let named = |kind: &str| {
        let results = events.iter().filter(|e| e["kind"] == "step.result");
        results.flat_map(|e| e["data"]["artifacts"].as_array().unwrap()).rfind(|a| a["kind"] == kind).cloned()
    };
    if named("handoff").is_none() {
        let _ = std::fs::remove_file(build.join("handoff.md"));
    }
    let head = named("commit").map_or_else(|| events[0]["data"]["repos"][0]["base"].clone(), |c| c["snapshot"]["main"].clone());
    let wt = w.root().join("worktrees").join(id);
    if steps.is_empty() {
        // Before setup there is no worktree and no branch.
        git(&w.repo(), &["worktree", "remove", "--force", wt.to_str().unwrap()]);
        git(&w.repo(), &["branch", "-q", "-D", &format!("lanefactory/{id}")]);
        return;
    }
    git(&wt, &["reset", "-q", "--hard", head.as_str().unwrap()]);
    git(&wt, &["clean", "-q", "-fd"]);
}

/// The finished calls of a log in order: label, use and verdict.
fn finished_calls(events: &[Value]) -> Vec<String> {
    let result = |e: &Value| {
        let d = &e["data"];
        let open = events.iter().find(|o| o["kind"] == "step.opened" && o["data"]["block"] == d["block"] && o["data"]["attempt"] == d["attempt"]);
        format!("{}#{} {}", d["block"].as_str().unwrap(), open.unwrap()["data"]["use"], d["verdict"].as_str().unwrap())
    };
    events.iter().filter(|e| e["kind"] == "step.result").map(result).collect()
}

/// The final line without what differs between two worlds and by a step run again: the commit,
/// the state root and the step folder of the note.
fn ends(w: &World, v: &Value) -> Value {
    let mut v: Value = serde_json::from_str(&v.to_string().replace(w.root().to_str().unwrap(), "ROOT")).unwrap();
    assert!(v["commit"].is_string());
    v["commit"] = Value::Null;
    if v["paths"]["design"].is_string() {
        v["paths"]["design"] = "design.md".into();
    }
    v
}

fn position(events: &[Value], kind: &str) -> usize {
    events.iter().position(|e| e["kind"] == kind).unwrap_or_else(|| panic!("no {kind}"))
}

fn show(w: &World, id: &str) -> Value {
    serde_json::from_str(&stdout(&w.run(&["show-build", id, "--json"]))).unwrap()
}

/// A feature build with a repair whose driver dies after any one event goes on to the
/// ending of the build nothing happened to, by the same calls: a call that had finished is
/// not made again, the one that was open is, as the next try of the same use.
#[test]
fn a_feature_build_cut_after_any_event_ends_as_the_uncut_one() {
    let build = |tag: &str| {
        let w = world_by_block(tag, TWO_LINES);
        let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), 0);
        (w, id, v)
    };
    let (w, id, v) = build("cut-uncut");
    let events = w.log(&id);
    let calls = finished_calls(&events);
    assert_eq!(calls, ["setup#1 ok", "design#1 ok", "implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 ok", "review#1 ok", "record#1 ok"]);
    let end = ends(&w, &v);
    let set = position(&events, "outcome.set");
    let prefixes: Vec<usize> = (1..=events.len()).collect();
    in_parallel(&prefixes, |&n| {
        let (w, id, _) = build(&format!("cut-{n}"));
        assert_eq!(kinds(&w.log(&id)), kinds(&events), "the same build in every world");
        cut(&w, &id, n);
        if n > set {
            refused(&resume(&w, &[&id]), "ended pass");
            assert_eq!(show(&w, &id)["outcome"], "pass", "prefix {n}");
            return;
        }
        let (_, v) = finished(&resume(&w, &[&id, "--json"]), 0);
        let log = w.log(&id);
        assert_eq!((finished_calls(&log), ends(&w, &v)), (calls.clone(), end.clone()), "prefix {n}");
        let open = kinds(&log[..n]).iter().rposition(|k| *k == "step.opened");
        if let Some(open) = open
            && !kinds(&log[open..n]).contains(&"step.result")
        {
            let again = log[n..].iter().find(|e| e["kind"] == "step.opened").unwrap();
            let of = |e: &Value| (e["data"]["block"].clone(), e["data"]["use"].clone());
            assert_eq!((of(again), again["data"]["try"].as_u64()), (of(&log[open]), Some(2)), "prefix {n}");
        }
    });
}

/// A session that outlived its driver and gives its result when `resume-build` stops it.
struct LastWord {
    started: String,
    log: PathBuf,
    line: String,
    said: AtomicBool,
}

impl lanefactory::cancel::ProcessControl for LastWord {
    fn start_time(&self, _pid: u32) -> Option<String> {
        (!self.said.load(Ordering::SeqCst)).then(|| self.started.clone())
    }
    fn signal_group(&self, _pgid: u32, _sig: i32) -> std::io::Result<()> {
        if !self.said.swap(true, Ordering::SeqCst) {
            let mut log = std::fs::read_to_string(&self.log)?;
            log.push_str(&format!("{}\n", self.line));
            std::fs::write(&self.log, log)?;
        }
        Ok(())
    }
    fn sleep(&self, _: Duration) {}
}

#[test]
fn a_result_given_while_the_session_is_stopped_is_kept_and_the_build_goes_on_after_it() {
    let w = world_by_block("resume-last-word", TESTS);
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    let events = w.log(&id);
    let n = events.iter().position(|e| e["kind"] == "step.result" && e["data"]["block"] == "implement").unwrap();
    let line = String::from_utf8(events_bytes(&w, &id)).unwrap().lines().nth(n).unwrap().to_string();
    cut(&w, &id, n);
    let commit = events[n]["data"]["artifacts"][0]["snapshot"]["main"].as_str().unwrap();
    git(&w.root().join("worktrees").join(&id), &["reset", "-q", "--hard", commit]);
    let started = events.iter().find(|e| e["kind"] == "session.started").unwrap()["data"]["started"].as_str().unwrap().to_string();
    let procs = LastWord { started, log: w.build(&id).join("events.jsonl"), line, said: AtomicBool::new(false) };
    let (code, out) = resume_in_process(&w, args(&id, None), &procs, Duration::from_millis(100));
    assert_eq!(code, 0, "{out}");
    let log = w.log(&id);
    assert_eq!(from_reopen(&log)[0]["data"]["block"], "implement");
    assert_eq!(finished_calls(&log), finished_calls(&events));
}

/// Every prefix around the ending, the record step and the outcome, for each way a build
/// ends: a resume and a cancel both give the ending the build had, and make no other call.
#[test]
fn every_prefix_around_the_ending_gives_the_same_ending() {
    const FAILS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"exit 1\"]\n";
    let limited = ["--max-sessions", "2"];
    let build = |tag: &str, outcome: &str| {
        let w = world_by_block(tag, if outcome == "limit" { FAILS } else { TESTS });
        let exit = match outcome {
            "pass" => 0,
            "fail" => {
                let mut s = initialize();
                s.push(call(1, "result", json!({"status": "fail", "summary": "no hook for retries"})));
                w.script("default", &s);
                1
            }
            "blocked" => {
                w.script("default", &blocked_session("Which budget?"));
                3
            }
            "limit" => 4,
            other => panic!("{other}"),
        };
        let more = if outcome == "limit" { &limited[..] } else { &[] };
        let (id, v) = finished(&w.run(&[&["start-build", "Add retry", "--json"], more].concat()), exit);
        assert_eq!(v["outcome"], outcome);
        (w, id, v, exit)
    };
    let mut cases = vec![];
    for outcome in ["pass", "fail", "blocked", "limit"] {
        let (w, id, ..) = build(&format!("ending-{outcome}"), outcome);
        let events = w.log(&id);
        let record = events.iter().rposition(|e| e["kind"] == "step.opened").unwrap();
        // `limit.hit` is in the log before the record step, in the same append.
        let from = if outcome == "limit" { position(&events, "limit.hit") } else { record };
        for n in from..=events.len() {
            cases.push((outcome, n, "resume"));
            cases.push((outcome, n, "cancel"));
        }
        // A cancel after the ending appends two outcomes when none was set.
        cases.push((outcome, record + 2, "cancelled"));
    }
    in_parallel(&cases, |&(outcome, n, how)| {
        let at = format!("{outcome}, prefix {n}, {how}");
        let (w, id, v, exit) = build(&format!("ending-{outcome}-{n}-{how}"), outcome);
        let uncut = w.log(&id);
        cut(&w, &id, n);
        let calls = |events: &[Value]| finished_calls(events).into_iter().filter(|c| !c.starts_with("record#")).collect::<Vec<_>>();
        // Only the script knows how it would have ended, so a build cancelled before its record
        // step was not heading for an ending.
        let reached = n > uncut.iter().rposition(|e| e["kind"] == "step.opened").unwrap();
        let limited = outcome == "limit" && (how == "resume" || n > position(&uncut, "limit.hit"));
        let cancel = || {
            let o = w.run(&["cancel-build", &id, "--json"]);
            assert_eq!(o.status.code(), Some(0), "{at}: {}", stderr(&o));
            let log = w.log(&id);
            let set = &log.iter().rfind(|e| e["kind"] == "outcome.set").unwrap()["data"];
            assert_eq!((set["outcome"].as_str(), set["after"].as_str()), (Some("cancelled"), reached.then_some(outcome)), "{at}");
        };
        match how {
            "resume" if n > position(&uncut, "outcome.set") => assert_eq!(show(&w, &id)["outcome"], outcome, "{at}"),
            "resume" => {
                let (_, again) = finished(&resume(&w, &[&id, "--json"]), exit);
                assert_eq!(ends(&w, &again), ends(&w, &v), "{at}");
            }
            "cancel" => cancel(),
            _ => {
                // The driver of `cancel-build` dies between the two outcomes of its append.
                cancel();
                let log = w.log(&id);
                assert_eq!(kinds(&log[n..]), ["outcome.set", "outcome.set"], "{at}");
                cut(&w, &id, n + 1);
                assert_eq!(show(&w, &id)["outcome"], outcome, "{at}");
                cancel();
            }
        }
        let log = w.log(&id);
        assert_eq!(calls(&log), calls(&uncut), "{at}: no other call");
        assert_eq!(log.iter().filter(|e| e["kind"] == "limit.hit").count(), usize::from(limited), "{at}");
    });
}
