//! M2 tasks 1, 3 and 6 end to end: `--lane`, and the lane of a build: the flag, else the
//! profile's `lane`, else `feature` (M2 contract section 1; the default
//! since task 5). `direct` and `skeleton` are lanes of their own, both without a review.

mod common;

use common::commit_file;
use common::world::*;
use serde_json::json;

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";

fn refused(o: &std::process::Output, text: &str) {
    assert_eq!(o.status.code(), Some(2), "stdout {}\nstderr {}", stdout(o), stderr(o));
    assert!(stderr(o).contains(text), "{}", stderr(o));
}

#[test]
fn direct_and_skeleton_are_distinct_lanes() {
    let w = World::new("m2-direct", TESTS);
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry", "--lane", "direct", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!((v["lane"].as_str(), v["review"].as_str()), (Some("direct"), Some("none")));
    let events = w.log(&id);
    assert_eq!(events[0]["v"], 4, "log version 4");
    assert_eq!(events[0]["data"]["lane"], "direct");
    assert_eq!(events[1]["data"]["command"][3], "--lane");
    // `skeleton` goes the same way as since M1.
    let o = w.run(&["start-build", "Add retry", "--lane", "skeleton", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!((v["lane"].as_str(), v["review"].as_str()), (Some("skeleton"), Some("none")));
    let events = w.log(&id);
    assert_eq!(events[0]["data"]["lane"], "skeleton");
    assert_like_golden(&events, "success");
}

#[test]
fn the_lane_is_the_flag_else_the_profile_else_feature() {
    let w = World::new("m2-feature", TESTS);
    w.script("default", &ok_session());
    // A design session that asks: the build is on the feature lane and ends blocked.
    let mut ask = initialize();
    ask.push(call(1, "result", json!({"status": "blocked", "summary": "s", "question": "Which client?"})));
    w.script("02-design-a1", &ask);
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), 3);
    assert_eq!((v["lane"].as_str(), v["question"].as_str()), (Some("feature"), Some("Which client?")));
    refused(&w.run(&["start-build", "Add retry", "--lane", "full"]), "unknown lane full");

    // A profile naming `feature` selects it without `--lane`; `--lane direct` wins.
    let profile = std::fs::read_to_string(w.repo().join(".lanefactory/profile.toml")).unwrap();
    commit_file(&w.repo(), ".lanefactory/profile.toml", &profile.replace("lane = \"skeleton\"", "lane = \"feature\""));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(v["lane"], "feature");
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "direct", "--json"]), 0);
    assert_eq!(v["lane"], "direct");
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "skeleton", "--json"]), 0);
    assert_eq!(v["lane"], "skeleton");

    // A profile naming `direct` selects it; `--lane feature`
    // and `--lane skeleton` win.
    commit_file(&w.repo(), ".lanefactory/profile.toml", &profile.replace("lane = \"skeleton\"", "lane = \"direct\""));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((v["lane"].as_str(), v["review"].as_str()), (Some("direct"), Some("none")));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "skeleton", "--json"]), 0);
    assert_eq!((v["lane"].as_str(), v["review"].as_str()), (Some("skeleton"), Some("none")));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]), 3);
    assert_eq!(v["lane"], "feature");

    // A profile without `lane`: the default is `feature`.
    commit_file(&w.repo(), ".lanefactory/profile.toml", &profile.replace("lane = \"skeleton\"\n", ""));
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(v["lane"], "feature");
}
