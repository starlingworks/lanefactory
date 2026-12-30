//! The calls of a lane script in real builds on the fake runtime: every argument with a value
//! that is not its default, every field of every result, and each way a call can go wrong. A
//! lane asserts what it sees, so a build that passes has seen it; most builds run once through
//! and once with their driver killed at every step, where each run of the script replays what
//! the runs before it did.

mod common;

use std::path::Path;

use common::world::*;
use common::{fixture, git};
use lanefactory::brief::{ENDING_UNCHANGED, LANE_REVIEW_LEAD};
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
/// Rejects the state with exactly one line in `retry.txt`: a line per change session.
const NOT_ONE: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 1\"]\n";
const REJECTS: &str = "[[tests]]\nrun = [\"false\"]\n";
const PASSES: &str = "[[tests]]\nrun = [\"true\"]\n";
const PLAIN: &str = "def main(lane):\n    lane.change()\n    lane.check()\n    lane.review()\n    lane.finish()\n";

fn world(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    ready(&w);
    w
}

fn ready(w: &World) {
    w.script("default", &ok_session());
    w.sessions_of("review", &review_session(&[]));
    w.sessions_of("plan", &design_session());
}

/// A session whose one result is `args`.
fn answers(args: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push("!true".into());
    s.push(call(2, "result", args));
    s
}

fn main_of(body: &[&str]) -> String {
    format!("from pathlib import Path\nfrom lanefactory import accepted, Failed\ndef main(lane):\n    {}\n", body.join("\n    "))
}

/// The build's last `outcome.set`.
fn ending(w: &World, id: &str) -> Value {
    w.log(id).iter().rev().find(|e| e["kind"] == "outcome.set").unwrap()["data"].clone()
}

/// The newest `script.stopped`: reason, call, line and message.
fn stop(w: &World, id: &str) -> (String, String, String, String) {
    let log = w.log(id);
    let d = &log.iter().rev().find(|e| e["kind"] == "script.stopped").unwrap_or_else(|| panic!("no stop: {log:#?}"))["data"];
    let text = |k: &str| d[k].as_str().unwrap_or("").to_string();
    (text("reason"), text("call"), text("line"), text("message"))
}

/// The brief of the newest step of `block` in its `use_n`-th use.
fn brief(w: &World, id: &str, block: &str, use_n: u64) -> String {
    let log = w.log(id);
    let opened = log.iter().rev().filter(|e| e["kind"] == "step.opened").map(|e| &e["data"]);
    let step = opened.into_iter().find(|d| d["block"] == block && d["use"] == use_n).unwrap();
    std::fs::read_to_string(w.build(id).join(step["dir"].as_str().unwrap()).join("brief.md")).unwrap()
}

/// The body of a section of a brief, up to the next heading of its level outside a fence.
fn section<'a>(brief: &'a str, heading: &str) -> Option<&'a str> {
    let start = brief.find(&format!("\n# {heading}\n"))? + heading.len() + 5;
    let rest = &brief[start..];
    let order = [
        "Lane instructions",
        "Inputs",
        "Review brief",
        "Answers",
        "Draft",
        "Design",
        "Files",
        "Repair",
        "Gates",
        "Diff",
        "Earlier findings",
        "Data",
        "Worktree",
    ];
    let next = order.iter().filter_map(|h| rest.find(&format!("\n# {h}"))).min().unwrap_or(rest.len());
    Some(rest[..next].trim())
}

fn handoff(w: &World, id: &str) -> String {
    std::fs::read_to_string(w.build(id).join("handoff.md")).unwrap()
}

const LIVE_AND_KILLED: [bool; 2] = [false, true];

/// `design`, `change`, `check` and `review` with every argument, and all of their results.
#[test]
fn prompts_and_inputs_reach_the_briefs_and_the_results_come_back() {
    let lane = main_of(&[
        "plan = lane.design('plan', prompt='Plan small.', inputs=['Ask nobody.', Path('style.md')])",
        "assert (plan.call, plan.verdict, plan.summary) == ('plan', 'ok', 'retry design')",
        "assert plan.note.startswith('## Problem\\n') and plan.note.endswith('Backoff.\\n')",
        "assert lane.head == lane.base",
        "one = lane.change('fix', prompt='Do the first part.', inputs=[plan, Path('sub/more.md')])",
        "assert (one.call, one.verdict, one.summary) == ('fix', 'ok', 'appended to retry.txt')",
        "assert one.files == ['retry.txt'] and one.commit == str(lane.head) and not one.unchanged and one.data is None",
        "tests = lane.check('unit')",
        "assert (tests.call, tests.verdict, tests.ok) == ('unit', 'rejected', False) and tests.summary == 'tests entry 0 did not pass'",
        "assert tests.failures == [{'gate': 'tests', 'index': 0, 'result': 'fail'}]",
        "lane.change('fix', prompt='Go on.', inputs=[plan, one, tests], repair=tests)",
        "seen = lane.review('look', prompt='Look at the names.', inputs=[plan, 'A text.'])",
        "assert (seen.call, seen.verdict, seen.summary, seen.ok) == ('look', 'rejected', 'reviewed', False)",
        "assert seen.findings == [{'severity': 'blocking', 'text': 'a bad name', 'where': 'retry.txt:1'}]",
        "lane.change('mend', inputs=[seen], repair=seen)",
        "again = lane.check('unit')",
        "assert again.ok and again.failures == [] and again.summary == 'the checks passed' and again.call == 'unit#2'",
        "assert lane.review(inputs=[seen, again]).ok",
        "lane.finish()",
    ]);
    let briefs = |w: &World, id: &str| {
        let plan = brief(w, id, "plan", 1);
        assert_eq!(section(&plan, "Lane instructions"), Some("Plan small."));
        let inputs = section(&plan, "Inputs").unwrap();
        assert!(inputs.contains("## Input 1: a text\n\n```text\nAsk nobody.\n```"), "{inputs}");
        assert!(inputs.contains("## Input 2: the file style.md of the lane\n\n```text\nShort names.\n```"), "{inputs}");
        assert_eq!(section(&plan, "Design"), None);

        let one = brief(w, id, "fix", 1);
        assert_eq!(section(&one, "Lane instructions"), Some("Do the first part."));
        assert!(section(&one, "Inputs").unwrap().contains("## Input 1: the file sub/more.md of the lane\n\n```text\nMore.\n```"));
        let note: String = NOTE.iter().map(|l| format!("{l}\n")).collect();
        assert!(section(&one, "Design").unwrap().ends_with(&format!("```markdown\n{note}```")));
        assert!(section(&one, "Files").unwrap().ends_with("- README: 1 line\n- src/retry.rs: new"));
        assert!(one.ends_with(ENDING_UNCHANGED));

        let two = brief(w, id, "fix", 2);
        let inputs = section(&two, "Inputs").unwrap();
        assert!(inputs.contains("## Input 1: the result of `fix` (change)\n\nVerdict: ok\nSummary: appended to retry.txt\n"), "{inputs}");
        assert!(inputs.contains("## Input 2: the result of `unit` (check)\n\nVerdict: rejected\n- tests entry 0: fail, output in /"), "{inputs}");
        assert!(section(&two, "Repair").unwrap().contains("rejected by the `tests` gate"));

        let look = brief(w, id, "look", 1);
        assert_eq!(section(&look, "Lane instructions"), Some(format!("{LANE_REVIEW_LEAD}\n\nLook at the names.").as_str()));
        assert!(section(&look, "Inputs").unwrap().contains("## Input 1: a text\n\n```text\nA text.\n```"));
        assert!(section(&look, "Design").is_some() && section(&look, "Files").is_none());
        assert!(!look.contains(ENDING_UNCHANGED.trim()));

        let mend = brief(w, id, "mend", 1);
        let finding = "## Input 1: the result of `look` (review)\n\nVerdict: rejected\nSummary: reviewed\nFindings:\n- blocking (retry.txt:1): a bad name";
        assert!(section(&mend, "Inputs").unwrap().contains(finding), "{mend}");
        assert_eq!(section(&mend, "Lane instructions"), None);
        assert_eq!(section(&mend, "Design"), None, "only what the call is given");
        assert!(section(&brief(w, id, "review", 1), "Inputs").unwrap().contains("## Input 2: the result of `unit#2` (check)\n\nVerdict: ok"));
    };
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("calls-inputs", NOT_ONE);
        w.sessions_of("look", &review_session(&[("blocking", "a bad name")]));
        let file = w.lane("lane.py", &lane);
        std::fs::write(w.path("lanes/style.md"), "Short names.\n").unwrap();
        std::fs::create_dir(w.path("lanes/sub")).unwrap();
        std::fs::write(w.path("lanes/sub/more.md"), "More.").unwrap();
        let id = w.build_to_the_end(&file, killed, 0);
        briefs(&w, &id);
        assert!(!w.build(&id).join("design.md").exists(), "a design of a script keeps its note in its step");
    });
}

/// Two designs in one build: each result keeps its own note.
#[test]
fn every_design_keeps_its_note() {
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("calls-designs", GATE);
        let mut other = design_session();
        let lines: Vec<&str> = NOTE.iter().map(|l| if *l == "Backoff." { "Jitter." } else { *l }).collect();
        other[3] = write_draft(&lines);
        w.sessions_of("other", &other);
        let lane = main_of(&[
            "a = lane.design('plan')",
            "b = lane.design('other', inputs=[a])",
            "assert a.note.endswith('Backoff.\\n') and b.note.endswith('Jitter.\\n')",
            "lane.change(inputs=[a])",
            "lane.review()",
            "lane.finish()",
        ]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        assert!(section(&brief(&w, &id, "other", 1), "Design").unwrap().contains("Backoff."));
        let design = brief(&w, &id, "implement", 1);
        assert!(section(&design, "Design").unwrap().contains("Backoff.") && !design.contains("Jitter."));
    });
}

/// A design that asks: the draft goes to the next try of the same call, not to a later design.
#[test]
fn a_design_can_ask_and_goes_on_with_its_draft() {
    let w = world("calls-design-asks", GATE);
    let mut asks = initialize();
    asks.push(write_draft(&["## Problem", "Half a note."]));
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "unsure", "question": "Which port?"})));
    w.script("02-plan-a1", &asks);
    let lane = w.lane("lane.py", &main_of(&["lane.design('plan')", "lane.design('plan')", "lane.change()", "lane.review()", "lane.finish()"]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), 3);
    assert_eq!((v["outcome"].as_str(), v["question"].as_str()), (Some("blocked"), Some("Which port?")));
    finished(&w.run(&["resume-build", &id, "--answer", "8080", "--json"]), 0);
    let first = brief(&w, &id, "plan", 1);
    assert!(section(&first, "Draft").unwrap().contains("Half a note.") && section(&first, "Answers").unwrap().contains("8080"));
    assert_eq!(section(&brief(&w, &id, "plan", 2), "Draft"), None);
}

/// `unchanged`: the start commit is a result when the session says so and left no trace.
#[test]
fn a_change_may_end_unchanged() {
    let same = |data: Value| answers(json!({"status": "ok", "summary": "nothing to do", "commit": "@HEAD@", "data": data}));
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("calls-unchanged", GATE);
        w.sessions_of("maybe", &same(json!({"unchanged": true})));
        let lane = main_of(&[
            "none = lane.change('maybe')",
            "assert none.unchanged is True and none.files == [] and none.commit == str(lane.base) == str(lane.head)",
            "assert (none.verdict, none.summary) == ('ok', 'nothing to do')",
            "lane.change()",
            "again = lane.change('maybe')",
            "assert again.unchanged and again.commit == str(lane.head) != str(lane.base)",
            "lane.review()",
            "lane.finish()",
        ]);
        w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
    });

    // Without the word for it, and with a file left, the commit is refused.
    let refused = |w: &World, id: &str| std::fs::read_to_string(w.build(id).join("steps/02-implement-a1/refused.jsonl")).unwrap();
    let start = |w: &World, lane: &str| {
        let o = w.run(&["start-build", "Add retry", "--lane", lane, "--json"]);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        w.only_build()
    };
    let then_work = |first: Vec<String>| {
        let mut s = first;
        s.push("!git clean -fdq".into());
        s.push(COMMIT.into());
        s.push(call(3, "result", json!({"status": "ok", "summary": "done", "commit": "@HEAD@"})));
        s
    };
    let w = world("calls-unchanged-silent", GATE);
    w.script("02-implement-a1", &then_work(same(json!({"unchanged": false}))));
    let id = start(&w, &w.lane("lane.py", PLAIN));
    assert_eq!(refused(&w, &id).lines().count(), 1);

    let w = world("calls-unchanged-dirty", GATE);
    let mut dirty = same(json!({"unchanged": true}));
    dirty[3] = "!echo x > stray.txt".into();
    w.script("02-implement-a1", &then_work(dirty));
    let id = start(&w, &w.lane("lane.py", PLAIN));
    assert!(refused(&w, &id).contains("stray.txt"), "{}", refused(&w, &id));
}

/// The helper `accepted` with every argument.
#[test]
fn accepted_changes_checks_and_reviews_until_both_agree() {
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("calls-accepted", NOT_ONE);
        let lane = main_of(&[
            "first = lane.change('first')",
            "last = accepted(lane, prompt='Small steps.', inputs=[first, 'Keep it.'], tries=3, rounds=2, change_first=False)",
            "assert last.ok and last.call == 'review'",
            "lane.finish()",
        ]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        let calls: Vec<String> = closed(&w.log(&id)).into_iter().filter(|c| c.ends_with("ok") || c.ends_with("rejected")).collect();
        let blocks: Vec<&str> = calls.iter().map(|c| c.split('#').next().unwrap()).collect();
        assert_eq!(blocks, ["setup", "first", "verify", "implement", "verify", "review", "record"]);
        let change = brief(&w, &id, "implement", 1);
        assert_eq!(section(&change, "Lane instructions"), Some("Small steps."));
        assert!(section(&change, "Repair").is_some());
        let review = brief(&w, &id, "review", 1);
        assert_eq!(section(&review, "Lane instructions"), Some(format!("{LANE_REVIEW_LEAD}\n\nSmall steps.").as_str()));
        let log = w.log(&id);
        let step = log.iter().rev().find(|e| e["kind"] == "step.opened" && e["data"]["block"] == "review").unwrap();
        let call = w.build(&id).join(step["data"]["dir"].as_str().unwrap()).join("call.json");
        assert!(std::fs::read_to_string(call).unwrap().contains(r#""prompt":"Small steps.""#));
        for b in [&change, &review] {
            assert!(section(b, "Inputs").unwrap().contains("Keep it."), "{b}");
        }
    });

    // Out of tries, out of rounds, and nothing changed: the build fails with the reason.
    let unchanged = answers(json!({"status": "ok", "summary": "nothing", "commit": "@HEAD@", "data": {"unchanged": true}}));
    let reject = review_session(&[("blocking", "no")]);
    type Case<'a> = (&'a str, &'a str, &'a str, Option<&'a [String]>, &'a str);
    let cases: [Case; 3] = [
        ("accepted(lane, tries=2)", REJECTS, "review", None, "not accepted after 0 rejected reviews; newest result: verify#2"),
        ("accepted(lane, rounds=2)", GATE, "review", Some(&reject), "not accepted after 2 rejected reviews; newest result: review#2"),
        ("accepted(lane)", GATE, "implement", Some(&unchanged), "the agent found nothing to change"),
    ];
    let both: Vec<(&Case, bool)> = cases.iter().flat_map(|c| LIVE_AND_KILLED.map(|killed| (c, killed))).collect();
    in_parallel(&both, |((body, tests, label, session, why), killed)| {
        let w = world("calls-accepted-not", tests);
        if let Some(s) = session {
            w.sessions_of(label, s);
        }
        let id = w.build_to_the_end(&w.lane("lane.py", &main_of(&[body])), *killed, 1);
        let set = ending(&w, &id);
        assert_eq!((set["outcome"].as_str(), set["origin"]["reason"].as_str()), (Some("fail"), Some(*why)), "{body}, killed {killed}");
    });
}

/// `accepted` starts with the repair of a result the script has: of a check, and of a review.
#[test]
fn accepted_repairs_a_rejected_result() {
    let cases = [("seen = lane.check('unit')", NOT_ONE, "rejected by the `tests` gate"), ("seen = lane.review('look')", GATE, "a bad name")];
    let both: Vec<_> = cases.iter().flat_map(|c| LIVE_AND_KILLED.map(|killed| (c, killed))).collect();
    in_parallel(&both, |((judge, tests, why), killed)| {
        let w = world("calls-accepted-repair", tests);
        w.sessions_of("look", &review_session(&[("blocking", "a bad name")]));
        let lane = main_of(&["lane.change('first')", judge, "assert not seen.ok", "assert accepted(lane, repair=seen, tries=1).ok", "lane.finish()"]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), *killed, 0);
        let change = brief(&w, &id, "implement", 1);
        assert!(section(&change, "Repair").unwrap().contains(why), "{judge}, killed {killed}: {change}");
    });
}

/// A change that names a check or review which rejected nothing opens no step: its brief would
/// say that the attempt before was rejected.
#[test]
fn a_repair_of_what_did_not_reject_is_refused() {
    let cases = [
        ("v = lane.check('unit')", "the check unit, which passed"),
        ("lane.check('first'); v = lane.check('unit')", "the check unit, which passed"),
        ("v = lane.review('look')", "the review look, which accepted the change"),
    ];
    in_parallel(&cases, |(judge, which)| {
        let w = world("calls-repair-passed", GATE);
        w.sessions_of("look", &review_session(&[]));
        let lane = main_of(&["lane.change('one')", judge, "assert v.ok", "lane.change('fix', repair=v)", "lane.finish(review=False)"]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), false, 1);
        for resumed in [false, true] {
            if resumed {
                assert_eq!(w.resume_here(&id, None, |_| {}).0, 1);
            }
            let (reason, call, line, message) = stop(&w, &id);
            assert_eq!((reason.as_str(), call.as_str(), line.as_str()), ("script-error", "fix", "lane.py:7"), "{judge}: {message}");
            assert!(message.contains(&format!("change fix: repair names {which}")), "{message}");
            assert!(message.contains("write \"if not v.ok: lane.change(repair=v)\", or leave repair out"), "{message}");
            assert!(w.log(&id).iter().all(|e| e["kind"] != "step.opened" || e["data"]["block"] != "fix"), "{judge}");
        }
    });
}

/// A log from before that rule may have the step of such a repair, open or finished: it runs
/// again, and is replayed, as it was.
#[test]
fn a_repair_of_what_passed_that_is_in_the_log_goes_on() {
    let w = world("calls-repair-old-log", GATE);
    let flag = w.path("repair");
    let lane = main_of(&[
        "lane.change('one')",
        "v = lane.check('unit')",
        &format!("lane.change('fix', repair=v if Path({:?}).exists() else None)", flag.to_str().unwrap()),
        "lane.check('after')",
        "lane.finish(review=False)",
    ]);
    let opens = |block: &'static str| {
        let w = &w;
        move |_: lanefactory::driver::Point| {
            let last = w.build_dirs().pop().and_then(|id| w.log(&id).pop());
            last.is_some_and(|e| e["kind"] == "step.opened" && e["data"]["block"] == block)
        }
    };
    w.start_here(&w.lane("lane.py", &lane), Some(&opens("fix")), |_| {});
    let id = w.only_build();

    // The open step as the version before the rule wrote it.
    std::fs::write(&flag, "").unwrap();
    let mut log = w.log(&id);
    let step = &mut log.last_mut().unwrap()["data"];
    assert_eq!((step["block"].as_str(), step["repair_of"].is_null()), (Some("fix"), true));
    let file = w.build(&id).join(step["dir"].as_str().unwrap()).join("call.json");
    let mut args: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    args["repair_of"] = json!({"block": "unit", "attempt": 1, "op": "check"});
    args["script"]["repair"] = json!({"result": "unit"});
    std::fs::write(&file, args.to_string()).unwrap();
    step["args_sha256"] = json!(lanefactory::sha256::hex(args.to_string().as_bytes()));
    step["repair_of"] = json!({"block": "unit", "attempt": 1});
    let lines: String = log.iter().map(|e| format!("{e}\n")).collect();
    std::fs::write(w.build(&id).join("events.jsonl"), lines).unwrap();

    w.resume_here(&id, Some(&opens("after")), |_| {});
    let tries: Vec<Value> =
        w.log(&id).iter().filter(|e| e["kind"] == "step.opened" && e["data"]["block"] == "fix").map(|e| e["data"]["repair_of"].clone()).collect();
    assert_eq!(tries, vec![json!({"block": "unit", "attempt": 1}); 2], "{:?}", closed(&w.log(&id)));
    let (code, out) = w.resume_here(&id, None, |_| {});
    assert_eq!((code, ending(&w, &id)["outcome"].as_str()), (0, Some("pass")), "{out}");
}

/// The reason of a `fail` keeps its lines in the log, in `show-build` and in the handoff.
#[test]
fn a_reason_of_several_lines_is_kept_whole() {
    let w = world("calls-fail-lines", GATE);
    let id = w.build_to_the_end(&w.lane("lane.py", &main_of(&["lane.fail('Two parts are missing:\\n- the parser\\n- its tests')"])), false, 1);
    let whole = "Two parts are missing:\n- the parser\n- its tests";
    assert_eq!(ending(&w, &id)["origin"]["reason"], whole);
    let hanging = whole.replace('\n', "\n  ");
    let shown = stdout(&w.run(&["show-build", &id]));
    assert!(shown.contains(&format!("(lane.py:4): {hanging}\n")), "{shown}");
    let v: Value = serde_json::from_str(&stdout(&w.run(&["show-build", &id, "--json"]))).unwrap();
    assert_eq!(v["ended"]["reason"], whole, "{v}");
    let text = handoff(&w, &id);
    assert!(text.contains(&format!("- Reason: {hanging}\n")), "{text}");
}

/// `finish` with each argument: a pass without a review, one that is not merged, a report.
#[test]
fn finish_takes_a_waived_review_no_merge_and_a_report() {
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = World::merging("calls-finish", GATE);
        ready(&w);
        let main = git(&w.repo(), &["rev-parse", "main"]);
        let lane = main_of(&["lane.change()", "lane.finish(review=False, merge=False, report={'parts': [1, 'é'], 'left': None})"]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        let set = ending(&w, &id);
        assert_eq!((set["outcome"].as_str(), set["verify"].as_str(), set["review"].as_str()), (Some("pass"), Some("full"), Some("none")));
        let log = w.log(&id);
        assert!(log.iter().all(|e| e["kind"] != "merge.started"), "not merged, killed {killed}");
        assert_eq!(git(&w.repo(), &["rev-parse", "main"]), main);
        let admitted = log.iter().find(|e| e["data"]["ending"].is_object()).unwrap()["data"]["ending"].clone();
        assert_eq!((&admitted["merge"], &admitted["report"]), (&json!(false), &json!({"parts": [1, "é"], "left": null})));
        let text = handoff(&w, &id);
        assert!(text.contains("\n## Report\n\n```json\n{\n  \"left\": null,\n  \"parts\": [\n    1,\n    \"é\"\n  ]\n}\n```\n"), "{text}");
        assert!(text.contains("- Ended by: finish at lane.py:5\n"), "{text}");
    });

    // The same build merges when the script does not say otherwise, and not with --no-merge.
    for (extra, merged) in [(None, true), (Some("--no-merge"), false)] {
        let w = World::merging("calls-finish-merge", GATE);
        ready(&w);
        let lane = w.lane("lane.py", &main_of(&["lane.change()", "lane.finish(review=False, merge=True)"]));
        let mut args = vec!["start-build", "Add retry", "--lane", &lane, "--json"];
        args.extend(extra);
        let (id, _) = finished(&w.run(&args), 0);
        assert_eq!(w.log(&id).iter().any(|e| e["kind"] == "merge.started"), merged, "{extra:?}");
        assert!(!handoff(&w, &id).contains("## Report"));
    }
}

/// `done`: nothing was to be done, with what the script found out.
#[test]
fn done_ends_a_build_that_changed_nothing() {
    let cases = [(PASSES, 0), (REJECTS, 5)];
    let all: Vec<_> = cases.iter().flat_map(|c| LIVE_AND_KILLED.map(|k| (*c, k))).collect();
    in_parallel(&all, |&((tests, exit), killed)| {
        let w = World::merging("calls-done", tests);
        ready(&w);
        let main = git(&w.repo(), &["rev-parse", "main"]);
        let lane = main_of(&["r = lane.check()", "lane.done('checked:\\n' + r.verdict)"]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, exit);
        assert_eq!(ending(&w, &id)["outcome"], "done");
        assert_eq!(git(&w.repo(), &["rev-parse", "main"]), main);
        let text = handoff(&w, &id);
        let verdict = if exit == 0 { "ok" } else { "rejected" };
        assert!(text.contains(&format!("- Summary: checked: {verdict}\n")) && text.contains("- Ended by: done at lane.py:5\n"), "{text}");
        let o = w.run(&["resume-build", &id]);
        assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
        assert!(stderr(&o).contains("ended done"), "{}", stderr(&o));
    });

    // The final line of the command itself, and a build with nothing but the ending.
    let w = world("calls-done-only", PASSES);
    let lane = w.lane("lane.py", &main_of(&["lane.done('nothing')"]));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["verify"].as_str(), v["review"].as_str()), (Some("done"), Some("none"), Some("unreviewed")));
}

/// A stop of a lane whose text is `body`: its reason, call, line and a part of its message.
struct Stops {
    body: &'static [&'static str],
    reason: &'static str,
    at: (&'static str, &'static str),
    message: &'static str,
}

/// What the engine refuses and what the script does wrong. None of it is a failed call, and
/// a resume says the same again.
#[test]
fn every_wrong_call_stops_at_its_line() {
    let stops = [
        Stops {
            body: &["a = lane.design('plan')", "b = lane.design('plan')", "lane.change(inputs=[a, b])"],
            reason: "script-error",
            at: ("implement", "lane.py:6"),
            message: "input 2 is a second design result; a call takes one",
        },
        Stops {
            body: &["r = lane.change()", "lane.review(inputs=[type(r)('gone', 'change', {})])"],
            reason: "script-error",
            at: ("review", "lane.py:5"),
            message: "input 1 is the result of gone, which is no finished call of this build",
        },
        Stops {
            body: &["lane.design('plan', inputs=[Path('raw.bin')])"],
            reason: "script-error",
            at: ("plan", "lane.py:4"),
            message: "the input file raw.bin is not UTF-8 text",
        },
        Stops {
            body: &["lane.change(inputs=[Path('../away.md')])"],
            reason: "script-error",
            at: ("", "lane.py:4"),
            message: "the input file ../away.md is not in the script's folder",
        },
        Stops {
            body: &["lane.change(prompt='x' * 8001)"],
            reason: "script-error",
            at: ("", "lane.py:4"),
            message: "prompt has 8001 characters, more than the limit of 8000",
        },
        Stops {
            body: &["r = lane.change()", "lane.change(repair=r)"],
            reason: "script-error",
            at: ("implement", "lane.py:5"),
            message: "repair takes the result of a check, review or run call",
        },
        Stops {
            body: &["lane.change(inputs=['é' * 6000] * 6)"], reason: "environment", at: ("implement", "lane.py:4"), message: "more than its cap of 32000"
        },
        Stops { body: &["lane.review()"], reason: "refused", at: ("review", "lane.py:4"), message: "review needs a change, and head is still the base commit" },
        Stops {
            body: &["lane.change()", "lane.done('x')"],
            reason: "refused",
            at: ("done", "lane.py:5"),
            message: "the build is not done: head is no longer the base commit",
        },
        Stops {
            body: &["lane.change()", "lane.finish()"],
            reason: "refused",
            at: ("finish", "lane.py:5"),
            message: "call lane.review() first, or write lane.finish(review=False)",
        },
        Stops { body: &["lane.finish(review=False)"], reason: "refused", at: ("finish", "lane.py:4"), message: "" },
        Stops {
            body: &["lane.change()", "lane.finish(review=False, report='x' * 16000)"],
            reason: "script-error",
            at: ("finish", "lane.py:5"),
            message: "the report has 16002 bytes as JSON, more than the limit of 16000",
        },
        Stops {
            body: &["lane.change()", "lane.finish(review='no')"],
            reason: "script-error",
            at: ("implement", "lane.py:5"),
            message: "review must be True or False",
        },
        Stops { body: &["lane.change()", "lane.finish(report={1, 2})"], reason: "script-error", at: ("implement", "lane.py:5"), message: "report holds a set" },
        Stops {
            body: &["accepted(lane, tries=0)"],
            reason: "script-error",
            at: ("", "lane.py:4"),
            message: "tries must be a whole number of 1 or more, not 0",
        },
        Stops {
            body: &["lane.change()", "accepted(lane, rounds=-1, change_first=False)"],
            reason: "script-error",
            at: ("implement", "lane.py:5"),
            message: "rounds must be a whole number of 1 or more, not -1",
        },
        Stops {
            body: &["accepted(lane, tries=2.5)"],
            reason: "script-error",
            at: ("", "lane.py:4"),
            message: "tries must be a whole number of 1 or more, not 2.5",
        },
    ];
    in_parallel(&stops, |s| {
        let w = world("calls-stop", GATE);
        let file = w.lane("lane.py", &main_of(s.body));
        std::fs::write(w.path("lanes/raw.bin"), b"\xff\xfe").unwrap();
        std::fs::write(w.path("away.md"), "x").unwrap();
        let id = w.build_to_the_end(&file, false, 1);
        let first = stop(&w, &id);
        assert_eq!((first.0.as_str(), first.1.as_str(), first.2.as_str()), (s.reason, s.at.0, s.at.1), "{first:?}");
        assert!(first.3.contains(s.message), "{first:?}");
        let log = w.log(&id);
        assert!(log.iter().all(|e| e["kind"] != "outcome.set" && e["data"]["verdict"] != "failed"), "{:?}", s.body);
        let results = |id: &str| w.log(id).iter().filter(|e| e["kind"] == "step.result").count();
        let before = results(&id);
        assert_eq!(w.resume_here(&id, None, |_| {}).0, 1);
        let again = stop(&w, &id);
        assert!(again.3.contains(s.message), "{again:?}");
        assert_eq!((again.0, again.1, again.2, results(&id)), (first.0, first.1, first.2, before), "{:?}: on replay", s.body);
    });
}

/// A design note that is no longer what was accepted stops the build; put back, it goes on.
#[test]
fn a_changed_design_note_stops_the_build() {
    let w = world("calls-note", GATE);
    let mark = w.path("mark");
    let wait = format!("if not __import__('os').path.exists({:?}): raise ValueError('wait')", mark.to_str().unwrap());
    let lane = main_of(&["plan = lane.design('plan')", &wait, "lane.change(inputs=[plan])", "lane.review()", "lane.finish()"]);
    let id = w.build_to_the_end(&w.lane("lane.py", &lane), false, 1);
    std::fs::write(&mark, "").unwrap();
    let note = w.build(&id).join("steps/02-plan-a1/design.md");
    let good = std::fs::read(&note).unwrap();
    std::fs::write(&note, "another").unwrap();
    assert_eq!(w.resume_here(&id, None, |_| {}).0, 1);
    let (reason, call, line, message) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str(), line.as_str()), ("changed-file", "plan", "lane.py:4"), "{message}");
    std::fs::write(&note, good).unwrap();
    assert_eq!(w.resume_here(&id, None, |_| {}).0, 0);
}

/// An agent that gives up raises `Failed` at its call, live and on replay, and a build whose
/// script lets it pass fails with the reason.
#[test]
fn a_session_that_fails_raises_at_its_call() {
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("calls-failed", GATE);
        for label in ["bad", "worse", "worst"] {
            w.sessions_of(label, &answers(json!({"status": "fail", "summary": "no idea"})));
        }
        let lane = main_of(&[
            "seen = []",
            "for make in (lambda: lane.design('bad'), lambda: lane.change('worse'), lambda: lane.change() and lane.review('worst')):",
            "    try:",
            "        make()",
            "    except Failed as e:",
            "        seen.append(str(e))",
            "assert seen == ['no idea'] * 3",
            "lane.review()",
            "lane.finish()",
        ]);
        w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        let w = world("calls-failed-end", GATE);
        w.sessions_of("bad", &answers(json!({"status": "fail", "summary": "no idea"})));
        let id = w.build_to_the_end(&w.lane("lane.py", &main_of(&["lane.design('bad')"])), killed, 1);
        let set = ending(&w, &id);
        assert_eq!((set["outcome"].as_str(), set["origin"]["reason"].as_str()), (Some("fail"), Some("no idea")));
    });
}

/// Setup makes the definitions of all classes; what a session starts with is the
/// same, whatever the lane gives.
#[test]
fn the_start_of_a_session_is_the_same_for_every_lane() {
    let w = world("calls-launch", GATE);
    let (code, _) = w.start_here("skeleton", None, |_| {});
    assert_eq!(code, 0);
    let builtin = w.only_build();
    let lane = main_of(&["lane.change(prompt='Mine.', inputs=['A text.', Path('lane.py')])", "lane.review()", "lane.finish()"]);
    let (code, out) = w.start_here(&w.lane("lane.py", &lane), None, |_| {});
    assert_eq!(code, 0, "{out}");
    let script = w.build_dirs().into_iter().find(|b| *b != builtin).unwrap();
    let read = |id: &str, f: &str| std::fs::read_to_string(w.build(id).join("steps/02-implement-a1").join(f)).unwrap();
    for f in ["agents.json", "settings.json"] {
        assert_eq!(read(&script, f), read(&builtin, f), "{f}");
    }
    assert_eq!(read(&script, "argv.json").replace(&script, "BUILD"), read(&builtin, "argv.json").replace(&builtin, "BUILD"));
    assert_eq!(read(&script, "settings.json").into_bytes(), std::fs::read(fixture("golden/launch/settings.json")).unwrap());
    let of = |id: &str| {
        let log = w.log(id);
        let find = |kind: &str| log.iter().find(|e| e["kind"] == kind).unwrap()["data"].clone();
        (find("step.result")["definitions"].clone(), find("session.started")["prefix_hash"].clone())
    };
    assert_eq!(of(&script).1, of(&builtin).1, "the cached start");
    let classes: Vec<String> = of(&script).0.as_object().unwrap().keys().cloned().collect();
    assert_eq!(classes, ["author", "reviewer", "scout", "worker"]);
    let golden: Value = serde_json::from_slice(&std::fs::read(Path::new(&fixture("golden/launch/agents.json"))).unwrap()).unwrap();
    let shape = |v: &Value| v.as_object().unwrap().values().next().unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(shape(&serde_json::from_str(&read(&script, "agents.json")).unwrap()), shape(&golden));
}
