//! The end-to-end world of the `start-build` tests: a temporary repository on `main` with a
//! profile, a state root, a home folder and the fake runtime behind a `claude` wrapper that
//! only the environment file puts on `PATH`; scripted sessions; and the comparison of a log
//! with the M1.1 golden logs by shape. The builds of a world run on the built-in lanes where a
//! test names no other.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use lanefactory::merge::{Fault, Point};
use serde_json::{Value, json};

use super::{TempDir, commit_file, fixture, git};

/// The commit line of a fake session script: appends the step folder name to `retry.txt`
/// and commits it, so `@HEAD@` in later lines is a new commit on the build branch.
pub const COMMIT: &str = "!printf '%s\\n' \"$FAKE_STEP\" >> retry.txt && git add retry.txt && \
git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false commit -q -m \"$FAKE_STEP\"";

pub fn initialize() -> Vec<String> {
    vec![
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fake","version":"0"}}}"#.into(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.into(),
    ]
}

pub fn call(id: i64, tool: &str, args: Value) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#)
}

/// A session that reads its brief, commits and reports `ok` with the new commit.
pub fn ok_session() -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(COMMIT.into());
    s.push(call(2, "result", json!({"status": "ok", "summary": "appended to retry.txt", "commit": "@HEAD@"})));
    s
}

/// The driver's `PATH`: this process's, without any folder that holds a `claude` or a
/// `codex`.
pub fn clean_path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| !d.join("claude").exists() && !d.join("codex").exists()).collect();
    std::env::join_paths(kept).unwrap()
}

/// A repository on `main` with a profile, a state root, a home folder, the fake runtime
/// folder and the environment file, side by side in one temp folder.
pub struct World {
    pub tmp: TempDir,
}

impl World {
    /// `tests` is the profile's `[[tests]]` part; the profile names the environment file.
    pub fn new(tag: &str, tests: &str) -> Self {
        let w = World { tmp: TempDir::new(tag) };
        for d in ["repo", "state", "home", "bin", "scripts"] {
            std::fs::create_dir_all(w.tmp.path().join(d)).unwrap();
        }
        w.runtime(true);
        w.write_env_file("env.sh", "");
        git(&w.repo(), &["init", "-q", "-b", "main"]);
        commit_file(&w.repo(), "README", "base\n");
        w.commit_tests(tests);
        w
    }

    /// A world whose builds merge (its profile does not say `merge = false`, M2.1). The
    /// repository carries its own identity, no signing and an empty hooks folder
    /// (`hooks/`), so neither the machine's git configuration nor its hooks reach the merge
    /// of an in-process driver.
    pub fn merging(tag: &str, tests: &str) -> Self {
        let w = World::new(tag, tests);
        let hooks = w.path("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for (k, v) in
            [("user.name", "lanefactory-test"), ("user.email", "test@localhost"), ("commit.gpgsign", "false"), ("core.hooksPath", hooks.to_str().unwrap())]
        {
            git(&w.repo(), &["config", k, v]);
        }
        let profile = format!("schema = 1\nlane = \"skeleton\"\nenv_file = \"{}\"\n{tests}", w.path("env.sh").display());
        commit_file(&w.repo(), ".lanefactory/profile.toml", &profile);
        w
    }

    /// Writes the executable hook `hooks/<name>` of a [`World::merging`] world: `/bin/sh`
    /// running `body`.
    pub fn hook(&self, name: &str, body: &str) {
        let hook = self.path("hooks").join(name);
        std::fs::write(&hook, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Writes `bin/claude`: the wrapper around the fake runtime when `works`, else a file
    /// the lookup accepts (regular, executable) whose interpreter does not exist, so every
    /// spawn fails. The file is replaced by a rename, never rewritten in place.
    pub fn runtime(&self, works: bool) {
        let text = if works {
            format!("#!/bin/sh\nexec sh '{}' \"$@\"\n", fixture("fake-runtime.sh").display())
        } else {
            "#!/nonexistent/lanefactory-interpreter\n".to_string()
        };
        let tmp = self.path("bin/claude.new");
        std::fs::write(&tmp, text).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp, self.path("bin/claude")).unwrap();
    }

    /// Writes `bin/codex`: the wrapper around the fake Codex, which gets its own stream
    /// instead of the world's; not `logged_in`, its `login` exits 1.
    pub fn codex(&self, logged_in: bool) {
        let login = if logged_in { "" } else { "[ \"$1\" = login ] && exit 1\n" };
        let text = format!("#!/bin/sh\n{login}unset FAKE_STREAM\nexec sh '{}' \"$@\"\n", fixture("fake-codex.sh").display());
        let exe = self.path("bin/codex");
        std::fs::write(&exe, text).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    pub fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    pub fn root(&self) -> PathBuf {
        self.path("state").canonicalize().unwrap()
    }

    /// An environment file that puts the fake runtime on `PATH` and passes the fake's
    /// variables, plus `extra` lines.
    pub fn write_env_file(&self, name: &str, extra: &str) {
        let text = format!(
            "export PATH=\"{}:$PATH\"\nexport FAKE_MCP_DIR=\"{}\"\nexport FAKE_MCP_OUT=\"{}\"\nexport FAKE_STREAM=\"{}\"\n{extra}",
            self.path("bin").display(),
            self.path("scripts").display(),
            self.path("mcp.out").display(),
            fixture("stream/hook-stop.jsonl").display()
        );
        std::fs::write(self.path(name), text).unwrap();
    }

    /// Commits `.lanefactory/profile.toml` (`schema` and `lane` plus `body`) on the
    /// current branch. The world's builds do not merge (`merge = false`, M2.1), so their
    /// logs and final lines stay as before; `tests/e2e_merge.rs` turns it on.
    pub fn commit_profile(&self, body: &str) {
        std::fs::create_dir_all(self.repo().join(".lanefactory")).unwrap();
        commit_file(&self.repo(), ".lanefactory/profile.toml", &format!("schema = 1\nlane = \"skeleton\"\nmerge = false\n{body}"));
    }

    /// Commits a profile with the world's environment file and `tests` as its `[[tests]]`
    /// part.
    pub fn commit_tests(&self, tests: &str) {
        self.commit_profile(&format!("env_file = \"{}\"\n{tests}", self.path("env.sh").display()));
    }

    pub fn script(&self, name: &str, lines: &[String]) {
        std::fs::write(self.path("scripts").join(name), lines.join("\n") + "\n").unwrap();
    }

    /// The binary in `cwd` with a clean environment: `PATH` without the runtime, the home
    /// folder, the state root.
    pub fn cmd(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_lanefactory"));
        c.current_dir(cwd)
            .args(args)
            .env_clear()
            .env("PATH", clean_path())
            .env("HOME", self.path("home"))
            .env("LANEFACTORY_HOME", self.root())
            .env("GIT_CEILING_DIRECTORIES", self.tmp.path());
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd(&self.repo(), args).output().unwrap()
    }

    pub fn build_dirs(&self) -> Vec<String> {
        match std::fs::read_dir(self.root().join("builds")) {
            Ok(rd) => rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect(),
            Err(_) => vec![],
        }
    }

    pub fn log(&self, id: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.root().join("builds").join(id).join("events.jsonl")).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

impl World {
    /// The build folder of `id`.
    pub fn build(&self, id: &str) -> PathBuf {
        self.root().join("builds").join(id)
    }

    /// Makes the log of `id` that of a build an older lanefactory created, which wrote its bare
    /// version: (that, the text of this one).
    pub fn age_tool(&self, id: &str) -> (String, String) {
        let log = self.build(id).join("events.jsonl");
        let text = std::fs::read_to_string(&log).unwrap();
        let (old, tool) = (env!("CARGO_PKG_VERSION"), lanefactory::BUILD);
        let aged = text.replacen(&format!("\"tool\":\"{tool}\""), &format!("\"tool\":\"{old}\""), 1);
        assert_ne!(aged, text);
        std::fs::write(&log, aged).unwrap();
        (old.into(), tool.into())
    }

    /// `show-build` and the handoff name both lanefactories of [`World::age_tool`]; the record
    /// step's own copy of the handoff is still `own`.
    pub fn names_both_tools(&self, id: &str, (old, tool): &(String, String), own: &[u8]) {
        let line = format!("lanefactory: {old}; resumed with {tool}\n");
        let shown = stdout(&self.run(&["show-build", id]));
        assert!(shown.starts_with(&line), "{shown}");
        let handoff = std::fs::read_to_string(self.build(id).join("handoff.md")).unwrap();
        assert!(handoff.contains(&format!("\n- {line}")), "{handoff}");
        assert_eq!(handoff.matches("\n- lanefactory: ").count(), 1, "{handoff}");
        assert_eq!(self.recorded_handoff(id), own, "the copy its event names stays");
    }

    /// The newest record step's own copy of the handoff.
    pub fn recorded_handoff(&self, id: &str) -> Vec<u8> {
        let log = self.log(id);
        let opened = log.iter().rfind(|e| e["kind"] == "step.opened" && e["data"]["block"] == "record").unwrap();
        std::fs::read(self.build(id).join(opened["data"]["dir"].as_str().unwrap()).join("handoff.md")).unwrap()
    }

    /// The log of a build that may still be written: complete lines that parse.
    pub fn log_now(&self, id: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.build(id).join("events.jsonl")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// `start-build` with these arguments as a child with piped output.
    pub fn spawn_start(&self, args: &[&str]) -> Child {
        let mut all = vec!["start-build"];
        all.extend_from_slice(args);
        self.cmd(&self.repo(), &all).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }

    /// Waits up to 20 s for the one build folder to appear; its id.
    pub fn wait_for_build(&self) -> String {
        wait_until("a build folder", || {
            let dirs = self.build_dirs();
            (dirs.len() == 1).then(|| dirs[0].clone())
        })
    }
}

/// Polls `f` every 20 ms for up to 20 s; panics naming `what` when it never gives a value.
pub fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Sends `sig` to `pid`.
pub fn signal(pid: u32, sig: i32) {
    // SAFETY: kill(2) with a pid this test started.
    assert_eq!(unsafe { libc::kill(pid as i32, sig) }, 0, "kill {pid}");
}

/// Whether `pid` is gone: no such process, or a zombie (it has exited; only its parent
/// has not collected it).
pub fn gone(pid: i64) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

/// Waits up to 2 s for `pid` to be gone.
pub fn becomes_gone(pid: i64) -> bool {
    (0..200).any(|_| {
        if gone(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
        false
    })
}

/// The live processes whose working directory is `dir` or below it.
pub fn processes_in(dir: &Path) -> Vec<i64> {
    let Ok(rd) = std::fs::read_dir("/proc") else { return vec![] };
    rd.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i64>().ok())
        .filter(|pid| !gone(*pid))
        .filter(|pid| std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|c| c.starts_with(dir)))
        .collect()
}

/// Waits up to 2 s for no live process to have its working directory in `dir`; what is
/// still there after that.
pub fn processes_gone_from(dir: &Path) -> Vec<i64> {
    let mut left = processes_in(dir);
    for _ in 0..200 {
        if left.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        left = processes_in(dir);
    }
    left
}

pub fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

pub fn stderr(o: &Output) -> String {
    String::from_utf8(o.stderr.clone()).unwrap()
}

/// A finished `start-build --json`: (build id, final line object). The id is the first
/// stdout line, the object the last.
pub fn finished(o: &Output, exit: i32) -> (String, Value) {
    let out = stdout(o);
    assert_eq!(o.status.code(), Some(exit), "stdout {out}\nstderr {}", stderr(o));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(v["build"], lines[0]);
    (lines[0].to_string(), v)
}

/// A `--json` driver that stopped with an error: (build id, what it says). The id is the first
/// stdout line, the error object the last; the build can be resumed.
pub fn stopped(o: &Output) -> (String, String) {
    let out = stdout(o);
    assert_eq!(o.status.code(), Some(1), "stdout {out}\nstderr {}", stderr(o));
    stopped_with(&out)
}

/// The same of the output of a driver in this process.
pub fn stopped_with(out: &str) -> (String, String) {
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((v["schema"].as_i64(), v["exit"].as_i64()), (Some(1), Some(1)), "{out}");
    let error = v["error"].as_str().unwrap_or_else(|| panic!("no error object: {out}")).to_string();
    assert!(error.contains(&format!("continue with lanefactory resume-build {}", lines[0])), "{error}");
    (lines[0].to_string(), error)
}

/// The commit the first artifact of a `step.result` payload names.
pub fn commit_of(result: &Value) -> &str {
    result["artifacts"][0]["snapshot"]["main"].as_str().unwrap_or_else(|| panic!("no commit artifact in {result}"))
}

/// An event reduced to what every run of the same build decides alike.
pub fn shape(e: &Value) -> Value {
    let kind = e["kind"].as_str().unwrap();
    let d = &e["data"];
    let pick = |keys: &[&str]| {
        let mut m = serde_json::Map::new();
        m.insert("kind".into(), kind.into());
        for k in keys {
            if let Some(v) = d.get(*k) {
                m.insert(k.to_string(), v.clone());
            }
        }
        Value::Object(m)
    };
    match kind {
        "build.created" => {
            let mut v = pick(&["lane", "merge", "args"]);
            let repos = d["repos"].as_array().unwrap().iter();
            v["repos"] = repos.map(|r| json!({"name": r["name"], "target": r["target"]})).collect::<Vec<_>>().into();
            v
        }
        "driver.started" | "usage" => pick(&[]),
        "driver.released" => pick(&["reason"]),
        "step.opened" => pick(&["n", "block", "type", "attempt", "dir", "runs_as", "repair_of"]),
        "session.started" => pick(&["block", "attempt"]),
        "review.recorded" => pick(&["block", "attempt", "reviewer", "verdict", "summary", "findings"]),
        "step.result" => {
            let mut v = pick(&["block", "type", "attempt", "verdict", "by", "question", "gate", "detail", "outcome"]);
            let kinds = d["artifacts"].as_array().unwrap().iter();
            v["artifacts"] = kinds.map(|a| json!({"kind": a["kind"], "path": a["path"]})).collect::<Vec<_>>().into();
            v
        }
        "verify.recorded" => {
            let mut v = pick(&["block", "attempt", "evidence", "verdict"]);
            let gates: Vec<Value> = d["gates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| json!({"gate": g["gate"], "index": g["index"], "repo": g["repo"], "result": g["result"], "reason": g["reason"]}))
                .collect();
            v["gates"] = gates.into();
            v
        }
        "step.interrupted" => pick(&["block", "attempt", "reason"]),
        "limit.hit" => pick(&["limit_kind", "block", "attempt"]),
        "outcome.set" => pick(&["outcome", "verify", "review", "origin", "limit_kind", "question", "by", "after"]),
        "merge.started" => pick(&["repo", "target"]),
        "merge.tested" => pick(&["repo", "verdict", "reason"]),
        "merge.moved" | "merge.prepared" => pick(&["repo"]),
        "merge.ended" => pick(&["repo", "merged", "rebased"]),
        "script.started" => pick(&["api"]),
        "corrected" => pick(&["script", "keep_changed"]),
        "call.kept" => pick(&["call", "step", "file"]),
        "refs.saved" => pick(&["step"]),
        "head.set" => pick(&["block", "attempt"]),
        "script.stopped" => pick(&["reason", "call", "line", "message"]),
        other => panic!("unknown kind {other}"),
    }
}

/// The shapes of a log without its `usage` events.
pub fn shapes(events: &[Value]) -> Vec<Value> {
    events.iter().filter(|e| e["kind"] != "usage").map(shape).collect()
}

pub fn golden_shapes(name: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(fixture(&format!("golden/{name}.jsonl"))).unwrap();
    let events: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    shapes(&events)
}

/// The build `events` went as the golden log `name` says. The goldens are builds whose script
/// never ran: a build says beside that when its script started.
pub fn assert_like_golden(events: &[Value], name: &str) {
    let (got, want) = (shapes(&without_script(events)), golden_shapes(name));
    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
        assert_eq!(g, w, "event {} differs from golden/{name}.jsonl", i + 1);
    }
    assert_eq!(got.len(), want.len(), "{got:#?}");
}

/// The events that are not about the script itself.
pub fn without_script(events: &[Value]) -> Vec<Value> {
    events.iter().filter(|e| e["kind"] != "script.started").cloned().collect()
}

pub fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["kind"].as_str().unwrap()).collect()
}

/// Runs `work` for every item on a pool of threads; each scenario has its own world.
pub fn in_parallel<T: Sync>(items: &[T], work: impl Fn(&T) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(items.len());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)) {
                    work(item);
                }
            });
        }
    });
}

/// A review session with these findings, as (severity, text).
pub fn review_session(findings: &[(&str, &str)]) -> Vec<String> {
    let findings: Vec<Value> = findings.iter().map(|(s, t)| json!({"severity": s, "text": t, "where": "retry.txt:1"})).collect();
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": findings})));
    s
}

/// A note that passes the design check, a line each.
pub const NOTE: &[&str] = &[
    "## Problem",
    "Requests fail on a flaky network.",
    "",
    "## Approach",
    "Retry three times.",
    "",
    "## Files",
    "- README",
    "- src/retry.rs (new)",
    "",
    "## Acceptance",
    "- a request is tried three times",
    "",
    "## Out of scope",
    "Backoff.",
];

/// The fake session line that writes `lines` to the draft path in the worktree.
pub fn write_draft(lines: &[&str]) -> String {
    let quoted: Vec<String> = lines.iter().map(|l| format!("'{l}'")).collect();
    format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {}", quoted.join(" "), lanefactory::design::DRAFT_PATH)
}

/// A design session that gives [`NOTE`].
pub fn design_session() -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(write_draft(NOTE));
    s.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    s
}

/// Script builds: a lane file outside the repository, and drivers in this process.
impl World {
    /// The session of every step of the call label `label`, whichever step and attempt it is.
    pub fn sessions_of(&self, label: &str, lines: &[String]) {
        for n in 2..40 {
            for a in 1..5 {
                self.script(&format!("{n:02}-{label}-a{a}"), lines);
            }
        }
    }

    /// A script build of `lane` that is to end with `exit`; its driver ends as if killed at
    /// the first try of every step if `killed`, and the build is resumed each time. The id.
    pub fn build_to_the_end(&self, lane: &str, killed: bool, exit: i32) -> String {
        let at_a_first_try = |p: lanefactory::driver::Point| {
            matches!(p, lanefactory::driver::Point::Logged(_))
                && self.log(&self.only_build()).last().is_some_and(|e| e["kind"] == "step.opened" && e["data"]["try"] == 1)
        };
        let dies = killed.then_some(&at_a_first_try as &Dies<'_>);
        let (mut code, mut out) = self.start_here(lane, dies, |_| {});
        let id = self.only_build();
        for _ in 0..30 {
            if self.log(&id).last().is_some_and(|e| e["kind"] == "driver.released") {
                break;
            }
            (code, out) = self.resume_here(&id, dies, |_| {});
        }
        assert_eq!(code, exit, "killed {killed}: {out}\n{:#?}", self.log(&id).iter().rev().take(3).collect::<Vec<_>>());
        id
    }

    /// Writes the lane `name` into a folder of its own; its path.
    pub fn lane(&self, name: &str, text: &str) -> String {
        let dir = self.path("lanes");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, text).unwrap();
        file.to_str().unwrap().to_string()
    }

    /// Commits `text` as `name` below `.lanefactory/lanes` of the repository.
    pub fn commit_lane(&self, name: &str, text: &str) {
        let file = format!(".lanefactory/lanes/{name}");
        std::fs::create_dir_all(self.repo().join(&file).parent().unwrap()).unwrap();
        commit_file(&self.repo(), &file, text);
    }

    /// Commits the lane `parts` of `tests/fixtures/lanes` with the files beside it, as `name`.
    pub fn commit_parts(&self, name: &str) {
        let read = |f: &str| std::fs::read_to_string(fixture("lanes").join(f)).unwrap();
        self.commit_lane(&format!("{name}.py"), &read("parts.py"));
        for f in ["parts_list.py", "style.md"] {
            self.commit_lane(f, &read(f));
        }
    }

    /// A lane of `tests/fixtures/lanes`, copied as with [`World::lane`].
    pub fn fixture_lane(&self, name: &str) -> String {
        self.lane(name, &std::fs::read_to_string(fixture("lanes").join(name)).unwrap())
    }

    /// `f` with the dependencies of a driver in this process, which ends where `dies` says.
    pub fn in_process<T>(&self, dies: Option<&Dies<'_>>, f: impl FnOnce(lanefactory::driver::Deps<'_>) -> T) -> T {
        let root = self.root();
        let vars: Vec<(OsString, OsString)> =
            vec![("PATH".into(), clean_path()), ("HOME".into(), self.path("home").into()), ("LANEFACTORY_HOME".into(), root.into())];
        let lookup = vars.clone();
        let env = move |k: &str| lookup.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        f(lanefactory::driver::Deps {
            clock: &lanefactory::util::SystemClock,
            tokens: &lanefactory::util::RandomTokens,
            me: lanefactory::util::ProcessFacts::current().unwrap(),
            env: &env,
            env_vars: vars,
            cwd: self.repo(),
            tool_exe: PathBuf::from(env!("CARGO_BIN_EXE_lanefactory")),
            command: vec![],
            times: lanefactory::driver::TIMES,
            merge_faults: &lanefactory::merge::no_faults,
            dies,
        })
    }

    /// The refs a script build keeps replaced work under, with their commits, sorted by name.
    pub fn saved(&self) -> Vec<(String, String)> {
        let text = git(&self.repo(), &["for-each-ref", "--format=%(refname) %(objectname)", "refs/lanefactory/"]);
        text.lines().filter_map(|l| l.split_once(' ')).map(|(r, c)| (r.to_string(), c.to_string())).collect()
    }
}

/// `<block>#<attempt> <how it closed>` of each closed step.
pub fn closed(events: &[Value]) -> Vec<String> {
    let of = |e: &Value| {
        let d = &e["data"];
        let how = d["verdict"].as_str().or(d["reason"].as_str()).unwrap().to_string();
        format!("{}#{} {how}", d["block"].as_str().unwrap(), d["attempt"])
    };
    events.iter().filter(|e| e["kind"] == "step.result" || e["kind"] == "step.interrupted").map(of).collect()
}

/// Where a driver in this process ends as if it was killed.
pub type Dies<'a> = dyn Fn(lanefactory::driver::Point) -> bool + 'a;

/// Drivers in this process, for what the binary has no switch for: shorter limits and a
/// driver that ends as if it was killed.
impl World {
    /// `start-build GOAL --lane LANE --json` with the dependencies `with` makes of the usual;
    /// with the lane of the profile when `lane` is empty.
    pub fn start_here(&self, lane: &str, dies: Option<&Dies<'_>>, with: impl FnOnce(&mut lanefactory::driver::Deps<'_>)) -> (i32, String) {
        let args = lanefactory::cli::StartArgs {
            goal: lanefactory::cli::GoalSource::Text("Add retry".into()),
            lane: (!lane.is_empty()).then(|| lane.into()),
            max_sessions: None,
            args: Default::default(),
            target: None,
            domain: None,
            no_merge: false,
            review_brief: None,
            json: true,
        };
        let mut out = Vec::new();
        let code = self.in_process(dies, |mut deps| {
            with(&mut deps);
            lanefactory::driver::start(&args, &deps, &std::sync::atomic::AtomicBool::new(false), &mut out)
        });
        (code, String::from_utf8(out).unwrap())
    }

    /// `resume-build ID --json`, as [`World::start_here`].
    pub fn resume_here(&self, id: &str, dies: Option<&Dies<'_>>, with: impl FnOnce(&mut lanefactory::driver::Deps<'_>)) -> (i32, String) {
        self.resume_with(lanefactory::cli::ResumeArgs { build: Some(id.into()), json: true, ..Default::default() }, dies, with)
    }

    /// `resume-build` with `args`, as [`World::start_here`].
    pub fn resume_with(
        &self,
        args: lanefactory::cli::ResumeArgs,
        dies: Option<&Dies<'_>>,
        with: impl FnOnce(&mut lanefactory::driver::Deps<'_>),
    ) -> (i32, String) {
        let times = lanefactory::cancel::StopTimes { grace: Duration::from_millis(500), poll: Duration::from_millis(20) };
        let stopper = lanefactory::driver::Stopper { procs: &lanefactory::cancel::RealProcesses, times };
        let mut out = Vec::new();
        let code = self.in_process(dies, |mut deps| {
            with(&mut deps);
            lanefactory::driver::resume(&args, &deps, &stopper, &std::sync::atomic::AtomicBool::new(false), &mut out)
        });
        (code, String::from_utf8(out).unwrap())
    }

    /// The one build of this world.
    pub fn only_build(&self) -> String {
        let dirs = self.build_dirs();
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        dirs[0].clone()
    }

    /// Review sessions without a finding for every step folder up to the 40th.
    pub fn reviews_accept(&self) {
        for n in 2..40 {
            for a in 1..5 {
                self.script(&format!("{n:02}-review-a{a}"), &review_session(&[]));
            }
        }
    }

    /// A folder with every program of the clean `PATH` but Python.
    pub fn path_without_python(&self) -> PathBuf {
        let dir = self.path("no-python");
        std::fs::create_dir_all(&dir).unwrap();
        for d in std::env::split_paths(&clean_path()) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                if !e.file_name().to_string_lossy().starts_with("python") {
                    let _ = std::os::unix::fs::symlink(e.path(), dir.join(e.file_name()));
                }
            }
        }
        dir
    }
}

// Builds that merge (`e2e_merge.rs`, `e2e_merge_tests.rs`).

/// A session line that commits `file` with `text` on `main` in the main checkout while the
/// build runs: the target moves.
pub fn move_target(w: &World, file: &str, text: &str) -> String {
    let r = w.repo();
    let r = r.display();
    format!("!printf '%s\\n' '{text}' > '{r}/{file}' && git -C '{r}' add {file} && git -C '{r}' commit -q -m 'target moves'")
}

/// A session that runs `before` (shell lines), then commits and reports `ok`.
pub fn session_with(before: &[String]) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.extend(before.iter().cloned());
    s.push(COMMIT.into());
    s.push(call(2, "result", json!({"status": "ok", "summary": "appended to retry.txt", "commit": "@HEAD@"})));
    s
}

pub fn rev(dir: &Path, r: &str) -> String {
    git(dir, &["rev-parse", r])
}

/// The parents of commit `c`.
pub fn parents(dir: &Path, c: &str) -> Vec<String> {
    git(dir, &["rev-list", "--parents", "-n", "1", c]).split_whitespace().skip(1).map(str::to_string).collect()
}

pub fn worktree(w: &World, id: &str) -> PathBuf {
    w.root().join("worktrees").join(id)
}

pub fn rebase_in_progress(wt: &Path) -> bool {
    let p = git(wt, &["rev-parse", "--git-path", "rebase-merge"]);
    let p = PathBuf::from(p);
    (if p.is_absolute() { p } else { wt.join(p) }).exists()
}

/// The merge events of a log, as `kind` plus `data`.
pub fn merge_events(events: &[Value]) -> Vec<Value> {
    events.iter().filter(|e| e["kind"].as_str().unwrap().starts_with("merge.")).map(|e| json!({"kind": e["kind"], "data": e["data"]})).collect()
}

/// Checks the build branch and worktree are back at the verified commit `v` with nothing
/// in progress (step 10).
pub fn branch_back_at(w: &World, id: &str, v: &str) {
    let wt = worktree(w, id);
    assert_eq!(rev(&w.repo(), &format!("lanefactory/{id}")), v);
    assert_eq!(git(&wt, &["symbolic-ref", "HEAD"]), format!("refs/heads/lanefactory/{id}"));
    assert_eq!(git(&wt, &["status", "--porcelain", "--untracked-files=no"]), "");
    assert!(!rebase_in_progress(&wt));
}

/// `driver::start` in this process with `faults` and the merge's git limit: (exit code,
/// stdout).
pub fn start_in_process(w: &World, target: Option<&str>, faults: &dyn Fn(Point) -> Option<Fault>, limit: Duration) -> (i32, String) {
    start_stoppable(w, target, faults, limit, &AtomicBool::new(false))
}

/// [`start_in_process`] with the driver's stop flag `stop` (a test's fault closure sets it
/// to stand for a SIGINT or SIGTERM at that point).
pub fn start_stoppable(w: &World, target: Option<&str>, faults: &dyn Fn(Point) -> Option<Fault>, limit: Duration, stop: &AtomicBool) -> (i32, String) {
    let vars: Vec<(OsString, OsString)> =
        vec![("PATH".into(), clean_path()), ("HOME".into(), w.path("home").into()), ("LANEFACTORY_HOME".into(), w.root().into())];
    let lookup = vars.clone();
    let env = move |k: &str| lookup.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let deps = lanefactory::driver::Deps {
        clock: &lanefactory::util::SystemClock,
        tokens: &lanefactory::util::RandomTokens,
        me: lanefactory::util::ProcessFacts::current().unwrap(),
        env: &env,
        env_vars: vars,
        cwd: w.repo(),
        tool_exe: PathBuf::from(env!("CARGO_BIN_EXE_lanefactory")),
        command: vec!["lanefactory".into(), "start-build".into(), "Add retry".into()],
        times: lanefactory::driver::Times { merge_git_limit: limit, ..lanefactory::driver::TIMES },
        merge_faults: faults,
        dies: None,
    };
    let args = lanefactory::cli::StartArgs {
        goal: lanefactory::cli::GoalSource::Text("Add retry".into()),
        lane: None,
        max_sessions: None,
        args: Default::default(),
        target: target.map(str::to_string),
        domain: None,
        no_merge: false,
        review_brief: None,
        json: true,
    };
    let mut out = Vec::new();
    let code = lanefactory::driver::start(&args, &deps, stop, &mut out);
    (code, String::from_utf8(out).unwrap())
}

/// An in-process build that ends normally: (build id, final line).
pub fn finished_in_process(w: &World, faults: &dyn Fn(Point) -> Option<Fault>) -> (String, Value) {
    let (code, out) = start_in_process(w, None, faults, lanefactory::merge::GIT_LIMIT);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!((code, lines.len()), (0, 2), "{out}");
    (lines[0].to_string(), serde_json::from_str(lines[1]).unwrap())
}

/// An in-process build whose driver dies at `at` during the merge: the build id. Nothing
/// is written after the death (no `driver.released`, no final line).
pub fn died_at(w: &World, at: Point) -> String {
    let faults = move |p: Point| (p == at).then_some(Fault::Die);
    let (code, out) = start_in_process(w, None, &faults, lanefactory::merge::GIT_LIMIT);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!((code, lines.len()), (1, 1), "{out}");
    let id = lines[0].to_string();
    let events = w.log(&id);
    assert_eq!(events.last().unwrap()["kind"].as_str().unwrap().split('.').next(), Some("merge"), "{:?}", kinds(&events));
    assert!(!kinds(&events).contains(&"merge.ended"));
    id
}
