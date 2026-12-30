//! `lane.reset` in real builds on the fake runtime: where it may go, what stays behind it, and
//! which checks and reviews count at a commit that is reached again. The crashes in the middle of
//! a reset are in `reset_crash.rs`.

mod common;

use common::git;
use common::world::*;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";

/// A world where the reviews of the attempts `a` and `b` say what is given.
fn world(tag: &str, a: &[(&str, &str)], b: &[(&str, &str)]) -> World {
    let w = World::new(tag, GATE);
    w.script("default", &ok_session());
    w.reviews_accept();
    w.sessions_of("a_review", &review_session(a));
    w.sessions_of("b_review", &review_session(b));
    w
}

const NO: &[(&str, &str)] = &[("blocking", "the retry never stops")];

fn main_of(body: &[&str]) -> String {
    format!("def main(lane):\n    {}\n", body.join("\n    "))
}

/// An attempt in the scope `name`, tested and reviewed; its head is the variable `name`.
fn attempt(name: &str) -> String {
    format!("with lane.scope('{name}'):\n        lane.change()\n        lane.check()\n        lane.review()\n    {name} = lane.head")
}

/// `start-build` with the lane `text`; the build id.
fn start(w: &World, text: &str, exit: i32) -> String {
    let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", text), "--json"]);
    assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
    w.only_build()
}

/// `resume-build ID --from CALL --script` with the lane `text`.
fn go_back(w: &World, id: &str, call: &str, text: &str, exit: i32) {
    let o = w.run(&["resume-build", id, "--from", call, "--script", &w.lane("fixed.py", text), "--json"]);
    assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The commit the change `label` made, in its newest step.
fn made(log: &[Value], label: &str) -> String {
    commit_of(of(log, "step.result").into_iter().rfind(|d| d["block"] == label && d["detail"] == "change").unwrap()).to_string()
}

/// The newest `script.stopped`: reason, call, line and message.
fn stop(w: &World, id: &str) -> [String; 4] {
    let log = w.log(id);
    let d = of(&log, "script.stopped").pop().unwrap_or_else(|| panic!("no stop: {log:#?}"));
    ["reason", "call", "line", "message"].map(|k| d[k].as_str().unwrap_or("").to_string())
}

/// Branch and worktree of the build stand at `commit` with nothing beside it.
fn is_at(w: &World, id: &str, commit: &str) {
    let wt = w.root().join("worktrees").join(id);
    assert_eq!(git(&wt, &["symbolic-ref", "HEAD"]), format!("refs/heads/lanefactory/{id}"));
    assert_eq!((git(&wt, &["rev-parse", "HEAD"]), git(&wt, &["status", "--porcelain"])), (commit.to_string(), String::new()));
}

#[test]
fn an_accepted_attempt_passes_after_a_reset_and_nothing_is_tested_again() {
    let w = world("reset-accepted", &[], NO);
    let lane = main_of(&[
        &attempt("a"),
        "lane.reset(lane.base)",
        "assert lane.head == lane.base",
        &attempt("b"),
        "lane.reset(a)",
        "assert lane.head == a",
        "again = lane.check()",
        "assert again.ok",
        "lane.finish()",
    ]);
    let id = start(&w, &lane, 0);
    let log = w.log(&id);
    let (a, b) = (made(&log, "a/implement"), made(&log, "b/implement"));
    is_at(&w, &id, &a);
    let base = log[0]["data"]["repos"][0]["base"].as_str().unwrap();
    assert_eq!(git(&w.repo(), &["rev-parse", &format!("{b}^")]), base, "the second attempt starts anew");
    assert_eq!(of(&log, "verify.recorded").len(), 2, "one test run per attempt");
    assert!(of(&log, "step.opened").iter().all(|d| d["block"] != "final-check"));

    let set = of(&log, "head.set");
    let refs = |d: &Value| d["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(set.iter().map(|d| (&d["was"]["main"], &d["to"]["main"])).collect::<Vec<_>>(), [(&json!(a), &json!(base)), (&json!(b), &json!(a))]);
    let kept: Vec<(String, String)> = set.iter().flat_map(|d| refs(d)).zip([a.clone(), b.clone()]).collect();
    assert_eq!(w.saved(), kept, "each head that was left has its ref, named in the log");
    let results: Vec<&Value> = of(&log, "step.result").into_iter().filter(|d| d["detail"] == "reset").collect();
    assert_eq!(results.iter().map(|d| (&d["verdict"], &d["to"]["main"])).collect::<Vec<_>>(), [(&json!("ok"), &json!(base)), (&json!("ok"), &json!(a))]);
    assert_eq!(of(&log, "outcome.set")[0]["review"], "ok");

    // The reports: both resets, and of tests and reviews what was said of the final commit.
    let shown = stdout(&w.run(&["show-build", &id]));
    let line = format!("  reset: head {a}, was {b}; kept as {}\n", kept[1].0);
    assert!(shown.contains("call: reset#2 reset a1 ok") && shown.contains(&line), "{shown}");
    let v: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    let step = v["steps"].as_array().unwrap().iter().find(|s| s["call"] == "reset#2").unwrap();
    assert_eq!((&step["op"], &step["reset"]), (&json!("reset"), &json!({"head": a, "was": b, "refs": [kept[1].0]})));
    assert_eq!(v["findings"], json!({"blocking": 0, "minor": 0}), "{v}");
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains(&format!("- Commit {a}, verdict ok")) && !handoff.contains("## Open findings"), "{handoff}");
}

#[test]
fn a_rejected_attempt_does_not_pass_after_a_reset() {
    for finish in ["lane.finish()", "lane.finish(review=False)"] {
        let w = world("reset-rejected", NO, &[]);
        let id = start(&w, &main_of(&[&attempt("a"), "lane.reset(lane.base)", &attempt("b"), "lane.reset(a)", finish]), 1);
        let [reason, call, _, message] = stop(&w, &id);
        assert_eq!((reason.as_str(), call.as_str()), ("refused", "finish"));
        assert!(message.contains("the newest review of a/review rejected the final commit"), "{message}");
        is_at(&w, &id, &made(&w.log(&id), "a/implement"));
        assert!(of(&w.log(&id), "outcome.set").is_empty());
    }
}

/// A target need not be an ancestor of the head; it may be a text; the head itself is no move.
#[test]
fn a_reset_goes_to_every_recorded_head() {
    let w = world("reset-targets", &[], &[]);
    let lane = main_of(&[
        "lane.change('a')",
        "a = lane.head",
        "lane.change('b')",
        "b = lane.head",
        "lane.reset(a)",
        "lane.change('c')",
        "with lane.scope('back'):",
        "    lane.reset(str(b))",
        "assert lane.head == b",
        "lane.reset(b)",
        "lane.check()",
        "lane.review()",
        "lane.finish()",
    ]);
    let id = start(&w, &lane, 0);
    let log = w.log(&id);
    let (b, c) = (made(&log, "b"), made(&log, "c"));
    is_at(&w, &id, &b);
    assert_eq!(git(&w.repo(), &["rev-parse", &format!("{b}^")]), git(&w.repo(), &["rev-parse", &format!("{c}^")]));
    assert_eq!(of(&log, "head.set").iter().map(|d| d["block"].as_str().unwrap()).collect::<Vec<_>>(), ["reset", "back/reset"]);
    let resets: Vec<String> = closed(&log).into_iter().filter(|s| s.contains("reset")).collect();
    assert_eq!(resets, ["reset#1 ok", "back/reset#1 ok", "reset#2 ok"]);
    assert_eq!(w.saved().into_iter().map(|(_, c)| c).collect::<Vec<_>>(), [b, c]);
}

#[test]
fn a_reset_to_anything_else_stops_the_build_and_moves_nothing() {
    let cases = [
        ("'0' * 40", "refused", "reset cannot go to 0000000000000000000000000000000000000000: it takes the whole id"),
        ("str(lane.head)[:12]", "refused", "it takes the whole id of the base commit or of a head this build recorded"),
        ("'main'", "refused", "reset cannot go to main: "),
        ("{'other': 'x'}", "script-error", "to must be a snapshot or the id of a commit"),
    ];
    in_parallel(&cases, |&(to, reason, why)| {
        let w = world("reset-refused", &[], &[]);
        let id = start(&w, &main_of(&["lane.change('a')", &format!("lane.reset({to})"), "lane.finish()"]), 1);
        let [got, call, line, message] = stop(&w, &id);
        assert_eq!((got.as_str(), line.as_str()), (reason, "lane.py:3"), "{to}");
        assert!(message.contains(why), "{to}: {message}");
        assert!(reason != "refused" || call == "reset", "{to}: {call}");
        let log = w.log(&id);
        assert_eq!(closed(&log), ["setup#1 ok", "a#1 ok"], "{to}");
        assert_eq!((of(&log, "head.set").len(), w.saved()), (0, vec![]), "{to}");
        is_at(&w, &id, &made(&log, "a"));
    });
}

/// A commit that only a saved ref has, and a head only dropped calls had, are no targets.
#[test]
fn a_saved_or_dropped_commit_is_no_target() {
    // The command commits by itself: the engine keeps that under a ref and stops.
    let w = world("reset-saved", &[], &[]);
    let own = "git -c user.name=x -c user.email=x@localhost commit -q --allow-empty -m own";
    let id = start(&w, &main_of(&["lane.change('a')", &format!("lane.run('own', ['sh', '-c', {own:?}])"), "lane.finish()"]), 1);
    let (_, commit) = w.saved().pop().expect("the commit is kept");
    go_back(&w, &id, "own", &main_of(&["lane.change('a')", &format!("lane.reset('{commit}')"), "lane.finish()"]), 1);
    let [reason, _, _, message] = stop(&w, &id);
    assert!(reason == "refused" && message.contains(&format!("cannot go to {commit}")), "{message}");
    is_at(&w, &id, &made(&w.log(&id), "a"));

    let w = world("reset-dropped", &[], &[]);
    let id = start(&w, &main_of(&["lane.change('a')", "lane.change('b')", "lane.fail('no')"]), 1);
    let b = made(&w.log(&id), "b");
    go_back(&w, &id, "b", &main_of(&["lane.change('a')", &format!("lane.reset('{b}')"), "lane.finish()"]), 1);
    let [reason, call, _, message] = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("refused", "reset"));
    assert!(message.contains(&format!("cannot go to {b}")), "{message}");
}

/// `--from` takes the head the log has before the call, whatever a reset did before or after.
#[test]
fn from_goes_back_to_the_snapshot_before_the_call() {
    let calls = ["lane.change('a')", "a = lane.head", "lane.change('b')", "lane.reset(a)", "lane.change('c')"];
    // The call, what is left of the lane before it, and the change whose commit is head again.
    let cases = [("a", 0, None), ("b", 2, Some("a")), ("reset", 3, Some("b")), ("c", 4, Some("a"))];
    in_parallel(&cases, |&(call, left, at)| {
        let w = world("reset-from", &[], &[]);
        let id = start(&w, &main_of(&[&calls[..], &["lane.fail('no')"]].concat()), 1);
        let log = w.log(&id);
        let last = made(&log, "c");
        let want = at.map_or_else(|| log[0]["data"]["repos"][0]["base"].as_str().unwrap().to_string(), |l| made(&log, l));
        go_back(&w, &id, call, &main_of(&[&calls[..left], &["lane.fail('again')"]].concat()), 1);
        let log = w.log(&id);
        let back = &of(&log, "corrected")[0]["back"];
        assert_eq!((&back["head"]["main"], &back["was"]["main"]), (&json!(want), &json!(last)), "{call}");
        is_at(&w, &id, &want);
        // No head is lost, those of the dropped calls neither.
        let refs = w.saved();
        let args: Vec<&str> = std::iter::once("rev-list").chain(refs.iter().map(|(r, _)| r.as_str())).collect();
        let kept = git(&w.repo(), &args);
        assert!(["a", "b", "c"].iter().all(|l| kept.contains(&made(&log, l))), "{call}");
    });
}

/// The same commit is reached again by a reset after a correction: what kept calls found of it
/// counts, what dropped calls found does not.
#[test]
fn evidence_of_a_commit_reached_again_is_that_of_the_kept_calls() {
    // Kept: check and review of `a` come before the call that is dropped.
    let w = world("reset-kept", &[], &[]);
    let id = start(&w, &main_of(&[&attempt("a"), "lane.change('b')", "lane.fail('no')"]), 1);
    go_back(&w, &id, "b", &main_of(&[&attempt("a"), "lane.change('c')", "lane.reset(a)", "lane.check()", "lane.finish()"]), 0);
    let log = w.log(&id);
    assert_eq!((of(&log, "verify.recorded").len(), of(&log, "outcome.set").pop().unwrap()["review"].clone()), (1, json!("ok")));
    is_at(&w, &id, &made(&log, "a/implement"));

    // Dropped: they come after the reset that is dropped.
    let judged = ["lane.change('a')", "a = lane.head", "lane.change('b')", "lane.reset(a)", "lane.check()", "lane.review('a_review')"];
    let dropped = |findings: &[(&str, &str)], finish: &str, exit: i32| {
        let w = world("reset-unkept", findings, &[]);
        let id = start(&w, &main_of(&[&judged[..], &["lane.fail('no')"]].concat()), 1);
        go_back(&w, &id, "reset", &main_of(&[&judged[..4], &[finish]].concat()), exit);
        let log = w.log(&id);
        is_at(&w, &id, &made(&log, "a"));
        (w, id, log)
    };
    let (w, id, _) = dropped(&[], "lane.finish()", 1);
    let [reason, _, _, message] = stop(&w, &id);
    assert!(reason == "refused" && message.contains("no review of the final commit"), "{message}");
    let (_, _, log) = dropped(NO, "lane.finish(review=False)", 0);
    assert_eq!(of(&log, "outcome.set").pop().unwrap()["review"], "none");
    assert_eq!(of(&log, "verify.recorded").len(), 2, "the dropped check does not count either");
}

/// A script that runs again is told of a finished reset from the log, and head is its target.
#[test]
fn a_finished_reset_is_replayed() {
    let w = world("reset-replay", &[], &[]);
    let mark = w.path("mark");
    let id = start(
        &w,
        &main_of(&[
            "lane.change('a')",
            "a = lane.head",
            "lane.change('b')",
            "lane.reset(a)",
            "assert lane.head == a",
            &format!("if not __import__('os').path.exists({:?}): raise ValueError('oops')", mark.to_str().unwrap()),
            "lane.review()",
            "lane.finish()",
        ]),
        1,
    );
    let before = w.saved();
    std::fs::write(&mark, "").unwrap();
    finished(&w.run(&["resume-build", &id, "--json"]), 0);
    let log = w.log(&id);
    assert_eq!((of(&log, "head.set").len(), w.saved()), (1, before));
    is_at(&w, &id, &made(&log, "a"));
}

/// A repair after a reset is told of the commit it starts from: the rejection it names, and not
/// the open findings of the attempt that was left.
#[test]
fn a_repair_after_a_reset_hears_nothing_of_the_other_attempt() {
    let w = World::new("reset-repair", "[[tests]]\nrun = [\"sh\", \"-c\", \"! grep -q implement retry.txt\"]\n");
    w.script("default", &ok_session());
    w.sessions_of("other_review", &review_session(&[("blocking", "the other attempt is wrong")]));
    let lane = main_of(&[
        "lane.change('first')",
        "first = lane.head",
        "lane.change('second')",
        "lane.review('other_review')",
        "lane.reset(first)",
        "lane.change()",
        "failed = lane.check()",
        "assert not failed.ok",
        "lane.change('fix', repair=failed)",
        "lane.fail('enough')",
    ]);
    let id = start(&w, &lane, 1);
    let log = w.log(&id);
    let dir = of(&log, "step.opened").into_iter().find(|d| d["block"] == "fix").unwrap()["dir"].as_str().unwrap().to_string();
    let brief = std::fs::read_to_string(w.build(&id).join(dir).join("brief.md")).unwrap();
    assert!(!brief.contains("the other attempt is wrong"), "{brief}");
}

/// Back at a rejected attempt, its repair answers the findings of its own review, although that
/// of the other attempt is newer.
#[test]
fn a_dispute_after_a_reset_answers_the_review_it_repairs() {
    let w = world("reset-dispute", NO, &[("blocking", "one"), ("blocking", "two")]);
    let mut disputes = initialize();
    disputes.push("!true".into());
    let data = json!({"responses": ["it stops after three tries"]});
    disputes.push(call(1, "result", json!({"status": "ok", "summary": "disputed", "commit": "@HEAD@", "data": data})));
    w.sessions_of("fix", &disputes);
    let a = attempt("a").replace("lane.review()", "said = lane.review()");
    let lane = main_of(&[
        &a,
        "lane.reset(lane.base)",
        &attempt("b"),
        "lane.reset(a)",
        "fix = lane.change('fix', repair=said)",
        "assert fix.unchanged and lane.head == a",
        "lane.fail('enough')",
    ]);
    let id = start(&w, &lane, 1);
    assert!(closed(&w.log(&id)).contains(&"fix#1 ok".to_string()), "{:?}", closed(&w.log(&id)));
}

/// `done` after a reset to the base says nothing of the commit that was left; `fail` there still
/// has the newest review.
#[test]
fn a_build_that_is_done_reports_no_review_of_a_commit_it_left() {
    for (end, exit, review, findings) in
        [("lane.done('not worth it')", 0, "unreviewed", Value::Null), ("lane.fail('not worth it')", 1, "rejected", json!({"blocking": 1, "minor": 0}))]
    {
        let w = world("reset-done", NO, &[]);
        let lane = w.lane("lane.py", &main_of(&[&attempt("a"), "lane.reset(lane.base)", end]));
        let (id, line) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), exit);
        assert_eq!((&line["review"], &line["findings"]), (&json!(review), &findings), "{line}");
        let shown: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
        assert_eq!((&shown["review"], &shown["findings"]), (&json!(review), &findings), "{shown}");
        let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
        assert_eq!(handoff.contains("## Open findings"), exit == 1, "{handoff}");
    }
}
