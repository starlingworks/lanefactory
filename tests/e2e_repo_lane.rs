//! The lanes of a repository (`.lanefactory/lanes/NAME.py`): chosen by name and by the profile,
//! read from the base commit, in place of a built-in; what the start says and refuses; the
//! session limit of a script build. `tests/script_crash.rs` kills the same lane at every event.

mod common;

use common::world::*;
use common::{commit_file, git};
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";
/// Rejects the state after the second change session: the second part repairs once.
const NOT_TWO: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test $(wc -l < retry.txt) -ne 2\"]\n";
const PLAIN: &str = "def main(lane):\n    lane.change()\n    lane.check()\n    lane.review()\n    lane.finish()\n";

fn world(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    w.script("default", &ok_session());
    for label in ["review", "app_review", "lib_review", "whole"] {
        w.sessions_of(label, &review_session(&[]));
    }
    w
}

/// Commits a profile with `top` before its environment file and tests.
fn profile(w: &World, top: &str) {
    let text = format!("schema = 1\nmerge = false\n{top}\nenv_file = \"{}\"\n{GATE}", w.path("env.sh").display());
    commit_file(&w.repo(), ".lanefactory/profile.toml", &text);
}

fn ending(w: &World, id: &str) -> Value {
    w.log(id).iter().rev().find(|e| e["kind"] == "outcome.set").unwrap()["data"].clone()
}

#[test]
fn a_lane_of_the_repository_is_chosen_by_name_and_by_the_profile() {
    in_parallel(&[true, false], |&by_name| {
        let w = world("repo-lane", NOT_TWO);
        w.commit_parts("parts");
        let mut args = vec!["start-build", "Add retry", "--json"];
        if by_name {
            args.extend(["--lane", "parts"]);
        } else {
            let old = std::fs::read_to_string(w.repo().join(".lanefactory/profile.toml")).unwrap();
            commit_file(&w.repo(), ".lanefactory/profile.toml", &old.replace("lane = \"skeleton\"", "lane = \"parts\""));
        }
        let base = git(&w.repo(), &["rev-parse", "HEAD"]);
        // What is only in the checkout is no part of the build.
        std::fs::write(w.repo().join(".lanefactory/lanes/parts_list.py"), "PARTS = []\n").unwrap();
        let o = w.run(&args);
        let (id, _) = finished(&o, 0);
        assert!(stderr(&o).contains(&format!("start-build: lane parts from .lanefactory/lanes/parts.py at {base}\n")), "{}", stderr(&o));
        assert!(!stderr(&o).contains("warning"), "{}", stderr(&o));
        let log = w.log(&id);
        assert_eq!((&log[0]["data"]["lane"], &log[0]["data"]["max_sessions"]), (&json!("parts.py"), &json!(12)));
        let blocks: Vec<String> = closed(&log).iter().map(|c| c.replace("#1 ok", "")).collect();
        assert_eq!(
            blocks,
            [
                "setup",
                "app/implement",
                "app/verify",
                "app/review",
                "lib/implement",
                "lib/verify#1 rejected",
                "lib/implement#2 ok",
                "lib/verify#2 ok",
                "lib/review",
                "whole",
                "record"
            ]
        );
        let brief = std::fs::read_to_string(w.build(&id).join("steps/02-app_implement-a1/brief.md")).unwrap();
        assert!(brief.contains("\n# Lane instructions\n\nWork on app/ only.\n"), "{brief}");
        assert!(brief.contains("\n# Inputs\n") && brief.contains("Short names, no comments that repeat the code."), "{brief}");
        let copy = w.build(&id).join("script/lane");
        let mut files: Vec<String> = std::fs::read_dir(&copy).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        files.sort();
        assert_eq!(files, ["parts.py", "parts_list.py", "style.md"]);
        assert!(std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap().contains("## Report"));
    });
}

#[test]
fn a_repository_lane_runs_instead_of_a_built_in() {
    in_parallel(&["skeleton", "feature"], |&name| {
        let w = world("repo-shadow", GATE);
        w.commit_lane(&format!("{name}.py"), PLAIN);
        let o = w.run(&["start-build", "Add retry", "--lane", name, "--json"]);
        let (id, _) = finished(&o, 0);
        assert!(stderr(&o).contains(&format!(", instead of the built-in lane {name}\n")), "{}", stderr(&o));
        assert_eq!(w.log(&id)[0]["data"]["lane"], format!("{name}.py"));
        // The others are the built-in ones.
        let o = w.run(&["start-build", "Add retry", "--lane", "direct", "--json"]);
        assert!(!stderr(&o).contains("start-build: lane"), "{}", stderr(&o));
        let direct = w.build_dirs().into_iter().find(|b| *b != id).unwrap();
        assert_eq!(w.log(&direct)[0]["data"]["lane"], "direct");
    });
}

/// The lane is that of the base commit: of `--target`, and not of the checkout.
#[test]
fn the_lane_is_read_at_the_base_commit() {
    let w = world("repo-target", GATE);
    git(&w.repo(), &["checkout", "-q", "-b", "other"]);
    w.commit_lane("mine.py", PLAIN);
    git(&w.repo(), &["checkout", "-q", "main"]);
    let refused = |args: &[&str], why: &str| {
        let o = w.run(&[&["start-build", "Add retry"], args].concat());
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains(why), "{args:?}: {}", stderr(&o));
    };
    refused(&["--lane", "mine"], "unknown lane mine: there is no .lanefactory/lanes/mine.py at commit ");
    std::fs::create_dir_all(w.repo().join(".lanefactory/lanes")).unwrap();
    std::fs::write(w.repo().join(".lanefactory/lanes/mine.py"), PLAIN).unwrap();
    refused(&["--lane", "mine"], "(the checkout has one that is not committed there)");
    refused(&["--lane", "mine"], "no built-in lane of that name (feature, direct, skeleton)");
    refused(&["--lane", "../mine"], "--lane takes the name of a lane");
    std::fs::remove_dir_all(w.repo().join(".lanefactory/lanes")).unwrap();
    finished(&w.run(&["start-build", "Add retry", "--lane", "mine", "--target", "other", "--json"]), 0);
}

/// Before the start a wrong name refuses, and what only the dry run finds is a warning.
#[test]
fn the_start_refuses_a_wrong_name_and_warns_of_a_dry_run() {
    let w = world("repo-start", GATE);
    let refused = |text: &str, why: &str| {
        w.commit_lane("mine.py", text);
        let o = w.run(&["start-build", "Add retry", "--lane", "mine"]);
        assert_eq!((o.status.code(), w.build_dirs().len()), (Some(2), 0), "{}", stderr(&o));
        assert!(stderr(&o).contains(why), "{}", stderr(&o));
    };
    refused("def main(lane):\n    lane.chagne()\n", "error: .lanefactory/lanes/mine.py:2: unknown name lane.chagne");
    refused("def main(lane):\n    lane.ask('x', 'why')\n", "error: .lanefactory/lanes/mine.py:2: unknown name lane.ask");
    std::os::unix::fs::symlink("mine.py", w.repo().join(".lanefactory/lanes/link.py")).unwrap();
    git(&w.repo(), &["add", "-A"]);
    refused(PLAIN, "holds a symlink (link.py)");
    git(&w.repo(), &["rm", "-qf", ".lanefactory/lanes/link.py"]);

    // Made-up results have no `retry.txt` among the files, the real one has.
    w.commit_lane("mine.py", "def main(lane):\n    assert 'retry.txt' in lane.change().files, 'nothing made'\n    lane.review()\n    lane.finish()\n");
    let o = w.run(&["start-build", "Add retry", "--lane", "mine", "--json"]);
    finished(&o, 0);
    let want = "start-build: warning: the dry run stopped at mine.py:2: AssertionError: nothing made\n";
    assert!(stderr(&o).contains(want), "{}", stderr(&o));
}

/// A build that ended at its session limit, from the profile or the command, goes on with a
/// higher one, at the call that was not opened.
#[test]
fn a_raised_session_limit_continues_the_build() {
    in_parallel(&["profile", "option"], |&from| {
        let w = world("repo-limit", GATE);
        w.commit_lane("mine.py", PLAIN);
        profile(&w, if from == "profile" { "lane = \"mine\"\nmax_sessions = 1" } else { "lane = \"mine\"\nmax_sessions = 9" });
        let mut args = vec!["start-build", "Add retry", "--json"];
        if from == "option" {
            args.extend(["--max-sessions", "1"]);
        }
        let (id, v) = finished(&w.run(&args), 4);
        assert_eq!(v["outcome"], "limit");
        let set = ending(&w, &id);
        assert_eq!((set["limit_kind"].as_str(), set["origin"]["block"].as_str()), (Some("sessions"), Some("review")));
        assert_eq!(closed(&w.log(&id)), ["setup#1 ok", "implement#1 ok", "verify#1 ok", "record#1 ok"], "the review is not opened");
        let shown = stdout(&w.run(&["show-build", &id]));
        assert!(shown.contains("lane mine.py (script API 1), sessions 1 of 1\n"), "{shown}");
        assert!(shown.contains(&format!("resume-build {id} --max-sessions N")), "{shown}");

        let events = w.log(&id).len();
        for args in [&["resume-build", &id][..], &["resume-build", &id, "--max-sessions", "1"]] {
            let o = w.run(args);
            assert_eq!((o.status.code(), w.log(&id).len()), (Some(2), events), "{args:?}: {}", stderr(&o));
            assert!(stderr(&o).contains("after 1 sessions") && stderr(&o).contains("--max-sessions N with N above 1"), "{}", stderr(&o));
        }
        let (_, v) = finished(&w.run(&["resume-build", &id, "--max-sessions", "2", "--json"]), 0);
        assert_eq!(v["outcome"], "pass");
        let log = w.log(&id);
        let reopened = &log.iter().find(|e| e["kind"] == "reopened").unwrap()["data"];
        assert_eq!(reopened, &json!({"reason": "retry", "block": "review", "answer": null, "after": "limit", "max_sessions": 2}));
        let changes = closed(&log).iter().filter(|c| c.starts_with("implement#")).count();
        assert_eq!(changes, 1, "no finished session runs twice");
        assert!(stdout(&w.run(&["show-build", &id])).contains("sessions 2 of 2\n"));
    });
}
