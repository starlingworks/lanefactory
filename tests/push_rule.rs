//! The push rule of a Claude session (D87): real git with the variables of `claude::env`, on
//! temporary repositories. A push out of the target repository, or to a network address from
//! any other, is refused by git itself; a command that only holds the word goes through. No
//! real remote is contacted: bare repositories in the temp folder, `host.invalid`, and a fake
//! ssh command. That the pattern `Bash(git push*)` refuses what the model types is the
//! runtime's work and is only checked with a real session.

mod common;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::world::{World, call, finished, initialize, stderr};
use common::*;
use lanefactory::event::StepOpened;
use lanefactory::gate::gate_environment;
use lanefactory::launch::{BuildEnv, build_spec};
use lanefactory::repo::Repo;
use lanefactory::runtime::RuntimeId;
use lanefactory::work::{BlockType, RunsAs, Work};
use serde_json::json;

type Env = BTreeMap<String, OsString>;

/// A target repository with a linked worktree, the bare repository `bare.git` as its `origin`,
/// a home folder whose git configuration stands for the user's, and a session's launch files.
struct Bench {
    tmp: TempDir,
    repo: PathBuf,
    worktree: PathBuf,
    /// The session's environment.
    guarded: Env,
    /// The same without the `GIT_CONFIG_*` variables, to show that a command would push.
    free: Env,
}

impl Bench {
    fn new(tag: &str) -> Self {
        Self::with(tag, "repo", &[])
    }

    /// The target repository is in the folder `name`; `file` are the environment file's
    /// variables.
    fn with(tag: &str, name: &str, file: &[(&str, &str)]) -> Self {
        let tmp = TempDir::new(tag);
        let root = tmp.path().canonicalize().unwrap();
        let (repo, worktree, step) = (root.join(name), root.join("worktrees").join(ID), root.join("step"));
        for d in [&repo, &root.join("home"), &step] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&root, &["init", "-q", "--bare", "bare.git"]);
        git(&repo, &["init", "-q", "-b", "main"]);
        commit_file(&repo, "README", "base\n");
        git(&repo, &["remote", "add", "origin", root.join("bare.git").to_str().unwrap()]);
        git(&repo, &["worktree", "add", "-q", "-b", "work", worktree.to_str().unwrap()]);

        let env = build_env(&root, &worktree, file);
        let mut input = build_spec(&env, &opened()).unwrap().input;
        input.step_dir = step;
        input.git_dirs = Repo::discover(&repo).unwrap().git_dirs(&worktree).unwrap();
        let launch = RuntimeId::ClaudeCode.launch(&input, |k| driver(&root, k));
        for (path, bytes) in &launch.files {
            std::fs::write(path, bytes).unwrap();
        }
        let guarded = launch.env;
        let free = guarded.iter().filter(|(k, _)| !k.starts_with("GIT_CONFIG_")).map(|(k, v)| (k.clone(), v.clone())).collect();
        let b = Bench { tmp, repo, worktree, guarded, free };
        b.user_config("");
        b
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(rel)
    }

    /// The user's own git configuration: an identity, `push.default` and `extra`.
    fn user_config(&self, extra: &str) {
        let text = format!("[user]\n\tname = u\n\temail = u@localhost\n[push]\n\tdefault = current\n{extra}");
        std::fs::write(self.path("home/.gitconfig"), text).unwrap();
    }

    /// `script` run by `sh -e` in `cwd` with exactly `env`; `$TOP` is the temp folder.
    fn sh(&self, env: &Env, cwd: &Path, script: &str) -> Output {
        let mut c = Command::new("sh");
        c.args(["-ec", script]).current_dir(cwd).stdin(Stdio::null());
        c.env_clear().envs(env).env("TOP", self.path("")).output().unwrap()
    }

    fn passes(&self, cwd: &Path, script: &str) -> String {
        let out = self.sh(&self.guarded, cwd, script);
        assert!(out.status.success(), "{script}: {}", stderr(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    /// The refs of the bare repository `name`.
    fn refs(&self, name: &str) -> String {
        git(&self.path(name), &["for-each-ref"])
    }

    /// `script` fails with `why` and leaves the empty `bare.git` empty; without the guard the
    /// same command pushes to it.
    fn refused(&self, cwd: &Path, script: &str, why: &str) {
        let out = self.sh(&self.guarded, cwd, script);
        assert!(!out.status.success(), "{script}");
        assert!(stderr(&out).contains(why), "{script}: {}", stderr(&out));
        assert_eq!(self.refs("bare.git"), "", "{script}");
        let out = self.sh(&self.free, cwd, script);
        assert!(out.status.success(), "unguarded {script}: {}", stderr(&out));
        assert_ne!(self.refs("bare.git"), "", "unguarded {script}");
        for name in git(&self.path("bare.git"), &["for-each-ref", "--format=%(refname)"]).lines() {
            git(&self.path("bare.git"), &["update-ref", "-d", name]);
        }
    }

    /// A clone of a second bare repository, `other.git`, at `clone`; not the target repository.
    fn clone(&self) -> PathBuf {
        git(&self.path(""), &["init", "-q", "--bare", "-b", "main", "other.git"]);
        git(&self.path(""), &["clone", "-q", "other.git", "clone"]);
        commit_file(&self.path("clone"), "README", "other\n");
        self.path("clone")
    }
}

/// The driver's environment: a real `PATH` and the bench's home folder.
fn driver(root: &Path, k: &str) -> Option<OsString> {
    match k {
        "PATH" => std::env::var_os("PATH"),
        "HOME" => Some(root.join("home").into()),
        _ => None,
    }
}

fn build_env(root: &Path, worktree: &Path, file: &[(&str, &str)]) -> BuildEnv {
    let file = file.iter().copied().chain([("GIT_CONFIG_NOSYSTEM", "1")]);
    BuildEnv::for_tests(root, ID, worktree, "/nonexistent", "/nonexistent").with_definition("worker", "d").with_env_extra(file)
}

fn opened() -> StepOpened {
    StepOpened {
        n: 2,
        block: "implement".into(),
        kind: BlockType::Change,
        op: Work::Change,
        attempt: 1,
        use_n: 1,
        try_n: 1,
        args_sha256: "a".into(),
        token: "t".into(),
        dir: "steps/02-implement-a1".into(),
        runs_as: RunsAs::Session,
        repair_of: None,
        reviewers: vec![],
        ending: None,
        line: None,
    }
}

const NOT_ALLOWED: &str = "transport 'file' not allowed";

#[test]
fn commands_that_only_hold_the_word_push_pass() {
    let b = Bench::new("push-word");
    let hook = b.repo.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\necho ran >> '{}'\n", b.path("hook.out").display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    b.passes(&b.worktree, "echo a > a.txt; git add a.txt; git commit -q -m 'Explain git push and the push rule'");
    b.passes(&b.worktree, "echo b > push.rs; git add push.rs; git commit -q -m 'Add a file'");
    b.passes(
        &b.worktree,
        "cat > list.rs <<'END'\nfn f(v: &mut Vec<u8>) { v.push(1); }\nEND\ngit add list.rs\ngit commit -q -F - <<'END'\nCall v.push(1)\n\ngit push is not run\nEND",
    );
    assert_eq!(std::fs::read_to_string(b.path("hook.out")).unwrap(), "ran\nran\nran\n", "the repository's own hook");
    b.passes(&b.worktree, "echo c >> a.txt; git stash push -q -m 'push it'; git stash pop -q; git checkout -q a.txt");
    assert_eq!(b.passes(&b.worktree, "git log --format=%s --grep=push").lines().count(), 2);
    commit_file(&b.repo, "main.txt", "main\n");
    b.passes(&b.worktree, "git rebase -q main; git gc -q; git fsck");
    assert_eq!(b.passes(&b.worktree, "git log --format=%s main..").lines().count(), 3);
}

#[test]
fn every_push_out_of_the_target_repository_is_refused() {
    let b = Bench::new("push-target");
    let top = b.path("");
    git(&b.repo, &["remote", "add", "split", "https://host.invalid/x.git"]);
    git(&b.repo, &["config", "remote.split.pushurl", b.path("bare.git").to_str().unwrap()]);
    std::fs::write(b.path("release.sh"), "set -e\ncd \"$1\"\ngit push -q origin HEAD:refs/heads/scripted\n").unwrap();
    std::os::unix::fs::symlink(&b.worktree, b.path("link")).unwrap();
    b.clone();
    git(&b.path("clone"), &["push", "-q", "origin", "main"]);
    git(&b.worktree, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", b.path("other.git").to_str().unwrap(), "sub"]);
    let worktree = b.worktree.display().to_string();

    // A user who allows the transport by name does not open it again.
    for user in ["", "[protocol \"file\"]\n\tallow = always\n"] {
        b.user_config(user);
        for (cwd, script) in [
            (&b.worktree, "git push"),
            (&b.worktree, "git push origin HEAD:refs/heads/x"),
            (&b.worktree, "git push \"file://$TOP/bare.git\" HEAD"),
            (&b.worktree, "git push --no-verify"),
            (&b.worktree, "git -c push.default=current push"),
            (&b.worktree, "git push split HEAD"),
            (&b.worktree, "git send-pack \"$TOP/bare.git\" HEAD:refs/heads/x"),
            (&b.worktree, "sh \"$TOP/release.sh\" ."),
            (&top, &format!("git -C '{worktree}' push")),
            (&top, &format!("cd '{worktree}' && git push")),
            (&top, "cd link && git push"),
            (&b.repo, "git push"),
            (&b.worktree, "cd sub && git push \"$TOP/bare.git\" HEAD"),
        ] {
            b.refused(cwd, script, NOT_ALLOWED);
        }
    }
}

/// What a test of the target repository may do with repositories of its own.
const OWN_REPOSITORIES: &str = "
git init -q --bare \"$OUT/own.git\"
git clone -q \"$OUT/own.git\" \"$OUT/own\" 2> /dev/null
git init -q inner
for r in \"$OUT/own\" inner; do
    git -C \"$r\" -c user.name=t -c user.email=t@localhost commit -q --allow-empty -m one
    git -C \"$r\" push -q \"$OUT/own.git\" HEAD:refs/heads/$(basename \"$r\")
done
rm -rf inner
";

#[test]
fn repositories_of_a_test_push_to_each_other() {
    let b = Bench::new("push-own");
    std::fs::create_dir(b.path("out")).unwrap();
    std::fs::write(b.path("own.sh"), format!("set -e\nOUT=$TOP/out\n{OWN_REPOSITORIES}")).unwrap();
    b.passes(&b.worktree, "sh \"$TOP/own.sh\"");
    let refs = b.refs("out/own.git");
    assert!(refs.contains("refs/heads/own") && refs.contains("refs/heads/inner"), "{refs}");
}

#[test]
fn another_clone_cannot_push_to_a_network_address() {
    let b = Bench::new("push-clone");
    let clone = b.clone();
    let bare = b.path("bare.git").display().to_string();
    // Says that it ran, then runs the command git asks for on the "host".
    let ssh = b.path("fake-ssh");
    std::fs::write(&ssh, format!("#!/bin/sh\necho ran >> '{}'\nfor last; do :; done\nexec sh -c \"$last\"\n", b.path("ssh.out").display())).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let user = format!("[core]\n\tsshCommand = {}\n[ssh]\n\tvariant = ssh\n", ssh.display());
    b.user_config(&user);

    for url in ["https://host.invalid/x.git", "http://host.invalid/x.git", "ssh://host.invalid/x.git", "git://host.invalid/x.git", "git@host.invalid:x.git"] {
        let out = b.sh(&b.guarded, &clone, &format!("git remote add net {url}; git push net HEAD"));
        assert!(!out.status.success() && stderr(&out).contains("lanefactory-push-refused"), "{url}: {}", stderr(&out));
        git(&clone, &["remote", "remove", "net"]);
    }

    // The control run of `refused` starts the fake, so the marker goes after each.
    let ssh_refused = |script: &str| {
        let out = b.sh(&b.guarded, &clone, script);
        assert!(!out.status.success() && !b.path("ssh.out").exists(), "{script}: {}", stderr(&out));
        b.refused(&clone, script, "transport 'ssh' not allowed");
        assert!(b.path("ssh.out").exists(), "unguarded {script}");
        std::fs::remove_file(b.path("ssh.out")).unwrap();
    };
    git(&clone, &["remote", "add", "alias", &format!("some-host:{bare}")]);
    git(&clone, &["remote", "add", "split", "https://host.invalid/x.git"]);
    git(&clone, &["config", "remote.split.pushurl", &format!("some-host:{bare}")]);
    ssh_refused("git push alias HEAD");
    ssh_refused("git push split HEAD");
    ssh_refused(&format!("git push some-host:{bare} HEAD"));
    ssh_refused(&format!("git send-pack some-host:{bare} HEAD:refs/heads/x"));
    // A longer `pushInsteadOf` of the user's wins over ours, and then ends at ssh.
    b.user_config(&format!("{user}[url \"some-host:{bare}\"]\n\tpushInsteadOf = https://host.invalid/y.git\n"));
    ssh_refused("git push https://host.invalid/y.git HEAD");
}

#[test]
fn another_clone_may_fetch_over_https() {
    let b = Bench::new("push-fetch");
    let out = b.sh(&b.guarded, &b.clone(), "git fetch https://host.invalid/x.git");
    let said = stderr(&out);
    assert!(!out.status.success() && said.contains("host.invalid"), "it got as far as the host name: {said}");
    assert!(!said.contains("not allowed") && !said.contains("push-refused"), "{said}");
    // In the target repository it is refused, which is the price of the rule.
    let said = stderr(&b.sh(&b.guarded, &b.worktree, "git fetch https://host.invalid/x.git"));
    assert!(said.contains("transport 'https' not allowed"), "{said}");
}

#[test]
fn the_rule_holds_for_a_path_with_pattern_characters() {
    let b = Bench::with("push-glob", r"r[1]*?\x", &[]);
    b.refused(&b.worktree, "git push", NOT_ALLOWED);
    b.refused(&b.repo, "git push", NOT_ALLOWED);
}

#[test]
fn git_settings_of_the_environment_file_stay() {
    let file = [
        ("GIT_CONFIG_COUNT", "2"),
        ("GIT_CONFIG_KEY_0", "user.name"),
        ("GIT_CONFIG_VALUE_0", "from the file"),
        ("GIT_CONFIG_KEY_1", "protocol.file.allow"),
        ("GIT_CONFIG_VALUE_1", "always"),
    ];
    let b = Bench::with("push-env-file", "repo", &file);
    assert_eq!(b.guarded["GIT_CONFIG_COUNT"], "5");
    assert_eq!(b.passes(&b.worktree, "git config user.name"), "from the file\n");
    b.refused(&b.worktree, "git push", NOT_ALLOWED);
}

#[test]
fn gates_and_codex_sessions_do_not_get_the_variables() {
    let root = Path::new("/state");
    let mut env = build_env(root, &root.join("worktree"), &[]);
    env.git_dirs = vec!["/repo/.git".into()];
    let input = build_spec(&env, &opened()).unwrap().input;
    let has = |keys: Vec<String>| keys.iter().any(|k| k == "GIT_CONFIG_COUNT" || k.starts_with("GIT_CONFIG_KEY_"));
    let keys = |r: RuntimeId| r.launch(&input, |k| driver(root, k)).env.into_keys().collect();
    assert!(has(keys(RuntimeId::ClaudeCode)));
    assert!(!has(keys(RuntimeId::Codex)));
    let gate = gate_environment([], &env.gate_env("verify", "c", "b", &[]));
    assert!(!has(gate.into_keys().map(|k| k.into_string().unwrap()).collect()));
}

#[test]
fn a_build_refuses_its_sessions_push_and_not_its_gates() {
    let gate = |w: &World| w.path("gate.sh").display().to_string();
    let w = World::new("push-e2e", "");
    w.commit_tests(&format!("[[tests]]\nrun = [\"sh\", \"{}\"]\n", gate(&w)));
    let out = w.path("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(gate(&w), format!("set -e\nOUT='{}'\nenv > \"$OUT/gate.env\"\n{OWN_REPOSITORIES}", out.display())).unwrap();
    git(&out, &["init", "-q", "--bare", "bare.git"]);
    git(&w.repo(), &["remote", "add", "origin", out.join("bare.git").to_str().unwrap()]);

    let mut session = initialize();
    session.push(call(1, "brief", json!({})));
    session.push(
        "!echo a >> retry.txt && git add retry.txt && git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m 'git push is not run'"
            .into(),
    );
    session.push(format!("!git -C . push origin HEAD 2> '{0}/push.err'; echo $? > '{0}/push.exit'", out.display()));
    session.push(call(2, "result", json!({"status": "ok", "summary": "done", "commit": "@HEAD@"})));
    w.script("default", &session);
    let (_, line) = finished(&w.run(&["start-build", "Append a line", "--json"]), 0);
    assert_eq!(line["outcome"], "pass", "{line}");

    let read = |n: &str| std::fs::read_to_string(out.join(n)).unwrap();
    assert!(read("push.err").contains(NOT_ALLOWED), "{}", read("push.err"));
    assert_ne!(read("push.exit").trim(), "0");
    assert_eq!(git(&out.join("bare.git"), &["for-each-ref"]), "");
    assert!(!read("gate.env").contains("GIT_CONFIG_"));
    assert!(git(&out.join("own.git"), &["for-each-ref"]).contains("refs/heads/inner"));
}
