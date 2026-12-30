//! What a lane script gets from an agent as data and what it is started with, in real builds on
//! the fake runtime: `author`, `schema=`, `by=` and `--arg`. A lane asserts what it sees, so a
//! build that passes has seen it; most run once through and once with their driver killed at
//! every step, where each run of the script replays what the runs before it did.

mod common;

use common::git;
use common::world::*;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
/// A schema as Python, and the data that fits it.
const PARTS: &str = "schema={'type': 'object', 'required': ['parts'], 'properties': {'parts': {'type': 'array', 'items': {'type': 'string'}}}}";
const LIVE_AND_KILLED: [bool; 2] = [false, true];
const REST: [&str; 3] = ["lane.change()", "lane.review()", "lane.finish()"];

fn world(tag: &str) -> World {
    let w = World::new(tag, GATE);
    w.script("default", &ok_session());
    w.sessions_of("review", &review_session(&[]));
    w.sessions_of("plan", &author(json!({"parts": ["a", "b"]})));
    w
}

/// A session that reads its brief and then does `lines`.
fn session(lines: &[String]) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.extend_from_slice(lines);
    s
}

fn author(data: Value) -> Vec<String> {
    session(&[call(2, "result", json!({"status": "ok", "summary": "split", "data": data}))])
}

fn main_of(body: &[&str]) -> String {
    format!("from lanefactory import accepted, Failed\ndef main(lane):\n    {}\n", body.join("\n    "))
}

fn with_rest(body: &[&str]) -> String {
    main_of(&[body, &REST].concat())
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The file `name` of the newest step of `block`.
fn step_file(w: &World, id: &str, block: &str, name: &str) -> String {
    let log = w.log(id);
    let step = of(&log, "step.opened").into_iter().rev().find(|d| d["block"] == block).unwrap().clone();
    std::fs::read_to_string(w.build(id).join(step["dir"].as_str().unwrap()).join(name)).unwrap()
}

/// The reasons of the refused calls of the newest step of `block`.
fn refusals(w: &World, id: &str, block: &str) -> Vec<String> {
    let reason = |l: &str| serde_json::from_str::<Value>(l).unwrap()["reason"].as_str().unwrap().to_string();
    step_file(w, id, block, "refused.jsonl").lines().map(reason).collect()
}

fn sessions(w: &World, id: &str, block: &str) -> usize {
    of(&w.log(id), "session.started").iter().filter(|d| d["block"] == block).count()
}

fn start(w: &World, text: &str, more: &[&str], exit: i32) -> (String, String) {
    let lane = w.lane("lane.py", text);
    let o = w.run(&[&["start-build", "Add retry", "--lane", &lane, "--json"], more].concat());
    assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
    (w.only_build(), stdout(&o) + &stderr(&o))
}

fn resume(w: &World, id: &str, more: &[&str], exit: i32) -> String {
    let o = w.run(&[&["resume-build", id, "--json"], more].concat());
    assert_eq!(o.status.code(), Some(exit), "{more:?}: {}\n{}", stdout(&o), stderr(&o));
    stdout(&o) + &stderr(&o)
}

/// `author` and `change` with every argument, and every field of what they return.
#[test]
fn an_author_returns_data_and_a_change_may_too() {
    let author_call = format!("plan = lane.author('plan', prompt='Split it.', inputs=['Two parts.'], {PARTS}, by='scout')");
    let lane = main_of(&[
        &author_call,
        "assert (plan.call, plan.verdict, plan.summary) == ('plan', 'ok', 'split')",
        "assert plan.data == {'parts': ['a', 'b']} and lane.head == lane.base",
        "assert lane.author('bare').data is None",
        "assert lane.author('free').data == {'n': 1.5}",
        "seen = lane.change('one', inputs=[plan], schema={'type': 'object', 'required': ['left']}, by='author')",
        "assert seen.data == {'left': 2} and seen.files == ['retry.txt'] and not seen.unchanged",
        "same = lane.change('two', schema={'type': 'object', 'required': ['left']})",
        "assert same.unchanged and same.data == {'unchanged': True, 'left': 0}",
        "assert lane.change('three').data is None",
        "lane.review(inputs=[plan, seen])",
        "lane.finish()",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("author-data");
        w.commit_profile(&format!("env_file = \"{}\"\n{GATE}[classes.scout]\nmodel = \"small\"\n", w.path("env.sh").display()));
        w.sessions_of("bare", &session(&[call(2, "result", json!({"status": "ok", "summary": "nothing"}))]));
        w.sessions_of("free", &author(json!({"n": 1.5})));
        let done = |data: Value| call(2, "result", json!({"status": "ok", "summary": "done", "commit": "@HEAD@", "data": data}));
        w.sessions_of("one", &session(&[COMMIT.into(), done(json!({"left": 2}))]));
        w.sessions_of("two", &session(&["!true".into(), done(json!({"unchanged": true, "left": 0}))]));
        // Data nobody asked for is not given to the script.
        w.sessions_of("three", &session(&[COMMIT.into(), done(json!({"extra": 1}))]));
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);

        let log = w.log(&id);
        let result = |block: &str| of(&log, "step.result").into_iter().find(|d| d["block"] == block).unwrap();
        let plan = result("plan");
        assert_eq!((&plan["type"], &plan["detail"], &plan["artifacts"]), (&json!("author"), &json!("author"), &json!([])));
        let files = plan["files"].as_array().unwrap();
        let data = std::fs::read(w.build(&id).join(files[1]["path"].as_str().unwrap())).unwrap();
        assert!(files[1]["path"].as_str().unwrap().ends_with("/data.json"), "{files:?}");
        assert_eq!(files[1]["sha256"], lanefactory::sha256::hex(&data));
        assert_eq!(result("three")["files"].as_array().unwrap().len(), 1);

        // Each with the class it names.
        let key = |class: &str| &result("setup")["definitions"][class];
        let ran = |block: &str| &of(&log, "session.started").into_iter().rev().find(|d| d["block"] == block).unwrap()["definition"];
        assert_eq!((ran("plan"), ran("one"), ran("three")), (key("scout"), key("author"), key("worker")));
        assert_ne!(key("scout"), key("author"));
        let class = |block: &str| serde_json::from_str::<Value>(&step_file(&w, &id, block, "call.json")).unwrap()["class"].clone();
        assert_eq!((class("plan"), class("bare"), class("one"), class("two")), (json!("scout"), json!("author"), json!("author"), json!("worker")));

        let brief = step_file(&w, &id, "plan", "brief.md");
        for part in [
            "\n# Lane instructions\n\nSplit it.\n",
            "Two parts.",
            "\n# Data\n\n`data` of a `result`",
            r#"{"properties":{"parts":{"items":{"type":"string"},"type":"array"}},"required":["parts"],"type":"object"}"#,
            "give no `commit`",
        ] {
            assert!(brief.contains(part), "{part} in {brief}");
        }
        assert!(!step_file(&w, &id, "bare", "brief.md").contains("# Data"));
        let given = "## Input 1: the result of `plan` (author)\n\nVerdict: ok\nSummary: split\nData: {\"parts\":[\"a\",\"b\"]}\n";
        assert!(step_file(&w, &id, "one", "brief.md").contains(given));
        let review = step_file(&w, &id, "review", "brief.md");
        assert!(review.contains(given) && review.contains("(change)\n\nVerdict: ok\nSummary: done\nData: {\"left\":2}\n"), "{review}");
        assert!(!review.contains("# Lane instructions"), "a review without a prompt judges the whole goal");
    });
}

/// Every wrong ending is refused with what to fix, and the same session puts it right.
#[test]
fn a_wrong_result_is_corrected_in_the_same_session() {
    let result = |id: i64, more: Value| {
        let mut args = json!({"status": "ok", "summary": "split"});
        args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        call(id, "result", args)
    };
    let good = json!({"data": {"parts": ["a"]}});
    let lines = [
        result(2, json!({"commit": "1".repeat(40), "data": {"parts": []}})),
        "!echo x > stray.txt".into(),
        result(3, good.clone()),
        "!rm stray.txt".into(),
        COMMIT.into(),
        result(4, good.clone()),
        "!git reset -q --hard HEAD~1; git checkout -q --detach".into(),
        result(5, good.clone()),
        "!git checkout -q -".into(),
        result(6, json!({})),
        result(7, json!({"data": {"part": ["a"]}})),
        result(8, json!({"data": {"parts": [1, "a", null, 2, 3, 4, 5]}})),
        call(9, "result", json!({"status": "blocked", "summary": "unsure"})),
        result(10, good),
    ];
    let w = world("author-corrects");
    w.sessions_of("plan", &session(&lines));
    let (id, _) = start(&w, &with_rest(&[&format!("assert lane.author('plan', {PARTS}).data == {{'parts': ['a']}}")]), &[], 0);
    let said = refusals(&w, &id, "plan");
    let want = [
        "an author step returns no commit; what it returns is `data`",
        "the worktree is not clean; an author step changes nothing, restore or remove: ?? stray.txt",
        "an author step makes no commits: `git reset --hard ",
        "HEAD is detached, not on branch lanefactory/",
        "status ok needs `data`: an object that fits the schema in the brief",
        "`data` does not fit the schema in the brief: `data.parts` is missing",
        "`data.parts[0]` must be of type string, not integer; `data.parts[2]` must be of type string, not null",
        "status blocked needs a question",
    ];
    assert_eq!(said.len(), want.len(), "{said:#?}");
    for (said, want) in said.iter().zip(want) {
        assert!(said.contains(want), "{want}: {said}");
    }
    assert!(said[6].ends_with("; and more"), "{}", said[6]);
    assert_eq!(sessions(&w, &id, "plan"), 1);

    // A change the same, also when it changes nothing; the commit checks come with it.
    let w = world("author-change-corrects");
    let done = |id: i64, data: Value| result(id, json!({"commit": "@HEAD@", "data": data}));
    let lines =
        ["!true".into(), done(2, json!({"unchanged": true})), COMMIT.into(), done(3, json!({})), done(4, json!({"left": "1"})), done(5, json!({"left": 1}))];
    w.sessions_of("fix", &session(&lines));
    let schema = "schema={'type': 'object', 'required': ['left'], 'properties': {'left': {'type': 'integer'}}}";
    let body = format!("assert lane.change('fix', {schema}).data == {{'left': 1}}");
    let (id, _) = start(&w, &main_of(&[&body, "lane.review()", "lane.finish()"]), &[], 0);
    let said = refusals(&w, &id, "fix");
    assert_eq!((said.len(), sessions(&w, &id, "fix")), (3, 1), "{said:#?}");
    assert!(said[0].contains("`data.left` is missing") && said[2].contains("`data.left` must be of type integer, not string"), "{said:#?}");
}

/// `fail` and `blocked` need no data: a `Failed` the lane may catch, and a question.
#[test]
fn an_author_may_fail_or_ask() {
    let ends = |args: Value| session(&[call(2, "result", args)]);
    let author_call = format!("lane.author('plan', {PARTS})");
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("author-fails");
        w.sessions_of("plan", &ends(json!({"status": "fail", "summary": "cannot split it"})));
        let lane = with_rest(&["try:", &format!("    {author_call}"), "    assert False", "except Failed as e:", "    assert 'cannot split it' in str(e)"]);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        assert_eq!(sessions(&w, &id, "plan"), 1);
        assert!(closed(&w.log(&id)).contains(&format!("plan#{} failed", 1 + usize::from(killed))));
    });

    let w = world("author-asks");
    w.script("02-plan-a1", &ends(json!({"status": "blocked", "summary": "unsure", "question": "How many parts?"})));
    let (id, out) = start(&w, &with_rest(&[&format!("assert {author_call}.data['parts'] == ['a', 'b']")]), &[], 3);
    assert!(out.contains("How many parts?"), "{out}");
    resume(&w, &id, &["--answer", "Two."], 0);
    let brief = step_file(&w, &id, "plan", "brief.md");
    assert!(brief.contains("Question 1: How many parts?\nAnswer 1: Two.\n"), "{brief}");
}

/// What a session leaves after its accepted result stops the build; the result stays, and the next
/// driver keeps what was left and goes on.
#[test]
fn a_trace_after_the_result_stops_the_build() {
    let left = [("!!echo late > stray.txt", "stray.txt"), ("!!git commit -q --allow-empty -m late", "makes no commits")];
    in_parallel(&left, |(line, why)| {
        let w = world("author-trace");
        git(&w.repo(), &["config", "user.name", "t"]);
        git(&w.repo(), &["config", "user.email", "t@localhost"]);
        git(&w.repo(), &["config", "commit.gpgsign", "false"]);
        let mut s = author(json!({"parts": ["a"]}));
        s.push((*line).into());
        w.sessions_of("plan", &s);
        let (id, out) = start(&w, &with_rest(&["assert lane.author('plan').data == {'parts': ['a']}"]), &[], 1);
        assert!(out.contains("after the session of step plan attempt 1 exited: ") && out.contains(why), "{out}");
        let log = w.log(&id);
        assert_eq!((closed(&log), of(&log, "outcome.set").len()), (vec!["setup#1 ok".to_string(), "plan#1 ok".into()], 0));
        resume(&w, &id, &[], 0);
        assert_eq!((sessions(&w, &id, "plan"), w.saved().len()), (1, 1));
        let files = git(&w.repo(), &["ls-tree", "-r", "--name-only", &format!("lanefactory/{id}")]);
        assert!(!files.contains("stray.txt"), "{files}");
    });
}

/// A malformed schema or class is an error of the script: no step opens and no session starts.
#[test]
fn a_malformed_schema_or_class_costs_no_session() {
    let cases = [
        ("lane.author('plan', schema={'type': 'array'})", "the root of a schema needs 'type': 'object'"),
        ("lane.author('plan', schema=['parts'])", "a schema must be a dict, not list"),
        ("lane.change(schema={'type': 'object', 'maxItems': 3})", "unknown schema key 'maxItems'"),
        ("lane.change(schema={'type': 'object', 'properties': {'a': {'type': 'text'}}})", "unknown schema type 'text'"),
        ("lane.author('plan', schema={'type': 'object', 'required': 'parts'})", "'required' must be a list of texts"),
        ("lane.author('plan', schema={'type': 'object', 'enum': []})", "'enum' must be a list with at least one entry"),
        ("lane.author('plan', schema={'type': 'object', 'enum': ['x' * 8000]})", "more than the limit of 8000"),
        ("lane.author('plan', by='small')", "by names a class of the profile (author, worker, scout, reviewer), not 'small'"),
        ("lane.change(by='')", "by names a class of the profile"),
        ("lane.args['n'] = 1", "lane.args cannot be changed"),
    ];
    in_parallel(&cases, |(body, why)| {
        let w = world("author-malformed");
        let (id, _) = start(&w, &with_rest(&[body]), &[], 1);
        let log = w.log(&id);
        let stop = of(&log, "script.stopped")[0];
        assert_eq!((stop["reason"].as_str(), stop["line"].as_str()), (Some("script-error"), Some("lane.py:3")), "{body}: {stop}");
        assert!(stop["message"].as_str().unwrap().contains(why), "{why}: {stop}");
        assert_eq!((closed(&log), of(&log, "session.started").len()), (vec!["setup#1 ok".to_string()], 0), "{body}");
    });

    // What gets past the helper is stopped by the engine, with its call and line.
    let past = [
        ("_schema", "schema={'type': 'list'}", "author: unknown schema type \"list\""),
        ("_class", "by='opus'", "author: by names a class of the profile (author, worker, scout, reviewer), not \"opus\""),
    ];
    in_parallel(&past, |(check, argument, why)| {
        let w = world("author-malformed-engine");
        let text = format!("import lanefactory\nlanefactory.{check} = lambda v: v\ndef main(lane):\n    lane.author('plan', {argument})\n");
        let (id, _) = start(&w, &text, &[], 1);
        let log = w.log(&id);
        let stop = of(&log, "script.stopped")[0];
        let text = |k: &str| stop[k].as_str().unwrap();
        assert_eq!((text("reason"), text("call"), text("line")), ("script-error", "plan", "lane.py:4"));
        assert!(text("message").contains(why), "{stop}");
        assert_eq!(closed(&log), ["setup#1 ok"]);
    });
}

/// Data that is not as the log has it stops the build.
#[test]
fn changed_data_stops_the_build() {
    let w = world("author-changed-data");
    let mark = w.path("mark");
    let stops = format!("if not __import__('os').path.exists({:?}): raise ValueError('oops')", mark.to_str().unwrap());
    let (id, _) = start(&w, &with_rest(&["assert lane.author('plan').data == {'parts': ['a', 'b']}", &stops]), &[], 1);
    std::fs::write(&mark, "").unwrap();
    let file = w.build(&id).join("steps/02-plan-a1/data.json");
    let data = std::fs::read(&file).unwrap();
    std::fs::write(&file, r#"{"parts": ["c"]}"#).unwrap();
    resume(&w, &id, &[], 1);
    let log = w.log(&id);
    let stop = of(&log, "script.stopped").pop().unwrap();
    assert_eq!((stop["reason"].as_str(), stop["call"].as_str()), (Some("changed-file"), Some("plan")), "{stop}");
    std::fs::write(&file, data).unwrap();
    resume(&w, &id, &[], 0);
    assert_eq!(sessions(&w, &id, "plan"), 1);
}

/// `--arg` is `lane.args` in every run: live, after a stop, after a crash and in a corrected lane.
#[test]
fn arguments_reach_the_script_and_stay() {
    let given = ["--arg", "n=2", "--arg=to=a=b", "--arg", "none="];
    let seen = "assert lane.args == {'n': '2', 'to': 'a=b', 'none': ''} and int(lane.args['n']) == 2";
    let w = world("args");
    let lane = with_rest(&[seen, "lane.change('one', prompt=lane.args['to'])", "raise ValueError('oops')"]);
    let (id, _) = start(&w, &lane, &given, 1);
    let args = json!({"n": "2", "to": "a=b", "none": ""});
    assert_eq!(of(&w.log(&id), "build.created")[0]["args"], args);
    resume(&w, &id, &[], 1);
    let fixed = w.lane("fixed.py", &with_rest(&[seen, "lane.change('one', prompt=lane.args['to'])"]));
    let said = resume(&w, &id, &["--script", &fixed], 0);
    assert!(!said.contains("warning"), "the dry run of the new version has them too: {said}");
    assert_eq!((sessions(&w, &id, "one"), &of(&w.log(&id), "build.created")[0]["args"]), (1, &args));
    let o = w.run(&["resume-build", &id, "--arg", "n=3"]);
    assert!(o.status.code() == Some(2) && stderr(&o).contains("unknown option --arg for resume-build"), "{}", stderr(&o));

    // Without any the lane has an empty dict and the log says nothing of them.
    let w = world("args-none");
    let (id, _) = start(&w, &with_rest(&["assert lane.args == {}"]), &[], 0);
    assert_eq!(of(&w.log(&id), "build.created")[0].get("args"), None);

    let w = world("args-refused");
    let lane = w.lane("lane.py", &with_rest(&[]));
    let cases: [(&str, &[&str], &str); 4] = [
        (&lane, &["--arg", "n"], "--arg takes KEY=VALUE"),
        (&lane, &["--arg", "a b=1"], "the key of an --arg"),
        (&lane, &["--arg", "n=1", "--arg", "n=2"], "--arg n given twice"),
        (&lane, &["--arg"], "--arg needs a value"),
    ];
    for (lane, more, why) in cases {
        let o = w.run(&[&["start-build", "Add retry", "--lane", lane], more].concat());
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{more:?}");
        assert!(stderr(&o).contains(why), "{why}: {}", stderr(&o));
    }
}

/// `--script`, `--from` and `--keep-changed` on a build with data, a schema and a class.
#[test]
fn a_build_with_data_is_corrected_like_any_other() {
    let plan = |more: &str| format!("plan = lane.author('plan', {PARTS}{more})");
    let one = "lane.change('one', prompt=plan.data['parts'][0], schema={'type': 'object'})";
    let done = call(2, "result", json!({"status": "ok", "summary": "done", "commit": "@HEAD@", "data": {"n": 1}}));
    let stopped = |tag: &str| {
        let w = world(tag);
        w.sessions_of("one", &session(&[COMMIT.into(), done.clone()]));
        let (id, _) = start(&w, &with_rest(&[&plan(", by='scout'"), one, "raise ValueError('oops')"]), &[], 1);
        (w, id)
    };
    let used = |w: &World, id: &str| (sessions(w, id, "plan"), sessions(w, id, "one"));

    // Only the rest of the lane is new.
    let (w, id) = stopped("author-script");
    let fixed = w.lane("fixed.py", &with_rest(&[&plan(", by='scout'"), one, "assert plan.data == {'parts': ['a', 'b']}"]));
    resume(&w, &id, &["--script", &fixed], 0);
    assert_eq!(used(&w, &id), (1, 1));

    // From the author on: it is asked again, with another answer.
    let (w, id) = stopped("author-from");
    w.sessions_of("plan", &author(json!({"parts": ["c"]})));
    let fixed = w.lane("fixed.py", &with_rest(&[&plan(", by='scout'"), one, "assert plan.data == {'parts': ['c']}"]));
    resume(&w, &id, &["--script", &fixed, "--from", "plan"], 0);
    assert_eq!(used(&w, &id), (2, 2));
    assert!(step_file(&w, &id, "one", "brief.md").contains("\n# Lane instructions\n\nc\n"));

    // Another schema and class are changed arguments: a stop, or the result is kept as it is.
    let (w, id) = stopped("author-keep");
    let other = "plan = lane.author('plan', schema={'type': 'object', 'required': ['more']})";
    let fixed = w.lane("fixed.py", &with_rest(&[other, one, "assert plan.data == {'parts': ['a', 'b']}"]));
    let said = resume(&w, &id, &["--script", &fixed], 1);
    assert!(said.contains("with other arguments: by, schema") && said.contains("--keep-changed"), "{said}");
    resume(&w, &id, &["--keep-changed"], 0);
    assert_eq!(used(&w, &id), (1, 1));
    assert_eq!(of(&w.log(&id), "call.kept").iter().map(|k| k["call"].as_str().unwrap()).collect::<Vec<_>>(), ["plan"]);
}
