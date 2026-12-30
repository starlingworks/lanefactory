//! `resume-build` with `--script`, `--from` and `--keep-changed`: a lane script is corrected in a
//! running build, on the fake runtimes. Every correction is checked for what it leaves alone:
//! the log only grows, step folders and versions of the lane stay as they were, and no commit is
//! lost. The crashes in the middle of a correction are in `correct_crash.rs`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Output;

use common::git;
use common::world::*;
use serde_json::{Value, json};

const GATE: &str = "[[tests]]\nrun = [\"test\", \"-f\", \"retry.txt\"]\n";

fn world(tag: &str) -> World {
    let w = World::new(tag, GATE);
    w.script("default", &ok_session());
    for label in ["review", "whole_review"] {
        w.sessions_of(label, &review_session(&[]));
    }
    w
}

fn main_of(body: &[&str]) -> String {
    format!("from lanefactory import accepted\ndef main(lane):\n    {}\n", body.join("\n    "))
}

const ONE: &str = "lane.change('one', prompt='First.')";
const TWO: &str = "lane.change('two', prompt='Second.')";
const REST: [&str; 3] = ["lane.check()", "lane.review()", "lane.finish()"];
const OOPS: &str = "raise ValueError('oops')";

/// A lane of `calls` with the usual end.
fn whole(calls: &[&str]) -> String {
    main_of(&[calls, &REST].concat())
}

/// Starts a build of `text` that is to end with `exit`; its id.
fn start(w: &World, text: &str, exit: i32) -> String {
    let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", text), "--json"]);
    assert_eq!(o.status.code(), Some(exit), "{}\n{}", stdout(&o), stderr(&o));
    w.only_build()
}

fn worktree(w: &World, id: &str) -> PathBuf {
    w.root().join("worktrees").join(id)
}

fn files_below(dir: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            files_below(&path, into);
        } else if path.file_name().unwrap() != "output.log" {
            into.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
}

/// What no correction may change: the lines of the log, the files of steps and versions, and
/// the commits that branch and refs reach.
struct Before {
    log: Vec<u8>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    saved: Vec<(String, String)>,
    commits: BTreeSet<String>,
}

fn commits(w: &World, id: &str) -> BTreeSet<String> {
    let mut args = vec!["rev-list".to_string(), format!("lanefactory/{id}")];
    args.extend(w.saved().into_iter().map(|(r, _)| r));
    git(&w.repo(), &args.iter().map(String::as_str).collect::<Vec<_>>()).lines().map(str::to_string).collect()
}

impl Before {
    fn of(w: &World, id: &str) -> Before {
        let build = w.build(id);
        let mut files = BTreeMap::new();
        for e in std::fs::read_dir(&build).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            if name == "steps" || name.starts_with("script") {
                files_below(&path, &mut files);
            }
        }
        Before { log: std::fs::read(build.join("events.jsonl")).unwrap(), files, saved: w.saved(), commits: commits(w, id) }
    }

    fn is_kept(&self, w: &World, id: &str) {
        let now = Before::of(w, id);
        assert!(now.log.starts_with(&self.log), "the log only grows");
        for (path, bytes) in &self.files {
            assert_eq!(now.files.get(path), Some(bytes), "{}", path.display());
        }
        assert!(self.saved.iter().all(|s| now.saved.contains(s)), "{:?} in {:?}", self.saved, now.saved);
        assert!(self.commits.is_subset(&now.commits), "a commit is lost");
    }

    fn is_all_there_is(&self, w: &World, id: &str) {
        let now = Before::of(w, id);
        assert!(now.log == self.log, "the log is as before");
        assert_eq!(now.files.keys().collect::<Vec<_>>(), self.files.keys().collect::<Vec<_>>());
        assert_eq!((&now.saved, &now.commits), (&self.saved, &self.commits));
        self.is_kept(w, id);
    }
}

/// `resume-build ID --json` with `args`, which is to end with `exit` and to keep what there was.
fn resume(w: &World, id: &str, args: &[&str], exit: i32) -> Output {
    let before = Before::of(w, id);
    let o = w.run(&[&["resume-build", id, "--json"], args].concat());
    assert_eq!(o.status.code(), Some(exit), "{args:?}: {}\n{}", stdout(&o), stderr(&o));
    before.is_kept(w, id);
    o
}

/// The same, refused: nothing at all has changed. What it says.
fn refused(w: &World, id: &str, args: &[&str]) -> String {
    let before = Before::of(w, id);
    let o = w.run(&[&["resume-build", id], args].concat());
    assert_eq!(o.status.code(), Some(2), "{args:?}: {}\n{}", stdout(&o), stderr(&o));
    before.is_all_there_is(w, id);
    stderr(&o)
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// The step folders of the label `label`, in order.
fn dirs(log: &[Value], label: &str) -> Vec<String> {
    let steps = of(log, "step.opened").into_iter().filter(|d| d["block"] == label);
    steps.map(|d| d["dir"].as_str().unwrap().trim_start_matches("steps/").to_string()).collect()
}

/// Reason, call and message of the newest stop of the script.
fn stop(w: &World, id: &str) -> (String, String, String) {
    let log = w.log(id);
    let d = of(&log, "script.stopped").pop().unwrap_or_else(|| panic!("no stop: {log:#?}")).clone();
    let text = |k: &str| d[k].as_str().unwrap_or("").to_string();
    (text("reason"), text("call"), text("message"))
}

/// The lines of `retry.txt` on the build's branch: the step folder of each change on it.
fn changes(w: &World, id: &str) -> Vec<String> {
    git(&w.repo(), &["show", &format!("lanefactory/{id}:retry.txt")]).lines().map(str::to_string).collect()
}

fn brief(w: &World, id: &str, dir: &str) -> String {
    std::fs::read_to_string(w.build(id).join("steps").join(dir).join("brief.md")).unwrap()
}

fn shown(w: &World, id: &str) -> (String, Value) {
    let text = stdout(&w.run(&["show-build", id]));
    (text, serde_json::from_str(&stdout(&w.run(&["show-build", id, "--json"]))).unwrap())
}

#[test]
fn a_script_error_is_fixed_and_no_session_is_repeated() {
    let w = world("correct-error");
    let id = start(&w, &main_of(&[ONE, TWO, "lane.check()", OOPS]), 1);
    let o = w.run(&["resume-build", &id]);
    assert!(stderr(&o).contains(&format!("a corrected lane goes on with lanefactory resume-build {id} --script FILE.py")), "{}", stderr(&o));
    let fixed = w.lane("fixed.py", &whole(&[ONE, TWO]));
    resume(&w, &id, &["--script", &fixed], 0);
    let log = w.log(&id);
    assert_eq!((dirs(&log, "one"), dirs(&log, "two")), (vec!["02-one-a1".into()], vec!["03-two-a1".into()]));
    assert_eq!((dirs(&log, "verify").len(), of(&log, "session.started").len()), (1, 3));
    let corrected = of(&log, "corrected");
    let hash = &corrected[0]["script"]["sha256"];
    assert_eq!(corrected, [&json!({"script": {"version": 2, "file": "fixed.py", "sha256": hash, "api": 1}})]);
    assert_eq!(of(&log, "script.started").last().unwrap()["sha256"], *hash);
    assert_eq!(std::fs::read_to_string(w.build(&id).join("script-2/lane/fixed.py")).unwrap(), whole(&[ONE, TWO]));
    assert!(w.saved().is_empty());
}

const EDITED: &str = "lane.change('one', prompt='First, but better.')";

/// A build whose lane was stopped after two changes and corrected with another prompt for the
/// first: stopped again, with the new version in force.
fn stopped_at_an_edit(tag: &str, rest: &[&str]) -> (World, String) {
    let w = world(tag);
    let id = start(&w, &main_of(&[ONE, TWO, OOPS]), 1);
    let steps = of(&w.log(&id), "step.opened").len();
    let edited = w.lane("edited.py", &main_of(&[&[EDITED, TWO], rest].concat()));
    let o = resume(&w, &id, &["--script", &edited], 1);
    let (reason, call, message) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("replay-mismatch", "one"));
    assert!(message.contains("prompt") && !message.contains("inputs"), "{message}");
    let resume = format!("lanefactory resume-build {id}");
    let error = stdout(&o) + &stderr(&o);
    for part in ["one", "prompt", &format!("{resume} --from one"), &format!("{resume} --keep-changed")] {
        assert!(error.contains(part), "{part} in {error}");
    }
    assert_eq!(of(&w.log(&id), "step.opened").len(), steps, "stopped before new work");
    assert_eq!(shown(&w, &id).1["script"]["version"], 2);
    // A plain resume says the same: the new version is in force.
    self::resume(&w, &id, &[], 1);
    assert_eq!(stop(&w, &id).1, "one");
    (w, id)
}

#[test]
fn an_edited_prompt_goes_on_from_its_call() {
    let (w, id) = stopped_at_an_edit("correct-edit-from", &REST);
    let was = git(&w.repo(), &["rev-parse", &format!("lanefactory/{id}")]);
    resume(&w, &id, &["--from", "one"], 0);
    let log = w.log(&id);
    let base = log[0]["data"]["repos"][0]["base"].as_str().unwrap().to_string();
    let back = &of(&log, "corrected")[1]["back"];
    assert_eq!((&back["call"], &back["step"], &back["head"]["main"], &back["was"]["main"]), (&json!("one"), &json!(2), &json!(base), &json!(was)));
    assert_eq!(w.saved(), [(back["refs"][0].as_str().unwrap().to_string(), was)]);
    assert_eq!(changes(&w, &id), ["04-one-a2", "05-two-a2"]);
    let again = of(&log, "step.opened").into_iter().find(|d| d["dir"] == "steps/04-one-a2").unwrap();
    assert_eq!((&again["use"], &again["try"], &again["attempt"]), (&json!(1), &json!(1), &json!(2)));
    assert!(brief(&w, &id, "04-one-a2").contains("First, but better."));
    let (_, v) = shown(&w, &id);
    assert_eq!(v["sessions"], 5, "with the dropped ones");
}

#[test]
fn an_edited_prompt_keeps_its_result_for_exactly_this_edit() {
    let (w, id) = stopped_at_an_edit("correct-edit-keep", &["lane.check()", OOPS]);
    // The driver ends as if killed once the check is opened, then after the plain resume.
    let args = lanefactory::cli::ResumeArgs { build: Some(id.clone()), keep_changed: true, json: true, ..Default::default() };
    let at_check =
        |p: lanefactory::driver::Point| matches!(p, lanefactory::driver::Point::Logged(_)) && w.log(&id).last().is_some_and(|e| e["data"]["block"] == "verify");
    assert_eq!(w.resume_with(args, Some(&at_check), |_| {}).0, 1);
    let log = w.log(&id);
    let version = of(&log, "corrected")[0]["script"]["sha256"].clone();
    let kept = of(&log, "call.kept");
    assert_eq!(kept.len(), 1, "only the changed call: {kept:?}");
    assert_eq!((&kept[0]["call"], &kept[0]["step"], &kept[0]["script"]), (&json!("one"), &json!(2), &version));
    let hash = lanefactory::replay::args_sha256(json!({"prompt": "First, but better."}).as_object().unwrap());
    assert_eq!(kept[0]["args_sha256"], hash);

    resume(&w, &id, &[], 1);
    assert_eq!(stop(&w, &id).0, "script-error", "past the changed call without the option");
    assert_eq!(of(&w.log(&id), "call.kept").len(), 1);

    // A second edit stops again, and so does the first one in another version of the script.
    let second = w.lane("second.py", &whole(&["lane.change('one', prompt='Yet another.')", TWO]));
    let same = w.lane("same.py", &whole(&[EDITED, TWO]));
    for file in [&second, &same] {
        resume(&w, &id, &["--script", file], 1);
        let (reason, call, _) = stop(&w, &id);
        assert_eq!((reason.as_str(), call.as_str()), ("replay-mismatch", "one"), "{file}");
    }
    resume(&w, &id, &["--keep-changed"], 0);
    let log = w.log(&id);
    assert_eq!((dirs(&log, "one").len(), dirs(&log, "two").len(), of(&log, "session.started").len()), (1, 1, 3));
    let call: Value = serde_json::from_slice(&std::fs::read(w.build(&id).join("steps/02-one-a1/call.json")).unwrap()).unwrap();
    assert!(call.to_string().contains("First.") && !call.to_string().contains("better"), "the first arguments stay: {call}");
}

/// Two lanes in one folder have the same hash: what one was let through with is not the other's.
#[test]
fn a_result_kept_for_one_lane_is_not_kept_for_another_in_its_folder() {
    let w = world("correct-two-lanes");
    let id = start(&w, &main_of(&[ONE, TWO, OOPS]), 1);
    let first = w.lane("a.py", &main_of(&[EDITED, TWO, OOPS]));
    let other = w.lane("b.py", &whole(&[EDITED, TWO]));
    resume(&w, &id, &["--script", &first, "--keep-changed"], 1);
    assert_eq!(stop(&w, &id).0, "script-error");
    assert_eq!(of(&w.log(&id), "call.kept")[0]["file"], "a.py");
    resume(&w, &id, &["--script", &other], 1);
    let log = w.log(&id);
    let versions = of(&log, "corrected");
    assert_eq!(versions[0]["script"]["sha256"], versions[1]["script"]["sha256"], "one folder");
    let (reason, call, _) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("replay-mismatch", "one"));
    assert!(!shown(&w, &id).0.contains("; kept"), "not for the version in force");
    resume(&w, &id, &["--keep-changed"], 0);
    let log = w.log(&id);
    let files: Vec<_> = of(&log, "call.kept").iter().map(|k| k["file"].clone()).collect();
    assert_eq!((files, of(&log, "session.started").len()), (vec![json!("a.py"), json!("b.py")], 3));
}

/// Calls that are gone, new or other than before: no option but `--from` goes on.
#[test]
fn a_removed_an_inserted_and_another_call_stop_and_are_never_waived() {
    let cases: [(&str, &[&str], &str); 4] = [
        ("removed", &[ONE], "verify"),
        ("inserted", &[ONE, "lane.change('extra')", TWO], "extra"),
        ("another operation", &[ONE, "lane.review('two')"], "review"),
        ("ended early", &[ONE, "return"], ""),
    ];
    in_parallel(&cases, |(name, calls, instead)| {
        let w = world("correct-other-call");
        w.sessions_of("two", &ok_session());
        let id = start(&w, &main_of(&[ONE, TWO, OOPS]), 1);
        let steps = of(&w.log(&id), "step.opened").len();
        let file = w.lane("other.py", &whole(calls));
        for args in [&["--script", &file][..], &["--keep-changed"]] {
            resume(&w, &id, args, 1);
            let log = w.log(&id);
            let message = of(&log, "script.stopped").pop().unwrap()["message"].as_str().unwrap().to_string();
            assert_eq!(stop(&w, &id).0, "replay-mismatch", "{name}: {message}");
            assert!(message.contains("two") && message.contains(instead), "{name}: {message}");
            assert_eq!((of(&log, "step.opened").len(), of(&log, "call.kept").len()), (steps, 0), "{name}");
        }
        let o = resume(&w, &id, &[], 1);
        let error = stdout(&o) + &stderr(&o);
        assert!(error.contains(&format!("resume-build {id} --from two")) && !error.contains("--keep-changed"), "{name}: {error}");
        if *name == "removed" || *name == "inserted" {
            resume(&w, &id, &["--from", "two"], 0);
            assert_eq!(dirs(&w.log(&id), "one").len(), 1);
        }
    });
}

/// The migration of the design with fewer parts: the third part fails, a better recipe goes on
/// from there and the first two keep their results.
#[test]
fn a_better_recipe_goes_on_at_the_part_that_failed() {
    let w = world("correct-migrate");
    let lane = |recipe: &str, parts: &str| {
        let parts = format!("for part in {parts}:");
        let change = format!("        lane.change(prompt='{recipe} ' + part)");
        let accept = "    accepted(lane, change_first=False)";
        main_of(&[&parts, "    with lane.scope(part):", &change, "with lane.scope('whole'):", accept, "lane.finish()"])
    };
    let mut gives_up = initialize();
    gives_up.push(COMMIT.into());
    gives_up.push(call(2, "result", json!({"status": "fail", "summary": "the recipe is wrong"})));
    w.script("04-part-3_implement-a1", &gives_up);
    let id = start(&w, &lane("Recipe 1:", "['part-1', 'part-2', 'part-3', 'part-4']"), 1);
    assert_eq!(of(&w.log(&id), "outcome.set")[0]["outcome"], "fail");
    let lost = git(&worktree(&w, &id), &["rev-parse", "HEAD"]);

    let fixed = w.lane("fixed.py", &lane("Recipe 2:", "['part-1', 'part-2', 'part-3']"));
    resume(&w, &id, &["--script", &fixed, "--keep-changed", "--from", "part-3/implement"], 0);
    let log = w.log(&id);
    let runs = |n: u32| dirs(&log, &format!("part-{n}/implement"));
    assert_eq!((runs(1).len(), runs(2).len(), runs(3).len(), runs(4).len()), (1, 1, 2, 0));
    let kept: Vec<_> = of(&log, "call.kept").iter().map(|k| k["call"].clone()).collect();
    assert_eq!(kept, ["part-1/implement", "part-2/implement"]);
    assert_eq!(changes(&w, &id).len(), 3);
    assert!(!changes(&w, &id).contains(&"04-part-3_implement-a1".to_string()));
    assert!(brief(&w, &id, &runs(3)[1]).contains("Recipe 2: part-3"));
    assert!(commits(&w, &id).contains(&lost), "what the failed part had committed");
}

/// After `fail`, with later commits, staged, changed and new files in the worktree: all of it is
/// under the refs the event names.
#[test]
fn a_failed_build_goes_back_and_keeps_what_was_left() {
    let w = world("correct-fail");
    let id = start(&w, &main_of(&[ONE, TWO, "lane.fail('not good')"]), 1);
    let wt = worktree(&w, &id);
    let logged = git(&wt, &["rev-parse", "HEAD"]);
    common::commit_file(&wt, "later.txt", "later\n");
    let later = git(&wt, &["rev-parse", "HEAD"]);
    std::fs::write(wt.join("staged.txt"), "staged\n").unwrap();
    git(&wt, &["add", "staged.txt"]);
    std::fs::write(wt.join("staged.txt"), "changed since\n").unwrap();
    std::fs::write(wt.join("new.txt"), "new\n").unwrap();

    let said = refused(&w, &id, &[]);
    assert!(said.contains("--script FILE.py") && said.contains("--from CALL"), "{said}");
    assert!(refused(&w, &id, &["--keep-changed"]).contains("only with --script FILE.py or --from CALL"));
    let fixed = w.lane("fixed.py", &whole(&[ONE, "lane.change('two', prompt='Otherwise.')"]));
    resume(&w, &id, &["--from", "two", "--script", &fixed], 0);

    let log = w.log(&id);
    let refs: Vec<String> = of(&log, "corrected")[0]["back"]["refs"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().into()).collect();
    assert_eq!(refs, w.saved().into_iter().map(|(r, _)| r).collect::<Vec<_>>());
    let commit = |r: &str| git(&w.repo(), &["rev-parse", r]);
    assert_eq!((commit(&refs[0]), commit(&refs[1])), (logged, later));
    let holds = |file: &str, text: &str| {
        refs.iter().any(|r| lanefactory::util::git_command(&w.repo()).args(["show", &format!("{r}:{file}")]).output().unwrap().stdout == text.as_bytes())
    };
    for (file, text) in [("staged.txt", "staged\n"), ("staged.txt", "changed since\n"), ("new.txt", "new\n"), ("later.txt", "later\n")] {
        assert!(holds(file, text), "{file}: {text} in {refs:?}");
    }
    assert_eq!(changes(&w, &id), ["02-one-a1", "05-two-a2"]);
    let files = git(&w.repo(), &["ls-tree", "-r", "--name-only", &format!("lanefactory/{id}")]);
    assert!(!files.contains("later.txt") && !files.contains("staged.txt"), "{files}");

    // `--script` alone takes only the ending back.
    let w = world("correct-fail-script");
    let id = start(&w, &main_of(&[ONE, "lane.fail('not good')"]), 1);
    resume(&w, &id, &["--script", &w.lane("fixed.py", &whole(&[ONE]))], 0);
    let log = w.log(&id);
    let back = &of(&log, "corrected")[0]["back"];
    assert_eq!((&back["call"], &back["step"], &back["refs"]), (&Value::Null, &Value::Null, &json!([])));
    assert_eq!((dirs(&log, "one").len(), w.saved().len()), (1, 0));
}

/// The engine's own check of the final commit is made again after a correction, also one that
/// takes nothing but the ending back.
#[test]
fn a_correction_has_the_final_check_made_again() {
    let w = world("correct-final-check");
    let ready = w.path("ready");
    w.commit_tests(&format!("[[tests]]\nrun = [\"test\", \"-f\", {ready:?}]\n"));
    let lane = |more: &str| main_of(&[ONE, more, "lane.review()", "lane.finish()"]);
    let id = start(&w, &lane("pass"), 1);
    let checks = || closed(&w.log(&id)).into_iter().filter(|c| c.starts_with("final-check")).collect::<Vec<_>>();
    assert_eq!(checks(), ["final-check#1 rejected"]);
    // Still not ready: checked again, and the build fails again.
    resume(&w, &id, &["--script", &w.lane("second.py", &lane("assert lane.goal"))], 1);
    assert_eq!(checks(), ["final-check#1 rejected", "final-check#2 rejected"]);
    std::fs::write(&ready, "").unwrap();
    resume(&w, &id, &["--script", &w.lane("third.py", &lane("assert lane.base"))], 0);
    assert_eq!(checks(), ["final-check#1 rejected", "final-check#2 rejected", "final-check#3 ok"]);
    assert_eq!((dirs(&w.log(&id), "one").len(), dirs(&w.log(&id), "review").len()), (1, 1));
}

/// A file that shows only once the branch is back is kept after the event of the correction: an
/// event of its own names the ref, and the reports show it with the others.
#[test]
fn a_ref_written_after_the_correction_is_shown() {
    let w = world("correct-late-ref");
    let id = start(&w, &main_of(&[ONE, TWO, "lane.fail('not good')"]), 1);
    let wt = worktree(&w, &id);
    common::commit_file(&wt, ".gitignore", "hidden.txt\n");
    std::fs::write(wt.join("hidden.txt"), "hidden\n").unwrap();
    resume(&w, &id, &["--from", "two", "--script", &w.lane("fixed.py", &whole(&[ONE, TWO]))], 0);
    let log = w.log(&id);
    let names = |v: &Value| v.as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect::<Vec<_>>();
    let first = names(&of(&log, "corrected")[0]["back"]["refs"]);
    let late = names(&of(&log, "refs.saved")[0]["refs"]);
    assert_eq!((of(&log, "refs.saved").len(), late.len()), (1, 1));
    assert_eq!(git(&w.repo(), &["show", &format!("{}:hidden.txt", late[0])]), "hidden");
    let all = [first, late].concat();
    assert_eq!(all, w.saved().into_iter().map(|(r, _)| r).collect::<Vec<_>>());
    let (text, v) = shown(&w, &id);
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert_eq!(names(&v["corrections"][0]["refs"]), all);
    for said in [text, handoff] {
        assert!(said.contains(&format!("work kept as {}", all.join(", "))), "{said}");
    }
}

#[test]
fn a_call_that_never_gave_a_result_starts_anew_with_its_six_tries() {
    let w = world("correct-no-result");
    // Whatever its step and attempt, a session of `two` does as `lines` say.
    let sessions_of_two = |lines: &[String]| {
        for (n, a) in (3..24).flat_map(|n| (1..15).map(move |a| (n, a))) {
            w.script(&format!("{n:02}-two-a{a}"), lines);
        }
    };
    sessions_of_two(&initialize());
    let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", &whole(&[ONE, TWO])), "--max-sessions", "40", "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let id = w.only_build();
    let to_the_limit = || {
        resume(&w, &id, &[], 1);
        resume(&w, &id, &[], 4);
        let set = of(&w.log(&id), "outcome.set").pop().unwrap().clone();
        assert_eq!((&set["outcome"], &set["limit_kind"]), (&json!("limit"), &json!("no-result")));
    };
    to_the_limit();
    assert_eq!(dirs(&w.log(&id), "two").len(), 6);
    let fixed = w.lane("fixed.py", &whole(&[ONE, TWO]));
    for args in [&[][..], &["--script", &fixed], &["--keep-changed"]] {
        let said = refused(&w, &id, args);
        assert!(said.contains(&format!("run lanefactory resume-build {id} --from two")), "{args:?}: {said}");
    }
    resume(&w, &id, &["--from", "two"], 1);
    to_the_limit();
    assert_eq!(dirs(&w.log(&id), "two").len(), 12, "six more");
    sessions_of_two(&ok_session());
    resume(&w, &id, &["--from", "two"], 0);
    let log = w.log(&id);
    assert_eq!(dirs(&log, "two").len(), 13);
    assert_eq!(shown(&w, &id).1["sessions"], of(&log, "session.started").len());
}

/// Dropped sessions are spent: the limit of the build counts them.
#[test]
fn the_session_limit_counts_what_was_dropped() {
    let w = world("correct-sessions");
    let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", &whole(&[ONE, TWO])), "--max-sessions", "2", "--json"]);
    assert_eq!(o.status.code(), Some(4), "{}", stderr(&o));
    let id = w.only_build();
    assert!(refused(&w, &id, &["--from", "two"]).contains("add --max-sessions N with N above 2"));
    resume(&w, &id, &["--from", "two", "--max-sessions", "3"], 4);
    assert_eq!(changes(&w, &id), ["02-one-a1", "06-two-a2"]);
    resume(&w, &id, &["--max-sessions", "4"], 0);
    let (text, v) = shown(&w, &id);
    assert!(v["sessions"] == 4 && text.contains("sessions 4 of 4"), "{text}");
}

#[test]
fn what_cannot_be_corrected_is_refused_and_stays_as_it_was() {
    let w = world("correct-pass");
    let id = start(&w, &whole(&[ONE]), 0);
    let fixed = w.lane("fixed.py", &whole(&[ONE]));
    let all: [&[&str]; 3] = [&["--from", "one"], &["--script", &fixed], &["--keep-changed"]];
    for args in all {
        assert!(refused(&w, &id, args).contains("ended pass"), "{args:?}");
    }

    let w = world("correct-done");
    let id = start(&w, &main_of(&["lane.check()", "lane.done('nothing')"]), 5);
    assert!(refused(&w, &id, &["--from", "verify"]).contains("ended done"));

    let w = world("correct-cancelled");
    let id = start(&w, &main_of(&[ONE, OOPS]), 1);
    assert!(w.run(&["cancel-build", &id]).status.code().is_some());
    assert!(refused(&w, &id, &["--from", "one"]).contains("ended cancelled"));

    // A call the build does not have, and a script no build can start with.
    let w = world("correct-wrong");
    let id = start(&w, &main_of(&[ONE, OOPS]), 1);
    for call in ["two", "one#2", "setup", ""] {
        assert!(refused(&w, &id, &["--from", call]).contains("its calls are one"), "{call}");
    }
    assert!(refused(&w, &id, &["--script", "missing.py"]).contains("no lane file missing.py"));
    for (name, text) in [("syntax.py", "def main(lane:\n"), ("names.py", &main_of(&["lane.chnage('one')"])), ("empty.py", "x = 1\n")] {
        let said = refused(&w, &id, &["--script", &w.lane(name, text), "--from", "one"]);
        assert!(said.contains(name), "{said}");
    }
    resume(&w, &id, &["--script", &w.lane("fixed.py", &whole(&[ONE]))], 0);
}

#[test]
fn two_rewinds_to_one_call_keep_every_run_of_it() {
    let w = world("correct-twice");
    let id = start(&w, &main_of(&[ONE, TWO, "lane.fail('not good')"]), 1);
    resume(&w, &id, &["--from", "two"], 1);
    resume(&w, &id, &["--from", "two", "--script", &w.lane("fixed.py", &whole(&[ONE, TWO]))], 0);
    let log = w.log(&id);
    let runs = dirs(&log, "two");
    assert_eq!(runs, ["03-two-a1", "05-two-a2", "07-two-a3"]);
    assert!(runs.iter().all(|d| w.build(&id).join("steps").join(d).join("result.json").exists()));
    assert_eq!(changes(&w, &id), ["02-one-a1", "07-two-a3"]);
    assert_eq!(w.saved().len(), 2, "the head left behind each time");
    let (_, v) = shown(&w, &id);
    let dropped: Vec<bool> = v["steps"].as_array().unwrap().iter().filter(|s| s["block"] == "two").map(|s| s["dropped"] == true).collect();
    assert_eq!(dropped, [true, true, false]);
}

/// A session that always makes the same commit.
fn same_commit() -> Vec<String> {
    let mut s = ok_session();
    let date = "2026-01-01T00:00:00Z";
    s[3] = format!(
        "!echo same > retry.txt && git add retry.txt && GIT_AUTHOR_DATE={date} GIT_COMMITTER_DATE={date} \
         git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m same"
    );
    s
}

/// The same commit is reached again after a rewind: the dropped check and reviews of it are not
/// asked, whatever they said.
#[test]
fn dropped_checks_and_reviews_of_a_commit_reached_again_do_not_count() {
    let again = |tag: &str, findings: &[(&str, &str)], calls: &[&str], exit: i32| {
        let w = world(tag);
        w.sessions_of("one", &same_commit());
        w.sessions_of("look", &review_session(findings));
        let id = start(&w, &main_of(&[ONE, "lane.check()", "lane.review('look')", OOPS]), 1);
        let commit = git(&w.repo(), &["rev-parse", &format!("lanefactory/{id}")]);
        resume(&w, &id, &["--from", "one", "--script", &w.lane("fixed.py", &main_of(calls))], exit);
        assert_eq!(git(&w.repo(), &["rev-parse", &format!("lanefactory/{id}")]), commit, "reached again");
        (w, id)
    };
    // It accepted: a pass needs a new review.
    let (w, id) = again("correct-accepted", &[], &[ONE, "lane.check()", "lane.finish()"], 1);
    let (reason, call, message) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("refused", "finish"));
    assert!(message.contains("call lane.review() first"), "{message}");
    let log = w.log(&id);
    assert_eq!(of(&log, "verify.recorded").len(), 2, "the check ran again");
    assert!(of(&log, "step.result").iter().all(|r| r["evidence"].is_null()));

    // It rejected: another review that accepts is enough.
    let (w, id) = again("correct-rejected", &[("blocking", "a bad name")], &[ONE, "lane.check()", "lane.review()", "lane.finish()"], 0);
    let log = w.log(&id);
    let set = of(&log, "outcome.set").pop().unwrap();
    assert_eq!((&set["outcome"], &set["review"]), (&json!("pass"), &json!("ok")));

    // Kept ones count as before: the build goes back behind them.
    let w = world("correct-kept-review");
    let id = start(&w, &main_of(&[ONE, "lane.check()", "lane.review()", TWO, "lane.fail('no')"]), 1);
    let without = w.lane("fixed.py", &main_of(&[ONE, "lane.check()", "lane.review()", "lane.finish()"]));
    resume(&w, &id, &["--from", "two", "--script", &without], 0);
    assert_eq!((dirs(&w.log(&id), "review").len(), changes(&w, &id)), (1, vec!["02-one-a1".to_string()]));
}

/// Findings, gate output, answers and results of dropped calls are in no later brief.
#[test]
fn briefs_have_nothing_of_a_dropped_call() {
    let w = world("correct-briefs");
    let mut asks = initialize();
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "unsure", "question": "Which port?"})));
    w.script("02-one-a1", &asks);
    w.sessions_of("look", &review_session(&[("blocking", "a bad name")]));
    let look = "seen = lane.review('look')";
    let id = start(&w, &main_of(&[ONE, look, "lane.change('mend', repair=seen)", "lane.review('look')", OOPS]), 3);
    let shown_question = w.run(&["resume-build", &id, "--script", &w.lane("same.py", &whole(&[ONE]))]);
    assert_eq!(shown_question.status.code(), Some(2), "a question needs its answer");
    resume(&w, &id, &["--answer", "Port 8080."], 1);
    let looks = dirs(&w.log(&id), "look");
    assert!(brief(&w, &id, &looks[1]).contains("Earlier findings") && brief(&w, &id, &looks[1]).contains("a bad name"));
    assert!(brief(&w, &id, &looks[0]).contains("Port 8080."));

    resume(&w, &id, &["--from", "look"], 1);
    let after = &dirs(&w.log(&id), "look")[2];
    let text = brief(&w, &id, after);
    assert!(!text.contains("Earlier findings") && !text.contains("a bad name"), "{text}");
    assert!(text.contains("Port 8080."), "the answer to a kept call stays: {text}");

    // No repair of a call that is gone.
    let gone = "lane.change('mend', repair=type(seen)('look', 'review', {}))";
    let naming = w.lane("naming.py", &main_of(&["seen = lane.change('one', prompt='First.')", gone]));
    resume(&w, &id, &["--from", "look", "--script", &naming], 1);
    let (reason, call, message) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("script-error", "mend"), "{message}");
    assert!(message.contains("look"), "{message}");

    resume(&w, &id, &["--from", "one", "--script", &w.lane("fixed.py", &whole(&[ONE]))], 0);
    let log = w.log(&id);
    let last = dirs(&log, "one").pop().unwrap();
    for dir in [&last, &dirs(&log, "review")[0]] {
        let text = brief(&w, &id, dir);
        assert!(!text.contains("8080") && !text.contains("a bad name"), "{text}");
    }
}

/// An answer given with a corrected script goes with the question once its call is dropped.
#[test]
fn an_answer_given_with_a_script_is_dropped_with_its_question() {
    let w = world("correct-answer-script");
    let mut asks = initialize();
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "unsure", "question": "Which port?"})));
    w.script("03-two-a1", &asks);
    let id = start(&w, &whole(&[ONE, TWO]), 3);
    let fixed = w.lane("fixed.py", &main_of(&[ONE, TWO, "lane.fail('not good')"]));
    resume(&w, &id, &["--script", &fixed, "--answer", "Port 8080."], 1);
    let answered = dirs(&w.log(&id), "two").pop().unwrap();
    assert!(brief(&w, &id, &answered).contains("Port 8080."));

    resume(&w, &id, &["--from", "two"], 1);
    let again = dirs(&w.log(&id), "two").pop().unwrap();
    let text = brief(&w, &id, &again);
    assert!(again != answered && !text.contains("8080") && !text.contains("no question recorded"), "{text}");
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert!(handoff.contains("- Question (dropped): Which port?\n  Answer: Port 8080.\n"), "{handoff}");
    assert_eq!(handoff.matches("Port 8080.").count(), 1, "{handoff}");
}

/// Every handoff can be found by the hash its record step logged, also that of a build made
/// before each step kept its own.
#[test]
fn no_handoff_is_lost_when_a_build_goes_on() {
    let w = world("correct-handoffs");
    let id = start(&w, &main_of(&[ONE, "lane.fail('not good')"]), 1);
    let copies = |log: &[Value]| -> Vec<(PathBuf, String)> {
        let results = of(log, "step.result").into_iter().filter(|d| d["block"] == "record");
        let hashes = results.map(|d| d["artifacts"][0]["sha256"].as_str().unwrap().to_string());
        let folders = dirs(log, "record").into_iter().map(|d| w.build(&id).join("steps").join(d).join("handoff.md"));
        folders.zip(hashes).collect()
    };
    let first = copies(&w.log(&id));
    assert_eq!(first.len(), 1);
    std::fs::remove_file(&first[0].0).unwrap();
    resume(&w, &id, &["--from", "one"], 1);
    resume(&w, &id, &["--script", &w.lane("fixed.py", &whole(&[ONE]))], 0);
    let all = copies(&w.log(&id));
    assert_eq!(all.len(), 3);
    for (path, sha256) in &all {
        assert_eq!(&lanefactory::sha256::hex(&std::fs::read(path).unwrap()), sha256, "{}", path.display());
    }
    assert_ne!(all[0].1, all[1].1);
    let newest = std::fs::read(w.build(&id).join("handoff.md")).unwrap();
    assert_eq!(lanefactory::sha256::hex(&newest), all[2].1);
}

/// A stop before the script was asked, here without a Python, does not use the option up.
#[test]
fn a_stop_for_the_environment_leaves_the_option_in_force() {
    let w = world("correct-no-python");
    let id = start(&w, &main_of(&[ONE, TWO, OOPS]), 1);
    let edited = w.lane("edited.py", &whole(&[EDITED, TWO]));
    let without = |args: &[&str]| w.cmd(&w.repo(), args).env("PATH", w.path_without_python()).output().unwrap();
    let before = Before::of(&w, &id);
    let o = without(&["resume-build", &id, "--script", &edited, "--keep-changed"]);
    assert_eq!(o.status.code(), Some(2), "a check that cannot be made refuses: {}", stderr(&o));
    before.is_all_there_is(&w, &id);

    let args = lanefactory::cli::ResumeArgs { build: Some(id.clone()), script: Some(edited), keep_changed: true, json: true, ..Default::default() };
    assert_eq!(w.resume_with(args, Some(&|p| p == lanefactory::driver::Point::Corrected), |_| {}).0, 1);
    let o = without(&["resume-build", &id]);
    assert_eq!((o.status.code(), stop(&w, &id).0.as_str()), (Some(1), "environment"), "{}", stderr(&o));
    resume(&w, &id, &[], 0);
    assert_eq!(of(&w.log(&id), "call.kept").len(), 1);
}

/// `--from` drops the question of a blocked build with its call.
#[test]
fn a_question_is_dropped_with_its_call() {
    let w = world("correct-blocked");
    let mut asks = initialize();
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "unsure", "question": "Which port?"})));
    w.script("03-two-a1", &asks);
    let id = start(&w, &whole(&[ONE, TWO]), 3);
    assert!(refused(&w, &id, &["--keep-changed"]).contains("--answer"));
    resume(&w, &id, &["--from", "two"], 0);
    let last = dirs(&w.log(&id), "two").pop().unwrap();
    assert!(!brief(&w, &id, &last).contains("Which port?"));
}

#[test]
fn the_reports_tell_two_corrections() {
    let w = world("correct-reports");
    let id = start(&w, &main_of(&[ONE, TWO, "lane.fail('not good')"]), 1);
    let second = w.lane("second.py", &main_of(&[EDITED, TWO, "lane.fail('still not good')"]));
    resume(&w, &id, &["--script", &second, "--keep-changed", "--from", "two"], 1);
    let third = w.lane("third.py", &whole(&[EDITED, "lane.change('two', prompt='Otherwise.')"]));
    resume(&w, &id, &["--script", &third, "--keep-changed", "--from", "two"], 0);

    let log = w.log(&id);
    let backs: Vec<&Value> = of(&log, "corrected").iter().map(|c| &c["back"]).collect();
    let (text, v) = shown(&w, &id);
    let handoff = std::fs::read_to_string(w.build(&id).join("handoff.md")).unwrap();
    assert_eq!(text.lines().nth(1), Some("lane third.py version 3 (script API 1), sessions 5 of 12"), "{text}");
    assert!(handoff.contains("\n## Corrections\n") && handoff.contains("- In force: third.py version 3\n"), "{handoff}");
    for (i, (file, back)) in ["second.py", "third.py"].iter().zip(&backs).enumerate() {
        let (head, was) = (back["head"]["main"].as_str().unwrap(), back["was"]["main"].as_str().unwrap());
        let line = format!(
            "version {} ({file}); from two, head {head}, was {was}; work kept as {}; changed calls keep their results: one\n",
            i + 2,
            back["refs"][0].as_str().unwrap()
        );
        assert!(text.contains(&format!("correction: {line}")), "{line} in {text}");
        assert!(handoff.contains(&format!("- {line}")), "{line} in {handoff}");
        let c = &v["corrections"][i];
        assert_eq!(
            (&c["version"], &c["from"], &c["head"], &c["refs"], &c["kept"]),
            (&json!(i + 2), &json!("two"), &json!(head), &back["refs"], &json!(["one"]))
        );
    }
    let marks: Vec<(String, bool, bool)> = v["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["block"] == "one" || s["block"] == "two")
        .map(|s| (s["block"].as_str().unwrap().into(), s["dropped"] == true, s["kept"] == true))
        .collect();
    assert_eq!(marks, [("one".into(), false, true), ("two".into(), true, false), ("two".into(), true, false), ("two".into(), false, false)]);
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("call: ")).collect();
    let ends = |call: &str, mark: &str| lines.iter().filter(|l| l.starts_with(&format!("call: {call} ")) && l.ends_with(mark)).count();
    assert_eq!(
        (ends("one", "; kept"), ends("two", "; dropped"), ends("two", "; dropped") + 1),
        (1, 2, lines.iter().filter(|l| l.starts_with("call: two ")).count()),
        "{text}"
    );
    assert_eq!(v["script"]["version"], 3);
}
