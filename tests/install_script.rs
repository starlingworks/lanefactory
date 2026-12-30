//! `scripts/install.sh`: versions side by side behind a link. The script runs from a small
//! repository in a temp folder, so its default target is there too, and a fake `cargo` "builds"
//! the binary under test with the content of `version.txt` appended: it runs, and every version
//! has another checksum. The real installed binary is never touched.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use common::world::*;
use common::{TempDir, commit_file, git};
use lanefactory::sha256;
use serde_json::{Value, json};

/// With `BARRIER` set it says that it runs and waits for the file `go` there.
const CARGO: &str = r#"#!/bin/sh
echo run >> "$CARGO_LOG"
if [ -n "$BARRIER" ]; then
    : > "$BARRIER/$(cat version.txt)"
    while [ ! -e "$BARRIER/go" ]; do sleep 0.02; done
fi
[ ! -e fail-build ] || exit 1
out=target/x86_64-unknown-linux-musl/release
mkdir -p "$out" && cat "$BINARY" version.txt > "$out/lanefactory" && chmod 755 "$out/lanefactory"
"#;

/// The folder an install works in: `checkout/` with the scripts, `bin/` with the installed name.
struct Site(PathBuf);

impl Site {
    fn new(dir: PathBuf) -> Self {
        let s = Site(dir);
        for d in ["checkout/scripts", "fakebin", "tmp"] {
            std::fs::create_dir_all(s.0.join(d)).unwrap();
        }
        s.program("cargo", CARGO);
        git(&s.checkout(), &["init", "-q", "-b", "main"]);
        for f in ["scripts/install.sh", "scripts/lib.sh"] {
            let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(f)).unwrap();
            commit_file(&s.checkout(), f, &text);
        }
        s
    }

    /// Puts program `name` first on the script's `PATH`. Another process writes it: a test that
    /// forks meanwhile cannot hold it open.
    fn program(&self, name: &str, text: &str) {
        let ok = Command::new("sh").args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh", text]).arg(self.0.join("fakebin").join(name)).status();
        assert!(ok.unwrap().success());
    }

    fn checkout(&self) -> PathBuf {
        self.0.join("checkout")
    }

    /// The installed name.
    fn file(&self) -> PathBuf {
        self.0.join("bin/lanefactory")
    }

    /// Commits the source of version `name`; the short commit.
    fn commit(&self, name: &str) -> String {
        commit_file(&self.checkout(), "version.txt", name)[..7].to_string()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut path = vec![self.0.join("fakebin")];
        path.extend(std::env::split_paths(&clean_path()));
        let mut c = Command::new("bash");
        c.arg(self.checkout().join("scripts/install.sh"))
            .args(args)
            .env_clear()
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", &self.0)
            .env("TMPDIR", self.0.join("tmp"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("CARGO_LOG", self.0.join("cargo.log"))
            .env("BINARY", env!("CARGO_BIN_EXE_lanefactory"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// Commits and installs version `name`; its file.
    fn install(&self, name: &str) -> PathBuf {
        let commit = self.commit(name);
        succeeds(&self.run(&[]));
        self.installed(&commit)
    }

    /// The version file the installed name leads to, which must be one of `commit`, whole, and
    /// named by `lanefactory.commit` too, with nothing temporary left.
    fn installed(&self, commit: &str) -> PathBuf {
        let sum = sha256::hex(&std::fs::read(self.file()).unwrap());
        let version = format!("{commit}-{}", &sum[..12]);
        let target = std::fs::read_link(self.file()).unwrap();
        assert_eq!(target, Path::new("lanefactory.versions").join(&version).join("lanefactory"));
        assert_eq!(self.commit_line(), format!("{commit} {sum}\n"));
        assert!(Command::new(self.file()).arg("--version").output().unwrap().status.success());
        self.nothing_temporary();
        self.file().canonicalize().unwrap()
    }

    fn commit_line(&self) -> String {
        std::fs::read_to_string(self.0.join("bin/lanefactory.commit")).unwrap()
    }

    fn versions(&self) -> Vec<String> {
        names(&self.0.join("bin/lanefactory.versions"))
    }

    fn nothing_temporary(&self) {
        let bin = self.0.join("bin");
        let mut all = names(&bin);
        for v in self.versions() {
            all.extend(names(&bin.join("lanefactory.versions").join(v)));
        }
        assert!(all.iter().all(|n| !n.contains(".new.")), "{all:?}");
        assert_eq!(names(&self.0.join("tmp")), [""; 0]);
    }

    fn cargo_runs(&self) -> usize {
        std::fs::read_to_string(self.0.join("cargo.log")).unwrap_or_default().lines().count()
    }
}

/// The names in `dir`, sorted; none when it does not exist.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

fn succeeds(o: &Output) {
    assert!(o.status.success(), "{}\n{}", stdout(o), stderr(o));
}

/// The name of the version `file` belongs to.
fn version_of(file: &Path) -> String {
    file.parent().unwrap().file_name().unwrap().to_str().unwrap().to_string()
}

fn exe_of(p: &Child) -> PathBuf {
    std::fs::read_link(format!("/proc/{}/exe", p.id())).unwrap()
}

/// An MCP server started as `file`, which runs until its stdin is closed.
fn server(file: &Path, dir: &Path) -> Child {
    let p = Command::new(file)
        .arg("mcp-server")
        .env("LANEFACTORY_HOME", dir)
        .env("LANEFACTORY_BUILD", common::ID)
        .env("LANEFACTORY_STEP", "02-implement-a1")
        .env("LANEFACTORY_TOKEN", "t")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(exe_of(&p), file.canonicalize().unwrap());
    p
}

fn stop(mut p: Child) {
    assert_eq!(p.try_wait().unwrap(), None, "it ran until now");
    drop(p.stdin.take());
    p.wait().unwrap();
}

/// The binary that the MCP configuration and the hook of each session step of build `id` name,
/// by step folder.
fn handed_on(w: &World, id: &str) -> Vec<(String, String)> {
    let steps = w.build(id).join("steps");
    let json = |f: PathBuf| -> Value { serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap() };
    let mut all = vec![];
    for step in names(&steps).into_iter().filter(|s| steps.join(s).join("mcp.json").exists()) {
        let exe = json(steps.join(&step).join("mcp.json"))["mcpServers"]["lane"]["command"].as_str().unwrap().to_string();
        let hook = json(steps.join(&step).join("agents.json")).to_string();
        assert!(hook.contains(&format!("'{exe}' hook-result")), "{hook}");
        all.push((step, exe));
    }
    all
}

fn from(steps: &[&str], exe: &Path) -> Vec<(String, String)> {
    steps.iter().map(|s| (s.to_string(), exe.to_str().unwrap().to_string())).collect()
}

/// `lanefactory ARGS` of world `w`, called by the installed name.
fn call_installed(w: &World, s: &Site, args: &[&str]) -> Command {
    let plain = w.cmd(&w.repo(), args);
    let mut c = Command::new(s.file());
    c.current_dir(w.repo()).args(args).env_clear().envs(plain.get_envs().filter_map(|(k, v)| Some((k, v?))));
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

const BUILD: &[&str] = &["start-build", "Add retry", "--lane", "direct", "--json"];

/// The build is at its first session when the second version arrives; its second session starts
/// after that.
#[test]
fn second_install_beside_a_running_build() {
    let w = World::new("install-beside", "[[tests]]\nrun = [\"sh\", \"-c\", \"grep -q implement-a2 retry.txt\"]\n");
    w.script("default", &ok_session());
    let release = w.path("release");
    w.write_env_file("env.sh", &format!("export FAKE_WAIT_FOR=\"{}\"\n", release.display()));
    let s = Site::new(w.path("site"));
    let first = s.install("1");

    let build = call_installed(&w, &s, BUILD).spawn().unwrap();
    let id = w.wait_for_build();
    wait_until("the first session", || w.log_now(&id).iter().any(|e| e["kind"] == "session.started").then_some(()));
    let bytes = std::fs::read(&first).unwrap();
    let second = s.install("2");
    assert_ne!(first, second);
    assert_eq!(exe_of(&build), first);
    assert_eq!(handed_on(&w, &id), from(&["02-implement-a1"], &first));

    std::fs::write(&release, "").unwrap();
    finished(&build.wait_with_output().unwrap(), 0);
    assert_eq!(handed_on(&w, &id), from(&["02-implement-a1", "04-implement-a2"], &first));
    assert!(std::fs::read(&first).unwrap() == bytes, "the first version's file changed");

    let (id, _) = finished(&call_installed(&w, &s, BUILD).output().unwrap(), 0);
    assert_eq!(handed_on(&w, &id), from(&["02-implement-a1", "04-implement-a2"], &second));
}

#[test]
fn a_resume_uses_the_newest_version() {
    let w = World::new("install-resume", "[[tests]]\nrun = [\"true\"]\n");
    let mut asks = initialize();
    asks.push(call(1, "brief", json!({})));
    asks.push(call(2, "result", json!({"status": "blocked", "summary": "stuck", "question": "Go on?"})));
    w.script("default", &asks);
    let s = Site::new(w.path("site"));
    let first = s.install("1");
    let (id, _) = finished(&call_installed(&w, &s, BUILD).output().unwrap(), 3);
    let second = s.install("2");
    w.script("default", &ok_session());
    finished(&call_installed(&w, &s, &["resume-build", &id, "--answer", "yes", "--json"]).output().unwrap(), 0);
    let exes: Vec<String> = handed_on(&w, &id).into_iter().map(|(_, exe)| exe).collect();
    assert_eq!(exes, [first.to_str().unwrap(), second.to_str().unwrap()]);
}

#[test]
fn switch_from_plain_file_refuses_while_in_use() {
    let tmp = TempDir::new("install-switch");
    let s = Site::new(tmp.path().join("site"));
    let commit = s.commit("1");
    std::fs::create_dir_all(s.0.join("bin")).unwrap();
    assert!(Command::new("cp").arg(env!("CARGO_BIN_EXE_lanefactory")).arg(s.file()).status().unwrap().success());
    let old = sha256::hex(&std::fs::read(s.file()).unwrap());
    std::fs::write(s.0.join("bin/lanefactory.commit"), format!("0ldc0de {old}\n")).unwrap();
    std::fs::write(s.0.join("bin/lanefactory.2026-01-02-abcdef0"), "kept").unwrap();
    let before = names(&s.0.join("bin"));

    let running = server(&s.file(), tmp.path());
    let o = s.run(&[]);
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    let said = stderr(&o);
    assert!(said.contains(&format!("(pid {})", running.id())) && said.contains("only once"), "{said}");
    assert!(s.file().symlink_metadata().unwrap().is_file());
    assert_eq!((names(&s.0.join("bin")), s.cargo_runs()), (before.clone(), 0));
    // Still a plain file: there is nothing to go back to yet.
    assert_eq!(s.run(&["--use", "0ldc0de"]).status.code(), Some(2));
    stop(running);

    succeeds(&s.run(&[]));
    s.installed(&commit);
    let kept = format!("0ldc0de-{}", &old[..12]);
    assert!(s.versions().contains(&kept), "{:?}", s.versions());
    let mut after = before;
    after.push("lanefactory.versions".into());
    assert_eq!(names(&s.0.join("bin")), after, "no other copy of the old binary");

    succeeds(&s.run(&["--use", &kept]));
    s.installed("0ldc0de");
}

/// A build that starts while the new version is copied is seen before the link moves.
#[test]
fn switch_looks_again_after_placing_the_versions() {
    let tmp = TempDir::new("install-switch-late");
    let s = Site::new(tmp.path().join("site"));
    let commit = s.commit("1");
    std::fs::create_dir_all(s.0.join("bin")).unwrap();
    assert!(Command::new("cp").arg(env!("CARGO_BIN_EXE_lanefactory")).arg(s.file()).status().unwrap().success());
    // Holds the copy of the new binary until the file `go` is there.
    s.program(
        "cp",
        r#"#!/bin/sh
case "$HOLD_COPY $*" in
    /*/release/lanefactory\ *) : > "$HOLD_COPY/copy"; while [ ! -e "$HOLD_COPY/go" ]; do sleep 0.02; done ;;
esac
PATH=${PATH#*:} exec cp "$@"
"#,
    );
    let hold = tmp.path().join("hold");
    std::fs::create_dir(&hold).unwrap();
    let install = s.cmd(&[]).env("HOLD_COPY", &hold).spawn().unwrap();
    wait_until("the copy", || hold.join("copy").exists().then_some(()));
    let running = server(&s.file(), tmp.path());
    std::fs::write(hold.join("go"), "").unwrap();
    let o = install.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(3), "{}", stderr(&o));
    assert!(stderr(&o).contains(&format!("(pid {})", running.id())), "{}", stderr(&o));
    assert!(s.file().symlink_metadata().unwrap().is_file());
    s.nothing_temporary();
    stop(running);

    succeeds(&s.run(&[]));
    s.installed(&commit);
}

#[test]
fn use_goes_back() {
    let tmp = TempDir::new("install-use");
    let s = Site::new(tmp.path().join("site"));
    let (first, second) = (s.install("1"), s.install("2"));
    let running = server(&s.file(), tmp.path());
    let versions = s.versions();

    succeeds(&s.run(&["--use", &version_of(&first)]));
    assert_eq!(s.installed(&version_of(&first)[..7]), first);
    assert_eq!(exe_of(&running), second);
    for bad in ["nothing", "..", "../lanefactory.versions"] {
        let o = s.run(&["--use", bad]);
        assert_eq!(o.status.code(), Some(2), "{bad}");
        assert!(versions.iter().all(|v| stderr(&o).contains(v)), "{}", stderr(&o));
    }
    assert_eq!(s.run(&["--verify", "--use", &version_of(&second)]).status.code(), Some(2));
    assert_eq!(s.file().canonicalize().unwrap(), first);
    assert_eq!((s.versions(), s.cargo_runs()), (versions, 2));
    stop(running);

    // The same version again: its file is used as it is.
    let inode = |f: &Path| std::os::unix::fs::MetadataExt::ino(&f.metadata().unwrap());
    let before = inode(&second);
    succeeds(&s.run(&[]));
    assert_eq!((s.file().canonicalize().unwrap(), inode(&second)), (second, before));
}

#[test]
fn failed_build_leaves_link() {
    let tmp = TempDir::new("install-fail");
    let s = Site::new(tmp.path().join("site"));
    let first = s.install("1");
    let line = s.commit_line();
    commit_file(&s.checkout(), "fail-build", "");
    assert!(!s.run(&[]).status.success());
    assert_eq!(s.file().canonicalize().unwrap(), first);
    assert_eq!((s.commit_line(), s.versions()), (line, vec![version_of(&first)]));
    s.nothing_temporary();
}

#[test]
fn outer_link_is_followed() {
    let tmp = TempDir::new("install-outer");
    let s = Site::new(tmp.path().join("site"));
    s.install("1");
    let outer = tmp.path().join("lanefactory");
    std::os::unix::fs::symlink("site/bin/lanefactory", &outer).unwrap();
    let commit = s.commit("2");
    succeeds(&s.run(&["--to", outer.to_str().unwrap()]));
    let second = s.installed(&commit);
    assert_eq!(std::fs::read_link(&outer).unwrap(), Path::new("site/bin/lanefactory"));
    assert_eq!(outer.canonicalize().unwrap(), second);
    assert!(!tmp.path().join("lanefactory.versions").exists());
    // The file of a version is no place to install to.
    assert_eq!(s.run(&["--to", second.to_str().unwrap()]).status.code(), Some(2));
}

/// `..` in a link counts from the real folder, not from the name of a linked one.
#[test]
fn outer_link_below_a_linked_folder_is_followed() {
    let tmp = TempDir::new("install-outer-dir");
    let s = Site::new(tmp.path().join("srv/release"));
    let commit = s.commit("1");
    let opt = tmp.path().join("opt");
    std::fs::create_dir_all(opt.join("bin")).unwrap();
    std::fs::write(opt.join("bin/lanefactory"), "unrelated").unwrap();
    std::os::unix::fs::symlink(s.checkout(), opt.join("current")).unwrap();
    std::fs::create_dir(s.checkout().join("bin")).unwrap();
    std::os::unix::fs::symlink("../../bin/lanefactory", s.checkout().join("bin/lanefactory")).unwrap();

    succeeds(&s.run(&["--to", opt.join("current/bin/lanefactory").to_str().unwrap()]));
    s.installed(&commit);
    assert_eq!(names(&opt.join("bin")), ["lanefactory"]);
    assert_eq!(std::fs::read(opt.join("bin/lanefactory")).unwrap(), b"unrelated");
}

#[test]
fn two_installs_at_once() {
    let tmp = TempDir::new("install-two");
    let s = Site::new(tmp.path().join("site"));
    let barrier = tmp.path().join("barrier");
    std::fs::create_dir(&barrier).unwrap();
    // Both have cloned their commit and wait in the build before either goes on.
    let runs = ["1", "2"].map(|name| {
        let commit = s.commit(name);
        let p = s.cmd(&[]).env("BARRIER", &barrier).spawn().unwrap();
        wait_until("the build", || barrier.join(name).exists().then_some(()));
        (commit, p)
    });
    std::fs::write(barrier.join("go"), "").unwrap();
    let commits = runs.map(|(commit, p)| {
        succeeds(&p.wait_with_output().unwrap());
        commit
    });
    assert_eq!(s.versions().len(), 2);
    let line = s.commit_line();
    let last = commits.iter().find(|c| line.starts_with(*c)).unwrap();
    s.installed(last);
}
