//! Real logs of versions 1 and 2 (the M1 golden log `success.jsonl` and its `lane.json`,
//! kept in `tests/fixtures/v1/`; a log of the code before M2.1 in
//! `tests/fixtures/v2-direct/`), and a log of version 3, are refused cleanly by every command
//! (`show-build`, `cancel-build`, `resume-build`) with exit 2 (M2 contract section 3).
//! A version 4 log of a build that ran a TOML lane is shown, and neither resumed nor cancelled
//! (M2 contract section 4).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::world::*;
use serde_json::Value;

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";
/// A log of an older version: its files, build id and version, and the git common
/// directory its `build.created` names.
struct Old {
    events: &'static str,
    /// The `lane.json` beside it, when a fixture has one.
    lane: Option<&'static str>,
    id: &'static str,
    v: u64,
    repo: &'static str,
}
const V1: Old = Old { events: "v1/events.jsonl", lane: Some("v1/lane.json"), id: "add-retry-20261219", v: 1, repo: "/repo/.git" };
const V2: Old = Old { events: "v2-direct/events.jsonl", lane: Some("v2-direct/lane.json"), id: "repo-add-retry-20261220", v: 2, repo: "/world/repo/.git" };
/// Version 3 has no fixture of its own: the golden log with its version number.
const V3: Old = Old { events: "golden/success.jsonl", lane: None, id: "add-retry-20261219", v: 3, repo: "/repo/.git" };
/// A version 4 build of the TOML lane `feature`: finished and merged.
const TOML_LANE: Old = Old { events: "v4-feature/events.jsonl", lane: None, id: "repo-add-retry-20261225", v: 4, repo: "/world/repo/.git" };

fn refused(o: &std::process::Output, text: &str) {
    assert_eq!(o.status.code(), Some(2), "stdout {}\nstderr {}", stdout(o), stderr(o));
    assert!(stderr(o).contains(text), "{}", stderr(o));
}

/// Places the fixture as a build of the world's repository: only its `repo` is replaced,
/// everything else is the bytes the older code wrote.
fn place(w: &World, old: &Old) -> PathBuf {
    let text = std::fs::read_to_string(common::fixture(old.events)).unwrap();
    let text = if old.v == 3 { text.replace("{\"v\":4,", "{\"v\":3,") } else { text };
    assert!(text.lines().all(|l| l.starts_with(&format!("{{\"v\":{},", old.v))), "a version {} log", old.v);
    let repo = w.repo().join(".git").canonicalize().unwrap();
    let text = text.replace(&format!("\"{}\"", old.repo), &Value::String(repo.to_string_lossy().into_owned()).to_string());
    let dir = w.root().join("builds").join(old.id);
    std::fs::create_dir_all(&dir).unwrap();
    if let Some(lane) = old.lane {
        std::fs::copy(common::fixture(lane), dir.join("lane.json")).unwrap();
    }
    std::fs::write(dir.join("events.jsonl"), text).unwrap();
    dir
}

#[test]
fn a_version_1_log_is_refused_by_every_command() {
    refused_by_every_command(&V1);
}

#[test]
fn a_version_2_log_is_refused_by_every_command() {
    refused_by_every_command(&V2);
}

#[test]
fn a_version_3_log_is_refused_by_every_command() {
    refused_by_every_command(&V3);
}

fn refused_by_every_command(old: &Old) {
    let w = World::new(&format!("old-log-v{}", old.v), TESTS);
    let dir = place(&w, old);
    let before = std::fs::read(dir.join("events.jsonl")).unwrap();
    let older = format!("written by an older lanefactory (log version {} at line 1)", old.v);
    let older = older.as_str();

    // show-build, named and by default (the newest build of the repository).
    refused(&w.run(&["show-build", old.id]), older);
    refused(&w.run(&["show-build"]), older);
    let o = w.run(&["show-build", "--json"]);
    let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
    assert_eq!((v["exit"].as_i64(), o.status.code()), (Some(2), Some(2)));
    assert!(v["error"].as_str().unwrap().contains(older), "{v}");
    // cancel-build, named and by default (the one open build): exit 2, nothing written.
    refused(&w.run(&["cancel-build", old.id]), older);
    refused(&w.run(&["cancel-build"]), older);
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), before);
    // resume-build, named and by default (the one resumable build), with and without an
    // answer: exit 2, nothing written (M2 task 5).
    refused(&w.run(&["resume-build", old.id]), older);
    refused(&w.run(&["resume-build", old.id, "--answer", "yes"]), older);
    refused(&w.run(&["resume-build"]), older);
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), before);

    // start-build never opens another build's log: the old build neither blocks a
    // new build nor is touched by it (the new build takes the next free id).
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_ne!(id, old.id);
    assert_eq!(v["outcome"], "pass");
    assert_eq!(std::fs::read(dir.join("events.jsonl")).unwrap(), before);
    // The old build is still refused by name; the new one shows.
    refused(&w.run(&["show-build", old.id]), older);
    assert_eq!(w.run(&["show-build", &id]).status.code(), Some(0));
}

/// Every file of a build folder with its bytes.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    out
}

/// `resume-build` and `cancel-build` refuse the build by name in every form, and write nothing.
fn neither_continued_nor_cancelled(w: &World, dir: &Path) {
    let id = TOML_LANE.id;
    let before = files(dir);
    let want =
        format!("build {id} was written by an older lanefactory: it ran a TOML lane, which this version neither continues nor cancels; show-build shows it");
    for args in [
        &["resume-build", id][..],
        &["resume-build", id, "--answer", "x"],
        &["resume-build", id, "--max-sessions", "50"],
        &["resume-build", id, "--from", "implement"],
        &["cancel-build", id],
    ] {
        let o = w.run(args);
        refused(&o, &want);
        assert_eq!(stdout(&o), "", "{args:?}");
        let o = w.run(&[args, &["--json"]].concat());
        let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
        assert_eq!((o.status.code(), v["exit"].as_i64(), v["error"].as_str()), (Some(2), Some(2), Some(want.as_str())), "{args:?}");
        assert_eq!(files(dir), before, "{args:?}");
    }
}

fn shown(w: &World) -> (String, Value) {
    let o = w.run(&["show-build", TOML_LANE.id]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let json = w.run(&["show-build", TOML_LANE.id, "--json"]);
    assert_eq!(json.status.code(), Some(0), "{}", stderr(&json));
    (stdout(&o), serde_json::from_str(stdout(&json).trim()).unwrap())
}

#[test]
fn a_finished_build_of_a_toml_lane_is_shown_and_not_changed() {
    let w = World::new("old-toml-lane", TESTS);
    let dir = place(&w, &TOML_LANE);
    let (human, v) = shown(&w);
    assert_eq!((v["lane"].as_str(), v["outcome"].as_str(), v["merge"].as_str()), (Some("feature"), Some("pass"), Some("merged")));
    assert_eq!(v["next"], serde_json::json!([]));
    assert!(human.contains("step: implement a2 ok") && !human.contains("call: ") && !human.contains("script API"), "{human}");
    assert!(human.contains("state: stopped outcome: pass verify: full merge: merged review: ok"), "{human}");
    for key in ["sessions", "max_sessions", "stopped", "ended", "script"] {
        assert_eq!(v.get(key), None, "{key}");
    }
    neither_continued_nor_cancelled(&w, &dir);
    // Without an id `cancel-build` picks the one build that is not cancelled; a finished one is
    // none that `resume-build` would pick.
    refused(&w.run(&["cancel-build"]), "it ran a TOML lane");
    refused(&w.run(&["resume-build"]), "no stopped or blocked build");
}

/// The log cut off after a `step.opened`, as a killed driver left it.
#[test]
fn an_unfinished_build_of_a_toml_lane_is_shown_without_a_command() {
    let w = World::new("old-toml-lane-cut", TESTS);
    let dir = place(&w, &TOML_LANE);
    let whole = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let lines: Vec<&str> = whole.split_inclusive('\n').collect();
    let opened: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].contains("\"kind\":\"step.opened\"")).collect();
    assert_eq!(opened.len(), 8);
    // In its setup, in a session and in its record step.
    for at in [opened[0], opened[2], opened[7]] {
        std::fs::write(dir.join("events.jsonl"), lines[..=at].concat()).unwrap();
        let (human, v) = shown(&w);
        assert_eq!((&v["outcome"], v["merge"].as_str(), &v["next"]), (&Value::Null, Some("none"), &serde_json::json!([])), "{at}");
        assert!(!human.contains("resume-build") && !human.contains("cancel-build"), "{human}");
        neither_continued_nor_cancelled(&w, &dir);
        for command in ["resume-build", "cancel-build"] {
            refused(&w.run(&[command]), &format!("build {} was written by an older lanefactory: it ran a TOML lane", TOML_LANE.id));
        }
    }
}
