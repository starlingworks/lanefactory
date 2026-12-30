//! The automatic merge end to end (M2 contract section 12; `src/merge.rs`): real git in temporary repositories and the fake runtime. The
//! built binary runs `start-build`, `show-build`, `resume-build` and `cancel-build`;
//! `driver::start` runs in this process where a git failure or the driver's death is
//! injected (`driver::Deps::merge_faults`) or the git limit is shortened.

mod common;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::world::*;
use common::{commit_file, git};
use lanefactory::merge::{Fault, Point};
use serde_json::{Value, json};

/// The shortened git limit of the tests whose hook sleeps past it.
const LIMIT: Duration = Duration::from_secs(5);

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";

fn profile(w: &World, extra: &str) -> String {
    format!("schema = 1\nlane = \"skeleton\"\n{extra}env_file = \"{}\"\n{TESTS}", w.path("env.sh").display())
}

/// A world whose builds merge ([`World::merging`]).
fn merging_world(tag: &str) -> World {
    World::merging(tag, TESTS)
}

/// A merging world with `extra` in its profile, whose test notes for which block it runs.
fn noting_world(tag: &str, extra: &str) -> World {
    let w = merging_world(tag);
    set_noting_profile(&w, extra);
    w
}

fn set_noting_profile(w: &World, extra: &str) {
    let script = format!("echo \"$LANEFACTORY_BLOCK\" >> '{}'\ntest -f retry.txt\n", w.path("ran").display());
    std::fs::write(w.path("test.sh"), script).unwrap();
    let env = w.path("env.sh");
    let text =
        format!("schema = 1\nlane = \"skeleton\"\n{extra}env_file = \"{}\"\n[[tests]]\nrun = [\"sh\", \"{}\"]\n", env.display(), w.path("test.sh").display());
    commit_file(&w.repo(), ".lanefactory/profile.toml", &text);
}

/// The blocks the test of a [`noting_world`] ran for.
fn ran(w: &World) -> Vec<String> {
    std::fs::read_to_string(w.path("ran")).unwrap().lines().map(str::to_string).collect()
}

/// The build merged a rebased commit without a test of it, and every output says so.
fn merged_untested(w: &World, id: &str, v: &Value) {
    assert_eq!((v["merge"].as_str(), v.get("merge_tests")), (Some("merged-rebased"), Some(&Value::Null)));
    assert_eq!(ran(w), ["verify"], "no test ran on the rebased commit");
    let log = w.log(id);
    assert_eq!(kinds(&merge_events(&log)), ["merge.started", "merge.prepared", "merge.ended"]);
    assert!(log[0]["data"].get("merge_tests").is_none(), "off is not written");
    let shown: Value = serde_json::from_str(stdout(&w.run(&["show-build", id, "--json"])).trim()).unwrap();
    assert_eq!(shown.get("merge_tests"), Some(&Value::Null));
    let m = rev(&w.repo(), "main");
    let human = stdout(&w.run(&["show-build", id]));
    assert!(human.contains(&format!("\nmerged: main @ {}\nmerge-tests: none\n", &m[..12])), "{human}");
    let r = &parents(&w.repo(), &m)[1];
    let handoff = std::fs::read_to_string(w.build(id).join("handoff.md")).unwrap();
    let section =
        format!("\n## Merge\n\n- Status: merged-rebased\n- Target: main at {m}\n- Tests on the rebased commit {r}: none (the merged tree was not tested)\n");
    assert!(handoff.ends_with(&section), "{handoff}");
}

fn blocked_session(question: &str) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": question})));
    s
}

fn log_bytes(w: &World, id: &str) -> Vec<u8> {
    std::fs::read(w.build(id).join("events.jsonl")).unwrap()
}

/// `show-build` of an unreconciled attempt says `attempting` and offers `resume-build`,
/// writing nothing.
fn shows_attempting(w: &World, id: &str) {
    let before = log_bytes(w, id);
    let human = stdout(&w.run(&["show-build", id]));
    assert!(human.contains("state: stopped outcome: pass verify: full merge: attempting review: none"), "{human}");
    assert!(human.ends_with(&format!("next: lanefactory resume-build {id}\n")), "{human}");
    let v: Value = serde_json::from_str(stdout(&w.run(&["show-build", id, "--json"])).trim()).unwrap();
    assert_eq!((v["merge"].as_str(), v["outcome"].as_str()), (Some("attempting"), Some("pass")));
    assert_eq!(log_bytes(w, id), before, "show-build reads only");
}

/// `resume-build` reconciles the attempt: one `merge.ended`, no step, no driver; then the
/// build is an ended pass. Returns the final line.
fn reconciled_by_resume(w: &World, id: &str, args: &[&str]) -> Value {
    let before = w.log(id);
    let mut all = vec!["resume-build"];
    all.extend_from_slice(args);
    all.push("--json");
    let (rid, v) = finished(&w.run(&all), 0);
    assert_eq!(rid, id);
    let after = w.log(id);
    assert_eq!(kinds(&after[before.len()..]), ["merge.ended"], "only the ending is written");
    let again = w.run(&["resume-build", id]);
    assert_eq!(again.status.code(), Some(2), "{}", stderr(&again));
    assert!(stderr(&again).contains(&format!("build {id} ended pass")), "{}", stderr(&again));
    v
}

#[test]
fn merged_by_compare_and_swap_when_no_worktree_holds_the_target() {
    let w = merging_world("merge-cas");
    git(&w.repo(), &["checkout", "-q", "-b", "side"]);
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    let verified = v["commit"].as_str().unwrap().to_string();
    let m = rev(&w.repo(), "main");
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str(), v["merge_commit"].as_str()), (Some("pass"), Some("merged"), Some(m.as_str())));
    assert_eq!(v["next"], json!([]));
    // Step 6: a two-parent commit, parents T and R (= V, no rebase), R's tree, a fixed message.
    assert_eq!(parents(&w.repo(), &m), [base.clone(), verified.clone()]);
    assert_eq!(rev(&w.repo(), &format!("{m}^{{tree}}")), rev(&w.repo(), &format!("{verified}^{{tree}}")));
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", &m]), format!("Merge lanefactory/{id}"));
    // Step 9: the build branch stays at R; the checkout on another branch is untouched.
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), verified);
    assert_eq!(git(&w.repo(), &["symbolic-ref", "--short", "HEAD"]), "side");
    let events = w.log(&id);
    assert_eq!(events[0]["data"]["merge"], true, "the selection is frozen in build.created");
    let tail: Vec<&str> = kinds(&events).into_iter().rev().take(5).rev().collect();
    assert_eq!(tail, ["outcome.set", "merge.started", "merge.prepared", "merge.ended", "driver.released"]);
    assert_eq!(
        merge_events(&events),
        [
            json!({"kind": "merge.started", "data": {"repo": "main", "target": "main", "t": base, "v": verified}}),
            json!({"kind": "merge.prepared", "data": {"repo": "main", "r": verified, "m": m}}),
            json!({"kind": "merge.ended", "data": {"repo": "main", "merged": true, "rebased": false, "commit": m}}),
        ]
    );
}

#[test]
fn merged_into_the_clean_main_checkout_updates_its_files() {
    let w = merging_world("merge-checkout");
    w.script("default", &ok_session());
    std::fs::write(w.repo().join("notes.txt"), "untracked\n").unwrap();
    let o = w.run(&["start-build", "Add retry"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let out = stdout(&o);
    let id = out.lines().next().unwrap().to_string();
    let m = rev(&w.repo(), "main");
    assert!(out.contains("state: stopped outcome: pass verify: full merge: merged review: none holds: none\n"), "{out}");
    assert!(out.contains(&format!("merged: main @ {}\n", &m[..12])), "{out}");
    assert!(!out.contains("next:"), "{out}");
    assert_eq!(parents(&w.repo(), &m).len(), 2);
    // The checkout moved with its branch: the build's file is there, nothing is changed.
    assert!(std::fs::read_to_string(w.repo().join("retry.txt")).unwrap().contains("implement"));
    assert_eq!(git(&w.repo(), &["status", "--porcelain", "--untracked-files=no"]), "");
    assert!(w.repo().join("notes.txt").is_file(), "an untracked file is left alone");
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), parents(&w.repo(), &m)[1]);
}

#[test]
fn a_moved_target_without_overlap_gives_merged_rebased() {
    let w = noting_world("merge-rebased", "");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    let verified = v["commit"].as_str().unwrap().to_string();
    assert_eq!(v["merge"], "merged-rebased");
    assert_eq!(v["next"], json!([]));
    let m = rev(&w.repo(), "main");
    assert_eq!(v["merge_commit"], m.as_str());
    let [t, r] = parents(&w.repo(), &m).try_into().unwrap();
    // Step 4: the branch was rebased onto T in the build worktree; it stays at R.
    assert_ne!(r, verified);
    assert_eq!(parents(&w.repo(), &r), std::slice::from_ref(&t));
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", &t]), "target moves");
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), r);
    assert!(!rebase_in_progress(&worktree(&w, &id)));
    // The merged tree has both sides; `verify` is about V, and nothing tested R.
    assert!(w.repo().join("other.txt").is_file() && w.repo().join("retry.txt").is_file());
    assert_eq!(v["verify"], "full");
    let ev = merge_events(&w.log(&id));
    assert_eq!(ev[0]["data"], json!({"repo": "main", "target": "main", "t": t, "v": verified}));
    assert_eq!(ev[1]["data"], json!({"repo": "main", "r": r, "m": m}));
    assert_eq!(ev[2]["data"], json!({"repo": "main", "merged": true, "rebased": true, "commit": m}));
    merged_untested(&w, &id, &v);
    // What `start-build` itself prints in the human form.
    let w = noting_world("merge-rebased-human", "merge_tests = false\n");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let out = stdout(&w.run(&["start-build", "Add retry"]));
    assert!(out.contains(&format!("\nmerged: main @ {}\nmerge-tests: none\n", &rev(&w.repo(), "main")[..12])), "{out}");
}

/// A target that moves again after the rebase is not published onto, nor is the merge tried again.
#[test]
fn a_target_that_moves_after_the_rebase_is_not_merged() {
    let w = noting_world("merge-late-move", "");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let faults = |p: Point| {
        if p == Point::Rebased {
            commit_file(&w.repo(), "late.txt", "late\n");
        }
        None
    };
    let (id, v) = finished_in_process(&w, &faults);
    assert_eq!((v["merge"].as_str(), v.get("merge_tests")), (Some("not-merged"), None));
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.prepared", "merge.ended"]);
    assert_eq!(ran(&w), ["verify"]);
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

/// Whether the merge tests what it rebased is fixed when the build starts: the profile that
/// changes meanwhile, which also moves the target, does not count.
#[test]
fn a_resumed_build_keeps_its_choice_of_tests_on_the_rebased_commit() {
    for (tag, before, after) in [("merge-tests-off", "", "merge_tests = true\n"), ("merge-tests-on", "merge_tests = true\n", "")] {
        let w = noting_world(tag, before);
        w.script("02-implement-a1", &blocked_session("Which file holds the retry count?"));
        w.script("default", &ok_session());
        let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
        set_noting_profile(&w, after);
        let (_, v) = finished(&w.run(&["resume-build", &id, "--answer", "retry.txt", "--json"]), 0);
        if before.is_empty() {
            merged_untested(&w, &id, &v);
        } else {
            assert_eq!(w.log(&id)[0]["data"]["merge_tests"], true);
            assert_eq!((&v["merge"], &v["merge_tests"]["verdict"]), (&json!("merged-rebased"), &json!("ok")));
            assert_eq!(v["merge_tests"]["commit"], parents(&w.repo(), "main")[1].as_str());
            assert_eq!(ran(&w), ["verify", "merge"]);
        }
    }
}

#[test]
fn a_conflicting_target_gives_not_merged_with_the_branch_back_at_v() {
    let w = merging_world("merge-conflict");
    w.script("default", &session_with(&[move_target(&w, "retry.txt", "clash")]));
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    assert!(stderr(&o).contains("not merged into main"), "{}", stderr(&o));
    let verified = v["commit"].as_str().unwrap().to_string();
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str(), v["merge_commit"].as_str()), (Some("pass"), Some("not-merged"), None));
    assert_eq!(v["next"], json!([format!("git merge lanefactory/{id}")]));
    branch_back_at(&w, &id, &verified);
    // The target and its checkout are untouched.
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves");
    assert_eq!(std::fs::read_to_string(w.repo().join("retry.txt")).unwrap(), "clash\n");
    assert_eq!(git(&w.repo(), &["status", "--porcelain", "--untracked-files=no"]), "");
    let ev = merge_events(&w.log(&id));
    assert_eq!(kinds(&ev), ["merge.started", "merge.ended"]);
    assert_eq!(ev[1]["data"], json!({"repo": "main", "merged": false, "rebased": false, "commit": null}));
}

#[test]
fn a_tracked_change_in_the_target_checkout_is_left_alone() {
    let w = merging_world("merge-dirty");
    let r = w.repo();
    w.script("default", &session_with(&[format!("!printf 'dirty\\n' >> '{}/README'", r.display())]));
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&w.repo(), "main"), base);
    assert_eq!(std::fs::read_to_string(w.repo().join("README")).unwrap(), "base\ndirty\n", "the checkout is not reset");
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
    // The merge commit was prepared; the publication refused the checkout.
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.prepared", "merge.ended"]);
}

#[test]
fn a_dirty_second_worktree_on_the_target_is_left_alone() {
    let w = merging_world("merge-second-wt");
    git(&w.repo(), &["checkout", "-q", "-b", "side"]);
    let wt2 = w.path("wt2");
    git(&w.repo(), &["worktree", "add", "-q", wt2.to_str().unwrap(), "main"]);
    w.script("default", &session_with(&[format!("!printf 'dirty\\n' >> '{}/README'", wt2.display())]));
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&w.repo(), "main"), base);
    assert_eq!(std::fs::read_to_string(wt2.join("README")).unwrap(), "base\ndirty\n");
    assert_eq!(git(&w.repo(), &["symbolic-ref", "--short", "HEAD"]), "side");
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

#[test]
fn a_target_gone_before_the_merge_ends_not_merged_with_nothing_touched() {
    let w = merging_world("merge-gone");
    git(&w.repo(), &["branch", "rel"]);
    w.script("default", &session_with(&["!git branch -q -D rel".to_string()]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--target", "rel", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    let events = w.log(&id);
    let ev = merge_events(&events);
    assert_eq!(ev[0]["data"], json!({"repo": "main", "target": "rel", "t": null, "v": v["commit"]}));
    assert_eq!(kinds(&ev), ["merge.started", "merge.ended"]);
    // Step 2: one append of both, nothing in between.
    let at = events.iter().position(|e| e["kind"] == "merge.started").unwrap();
    assert_eq!(events[at + 1]["kind"], "merge.ended");
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

#[test]
fn no_merge_flag_and_profile_merge_false_give_none() {
    let w = merging_world("merge-off-flag");
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--no-merge", "--json"]), 0);
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("none"), None));
    assert_eq!(v["next"], json!([format!("git merge lanefactory/{id}")]));
    let events = w.log(&id);
    assert!(merge_events(&events).is_empty());
    assert!(events[0]["data"].get("merge").is_none(), "merge off is not written");
    assert_eq!(rev(&w.repo(), "main"), base);

    let w = merging_world("merge-off-profile");
    commit_file(&w.repo(), ".lanefactory/profile.toml", &profile(&w, "merge = false\n"));
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["merge"], "none");
    assert!(merge_events(&w.log(&id)).is_empty());
    assert_eq!(rev(&w.repo(), "main"), base);
}

#[test]
fn a_build_that_does_not_pass_has_no_merge_events() {
    let w = merging_world("merge-fail");
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "fail", "summary": "cannot do it"})));
    w.script("default", &s);
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 1);
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str()), (Some("fail"), Some("none")));
    let events = w.log(&id);
    assert_eq!(events[0]["data"]["merge"], true);
    assert!(merge_events(&events).is_empty());
}

#[test]
fn a_signing_failure_ends_not_merged() {
    let w = merging_world("merge-sign");
    git(&w.repo(), &["config", "commit.gpgsign", "true"]);
    git(&w.repo(), &["config", "gpg.program", "false"]);
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&w.repo(), "main"), base);
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.ended"]);
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

#[test]
fn a_git_command_past_its_limit_ends_not_merged() {
    let w = merging_world("merge-limit");
    w.hook("pre-rebase", "sleep 30");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let t0 = Instant::now();
    // The limit applies to every git command, the restoration's too: 5 s leaves them room.
    let (code, out) = start_in_process(&w, None, &lanefactory::merge::no_faults, LIMIT);
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(v["merge"], "not-merged");
    branch_back_at(&w, lines[0], v["commit"].as_str().unwrap());
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves");
}

#[test]
fn injected_failures_of_rebase_commit_tree_and_publication_restore_the_branch() {
    for (tag, at, moved, want) in [
        ("merge-f-rebase", Point::Rebase, true, vec!["merge.started", "merge.ended"]),
        ("merge-f-tree", Point::CommitTree, true, vec!["merge.started", "merge.ended"]),
        ("merge-f-publish", Point::Publish, false, vec!["merge.started", "merge.prepared", "merge.ended"]),
    ] {
        let w = merging_world(tag);
        let before = if moved { vec![move_target(&w, "other.txt", "theirs")] } else { vec![] };
        w.script("default", &session_with(&before));
        let faults = move |p: Point| (p == at).then_some(Fault::Fail);
        let (id, v) = finished_in_process(&w, &faults);
        assert_eq!(v["merge"], "not-merged", "{tag}");
        assert_eq!(kinds(&merge_events(&w.log(&id))), want, "{tag}");
        branch_back_at(&w, &id, v["commit"].as_str().unwrap());
        let subject = git(&w.repo(), &["log", "-1", "--format=%s", "main"]);
        assert_ne!(subject, format!("Merge lanefactory/{id}"), "{tag}: the target is untouched");
    }
}

#[test]
fn a_restoration_that_cannot_be_verified_stays_attempting_until_resume_build() {
    let w = merging_world("merge-f-restore");
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let faults = |p: Point| matches!(p, Point::Publish | Point::Restore).then_some(Fault::Fail);
    let (id, v) = finished_in_process(&w, &faults);
    // Step 10: nothing appended, the pass and exit 0 stand, the caller is told to resume.
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str()), (Some("pass"), Some("attempting")));
    assert_eq!(v["next"], json!([format!("lanefactory resume-build {id}")]));
    let events = w.log(&id);
    assert_eq!(kinds(&events).last(), Some(&"driver.released"));
    assert_eq!(kinds(&merge_events(&events)), ["merge.started", "merge.prepared"]);
    shows_attempting(&w, &id);
    // Step 12: resume-build (picked by default) finishes it without any fault.
    let v = reconciled_by_resume(&w, &id, &[]);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&w.repo(), "main"), base);
}

#[test]
fn a_driver_dead_before_the_rebase_is_reconciled_not_merged() {
    let w = merging_world("merge-die-started");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let id = died_at(&w, Point::Started);
    let verified = w.log(&id).iter().find(|e| e["kind"] == "merge.started").unwrap()["data"]["v"].as_str().unwrap().to_string();
    shows_attempting(&w, &id);
    let opened = kinds(&w.log(&id)).iter().filter(|k| **k == "step.opened").count();
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v["outcome"].as_str()), (Some("not-merged"), Some("pass")));
    assert_eq!(kinds(&w.log(&id)).iter().filter(|k| **k == "step.opened").count(), opened, "no step is rerun");
    branch_back_at(&w, &id, &verified);
}

#[test]
fn a_driver_dead_after_the_rebase_is_reconciled_with_the_branch_back_at_v() {
    let w = noting_world("merge-die-rebased", "");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let id = died_at(&w, Point::Rebased);
    let verified = w.log(&id).iter().find(|e| e["kind"] == "merge.started").unwrap()["data"]["v"].as_str().unwrap().to_string();
    assert_ne!(rev(&w.repo(), &format!("lanefactory/{id}")), verified, "the rebase moved the branch");
    shows_attempting(&w, &id);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v.get("merge_tests")), (Some("not-merged"), None));
    assert_eq!(ran(&w), ["verify"]);
    branch_back_at(&w, &id, &verified);
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves");
}

#[test]
fn a_driver_dead_in_a_conflicting_rebase_leaves_it_to_the_reconciliation() {
    let w = merging_world("merge-die-conflict");
    w.script("default", &session_with(&[move_target(&w, "retry.txt", "clash")]));
    let id = died_at(&w, Point::RebaseFailed);
    let verified = w.log(&id).iter().find(|e| e["kind"] == "merge.started").unwrap()["data"]["v"].as_str().unwrap().to_string();
    assert!(rebase_in_progress(&worktree(&w, &id)), "the dead driver left the rebase");
    shows_attempting(&w, &id);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!(v["merge"], "not-merged");
    branch_back_at(&w, &id, &verified);
}

#[test]
fn a_driver_dead_before_the_publication_is_reconciled_not_merged() {
    let w = merging_world("merge-die-prepared");
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let id = died_at(&w, Point::Prepared);
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.prepared"]);
    shows_attempting(&w, &id);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("not-merged"), None));
    assert_eq!(rev(&w.repo(), "main"), base);
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

#[test]
fn a_driver_dead_after_the_publication_is_reconciled_merged() {
    let w = noting_world("merge-die-published", "");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let id = died_at(&w, Point::Published);
    let m = rev(&w.repo(), "main");
    let prepared = w.log(&id).iter().find(|e| e["kind"] == "merge.prepared").unwrap()["data"].clone();
    assert_eq!(prepared["m"], m.as_str(), "the target already holds M");
    shows_attempting(&w, &id);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("merged-rebased"), Some(m.as_str())));
    assert_eq!(v["next"], json!([]));
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), prepared["r"].as_str().unwrap(), "the build branch stays at R");
    merged_untested(&w, &id, &v);
}

/// Nothing but `merge.ended` is written by a reconciliation, so that event names the lanefactory
/// that did it when another one created the build.
#[test]
fn a_reconciliation_by_another_lanefactory_is_named() {
    for (tag, at, merge, command) in [
        ("merge-tool-published", Point::Published, "merged", "resume-build"),
        ("merge-tool-prepared", Point::Prepared, "not-merged", "resume-build"),
        ("merge-tool-cancel", Point::Published, "merged", "cancel-build"),
    ] {
        let w = merging_world(tag);
        w.script("default", &ok_session());
        let id = died_at(&w, at);
        let own = w.recorded_handoff(&id);
        let tools = w.age_tool(&id);
        if command == "resume-build" {
            assert_eq!(reconciled_by_resume(&w, &id, &[&id])["merge"], merge);
        } else {
            assert_eq!(w.run(&[command, &id]).status.code(), Some(0));
        }
        let log = w.log(&id);
        let ended = log.iter().find(|e| e["kind"] == "merge.ended").unwrap();
        assert_eq!(ended["data"]["tool"], tools.1.as_str(), "{tag}");
        w.names_both_tools(&id, &tools, &own);
        let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
        assert!(handoff.contains(&format!("\n## Merge\n\n- Status: {merge}\n")), "{handoff}");
    }
    // The same lanefactory is not named again.
    let w = merging_world("merge-tool-same");
    w.script("default", &ok_session());
    let id = died_at(&w, Point::Published);
    reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!(merge_events(&w.log(&id)).last().unwrap()["data"].get("tool"), None);
}

/// The driver dies between the record step and `outcome.set`; another lanefactory sets the outcome,
/// with and without a merge after it.
#[test]
fn a_resume_after_the_record_step_by_another_lanefactory_is_named_in_the_handoff() {
    for (tag, no_merge) in [("merge-tool-recorded", false), ("merge-tool-recorded-off", true)] {
        let w = merging_world(tag);
        if no_merge {
            commit_file(&w.repo(), ".lanefactory/profile.toml", &profile(&w, "merge = false\n"));
        }
        w.script("default", &ok_session());
        let recorded = |p: lanefactory::driver::Point| {
            matches!(p, lanefactory::driver::Point::Logged(_))
                && w.log(&w.only_build()).last().is_some_and(|e| e["kind"] == "step.result" && e["data"]["block"] == "record")
        };
        assert_eq!(w.start_here("", Some(&recorded), |_| {}).0, 1);
        let id = w.only_build();
        let own = w.recorded_handoff(&id);
        let tools = w.age_tool(&id);
        let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
        assert_eq!(v["merge"], if no_merge { "none" } else { "merged" });
        w.names_both_tools(&id, &tools, &own);
    }
}

#[test]
fn cancel_build_reconciles_first_and_never_undoes_a_merge() {
    let w = merging_world("merge-die-cancel-merged");
    w.script("default", &ok_session());
    let id = died_at(&w, Point::Published);
    let m = rev(&w.repo(), "main");
    let before = w.log(&id).len();
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str(), v["merge_commit"].as_str()), (Some("cancelled"), Some("merged"), Some(m.as_str())));
    let events = w.log(&id);
    assert_eq!(kinds(&events[before..]), ["merge.ended", "outcome.set"]);
    assert_eq!(rev(&w.repo(), "main"), m, "the merge stays");

    let w = merging_world("merge-die-cancel-prepared");
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let id = died_at(&w, Point::Prepared);
    let o = w.run(&["cancel-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: Value = serde_json::from_str(stdout(&o).trim()).unwrap();
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str()), (Some("cancelled"), Some("not-merged")));
    assert_eq!(rev(&w.repo(), "main"), base);
    let verified = w.log(&id).iter().find(|e| e["kind"] == "merge.started").unwrap()["data"]["v"].as_str().unwrap().to_string();
    branch_back_at(&w, &id, &verified);
}

/// A resumed build that passes merges with the selection frozen at
/// creation, on and off.
#[test]
fn a_resumed_pass_merges_with_the_frozen_selection_on_and_off() {
    let w = merging_world("merge-resumed-on");
    w.script("02-implement-a1", &blocked_session("Which file holds the retry count?"));
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    assert_eq!(w.log(&id)[0]["data"]["merge"], true);
    let (_, v) = finished(&w.run(&["resume-build", &id, "--answer", "retry.txt", "--json"]), 0);
    assert_eq!(v["merge"], "merged");
    let m = rev(&w.repo(), "main");
    assert_eq!(v["merge_commit"], m.as_str());
    assert_eq!(parents(&w.repo(), &m)[0], base);

    let w = merging_world("merge-resumed-off");
    w.script("02-implement-a1", &blocked_session("Which file holds the retry count?"));
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--no-merge", "--json"]), 3);
    // The profile says merge (the default); the build was created with --no-merge.
    let (_, v) = finished(&w.run(&["resume-build", &id, "--answer", "retry.txt", "--json"]), 0);
    assert_eq!(v["merge"], "none");
    assert!(merge_events(&w.log(&id)).is_empty());
    assert_eq!(rev(&w.repo(), "main"), base);
}

/// `git merge --ff-only` moves the target ref, then runs `post-merge` in the
/// user's checkout; a hook that outlives the limit is killed after the ref moved. The
/// target holds M, so the attempt ends merged and the build branch stays at R.
#[test]
fn a_post_merge_hook_past_the_limit_still_ends_merged() {
    let w = merging_world("merge-post-merge");
    w.hook("post-merge", "sleep 30");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let t0 = Instant::now();
    let (code, out) = start_in_process(&w, None, &lanefactory::merge::no_faults, LIMIT);
    assert!(t0.elapsed() < Duration::from_secs(25), "{:?}", t0.elapsed());
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    let m = rev(&w.repo(), "main");
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("merged-rebased"), Some(m.as_str())));
    assert_eq!(v["next"], json!([]));
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{}", lines[0])), parents(&w.repo(), &m)[1], "the build branch stays at R");
    assert_eq!(kinds(&merge_events(&w.log(lines[0]))), ["merge.started", "merge.prepared", "merge.ended"]);
}

/// A publication that took effect and then reported failure ends merged,
/// on both paths (compare-and-swap with the checkout on another branch, `merge --ff-only`
/// in the main checkout after the target moved).
#[test]
fn a_publication_that_took_effect_and_reported_failure_ends_merged() {
    for (tag, cas) in [("merge-fa-cas", true), ("merge-fa-checkout", false)] {
        let w = merging_world(tag);
        let before = if cas {
            git(&w.repo(), &["checkout", "-q", "-b", "side"]);
            vec![]
        } else {
            vec![move_target(&w, "other.txt", "theirs")]
        };
        w.script("default", &session_with(&before));
        let faults = |p: Point| (p == Point::Publish).then_some(Fault::FailAfter);
        let (code, out) = start_in_process(&w, Some("main"), &faults, lanefactory::merge::GIT_LIMIT);
        assert_eq!(code, 0, "{tag}: {out}");
        let lines: Vec<&str> = out.lines().collect();
        let v: Value = serde_json::from_str(lines[1]).unwrap();
        let m = rev(&w.repo(), "main");
        let want = if cas { "merged" } else { "merged-rebased" };
        assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some(want), Some(m.as_str())), "{tag}");
        assert_eq!(parents(&w.repo(), &m).len(), 2, "{tag}");
        assert_eq!(rev(&w.repo(), &format!("lanefactory/{}", lines[0])), parents(&w.repo(), &m)[1], "{tag}: the build branch stays at R");
    }
}

/// A stop (SIGINT or SIGTERM) that arrives when the publication starts
/// does not cut it short; the attempt ends merged, on both paths.
#[test]
fn a_stop_during_the_publication_lets_it_finish() {
    for (tag, cas) in [("merge-stop-pub-cas", true), ("merge-stop-pub-checkout", false)] {
        let w = merging_world(tag);
        if cas {
            git(&w.repo(), &["checkout", "-q", "-b", "side"]);
        }
        w.script("default", &ok_session());
        let stop = AtomicBool::new(false);
        let faults = |p: Point| {
            if p == Point::Publish {
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            None
        };
        let (code, out) = start_stoppable(&w, Some("main"), &faults, lanefactory::merge::GIT_LIMIT, &stop);
        assert_eq!(code, 0, "{tag}: {out}");
        let v: Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("merged"), Some(rev(&w.repo(), "main").as_str())), "{tag}");
    }
}

/// A stop during the rebase stops it; the attempt ends not merged with the
/// build branch back at V and the target untouched.
#[test]
fn a_stop_during_the_rebase_ends_not_merged_with_the_branch_back_at_v() {
    let w = merging_world("merge-stop-rebase");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let stop = AtomicBool::new(false);
    let faults = |p: Point| {
        if p == Point::Rebase {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        None
    };
    let (code, out) = start_stoppable(&w, None, &faults, lanefactory::merge::GIT_LIMIT, &stop);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((v["outcome"].as_str(), v["merge"].as_str()), (Some("pass"), Some("not-merged")));
    assert_eq!(kinds(&merge_events(&w.log(lines[0]))), ["merge.started", "merge.ended"]);
    branch_back_at(&w, lines[0], v["commit"].as_str().unwrap());
    assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves");
}

/// A clean second worktree that holds the target gets the merge by
/// `merge --ff-only`; the main checkout on another branch is untouched.
#[test]
fn merged_into_a_clean_second_worktree_on_the_target() {
    let w = merging_world("merge-second-wt-ok");
    git(&w.repo(), &["checkout", "-q", "-b", "side"]);
    let wt2 = w.path("wt2");
    git(&w.repo(), &["worktree", "add", "-q", wt2.to_str().unwrap(), "main"]);
    w.script("default", &ok_session());
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    let m = rev(&w.repo(), "main");
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("merged"), Some(m.as_str())));
    assert_eq!(rev(&wt2, "HEAD"), m);
    assert!(std::fs::read_to_string(wt2.join("retry.txt")).unwrap().contains("implement"));
    assert_eq!(git(&wt2, &["status", "--porcelain", "--untracked-files=no"]), "");
    assert_eq!(git(&w.repo(), &["symbolic-ref", "--short", "HEAD"]), "side");
}

/// A main checkout on a detached HEAD with no operation in progress does not
/// hold the target; the compare-and-swap merges and the checkout stays where it was.
#[test]
fn a_detached_main_checkout_does_not_hold_the_target() {
    let w = merging_world("merge-detached");
    let base = rev(&w.repo(), "main");
    git(&w.repo(), &["checkout", "-q", "--detach"]);
    w.script("default", &ok_session());
    let (_, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    assert_eq!((v["merge"].as_str(), v["merge_commit"].as_str()), (Some("merged"), Some(rev(&w.repo(), "main").as_str())));
    assert_eq!(rev(&w.repo(), "HEAD"), base);
    assert_eq!(git(&w.repo(), &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD", "still detached");
}

/// A rebase of the target stopped in the main checkout (HEAD detached, the
/// target ref still at T) leaves the target in use: not merged, the target at T and the
/// user's rebase as it was.
#[test]
fn a_target_being_rebased_in_a_checkout_is_not_merged() {
    let w = merging_world("merge-target-rebasing");
    let r = w.repo();
    git(&r, &["branch", "clash"]);
    git(&r, &["checkout", "-q", "clash"]);
    commit_file(&r, "README", "clash\n");
    git(&r, &["checkout", "-q", "main"]);
    commit_file(&r, "README", "mine\n");
    let t = rev(&r, "main");
    let rd = r.display();
    w.script(
        "default",
        &session_with(&[format!("!git -C '{rd}' rebase -q clash >/dev/null 2>&1; test -d \"$(git -C '{rd}' rev-parse --absolute-git-dir)/rebase-merge\"")]),
    );
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&r, "main"), t);
    assert!(rebase_in_progress(&r), "the user's rebase is left alone");
    let gd = PathBuf::from(git(&r, &["rev-parse", "--absolute-git-dir"]));
    assert_eq!(std::fs::read_to_string(gd.join("rebase-merge/head-name")).unwrap().trim(), "refs/heads/main");
    assert_eq!(std::fs::read_to_string(gd.join("rebase-merge/orig-head")).unwrap().trim(), t);
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
    git(&r, &["rebase", "--abort"]);
    assert_eq!(git(&r, &["symbolic-ref", "--short", "HEAD"]), "main");
}

/// A bisect started on the target in the main checkout (HEAD detached at a
/// middle commit) leaves the target in use: not merged, the target and the bisect as they were.
#[test]
fn a_target_being_bisected_in_a_checkout_is_not_merged() {
    let w = merging_world("merge-target-bisecting");
    let r = w.repo();
    commit_file(&r, "a.txt", "a\n");
    commit_file(&r, "b.txt", "b\n");
    let t = rev(&r, "main");
    let root = git(&r, &["rev-list", "--max-parents=0", "main"]);
    let rd = r.display();
    w.script("default", &session_with(&[format!("!git -C '{rd}' bisect start main {root} >/dev/null 2>&1; ! git -C '{rd}' symbolic-ref -q HEAD")]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--target", "main", "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    assert_eq!(rev(&r, "main"), t);
    let gd = PathBuf::from(git(&r, &["rev-parse", "--absolute-git-dir"]));
    assert_eq!(std::fs::read_to_string(gd.join("BISECT_START")).unwrap().trim(), "main");
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

/// After a death with `merge.prepared`, a deleted target is not an ancestor
/// test that fails forever: the reconciliation restores and records not merged.
#[test]
fn a_deleted_target_after_a_death_is_reconciled_not_merged() {
    let w = merging_world("merge-die-target-gone");
    w.script("default", &ok_session());
    let id = died_at(&w, Point::Prepared);
    git(&w.repo(), &["checkout", "-q", "-b", "side"]);
    git(&w.repo(), &["branch", "-q", "-D", "main"]);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v["outcome"].as_str()), (Some("not-merged"), Some("pass")));
    branch_back_at(&w, &id, v["commit"].as_str().unwrap());
}

/// After a death with `merge.prepared`, a removed build worktree with the
/// build branch at V leaves nothing to restore: the reconciliation records not merged.
#[test]
fn a_removed_build_worktree_after_a_death_is_reconciled_not_merged() {
    let w = merging_world("merge-die-wt-gone");
    w.script("default", &ok_session());
    let base = rev(&w.repo(), "main");
    let id = died_at(&w, Point::Prepared);
    let wt = worktree(&w, &id);
    git(&w.repo(), &["worktree", "remove", "--force", wt.to_str().unwrap()]);
    let v = reconciled_by_resume(&w, &id, &[&id]);
    assert_eq!((v["merge"].as_str(), v["outcome"].as_str()), (Some("not-merged"), Some("pass")));
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), v["commit"].as_str().unwrap());
    assert_eq!(rev(&w.repo(), "main"), base);
}

/// A rebase cut short by the limit after a hook took the index lock leaves the
/// attempt open; the error names the lock to remove, and once it is gone `resume-build`
/// finishes the attempt.
#[test]
fn a_stale_index_lock_is_named_and_resume_finishes_after_its_removal() {
    let w = merging_world("merge-index-lock");
    w.hook("pre-rebase", "touch \"$(git rev-parse --git-path index.lock)\"\nsleep 30");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let (code, out) = start_in_process(&w, None, &lanefactory::merge::no_faults, LIMIT);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let id = lines[0];
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(v["merge"], "attempting");
    let wt = worktree(&w, id);
    let lock = PathBuf::from(git(&wt, &["rev-parse", "--path-format=absolute", "--git-path", "index.lock"]));
    assert!(lock.exists());
    let o = w.run(&["resume-build", id]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let hint = format!("remove {} if no git command is running there", lock.display());
    assert!(stderr(&o).contains(&hint), "{}", stderr(&o));
    std::fs::remove_file(&lock).unwrap();
    let v = reconciled_by_resume(&w, id, &[id]);
    assert_eq!(v["merge"], "not-merged");
    branch_back_at(&w, id, v["commit"].as_str().unwrap());
}
