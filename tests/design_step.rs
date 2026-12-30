//! The design step's `result` through the real `lanefactory mcp-server` (M2 contract
//! section 5, test 3): an accepted note copied, linted, hashed and moved to
//! `design.md` in its step folder; each refusal of the draft, the lint and the start checks, with the step left
//! open and the worktree draft in place; `blocked` keeping the draft in the step folder; and
//! the boundaries of the acceptance (a failed append, a leftover copy).

mod common;

use std::path::PathBuf;

use common::*;
use lanefactory::design::{BLOCKED_DRAFT, DRAFT_PATH, LINT_COPY};
use lanefactory::event::*;
use serde_json::{Value, json};

/// A feature-lane build at design attempt 1 with a session recorded and a real worktree.
struct Design {
    h: Harness,
    wt: PathBuf,
    base: String,
    step: StepOpened,
}

const NOTE: &str = "## Problem\nRequests fail on a flaky network.\n\n## Approach\nRetry three times.\n\n\
## Files\n- README\n- src/retry.rs (new)\n\n## Acceptance\n- a request is tried three times\n\n## Out of scope\nBackoff.\n";

impl Design {
    fn new(tag: &str) -> Self {
        let h = Harness::with_lane(tag, "feature");
        let (wt, base) = init_worktree(h.tmp.path());
        h.create_at(&base);
        h.driver_started();
        h.setup_ok();
        let step = h.open_step("design");
        h.session(&step);
        Self { h, wt, base, step }
    }

    fn client(&self) -> McpClient {
        let name = self.step.dir.rsplit('/').next().unwrap().to_string();
        let mut c = McpClient::start(self.h.tmp.path(), &name, &self.step.token);
        c.initialize();
        c
    }

    fn draft(&self) -> PathBuf {
        self.wt.join(DRAFT_PATH)
    }

    fn write_draft(&self, text: &str) {
        std::fs::create_dir_all(self.wt.join(".lanefactory")).unwrap();
        std::fs::write(self.draft(), text).unwrap();
    }

    fn step_dir(&self) -> PathBuf {
        self.h.paths.resolve(&self.step.dir)
    }

    /// Where the accepted note goes, relative to the build folder and whole.
    fn note(&self) -> (String, PathBuf) {
        let rel = format!("{}/design.md", self.step.dir);
        let path = self.h.paths.resolve(&rel);
        (rel, path)
    }

    fn results(&self) -> Vec<StepResult> {
        lanefactory::log::read(&self.h.paths.events())
            .unwrap()
            .events
            .into_iter()
            .filter_map(|e| match e.data {
                EventData::StepResult(r) if r.block == "design" => Some(r),
                _ => None,
            })
            .collect()
    }

    fn refused(&self) -> Vec<Value> {
        match std::fs::read_to_string(self.step_dir().join("refused.jsonl")) {
            Ok(t) => t.lines().map(|l| serde_json::from_str(l).unwrap()).collect(),
            Err(_) => vec![],
        }
    }

    /// Calls `result` with `args`, expects a refusal containing `want`, with nothing
    /// appended, the step open and the worktree draft (if any) unchanged.
    fn expect_refused(&self, c: &mut McpClient, id: i64, args: Value, want: &str) {
        let before = self.h.bytes();
        let draft = std::fs::read(self.draft()).ok();
        let (text, err) = c.call(id, "result", args);
        assert!(err && text.starts_with("refused: ") && text.contains(want), "{want}: {text}");
        assert_eq!(self.h.bytes(), before, "nothing appended: {want}");
        assert!(self.h.fold().open.is_some(), "the step stays open: {want}");
        assert_eq!(std::fs::read(self.draft()).ok(), draft, "the worktree draft stays: {want}");
    }
}

fn ok() -> Value {
    json!({"status": "ok", "summary": "retry design"})
}

fn design(r: &StepResult) -> &DesignDetail {
    match &r.detail {
        ResultDetail::Design(d) => d,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_accepted_note_is_copied_linted_hashed_and_moved() {
    let d = Design::new("design-ok");
    d.write_draft(NOTE);
    let mut c = d.client();
    assert_eq!(c.call(1, "result", ok()), ("accepted".to_string(), false));
    c.finish();
    let results = d.results();
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert_eq!((r.kind, r.verdict, r.by, r.reason.as_deref()), (lanefactory::work::BlockType::Author, Verdict::Ok, ResultBy::Mcp, None));
    let dd = design(r);
    assert_eq!(dd.question, None);
    let (note, stored) = d.note();
    assert_eq!(note, "steps/02-design-a1/design.md");
    assert_eq!(r.artifacts, [Artifact::file("note", &note, NOTE.as_bytes())]);
    assert_eq!((dd.summary.as_str(), dd.result.clone()), ("retry design", format!("{}/result.json", d.step.dir)));
    assert_eq!(std::fs::read_to_string(stored).unwrap(), NOTE);
    assert!(!d.h.paths.resolve("design.md").exists(), "the build folder has none");
    assert!(!d.draft().exists(), "the worktree draft is removed after the append");
    assert!(!d.step_dir().join(LINT_COPY).exists(), "the copy became design.md");
    assert_eq!(git(&d.wt, &["status", "--porcelain"]), "", "the worktree is clean");
    let fold = d.h.fold();
    assert_eq!(d.h.finished(), ["setup", "design"]);
    assert_eq!(fold.head, Some(Snapshot::of_only_repo(&d.base)), "a design moves no commit");
    assert_eq!(fold.artifact("note").and_then(|n| n.path.as_deref()), Some(note.as_str()));
    let rj: Value = serde_json::from_slice(&std::fs::read(d.step_dir().join("result.json")).unwrap()).unwrap();
    assert_eq!((rj["block"].as_str(), rj["status"].as_str(), &rj["commit"]), (Some("design"), Some("ok"), &Value::Null));
}

#[test]
fn every_lint_problem_is_refused_and_the_corrected_draft_is_accepted_in_the_same_session() {
    let d = Design::new("design-lint");
    let mut c = d.client();
    let bad = NOTE.replace("## Approach\n", "## Plan\n").replace("- README\n", "- README\n- src/gone.rs\n- ../x\n");
    d.write_draft(&bad);
    d.expect_refused(
        &mut c,
        1,
        ok(),
        "the design note .lanefactory/design.draft.md does not pass the design check: no `## Approach` heading line; \
         `## Files` path `src/gone.rs` is not a file at the start commit; mark a new file `(new)`; \
         `## Files` path `../x` is not a normalised path relative to the repository root",
    );
    d.write_draft("");
    d.expect_refused(&mut c, 2, ok(), "design check: the note is empty");
    d.write_draft(&"x".repeat(12_001));
    d.expect_refused(&mut c, 3, ok(), "design check: the note is more than 12000 bytes; shorten it");
    std::fs::write(d.draft(), b"## Problem\n\xff\n").unwrap();
    d.expect_refused(&mut c, 4, ok(), "design check: the note is not UTF-8");
    let many: String = (0..41).map(|i| format!("- f{i}.rs (new)\n")).collect();
    d.write_draft(&NOTE.replace("- README\n", &many));
    d.expect_refused(&mut c, 5, ok(), "`## Files` lists 42 paths, more than 40");
    d.write_draft(&NOTE.replace("Backoff.\n", ""));
    d.expect_refused(&mut c, 6, ok(), "the `## Out of scope` section is empty");
    d.expect_refused(&mut c, 7, json!({"status": "ok", "summary": "s", "commit": d.base}), "a design step returns no commit");
    d.write_draft(NOTE);
    assert_eq!(c.call(8, "result", ok()), ("accepted".to_string(), false));
    c.finish();
    assert_eq!(d.refused().len(), 7, "every refused call is recorded");
    assert_eq!(std::fs::read_to_string(d.note().1).unwrap(), NOTE, "the copy of the accepted call, not a leftover");
}

#[test]
fn draft_refusals_missing_symlink_tracked_and_not_a_file() {
    let d = Design::new("design-draft");
    let mut c = d.client();
    d.expect_refused(&mut c, 1, ok(), "the draft .lanefactory/design.draft.md is missing in the worktree; write the design note there");
    assert!(!d.step_dir().join(LINT_COPY).exists(), "nothing is copied before the draft checks");
    let elsewhere = d.h.tmp.path().join("elsewhere.md");
    std::fs::write(&elsewhere, NOTE).unwrap();
    std::fs::create_dir_all(d.wt.join(".lanefactory")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, d.draft()).unwrap();
    d.expect_refused(&mut c, 2, ok(), "is a symlink or inside one");
    std::fs::remove_file(d.draft()).unwrap();
    std::fs::create_dir(d.draft()).unwrap();
    d.expect_refused(&mut c, 3, ok(), "is not a regular file");
    std::fs::remove_dir(d.draft()).unwrap();
    d.write_draft(NOTE);
    git(&d.wt, &["add", "-f", DRAFT_PATH]);
    d.expect_refused(&mut c, 4, ok(), "is tracked by git; the note must stay an untracked file");
    git(&d.wt, &["rm", "-q", "--cached", DRAFT_PATH]);
    assert_eq!(c.call(5, "result", ok()), ("accepted".to_string(), false));
    c.finish();
}

#[test]
fn a_dirty_worktree_or_a_moved_head_or_branch_is_refused() {
    let d = Design::new("design-start");
    let mut c = d.client();
    d.write_draft(NOTE);
    std::fs::write(d.wt.join("README"), "edited\n").unwrap();
    d.expect_refused(&mut c, 1, ok(), "the worktree has changes besides the draft; a design step changes nothing else: M README");
    git(&d.wt, &["checkout", "--", "README"]);
    std::fs::write(d.wt.join("notes.txt"), "x").unwrap();
    d.expect_refused(&mut c, 2, ok(), "changes nothing else: ?? notes.txt");
    std::fs::remove_file(d.wt.join("notes.txt")).unwrap();
    let c1 = commit_file(&d.wt, "retry.txt", "r\n");
    d.expect_refused(&mut c, 3, ok(), &format!("HEAD is at {c1}, not at the start commit {}; a design step makes no commits", d.base));
    // HEAD back at the start commit, detached, with the branch still moved.
    git(&d.wt, &["checkout", "-q", "--detach", &d.base]);
    d.expect_refused(&mut c, 4, ok(), &format!("branch lanefactory/{ID} is at {c1}, not at the start commit"));
    git(&d.wt, &["checkout", "-q", &format!("lanefactory/{ID}")]);
    git(&d.wt, &["reset", "-q", "--hard", &d.base]);
    assert_eq!(c.call(5, "result", ok()), ("accepted".to_string(), false));
    c.finish();
}

#[test]
fn blocked_keeps_the_draft_in_the_step_folder() {
    let d = Design::new("design-blocked");
    let mut c = d.client();
    d.expect_refused(&mut c, 1, json!({"status": "blocked", "summary": "s"}), "status blocked needs a question");
    d.write_draft("## Problem\nhalf done\n");
    // A blocked design is not linted and needs no clean worktree.
    std::fs::write(d.wt.join("notes.txt"), "x").unwrap();
    let q = "Should the retry count be configurable?";
    assert_eq!(c.call(2, "result", json!({"status": "blocked", "summary": "s", "question": q})), ("accepted".to_string(), false));
    c.finish();
    let r = &d.results()[0];
    assert_eq!((r.verdict, design(r).question.as_deref(), r.artifacts.len()), (Verdict::Blocked, Some(q), 0));
    assert_eq!(std::fs::read_to_string(d.step_dir().join(BLOCKED_DRAFT)).unwrap(), "## Problem\nhalf done\n");
    assert!(!d.draft().exists(), "moved out of the worktree");
    assert!(!d.note().1.exists());
    let e = d.h.ending();
    assert_eq!((e.outcome, e.question.as_deref()), (Outcome::Blocked, Some(q)));
}

#[test]
fn blocked_without_a_draft_and_fail_leave_nothing_to_move() {
    let d = Design::new("design-blocked-none");
    let mut c = d.client();
    assert_eq!(c.call(1, "result", json!({"status": "blocked", "summary": "s", "question": "Which?"})), ("accepted".to_string(), false));
    c.finish();
    assert!(!d.step_dir().join(BLOCKED_DRAFT).exists());

    let d = Design::new("design-fail");
    d.write_draft("## Problem\nx\n");
    let mut c = d.client();
    assert_eq!(c.call(1, "result", json!({"status": "fail", "summary": "cannot place it"})), ("accepted".to_string(), false));
    c.finish();
    let r = &d.results()[0];
    assert_eq!((r.verdict, r.reason.as_deref()), (Verdict::Failed, Some("cannot place it")));
    assert!(r.artifacts.is_empty(), "a failed design records nothing");
    assert!(d.draft().exists(), "a failed design leaves its draft");
}

#[test]
fn a_failed_append_leaves_the_worktree_draft_and_the_next_attempt_overwrites_the_copy() {
    let d = Design::new("design-a5");
    // `design.md` as a folder: moving the copy there fails inside the append.
    std::fs::create_dir(d.note().1).unwrap();
    d.write_draft(&NOTE.replace("Backoff.", "Backoff, first try."));
    let mut c = d.client();
    let before = d.h.bytes();
    let (text, err) = c.call(1, "result", ok());
    assert!(err && text.starts_with("refused: "), "{text}");
    assert_eq!(d.h.bytes(), before, "no step.result");
    assert!(d.draft().exists(), "the worktree draft stays");
    assert!(d.step_dir().join(LINT_COPY).exists(), "the leftover copy is harmless");
    std::fs::remove_dir(d.note().1).unwrap();
    d.write_draft(NOTE);
    assert_eq!(c.call(2, "result", ok()), ("accepted".to_string(), false));
    c.finish();
    let (note, stored) = d.note();
    assert_eq!(std::fs::read_to_string(stored).unwrap(), NOTE);
    assert_eq!(d.results()[0].artifacts, [Artifact::file("note", &note, NOTE.as_bytes())]);
}
