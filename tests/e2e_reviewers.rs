//! Two reviewers in one review step (`[[reviewers]]`), end to end on the fake runtimes: a
//! Claude Code and a Codex session at the same time on the same commit, their joined
//! result, the repair after one rejection, the mixed endings in both orders, a stop, a
//! cancel and a resume with two sessions, and what `show-build` and the handoff show. Then
//! the machine config's `[[reviewers]]`: when they apply, their freeze and their refusals.

mod common;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
const BOTH: &str = "[[reviewers]]\nname = \"claude\"\n\n[[reviewers]]\nname = \"codex\"\nruntime = \"codex\"\n";
const NAMES: [&str; 2] = ["claude", "codex"];

/// A feature-lane world with `reviewers` in its profile: the design session scripted, the
/// others commit; both runtimes work.
fn world(tag: &str, reviewers: &str) -> World {
    let w = World::new(tag, &format!("{GATE}{reviewers}"));
    let note = "## Problem\\n\\nx\\n\\n## Approach\\n\\nx\\n\\n## Files\\n\\n- README\\n- retry.txt (new)\\n\\n\
                ## Acceptance\\n\\n- x\\n\\n## Out of scope\\n\\nx\\n";
    let mut design = initialize();
    design.push(format!("!mkdir -p .lanefactory && printf '{note}' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    w.script("default", &ok_session());
    w.codex(true);
    w
}

fn start(w: &World) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", "feature", "--json"])
}

/// A session that reads its brief, runs `before` and gives a result.
fn review(before: &[String], status: &str, findings: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.extend_from_slice(before);
    s.push(call(2, "result", json!({"status": status, "summary": "reviewed", "findings": findings})));
    s
}

/// A session that runs `lines` and ends without a result.
fn silent(lines: &[String]) -> Vec<String> {
    let mut s = initialize();
    s.extend_from_slice(lines);
    s
}

fn blocking(text: &str) -> Value {
    json!({"severity": "blocking", "text": text, "where": "retry.txt:1"})
}

fn minor(text: &str) -> Value {
    json!({"severity": "minor", "text": text, "where": "retry.txt:1"})
}

/// A script line that writes `marker` in the world's folder and one that waits up to 20 s
/// for `other`; the session goes on either way.
fn meet(w: &World, marker: &str, other: &str) -> Vec<String> {
    vec![
        format!("!touch '{}'", w.path(marker).display()),
        format!(
            "!n=0; while [ ! -e '{0}' ] && [ $n -lt 1000 ]; do sleep 0.02; n=$((n+1)); done; [ -e '{0}' ] && touch '{1}'",
            w.path(other).display(),
            w.path(&format!("{marker}.met")).display()
        ),
    ]
}

/// The payloads of the events of `kind`.
fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The sessions of the review attempt `n`, with their reviewers.
fn sessions(events: &[Value], n: u64) -> Vec<&Value> {
    of(events, "session.started").into_iter().filter(|d| d["block"] == "review" && d["attempt"] == n).collect()
}

fn review_results(events: &[Value]) -> Vec<&Value> {
    of(events, "step.result").into_iter().filter(|d| d["block"] == "review").collect()
}

fn read(w: &World, id: &str, rel: &str) -> String {
    std::fs::read_to_string(w.build(id).join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// `driver::start` in this process with the spawn waits and the session limit given.
fn start_in_process(w: &World, spawn_waits: [Duration; 3], step_timeout: Option<Duration>) -> (i32, String, Value) {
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
        times: lanefactory::driver::Times { kill_grace: Duration::from_millis(500), spawn_waits, step_timeout, ..lanefactory::driver::TIMES },
        merge_faults: &lanefactory::merge::no_faults,
        dies: None,
    };
    let args = lanefactory::cli::StartArgs {
        goal: lanefactory::cli::GoalSource::Text("Add retry".into()),
        lane: Some("feature".into()),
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
    let out = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    (code, lines[0].to_string(), serde_json::from_str(lines[1]).unwrap())
}

/// The implement session of a world whose Codex cannot be spawned from the review on.
fn implement_and_break_codex(w: &World) -> Vec<String> {
    let codex = w.path("bin/codex");
    let mut s = ok_session();
    let at = s.len() - 1;
    s.insert(
        at,
        format!("!cp -p '{0}' '{0}.good' && printf '#!/nonexistent/interpreter\\n' > '{0}.new' && chmod 755 '{0}.new' && mv '{0}.new' '{0}'", codex.display()),
    );
    s
}

#[test]
fn both_pass_at_the_same_time_on_the_same_commit() {
    let w = world("rev2-pass", BOTH);
    w.script("05-review-a1.claude", &review(&meet(&w, "claude.here", "codex.here"), "ok", json!([minor("a nit")])));
    w.script("05-review-a1.codex", &review(&meet(&w, "codex.here", "claude.here"), "ok", json!([minor("a nit")])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    // Each session saw the other's marker before it gave its result: they overlapped.
    for name in NAMES {
        assert!(w.path(&format!("{name}.here.met")).exists(), "{name} ran alone");
    }
    let events = w.log(&id);
    let opened = of(&events, "step.opened").into_iter().find(|d| d["block"] == "review").unwrap();
    assert_eq!(opened["reviewers"], json!(NAMES));
    let mut started = sessions(&events, 1);
    started.sort_by_key(|d| d["reviewer"].as_str());
    let who: Vec<_> = started.iter().map(|d| (d["reviewer"].as_str().unwrap(), d["runtime"].as_str().unwrap())).collect();
    assert_eq!(who, [("claude", "claude-code"), ("codex", "codex")]);
    let recorded = of(&events, "review.recorded");
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0]["snapshot"], recorded[1]["snapshot"]);
    let results = review_results(&events);
    assert_eq!(results.len(), 1);
    let result = results[0];
    assert_eq!((result["verdict"].as_str(), result["by"].as_str()), (Some("ok"), Some("driver")));
    // The join names each reviewer's file with the hash its review was recorded with.
    for r in &recorded {
        let bytes = std::fs::read(w.build(&id).join(r["result"].as_str().unwrap())).unwrap();
        assert_eq!(r["result_sha256"], lanefactory::sha256::hex(&bytes));
        assert!(result["files"].as_array().unwrap().contains(&json!({"path": r["result"], "sha256": r["result_sha256"]})), "{result}");
    }
    let artifacts = result["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!((artifacts[0]["kind"].as_str(), &artifacts[0]["snapshot"]), (Some("diff-findings"), &recorded[0]["snapshot"]));
    let findings = result["findings"].as_array().unwrap();
    let from: Vec<_> = findings.iter().map(|f| (f["reviewer"].as_str().unwrap(), f["text"].as_str().unwrap())).collect();
    assert_eq!(from, [("claude", "a nit"), ("codex", "a nit")], "the same finding twice stays twice");
    let usage: Vec<_> = of(&events, "usage").into_iter().filter(|d| d["block"] == "review").collect();
    assert!(usage.iter().all(|d| NAMES.contains(&d["reviewer"].as_str().unwrap())), "{usage:?}");

    // Every session has its own folder and the same brief; the join is the step's result.
    let dir = "steps/05-review-a1";
    for name in NAMES {
        for file in ["brief.md", "argv.json", "result.json", "stream.jsonl", "stderr.log"] {
            assert!(w.build(&id).join(dir).join(name).join(file).is_file(), "{name}/{file}");
        }
    }
    assert_eq!(read(&w, &id, &format!("{dir}/claude/brief.md")), read(&w, &id, &format!("{dir}/codex/brief.md")));
    let joined: Value = serde_json::from_str(&read(&w, &id, &format!("{dir}/result.json"))).unwrap();
    assert_eq!(joined["findings"], result["findings"]);
    assert!(!w.build(&id).join(dir).join("argv.json").exists());

    // The step is one session of the build's sessions, and the handoff and show-build name
    // each reviewer.
    let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    let step = shown["steps"].as_array().unwrap().iter().find(|s| s["block"] == "review").unwrap();
    let lines = step["reviewers"].as_array().unwrap();
    let got: Vec<_> = lines.iter().map(|r| (r["name"].as_str().unwrap(), r["runtime"].as_str().unwrap(), r["verdict"].as_str().unwrap())).collect();
    assert_eq!(got, [("claude", "claude-code", "ok"), ("codex", "codex", "ok")]);
    let text = stdout(&w.run(&["show-build", &id]));
    for want in ["reviewer: claude (claude-code ", "reviewer: codex (codex "] {
        let line = text.lines().find(|l| l.contains(want)).unwrap_or_else(|| panic!("{want}: {text}"));
        assert!(line.ends_with("): ok, 0 blocking, 1 minor"), "{line}");
    }
    let handoff = read(&w, &id, "handoff.md");
    assert!(handoff.contains("claude") && handoff.contains("codex"), "{handoff}");
}

#[test]
fn one_rejection_is_repaired_and_reviewed_by_both_again() {
    let w = world("rev2-repair", BOTH);
    w.script("05-review-a1.claude", &review(&[], "ok", json!([minor("rename it")])));
    w.script("05-review-a1.codex", &review(&[], "ok", json!([blocking("no upper bound")])));
    w.script("08-review-a2", &review(&[], "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    let verdicts: Vec<_> = review_results(&events).iter().map(|d| d["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["rejected", "ok"]);
    assert_eq!((sessions(&events, 1).len(), sessions(&events, 2).len()), (2, 2));
    let repair = read(&w, &id, "steps/06-implement-a2/brief.md");
    assert!(repair.contains("no upper bound") && repair.contains("Reviewer: codex") && repair.contains("reviewer: claude"), "{repair}");
    let again = read(&w, &id, "steps/08-review-a2/claude/brief.md");
    assert!(again.contains("Reviewer: codex"), "{again}");
}

/// What the server of a reviewer refuses: more blocking findings than its share, a dirty
/// worktree (naming the other reviewer as a possible owner) and a second result.
#[test]
fn a_reviewer_is_refused_over_its_share_on_a_dirty_worktree_and_twice() {
    let w = world("rev2-refused", BOTH);
    let result = |id, findings: Value| call(id, "result", json!({"status": "ok", "summary": "s", "findings": findings}));
    let mut codex = initialize();
    codex.push(result(1, vec![blocking("x"); 5].into()));
    codex.push("!touch stray.txt".into());
    codex.push(result(2, json!([])));
    codex.push("!rm stray.txt".into());
    codex.push(result(3, json!([])));
    codex.push(result(4, json!([])));
    codex.push(format!("!touch '{}'", w.path("codex.done").display()));
    w.script("05-review-a1.codex", &codex);
    // Claude Code reports once Codex has left the worktree clean.
    w.script("05-review-a1.claude", &review(&meet(&w, "claude.here", "codex.done"), "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!(v["outcome"], "pass");
    let refused = read(&w, &id, "steps/05-review-a1/codex/refused.jsonl");
    let reasons: Vec<String> = refused.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["reason"].as_str().unwrap().to_string()).collect();
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons[0].contains("5 blocking findings, more than 4"), "{reasons:?}");
    assert!(reasons[1].contains("stray.txt") && reasons[1].contains("another reviewer works in the same worktree"), "{reasons:?}");
    assert!(reasons[2].contains("already gave its result"), "{reasons:?}");
    assert!(!w.build(&id).join("steps/05-review-a1/claude/refused.jsonl").exists());
}

#[test]
fn a_failed_review_fails_the_build_though_the_other_is_ok() {
    let w = world("rev2-failed", BOTH);
    w.script("05-review-a1.claude", &review(&[], "ok", json!([])));
    w.script("05-review-a1.codex", &review(&[], "fail", json!([])));
    let (id, v) = finished(&start(&w), 1);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("fail"), Some("unreviewed")));
    let events = w.log(&id);
    assert_eq!(review_results(&events)[0]["verdict"], "failed");
}

#[test]
fn one_without_a_result_reruns_both() {
    let w = world("rev2-silent", BOTH);
    w.script("05-review-a1.claude", &review(&[], "ok", json!([])));
    w.script("05-review-a1.codex", &silent(&[]));
    w.script("06-review-a2", &review(&[], "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    let closed = of(&events, "step.interrupted");
    assert_eq!(closed.len(), 1);
    assert_eq!((closed[0]["block"].as_str(), closed[0]["reason"].as_str()), (Some("review"), Some("no-result")));
    assert_eq!((sessions(&events, 1).len(), sessions(&events, 2).len()), (2, 2), "the rerun is of both");
    assert_eq!(of(&events, "review.recorded").len(), 3);
}

#[test]
fn a_rejection_counts_though_the_other_gave_no_result() {
    let w = world("rev2-silent-rejected", BOTH);
    w.script("05-review-a1.claude", &silent(&[]));
    w.script("05-review-a1.codex", &review(&["!sleep 0.5".into()], "ok", json!([blocking("no upper bound")])));
    w.script("08-review-a2", &review(&[], "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert!(of(&events, "step.interrupted").is_empty());
    assert_eq!(review_results(&events)[0]["verdict"], "rejected");
}

/// One session over its time limit, the other without a result, whichever ends first: the
/// step closes `timeout` and the build stops at the time limit.
#[test]
fn a_timeout_wins_over_no_result_in_both_orders() {
    let limit = Some(Duration::from_secs(5));
    // Codex is stopped at its limit, long after Claude Code has ended.
    let w = world("rev2-late-last", BOTH);
    w.script("05-review-a1.claude", &silent(&[]));
    w.script("05-review-a1.codex", &silent(&["!sleep 60".into()]));
    let (code, id, v) = start_in_process(&w, [Duration::ZERO; 3], limit);
    assert_eq!((code, v["limit_kind"].as_str()), (4, Some("time")), "{v}");
    assert_eq!(of(&w.log(&id), "step.interrupted")[0]["reason"], "timeout");

    // Claude Code is stopped at its limit; Codex starts only after that and then ends
    // without a result.
    let w = world("rev2-late-first", BOTH);
    w.script("03-implement-a1", &implement_and_break_codex(&w));
    let codex = w.path("bin/codex");
    let mend = format!("!sleep 1; mv '{0}.good' '{0}'", codex.display());
    w.script("05-review-a1.claude", &silent(&[mend, "!sleep 60".into()]));
    w.script("05-review-a1.codex", &silent(&[]));
    let (code, id, v) = start_in_process(&w, [Duration::from_secs(8), Duration::ZERO, Duration::ZERO], limit);
    assert_eq!((code, v["limit_kind"].as_str()), (4, Some("time")), "{v}");
    let events = w.log(&id);
    assert_eq!(of(&events, "step.interrupted")[0]["reason"], "timeout");
    let who: Vec<_> = sessions(&events, 1).iter().map(|d| d["reviewer"].as_str().unwrap()).collect();
    assert_eq!(who, NAMES, "Codex started second");
}

/// One session that cannot be spawned, the other without a result, whichever is over
/// first: the step closes `spawn-failed`.
#[test]
fn a_spawn_failure_wins_over_no_result_in_both_orders() {
    let ms = Duration::from_millis;
    for (tag, waits, claude) in [("rev2-spawn-last", [ms(500); 3], vec![]), ("rev2-spawn-first", [Duration::ZERO; 3], vec!["!sleep 2".to_string()])] {
        let w = world(tag, BOTH);
        w.script("03-implement-a1", &implement_and_break_codex(&w));
        w.script("05-review-a1.claude", &silent(&claude));
        let (code, id, v) = start_in_process(&w, waits, None);
        assert_eq!(code, 1, "{tag}: {v}");
        assert_eq!((v["state"].as_str(), v["step"].as_str(), &v["outcome"]), (Some("stopped"), Some("review"), &Value::Null), "{tag}");
        assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]), "{tag}");
        let events = w.log(&id);
        assert_eq!(of(&events, "step.interrupted")[0]["reason"], "spawn-failed", "{tag}");
        assert_eq!(of(&events, "script.stopped")[0]["line"], "feature.py:12", "{tag}");
        assert_eq!(sessions(&events, 1).len(), 1, "{tag}: only Claude Code started");
        let errors = read(&w, &id, "steps/05-review-a1/codex/stderr.log");
        assert_eq!(errors.lines().count(), 4, "{errors}");
    }
}

/// Starts a build whose two reviewers stay alive; the driver, the build and the sessions'
/// pids once both are running their scripts.
fn two_live_sessions(w: &World) -> (std::process::Child, String, Vec<i64>) {
    for name in NAMES {
        let here = format!("!touch '{}'", w.path(&format!("{name}.live")).display());
        w.script(&format!("05-review-a1.{name}"), &silent(&[here, "!sleep 300".into()]));
    }
    let driver = w.spawn_start(&["Add retry", "--lane", "feature", "--json"]);
    let id = w.wait_for_build();
    wait_until("both sessions", || NAMES.iter().all(|n| w.path(&format!("{n}.live")).exists()).then_some(()));
    let pids = sessions(&w.log_now(&id), 1).iter().map(|d| d["pid"].as_i64().unwrap()).collect::<Vec<_>>();
    assert_eq!(pids.len(), 2);
    (driver, id, pids)
}

#[test]
fn a_signal_to_the_driver_stops_both_sessions() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let w = world(&format!("rev2-signal-{sig}"), BOTH);
        let (driver, id, pids) = two_live_sessions(&w);
        signal(driver.id(), sig);
        let o = driver.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(130), "{}", stderr(&o));
        assert!(pids.iter().all(|p| becomes_gone(*p)));
        assert_eq!(processes_gone_from(&w.root().join("worktrees").join(&id)), Vec::<i64>::new());
        let events = w.log(&id);
        let closed = of(&events, "step.interrupted");
        assert_eq!(closed.len(), 1);
        assert_eq!((closed[0]["block"].as_str(), closed[0]["reason"].as_str()), (Some("review"), Some("driver-stopped")));
    }
}

#[test]
fn cancel_stops_both_sessions_that_outlived_their_driver() {
    let w = world("rev2-cancel", BOTH);
    w.write_env_file("env.sh", "export FAKE_IGNORE_TERM=1\n");
    let (mut driver, id, pids) = two_live_sessions(&w);
    for args in [["cancel-build", id.as_str()], ["resume-build", id.as_str()]] {
        let o = w.run(&args);
        assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
        assert!(stderr(&o).contains("a driver holds the build"), "{}", stderr(&o));
    }
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(pids.iter().all(|p| !gone(*p)), "the sessions outlive their driver");
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(pids.iter().all(|p| becomes_gone(*p)));
    assert_eq!(processes_gone_from(&w.root().join("worktrees").join(&id)), Vec::<i64>::new());
    let events = w.log(&id);
    let n = events.len();
    assert_eq!(kinds(&events[n - 2..]), ["step.interrupted", "outcome.set"]);
}

#[test]
fn a_resume_after_a_crash_with_one_review_recorded_runs_both_again() {
    let w = world("rev2-resume", BOTH);
    w.write_env_file("env.sh", "export FAKE_IGNORE_TERM=1\n");
    w.script("05-review-a1.claude", &review(&[], "ok", json!([minor("from the lost round")])));
    w.script("05-review-a1.codex", &silent(&["!sleep 300".into()]));
    let mut driver = w.spawn_start(&["Add retry", "--lane", "feature", "--json"]);
    let id = w.wait_for_build();
    wait_until("one review and both sessions", || {
        let events = w.log_now(&id);
        (of(&events, "review.recorded").len() == 1 && sessions(&events, 1).len() == 2).then_some(())
    });
    signal(driver.id(), libc::SIGKILL);
    driver.wait().unwrap();
    w.write_env_file("env.sh", "");
    w.script("06-review-a2", &review(&[], "ok", json!([])));
    // No step.result names the lost round's review, but a change of it is noticed.
    let lost = "steps/05-review-a1/claude/result.json";
    let file = w.build(&id).join(lost);
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"{}\n").unwrap();
    let o = w.run(&["resume-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), stderr(&o));
    assert!(said.contains(&format!("call review: {lost} does not match the SHA-256 in the log")), "{said}");
    std::fs::write(&file, good).unwrap();
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    let pids: Vec<i64> = sessions(&events, 1).iter().map(|d| d["pid"].as_i64().unwrap()).collect();
    assert!(pids.iter().all(|p| becomes_gone(*p)), "the first attempt's sessions are gone");
    let closed = of(&events, "step.interrupted");
    assert_eq!((closed.len(), closed[0]["reason"].as_str()), (1, Some("driver-lost")));
    let second: Vec<_> = of(&events, "review.recorded").into_iter().filter(|d| d["attempt"] == 2).collect();
    assert_eq!((sessions(&events, 2).len(), second.len()), (2, 2));
    assert_eq!(review_results(&events)[0]["findings"], json!([]), "nothing of the lost round");
}

/// One entry is the one review session of today: no reviewer in the log, no subfolder.
#[test]
fn one_entry_is_one_plain_review() {
    let w = world("rev2-one", "[[reviewers]]\nname = \"codex\"\nruntime = \"codex\"\n");
    w.script("05-review-a1", &review(&[], "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!(v["outcome"], "pass");
    let events = w.log(&id);
    assert!(!kinds(&events).contains(&"review.recorded"));
    assert_eq!(sessions(&events, 1)[0]["runtime"], "codex");
    assert!(events.iter().all(|e| e["data"].get("reviewer").is_none() && e["data"].get("reviewers").is_none()));
    assert_eq!(review_results(&events)[0]["by"], "mcp");
    assert!(w.build(&id).join("steps/05-review-a1/argv.json").is_file());
}

/// The machine config of the goal: one reviewer on each runtime, with every key.
const MACHINE: &str = "[[reviewers]]\nname = \"m-claude\"\nmodel = \"opus\"\neffort = \"xhigh\"\n\n\
                       [[reviewers]]\nname = \"m-codex\"\nruntime = \"codex\"\nmodel = \"gpt-6.3-astra\"\neffort = \"medium\"\n";
const PROFILE: &str = ".lanefactory/profile.toml";

/// Writes the machine config in the world's home folder; its path.
fn machine_config(w: &World, text: &str) -> PathBuf {
    let cfg = w.path("home/.config/lanefactory/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, text).unwrap();
    cfg
}

fn committed_profile(w: &World) -> String {
    std::fs::read_to_string(w.repo().join(PROFILE)).unwrap()
}

/// The reviewer and runtime of each session of the review attempt `n`, by name.
fn who(events: &[Value], n: u64) -> Vec<(String, String)> {
    let word = |d: &Value, k: &str| d[k].as_str().unwrap_or_default().to_string();
    let mut v: Vec<_> = sessions(events, n).into_iter().map(|d| (word(d, "reviewer"), word(d, "runtime"))).collect();
    v.sort();
    v
}

fn pairs(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

const MACHINE_TWO: [(&str, &str); 2] = [("m-claude", "claude-code"), ("m-codex", "codex")];

#[test]
fn the_machine_configs_reviewers_serve_a_profile_that_names_none() {
    let w = world("rev2-machine", "");
    let cfg = machine_config(&w, MACHINE);
    w.script("05-review-a1", &review(&[], "ok", json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(who(&events, 1), pairs(&MACHINE_TWO));
    let opened = of(&events, "step.opened").into_iter().find(|d| d["block"] == "review").unwrap();
    assert_eq!(opened["reviewers"], json!(["m-claude", "m-codex"]), "in the config's order");
    // The model reaches the session.
    let argv = read(&w, &id, "steps/05-review-a1/m-codex/argv.json");
    assert!(argv.contains("gpt-6.3-astra"), "{argv}");
    // The frozen profile is the committed one and the entries, and the log has its hash.
    let frozen = read(&w, &id, "profile.toml");
    let note = format!("\n# Reviewers from the machine config \"{}\" (the profile names none):\n", cfg.display());
    assert_eq!(frozen, format!("{}{note}{MACHINE}", committed_profile(&w)));
    let created = of(&events, "build.created")[0];
    assert_eq!(created["repos"][0]["profile_sha256"], lanefactory::sha256::hex(frozen.as_bytes()));

    // One entry is the class `reviewer` with its keys: one plain review.
    let w = world("rev2-machine-one", "");
    machine_config(&w, "[[reviewers]]\nname = \"codex\"\nruntime = \"codex\"\n");
    w.script("05-review-a1", &review(&[], "ok", json!([])));
    let (id, _) = finished(&start(&w), 0);
    let events = w.log(&id);
    assert_eq!(who(&events, 1), pairs(&[("", "codex")]));
    assert!(!kinds(&events).contains(&"review.recorded"));
}

#[test]
fn the_profiles_reviewers_or_reviewer_class_win_over_the_machine_config() {
    let own = "[[reviewers]]\nname = \"p-one\"\n\n[[reviewers]]\nname = \"p-two\"\nruntime = \"codex\"\n";
    let class = "[classes.reviewer]\nruntime = \"codex\"\n";
    for (tag, profile, want) in
        [("rev2-machine-own", own, pairs(&[("p-one", "claude-code"), ("p-two", "codex")])), ("rev2-machine-class", class, pairs(&[("", "codex")]))]
    {
        let w = world(tag, profile);
        machine_config(&w, MACHINE);
        w.script("05-review-a1", &review(&[], "ok", json!([])));
        let (id, v) = finished(&start(&w), 0);
        assert_eq!(v["outcome"], "pass", "{tag}");
        let events = w.log(&id);
        assert_eq!(who(&events, 1), want, "{tag}");
        assert_eq!(kinds(&events).contains(&"review.recorded"), want.len() == 2, "{tag}");
        assert_eq!(read(&w, &id, "profile.toml"), committed_profile(&w), "{tag}");
    }
}

/// The lanes without a review of the class `reviewer`: no warning, no need for Codex.
#[test]
fn other_lanes_ignore_the_machine_configs_reviewers() {
    let w = World::new("rev2-machine-direct", GATE);
    machine_config(&w, MACHINE);
    w.script("default", &ok_session());
    w.script("04-review-a1", &review(&[], "ok", json!([])));
    assert!(!w.path("bin/codex").exists());
    for lane in ["direct", "skeleton"] {
        let o = w.run(&["start-build", "Add retry", "--lane", lane, "--json"]);
        let (id, v) = finished(&o, 0);
        assert_eq!(v["outcome"], "pass", "{lane}");
        assert!(!stderr(&o).contains("warning"), "{lane}: {}", stderr(&o));
        assert_eq!(read(&w, &id, "profile.toml"), committed_profile(&w), "{lane}");
    }
    // Without an environment file `start-build` itself looks the runtimes up: the feature
    // lane needs Codex, the direct lane does not (its sessions have no script here and end
    // without a result, so the build stops).
    w.commit_profile(GATE);
    let path = std::env::join_paths(std::iter::once(w.path("bin")).chain(std::env::split_paths(&clean_path()))).unwrap();
    let start = |lane: &str| w.cmd(&w.repo(), &["start-build", "Add retry", "--lane", lane, "--json"]).env("PATH", &path).output().unwrap();
    let o = start("feature");
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stdout(&o).contains("runtime codex not found on PATH"), "{}", stdout(&o));
    finished(&start("direct"), 1);
}

#[test]
fn a_resume_keeps_the_machine_reviewers_of_the_start() {
    for (tag, later) in [("rev2-machine-edited", Some("[[reviewers]]\nname = \"other\"\n")), ("rev2-machine-removed", None)] {
        let w = world(tag, "");
        let cfg = machine_config(&w, MACHINE);
        for (name, _) in MACHINE_TWO {
            let here = format!("!touch '{}'", w.path(&format!("{name}.live")).display());
            w.script(&format!("05-review-a1.{name}"), &silent(&[here, "!sleep 300".into()]));
        }
        let driver = w.spawn_start(&["Add retry", "--lane", "feature", "--json"]);
        let id = w.wait_for_build();
        wait_until("both sessions", || MACHINE_TWO.iter().all(|(n, _)| w.path(&format!("{n}.live")).exists()).then_some(()));
        signal(driver.id(), libc::SIGINT);
        assert_eq!(driver.wait_with_output().unwrap().status.code(), Some(130), "{tag}");
        match later {
            Some(text) => std::fs::write(&cfg, text).unwrap(),
            None => std::fs::remove_file(&cfg).unwrap(),
        }
        w.script("06-review-a2", &review(&[], "ok", json!([])));
        let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
        assert_eq!(v["outcome"], "pass", "{tag}");
        assert_eq!(who(&w.log(&id), 2), pairs(&MACHINE_TWO), "{tag}");
    }
}

#[test]
fn refusals_of_the_machine_configs_reviewers_name_that_file() {
    let w = world("rev2-machine-refused", "");
    let entry = |name: &str, more: &str| format!("[[reviewers]]\nname = \"{name}\"\n{more}");
    for (text, want) in [
        (entry("a", "") + &entry("b", "") + &entry("c", ""), "`reviewers` has 3 entries"),
        (entry("Bad", ""), "`reviewers[0].name` = \"Bad\""),
        (entry("a", "") + &entry("a", ""), "is used twice"),
        (entry("a", "colour = \"x\"\n"), "colour"),
        (entry("a", "runtime = \"gemini\"\n"), "`reviewers[0].runtime` = \"gemini\" is unknown"),
        (entry("a", "effort = \"extreme\"\n"), "`reviewers[0].effort` = \"extreme\""),
    ] {
        let cfg = machine_config(&w, &text);
        let o = w.run(&["start-build", "Add retry", "--lane", "feature"]);
        let e = stderr(&o);
        assert_eq!(o.status.code(), Some(2), "{text}: {e}");
        assert!(e.starts_with(&format!("error: {}: ", cfg.display())) && e.contains(want), "{text}: {e}");
        assert!(!e.contains("profile.toml") && e.trim_end().lines().count() == 1, "{text}: {e}");
        assert!(w.build_dirs().is_empty(), "{text}: nothing created");
    }
}
