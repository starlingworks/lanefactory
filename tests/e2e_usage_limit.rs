//! Sessions that end at the account's usage limit, end to end on the fake runtimes, for
//! Claude Code and Codex: the stop, what it reports and the plain resume to a pass; many
//! stops in one build; two reviewers with one at the limit; the streams that only look like
//! a limit; a result accepted before the limit.

mod common;

use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
const CODEX_WORKER: &str = "[classes.worker]\nruntime = \"codex\"\n";
const BOTH: &str = "[[reviewers]]\nname = \"claude\"\n\n[[reviewers]]\nname = \"codex\"\nruntime = \"codex\"\n";

const CLAUDE_TEXT: &str = "You've hit your weekly limit · resets 2am (Europe/Berlin)";
const CLAUDE_RESETS: &str = "2026-12-26T02:00:00.000Z";
const CODEX_TEXT: &str = "You\u{2019}ve hit your usage limit. Upgrade to Pro or try again at Dec 28th, 2026 9:15 PM.";
const CODEX_RESETS: &str = "Dec 28th, 2026 9:15 PM";

fn synthetic(text: &str) -> Value {
    json!({"type": "assistant", "error": "rate_limit", "session_id": "s",
           "message": {"id": "m1", "model": "<synthetic>", "content": [{"type": "text", "text": text}]}})
}

fn claude_limit() -> Vec<Value> {
    let info = json!({"status": "rejected", "resetsAt": 1798250400, "rateLimitType": "seven_day"});
    vec![json!({"type": "rate_limit_event", "rate_limit_info": info, "session_id": "s"}), synthetic(CLAUDE_TEXT)]
}

fn codex_failed(message: &str) -> Vec<Value> {
    vec![
        json!({"type": "thread.started", "thread_id": "t1"}),
        json!({"type": "error", "message": message}),
        json!({"type": "turn.failed", "error": {"message": message}}),
    ]
}

/// A world on the skeleton lane whose sessions commit and report unless said otherwise.
fn world(tag: &str, profile: &str) -> World {
    let w = World::new(tag, &format!("{GATE}{profile}"));
    std::fs::create_dir_all(w.path("streams")).unwrap();
    w.write_env_file("env.sh", &format!("export FAKE_STREAM_DIR=\"{}\"\n", w.path("streams").display()));
    w.script("default", &ok_session());
    w.codex(true);
    w
}

fn stream(w: &World, name: &str, events: &[Value]) {
    let text: String = events.iter().map(|e| format!("{e}\n")).collect();
    std::fs::write(w.path("streams").join(name), text).unwrap();
}

/// The session `name` (`<step folder>` or `<step folder>.<reviewer>`) gives no result and
/// writes `events`.
fn silent(w: &World, name: &str, events: &[Value]) {
    w.script(name, &initialize());
    stream(w, name, events);
}

fn start(w: &World, lane: &str) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", lane, "--json"])
}

/// The payloads of the events of `kind`.
fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

fn interruptions(events: &[Value]) -> Vec<&str> {
    of(events, "step.interrupted").iter().map(|d| d["reason"].as_str().unwrap()).collect()
}

/// One session at its limit: the build stops at once and says so everywhere; the plain
/// resume, by the default pick, runs the step again and passes.
#[test]
fn a_session_at_the_limit_stops_the_build_and_a_plain_resume_passes() {
    for (runtime, profile, events, text, resets) in
        [("claude-code", "", claude_limit(), CLAUDE_TEXT, CLAUDE_RESETS), ("codex", CODEX_WORKER, codex_failed(CODEX_TEXT), CODEX_TEXT, CODEX_RESETS)]
    {
        let w = world(&format!("usage-one-{runtime}"), profile);
        silent(&w, "02-implement-a1", &events);
        let (id, v) = finished(&start(&w, "skeleton"), 4);
        assert_eq!((v["outcome"].as_str(), v["limit_kind"].as_str()), (Some("limit"), Some("usage")), "{v}");
        assert_eq!(v["usage_limit"], json!({"runtime": runtime, "message": text, "resets": resets}));
        let resume = format!("lanefactory resume-build {id}");
        assert_eq!(v["next"], json!([resume, format!("lanefactory cancel-build {id}")]));

        let log = w.log(&id);
        assert!(log.iter().all(|e| e["v"] == 4));
        assert_eq!(of(&log, "session.started").len(), 1, "no second session");
        assert_eq!(interruptions(&log), ["usage-limit"]);
        assert_eq!(
            of(&log, "limit.hit"),
            [&json!({"limit_kind": "usage", "block": "implement", "attempt": 1, "value": 0,
                     "runtime": runtime, "message": text, "resets": resets})]
        );

        let sentence = format!("{runtime}: {text}; resets {resets}");
        let shown = stdout(&w.run(&["show-build", &id]));
        assert!(shown.contains(&format!(" limit: usage\nusage limit: {sentence}\n")), "{shown}");
        assert!(shown.contains("call: implement change a1 interrupted (usage-limit)"), "{shown}");
        let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
        assert_eq!(shown["usage_limit"], v["usage_limit"]);
        let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
        assert!(handoff.contains(&format!("- Limit: usage\n- Usage limit: {sentence}\n")), "{handoff}");

        let o = w.run(&["resume-build", &id, "--answer", "go on"]);
        assert_eq!(o.status.code(), Some(2));
        let want = format!("build {id} stopped at the usage limit and has no question to answer; run {resume}");
        assert!(stderr(&o).contains(&want), "{}", stderr(&o));

        let (same, v) = finished(&w.run(&["resume-build", "--json"]), 0);
        assert_eq!((same, v["outcome"].as_str()), (id.clone(), Some("pass")));
        assert_eq!((&v["limit_kind"], &v["usage_limit"]), (&Value::Null, &Value::Null));
        let blocks: Vec<_> = of(&w.log(&id), "session.started").iter().map(|d| (d["block"].clone(), d["attempt"].clone())).collect();
        assert_eq!(blocks, [(json!("implement"), json!(1)), (json!("implement"), json!(2))]);
        let brief = std::fs::read_to_string(w.build(&id).join("steps/04-implement-a2/brief.md")).unwrap();
        assert!(brief.contains("ended without an accepted change"), "{brief}");
    }
}

/// More stops than the lane takes attempts (3): each resume runs,
/// and then one ending without a result is still only the first of its row.
#[test]
fn many_stops_use_up_neither_the_sessions_nor_the_cap() {
    for (runtime, profile, events) in [("claude-code", "", claude_limit()), ("codex", CODEX_WORKER, codex_failed(CODEX_TEXT))] {
        let w = world(&format!("usage-many-{runtime}"), profile);
        // Setup is step 1; every stop is an implement and a record step.
        for n in 1..=6 {
            silent(&w, &format!("{:02}-implement-a{n}", 2 * n), &events);
        }
        w.script("14-implement-a7", &initialize());
        let (id, _) = finished(&start(&w, "skeleton"), 4);
        for n in 2..=6 {
            let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 4);
            assert_eq!(v["limit_kind"], "usage", "stop {n}: {v}");
        }
        let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
        assert_eq!(v["outcome"], "pass");
        let log = w.log(&id);
        assert_eq!(of(&log, "session.started").len(), 8);
        let closed = interruptions(&log);
        assert_eq!((&closed[..6], &closed[6..]), (&["usage-limit"; 6][..], &["no-result"][..]));
    }
}

/// The feature lane with a Claude Code and a Codex reviewer.
fn review_world(tag: &str) -> World {
    let w = world(tag, BOTH);
    let note = "## Problem\\n\\nx\\n\\n## Approach\\n\\nx\\n\\n## Files\\n\\n- README\\n- retry.txt (new)\\n\\n\
                ## Acceptance\\n\\n- x\\n\\n## Out of scope\\n\\nx\\n";
    let mut design = initialize();
    design.push(format!("!mkdir -p .lanefactory && printf '{note}' > {DRAFT_PATH}"));
    design.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    w.script("02-design-a1", &design);
    w
}

fn review(findings: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": findings})));
    s
}

/// The reviewers' names of the sessions of the review attempt `n`, sorted.
fn reviewers(log: &[Value], n: u64) -> Vec<&str> {
    let all = of(log, "session.started");
    let mut who: Vec<&str> = all.iter().filter(|d| d["block"] == "review" && d["attempt"] == n).map(|d| d["reviewer"].as_str().unwrap()).collect();
    who.sort();
    who
}

#[test]
fn a_reviewer_at_the_limit_stops_the_build_though_the_other_accepts() {
    for (limited, other, runtime, events) in [("claude", "codex", "claude-code", claude_limit()), ("codex", "claude", "codex", codex_failed(CODEX_TEXT))] {
        let w = review_world(&format!("usage-rev-ok-{limited}"));
        silent(&w, &format!("05-review-a1.{limited}"), &events);
        w.script(&format!("05-review-a1.{other}"), &review(json!([])));
        w.script("07-review-a2", &review(json!([])));
        let (id, v) = finished(&start(&w, "feature"), 4);
        assert_eq!((v["limit_kind"].as_str(), v["usage_limit"]["runtime"].as_str()), (Some("usage"), Some(runtime)), "{v}");
        let log = w.log(&id);
        assert_eq!(interruptions(&log), ["usage-limit"]);
        assert_eq!((reviewers(&log, 1).len(), reviewers(&log, 2).len()), (2, 0));
        let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
        assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
        assert_eq!(reviewers(&w.log(&id), 2), ["claude", "codex"], "the resume runs both");
    }
}

/// The usage limit of one reviewer decides over the failed review of the other.
#[test]
fn a_reviewer_at_the_limit_decides_over_a_failed_review() {
    let w = review_world("usage-rev-failed");
    silent(&w, "05-review-a1.codex", &codex_failed(CODEX_TEXT));
    let mut failed = initialize();
    failed.push(call(1, "result", json!({"status": "fail", "summary": "cannot review", "findings": []})));
    w.script("05-review-a1.claude", &failed);
    let (_, v) = finished(&start(&w, "feature"), 4);
    assert_eq!(v["limit_kind"], "usage");
}

#[test]
fn a_rejection_wins_over_the_other_reviewers_limit() {
    for (limited, other, events) in [("claude", "codex", claude_limit()), ("codex", "claude", codex_failed(CODEX_TEXT))] {
        let w = review_world(&format!("usage-rev-rejected-{limited}"));
        silent(&w, &format!("05-review-a1.{limited}"), &events);
        let blocking = json!([{"severity": "blocking", "text": "no upper bound", "where": "retry.txt:1"}]);
        w.script(&format!("05-review-a1.{other}"), &review(blocking));
        w.script("08-review-a2", &review(json!([])));
        let (id, v) = finished(&start(&w, "feature"), 0);
        assert_eq!(v["outcome"], "pass");
        let log = w.log(&id);
        assert!(of(&log, "step.interrupted").is_empty() && of(&log, "limit.hit").is_empty());
        let verdicts: Vec<_> = of(&log, "step.result").into_iter().filter(|d| d["block"] == "review").map(|d| d["verdict"].clone()).collect();
        assert_eq!(verdicts, ["rejected", "ok"]);
    }
}

/// Streams that only look like a limit keep the rules of an ending without a result: one
/// rerun, then a stop without an outcome.
#[test]
fn what_is_not_the_usage_limit_is_rerun_and_then_stops_the_build() {
    let throttle = synthetic("API Error: Server is temporarily limiting requests (not your usage limit)");
    let allowed = |status: &str| {
        let info = json!({"status": status, "overageStatus": "rejected", "resetsAt": 1798250400});
        json!({"type": "rate_limit_event", "rate_limit_info": info, "session_id": "s"})
    };
    for (tag, profile, first, second) in [
        ("throttle", "", vec![throttle.clone()], vec![throttle]),
        ("allowed", "", vec![allowed("allowed")], vec![allowed("allowed_warning")]),
        ("codex", CODEX_WORKER, codex_failed("stream disconnected"), codex_failed("429 Too Many Requests")),
    ] {
        let w = world(&format!("usage-not-{tag}"), profile);
        silent(&w, "02-implement-a1", &first);
        silent(&w, "03-implement-a2", &second);
        let (id, v) = finished(&start(&w, "skeleton"), 1);
        assert_eq!((&v["outcome"], &v["usage_limit"]), (&Value::Null, &Value::Null), "{tag}");
        assert_eq!(interruptions(&w.log(&id)), ["no-result", "no-result"], "{tag}");
    }
}

#[test]
fn an_accepted_result_wins_over_a_limit_in_the_stream() {
    for (runtime, profile, events) in [("claude-code", "", claude_limit()), ("codex", CODEX_WORKER, codex_failed(CODEX_TEXT))] {
        let w = world(&format!("usage-result-{runtime}"), profile);
        stream(&w, "02-implement-a1", &events);
        let (id, v) = finished(&start(&w, "skeleton"), 0);
        assert_eq!(v["outcome"], "pass");
        assert!(of(&w.log(&id), "limit.hit").is_empty());
    }
}
