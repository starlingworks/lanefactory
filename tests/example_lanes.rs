//! The lanes of `examples/lanes/`, as they are in the repository: every file passes `check-lane`,
//! and each runs through a build with fake sessions to its good end. The commands a lane needs are
//! the test's own; of the shipped ones only the form is checked.

mod common;

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::world::*;
use common::{commit_file, git};
use serde_json::{Value, json};

/// The lanes the builds below run.
const BUILT: [&str; 5] = ["attempts.py", "migrate.py", "planned.py", "task.py", "upgrade.py"];

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"README\"]\n";

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/lanes")
}

fn listed() -> BTreeSet<String> {
    let names = std::fs::read_dir(folder()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
    names.filter(|n| n.ends_with(".py")).collect()
}

/// The arguments a lane cannot do without.
fn args_of(lane: &str) -> &'static [&'static str] {
    match lane {
        "upgrade.py" => &["--arg", "package=example"],
        _ => &[],
    }
}

/// A world whose changes commit and whose reviews, under the labels `reviews`, accept.
fn world(tag: &str, reviews: &[&str]) -> World {
    let w = World::new(tag, GATE);
    w.script("default", &ok_session());
    for label in reviews {
        w.sessions_of(label, &review_session(&[]));
    }
    w
}

/// Commits the executable `scripts/<name>`.
fn command(w: &World, name: &str, body: &str) {
    let file = w.repo().join("scripts").join(name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    commit_file(&w.repo(), &format!("scripts/{name}"), &format!("#!/bin/sh\n{body}\n"));
}

fn author(data: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "said", "data": data})));
    s
}

/// A build of the example `lane` that ends with `exit`: its final line and its log.
fn build(w: &World, lane: &str, more: &[&str], exit: i32) -> (Value, Vec<Value>) {
    let file = folder().join(lane);
    let o = w.run(&[&["start-build", "Add retry", "--lane", file.to_str().unwrap(), "--json"], more].concat());
    let (id, v) = finished(&o, exit);
    (v, w.log(&id))
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The labels of the sessions, in order.
fn sessions(log: &[Value]) -> Vec<&str> {
    of(log, "session.started").iter().map(|d| d["block"].as_str().unwrap()).collect()
}

/// What the lane asked for at its end.
fn ending(log: &[Value]) -> &Value {
    &of(log, "step.opened").pop().unwrap()["ending"]
}

fn passed(v: &Value) {
    assert_eq!((&v["outcome"], &v["verify"], &v["review"]), (&json!("pass"), &json!("full"), &json!("ok")), "{v}");
}

#[test]
fn every_example_passes_check_lane() {
    let lanes = listed();
    assert!(lanes.len() >= 5, "{lanes:?}");
    for lane in &lanes {
        let o = Command::new(env!("CARGO_BIN_EXE_lanefactory")).current_dir(folder()).args(["check-lane", lane]).args(args_of(lane)).output().unwrap();
        let out = stdout(&o);
        assert_eq!((o.status.code(), stderr(&o).as_str()), (Some(0), ""), "{lane}: {out}");
        assert!(!out.contains("warning: "), "{lane}: {out}");
        let end = out.lines().last().unwrap();
        assert!(end.starts_with("ending: ") && !end.starts_with("ending: fail"), "{lane}: {out}");
    }
}

#[test]
fn every_example_has_a_build_below() {
    assert_eq!(listed(), BUILT.map(String::from).into(), "a new example needs a build test and its name in BUILT");
}

#[test]
fn the_shipped_commands_are_executable_shell_scripts() {
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(folder().join("scripts")).unwrap() {
        let file = entry.unwrap().path();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o111, 0o111, "{}", file.display());
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("#!/bin/sh\n"), "{}", file.display());
        assert!(Command::new("sh").arg("-n").arg(&file).status().unwrap().success(), "{}", file.display());
        names.insert(file.file_name().unwrap().to_str().unwrap().to_string());
    }
    assert_eq!(names, ["list-places", "quick-check", "update-dependency"].map(String::from).into());
    assert!(folder().join("recipe.md").is_file());
}

/// The example command: files that use the old call, and exit 0 without any.
#[test]
fn list_places_prints_what_is_left() {
    let w = World::new("example-list", GATE);
    let list = || {
        let o = Command::new(folder().join("scripts/list-places")).current_dir(w.repo()).output().unwrap();
        (o.status.code(), stdout(&o))
    };
    assert_eq!(list(), (Some(0), String::new()));
    std::fs::create_dir_all(w.repo().join("src")).unwrap();
    commit_file(&w.repo(), "src/a.txt", "old_send(x)\n");
    commit_file(&w.repo(), "src/b.txt", "send(x)\n");
    assert_eq!(list(), (Some(0), "src/a.txt\n".into()));
}

#[test]
fn task_changes_tests_and_reviews() {
    let w = world("example-task", &["review"]);
    let (v, log) = build(&w, "task.py", &[], 0);
    passed(&v);
    assert_eq!(sessions(&log), ["implement", "review"]);
}

#[test]
fn upgrade_judges_what_the_command_changed() {
    let w = world("example-upgrade", &["review"]);
    command(&w, "update-dependency", "echo \"$1 2.0\" > versions.txt");
    let (v, log) = build(&w, "upgrade.py", args_of("upgrade.py"), 0);
    passed(&v);
    assert_eq!(sessions(&log), ["review"], "no agent works while nothing is broken");
    assert_eq!(git(&w.repo(), &["show", &format!("{}:versions.txt", v["commit"].as_str().unwrap())]), "example 2.0");
}

#[test]
fn upgrade_has_an_agent_repair_what_broke() {
    let w = World::new("example-upgrade-broken", "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n");
    w.script("default", &ok_session());
    w.sessions_of("review", &review_session(&[]));
    command(&w, "update-dependency", "echo \"$1 2.0\" > versions.txt");
    let (v, log) = build(&w, "upgrade.py", args_of("upgrade.py"), 0);
    passed(&v);
    assert_eq!(sessions(&log), ["implement", "review"]);
}

#[test]
fn upgrade_with_nothing_to_update_is_done_without_a_session() {
    let w = world("example-upgrade-none", &[]);
    command(&w, "update-dependency", "exit 0");
    let (v, log) = build(&w, "upgrade.py", args_of("upgrade.py"), 0);
    assert_eq!(v["outcome"], "done", "{v}");
    assert_eq!(ending(&log)["summary"], "example is already up to date");
    assert!(sessions(&log).is_empty());
}

#[test]
fn upgrade_without_a_package_says_how_to_name_one() {
    let w = world("example-upgrade-unnamed", &[]);
    let (v, log) = build(&w, "upgrade.py", &[], 1);
    assert_eq!(v["outcome"], "fail", "{v}");
    assert!(of(&log, "step.opened").iter().all(|d| d["op"] != "run"), "nothing ran");
}

#[test]
fn planned_makes_each_part_and_judges_the_whole() {
    let w = world("example-planned", &["part-1_review", "part-2_review", "review"]);
    w.sessions_of("plan", &author(json!({"parts": ["the parser; rm -rf ../x", "the printer"]})));
    let (v, log) = build(&w, "planned.py", &["--arg", "most=2"], 0);
    passed(&v);
    assert_eq!(sessions(&log), ["plan", "part-1/implement", "part-1/review", "part-2/implement", "part-2/review", "review"]);
    assert_eq!(ending(&log)["report"], json!({"parts": ["the parser; rm -rf ../x", "the printer"]}));
}

#[test]
fn planned_refuses_a_plan_it_cannot_use() {
    let long = "x".repeat(1001);
    for (tag, parts) in [("none", json!([])), ("many", json!(["a", "b", "c", "d", "e"])), ("blank", json!(["a", " "])), ("long", json!([long]))] {
        let w = world(&format!("example-plan-{tag}"), &[]);
        w.sessions_of("plan", &author(json!({ "parts": parts })));
        let (v, log) = build(&w, "planned.py", &[], 1);
        assert_eq!((&v["outcome"], sessions(&log)), (&json!("fail"), vec!["plan"]), "{tag}: {v}");
    }
}

#[test]
fn migrate_does_every_place() {
    let w = world("example-migrate", &["whole_review"]);
    command(&w, "list-places", "printf 'src/a.txt\\n\\nsrc/b.txt\\nsrc/c.txt\\n'");
    command(&w, "quick-check", "exit 0");
    let (v, log) = build(&w, "migrate.py", &[], 0);
    passed(&v);
    assert_eq!(sessions(&log), ["part-1/implement", "part-2/implement", "part-3/implement", "whole/review"]);
    assert_eq!(ending(&log)["report"], json!({"done": ["src/a.txt", "src/b.txt", "src/c.txt"], "skipped": []}));
}

#[test]
fn migrate_undoes_skips_and_reports_a_place_that_fails() {
    let w = world("example-migrate-skip", &["whole_review"]);
    command(&w, "list-places", "printf 'src/a.txt\\nsrc/b.txt\\nsrc/c.txt\\n'");
    command(&w, "quick-check", "case $LANEFACTORY_CALL in part-2/*) exit 1;; esac");
    let (v, log) = build(&w, "migrate.py", &[], 0);
    passed(&v);
    let want = json!({"done": ["src/a.txt", "src/c.txt"], "skipped": ["src/b.txt: the quick check still fails"]});
    assert_eq!(ending(&log)["report"], want);
    let moved = of(&log, "head.set");
    assert_eq!(moved.iter().map(|d| d["block"].as_str().unwrap()).collect::<Vec<_>>(), ["part-2/reset"]);
    // Two commits of the place that failed are under a ref, those of the others on the branch.
    let count = |range: &str| git(&w.repo(), &["rev-list", "--count", range]);
    let commit = v["commit"].as_str().unwrap();
    assert_eq!(count(&format!("main..{commit}")), "2");
    assert_eq!(count(&format!("{commit}..{}", moved[0]["was"]["main"].as_str().unwrap())), "2");
    // The review knows what was given up on.
    let opened = of(&log, "step.opened").into_iter().find(|d| d["block"] == "whole/review").unwrap();
    let asked = std::fs::read_to_string(w.build(&w.only_build()).join(opened["dir"].as_str().unwrap()).join("call.json")).unwrap();
    assert!(asked.contains("src/b.txt: the quick check still fails"), "{asked}");
}

#[test]
fn migrate_with_an_empty_list_is_done_and_a_bad_one_fails_without_a_session() {
    for (tag, list, exit, outcome) in [
        ("empty", "exit 0", 0, "done"),
        ("broken", "exit 3", 1, "fail"),
        ("many", "seq 31", 1, "fail"),
        ("long", "printf '%0201d\\n' 0", 1, "fail"),
        ("control", "printf 'a\\033[2Jb\\n'", 1, "fail"),
        ("tab-end", "printf 'src/a\\t\\nsrc/b\\n'", 1, "fail"),
        ("space-end", "printf 'src/a \\nsrc/b\\n'", 1, "fail"),
        ("space-last", "printf 'src/a\\nsrc/b '", 1, "fail"),
        ("space-start", "printf ' src/a\\nsrc/b\\n'", 1, "fail"),
    ] {
        let w = world(&format!("example-migrate-{tag}"), &[]);
        command(&w, "list-places", list);
        let (v, log) = build(&w, "migrate.py", &[], exit);
        assert_eq!((&v["outcome"], sessions(&log).len()), (&json!(outcome), 0), "{tag}: {v}");
    }
}

#[test]
fn attempts_goes_on_with_the_one_that_was_picked() {
    let w = world("example-attempts", &["review"]);
    w.sessions_of("judge", &author(json!({"best": "small"})));
    let (v, log) = build(&w, "attempts.py", &[], 0);
    passed(&v);
    assert_eq!(sessions(&log), ["small/implement", "clean/implement", "judge", "review"]);
    let small = of(&log, "step.result").into_iter().find(|d| d["block"] == "small/implement").unwrap();
    assert_eq!(v["commit"], commit_of(small));
    assert_eq!(ending(&log)["report"], json!({"best": "small"}));
}
