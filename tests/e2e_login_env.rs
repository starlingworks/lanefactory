//! Who gets Claude's login variables of the environment file (D98): every Claude Code session,
//! and no Codex session or login check, test command, merge test, `lane.run` command, git call
//! of the tool or shell that sources the file. Real builds on the fake runtimes, with an
//! invented login.

mod common;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::commit_file;
use common::world::*;
use serde_json::Value;

const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const KEY: &str = "ANTHROPIC_API_KEY";
const TOKEN_VALUE: &str = "lf-invented-login-0001";
const KEY_VALUE: &str = "lf-invented-login-0002";

/// The environment file's lines that set both logins and one other variable, and have the fake
/// runtimes write their environment to `rec/env`.
fn logins(w: &World) -> String {
    format!("{}export {TOKEN}={TOKEN_VALUE}\nexport {KEY}={KEY_VALUE}\n", other(w))
}

fn other(w: &World) -> String {
    std::fs::create_dir_all(w.path("rec")).unwrap();
    format!("export FAKE_RECORD=\"{}\"\nexport LF_OTHER=other\n", w.path("rec").display())
}

/// `[[tests]]` whose command writes its environment to `<block>.env`.
fn tests(w: &World) -> String {
    let script = w.path("env-test.sh");
    std::fs::write(&script, format!("env > '{}'/\"$LANEFACTORY_BLOCK.env\"\n", w.tmp.path().display())).unwrap();
    format!("[[tests]]\nrun = [\"sh\", \"{}\"]\n", script.display())
}

/// The variables in the output of `env` at `file`.
fn vars(file: &Path) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// The process of `file` got both logins.
fn has_logins(file: &Path) {
    let v = vars(file);
    assert_eq!((v[TOKEN].as_str(), v[KEY].as_str(), v["LF_OTHER"].as_str()), (TOKEN_VALUE, KEY_VALUE, "other"));
}

/// The process of `file` got the file's other variable and neither login.
fn has_no_login(file: &Path) {
    let v = vars(file);
    assert_eq!(v.get("LF_OTHER").map(String::as_str), Some("other"), "{}", file.display());
    assert!(!v.contains_key(TOKEN) && !v.contains_key(KEY), "{}", file.display());
}

/// Whether the session folder `dir` lists the logins in its `argv.json`: both or neither.
fn listed(w: &World, id: &str, dir: &str) -> bool {
    let v: Value = serde_json::from_slice(&std::fs::read(w.build(id).join("steps").join(dir).join("argv.json")).unwrap()).unwrap();
    let has = |k: &str| v["env"].as_array().unwrap().iter().any(|n| n == k);
    assert!(has("LF_OTHER"), "{v}");
    assert_eq!(has(TOKEN), has(KEY), "{v}");
    has(TOKEN)
}

/// Neither value is in the output or in a file under the state root.
fn no_value(w: &World, o: &Output) {
    let holds = |b: &[u8]| [TOKEN_VALUE, KEY_VALUE].iter().any(|v| b.windows(v.len()).any(|x| x == v.as_bytes()));
    assert!(!holds(&o.stdout) && !holds(&o.stderr));
    let (mut dirs, mut files) = (vec![w.root()], 0);
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let kind = e.file_type().unwrap();
            if kind.is_dir() {
                dirs.push(e.path());
            } else if kind.is_file() {
                files += 1;
                assert!(!holds(&std::fs::read(e.path()).unwrap()), "{}", e.path().display());
            }
        }
    }
    assert!(files > 10, "{files} files checked");
}

fn machine_config(w: &World, env_file: &str) {
    let cfg = w.path("home/.config/lanefactory/config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(cfg, format!("env_file = \"{}\"\n", w.path(env_file).display())).unwrap();
}

const START: [&str; 3] = ["start-build", "Add retry", "--json"];

/// Set by the repository's file, by the machine's, and one name by each.
#[test]
fn a_claude_session_gets_the_logins_and_a_test_command_does_not() {
    in_parallel(&["profile", "machine", "both"], |from| {
        let w = World::new(&format!("login-{from}"), "");
        // A selected entry beside the full one.
        let report = r#"{"gate_schema": 1, "verdict": "pass", "tests": 1, "summary": "s", "findings": []}"#;
        let selected = w.path("selected.sh");
        std::fs::write(&selected, format!("env > '{}'\nprintf '%s' '{report}' > \"$LANEFACTORY_GATE_OUT\"\n", w.path("selected.env").display())).unwrap();
        w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"{}\"]\nevidence = \"selected\"\n{}", selected.display(), tests(&w)));
        match *from {
            "profile" => w.write_env_file("env.sh", &logins(&w)),
            "machine" => {
                w.write_env_file("env.sh", "export LF_OTHER=of-the-profile\n");
                w.write_env_file("machine.sh", &logins(&w));
                machine_config(&w, "machine.sh");
            }
            _ => {
                w.write_env_file("env.sh", &format!("export {KEY}={KEY_VALUE}\n"));
                std::fs::write(w.path("machine.sh"), format!("{}export {TOKEN}={TOKEN_VALUE}\n. '{}'\n", other(&w), w.path("env.sh").display())).unwrap();
                machine_config(&w, "machine.sh");
            }
        }
        w.script("default", &ok_session());
        let o = w.run(&START);
        let (id, v) = finished(&o, 0);
        assert_eq!(v["outcome"], "pass", "{from}");
        has_logins(&w.path("rec/env"));
        assert!(listed(&w, &id, "02-implement-a1"), "{from}");
        has_no_login(&w.path("verify.env"));
        has_no_login(&w.path("selected.env"));
        no_value(&w, &o);
    });
}

#[test]
fn a_codex_session_and_its_login_check_do_not_get_them() {
    let w = World::new("login-codex", "");
    w.commit_tests(&format!("{}[classes.worker]\nruntime = \"codex\"\n", tests(&w)));
    w.write_env_file("env.sh", &logins(&w));
    w.codex(true);
    let exe = w.path("bin/codex");
    let text = std::fs::read_to_string(&exe).unwrap();
    let noting = format!("#!/bin/sh\n[ \"$1\" = login ] && env > '{}'\n", w.path("check.env").display());
    std::fs::write(&exe, text.replacen("#!/bin/sh\n", &noting, 1)).unwrap();
    w.script("default", &ok_session());
    let o = w.run(&START);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    let args = std::fs::read_to_string(w.path("rec/args")).unwrap();
    assert_eq!(args.lines().next(), Some("exec"), "the record is the Codex session's: {args}");
    has_no_login(&w.path("rec/env"));
    has_no_login(&w.path("check.env"));
    has_no_login(&w.path("verify.env"));
    assert!(!listed(&w, &id, "02-implement-a1"));
    no_value(&w, &o);
}

#[test]
fn of_two_reviewers_only_the_one_on_claude_code_gets_them() {
    let w = World::new("login-reviewers", "");
    let reviewers = "[[reviewers]]\nname = \"claude\"\n\n[[reviewers]]\nname = \"codex\"\nruntime = \"codex\"\n";
    w.commit_tests(&format!("{}{reviewers}", tests(&w)));
    w.write_env_file("env.sh", &logins(&w));
    w.codex(true);
    w.sessions_of("design", &design_session());
    w.reviews_accept();
    w.script("default", &ok_session());
    let o = w.run(&["start-build", "Add retry", "--lane", "feature", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!(v["review"], "ok");
    assert!(listed(&w, &id, "02-design-a1") && listed(&w, &id, "03-implement-a1"));
    assert!(listed(&w, &id, "05-review-a1/claude"));
    assert!(!listed(&w, &id, "05-review-a1/codex"));
    no_value(&w, &o);
}

#[test]
fn a_resumed_build_gives_them_to_the_same_processes() {
    let w = World::new("login-resume", "");
    w.commit_tests(&tests(&w));
    w.write_env_file("env.sh", &logins(&w));
    // Two sessions without a result stop the build.
    w.script("default", &initialize());
    let (id, v) = finished(&w.run(&START), 1);
    assert_eq!(v["outcome"], Value::Null);
    std::fs::remove_file(w.path("rec/env")).unwrap();
    assert!(!w.path("verify.env").exists());
    w.script("default", &ok_session());
    let o = w.run(&["resume-build", &id, "--json"]);
    let (_, v) = finished(&o, 0);
    assert_eq!(v["outcome"], "pass");
    has_logins(&w.path("rec/env"));
    has_no_login(&w.path("verify.env"));
    no_value(&w, &o);
}

#[test]
fn a_command_of_a_lane_and_a_merge_test_do_not_get_them() {
    let w = World::merging("login-merge", "[[tests]]\nrun = [\"true\"]\n");
    let profile = format!("schema = 1\nmerge_tests = true\nenv_file = \"{}\"\n{}", w.path("env.sh").display(), tests(&w));
    commit_file(&w.repo(), ".lanefactory/profile.toml", &profile);
    w.write_env_file("env.sh", &logins(&w));
    w.script("default", &session_with(&[move_target(&w, "other.txt", "theirs")]));
    let run = format!("lane.run('note', ['sh', '-c', \"env > '{}'\"])", w.path("run.env").display());
    let lane = w.lane("noting.py", &format!("def main(lane):\n    {run}\n    lane.change()\n    lane.check()\n    lane.finish(review=False)\n"));
    let o = w.run(&["start-build", "Add retry", "--lane", &lane, "--json"]);
    let (_, v) = finished(&o, 0);
    assert_eq!(v["merge"], "merged-rebased", "{v}");
    has_logins(&w.path("rec/env"));
    for file in ["run.env", "verify.env", "merge.env"] {
        has_no_login(&w.path(file));
    }
    no_value(&w, &o);
}

/// `lanefactory` itself is started with a login in its environment. The shell of the
/// environment file sees none, in either sourcing and on a resume; no git call of the tool has
/// one, those of the MCP server in a Claude Code session included.
#[test]
fn neither_the_sourcing_shell_nor_git_sees_a_login() {
    let w = World::new("login-git", "[[tests]]\nrun = [\"true\"]\n");
    let marks = w.path("sourced");
    let set = format!("${{{TOKEN}+x}}${{{KEY}+x}}");
    // `LANG` keeps its value, so the file is sourced twice.
    let note = format!("if [ -n \"{set}\" ]; then echo set; else echo unset; fi >> '{}'\n", marks.display());
    w.write_env_file("env.sh", &format!("{note}{}", logins(&w)));

    // The tool's own calls start with `--no-optional-locks`; those of a session's shell do not.
    let real: PathBuf = std::env::split_paths(&clean_path()).map(|d| d.join("git")).find(|g| g.is_file()).unwrap();
    let calls = w.path("git-calls");
    let wrapper = w.path("git-bin/git");
    std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    let text = format!(
        "#!/bin/sh\nif [ \"$1\" = --no-optional-locks ]; then echo \"${{LANEFACTORY_TOKEN:+mcp}} login=[{set}]\" >> '{}'; fi\nexec '{}' \"$@\"\n",
        calls.display(),
        real.display()
    );
    std::fs::write(&wrapper, text).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(w.path("git-bin")).chain(std::env::split_paths(&clean_path()))).unwrap();
    let run = |args: &[&str]| {
        w.cmd(&w.repo(), args).env("PATH", &path).env("LANG", "C").env(TOKEN, "lf-invented-login-0003").env(KEY, "lf-invented-login-0004").output().unwrap()
    };

    w.script("default", &initialize());
    let (id, _) = finished(&run(&START), 1);
    let sourced = |n: usize| {
        let text = std::fs::read_to_string(&marks).unwrap();
        assert!(text.lines().count() >= n && text.lines().all(|l| l == "unset"), "{text}");
        text.lines().count()
    };
    let before = sourced(2);
    w.script("default", &ok_session());
    let o = run(&["resume-build", &id, "--json"]);
    assert_eq!(finished(&o, 0).1["outcome"], "pass");
    sourced(before + 2);
    // The file's login, not the one of the driver's environment.
    has_logins(&w.path("rec/env"));

    let text = std::fs::read_to_string(&calls).unwrap();
    assert!(text.lines().all(|l| l.ends_with(" login=[]")), "{text}");
    assert!(text.lines().any(|l| l.starts_with("mcp ")) && text.lines().any(|l| l.starts_with(' ')), "{text}");
    no_value(&w, &o);
}
