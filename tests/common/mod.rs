//! Shared helpers for the integration tests: temp folders, a build harness that appends
//! through the real protocol with an injected clock, token source and process facts, and
//! fixture comparison (`LANEFACTORY_BLESS=1` rewrites fixtures).
#![allow(dead_code)]

pub mod routes;
pub mod world;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use lanefactory::chooser::{Call, Ending};
use lanefactory::event::*;
use lanefactory::fold::Fold;
use lanefactory::history::{History, call_id, continues_at};
use lanefactory::layout::{BuildPaths, Layout};
use lanefactory::log::{self, Appended, GuardError};
use lanefactory::reducer;
use lanefactory::replay::Request;
use lanefactory::report::{FinalLine, start_build_exit};
use lanefactory::rules::{self, Ruled};
use lanefactory::scriptchooser::{Script, ScriptChooser};
use lanefactory::session::{self, BuildCtx};
use lanefactory::sha256;
use lanefactory::util::{CountingTokens, ProcessFacts, StepClock, TokenSource};
use lanefactory::work::BlockType;
use serde_json::{Value, json};

pub const ID: &str = "add-retry-20261219";
pub const FAKE_ROOT: &str = "/lanefactory-state";
pub const BASE: &str = "1111111111111111111111111111111111111111";
pub const C1: &str = "2222222222222222222222222222222222222222";
pub const C2: &str = "3333333333333333333333333333333333333333";
pub const C3: &str = "4444444444444444444444444444444444444444";
pub const GOAL: &str = "Add retry to the HTTP client\n";
pub const PROFILE: &str = "lane = \"skeleton\"\n\n[[tests]]\nargv = [\"cargo\", \"test\"]\ntimeout_s = 600\n";

/// A fresh folder under the system temp folder, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("lanefactory-it-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(rel)
}

/// Compares `actual` with the fixture, or writes it when `LANEFACTORY_BLESS=1`.
pub fn check_fixture(rel: &str, actual: &[u8]) {
    let path = fixture(rel);
    if std::env::var_os("LANEFACTORY_BLESS").is_some_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let want = std::fs::read(&path).unwrap_or_else(|e| panic!("read fixture {rel}: {e} (LANEFACTORY_BLESS=1 writes it)"));
    if want != actual {
        let a = String::from_utf8_lossy(actual);
        let w = String::from_utf8_lossy(&want);
        for (i, (x, y)) in a.lines().zip(w.lines()).enumerate() {
            assert_eq!(x, y, "fixture {rel} differs at line {}", i + 1);
        }
        panic!("fixture {rel} differs in length: {} vs {} bytes", actual.len(), want.len());
    }
}

/// What a test may ask for, as the lane [`LANE`] would: the label and the operation, a line each
/// from the second one on.
const ASKS: [(&str, &str); 7] =
    [("design", "design"), ("implement", "change"), ("verify", "check"), ("review", "review"), ("finish", "finish"), ("done", "done"), ("fail", "fail")];

/// The lane of the harness's builds. It never runs: a test says what it asks for.
pub const LANE: &str = "\
def main(lane):
    lane.design()
    lane.change('implement')
    lane.check()
    lane.review()
    lane.finish()
    lane.done('nothing to do')
    lane.fail('no')
";

/// Writes a script build's copy of [`LANE`] into the build folder `dir`; its hash. A stub stands
/// for the helper, so that the hash, which the golden logs have, does not change with it.
pub fn write_script(dir: &Path) -> String {
    for (file, text) in [("lane/lane.py", LANE), ("helper/lane_runner.py", "# never run\n")] {
        let path = dir.join("script").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    lanefactory::script::folder_hash(&BuildPaths { dir: dir.to_path_buf() }, 1).unwrap()
}

/// What the open of a call gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Step(StepOpened),
    /// A limit stands in the way: its `limit.hit`, and the record step opened with it.
    Limit(LimitHit, StepOpened),
}

/// A build folder whose log is written through `log::append` with injected time, tokens
/// and process facts: one of a lane script that does not run. The test names each request, the
/// engine's own code answers it ([`ScriptChooser::answer`], [`rules::settle`]).
pub struct Harness {
    pub tmp: TempDir,
    pub paths: BuildPaths,
    /// The name and the hash of the lane, and the session limit, for `build.created`.
    pub lane: String,
    pub lane_hash: String,
    pub max_sessions: u32,
    pub clock: StepClock,
    pub tokens: CountingTokens,
    pub me: ProcessFacts,
}

/// The gate entry of a run with its output in `dir`.
fn gate_entry(dir: &str, result: GateResult, exit: i32, reason: Option<GateReason>) -> GateEntry {
    GateEntry {
        gate: "tests".into(),
        index: 0,
        repo: MAIN_REPO.into(),
        argv: vec!["cargo".into(), "test".into()],
        result,
        exit: Some(exit),
        signal: None,
        reason,
        duration_ms: 1234,
        out: lanefactory::layout::gate_out(dir, 0, "tests"),
        evidence: Evidence::Full,
        digest: None,
        selected: None,
    }
}

impl Harness {
    pub fn new(tag: &str) -> Self {
        Self::with_lane(tag, "skeleton")
    }

    /// A build that says its lane is `lane`.
    pub fn with_lane(tag: &str, lane: &str) -> Self {
        let tmp = TempDir::new(tag);
        let paths = Layout::new(tmp.path()).build(ID);
        std::fs::create_dir_all(&paths.dir).unwrap();
        let lane_hash = write_script(&paths.dir);
        Self {
            tmp,
            paths,
            lane: lane.into(),
            lane_hash,
            max_sessions: lanefactory::profile::DEFAULT_MAX_SESSIONS,
            clock: StepClock::golden(),
            tokens: CountingTokens::default(),
            me: ProcessFacts { pid: 4242, started: "boot:00000000-0000-0000-0000-000000000000:1000".into(), host: "testhost".into() },
        }
    }

    pub fn try_append<E: Into<GuardError>>(&self, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, E>) -> Result<Appended, log::AppendError> {
        log::append(&self.paths.events(), &self.clock, guard)
    }

    pub fn append<E: Into<GuardError>>(&self, guard: impl FnOnce(&Fold) -> Result<Vec<EventData>, E>) -> Appended {
        self.try_append(guard).unwrap_or_else(|e| panic!("append: {e}"))
    }

    pub fn fold(&self) -> Fold {
        log::read(&self.paths.events()).unwrap().fold
    }

    pub fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.paths.events()).unwrap()
    }

    pub fn create(&self) {
        self.create_at(BASE);
    }

    /// `build.created` with `base` as the base commit (the fold's first `head`).
    pub fn create_at(&self, base: &str) {
        self.create_with_profile(base, PROFILE);
    }

    /// [`Harness::create_at`] with `profile` as the profile whose SHA-256 the log records.
    /// For any other profile than [`PROFILE`] it is also written as the build's
    /// `profile.toml`.
    pub fn create_with_profile(&self, base: &str, profile: &str) {
        self.create_full(base, profile, (false, false), false);
    }

    /// `merge.tested` `ok` of the rebased commit `r`, with the one gate entry that passed.
    pub fn merge_tested(r: &str) -> lanefactory::event::MergeTested {
        lanefactory::event::MergeTested {
            repo: MAIN_REPO.into(),
            commit: r.into(),
            verdict: Verdict::Ok,
            reason: None,
            gates: vec![gate_entry(&lanefactory::layout::merge_dir(1), GateResult::Pass, 0, None)],
            files: vec![],
            same_tree: None,
        }
    }

    /// `build.created` of a build that merges after a pass (M2.1, `merge` frozen true).
    pub fn create_merging(&self) {
        self.create_full(BASE, PROFILE, (true, false), false);
    }

    /// The same with the tests on a rebased commit turned on (`merge_tests` frozen true).
    pub fn create_merging_with_tests(&self) {
        self.create_full(BASE, PROFILE, (true, true), false);
    }

    /// `build.created` of a build that has a change reviewed before its full tests (D92).
    pub fn create_review_first(&self) {
        self.create_full(BASE, PROFILE, (false, false), true);
    }

    fn create_full(&self, base: &str, profile: &str, (merge, merge_tests): (bool, bool), review_first: bool) {
        if profile != PROFILE {
            std::fs::write(self.paths.profile(), profile).unwrap();
        }
        let data = BuildCreated {
            id: ID.into(),
            lane: self.lane.clone(),
            lane_hash: self.lane_hash.clone(),
            repos: vec![RepoEntry {
                name: MAIN_REPO.into(),
                repo: "/repo/.git".into(),
                root_commit: "0000000000000000000000000000000000000001".into(),
                target: "main".into(),
                base: base.into(),
                branch: format!("lanefactory/{ID}"),
                profile_sha256: sha256::hex(profile.as_bytes()),
            }],
            state_root: FAKE_ROOT.into(),
            goal_sha256: sha256::hex(GOAL.as_bytes()),
            tool: "0.0.0-test".into(),
            merge,
            merge_tests,
            review_first,
            review_brief: None,
            agents: vec![],
            script: Some(ScriptFile { file: "script/lane/lane.py".into(), api: 1 }),
            max_sessions: Some(self.max_sessions),
            args: Default::default(),
        };
        log::create(&self.paths.events(), &self.clock, |f| reducer::create(f, data)).unwrap_or_else(|e| panic!("create: {e}"));
    }

    pub fn driver_started(&self) {
        let cmd = vec!["lanefactory".to_string(), "start-build".into(), "--goal-file".into(), "goal.md".into()];
        self.append(|f| reducer::driver_started(f, &self.me, cmd, "0.0.0-test"));
    }

    pub fn released(&self, reason: ReleaseReason) {
        self.append(|f| reducer::driver_released(f, self.me.pid, reason));
    }

    pub fn ctx(&self) -> BuildCtx<'_> {
        BuildCtx { paths: &self.paths, clock: &self.clock }
    }

    /// The calls of the log. The harness writes no result files, so none is read.
    fn history(&self) -> History {
        History::of(&self.fold(), |_| Ok(Default::default())).unwrap()
    }

    /// The ids of the finished calls, in order.
    pub fn finished(&self) -> Vec<String> {
        self.history().finished.into_iter().map(|c| c.id).collect()
    }

    /// The id of the call that has not finished, which a further try would continue.
    pub fn unfinished(&self) -> Option<String> {
        self.history().unfinished.map(|c| c.id)
    }

    /// What the engine does with the request `label` of the lane.
    pub fn ruled(&self, label: &str, args: Value) -> Ruled {
        let at = ASKS.iter().position(|(l, _)| *l == label).unwrap_or_else(|| panic!("no request {label}"));
        let (fold, history) = (self.fold(), self.history());
        let Value::Object(args) = args else { panic!("arguments are an object: {args}") };
        let uses = history.finished.iter().filter(|c| c.label == label).count() as u32;
        let request = Request { call: call_id(label, uses + 1), op: ASKS[at].1.into(), args, line: Some(format!("lane.py:{}", at + 2)) };
        let base = Snapshot::of_only_repo(&fold.build.as_ref().expect("a created build").only_repo().base);
        let script = |rel: &str| self.paths.resolve("script").join(rel);
        let unchanged = Box::new(|_: &str, _: &str| Ok(vec![]));
        let chooser = ScriptChooser::new(Script {
            build: self.paths.clone(),
            ..Script::new(script("helper/lane_runner.py"), script("lane/lane.py"), GOAL, base, unchanged)
        });
        rules::settle(&fold, chooser.answer(&request, &history))
    }

    /// The call the engine makes of the request `label`.
    pub fn call(&self, label: &str) -> Call {
        match self.ruled(label, json!({})) {
            Ruled::Call(c) if c.label == label => c,
            other => panic!("expected a call of {label}, got {other:?}"),
        }
    }

    /// The ending the engine gives by itself, whatever the lane would ask for: of a failed
    /// setup, a question or a limit that stands. A check never ends a build.
    pub fn ending(&self) -> Ending {
        match self.ruled("verify", json!({})) {
            Ruled::End(e) => e,
            other => panic!("expected an ending of the engine, got {other:?}"),
        }
    }

    /// Opens the record step of [`Harness::ending`].
    pub fn open_record(&self) -> StepOpened {
        session::open_record(self.ctx(), Some(&self.ending()), &self.tokens.token()).unwrap()
    }

    /// Opens what the engine makes of the request `label` with `args`, with its step folder. The
    /// setup is the engine's own call, whatever is asked for first.
    pub fn ask(&self, label: &str, args: Value) -> Opened {
        let token = self.tokens.token();
        let limited = self.fold().limit.is_some();
        match self.ruled(if label == rules::SETUP { "design" } else { label }, args) {
            Ruled::Call(c) => {
                assert_eq!(c.label, label);
                Opened::Step(session::open_call(self.ctx(), &c, &token).unwrap())
            }
            Ruled::End(e) => {
                let s = session::open_record(self.ctx(), Some(&e), &token).unwrap();
                match self.fold().limit.filter(|_| !limited) {
                    Some(l) => Opened::Limit(l, s),
                    None => Opened::Step(s),
                }
            }
            other => panic!("{label}: {other:?}"),
        }
    }

    /// [`Harness::ask`] without arguments.
    pub fn open(&self, label: &str) -> Opened {
        self.ask(label, json!({}))
    }

    pub fn open_step(&self, label: &str) -> StepOpened {
        self.open_step_with(label, json!({}))
    }

    /// Opens the step the request `label` names: its call, or the record step of `finish`, `done`
    /// and `fail`.
    pub fn open_step_with(&self, label: &str, args: Value) -> StepOpened {
        let asked = matches!(label, "finish" | "done" | "fail");
        match self.ask(label, args) {
            Opened::Step(s) if s.block == if asked { rules::RECORD } else { label } => s,
            other => panic!("expected step {label}, got {other:?}"),
        }
    }

    pub fn session(&self, s: &StepOpened) {
        let data = SessionStarted {
            block: s.block.clone(),
            attempt: s.attempt,
            pid: 5000 + s.n,
            pgid: 5000 + s.n,
            started: format!("boot:00000000-0000-0000-0000-000000000000:{}", 2000 + s.n),
            prefix_hash: sha256::hex(b"prefix"),
            definition: sha256::hex(b"definition"),
            runtime: lanefactory::runtime::RuntimeId::ClaudeCode,
            model: "opus".into(),
            effort: Some("medium".into()),
            reviewer: None,
            agent: None,
        };
        self.append(|f| reducer::session_started(f, data));
    }

    pub fn setup_ok(&self) {
        let s = self.open_step("setup");
        let r = StepResult {
            block: s.block,
            kind: BlockType::Op,
            attempt: s.attempt,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![],
            files: vec![],
            detail: ResultDetail::Setup(SetupDetail {
                worktrees: BTreeMap::from([(MAIN_REPO.to_string(), format!("{FAKE_ROOT}/worktrees/{ID}"))]),
                definitions: BTreeMap::from([("worker".to_string(), sha256::hex(b"definition"))]),
            }),
        };
        self.append(|f| reducer::close_result(f, None, r));
    }

    fn change_result(s: &StepOpened, verdict: Verdict, commit: Option<&str>, question: Option<&str>, reason: Option<&str>) -> StepResult {
        StepResult {
            block: s.block.clone(),
            kind: BlockType::Change,
            attempt: s.attempt,
            verdict,
            by: ResultBy::Mcp,
            reason: reason.map(str::to_string),
            artifacts: commit.iter().map(|c| Artifact::at_snapshot("commit", &Snapshot::of_only_repo(c))).collect(),
            files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
            detail: ResultDetail::Change(ChangeDetail {
                summary: format!("attempt {} of {}", s.attempt, s.block),
                question: question.map(str::to_string),
                result: format!("{}/result.json", s.dir),
            }),
        }
    }

    /// Opens implement, records its session, closes it with `verdict`.
    pub fn implement(&self, verdict: Verdict, commit: Option<&str>, question: Option<&str>) -> StepOpened {
        let s = self.open_step("implement");
        self.close_implement(&s, verdict, commit, question);
        s
    }

    /// [`Harness::implement`] as the repair of the call `of`, which ends `ok` with `commit`.
    pub fn repair(&self, of: &str, commit: &str) -> StepOpened {
        let s = self.open_step_with("implement", json!({"repair": {"result": of}}));
        self.close_implement(&s, Verdict::Ok, Some(commit), None);
        s
    }

    fn close_implement(&self, s: &StepOpened, verdict: Verdict, commit: Option<&str>, question: Option<&str>) {
        self.session(s);
        let reason = (verdict == Verdict::Failed).then_some("could not build the change");
        let r = Self::change_result(s, verdict, commit, question, reason);
        self.append(|f| reducer::close_result(f, Some(&s.token), r));
    }

    /// Opens verify and closes it with a fixed gate record: `ok` (exit 0) or `rejected`
    /// (exit 101), at `commit`.
    pub fn verify(&self, verdict: Verdict, commit: &str) -> StepOpened {
        let s = self.open_step("verify");
        let (result, exit, reason) = match verdict {
            Verdict::Ok => (GateResult::Pass, 0, None),
            Verdict::Rejected => (GateResult::Fail, 101, Some(GateReason::Exit)),
            _ => panic!("verify helper takes ok or rejected"),
        };
        let entry = gate_entry(&s.dir, result, exit, reason);
        let run = lanefactory::gate::TestsRun {
            verdict,
            gates: vec![entry],
            decided_by: (verdict != Verdict::Ok).then(|| GateRef { gate: "tests".into(), index: 0 }),
            reason: None,
            reports: vec![],
        };
        let (rec, res) = run.events(&s.block, s.attempt, commit, vec![]);
        self.append(|f| reducer::close_check(f, rec, res));
        s
    }

    /// Opens the record step of the engine's own ending ([`Harness::ending`]) and closes it with
    /// a handoff naming the outcome.
    pub fn record(&self) -> StepOpened {
        let s = self.open_record();
        self.close_record(&s);
        s
    }

    /// The same of the ending `lane.finish()`; without `review` it waives the review.
    pub fn finish(&self, review: bool) -> StepOpened {
        let s = self.open_step_with("finish", if review { json!({}) } else { json!({"review": false}) });
        self.close_record(&s);
        s
    }

    /// The same of the ending `lane.fail(reason)`.
    pub fn fail(&self, reason: &str) -> StepOpened {
        let s = self.open_step_with("fail", json!({"reason": reason}));
        self.close_record(&s);
        s
    }

    /// Closes the open record step `s`.
    pub fn close_record(&self, s: &StepOpened) {
        let outcome = s.ending.as_ref().expect("a record step has its ending").outcome;
        let handoff = format!("# Handoff\n\noutcome: {outcome}\n");
        let r = StepResult {
            block: s.block.clone(),
            kind: BlockType::Op,
            attempt: s.attempt,
            verdict: Verdict::Ok,
            by: ResultBy::Driver,
            reason: None,
            artifacts: vec![Artifact::file("handoff", "handoff.md", handoff.as_bytes())],
            files: vec![],
            detail: ResultDetail::Record(RecordDetail { outcome }),
        };
        self.append(|f| reducer::close_result(f, None, r));
    }

    pub fn set_outcome(&self) {
        self.append(reducer::set_outcome);
    }

    pub fn interrupt(&self, s: &StepOpened, reason: InterruptReason) {
        let step = StepRef { block: s.block.clone(), attempt: s.attempt };
        let (exit, signal) = match reason {
            InterruptReason::NoResult => (Some(0), None),
            InterruptReason::Timeout => (None, Some(15)),
            _ => (None, None),
        };
        self.append(|f| reducer::interrupt(f, &step, reason, exit, signal, 30));
    }

    pub fn cancel(&self) -> Appended {
        self.append(reducer::cancel)
    }

    /// `resume-build`'s append.
    pub fn reopen(&self, answer: Option<&str>) -> Appended {
        self.try_reopen(answer).unwrap_or_else(|e| panic!("reopen: {e}"))
    }

    pub fn try_reopen(&self, answer: Option<&str>) -> Result<Appended, log::AppendError> {
        let at = continues_at(&self.fold());
        self.try_append(|f| reducer::reopen(f, answer, Some(&at), None))
    }
}

/// One line per prefix of the log (prefix length 0 to n): the fold (without the
/// `build.created` data), the final line with no driver running, and `start-build`'s exit
/// code for the outcome.
pub fn prefix_states(log_bytes: &[u8]) -> Vec<u8> {
    let snap = log::scan(log_bytes).expect("golden log scans");
    let mut out = Vec::new();
    for k in 0..=snap.events.len() {
        let fold = Fold::of(&snap.events[..k]).expect("every prefix folds");
        let mut v = serde_json::to_value(&fold).unwrap();
        v.as_object_mut().unwrap().remove("build");
        let line = serde_json::json!({
            "prefix": k,
            "fold": v,
            "final": FinalLine::of(&fold, false),
            "exit": start_build_exit(fold.outcome),
        });
        out.extend_from_slice(serde_json::to_string(&line).unwrap().as_bytes());
        out.push(b'\n');
    }
    out
}

/// Runs git in `dir` for test fixtures: no global or system config, a fixed identity, no
/// inherited repository variables. Panics on failure; returns trimmed stdout.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=lanefactory-test", "-c", "user.email=test@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Writes `name` in the worktree and commits it; the new commit's hash.
pub fn commit_file(wt: &Path, name: &str, content: &str) -> String {
    std::fs::write(wt.join(name), content).unwrap();
    git(wt, &["add", name]);
    git(wt, &["commit", "-q", "-m", &format!("change {name}")]);
    git(wt, &["rev-parse", "HEAD"])
}

/// A repository at `<root>/worktrees/<ID>` on branch `lanefactory/<ID>` with one commit;
/// its path and that commit (the build's base).
pub fn init_worktree(root: &Path) -> (PathBuf, String) {
    let wt = root.join("worktrees").join(ID);
    std::fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", &format!("lanefactory/{ID}")]);
    let base = commit_file(&wt, "README", "base\n");
    (wt, base)
}

/// A `lanefactory mcp-server` process for one step, spoken to line by line.
pub struct McpClient {
    pub child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    /// Every line read so far.
    pub seen: Vec<serde_json::Value>,
    /// Replies read but not yet claimed by [`McpClient::wait_for`] (calls run concurrently,
    /// so replies can come out of order).
    unclaimed: Vec<serde_json::Value>,
}

impl McpClient {
    /// Starts the server with only `PATH` and the four step variables.
    pub fn start(root: &Path, step: &str, token: &str) -> Self {
        Self::start_for(root, step, token, None)
    }

    /// [`McpClient::start`], for one of several reviewers when `reviewer` names it.
    pub fn start_for(root: &Path, step: &str, token: &str, reviewer: Option<&str>) -> Self {
        use std::process::{Command, Stdio};
        let mut child = Command::new(env!("CARGO_BIN_EXE_lanefactory"))
            .arg("mcp-server")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("LANEFACTORY_HOME", root)
            .env("LANEFACTORY_BUILD", ID)
            .env("LANEFACTORY_STEP", step)
            .env("LANEFACTORY_TOKEN", token)
            .envs(reviewer.map(|r| ("LANEFACTORY_REVIEWER", r)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start mcp-server");
        let stdin = child.stdin.take();
        let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, stdout, seen: vec![], unclaimed: vec![] }
    }

    /// Writes raw bytes to the server's stdin.
    pub fn write(&mut self, bytes: &[u8]) {
        use std::io::Write;
        let w = self.stdin.as_mut().expect("stdin open");
        w.write_all(bytes).unwrap();
        w.flush().unwrap();
    }

    pub fn send(&mut self, msg: &serde_json::Value) {
        let mut line = serde_json::to_vec(msg).unwrap();
        line.push(b'\n');
        self.write(&line);
    }

    /// The reply with `id`: one read earlier and not yet claimed, else the next with that id
    /// (others read on the way are kept for later calls).
    pub fn wait_for(&mut self, id: i64) -> serde_json::Value {
        use std::io::BufRead;
        if let Some(i) = self.unclaimed.iter().position(|v| v["id"] == id) {
            return self.unclaimed.remove(i);
        }
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "the server closed stdout before answering {id}");
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            self.seen.push(v.clone());
            if v["id"] == id {
                return v;
            }
            self.unclaimed.push(v);
        }
    }

    pub fn request(&mut self, id: i64, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.send(&serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.wait_for(id)
    }

    pub fn initialize(&mut self) {
        let r = self.request(
            0,
            "initialize",
            serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert!(r["result"]["protocolVersion"].is_string(), "{r}");
        self.send(&serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    /// Calls a tool; the reply's (text, isError).
    pub fn call(&mut self, id: i64, tool: &str, args: serde_json::Value) -> (String, bool) {
        let r = self.request(id, "tools/call", serde_json::json!({"name": tool, "arguments": args}));
        tool_text(&r)
    }

    /// Closes stdin, reads the rest of stdout, waits for the exit; the exit code.
    pub fn finish(mut self) -> (Option<i32>, Vec<serde_json::Value>) {
        use std::io::BufRead;
        drop(self.stdin.take());
        let mut seen = std::mem::take(&mut self.seen);
        for line in (&mut self.stdout).lines() {
            seen.push(serde_json::from_str(&line.unwrap()).unwrap());
        }
        (self.child.wait().unwrap().code(), seen)
    }
}

/// The (text, isError) of a `tools/call` reply.
pub fn tool_text(reply: &serde_json::Value) -> (String, bool) {
    let r = &reply["result"];
    assert_eq!(r["content"].as_array().map(Vec::len), Some(1), "{reply}");
    (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"] == true)
}
