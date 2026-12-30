//! The commands of a lane script (`lane.run`) in real builds: every argument, every field of the
//! result, and each way a command can go wrong. A lane asserts what it sees, so a build that passes
//! has seen it; most builds run once through and once with their driver killed at every step, where
//! each run of the script replays what the runs before it did. The commands are `sh` scripts.

mod common;

use std::path::PathBuf;

use common::world::*;
use common::{commit_file, git};
use lanefactory::cli::ResumeArgs;
use lanefactory::command::Point as At;
use lanefactory::driver::Point;
use serde_json::Value;

const PASSES: &str = "[[tests]]\nrun = [\"true\"]\n";
const REJECTS: &str = "[[tests]]\nrun = [\"false\"]\n";

fn world(tag: &str, tests: &str) -> World {
    let w = World::new(tag, tests);
    commit_file(&w.repo(), ".gitignore", "*.log\n");
    w.script("default", &ok_session());
    w
}

/// A lane with these lines; `sh(script)` is the argument list of a shell script.
fn main_of(body: &[&str]) -> String {
    format!("def sh(script):\n    return ['sh', '-c', script]\ndef main(lane):\n    {}\n", body.join("\n    "))
}

fn worktree(w: &World, id: &str) -> PathBuf {
    w.root().join("worktrees").join(id)
}

fn branch(id: &str) -> String {
    format!("lanefactory/{id}")
}

/// The commits of the build, the newest first, by their subject.
fn commits(w: &World, id: &str) -> Vec<String> {
    git(&w.repo(), &["log", "--format=%s", &format!("main..{}", branch(id))]).lines().map(str::to_string).collect()
}

/// The newest `script.stopped`: reason, call and message.
fn stop(w: &World, id: &str) -> (String, String, String) {
    let log = w.log(id);
    let d = &log.iter().rev().find(|e| e["kind"] == "script.stopped").unwrap_or_else(|| panic!("no stop: {log:#?}"))["data"];
    let text = |k: &str| d[k].as_str().unwrap_or("").to_string();
    (text("reason"), text("call"), text("message"))
}

fn of<'a>(log: &'a [Value], kind: &str) -> Vec<&'a Value> {
    log.iter().filter(|e| e["kind"] == kind).map(|e| &e["data"]).collect()
}

/// Branch and worktree of the build stand at `commit` with nothing beside it.
fn is_at(w: &World, id: &str, commit: &str) {
    let wt = worktree(w, id);
    assert_eq!(git(&wt, &["symbolic-ref", "HEAD"]), format!("refs/heads/{}", branch(id)));
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), commit);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
}

const LIVE_AND_KILLED: [bool; 2] = [false, true];

#[test]
fn a_command_gives_every_field_and_the_engine_commits_what_it_changed() {
    let lane = main_of(&[
        "base = str(lane.base)",
        "one = lane.run('make', sh('echo hi; echo oops >&2; mkdir -p d; echo 1 > d/made.txt; echo x >> README; echo i > skip.log'), commit='Make a file\\n\\nWith a body.')",
        "assert (one.call, one.verdict, one.summary) == ('make', 'ok', 'the command exited with code 0'), one.summary",
        "assert (one.ok, one.exit, one.timed_out, one.output, one.errors) == (True, 0, False, 'hi\\n', 'oops\\n')",
        "assert one.files == ['README', 'd/made.txt'] and one.commit == str(lane.head) != base, one.files",
        "assert open(one.path).read() == 'hi\\n' and one.path.startswith('/')",
        "same = lane.run('make', sh('cat d/made.txt skip.log'), commit='Nothing')",
        "assert (same.call, same.ok, same.output, same.files, same.commit) == ('make#2', True, '1\\ni\\n', [], one.commit)",
        "gone = lane.run('remove', ['rm', 'd/made.txt'], commit='Remove it', timeout_s=60)",
        "assert gone.files == ['d/made.txt'] and gone.commit == str(lane.head) != one.commit",
        "with lane.scope('app'):",
        "    seen = lane.run('look', sh('test ! -e d/made.txt; pwd; env | grep ^LANEFACTORY_ | sort'))",
        "assert seen.ok and seen.files == [] and seen.commit == gone.commit",
        "names = dict(l.split('=', 1) for l in seen.output.splitlines()[1:])",
        "assert names['LANEFACTORY_CALL'] == 'app/look' and len(names['LANEFACTORY_RUN_ID']) == 32, names",
        "assert seen.output.splitlines()[0].endswith('/worktrees/' + names['LANEFACTORY_BUILD']), seen.output",
        "assert lane.check().ok",
        "lane.finish(review=False)",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("run-fields", PASSES);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        assert_eq!(commits(&w, &id), ["Remove it", "Make a file"]);
        assert_eq!(git(&w.repo(), &["log", "-1", "--format=%an %B", &format!("{}~1", branch(&id))]), "lanefactory Make a file\n\nWith a body.");
        assert_eq!(std::fs::read_to_string(worktree(&w, &id).join("skip.log")).unwrap(), "i\n", "an ignored file stays");
        assert!(w.saved().is_empty(), "{:?}", w.saved());
        let log = w.log(&id);
        assert!(of(&log, "session.started").is_empty(), "a command is no session");
        let run = of(&log, "step.result").into_iter().find(|d| d["block"] == "make").unwrap().clone();
        assert_eq!((run["type"].as_str(), run["detail"].as_str(), run["exit"].as_i64()), (Some("op"), Some("run"), Some(0)));
        let receipt: Value = serde_json::from_slice(&std::fs::read(w.build(&id).join(run["receipt"].as_str().unwrap())).unwrap()).unwrap();
        assert_eq!((&receipt["run_id"], receipt["commit"].as_str()), (&run["run_id"], Some(commit_of(&run))));
    });
}

/// A non-zero exit, a time limit and a signal are values. What such a command changed is in no
/// commit and not in the way of the next call.
#[test]
fn a_command_that_does_not_succeed_is_a_value_and_leaves_nothing() {
    let dirt = "echo x >> README; echo new > new.txt; echo i > skip.log";
    let lane = main_of(&[
        &format!("dirt = {dirt:?}"),
        "bad = lane.run('bad', sh(dirt + '; echo out; echo err >&2; exit 3'), commit='Never')",
        "assert (bad.ok, bad.verdict, bad.exit, bad.timed_out) == (False, 'rejected', 3, False)",
        "assert (bad.output, bad.errors, bad.files, bad.commit) == ('out\\n', 'err\\n', [], str(lane.base))",
        "assert bad.summary == 'the command exited with code 3' and lane.head == lane.base",
        "plain = lane.run('plain', sh('test ! -e new.txt && test -e skip.log && ' + dirt + '; exit 4'))",
        "assert (plain.ok, plain.exit, plain.files) == (False, 4, [])",
        "slow = lane.run('slow', sh(dirt + '; echo begun; exec sleep 60'), commit='Never', timeout_s=1)",
        "assert (slow.ok, slow.timed_out, slow.exit, slow.output) == (False, True, None, 'begun\\n')",
        "assert slow.summary == 'the command was stopped at its time limit'",
        "late = lane.run('late', sh('trap \"exit 0\" TERM; sleep 60 & wait'), commit='Never', timeout_s=1)",
        "assert (late.ok, late.timed_out, late.exit) == (False, True, 0)",
        "shot = lane.run('shot', sh(dirt + '; kill -9 $$'), commit='Never')",
        "assert (shot.ok, shot.timed_out, shot.exit, shot.summary) == (False, False, None, 'the command was ended by signal 9')",
        "lane.done('nothing changed')",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("run-bad", PASSES);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        is_at(&w, &id, &git(&w.repo(), &["rev-parse", "main"]));
        assert!(worktree(&w, &id).join("skip.log").is_file());
        let saved = w.saved();
        assert_eq!(saved.len(), 4, "{saved:?}");
        for (r, _) in &saved {
            assert_eq!(git(&w.repo(), &["show", &format!("{r}:new.txt")]), "new", "{r}");
            assert_eq!(git(&w.repo(), &["show", &format!("{r}:README")]), "base\nx", "{r}");
        }
        assert_eq!(processes_gone_from(&worktree(&w, &id)), Vec::<i64>::new());
    });
}

/// The script gets the start of a long stdout and the end of a long stderr, both cut between two
/// characters; the files have all of it.
#[test]
fn a_long_output_is_cut_for_the_script_and_whole_in_its_file() {
    let lane = main_of(&[
        "r = lane.run('long', sh(\"yes 'aé' | head -n 100000; yes 'bé' | head -n 5000 >&2; printf '\\\\377' >&2\"))",
        "assert len(r.output.encode()) == 256 * 1024 and r.output == ('aé\\n' * 100000)[:len(r.output)], len(r.output.encode())",
        "assert 8 * 1024 - 8 < len(r.errors.encode()) <= 8 * 1024 and r.errors.endswith('bé\\nbé\\n\\ufffd')",
        "assert open(r.path, encoding='utf-8').read() == 'aé\\n' * 100000",
        "lane.done('seen')",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("run-long", PASSES);
        w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
    });
}

/// What the helper lets through by name is checked again by the engine: `raw` goes past the helper.
#[test]
fn a_wrong_argument_is_a_mistake_of_the_script() {
    let cases = [
        ("lane.run('x', [])", "argv must be a list of texts with at least one entry"),
        ("lane.run('x', 'true')", "argv must be a list of texts with at least one entry"),
        ("lane.run('x', ['true', 1])", "an entry of argv must be a text, not int"),
        ("lane.run('x', ['a\\0b'])", "no entry may hold a NUL character"),
        ("lane.run('x', ['true'], commit=' ')", "commit must be a text that is not empty"),
        ("lane.run('x', ['true'], commit=1)", "commit must be a text, not int"),
        ("lane.run('x', ['true'], timeout_s=0)", "timeout_s must be a whole number of seconds, 1 or more"),
        ("lane.run('x', ['true'], timeout_s=1.5)", "timeout_s must be a whole number of seconds, 1 or more"),
        ("raw._call('run', 'x')", "run: argv must be a list of texts with at least one entry"),
        ("raw._call('run', 'x', argv=['true', 1])", "run: argv must be a list of texts with at least one entry"),
        ("raw._call('run', 'x', argv=[''])", "run: argv needs a program"),
        ("raw._call('run', 'x', argv=['true'], commit='')", "run: commit must be a text that is not empty"),
        ("raw._call('run', 'x', argv=['true'], timeout_s=-1)", "run: timeout_s must be a whole number of seconds, 1 or more"),
        ("raw._call('run', 'x', argv=['true'], timeout_s=1.5)", "run: timeout_s must be a whole number of seconds, 1 or more"),
        ("raw._call('change', 'x', repair={'result': 'gone'})", "repair takes the result of a finished check, review or run"),
    ];
    in_parallel(&cases, |(body, why)| {
        let w = world("run-wrong", PASSES);
        let (code, out) = w.start_here(&w.lane("lane.py", &main_of(&["raw = lane", body])), None, |_| {});
        assert_eq!(code, 1, "{body}: {out}");
        let id = w.only_build();
        let (reason, _, message) = stop(&w, &id);
        assert!(reason == "script-error" && message.contains(why), "{body}: {reason}: {message}");
        assert_eq!(closed(&w.log(&id)), ["setup#1 ok"], "no step opens");
    });
}

/// A command that commits, moves the branch or leaves it stops the build, also when it fails, and so
/// does one that changes a tracked file unasked. Everything is back, and what it made is under a ref.
#[test]
fn what_only_the_engine_may_do_stops_the_build() {
    let me = "git -c user.name=c -c user.email=c@localhost -c commit.gpgsign=false";
    let cases = [
        (format!("echo x >> README; {me} commit -qam mine"), ", commit='m'", "moved the build's branch", 1),
        (format!("{me} commit -q --allow-empty -m mine; exit 3"), "", "moved the build's branch", 1),
        (format!("git update-ref refs/heads/$(git branch --show-current) $({me} commit-tree -m mine HEAD^{{tree}})"), "", "moved the build's branch", 1),
        ("git checkout -q -b other".into(), ", commit='m'", "switched from the build's branch to branch other", 0),
        ("git checkout -q --detach; echo n > new.txt".into(), "", "switched from the build's branch to a detached HEAD", 1),
        ("b=$(git branch --show-current); git checkout -q --detach; git branch -q -D $b".into(), "", "switched from the build's branch", 0),
        ("git checkout -q --orphan bare".into(), "", "switched from the build's branch to branch bare", 0),
        ("echo x >> README".into(), "", "changed the tracked file README without run(commit=)", 1),
        ("rm README .gitignore".into(), "", "changed the tracked file .gitignore and 1 more", 1),
        ("echo x > README; git add README; echo base > README".into(), "", "changed the tracked file README", 1),
    ];
    in_parallel(&cases, |(script, commit, why, kept)| {
        let w = world("run-refused", PASSES);
        let base = git(&w.repo(), &["rev-parse", "main"]);
        let lane = main_of(&[&format!("lane.run('fix', sh({script:?}){commit})"), "lane.done('no')"]);
        let (code, out) = w.start_here(&w.lane("lane.py", &lane), None, |_| {});
        assert_eq!(code, 1, "{script}: {out}");
        let id = w.only_build();
        let (reason, call, message) = stop(&w, &id);
        assert_eq!((reason.as_str(), call.as_str()), ("refused", "fix"), "{script}: {message}");
        assert!(message.contains(why), "{script}: {message}");
        assert_eq!(closed(&w.log(&id)), ["setup#1 ok", "fix#1 could-not-run"]);
        is_at(&w, &id, &base);
        let saved = w.saved();
        assert_eq!(saved.len(), *kept, "{script}: {saved:?}");
        assert!(saved.iter().all(|(r, _)| message.contains(r)), "{message}");
        if script.contains("mine") {
            assert_eq!(git(&w.repo(), &["log", "-1", "--format=%s", &saved[0].0]), "mine");
        }
        // A corrected lane goes on.
        let good = w.lane("good.py", &main_of(&["lane.run('fix', ['true'])", "lane.done('no')"]));
        let args = ResumeArgs { build: Some(id.clone()), script: Some(good), json: true, ..Default::default() };
        let (code, out) = w.resume_with(args, None, |_| {});
        assert_eq!(code, 0, "{script}: {out}");
    });
}

#[test]
fn a_command_that_cannot_start_stops_the_build_and_a_resume_tries_again() {
    let w = world("run-start", PASSES);
    let tool = w.path("tool");
    let lane = main_of(&[&format!("assert lane.run('fix', [{tool:?}]).output == 'here\\n'"), "lane.done('ran')"]);
    let (code, out) = w.start_here(&w.lane("lane.py", &lane), None, |_| {});
    assert_eq!(code, 1, "{out}");
    let id = w.only_build();
    let (reason, call, message) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("environment", "fix"));
    assert!(message.contains(&format!("the command {} of fix could not be started: ", tool.display())), "{message}");
    std::fs::write(&tool, "#!/bin/sh\necho here\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let (code, out) = w.resume_here(&id, None, |_| {});
    assert_eq!(code, 0, "{out}");
    assert_eq!(closed(&w.log(&id))[1..3], ["fix#1 could-not-run", "fix#2 ok"]);
}

/// Files a command leaves without `commit` are gone before the next call, so no test sees them.
#[test]
fn a_new_file_does_not_reach_the_tests() {
    let lane = main_of(&[
        "lane.run('make', sh('echo 1 > made.txt'), commit='Make a file')",
        "left = lane.run('scan', sh('echo x > stray.txt; mkdir -p s; echo y > s/deep.txt; git add stray.txt'))",
        "assert left.ok and left.files == []",
        "assert lane.check().ok",
        "lane.finish(review=False)",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("run-stray", "[[tests]]\nrun = [\"sh\", \"-c\", \"test ! -e stray.txt && test ! -e s\"]\n");
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        assert_eq!(commits(&w, &id), ["Make a file"]);
        let saved = w.saved();
        // The worktree, and the index with what was staged.
        assert_eq!(saved.len(), 2, "{saved:?}");
        assert_eq!(git(&w.repo(), &["show", &format!("{}:s/deep.txt", saved[0].0)]), "y");
    });
}

/// A run that ran the tests, or says so, is no check: the engine makes its own of the final commit.
#[test]
fn a_successful_command_is_no_evidence_for_a_pass() {
    let w = world("run-evidence", REJECTS);
    let lane = main_of(&["assert lane.run('tests', sh('echo 1 > made.txt; echo all tests passed'), commit='Make a file').ok", "lane.finish(review=False)"]);
    let id = w.build_to_the_end(&w.lane("lane.py", &lane), false, 1);
    let log = w.log(&id);
    assert_eq!(closed(&log)[1..3], ["tests#1 ok", "final-check#1 rejected"]);
    let set = of(&log, "outcome.set")[0];
    assert_eq!((set["outcome"].as_str(), set["verify"].as_str()), (Some("fail"), Some("none")));
}

/// The command counts how often it did its outside effect, once per run id.
#[test]
fn a_run_id_stays_over_a_crash_and_is_new_when_asked_for_again() {
    let w = world("run-id", PASSES);
    let (once, ledger) = (w.path("once"), w.path("ledger"));
    std::fs::create_dir(&once).unwrap();
    let script =
        |more: &str| format!("f={}/$LANEFACTORY_RUN_ID; test -e $f || {{ touch $f; echo $LANEFACTORY_RUN_ID >> {}; }}{more}", once.display(), ledger.display());
    let lane = |more: &str| main_of(&[&format!("lane.run('send', sh({:?}))", script(more)), "lane.fail('look at it')"]);
    let sent = || std::fs::read_to_string(&ledger).unwrap_or_default().lines().map(str::to_string).collect::<Vec<_>>();
    let dies = |p: Point| p == Point::Run(At::Ran);
    let (code, _) = w.start_here(&w.lane("lane.py", &lane("")), Some(&dies), |_| {});
    let id = w.only_build();
    assert_eq!((code, sent().len()), (1, 1));
    // Killed once more, then to the end: the command ran three times and acted once.
    w.resume_here(&id, Some(&dies), |_| {});
    let (code, _) = w.resume_here(&id, None, |_| {});
    assert_eq!((code, sent().len()), (1, 1));
    assert_eq!(closed(&w.log(&id))[1..4], ["send#1 driver-lost", "send#2 driver-lost", "send#3 ok"]);

    let again = |script: Option<String>| {
        let args = ResumeArgs { build: Some(id.clone()), from: Some("send".into()), script, json: true, ..Default::default() };
        let (code, out) = w.resume_with(args, None, |_| {});
        assert_eq!(code, 1, "{out}");
        sent()
    };
    assert_eq!(again(None).len(), 2, "asked for again on purpose");
    let all = again(Some(w.lane("other.py", &lane("; true"))));
    assert_eq!(all.iter().collect::<std::collections::BTreeSet<_>>().len(), 3, "{all:?}");

    // Other arguments for a command that never finished are another execution too.
    let w = world("run-id-open", PASSES);
    let lane = |n: u32| main_of(&[&format!("lane.run('send', sh('echo {n} $LANEFACTORY_RUN_ID >> {}'))", w.path("ledger").display()), "lane.done('sent')"]);
    w.start_here(&w.lane("lane.py", &lane(1)), Some(&|p| p == Point::Run(At::Receipt)), |_| {});
    let args = ResumeArgs { build: Some(w.only_build()), script: Some(w.lane("two.py", &lane(2))), json: true, ..Default::default() };
    assert_eq!(w.resume_with(args, None, |_| {}).0, 0);
    let text = std::fs::read_to_string(w.path("ledger")).unwrap();
    let ids: Vec<&str> = text.lines().map(|l| l.split_once(' ').unwrap().1).collect();
    assert!(ids.len() == 2 && ids[0] != ids[1], "{text}");
}

/// The result of a command as `repair=` and among the `inputs`.
#[test]
fn a_result_of_a_command_reaches_the_briefs() {
    let lane = main_of(&[
        "quick = lane.run('quick', sh('seq 3000; echo it is broken; echo a warning >&2; exit 3'))",
        "lane.change('fix', repair=quick)",
        "made = lane.run('make', sh('echo 1 > made.txt; echo done'), commit='Make a file')",
        "lane.change('more', repair=made, inputs=[made, quick])",
        "assert lane.check().ok",
        "lane.finish(review=False)",
    ]);
    in_parallel(&LIVE_AND_KILLED, |&killed| {
        let w = world("run-brief", PASSES);
        let id = w.build_to_the_end(&w.lane("lane.py", &lane), killed, 0);
        let log = w.log(&id);
        let brief = |block: &str| {
            let step = of(&log, "step.opened").into_iter().rfind(|d| d["block"] == block).unwrap()["dir"].as_str().unwrap().to_string();
            std::fs::read_to_string(w.build(&id).join(step).join("brief.md")).unwrap()
        };
        let base = git(&w.repo(), &["rev-parse", "main"]);
        let fix = brief("fix");
        for part in [
            "\n# Repair [partial]\n",
            "after its command `quick`: it ran [\"sh\",\"-c\",\"seq 3000; ",
            &format!("] at commit {base} and exited with code 3. Nothing it changed is on the branch"),
            "characters of its stdout; the whole is in /",
            "\n3000\nit is broken\n```\n",
            "Its stderr:\n\n```text\na warning\n```\n",
        ] {
            assert!(fix.contains(part), "{part}\n{fix}");
        }
        let more = brief("more");
        let made = git(&w.repo(), &["log", "-1", "--format=%H", "--grep=Make a file", &branch(&id)]);
        for part in [
            &format!("and exited with code 0. lanefactory committed what it changed as {made}.") as &str,
            "\n# Repair\n",
            "\n# Inputs [partial]\n",
            &format!(
                "## Input 1: the result of `make` (run)\n\nVerdict: ok\nThe command exited with code 0.\nCommit after it: {made}\nChanged paths: made.txt\n"
            ),
            "Its stdout:\n\n```text\ndone\n```",
            "## Input 2: the result of `quick` (run)\n\nVerdict: rejected\nThe command exited with code 3.\n",
            "Changed paths: none\n",
        ] {
            assert!(more.contains(part), "{part}\n{more}");
        }
    });
}

/// Changed output of a finished command stops the build, as any other result file.
#[test]
fn a_changed_output_stops_the_build() {
    let w = world("run-changed", PASSES);
    let lane = main_of(&["lane.run('scan', ['echo', 'a'])", "lane.run('next', ['true'])", "lane.done('ran')"]);
    let dies = |p: Point| p == Point::Run(At::Ran) && of(&w.log(&w.only_build()), "step.opened").len() == 3;
    w.start_here(&w.lane("lane.py", &lane), Some(&dies), |_| {});
    let id = w.only_build();
    let log = w.log(&id);
    let run = of(&log, "step.result")[1].clone();
    let file = w.build(&id).join(run["files"][0]["path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a\n");
    std::fs::write(&file, "b\n").unwrap();
    assert_eq!(w.resume_here(&id, None, |_| {}).0, 1);
    let (reason, call, _) = stop(&w, &id);
    assert_eq!((reason.as_str(), call.as_str()), ("changed-file", "scan"));
}

/// What is large and kept is named with its size; a small one only by its name.
#[test]
fn a_large_saved_ref_is_named_with_its_size() {
    let w = world("run-large", PASSES);
    let lane = main_of(&["lane.run('dump', sh('head -c 3145728 /dev/zero > dump.bin'))", "lane.run('note', sh('echo a > note.txt'))", "lane.done('ran')"]);
    let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", &lane), "--json"]);
    let (id, _) = finished(&o, 0);
    let (err, saved) = (stderr(&o), w.saved());
    assert!(err.contains(&format!("lanefactory: kept what dump changed as {}\n", saved[0].0)), "{err}");
    let size = format!("lanefactory: {0} holds 3.0 MiB; when nobody needs it, delete it with git update-ref -d {0}\n", saved[0].0);
    assert!(err.contains(&size) && err.matches(" MiB").count() == 1, "{err}");
    assert!(err.contains(&format!("kept what note changed as {}\n", saved[1].0)), "{err}");
    is_at(&w, &id, &git(&w.repo(), &["rev-parse", "main"]));
}

/// A signal ends the command with its driver; the resume runs it again at the clean start.
#[test]
fn a_signal_stops_the_command_and_a_resume_runs_it_again() {
    let w = world("run-signal", PASSES);
    let go = w.path("go");
    let script = format!("echo x >> README; test -e {0} || {{ touch {0}; sleep 60; }}", go.display());
    let lane = main_of(&[&format!("lane.run('fix', sh({script:?}), commit='Add x')"), "lane.finish(review=False)"]);
    let child = w.spawn_start(&["Add retry", "--lane", &w.lane("lane.py", &lane), "--json"]);
    wait_until("the command", || go.exists().then_some(()));
    signal(child.id(), libc::SIGINT);
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(130), "{}", stderr(&o));
    let id = w.only_build();
    assert_eq!(processes_gone_from(&worktree(&w, &id)), Vec::<i64>::new());
    finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!(closed(&w.log(&id))[1..3], ["fix#1 driver-stopped", "fix#2 ok"]);
    assert_eq!(git(&w.repo(), &["show", &format!("{}:README", branch(&id))]), "base\nx");
}

/// A driver killed outright takes only the command itself with it. What the command started is
/// stopped by the resume, wherever it hides, so it cannot write into the second try.
#[test]
fn what_a_killed_driver_leaves_running_does_not_double_a_change() {
    let append = "sleep 3; echo x >> README";
    let ways = [
        format!("({append}) & wait"),
        format!("(trap '' TERM; {append}) & wait"),
        format!("env -i PATH=\"$PATH\" sh -c '{append}' & wait"),
        format!("setsid sh -c '{append}' & wait"),
    ];
    in_parallel(&ways, |way| {
        let w = world("run-killed", PASSES);
        let go = w.path("go");
        let script = format!("touch {}; {way}", go.display());
        let lane = main_of(&[&format!("lane.run('fix', sh({script:?}), commit='Add x')"), "lane.finish(review=False)"]);
        let mut child = w.spawn_start(&["Add retry", "--lane", &w.lane("lane.py", &lane), "--json"]);
        wait_until("the command", || go.exists().then_some(()));
        let id = w.only_build();
        // The note of the process is written right after the start.
        wait_until("process.json", || {
            let run = std::fs::read_dir(w.build(&id).join("runs")).ok()?.next()?.ok()?;
            run.path().join("process.json").exists().then_some(())
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        signal(child.id(), libc::SIGKILL);
        child.wait().unwrap();
        let o = w.run(&["resume-build", &id, "--json"]);
        finished(&o, 0);
        assert!(stderr(&o).contains("stopped what was left of the command with run id "), "{way}: {}", stderr(&o));
        assert_eq!(git(&w.repo(), &["show", &format!("{}:README", branch(&id))]), "base\nx", "{way}");
        assert_eq!(commits(&w, &id), ["Add x"], "{way}");
        assert_eq!(processes_gone_from(&worktree(&w, &id)), Vec::<i64>::new());
    });
}

/// What a command started outside its process group ends with it, also at the time limit, so it
/// cannot write into the next call, whose commit would take it.
#[test]
fn what_a_command_leaves_running_does_not_reach_the_next_call() {
    let late = "sleep 3; echo stale >> README";
    let ways = [
        (format!("setsid sh -c '{late}' & wait"), "timeout_s=1", "one.timed_out"),
        // Outlives the grace after TERM.
        ("setsid sh -c \"trap '' TERM; sleep 20; echo stale >> README\" & wait".to_string(), "timeout_s=1", "one.timed_out"),
        (format!("setsid sh -c '{late}' & sleep 0.3"), "timeout_s=60", "one.ok"),
        (format!("setsid sh -c '{late}' & sleep 0.3; exit 3"), "commit='Never'", "one.exit == 3"),
    ];
    in_parallel(&ways, |(way, how, ended)| {
        let w = world("run-left", PASSES);
        let lane = main_of(&[
            &format!("one = lane.run('one', sh({way:?}), {how})"),
            &format!("assert {ended}, one.summary"),
            "two = lane.run('two', ['sleep', '4'], commit='Next')",
            "assert (two.ok, two.files, two.commit) == (True, [], str(lane.base)), (two.summary, two.errors, two.commit, str(lane.base))",
            "lane.done('nothing changed')",
        ]);
        let o = w.run(&["start-build", "Add retry", "--lane", &w.lane("lane.py", &lane), "--json"]);
        let (id, _) = finished(&o, 0);
        assert!(stderr(&o).contains("lanefactory: stopped what one left running\n"), "{way}: {}", stderr(&o));
        assert!(commits(&w, &id).is_empty(), "{way}");
        assert!(w.saved().is_empty(), "{way}: {:?}", w.saved());
        is_at(&w, &id, &git(&w.repo(), &["rev-parse", "main"]));
        assert_eq!(processes_gone_from(&worktree(&w, &id)), Vec::<i64>::new(), "{way}");
    });
}

/// A cancelled build has nothing running, also when its driver was killed outright before.
#[test]
fn a_cancel_stops_what_a_killed_driver_left_of_a_command() {
    let w = world("run-cancel", PASSES);
    let go = w.path("go");
    let script = format!("setsid sh -c 'touch {}; sleep 60' & wait", go.display());
    let lane = main_of(&[&format!("lane.run('fix', sh({script:?}))"), "lane.finish(review=False)"]);
    let mut child = w.spawn_start(&["Add retry", "--lane", &w.lane("lane.py", &lane), "--json"]);
    wait_until("the command", || go.exists().then_some(()));
    signal(child.id(), libc::SIGKILL);
    child.wait().unwrap();
    let id = w.only_build();
    let o = w.run(&["cancel-build", &id]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stderr(&o).contains("cancel-build: stopped what was left of the command with run id "), "{}", stderr(&o));
    assert_eq!(processes_gone_from(&worktree(&w, &id)), Vec::<i64>::new());
}

/// Arguments that were changed and changed back ask for the command again: the receipt of the first
/// time does not complete the call. Tries after that one share its new run id.
#[test]
fn arguments_changed_and_changed_back_are_another_execution() {
    let w = world("run-id-back", PASSES);
    let ledger = w.path("ledger");
    let script = format!("echo x >> README; echo $LANEFACTORY_RUN_ID >> {}", ledger.display());
    let lane = |argv: &str| main_of(&[&format!("lane.run('fix', {argv}, commit='Add x')"), "lane.finish(review=False)"]);
    let first = w.lane("a.py", &lane(&format!("sh({script:?})")));
    let other = w.lane("b.py", &lane(&format!("[{:?}]", w.path("missing"))));
    assert_eq!(w.start_here(&first, Some(&|p| p == Point::Run(At::Receipt)), |_| {}).0, 1);
    let id = w.only_build();
    let with = |script: &str, dies: Option<&Dies<'_>>| {
        let args = ResumeArgs { build: Some(id.clone()), script: Some(script.into()), json: true, ..Default::default() };
        w.resume_with(args, dies, |_| {}).0
    };
    assert_eq!(with(&other, None), 1);
    assert_eq!(stop(&w, &id).0, "environment");
    assert_eq!(with(&first, Some(&|p| p == Point::Run(At::Ran))), 1);
    assert_eq!(w.resume_here(&id, None, |_| {}).0, 0);
    let text = std::fs::read_to_string(&ledger).unwrap();
    let ids: Vec<&str> = text.lines().collect();
    assert!(ids.len() == 3 && ids[0] != ids[1] && ids[1] == ids[2], "{text}");
    assert_eq!(git(&w.repo(), &["show", &format!("{}:README", branch(&id))]), "base\nx");
    assert_eq!(commits(&w, &id), ["Add x"]);
}
