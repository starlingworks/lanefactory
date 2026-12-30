//! Black-box tests of `lanefactory check-lane`.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::world::{self, wait_until};
use common::{TempDir, commit_file, fixture, git};

/// Exit code, stdout and stderr of `check-lane FILE` in `dir`.
fn check(dir: &Path, file: &str, path: Option<&Path>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lanefactory"));
    cmd.current_dir(dir).args(["check-lane", file]);
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    let out = cmd.output().expect("run lanefactory");
    let text = |b: Vec<u8>| String::from_utf8(b).expect("utf-8");
    (out.status.code().expect("exit code"), text(out.stdout), text(out.stderr))
}

#[test]
fn example_lanes_print_their_calls() {
    let cases = [
        (
            "feature.py",
            "design     design  feature.py:2\nimplement  change  feature.py:5\nverify     check   feature.py:9\n\
             review     review  feature.py:12\nfinish     finish  feature.py:22\nending: pass review: ok\n",
        ),
        ("direct.py", "implement  change  direct.py:4\nverify     check   direct.py:7\nfinish     finish  direct.py:9\nending: pass review: none\n"),
        ("upgrade.py", "warning: the dry run stopped at upgrade.py:4: KeyError: 'package'\n"),
        (
            "migrate.py",
            "list-parts  run  migrate.py:8\n\
             warning: the dry run stopped at migrate.py:9: JSONDecodeError: Expecting value: line 1 column 1 (char 0)\n",
        ),
        (
            "attempts.py",
            "reset            reset   attempts.py:11\nsmall/implement  change  attempts.py:14\nsmall/verify     check   attempts.py:14\n\
             reset#2          reset   attempts.py:11\nclean/implement  change  attempts.py:14\nclean/verify     check   attempts.py:14\n\
             judge            author  attempts.py:21\nreset#3          reset   attempts.py:24\nverify           check   attempts.py:25\n\
             review           review  attempts.py:25\nfinish           finish  attempts.py:26\nending: pass review: ok\n",
        ),
    ];
    std::thread::scope(|s| {
        for (file, want) in cases {
            s.spawn(move || assert_eq!(check(&fixture("lanes"), file, None), (0, want.to_string(), String::new()), "{file}"));
        }
    });
}

/// The lanes of "Write your own lane" in the guide: the starting one, a goal in parts, a
/// planner that returns a list, a command, and two attempts.
#[test]
fn the_lanes_of_the_guide_are_ready_to_copy() {
    let guide = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/using.md")).unwrap();
    let lanes: Vec<&str> = guide.split("```python\n").skip(1).map(|rest| rest.split_once("```\n").unwrap().0).collect();
    assert_eq!(lanes.len(), 5);
    assert_eq!(lanes[4], std::fs::read_to_string(fixture("lanes/attempts.py")).unwrap(), "the recipe that is tested");
    for lane in &lanes {
        let dir = TempDir::new("check-lane-guide");
        std::fs::write(dir.path().join("careful.py"), lane).unwrap();
        let (code, out, err) = check(dir.path(), "careful.py", None);
        assert_eq!((code, err.as_str()), (0, ""), "{lane}");
        assert!(!out.contains("warning: ") && out.ends_with("\nending: pass review: ok\n"), "{out}");
    }
    let whole = "    accepted(lane, change_first=False)";
    assert!(lanes[1..3].iter().all(|l| l.contains(whole)), "parts end with a look at the whole goal that can repair");
    assert!(guide.contains("Why it ends with `accepted(lane, change_first=False)`"));
}

#[test]
fn wrong_names_and_shapes_are_refused_with_their_line() {
    let main = |body: &str| format!("def main(lane):\n    if lane.goal == 'rare':\n        {body}\n    lane.done('x')\n");
    let cases = [
        ("def main(lane):\n    x = = 1\n".to_string(), "error: lane.py:2: syntax error: "),
        ("import json\n".to_string(), "error: lane.py:1: the lane has no `def main(lane)`"),
        ("\ndef main():\n    pass\n".to_string(), "error: lane.py:2: main must be `def main(lane)`"),
        ("def main(lane, more):\n    pass\n".to_string(), "error: lane.py:1: main must be `def main(lane)`"),
        ("async def main(lane):\n    pass\n".to_string(), "error: lane.py:1: main must be `def main(lane)`"),
        ("def main(l):\n    l.verify()\n".to_string(), "error: lane.py:1: main must be `def main(lane)`: its parameter is called lane"),
        (main("lane.verify()"), "error: lane.py:3: unknown name lane.verify (known: args, author, base,"),
        (main("lane.check(only=['x'])"), "error: lane.py:3: lane.check has no argument only (known: label)"),
        (main("lane.ask('x', 'why')"), "error: lane.py:3: unknown name lane.ask (known: args, author, base,"),
        (main("lane.check(at=lane.base)"), "error: lane.py:3: lane.check has no argument at (known: label)"),
        (main("lane.run('x', ['true'], at=lane.base)"), "error: lane.py:3: lane.run has no argument at (known: label, argv, commit, timeout_s)"),
        (main("lane.change(inputs=[lane.head])"), "error: lane.py:3: an input must be a result, a text or a Path, not a snapshot (lane.head)"),
        (format!("from lanefactory import acepted\n{}", main("pass")), "error: lane.py:1: lanefactory has no acepted to import"),
    ];
    std::thread::scope(|s| {
        for (text, want) in &cases {
            s.spawn(move || {
                let dir = TempDir::new("check-lane");
                std::fs::write(dir.path().join("lane.py"), text).unwrap();
                let (code, out, err) = check(dir.path(), "lane.py", None);
                assert_eq!((code, out.as_str()), (2, ""), "{text}");
                assert!(err.starts_with(want), "{text}: {err}");
            });
        }
    });
}

/// `inputs` is looked at in calls of `lane` only: a function of the lane may take a snapshot
/// under that name. What the source does not show, the dry run reaches.
#[test]
fn a_snapshot_is_refused_as_an_input_of_a_call_only() {
    let own = "def helper(inputs):\n    return str(inputs[0])\ndef main(lane):\n    helper(inputs=[lane.head])\n    lane.done('x')\n";
    let why = "LaneError: an input must be a result, a text or a Path, not Snapshot";
    let accepted = "from lanefactory import accepted\ndef main(lane):\n    accepted(lane, inputs=(lane.head,))\n    lane.finish()\n";
    let listed = "def main(lane):\n    given = [lane.base]\n    lane.change(inputs=given)\n    lane.finish(review=False)\n";
    let stopped = format!("warning: the dry run stopped at lane.py:3: {why}\n");
    for (text, want) in [(own, "done  done  lane.py:5\nending: done: x\n"), (accepted, stopped.as_str()), (listed, stopped.as_str())] {
        let dir = TempDir::new("check-lane-inputs");
        std::fs::write(dir.path().join("lane.py"), text).unwrap();
        assert_eq!(check(dir.path(), "lane.py", None), (0, want.to_string(), String::new()), "{text}");
    }
}

/// `--arg` is `lane.args` of the dry run, and data is made up from the schema.
#[test]
fn a_dry_run_has_arguments_and_made_up_data() {
    let text = "def main(lane):\n    assert lane.args == {'n': '2'}, lane.args\n    schema = {'type': 'object', 'properties': {'parts': {'type': 'array', 'items': {'type': 'string'}}}}\n\
                \x20   for part in lane.author('plan', schema=schema, by='scout').data['parts']:\n        lane.change(f'part-{lane.args[\"n\"]}', prompt=part, by='author')\n    lane.review()\n    lane.finish()\n";
    let dir = TempDir::new("check-lane-args");
    std::fs::write(dir.path().join("lane.py"), text).unwrap();
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_lanefactory")).current_dir(dir.path()).arg("check-lane").args(args).output().unwrap();
        (o.status.code().unwrap(), String::from_utf8(o.stdout).unwrap(), String::from_utf8(o.stderr).unwrap())
    };
    let want = "plan    author  lane.py:4\npart-2  change  lane.py:5\nreview  review  lane.py:6\nfinish  finish  lane.py:7\nending: pass review: ok\n";
    assert_eq!(run(&["lane.py", "--arg", "n=2"]), (0, want.into(), String::new()));
    let (code, out, _) = run(&["lane.py"]);
    assert!(code == 0 && out.contains("warning: the dry run stopped at lane.py:2: AssertionError: {}"), "{out}");
    let (code, _, err) = run(&["lane.py", "--arg", "n=2", "--arg", "n=2"]);
    assert!(code == 2 && err.contains("--arg n given twice"), "{err}");
}

#[test]
fn problems_of_the_dry_run_are_warnings() {
    let cases = [
        (
            "def main(lane):\n    lane.change()\n    lane.finish()\n",
            "implement  change  lane.py:2\nfinish     finish  lane.py:3\nwarning: the dry run stopped at lane.py:3: \
             finish needs a review of the final commit: call lane.review() first, or write lane.finish(review=False)\n",
        ),
        (
            "import time\ndef main(lane):\n    lane.change(prompt=str(time.time_ns()))\n    lane.fail('no')\n",
            "implement  change  lane.py:3\nfail       fail    lane.py:4\nending: fail: no\nwarning: the replay of the dry run stopped \
             at lane.py:3: the finished call implement is asked for with other arguments: prompt\n",
        ),
    ];
    for (text, want) in cases {
        let dir = TempDir::new("check-lane");
        std::fs::write(dir.path().join("lane.py"), text).unwrap();
        assert_eq!(check(dir.path(), "lane.py", None), (0, want.to_string(), String::new()));
    }
}

#[test]
fn prints_of_the_lane_go_to_stderr_once() {
    let dir = TempDir::new("check-lane");
    std::fs::write(dir.path().join("json.py"), "import json\ndef main(lane):\n    print('hello')\n    lane.done(json.dumps(1))\n").unwrap();
    assert_eq!(check(dir.path(), "json.py", None), (0, "done  done  json.py:4\nending: done: 1\n".into(), "hello\n".into()));
}

#[test]
fn lines_are_the_lanes_when_it_lies_in_the_temporary_folder() {
    let cases = [
        ("lane.done('x')", "done  done  lane.py:4\nending: done: x\n"),
        ("lane.done(1)", "warning: the dry run stopped at lane.py:4: LaneError: summary must be a text, not int\n"),
    ];
    for (call, want) in cases {
        let dir = TempDir::new("check-lane");
        let text = format!("from lanefactory import Lane\n\ndef main(lane: Lane):\n    {call}\n");
        std::fs::write(dir.path().join("lane.py"), text).unwrap();
        let out =
            Command::new(env!("CARGO_BIN_EXE_lanefactory")).env("TMPDIR", dir.path()).current_dir(dir.path()).args(["check-lane", "lane.py"]).output().unwrap();
        assert_eq!((out.status.code(), String::from_utf8(out.stdout).unwrap().as_str()), (Some(0), want));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "the helper is removed");
    }
}

#[test]
fn files_that_are_no_lane_are_refused() {
    let dir = TempDir::new("check-lane");
    std::fs::write(dir.path().join("feature.toml"), "").unwrap();
    assert_eq!(check(dir.path(), "feature.toml", None), (2, String::new(), "error: feature.toml is not a Python file (.py)\n".into()));
    assert_eq!(check(dir.path(), "none.py", None), (2, String::new(), "error: no lane file none.py\n".into()));
}

/// A repository with `.lanefactory/lanes/mine.py` committed; the lane imports the file beside it.
fn repository() -> TempDir {
    let dir = TempDir::new("check-lane-repo");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let lanes = dir.path().join(".lanefactory/lanes");
    std::fs::create_dir_all(&lanes).unwrap();
    std::fs::write(lanes.join("words.py"), "WHY = 'nothing to do'\n").unwrap();
    commit_file(dir.path(), ".lanefactory/lanes/words.py", "WHY = 'nothing to do'\n");
    commit_file(dir.path(), ".lanefactory/lanes/mine.py", "from words import WHY\ndef main(lane):\n    lane.done(WHY)\n");
    dir
}

#[test]
fn a_name_is_the_lane_of_the_repository_at_the_commit_a_build_takes() {
    let dir = repository();
    let good = "done  done  mine.py:3\nending: done: nothing to do\n";
    assert_eq!(check(dir.path(), "mine", None), (0, good.into(), String::new()));
    // From a folder below, too.
    assert_eq!(check(&dir.path().join(".lanefactory"), "mine", None).0, 0);

    // The checkout differs: the commit is checked, and the command says so.
    std::fs::write(dir.path().join(".lanefactory/lanes/words.py"), "WHY = 1\n").unwrap();
    let (code, out, err) = check(dir.path(), "mine", None);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.starts_with(good) && out.contains("\nwarning: .lanefactory/lanes in the checkout is not as committed; "), "{out}");
    assert!(out.ends_with(" of main\n"), "{out}");

    let refused = |name: &str, why: &str| {
        let (code, out, err) = check(dir.path(), name, None);
        assert_eq!((code, out.as_str()), (2, ""), "{name}");
        assert!(err.contains(why), "{name}: {err}");
    };
    refused("other", "unknown lane other: there is no .lanefactory/lanes/other.py at commit ");
    commit_file(dir.path(), ".lanefactory/lanes/bad.py", "def main(lane):\n    lane.chagne()\n");
    refused("bad", "error: .lanefactory/lanes/bad.py:2: unknown name lane.chagne");
    let plain = TempDir::new("check-lane-plain");
    assert_eq!(check(plain.path(), "mine", None).0, 2, "no repository");
}

/// `check-lane NAME --print` in `dir`.
fn print(dir: &Path, name: &str) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_lanefactory")).current_dir(dir).args(["check-lane", name, "--print"]).output().unwrap();
    (out.status.code().unwrap(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
}

/// The built-in lanes are checked and printed like any other. The examples of the design are the
/// same files.
#[test]
fn a_built_in_lane_is_checked_and_printed_by_its_name() {
    let repo = repository();
    let cases = [
        ("feature", vec!["design design 2", "implement change 5", "verify check 9", "review review 12", "finish finish 22"], "ok"),
        ("direct", vec!["implement change 4", "verify check 7", "finish finish 9"], "none"),
        ("skeleton", vec!["implement change 4", "verify check 7", "finish finish 9"], "none"),
    ];
    for (name, calls, review) in cases {
        let (code, out, err) = check(repo.path(), name, None);
        assert_eq!((code, err.as_str()), (0, ""), "{name}");
        let got: Vec<String> = out.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
        let at = |c: &&str| {
            let (call, line) = c.rsplit_once(' ').unwrap();
            format!("{call} {name}.py:{line}")
        };
        let want: Vec<String> = calls.iter().map(at).chain([format!("ending: pass review: {review}")]).collect();
        assert_eq!(got, want, "{name}");
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/lanes/{name}.py"));
        let text = std::fs::read_to_string(file).unwrap();
        assert_eq!(print(repo.path(), name), (0, text.clone(), String::new()));
        if name != "skeleton" {
            assert_eq!(std::fs::read_to_string(fixture(&format!("lanes/{name}.py"))).unwrap(), text, "{name}");
        }
    }
    let (code, out, err) = print(repo.path(), "feature.py");
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("--print takes the name of a lane"), "{err}");
}

/// The lane of a repository wins over the built-in of its name, here as in a build.
#[test]
fn the_lane_of_the_repository_wins_over_a_built_in() {
    let dir = repository();
    let own = "def main(lane):\n    lane.done('ours')\n";
    commit_file(dir.path(), ".lanefactory/lanes/direct.py", own);
    assert_eq!(check(dir.path(), "direct", None), (0, "done  done  direct.py:2\nending: done: ours\n".into(), String::new()));
    assert_eq!(print(dir.path(), "direct"), (0, own.into(), String::new()));
    // One that is not committed is no lane yet: the built-in is checked, and the command says so.
    std::fs::write(dir.path().join(".lanefactory/lanes/feature.py"), own).unwrap();
    let (code, out, _) = check(dir.path(), "feature", None);
    assert!(code == 0 && out.contains("ending: pass review: ok\n") && out.contains("\nwarning: "), "{out}");
}

/// Ctrl-C ends the lane and leaves nothing in the temporary folder, in the name check and in
/// the dry run, of a file and of a name.
#[test]
fn a_signal_ends_the_check_and_leaves_no_folder() {
    let dir = repository();
    let forever = "import time\ndef main(lane):\n    time.sleep(300)\n";
    commit_file(dir.path(), ".lanefactory/lanes/slow.py", forever);
    // A Python that never answers the name check.
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|d| d.join("python3")).find(|p| p.is_file()).unwrap();
    let stub = format!("#!/bin/sh\ncase \"$*\" in *lane_check.py*) exec sleep 300;; esac\nexec '{}' \"$@\"\n", real.display());
    let write = Command::new("sh").current_dir(&bin).args(["-c", "printf '%s' \"$0\" > python3 && chmod 755 python3", &stub]).status();
    assert!(write.unwrap().success());
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    for lane in ["slow", ".lanefactory/lanes/slow.py"] {
        for (check, signal) in [("dry run", libc::SIGINT), ("name check", libc::SIGTERM)] {
            let tmp = TempDir::new("check-lane-signal");
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_lanefactory"));
            cmd.current_dir(dir.path()).args(["check-lane", lane]).env("TMPDIR", tmp.path());
            if check == "name check" {
                cmd.env("PATH", &path);
            }
            let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            let runs = if check == "name check" { "sleep\u{0}300" } else { "lane_runner.py" };
            wait_until("the lane to run", || children_of(child.id()).iter().any(|c| c.contains(runs)).then_some(()));
            assert!(std::fs::read_dir(tmp.path()).unwrap().count() > 0, "{lane}, {check}");
            world::signal(child.id(), signal);
            let o = child.wait_with_output().unwrap();
            assert_eq!(o.status.code(), Some(130), "{lane}, {check}: {}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "{lane}, {check}: the temporary folder is empty");
        }
    }
}

/// The command lines of the processes `pid` started.
fn children_of(pid: u32) -> Vec<String> {
    let stats = std::fs::read_dir("/proc").unwrap().filter_map(|e| Some((e.ok()?.path(), pid)));
    stats
        .filter_map(|(dir, pid)| {
            let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
            let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse::<u32>().ok()?;
            (parent == pid).then(|| std::fs::read_to_string(dir.join("cmdline")).ok())?
        })
        .collect()
}

#[test]
fn a_missing_or_old_python_is_refused() {
    let dir = TempDir::new("check-lane");
    let (none, old) = (dir.path().join("none"), dir.path().join("old"));
    std::fs::create_dir(&none).unwrap();
    std::fs::create_dir(&old).unwrap();
    // Written by another process: a write handle of this one could leak into a child that a
    // parallel test starts, and the stub would be "text file busy".
    let write = "printf '#!/bin/sh\\necho 3.8.19\\n' > python3 && chmod 755 python3";
    assert!(Command::new("sh").current_dir(&old).args(["-c", write]).status().unwrap().success());
    let lanes = fixture("lanes");
    let (code, out, err) = check(&lanes, "direct.py", Some(&none));
    assert_eq!((code, out.as_str()), (2, ""));
    assert_eq!(err, "error: lane scripts need Python 3.9 or later: python3 not found on PATH\n");
    let (code, out, err) = check(&lanes, "direct.py", Some(&old));
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.starts_with("error: lane scripts need Python 3.9 or later: ") && err.ends_with("is Python 3.8.19\n"), "{err}");
}
