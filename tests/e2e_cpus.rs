//! The CPU priority and the CPUs of what a build starts, end to end with the fake runtime: a
//! test command, a session, the environment file's run and a grandchild of each that left with
//! `setsid`; the same after `resume-build`; the variables they get; and the priority of the
//! commands themselves. What is expected comes from this process's own CPUs and nice value, so
//! no machine and no load is assumed.
#![cfg(target_os = "linux")]

mod common;

use std::io::Read;
use std::process::{Command, Stdio};

use common::world::*;
use serde_json::json;

/// `sh probe.sh FILE` writes its nice value and allowed CPUs to FILE and its environment to
/// FILE.env, after a grandchild in a session of its own wrote the same to FILE.away.
const PROBE: &str = "if [ \"$2\" != away ]; then setsid sh \"$0\" \"$1.away\" away; fi\n\
    { nice; sed -n 's/^Cpus_allowed_list:[[:space:]]*//p' /proc/self/status; } > \"$1\"\n\
    env > \"$1.env\"\nexit 0\n";

/// The number of CPUs in a list such as `0-3,8`.
fn count(list: &str) -> usize {
    let one = |part: &str| {
        let n = |s: &str| s.trim().parse::<usize>().unwrap();
        part.split_once('-').map_or(1, |(a, b)| n(b) - n(a) + 1)
    };
    list.split(',').map(one).sum()
}

/// The number of CPUs this process may use.
fn own_cpus() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    count(status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).unwrap())
}

/// The nice value of `pid`, also of one that has exited and is not reaped.
fn nice_of(pid: u32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // Field 19; field 3 is the first after the name.
    stat.rsplit_once(')').unwrap().1.split_whitespace().nth(16).unwrap().parse().unwrap()
}

/// A world whose test command, sessions and environment file run the probe; `keys` are lines of
/// the profile, `vars` of the environment file.
fn world(tag: &str, keys: &str, vars: &str) -> World {
    let w = World::new(tag, "[[tests]]\nrun = [\"true\"]\n");
    std::fs::write(w.path("probe.sh"), PROBE).unwrap();
    profile(&w, keys);
    w.write_env_file("env.sh", &format!("{vars}sh '{}' '{}'\n", w.path("probe.sh").display(), w.path("file").display()));
    w.script("default", &probing(&w, ok_session()));
    w
}

fn profile(w: &World, keys: &str) {
    let (probe, out) = (w.path("probe.sh"), w.path("test"));
    let tests = format!("[[tests]]\nrun = [\"sh\", \"{}\", \"{}\"]\n", probe.display(), out.display());
    w.commit_profile(&format!("{keys}env_file = \"{}\"\n{tests}", w.path("env.sh").display()));
}

/// `session` with the probe before its last line, the call of `result`.
fn probing(w: &World, mut session: Vec<String>) -> Vec<String> {
    let line = format!("!sh '{}' '{}'", w.path("probe.sh").display(), w.path("session").display());
    session.insert(session.len() - 1, line);
    session
}

/// Each process of `who` and its grandchild ran at nice 19 on `cpus` CPUs; their files are gone after.
fn ran_on(w: &World, who: &[&str], cpus: usize) {
    for name in who.iter().flat_map(|n| [n.to_string(), format!("{n}.away")]) {
        let text = std::fs::read_to_string(w.path(&name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (nice, list) = text.trim().split_once('\n').unwrap_or_else(|| panic!("{name}: {text}"));
        assert_eq!((nice, count(list)), ("19", cpus), "{name}: {text}");
        std::fs::remove_file(w.path(&name)).unwrap();
    }
}

/// The values of the four variables in the environment `who` recorded.
fn servers(w: &World, who: &str) -> [String; 4] {
    let env = std::fs::read_to_string(w.path(&format!("{who}.env"))).unwrap();
    ["MSBUILDDISABLENODEREUSE", "UseSharedCompilation", "GRADLE_OPTS", "PYTEST_XDIST_AUTO_NUM_WORKERS"]
        .map(|k| env.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or_else(|| panic!("{who}: no {k}")).to_string())
}

const ALL: [&str; 3] = ["file", "session", "test"];

#[test]
fn a_build_runs_at_nice_19_on_at_most_8_cpus() {
    let w = world("e2e-cpus", "", "");
    let o = w.cmd(&w.repo(), &["start-build", "Add retry", "--json"]).env("GRADLE_OPTS", "-Xmx1g").output().unwrap();
    finished(&o, 0);
    assert!(!stderr(&o).contains("warning"), "{}", stderr(&o));
    let cpus = own_cpus().min(8);
    ran_on(&w, &ALL, cpus);
    for who in ALL {
        assert_eq!(servers(&w, who), ["1", "false", "-Xmx1g -Dorg.gradle.daemon=false", &cpus.to_string()], "{who}");
        let env = std::fs::read_to_string(w.path(&format!("{who}.env"))).unwrap();
        for name in ["MAKEFLAGS=", "CARGO_BUILD_JOBS=", "DOTNET_PROCESSOR_COUNT="] {
            assert!(!env.lines().any(|l| l.starts_with(name)), "{who}: {name}");
        }
    }
}

/// The number is the build's: a resume keeps it when the repository's profile has another.
#[test]
fn max_cpus_holds_after_a_resume_and_the_environment_files_values_win() {
    let vars = "export UseSharedCompilation=true\nexport GRADLE_OPTS=-Xmx2g\n";
    let w = world("e2e-cpus-one", "max_cpus = 1\n", vars);
    let mut asks = initialize();
    asks.push(call(1, "brief", json!({})));
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": "Which file?"})));
    w.script("default", &probing(&w, asks));
    let (id, _) = finished(&w.run(&["start-build", "Add retry", "--json"]), 3);
    ran_on(&w, &["file", "session"], 1);
    assert!(!w.path("test").exists());

    profile(&w, "max_cpus = 2\n");
    w.script("default", &probing(&w, ok_session()));
    let o = w.run(&["resume-build", &id, "--answer", "retry.txt", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    ran_on(&w, &ALL, 1);
    for who in ["session", "test"] {
        assert_eq!(servers(&w, who), ["1", "true", "-Xmx2g", "1"], "{who}");
    }
}

#[test]
fn a_max_cpus_that_is_no_count_refuses_the_start() {
    let w = world("e2e-cpus-refused", "max_cpus = 0\n", "");
    let o = w.run(&["start-build", "Add retry"]);
    assert_eq!(o.status.code(), Some(2), "{}", stderr(&o));
    assert!(stderr(&o).contains("`max_cpus` = 0 is out of range (at least 1)"), "{}", stderr(&o));
    assert_eq!(w.build_dirs(), Vec::<String>::new());
}

/// Only the commands that run a build lower their own priority.
#[test]
fn the_priority_of_the_commands_themselves() {
    let w = world("e2e-cpus-nice", "", "");
    let ends_at = |args: &[&str]| {
        let mut child = quiet(w.cmd(&w.repo(), args)).spawn().unwrap();
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let nice = nice_of(child.id());
        assert!(child.wait().unwrap().success(), "{args:?}: {out}");
        nice
    };
    assert_eq!(ends_at(&["start-build", "Add retry"]), 19);
    let id = w.only_build();
    let own = nice_of(std::process::id());
    assert_eq!(ends_at(&["show-build", &id]), own);
}

fn quiet(mut c: Command) -> Command {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    c
}
