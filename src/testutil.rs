//! Helpers for in-crate tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

use crate::event::{
    BuildCreated, Event, EventData, LOG_VERSION, MAIN_REPO, Outcome, ReopenReason, RepoEntry, ResultBy, ResultDetail, ScriptFile, SetupDetail, Snapshot,
    StepResult, Verdict,
};
use crate::fold::Fold;
use crate::history::{History, call_id};
use crate::reducer;
use crate::replay::Request;
use crate::rules::{self, Ruled};
use crate::scriptchooser::{Script, ScriptChooser};
use crate::work::{BlockType, Work};

/// A fresh folder under the system temp folder, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!("lanefactory-unit-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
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

/// Runs git in `dir`, without the settings of the user; it must pass.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::util::git_command(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("UTF-8").trim().to_string()
}

/// A repository in `dir` with two commits, which it returns; the second changes `a.txt`.
pub fn two_commits(dir: &Path) -> (String, String) {
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join(".gitattributes"), "*.txt diff=odd\n").unwrap();
    let commit = |text: &str| {
        std::fs::write(dir.join("a.txt"), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", text.trim()]);
        git(dir, &["rev-parse", "HEAD"])
    };
    (commit("one\n"), commit("two\n"))
}

/// Settings of a user, written to the repository `dir` alone, that change what git prints
/// ([`two_commits`] names the text conversion).
pub fn odd_settings(dir: &Path) {
    for (key, value) in [
        ("diff.external", "echo external"),
        ("diff.odd.textconv", "echo converted"),
        ("color.ui", "always"),
        ("log.showSignature", "true"),
        ("status.showUntrackedFiles", "no"),
    ] {
        git(dir, &["config", key, value]);
    }
}

/// The `build.created` of a build `id` with the base commit `base` and no session limit.
pub fn created(id: &str) -> BuildCreated {
    BuildCreated {
        id: id.into(),
        lane: "l.py".into(),
        lane_hash: "h".into(),
        repos: vec![RepoEntry {
            name: MAIN_REPO.into(),
            repo: "/r/.git".into(),
            root_commit: "r".into(),
            target: "main".into(),
            base: "base".into(),
            branch: format!("lanefactory/{id}"),
            profile_sha256: "p".into(),
        }],
        state_root: "/s".into(),
        goal_sha256: "g".into(),
        tool: "t".into(),
        merge: false,
        merge_tests: false,
        review_first: false,
        review_brief: None,
        agents: vec![],
        script: Some(ScriptFile { file: "script/lane/l.py".into(), api: 1 }),
        max_sessions: None,
        args: Default::default(),
    }
}

/// Applies `data` as the next event of the log.
pub fn apply(fold: &mut Fold, data: EventData) -> Result<(), String> {
    fold.apply(&Event { v: LOG_VERSION, seq: fold.last_seq + 1, ts: "t".into(), data })
}

/// What the engine does with the request `lane.<op>(args)` labelled `label` of a script,
/// which has `reviewers`. No script runs: the test says what it asks for, the engine's own code
/// answers ([`ScriptChooser::answer`], [`rules::settle`]). The setup, a limit that stands and a
/// question come before whatever is asked for.
pub fn ruled(fold: &Fold, label: &str, op: &str, args: Value, reviewers: &[&str]) -> Ruled {
    let Value::Object(args) = args else { panic!("arguments are an object: {args}") };
    let history = History::of(fold, |_| Ok(Default::default())).unwrap();
    let uses = history.finished.iter().filter(|c| c.label == label).count() as u32;
    let request = Request { call: call_id(label, uses + 1), op: op.into(), args, line: Some("l.py:2".into()) };
    let base = Snapshot::of_only_repo(&fold.build.as_ref().expect("a created build").only_repo().base);
    let chooser = ScriptChooser::new(Script {
        reviewers: reviewers.iter().map(|r| r.to_string()).collect(),
        ..Script::new("never-run.py".into(), "l.py".into(), "goal", base, Box::new(|_, _| Ok(vec![])))
    });
    rules::settle(fold, chooser.answer(&request, &history))
}

/// The first `ok` result of the setup.
pub fn setup_ok() -> StepResult {
    StepResult {
        block: rules::SETUP.into(),
        kind: BlockType::Op,
        attempt: 1,
        verdict: Verdict::Ok,
        by: ResultBy::Driver,
        reason: None,
        artifacts: vec![],
        files: vec![],
        detail: ResultDetail::Setup(SetupDetail { worktrees: Default::default(), definitions: Default::default() }),
    }
}

/// The fold of a build whose setup is done; the head is the base commit.
pub fn set_up(created: BuildCreated) -> Fold {
    let mut fold = Fold::default();
    for data in reducer::create(&fold, created).unwrap() {
        apply(&mut fold, data).unwrap();
    }
    let Ruled::Call(setup) = ruled(&fold, "any", "check", serde_json::json!({}), &[]) else { panic!("no setup") };
    assert_eq!((setup.label.as_str(), setup.op), (rules::SETUP, Work::Setup));
    let step = reducer::open_call(&fold, &setup, "t").unwrap();
    apply(&mut fold, EventData::StepOpened(step)).unwrap();
    for data in reducer::close_result(&fold, None, setup_ok()).unwrap() {
        apply(&mut fold, data).unwrap();
    }
    fold
}

/// The log of a finished build of a TOML lane, as an older lanefactory wrote it.
pub fn older_events() -> Vec<Event> {
    let log = include_str!("../tests/fixtures/v4-feature/events.jsonl");
    log.lines().map(|l| Event::parse_line(l.as_bytes()).unwrap()).collect()
}

/// A log line with this content.
pub fn event(data: EventData) -> Event {
    Event { v: LOG_VERSION, seq: 1, ts: "t".into(), data }
}

/// The end of a build with this question.
pub fn blocked(question: &str) -> EventData {
    EventData::OutcomeSet(crate::event::OutcomeSet {
        outcome: Outcome::Blocked,
        verify: crate::event::VerifyLevel::None,
        review: crate::event::Review::Unreviewed,
        origin: None,
        limit_kind: None,
        question: Some(question.into()),
        snapshot: crate::event::Snapshot::of_only_repo("c"),
        by: crate::event::OutcomeBy::Driver,
        after: None,
    })
}

/// A resume of such a build.
pub fn reopened(reason: ReopenReason, answer: Option<&str>) -> EventData {
    EventData::Reopened(crate::event::Reopened {
        reason,
        block: "design".into(),
        answer: answer.map(str::to_string),
        after: Some(Outcome::Blocked),
        max_sessions: None,
    })
}
