//! The tests of a rebased commit before the target moves (`merge_tests = true`): real git, the fake runtime and shell
//! scripts as the profile's tests. What a build without a moved target does, and the failures of
//! the merge that have nothing to do with tests, are in `e2e_merge.rs`, as is the merge without the
//! option.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use common::world::*;
use common::{commit_file, git};
use lanefactory::merge::{Fault, GIT_LIMIT, Point, no_faults};
use serde_json::{Value, json};

/// A world whose builds merge and whose one full test notes the block and commit it runs for in
/// the file `ran`, then runs `script`; the build's session moves the target by `other.txt`.
fn world(tag: &str, script: &str) -> World {
    world_with(tag, script, "")
}

/// The same with `more` in the entry of the test.
fn world_with(tag: &str, script: &str, more: &str) -> World {
    let w = World::merging(tag, "[[tests]]\nrun = [\"true\"]\n");
    noting(&w, "full.sh", script);
    tests_of(&w, &format!("[[tests]]\nrun = [\"sh\", \"{}\"]\n{more}", w.path("full.sh").display()));
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    w
}

/// Writes the test script `name`, which notes that it ran.
fn noting(w: &World, name: &str, script: &str) {
    let text = format!("echo \"$LANEFACTORY_BLOCK $LANEFACTORY_COMMIT\" >> '{}'\n{script}\n", w.path("ran").display());
    std::fs::write(w.path(name), text).unwrap();
}

/// Commits a profile that merges and tests what it rebased, with these `[[tests]]`.
fn tests_of(w: &World, tests: &str) {
    let text = format!("schema = 1\nlane = \"skeleton\"\nmerge_tests = true\nenv_file = \"{}\"\n{tests}", w.path("env.sh").display());
    commit_file(&w.repo(), ".lanefactory/profile.toml", &text);
}

/// The commits the merge's tests ran on.
fn ran_for_merge(w: &World) -> Vec<String> {
    let text = std::fs::read_to_string(w.path("ran")).unwrap();
    text.lines().filter_map(|l| l.strip_prefix("merge ")).map(str::to_string).collect()
}

fn of(events: &[Value], kind: &str) -> Vec<Value> {
    events.iter().filter(|e| e["kind"] == kind).map(|e| e["data"].clone()).collect()
}

/// The final line's object from the output of a driver in this process.
fn line_of(out: &str) -> (String, Value) {
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    (lines[0].to_string(), serde_json::from_str(lines[1]).unwrap())
}

/// The last section of the handoff.
fn merge_section(w: &World, id: &str) -> String {
    let text = std::fs::read_to_string(w.build(id).join("handoff.md")).unwrap();
    assert_eq!(text.matches("\n## Merge\n").count(), 1, "{text}");
    text[text.find("\n## Merge\n").unwrap() + 1..].to_string()
}

/// The target and its checkout are at `t`, without a change, and the branch is back at the
/// verified commit.
fn untouched(w: &World, id: &str, t: &str) {
    assert_eq!(rev(&w.repo(), "main"), t);
    assert_eq!(rev(&w.repo(), "HEAD"), t);
    assert_eq!(git(&w.repo(), &["status", "--porcelain"]), "");
    assert!(!w.repo().join("retry.txt").exists());
    let v = of(&w.log(id), "merge.started")[0]["v"].as_str().unwrap().to_string();
    branch_back_at(w, id, &v);
    assert_eq!(git(&worktree(w, id), &["status", "--porcelain"]), "", "nor is an untracked file left");
}

/// The target holds a merge of a commit whose tests passed on the tip it was merged onto.
fn merged_as_tested(w: &World, id: &str) {
    let log = w.log(id);
    let (tested, prepared, ended) = (of(&log, "merge.tested"), of(&log, "merge.prepared"), of(&log, "merge.ended"));
    let m = rev(&w.repo(), "main");
    assert_eq!((&ended[0]["merged"], &ended[0]["commit"], &prepared[0]["m"]), (&json!(true), &json!(m), &json!(m)));
    let [_, r] = parents(&w.repo(), &m).try_into().unwrap();
    let newest = tested.last().unwrap();
    assert_eq!((&newest["commit"], &newest["verdict"], &prepared[0]["r"]), (&json!(r), &json!("ok"), &json!(r)));
    assert_eq!(rev(&w.repo(), &format!("{m}^{{tree}}")), rev(&w.repo(), &format!("{r}^{{tree}}")));
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), r, "the branch stays at the tested commit");
}

#[test]
fn a_combination_that_passes_is_merged_with_its_evidence() {
    let w = world("mt-pass", "test -f retry.txt");
    // A selected entry has its say in the build, not in the merge.
    let report = r#"{"gate_schema": 1, "verdict": "pass", "tests": 1, "summary": "s", "findings": []}"#;
    std::fs::write(
        w.path("selected.sh"),
        format!("echo \"selected $LANEFACTORY_BLOCK\" >> '{}'\nprintf '%s' '{report}' > \"$LANEFACTORY_GATE_OUT\"\n", w.path("ran").display()),
    )
    .unwrap();
    tests_of(
        &w,
        &format!(
            "[[tests]]\nrun = [\"sh\", \"{}\"]\nevidence = \"selected\"\n[[tests]]\nrun = [\"sh\", \"{}\"]\n",
            w.path("selected.sh").display(),
            w.path("full.sh").display()
        ),
    );
    let (id, v) = finished(&w.run(&["start-build", "Add retry\n\n## Merge\n\nas a heading of the goal", "--json"]), 0);
    let log = w.log(&id);
    assert_eq!(kinds(&merge_events(&log)), ["merge.started", "merge.tested", "merge.prepared", "merge.ended"]);
    merged_as_tested(&w, &id);
    let tested = &of(&log, "merge.tested")[0];
    let r = tested["commit"].as_str().unwrap();
    assert_eq!(ran_for_merge(&w), [r]);
    let ran = std::fs::read_to_string(w.path("ran")).unwrap();
    assert_eq!(ran.lines().filter(|l| l.starts_with("selected")).collect::<Vec<_>>(), ["selected verify"]);
    let gates = tested["gates"].as_array().unwrap();
    assert_eq!((gates.len(), &gates[0]["index"], &gates[0]["result"], &gates[0]["out"]), (1, &json!(1), &json!("pass"), &json!("merge/r1/gates/1-tests.out")));
    assert_eq!(tested["files"][0]["path"], "merge/r1/gates/1-tests.out");
    assert!(w.build(&id).join("merge/r1/gates/1-tests.out").is_file());
    assert!(tested.get("same_tree").is_none());
    // What the build says of the verified commit stays.
    let verified = of(&log, "merge.started")[0]["v"].clone();
    assert_ne!(verified, json!(r));
    assert_eq!((&v["merge"], &v["verify"], &v["outcome"], &v["commit"]), (&json!("merged-rebased"), &json!("full"), &json!("pass"), &verified));
    assert_eq!(v["merge_tests"], json!({"commit": r, "verdict": "ok", "reason": null, "out": null, "moved": 0}));
    assert_eq!(of(&log, "verify.recorded").len(), 1);
    let shown: Value = serde_json::from_str(stdout(&w.run(&["show-build", &id, "--json"])).trim()).unwrap();
    assert_eq!(shown["merge_tests"], v["merge_tests"]);
    let human = stdout(&w.run(&["show-build", &id]));
    assert!(human.contains(&format!("\nmerge-tests: ok @ {}\n", &r[..12])), "{human}");
    // The handoff's last section; the goal's own heading of that name is not taken for it, and
    // the record step's copy stays as its event names it.
    let text = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert_eq!(text.matches("\n## Merge\n").count(), 2, "{text}");
    let out = w.build(&id).join("merge/r1/gates/1-tests.out");
    let m = rev(&w.repo(), "main");
    let section = format!("\n## Merge\n\n- Status: merged-rebased\n- Target: main at {m}\n- Tests on the rebased commit {r}: ok, output {}\n", out.display());
    assert!(text.ends_with(&section), "{text}");
    let record = of(&log, "step.result").pop().unwrap();
    let own = w.build(&id).join(of(&log, "step.opened").pop().unwrap()["dir"].as_str().unwrap()).join("handoff.md");
    let own = std::fs::read(own).unwrap();
    assert_eq!(record["artifacts"][0]["sha256"], lanefactory::sha256::hex(&own).as_str());
    assert_eq!(text.as_bytes()[..own.len()], own);
}

/// Everything that is no pass: nothing of it reaches the target.
#[test]
fn a_combination_that_does_not_pass_is_not_merged() {
    // Each script passes without `other.txt`, so on the verified commit, and the target passes too.
    let rows: [(&str, &str, &str, (&str, &str)); 8] = [
        ("fail", "if test -f other.txt && test -f retry.txt; then echo both; exit 1; fi", "", ("fail", "exit")),
        ("timeout", "test ! -f other.txt || sleep 60", "timeout_s = 1\n", ("error", "timeout")),
        ("signal", "test ! -f other.txt || kill -9 $$", "", ("error", "signal")),
        ("untracked", "test ! -f other.txt || echo x > junk.txt", "", ("fail", "worktree-changed")),
        (
            "folders",
            "test ! -f other.txt || { mkdir -p new/deep && echo x > new/deep/f && git init -q nested && echo x > nested/f; }",
            "",
            ("fail", "worktree-changed"),
        ),
        ("tracked", "test ! -f other.txt || echo x >> README", "", ("error", "worktree-changed")),
        ("detaches", "test ! -f other.txt || git checkout -q --detach HEAD~1", "", ("error", "worktree-changed")),
        ("commits", "test ! -f other.txt || git -c user.name=t -c user.email=t@localhost commit -q --allow-empty -m x", "", ("error", "worktree-changed")),
    ];
    in_parallel(&rows, |(name, script, more, (result, reason))| {
        let w = world_with(&format!("mt-{name}"), script, more);
        let o = w.run(&["start-build", "Add retry", "--json"]);
        let (id, v) = finished(&o, 0);
        let log = w.log(&id);
        assert_eq!(kinds(&merge_events(&log)), ["merge.started", "merge.tested", "merge.ended"], "{name}");
        let tested = &of(&log, "merge.tested")[0];
        let gate = &tested["gates"][0];
        assert_eq!(
            (&tested["verdict"], &tested["reason"], &gate["result"], &gate["reason"]),
            (&json!("failed"), &json!(null), &json!(result), &json!(reason)),
            "{name}"
        );
        untouched(&w, &id, &rev(&w.repo(), "main"));
        assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves", "{name}");
        // The reason and where the output is.
        let r = tested["commit"].as_str().unwrap();
        let out = w.build(&id).join(gate["digest"].as_str().unwrap()).display().to_string();
        let line = format!("lanefactory: not merged into main: the tests did not pass on the rebased commit {}: tests entry 0 ({reason}); see {out}", &r[..12]);
        assert!(stderr(&o).contains(&line), "{name}: {}", stderr(&o));
        assert!(PathBuf::from(&out).is_file(), "{name}");
        assert_eq!((&v["outcome"], &v["merge"], &v["merge_commit"]), (&json!("pass"), &json!("not-merged"), &json!(null)), "{name}");
        assert_eq!(v["merge_tests"], json!({"commit": r, "verdict": "failed", "reason": reason, "out": out, "moved": 0}), "{name}");
        // The combination is known to fail: no command to merge it.
        assert_eq!(v["next"], json!([]), "{name}");
        assert_eq!(
            merge_section(&w, &id),
            format!("## Merge\n\n- Status: not-merged\n- Target: main\n- Tests on the rebased commit {r}: failed ({reason}), output {out}\n"),
            "{name}"
        );
        // What `show-build` has of it, long after stderr is gone.
        let shown: Value = serde_json::from_str(stdout(&w.run(&["show-build", &id, "--json"])).trim()).unwrap();
        assert_eq!(shown["merge_tests"], v["merge_tests"], "{name}");
        assert_eq!(shown["next"], json!([]), "{name}");
        let human = stdout(&w.run(&["show-build", &id]));
        assert!(!human.contains("next:"), "{name}: {human}");
        assert!(human.contains(&format!("\nmerge-tests: failed @ {} ({reason}) see {out}\n", &r[..12])), "{name}: {human}");
    });
}

/// A test that passes and leaves HEAD off the build branch at the very commit it tested: the
/// commit and the status are as before, the worktree is not.
#[test]
fn a_test_that_leaves_the_branch_at_the_tested_commit_is_not_merged() {
    let rows = [("detach", "git checkout -q --detach HEAD", "is not on a branch"), ("switch", "git checkout -q -b elsewhere", "is on refs/heads/elsewhere")];
    in_parallel(&rows, |(name, command, why)| {
        let w = world(&format!("mt-off-{name}"), &format!("test ! -f other.txt || {command}"));
        let o = w.run(&["start-build", "Add retry", "--json"]);
        let (id, v) = finished(&o, 0);
        let log = w.log(&id);
        assert_eq!(kinds(&merge_events(&log)), ["merge.started", "merge.tested", "merge.ended"], "{name}");
        let tested = &of(&log, "merge.tested")[0];
        assert_eq!((&tested["verdict"], &tested["gates"][0]["result"]), (&json!("failed"), &json!("pass")), "{name}");
        let reason = tested["reason"].as_str().unwrap();
        assert!(reason.starts_with("worktree-changed: HEAD of ") && reason.contains(why), "{name}: {reason}");
        // No entry failed: the output is the one of the last.
        let out = w.build(&id).join("merge/r1/gates/0-tests.out").display().to_string();
        assert!(PathBuf::from(&out).is_file(), "{name}");
        assert!(stderr(&o).contains(&format!("{reason}; see {out}\n")), "{name}: {}", stderr(&o));
        assert_eq!((&v["merge"], &v["merge_tests"]["reason"], &v["merge_tests"]["out"]), (&json!("not-merged"), &json!(reason), &json!(out)), "{name}");
        let human = stdout(&w.run(&["show-build", &id]));
        assert!(human.contains(&format!(" ({reason}) see {out}\n")), "{name}: {human}");
        untouched(&w, &id, &rev(&w.repo(), "main"));
    });
}

/// The restoration removes what the tests left, not a file that was there before them. The
/// target ignores that file, so that the tests start on the rebased commit all the same.
#[test]
fn a_file_that_was_there_before_the_tests_stays() {
    let w = world("mt-keeps", "test ! -f other.txt || { echo x > junk.txt; exit 1; }");
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs"), move_target(&w, ".gitignore", "keep.txt")]));
    let faults = |p: Point| {
        if p == Point::Started {
            std::fs::write(worktree(&w, &w.only_build()).join("keep.txt"), "mine\n").unwrap();
        }
        None
    };
    let (id, v) = finished_in_process(&w, &faults);
    assert_eq!((&v["merge"], &v["merge_tests"]["reason"]), (&json!("not-merged"), &json!("worktree-changed")));
    let wt = worktree(&w, &id);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "?? keep.txt");
    assert_eq!(std::fs::read_to_string(wt.join("keep.txt")).unwrap(), "mine\n");
}

/// A repository the tests make around files that were there before, one of them ignored: what the
/// tests added goes, those files stay.
#[test]
fn files_inside_a_repository_the_tests_made_stay() {
    let make = "git init -q dir && git -C dir -c user.name=t -c user.email=t@localhost commit -q --allow-empty -m x && echo x > dir/junk.txt && mkdir dir/new && echo x > dir/new/f && git init -q dir/inner && echo x > dir/inner/f";
    let w = world("mt-nested", &format!("test ! -f other.txt || {{ {make}; exit 1; }}"));
    commit_file(&w.repo(), ".gitignore", "*.cache\n");
    let r = w.repo();
    let ignore = format!("!printf 'dir/keep.txt\\n' >> '{0}/.gitignore' && git -C '{0}' commit -q -a -m 'target moves'", r.display());
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs"), ignore]));
    let faults = |p: Point| {
        if p == Point::Started {
            let dir = worktree(&w, &w.only_build()).join("dir");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("keep.txt"), "mine\n").unwrap();
            std::fs::write(dir.join("big.cache"), "mine too\n").unwrap();
        }
        None
    };
    let (id, v) = finished_in_process(&w, &faults);
    assert_eq!((&v["merge"], &v["merge_tests"]["reason"]), (&json!("not-merged"), &json!("worktree-changed")));
    let dir = worktree(&w, &id).join("dir");
    assert_eq!(std::fs::read_to_string(dir.join("keep.txt")).unwrap(), "mine\n");
    assert_eq!(std::fs::read_to_string(dir.join("big.cache")).unwrap(), "mine too\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing of the tests is left");
}

/// `status.showUntrackedFiles=no` hides a new file from the user's own `git status`, not from the
/// runner of the tests: it is the result of the entry, as without the setting.
#[test]
fn an_untracked_file_the_configuration_hides_is_a_changed_worktree() {
    let w = world("mt-hidden", "test ! -f other.txt || echo x > junk.txt");
    git(&w.repo(), &["config", "status.showUntrackedFiles", "no"]);
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!((&v["merge"], &v["merge_tests"]["reason"]), (&json!("not-merged"), &json!("worktree-changed")));
    let tested = &of(&w.log(&id), "merge.tested")[0];
    let gate = &tested["gates"][0];
    assert_eq!(
        (&tested["verdict"], &tested["reason"], &gate["result"], &gate["reason"]),
        (&json!("failed"), &json!(null), &json!("fail"), &json!("worktree-changed"))
    );
    let out = w.build(&id).join(gate["digest"].as_str().unwrap()).display().to_string();
    assert_eq!(v["merge_tests"]["out"], json!(out));
    assert!(std::fs::read_to_string(&out).unwrap().contains("\nUNTRACKED: 1\n- junk.txt\n"), "the output names the file");
    assert!(stderr(&o).contains(&format!("tests entry 0 (worktree-changed); see {out}")), "{}", stderr(&o));
    untouched(&w, &id, &rev(&w.repo(), "main"));
    assert!(!worktree(&w, &id).join("junk.txt").exists());
}

/// The same between two entries: the second would undo what the first did and so test something
/// other than the commit, with nothing left to see at the end. The runner sees a file that the
/// configuration hides; that HEAD left the branch, only the merge does.
#[test]
fn an_entry_does_not_run_on_what_an_earlier_one_left() {
    let rows = [
        ("file", "echo x > config.txt", "rm -f config.txt", ("fail", "worktree-changed"), None),
        ("branch", "git checkout -q --detach HEAD", "git checkout -q -", ("pass", ""), Some("worktree-changed: HEAD of ")),
    ];
    in_parallel(&rows, |(name, first, undo, (result, gate_reason), merge_reason)| {
        let w = world(&format!("mt-between-{name}"), &format!("test ! -f other.txt || {first}"));
        let second = format!("echo \"second $LANEFACTORY_BLOCK\" >> '{}'\ntest ! -f other.txt || {undo}\n", w.path("ran").display());
        std::fs::write(w.path("second.sh"), second).unwrap();
        let entry = |name: &str| format!("[[tests]]\nrun = [\"sh\", \"{}\"]\n", w.path(name).display());
        tests_of(&w, &(entry("full.sh") + &entry("second.sh")));
        git(&w.repo(), &["config", "status.showUntrackedFiles", "no"]);
        let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
        assert_eq!((&v["outcome"], &v["merge"]), (&json!("pass"), &json!("not-merged")), "{name}");
        let ran = std::fs::read_to_string(w.path("ran")).unwrap();
        assert_eq!(ran.lines().filter(|l| l.starts_with("second")).collect::<Vec<_>>(), ["second verify"], "{name}: not on the rebased commit");
        let tested = &of(&w.log(&id), "merge.tested")[0];
        assert_eq!((&tested["verdict"], tested["gates"].as_array().unwrap().len()), (&json!("failed"), 1), "{name}");
        let gate = &tested["gates"][0];
        assert_eq!((&gate["result"], gate["reason"].as_str().unwrap_or_default()), (&json!(result), *gate_reason), "{name}");
        match merge_reason {
            Some(start) => assert!(tested["reason"].as_str().unwrap().starts_with(start), "{name}: {tested}"),
            None => assert_eq!(tested["reason"], json!(null), "{name}"),
        }
        let out = gate["digest"].as_str().unwrap_or("merge/r1/gates/0-tests.out");
        assert_eq!(v["merge_tests"]["out"], json!(w.build(&id).join(out).display().to_string()), "{name}");
        untouched(&w, &id, &rev(&w.repo(), "main"));
        assert!(!worktree(&w, &id).join("config.txt").exists(), "{name}");
    });
}

/// Files that new `.gitignore` files hide, one below the other, are seen only once those are gone.
#[test]
fn files_a_new_gitignore_hides_are_removed_too() {
    let make = "mkdir -p new/build/deep && echo build/ > new/.gitignore && echo deep/ > new/build/.gitignore && echo x > new/build/deep/f";
    let w = world("mt-ignoring", &format!("test ! -f other.txt || {{ {make}; }}"));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((&v["merge"], &v["merge_tests"]["reason"]), (&json!("not-merged"), &json!("worktree-changed")));
    untouched(&w, &id, &rev(&w.repo(), "main"));
    assert!(!worktree(&w, &id).join("new").exists());
}

/// A file that cannot be removed ends the clean-up, and the merge stays open until it can be.
#[test]
fn a_file_that_cannot_be_removed_leaves_the_merge_open() {
    let w = world("mt-stuck", "test ! -f other.txt || { mkdir stuck && echo x > stuck/f && chmod 555 stuck; }");
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    let stuck = worktree(&w, &id).join("stuck");
    std::fs::set_permissions(&stuck, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(v["merge"], "attempting");
    assert!(stderr(&o).contains(&format!("could not be undone (cannot remove {}", stuck.join("f").display())), "{}", stderr(&o));
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(v["merge"], "not-merged");
    untouched(&w, &id, &rev(&w.repo(), "main"));
}

/// Git operations the tests leave in the build worktree, with a file in the way of ending them.
#[test]
fn a_git_operation_the_tests_leave_is_ended() {
    let rows = [
        ("bisect", "git bisect start HEAD HEAD~2 && test ! -f retry.txt && echo in the way > retry.txt"),
        (
            "am",
            "printf 'From: t <t@localhost>\\nSubject: x\\n\\n---\\ndiff --git a/none b/none\\n--- a/none\\n+++ b/none\\n@@ -1 +1 @@\\n-a\\n+b\\n' | git -c user.name=t -c user.email=t@localhost am; test -d \"$(git rev-parse --git-path rebase-apply)\" && exit 1",
        ),
    ];
    in_parallel(&rows, |(name, command)| {
        let w = world(&format!("mt-op-{name}"), &format!("test ! -f other.txt || {{ {command}; }}"));
        let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
        assert_eq!((&v["merge"], &v["merge_tests"]["verdict"]), (&json!("not-merged"), &json!("failed")), "{name}");
        untouched(&w, &id, &rev(&w.repo(), "main"));
    });
}

/// The test command is a file of the repository that the target took away.
#[test]
fn a_test_command_that_is_gone_from_the_combination_is_not_merged() {
    let w = World::merging("mt-spawn", "[[tests]]\nrun = [\"true\"]\n");
    std::fs::write(w.repo().join("check.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    git(&w.repo(), &["add", "check.sh"]);
    git(&w.repo(), &["update-index", "--chmod=+x", "check.sh"]);
    git(&w.repo(), &["commit", "-q", "-m", "check"]);
    git(&w.repo(), &["checkout", "-q", "--", "check.sh"]);
    git(&w.repo(), &["reset", "-q", "--hard"]);
    tests_of(&w, "[[tests]]\nrun = [\"./check.sh\"]\n");
    let r = w.repo();
    w.script("default", &session_with(&[format!("!git -C '{0}' rm -q check.sh && git -C '{0}' commit -q -m 'target moves'", r.display())]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!((&v["merge"], &v["merge_tests"]["verdict"]), (&json!("not-merged"), &json!("failed")));
    assert_eq!(of(&w.log(&id), "merge.tested")[0]["gates"][0]["reason"], "spawn");
    untouched(&w, &id, &rev(&w.repo(), "main"));
}

/// Commits to the target at each [`Point::Tests`] up to `times`, as somebody would while the
/// tests run.
fn moving<'a>(w: &'a World, times: usize, seen: &'a std::cell::Cell<usize>) -> impl Fn(Point) -> Option<Fault> + 'a {
    move |p| {
        if p == Point::Tests && seen.get() < times {
            seen.set(seen.get() + 1);
            commit_file(&w.repo(), &format!("moved-{}.txt", seen.get()), "again\n");
        }
        None
    }
}

#[test]
fn a_target_that_moves_once_during_the_tests_gets_the_commit_tested_on_its_new_tip() {
    let w = world("mt-moves-once", "test -f retry.txt");
    let seen = std::cell::Cell::new(0);
    let (id, v) = finished_in_process(&w, &moving(&w, 1, &seen));
    let log = w.log(&id);
    assert_eq!(kinds(&merge_events(&log)), ["merge.started", "merge.tested", "merge.moved", "merge.tested", "merge.prepared", "merge.ended"]);
    merged_as_tested(&w, &id);
    let [t, r] = parents(&w.repo(), "main").try_into().unwrap();
    assert_eq!(of(&log, "merge.moved")[0]["t"], t.as_str());
    assert!(w.repo().join("moved-1.txt").is_file() && w.repo().join("other.txt").is_file() && w.repo().join("retry.txt").is_file());
    let commits: Vec<Value> = of(&log, "merge.tested").iter().map(|d| d["commit"].clone()).collect();
    assert_eq!(json!(ran_for_merge(&w)), json!(commits));
    assert_eq!(of(&log, "merge.tested")[1]["gates"][0]["out"], "merge/r2/gates/0-tests.out");
    assert_eq!((&v["merge"], &v["merge_tests"]), (&json!("merged-rebased"), &json!({"commit": r, "verdict": "ok", "reason": null, "out": null, "moved": 1})));
    let human = stdout(&w.run(&["show-build", &id]));
    assert!(human.contains(&format!("\nmerge-tests: ok @ {} target moved 1 time\n", &r[..12])), "{human}");
    assert!(merge_section(&w, &id).ends_with("\n- Target moved during the tests: 1 time\n"));
}

#[test]
fn a_target_that_always_moves_during_the_tests_is_not_merged() {
    let w = world("mt-moves-always", "test -f retry.txt");
    let seen = std::cell::Cell::new(0);
    let (id, v) = finished_in_process(&w, &moving(&w, usize::MAX, &seen));
    let log = w.log(&id);
    assert_eq!((of(&log, "merge.tested").len(), of(&log, "merge.moved").len(), seen.get()), (3, 3, 3));
    assert!(of(&log, "merge.prepared").is_empty());
    assert_eq!((&v["merge"], &v["merge_tests"]["moved"], &v["outcome"]), (&json!("not-merged"), &json!(3), &json!("pass")));
    untouched(&w, &id, &rev(&w.repo(), "main"));
    assert_eq!(rev(&w.repo(), "main"), of(&log, "merge.moved")[2]["t"].as_str().unwrap());
    assert!(merge_section(&w, &id).ends_with("\n- Target moved during the tests: 3 times\n"));
}

/// The same with the binary, whose stderr says why: the test itself moves the target.
#[test]
fn the_reason_of_a_target_that_always_moves_is_on_stderr() {
    let w = world("mt-moves-stderr", "");
    let move_it = format!("test -f other.txt || exit 0\ncd '{}' && echo more >> churn.txt && git add churn.txt && git commit -q -m again", w.repo().display());
    noting(&w, "full.sh", &move_it);
    let o = w.run(&["start-build", "Add retry", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["merge"], "not-merged");
    assert!(stderr(&o).contains("not merged into main: the target moved during the tests 3 times"), "{}", stderr(&o));
    untouched(&w, &id, &rev(&w.repo(), "main"));
}

#[test]
fn a_rebase_that_gives_the_tree_that_passed_runs_no_test() {
    let w = world("mt-same-tree", "test -f retry.txt");
    let r = w.repo();
    w.script("default", &session_with(&[format!("!git -C '{}' commit -q --allow-empty -m 'target moves'", r.display())]));
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    let log = w.log(&id);
    let verified = of(&log, "merge.started")[0]["v"].clone();
    let tested = &of(&log, "merge.tested")[0];
    assert_eq!((&tested["same_tree"], &tested["gates"], &tested["files"]), (&verified, &json!([]), &json!([])));
    assert!(ran_for_merge(&w).is_empty());
    assert!(!w.build(&id).join("merge").exists());
    assert_eq!((&v["merge"], &v["merge_tests"]["verdict"]), (&json!("merged-rebased"), &json!("ok")));
    merged_as_tested(&w, &id);
    assert!(merge_section(&w, &id).contains(&format!(": ok, same tree as {}\n", verified.as_str().unwrap())));
}

#[test]
fn a_target_that_did_not_move_costs_no_test_run() {
    let w = world("mt-unmoved", "test -f retry.txt");
    w.script("default", &ok_session());
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--json"]), 0);
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.prepared", "merge.ended"]);
    assert_eq!(v["merge"], "merged");
    assert!(v.get("merge_tests").is_none());
    assert_eq!(std::fs::read_to_string(w.path("ran")).unwrap().lines().count(), 1, "the check of the build");
    assert!(!w.build(&id).join("merge").exists());
    assert_eq!(merge_section(&w, &id), format!("## Merge\n\n- Status: merged\n- Target: main at {}\n", rev(&w.repo(), "main")));
}

/// The driver ends as if it was killed at each point; `resume-build` ends the build as one that
/// was not killed can end, without a test.
#[test]
fn a_driver_that_dies_anywhere_in_the_merge_leaves_a_state_resume_ends() {
    let points = [
        (Point::Started, false),
        (Point::Rebased, false),
        (Point::Tests, false),
        (Point::Tested, false),
        (Point::Moved, false),
        (Point::Prepared, false),
        (Point::Published, true),
    ];
    in_parallel(&points, |&(at, merged)| {
        let w = world(&format!("mt-die-{at:?}"), "test -f retry.txt");
        // The target moves once, so that every point is reached, `Moved` too.
        let seen = std::cell::Cell::new(0);
        let once = moving(&w, usize::from(at == Point::Moved), &seen);
        let faults = |p: Point| if p == at { Some(Fault::Die) } else { once(p) };
        let (code, out) = start_in_process(&w, None, &faults, GIT_LIMIT);
        assert_eq!(code, 1, "{at:?}: {out}");
        let id = out.lines().next().unwrap().to_string();
        assert!(!merge_events(&w.log(&id)).iter().any(|e| e["kind"] == "merge.ended"), "{at:?}");
        let (target, ran) = (rev(&w.repo(), "main"), ran_for_merge(&w));
        let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
        assert_eq!(v["outcome"], "pass", "{at:?}");
        assert_eq!(rev(&w.repo(), "main"), target, "{at:?}: the reconciliation moves no target");
        assert_eq!(ran_for_merge(&w), ran, "{at:?}: nor runs a test");
        let status = if merged { "merged-rebased" } else { "not-merged" };
        assert_eq!(v["merge"], status, "{at:?}");
        assert!(merge_section(&w, &id).contains(&format!("- Status: {status}\n")), "{at:?}");
        if merged {
            merged_as_tested(&w, &id);
        } else {
            untouched(&w, &id, &target);
        }
    });
}

/// A world whose test does `first`, says its pid and sleeps on the combination, and a driver that
/// is there.
fn sleeping(tag: &str, first: &str) -> (World, std::process::Child, String, i64) {
    let w = world(tag, "");
    let marker = w.path("test.pid");
    noting(&w, "full.sh", &format!("test -f other.txt || exit 0\n{first}\necho $$ > '{}'\nexec sleep 60", marker.display()));
    let driver = w.spawn_start(&["Add retry", "--json"]);
    let id = w.wait_for_build();
    let test = wait_until("the test", || std::fs::read_to_string(&marker).ok()?.trim().parse().ok());
    (w, driver, id, test)
}

/// `cancel-build` or `resume-build` after a driver was killed while the test ran.
#[cfg(target_os = "linux")]
#[test]
fn a_kill_during_the_tests_ends_them_and_leaves_the_target() {
    let off = "git checkout -q --detach HEAD~1 && echo x > junk.txt && echo x >> README";
    let switched = "git checkout -q -b elsewhere && git bisect start";
    let rows = [("resume-build", ""), ("cancel-build", ""), ("resume-build", off), ("cancel-build", off), ("resume-build", switched)];
    let rows: Vec<_> = rows.iter().enumerate().collect();
    in_parallel(&rows, |&(n, &(command, first))| {
        let (w, mut driver, id, test) = sleeping(&format!("mt-kill-{n}"), first);
        signal(driver.id(), libc::SIGKILL);
        driver.wait().unwrap();
        let ended = becomes_gone(test);
        if !ended {
            // SAFETY: kill(2) on the test command this test started.
            unsafe { libc::kill(test as libc::pid_t, libc::SIGKILL) };
        }
        assert!(ended, "the test ends with its driver");
        let o = w.run(&[command, &id, "--json"]);
        assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
        let v: Value = serde_json::from_str(stdout(&o).lines().last().unwrap()).unwrap();
        let outcome = if command == "cancel-build" { "cancelled" } else { "pass" };
        assert_eq!((v["merge"].as_str(), v["outcome"].as_str()), (Some("not-merged"), Some(outcome)));
        assert!(of(&w.log(&id), "merge.tested").is_empty());
        untouched(&w, &id, &rev(&w.repo(), "main"));
        assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", "main"]), "target moves");
    });
}

#[test]
fn a_stop_signal_during_the_tests_stops_them_and_leaves_the_target() {
    let (w, driver, id, test) = sleeping("mt-term", "git checkout -q --detach HEAD~1 && echo x > junk.txt");
    signal(driver.id(), libc::SIGTERM);
    let o = driver.wait_with_output().unwrap();
    let (_, v) = finished(&o, 0);
    assert!(gone(test));
    assert!(stderr(&o).contains("not merged into main: the tests on the rebased commit"), "{}", stderr(&o));
    assert_eq!((&v["merge"], &v["outcome"]), (&json!("not-merged"), &json!("pass")));
    assert_eq!(kinds(&merge_events(&w.log(&id))), ["merge.started", "merge.ended"]);
    untouched(&w, &id, &rev(&w.repo(), "main"));
}

/// A publication that lost the race after the tests is not tried again.
#[test]
fn a_target_that_moves_after_the_tests_is_not_published_onto() {
    let w = world("mt-late-move", "test -f retry.txt");
    let stop = AtomicBool::new(false);
    let faults = |p: Point| {
        if p == Point::Prepared {
            commit_file(&w.repo(), "late.txt", "late\n");
        }
        no_faults(p)
    };
    let (code, out) = start_stoppable(&w, None, &faults, GIT_LIMIT, &stop);
    assert_eq!((code, stop.load(Ordering::SeqCst)), (0, false), "{out}");
    let (id, v) = line_of(&out);
    assert_eq!((&v["merge"], &v["merge_tests"]["verdict"]), (&json!("not-merged"), &json!("ok")));
    untouched(&w, &id, &rev(&w.repo(), "main"));
    assert!(w.repo().join("late.txt").is_file());
}

/// A resumed build of which only the merge is left has opened no step, and its tests still get the
/// variables of the environment file.
#[test]
fn the_tests_of_a_resumed_build_have_its_environment_file() {
    let w = world("mt-resumed-env", "test -n \"$FAKE_MCP_DIR\"");
    let recorded = |p| matches!(p, lanefactory::driver::Point::Logged(_)) && w.log(&w.only_build()).last().is_some_and(|e| e["data"]["detail"] == "record");
    let (code, out) = w.start_here("", Some(&recorded), |_| {});
    assert_eq!(code, 1, "{out}");
    let id = w.only_build();
    assert!(of(&w.log(&id), "outcome.set").is_empty());
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(v["merge"], "merged-rebased");
    merged_as_tested(&w, &id);
}
