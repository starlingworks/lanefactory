//! Brief goldens (M2 contract section 6, test 4 for the design, implement and review steps): one
//! brief per step kind and per repair cause with fixed inputs, compared byte for byte with
//! `tests/fixtures/golden/brief/` (`LANEFACTORY_BLESS=1` rewrites them). Then every brief of real
//! builds on the fake runtime, which pins what a session is told and not only how it reads:
//! `tests/fixtures/golden/brief-builds/`, a file per build.

mod common;

use std::path::Path;

use common::world::*;
use common::{check_fixture, commit_file};
use lanefactory::brief::{
    AcceptedReview, AgentText, Answer, Brief, DesignText, Diff, DigestText, Draft, ENDING_UNCHANGED, EarlierFindings, FailedTests, FileLine, GateLine, Gates,
    Given, INPUT_CAP, Input, Repair, RepairReply, Rerun, ReviewRepair, RunRepair, StepKind,
};
use lanefactory::event::{Finding, GateResult, Severity, StepRef};
use serde_json::{Value, json};

const GOAL: &str = "Add retry to the HTTP client: three tries, then the error.\n";
const HEAD: &str = "1111111111111111111111111111111111111111";
const NOTE: &str = "## Problem\nRequests fail on a flaky network.\n\n## Approach\nWrap `send` in a loop of three tries.\n\n\
## Files\n- src/client.rs\n- src/retry.rs (new)\n\n## Acceptance\n- a request is tried three times\n- the last error is returned\n\n\
## Out of scope\nBackoff.\n";

fn base(kind: StepKind) -> Brief<'static> {
    Brief {
        kind,
        role: match kind {
            StepKind::Design => lanefactory::texts::ROLE_DESIGN,
            StepKind::Author => lanefactory::texts::ROLE_AUTHOR,
            StepKind::Change => lanefactory::texts::ROLE_IMPLEMENT,
            StepKind::Review => lanefactory::texts::ROLE_REVIEW,
        },
        agent: None,
        goal: GOAL,
        goal_path: Path::new("/state/builds/b/goal.md"),
        review_brief: None,
        given: &NOTHING,
        answers: &[],
        draft: None,
        design: None,
        files: &[],
        repair: None,
        run_repair: None,
        review_repair: None,
        gates: None,
        untested: false,
        diff: None,
        earlier: None,
        review_first: false,
        accepted: None,
        failed_tests: None,
        quick_check: None,
        worktree: Path::new("/state/worktrees/b"),
        branch: "lanefactory/b",
        head: HEAD,
        reviewers: 1,
        rerun: Rerun::No,
    }
}

/// What a script gives a call without a `prompt`, `inputs` or a `schema`.
static NOTHING: Given = Given { prompt: None, design: None, inputs: vec![], schema: None };

/// The goldens of change steps recorded before [`ENDING_UNCHANGED`] followed every one: these
/// bytes are compared without it, which has to be there.
const WITHOUT_UNCHANGED: &[&str] = &[
    "implement",
    "implement-agent",
    "implement-quick-check",
    "implement-repair-digest",
    "implement-repair-gate",
    "implement-repair-gate-after-review",
    "implement-repair-gate-quick-check",
    "implement-repair-review",
    "implement-repair-run",
    "implement-repair-untracked",
];

fn check(name: &str, b: &Brief<'_>) {
    let mut text = b.render().unwrap();
    if WITHOUT_UNCHANGED.contains(&name) {
        text = text.strip_suffix(ENDING_UNCHANGED).unwrap_or_else(|| panic!("{name}: {text}")).to_string();
    }
    // Recorded when the files were still there at the repair.
    if name == "implement-repair-untracked" {
        let now = "The untracked files, listed under UNTRACKED in the digest, have been removed from the worktree. In your commit either";
        let then = "The untracked files are listed under UNTRACKED in the digest and are still in the worktree. Delete them, and in your commit either";
        assert_eq!(text.matches(now).count(), 1, "{text}");
        text = text.replace(now, then);
    }
    check_fixture(&format!("golden/brief/{name}.md"), text.as_bytes());
}

#[test]
fn design_step_briefs() {
    check("design", &base(StepKind::Design));
    let answers = [Answer { question: "Should the retry count be configurable?".into(), answer: "No, three is fine.".into() }];
    let draft = Draft { text: "## Problem\nRequests fail.\n".into(), cut: false, path: "/state/builds/b/steps/02-design-a1/design.draft.md".into() };
    let mut b = base(StepKind::Design);
    b.answers = &answers;
    b.draft = Some(&draft);
    check("design-answered", &b);
}

#[test]
fn implement_step_briefs() {
    let design = DesignText { text: NOTE.into(), path: "/state/builds/b/design.md".into() };
    let files = [FileLine { path: "src/client.rs".into(), lines: Some(212) }, FileLine { path: "src/retry.rs".into(), lines: None }];
    let mut b = base(StepKind::Change);
    b.design = Some(&design);
    b.files = &files;
    check("implement", &b);
    let repair = Repair {
        step: StepRef { block: "verify".into(), attempt: 1 },
        gate: "tests".into(),
        index: 0,
        argv: vec!["cargo".into(), "test".into()],
        exit: Some(101),
        signal: None,
        digest: None,
        untracked: false,
        selected: false,
        report_path: None,
        out_tail: "test retry::three_tries ... FAILED\nassertion failed: tries == 3\n".into(),
        out_cut: false,
        out_path: "/state/builds/b/steps/04-verify-a1/gates/0-tests.out".into(),
        events_path: "/state/builds/b/events.jsonl".into(),
    };
    b.repair = Some(&repair);
    check("implement-repair-gate", &b);
    // A selected entry: what it reported, and that a failure of another cause needs no commit.
    let reported = Repair {
        argv: vec!["python3".into(), ".lanefactory/gate.py".into()],
        exit: Some(1),
        selected: true,
        report_path: Some("/state/builds/b/steps/04-verify-a1/gates/0-tests.report.json".into()),
        digest: Some(DigestText {
            text: "RESULT: fail exit 1\nSUMMARY: 1 of 214 tests failed\nTESTS: 214\nFAILURES: 1\n1. three_tries: expected 3, found 2 | src/retry.rs:9\n".into(),
            cut: false,
            found: true,
            path: "/state/builds/b/steps/04-verify-a1/gates/0-tests.digest.md".into(),
        }),
        ..repair.clone()
    };
    b.repair = Some(&reported);
    check("implement-repair-selected", &b);
    b.repair = Some(&repair);
    // With the profile's `quick_check`, on the first attempt and on a repair.
    let argv = ["python3", ".lanefactory/select-tests.py"].map(String::from);
    b.quick_check = Some(&argv);
    check("implement-repair-gate-quick-check", &b);
    b.repair = None;
    check("implement-quick-check", &b);
}

/// What a lane script gives a change step: its prompt and its inputs after the goal, a design
/// among them as `# Design`, and that the step may find nothing to do.
#[test]
fn a_script_gives_instructions_and_inputs() {
    let design = DesignText { text: NOTE.into(), path: "/state/builds/b/steps/02-design-a1/design.md".into() };
    let files = [FileLine { path: "src/client.rs".into(), lines: Some(212) }, FileLine { path: "src/retry.rs".into(), lines: None }];
    let input = |title: &str, body: &str, whole: &str, fenced| Input { title: title.into(), body: body.into(), whole: whole.into(), cut: false, fenced };
    let given = Given {
        prompt: Some("Work on `src/client.rs` only.".into()),
        design: Some(design.clone()),
        inputs: vec![
            input(
                "the result of `core/review` (review)",
                "Verdict: rejected\nSummary: One problem.\nFindings:\n- blocking (src/retry.rs:14): The last error is dropped.\n",
                "/state/builds/b/steps/05-core-review-a1/result.json",
                false,
            ),
            input("a text", "# Not a section\nKeep the API.", "/state/builds/b/steps/06-implement-a1/call.json", true),
            input("the file style.md of the lane", "Short names.\n", "/state/builds/b/script/lane/style.md", true),
        ],
        schema: None,
    };
    let mut b = base(StepKind::Change);
    b.given = &given;
    b.design = Some(&design);
    b.files = &files;
    check("script-inputs", &b);

    let long = Given { inputs: vec![input("a text", &"é".repeat(INPUT_CAP + 1), "/s/call.json", true)], ..Given::default() };
    b.given = &long;
    let text = b.render().unwrap();
    assert!(text.contains("\n# Inputs [partial]\n"));
    assert_eq!(text.matches('é').count(), INPUT_CAP);
    assert!(text.contains("[The input is cut at 6000 characters; the whole is in /s/call.json.]"));
}

/// Task 4: a gate repair with the failure digest, and one after a gate that left untracked
/// files.
#[test]
fn implement_step_after_a_gate_with_a_digest_and_after_untracked_files() {
    let mut b = base(StepKind::Change);
    let repair = Repair {
        step: StepRef { block: "verify".into(), attempt: 1 },
        gate: "tests".into(),
        index: 0,
        argv: vec!["cargo".into(), "test".into()],
        exit: Some(101),
        signal: None,
        digest: Some(DigestText {
            text: "RESULT: fail exit 101\nTOTALS: 4 passed, 1 failed, 0 ignored\nFAILURES: 1\n\
1. retry::tests::three_tries | src/retry.rs:41\n   assertion `left == right` failed\n     left: 2\n    right: 3\n"
                .into(),
            cut: false,
            found: true,
            path: "/state/builds/b/steps/03-verify-a1/gates/0-tests.digest.md".into(),
        }),
        untracked: false,
        selected: false,
        report_path: None,
        out_tail: "test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n".into(),
        out_cut: true,
        out_path: "/state/builds/b/steps/03-verify-a1/gates/0-tests.out".into(),
        events_path: "/state/builds/b/events.jsonl".into(),
    };
    b.repair = Some(&repair);
    check("implement-repair-digest", &b);
    let untracked = Repair {
        exit: Some(0),
        digest: Some(DigestText {
            text: "RESULT: fail exit 0 (worktree-changed)\nUNTRACKED: 2\n- __pycache__/\n- stray.txt\n".into(),
            cut: false,
            found: false,
            path: "/state/builds/b/steps/03-verify-a1/gates/0-tests.digest.md".into(),
        }),
        untracked: true,
        out_tail: "Ran 3 tests in 0.002s\n\nOK\n".into(),
        out_cut: false,
        ..repair.clone()
    };
    b.repair = Some(&untracked);
    check("implement-repair-untracked", &b);
}

/// A command of a lane as what is repaired: how it ended and both ends of its output, which share
/// the space of a check's output.
#[test]
fn implement_step_after_a_command() {
    let run = RunRepair {
        call: "app/quick".into(),
        argv: vec!["scripts/quick-check".into(), "src/client.rs".into()],
        ended: "exited with code 3".into(),
        start: HEAD.into(),
        commit: None,
        stdout: ("checked 12 files\nsrc/client.rs: retry never stops\n".into(), true),
        stderr: ("warning: no cache\n".into(), false),
        stdout_path: "/state/builds/b/runs/0f/stdout.txt".into(),
        stderr_path: "/state/builds/b/runs/0f/stderr.txt".into(),
        call_path: "/state/builds/b/steps/04-app_quick-a1/call.json".into(),
    };
    let mut b = base(StepKind::Change);
    b.run_repair = Some(&run);
    check("implement-repair-run", &b);

    let text = |run: &RunRepair, goal: &'static str| {
        let mut b = base(StepKind::Change);
        (b.run_repair, b.goal) = (Some(run), goal);
        b.render().unwrap()
    };
    let shown = |t: &str| (t.matches('ö').count(), t.matches('ä').count());
    let long = |out: usize, err: usize| RunRepair { stdout: ("ö".repeat(out), false), stderr: ("ä".repeat(err), false), ..run.clone() };
    assert_eq!(shown(&text(&long(6000, 6000), GOAL)), (3000, 3000));
    assert_eq!(shown(&text(&long(6000, 100), GOAL)), (5900, 100));
    assert_eq!(shown(&text(&long(100, 6000), GOAL)), (100, 5900));
    let empty = text(&RunRepair { commit: Some(BASE.into()), ..long(0, 0) }, GOAL);
    assert!(
        empty.contains("\n# Repair\n") && empty.contains("Its stdout is empty.") && empty.contains(&format!("committed what it changed as {BASE}.")),
        "{empty}"
    );
    let argv = text(&RunRepair { argv: vec!["x".repeat(3000)], ..long(1, 1) }, GOAL);
    assert!(
        argv.contains("# Repair [partial]") && argv.contains("an argument list of 3004 characters (in /state/builds/b/steps/04-app_quick-a1/call.json)"),
        "{argv}"
    );
}

const BASE: &str = "0000000000000000000000000000000000000000";
/// The commit the first review round judged.
const REVIEWED: &str = "2222222222222222222222222222222222222222";

fn finding(severity: Severity, text: &str, location: Option<&str>) -> Finding {
    Finding { severity, text: text.into(), location: location.map(str::to_string), reviewer: None }
}

fn blocking() -> Vec<Finding> {
    vec![
        finding(Severity::Blocking, "The last error is dropped: `send` returns the first error after three tries.", Some("src/retry.rs:14")),
        finding(Severity::Blocking, "No test covers a request that fails twice and then succeeds.", None),
    ]
}

#[test]
fn implement_step_after_a_review_rejection() {
    let design = DesignText { text: NOTE.into(), path: "/state/builds/b/design.md".into() };
    let files = [FileLine { path: "src/client.rs".into(), lines: Some(212) }, FileLine { path: "src/retry.rs".into(), lines: None }];
    let mut findings = blocking();
    findings.push(finding(Severity::Minor, "`tries` could be a constant.", Some("src/retry.rs:3")));
    let (blocking, minor) = findings.into_iter().partition(|f| f.severity == Severity::Blocking);
    let rr = ReviewRepair {
        step: StepRef { block: "review".into(), attempt: 1 },
        commit: HEAD.into(),
        blocking,
        minor,
        result_path: "/state/builds/b/steps/05-review-a1/result.json".into(),
    };
    let mut b = base(StepKind::Change);
    b.design = Some(&design);
    b.files = &files;
    b.review_repair = Some(&rr);
    check("implement-repair-review", &b);
}

#[test]
fn review_step_briefs() {
    let design = DesignText { text: NOTE.into(), path: "/state/builds/b/design.md".into() };
    let gates = Gates {
        step: StepRef { block: "verify".into(), attempt: 1 },
        events_path: "/state/builds/b/events.jsonl".into(),
        lines: vec![GateLine {
            gate: "tests".into(),
            index: 0,
            argv: vec!["cargo".into(), "test".into()],
            result: GateResult::Pass,
            duration_ms: 12_345,
            selected: None,
        }],
    };
    let diff = Diff {
        base: BASE.into(),
        head: HEAD.into(),
        whole: None,
        stat: " src/client.rs |  4 +++-\n src/retry.rs  | 20 ++++++++++++++++++++\n 2 files changed, 23 insertions(+), 1 deletion(-)\n".into(),
        patch: "diff --git a/src/retry.rs b/src/retry.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/retry.rs\n@@ -0,0 +1,2 @@\n+pub const TRIES: u32 = 3;\n+// retry loop\n".into(),
        patch_cut: false,
    };
    let mut b = base(StepKind::Review);
    b.design = Some(&design);
    b.gates = Some(&gates);
    b.diff = Some(&diff);
    check("review", &b);
    let line = |index, tool: &str, selected: Option<&str>, result| GateLine {
        gate: "tests".into(),
        index,
        argv: vec![tool.into()],
        result,
        duration_ms: 2_100,
        selected: selected.map(str::to_string),
    };
    let mixed = Gates {
        lines: vec![
            line(0, "quick", Some("partial"), GateResult::NoAnswer),
            line(1, "other", Some("no result (timeout)"), GateResult::Error),
            line(2, "full", None, GateResult::Pass),
        ],
        ..gates.clone()
    };
    b.gates = Some(&mixed);
    check("review-selected", &b);
    b.gates = Some(&gates);
    // Round 2 shows the change since the reviewed commit and the whole-change
    // command.
    let increment = Diff {
        base: REVIEWED.into(),
        head: HEAD.into(),
        whole: Some(BASE.into()),
        stat: " src/retry.rs | 6 ++++--\n 1 file changed, 4 insertions(+), 2 deletions(-)\n".into(),
        patch: "diff --git a/src/retry.rs b/src/retry.rs\n--- a/src/retry.rs\n+++ b/src/retry.rs\n@@ -12,2 +12,4 @@\n-    return first;\n+    return last;\n"
            .into(),
        patch_cut: false,
    };
    b.diff = Some(&increment);
    let earlier = EarlierFindings {
        step: StepRef { block: "review".into(), attempt: 1 },
        commit: REVIEWED.into(),
        blocking: blocking(),
        reply: Some(RepairReply {
            step: StepRef { block: "implement".into(), attempt: 2 },
            summary: "Kept the first finding's code: the design asks for the first error.".into(),
            responses: vec!["The design's Acceptance says the last error; fixed in src/retry.rs.".into(), "Added tests/retry.rs.".into()],
            result_path: "/state/builds/b/steps/06-implement-a2/result.json".into(),
        }),
    };
    b.earlier = Some(&earlier);
    check("review-round2", &b);
    // A rebuttal-only repair: nothing changed since the reviewed commit.
    let unchanged = Diff { base: HEAD.into(), head: HEAD.into(), whole: Some(BASE.into()), stat: String::new(), patch: String::new(), patch_cut: false };
    let rebutted = EarlierFindings {
        commit: HEAD.into(),
        reply: Some(RepairReply {
            step: StepRef { block: "implement".into(), attempt: 2 },
            summary: "Both findings are wrong.".into(),
            responses: vec!["The design's Acceptance asks for the first error.".into(), "tests/retry.rs covers it.".into()],
            result_path: "/state/builds/b/steps/06-implement-a2/result.json".into(),
        }),
        ..earlier.clone()
    };
    b.diff = Some(&unchanged);
    b.earlier = Some(&rebutted);
    check("review-round2-rebuttal", &b);
}

/// What a lane tells a review follows a fixed lead: the part it names is all the review judges.
/// Without a prompt the brief has no such section, and other steps get the prompt alone.
#[test]
fn a_review_is_told_its_part() {
    let diff = Diff {
        base: BASE.into(),
        head: HEAD.into(),
        whole: None,
        stat: " src/client.rs | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)\n".into(),
        patch: "diff --git a/src/client.rs b/src/client.rs\n--- a/src/client.rs\n+++ b/src/client.rs\n@@ -40 +40 @@\n-    send(req)\n+    retry(req)\n".into(),
        patch_cut: false,
    };
    let given = Given { prompt: Some("Do only this part: call `retry` in `src/client.rs`.".into()), ..Given::default() };
    let mut b = base(StepKind::Review);
    (b.given, b.diff, b.untested) = (&given, Some(&diff), true);
    check("review-part", &b);
    let text = b.render().unwrap();
    for words in [
        "\n# Lane instructions\n\nThe lane gave these instructions. They say what this review is to judge. Where they narrow the goal to a part, judge that part only",
        "is the work of other steps and not a finding, neither `blocking` nor `minor`.\n\nDo only this part: call `retry`",
    ] {
        assert!(text.contains(words), "{words}\n{text}");
    }
    b.given = &NOTHING;
    assert!(!b.render().unwrap().contains("Lane instructions"));
    for kind in [StepKind::Design, StepKind::Author, StepKind::Change] {
        let mut b = base(kind);
        b.given = &given;
        assert!(b.render().unwrap().contains("\n# Lane instructions\n\nDo only this part"), "{kind:?}");
    }
}

/// An author step: its instructions, the schema of its `data` uncut, and an ending without a
/// commit. A change step with a schema has the same section before its own ending.
#[test]
fn an_author_is_told_its_data() {
    let schema = serde_json::json!({
        "type": "object",
        "required": ["parts"],
        "properties": {"parts": {"type": "array", "items": {"type": "string"}}},
    });
    let given = Given { prompt: Some("Split the goal into parts.".into()), schema: Some(schema), ..Given::default() };
    let mut b = base(StepKind::Author);
    b.given = &given;
    check("author", &b);
    let author = b.render().unwrap();
    let section = |text: &str| text[text.find("\n# Data\n").unwrap()..text.find("\n# Worktree\n").unwrap()].to_string();
    let mut b = base(StepKind::Change);
    b.given = &given;
    let change = b.render().unwrap();
    assert_eq!(section(&change), section(&author));
    assert!(change.contains("{\"unchanged\": true}"));
    b.given = &NOTHING;
    assert!(!b.render().unwrap().contains("# Data"));
}

/// The direct lane's review brief: no `# Design` (the block takes no `note`), the
/// answers when the build has any; the reviewer judges against the goal alone.
#[test]
fn direct_review_brief() {
    let answers = [Answer { question: "Should the retry count be configurable?".into(), answer: "No, three is fine.".into() }];
    let gates = Gates {
        step: StepRef { block: "verify".into(), attempt: 1 },
        events_path: "/state/builds/b/events.jsonl".into(),
        lines: vec![GateLine {
            gate: "tests".into(),
            index: 0,
            argv: vec!["cargo".into(), "test".into()],
            result: GateResult::Pass,
            duration_ms: 4_321,
            selected: None,
        }],
    };
    let diff = Diff {
        base: BASE.into(),
        head: HEAD.into(),
        whole: None,
        stat: " src/client.rs | 6 ++++--\n 1 file changed, 4 insertions(+), 2 deletions(-)\n".into(),
        patch: "diff --git a/src/client.rs b/src/client.rs\n--- a/src/client.rs\n+++ b/src/client.rs\n@@ -40,2 +40,4 @@\n-    send(req)\n+    for _ in 0..3 {\n+        if let Ok(r) = send(&req) { return Ok(r); }\n+    }\n".into(),
        patch_cut: false,
    };
    let mut b = base(StepKind::Review);
    b.answers = &answers;
    b.gates = Some(&gates);
    b.diff = Some(&diff);
    let text = b.render().unwrap();
    let headings: Vec<&str> = text.lines().filter(|l| l.starts_with("# ")).collect();
    assert_eq!(headings, ["# Role", "# Goal", "# Answers", "# Gates", "# Diff", "# Worktree", "# Ending"]);
    check("direct-review", &b);
}

/// A gate repair after a review repair keeps the open review findings (blocking
/// only, no rebuttal instruction) after the gate content.
#[test]
fn implement_step_after_a_gate_rejection_that_follows_a_review_repair() {
    let design = DesignText { text: NOTE.into(), path: "/state/builds/b/design.md".into() };
    let files = [FileLine { path: "src/client.rs".into(), lines: Some(212) }, FileLine { path: "src/retry.rs".into(), lines: None }];
    let repair = Repair {
        step: StepRef { block: "verify".into(), attempt: 2 },
        gate: "tests".into(),
        index: 0,
        argv: vec!["cargo".into(), "test".into()],
        exit: Some(101),
        signal: None,
        digest: None,
        untracked: false,
        selected: false,
        report_path: None,
        out_tail: "test retry::last_error ... FAILED\nassertion failed: err == last\n".into(),
        out_cut: false,
        out_path: "/state/builds/b/steps/07-verify-a2/gates/0-tests.out".into(),
        events_path: "/state/builds/b/events.jsonl".into(),
    };
    let rr = ReviewRepair {
        step: StepRef { block: "review".into(), attempt: 1 },
        commit: REVIEWED.into(),
        blocking: blocking(),
        minor: vec![finding(Severity::Minor, "`tries` could be a constant.", Some("src/retry.rs:3"))],
        result_path: "/state/builds/b/steps/05-review-a1/result.json".into(),
    };
    let mut b = base(StepKind::Change);
    b.design = Some(&design);
    b.files = &files;
    b.repair = Some(&repair);
    b.review_repair = Some(&rr);
    check("implement-repair-gate-after-review", &b);
}

/// D92: the briefs of a build that has a change reviewed before its full tests: the change step
/// with the quick check, the first review, and the repair and the review after the tests failed on
/// a commit a review had accepted.
#[test]
fn briefs_of_a_build_that_reviews_before_the_tests() {
    let argv = ["python3", ".lanefactory/select-tests.py"].map(String::from);
    let mut b = base(StepKind::Change);
    b.review_first = true;
    b.quick_check = Some(&argv);
    check("implement-quick-check-review-first", &b);

    let repair = Repair {
        step: StepRef { block: "verify".into(), attempt: 1 },
        gate: "tests".into(),
        index: 0,
        argv: vec!["cargo".into(), "test".into()],
        exit: Some(101),
        signal: None,
        digest: None,
        untracked: false,
        selected: false,
        report_path: None,
        out_tail: "test retry::last_error ... FAILED\nassertion failed: err == last\n".into(),
        out_cut: false,
        out_path: "/state/builds/b/steps/05-verify-a1/gates/0-tests.out".into(),
        events_path: "/state/builds/b/events.jsonl".into(),
    };
    let accepted = AcceptedReview { step: StepRef { block: "review".into(), attempt: 1 }, commit: HEAD.into() };
    (b.repair, b.accepted) = (Some(&repair), Some(&accepted));
    check("implement-repair-gate-after-accepted-review", &b);

    let diff = |from: &str, whole: Option<&str>| Diff {
        base: from.into(),
        head: HEAD.into(),
        whole: whole.map(str::to_string),
        stat: " src/retry.rs | 6 ++++--\n 1 file changed, 4 insertions(+), 2 deletions(-)\n".into(),
        patch: "diff --git a/src/retry.rs b/src/retry.rs\n--- a/src/retry.rs\n+++ b/src/retry.rs\n@@ -12,2 +12,4 @@\n-    return first;\n+    return last;\n"
            .into(),
        patch_cut: false,
    };
    let mut b = base(StepKind::Review);
    let whole = diff(BASE, None);
    (b.review_first, b.role, b.untested, b.diff) = (true, lanefactory::texts::ROLE_REVIEW_FIRST, true, Some(&whole));
    check("review-first", &b);

    let failed = |commit: &str| FailedTests {
        accepted: AcceptedReview { step: StepRef { block: "review".into(), attempt: 1 }, commit: commit.into() },
        gates: Gates {
            step: StepRef { block: "verify".into(), attempt: 1 },
            events_path: "/state/builds/b/events.jsonl".into(),
            lines: vec![GateLine {
                gate: "tests".into(),
                index: 0,
                argv: vec!["cargo".into(), "test".into()],
                result: GateResult::Fail,
                duration_ms: 12_345,
                selected: None,
            }],
        },
        selected: false,
        out_path: "/state/builds/b/steps/05-verify-a1/gates/0-tests.out".into(),
    };
    let (since, tests) = (diff(REVIEWED, Some(BASE)), failed(REVIEWED));
    (b.diff, b.failed_tests) = (Some(&since), Some(&tests));
    check("review-first-after-tests", &b);

    // The repair made no commit: the same commit again.
    let (same, tests) = (Diff { stat: String::new(), patch: String::new(), ..diff(HEAD, Some(BASE)) }, failed(HEAD));
    (b.diff, b.failed_tests) = (Some(&same), Some(&tests));
    let text = b.render().unwrap();
    for words in [
        "The commit under review is that same commit: the repair made none.",
        "No change since 1111111111111111111111111111111111111111: the repair made no commit.\n",
    ] {
        assert!(text.contains(words), "{words}\n{text}");
    }
    assert!(!text.contains("already passed") && !text.contains("answered the findings"), "{text}");
    // A record of the commit under review that passed is given as in any build.
    let passed = Gates { lines: vec![GateLine { result: GateResult::Pass, ..tests.gates.lines[0].clone() }], ..tests.gates.clone() };
    (b.gates, b.failed_tests, b.untested) = (Some(&passed), None, false);
    assert!(b.render().unwrap().contains("\n# Gates\n\nThe full test suite ran on the commit under review"));
}

/// A session with the text of an agent file: `# Agent` right after `# Role`.
#[test]
fn briefs_with_an_agent_text() {
    let mut b = base(StepKind::Change);
    b.agent = Some(AgentText { path: ".claude/agents/builder.md", text: "You build features.\n\n## Rules\n\n- Times are in milliseconds.\n" });
    check("implement-agent", &b);
    let diff = Diff {
        base: BASE.into(),
        head: HEAD.into(),
        whole: None,
        stat: " src/client.rs | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)\n".into(),
        patch: "diff --git a/src/client.rs b/src/client.rs\n--- a/src/client.rs\n+++ b/src/client.rs\n@@ -40 +40 @@\n-    send(req)\n+    retry(req)\n".into(),
        patch_cut: false,
    };
    let mut b = base(StepKind::Review);
    b.review_brief = Some("Only risks block.");
    b.diff = Some(&diff);
    b.agent = Some(AgentText { path: ".claude/agents/reviewer.md", text: "You review changes.\n\n## Checklist\n\n- Times are in milliseconds." });
    check("review-agent", &b);
}

/// Rejects an odd number of lines in `retry.txt`; every change session adds one.
const ODD: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"n=$(wc -l < retry.txt); echo $n lines; test $((n % 2)) = 0\"]\n";
const QUICK: &str = "quick_check = [\"sh\", \"quick.sh\"]\n";

/// A world with `profile`, whose sessions commit where a test scripts no other.
fn world(tag: &str, profile: &str) -> World {
    let w = World::new(tag, profile);
    w.script("default", &ok_session());
    w
}

/// The session of attempt `attempt` of `label`, whichever step it is.
fn attempt(w: &World, label: &str, attempt: u32, lines: &[String]) {
    (2..40).for_each(|n| w.script(&format!("{n:02}-{label}-a{attempt}"), lines));
}

/// A session that runs `before` and gives `result`.
fn ends(before: &[&str], result: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.extend(before.iter().map(|l| l.to_string()));
    s.push(call(2, "result", result));
    s
}

/// A change session that commits and answers findings.
fn answers(responses: &[&str]) -> Vec<String> {
    ends(&[COMMIT], json!({"status": "ok", "summary": "repaired", "commit": "@HEAD@", "data": {"responses": responses}}))
}

/// Runs `args`, which end with `exit`; the id of the one build.
fn run(w: &World, args: &[&str], exit: i32) -> String {
    let o = w.run(args);
    assert_eq!(o.status.code(), Some(exit), "{args:?}: {}\n{}", stdout(&o), stderr(&o));
    w.only_build()
}

fn lane(w: &World, name: &str, body: &[&str]) -> String {
    w.lane(name, &format!("from pathlib import Path\ndef main(lane):\n    {}\n", body.join("\n    ")))
}

/// `text` with every whole commit id, a run of exactly 40 hexadecimal digits, as `name` has it.
fn with_commits(text: &str, mut name: impl FnMut(&str) -> String) -> String {
    let (mut out, mut rest) = (String::new(), text);
    let digit = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    while let Some(from) = rest.find(digit) {
        let (before, tail) = rest.split_at(from);
        let (run, after) = tail.split_at(tail.find(|c| !digit(c)).unwrap_or(tail.len()));
        out.push_str(before);
        out.push_str(&if run.len() == 40 { name(run) } else { run.to_string() });
        rest = after;
    }
    out + rest
}

/// A line of `# Gates` without how long the entry took.
fn without_time(line: &str) -> String {
    match line.rsplit_once(" in ") {
        Some((entry, took)) if entry.starts_with("- ") && took.strip_suffix(" s").is_some_and(|t| t.parse::<f32>().is_ok()) => format!("{entry} in <time> s"),
        _ => line.to_string(),
    }
}

/// Compares every brief of the build, in the order of its steps, with the fixture `name`. Only what
/// differs between two runs has a mark: the folders, the build id, the time a test took, and each
/// commit id, by its place among those of the log.
fn check_build(w: &World, id: &str, name: &str) {
    let mut commits: Vec<String> = vec![];
    with_commits(&std::fs::read_to_string(w.build(id).join("events.jsonl")).unwrap(), |c| {
        if !commits.iter().any(|known| known == c) {
            commits.push(c.to_string());
        }
        String::new()
    });
    let names = |dir: &Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    let steps = w.build(id).join("steps");
    let mut all = String::new();
    for step in names(&steps) {
        let of_reviewers = names(&steps.join(&step)).into_iter().map(|n| format!("{step}/{n}"));
        for session in std::iter::once(step.clone()).chain(of_reviewers) {
            let Ok(text) = std::fs::read_to_string(steps.join(&session).join("brief.md")) else { continue };
            let text = with_commits(&text, |c| match commits.iter().position(|known| known == c) {
                Some(n) => format!("<commit {}>", n + 1),
                None => panic!("{session} names {c}, which is not in the log: {text}"),
            });
            let text = text.replace(w.root().to_str().unwrap(), "<state>").replace(w.tmp.path().to_str().unwrap(), "<world>").replace(id, "<build>");
            let text: Vec<String> = text.split('\n').map(without_time).collect();
            all.push_str(&format!("<<<<<< {session}\n{}>>>>>> {session}\n", text.join("\n")));
        }
    }
    check_fixture(&format!("golden/brief-builds/{name}.md"), all.as_bytes());
}

/// The lane `feature`: a draft and an answer, a repair after a rejected check, one after a rejected
/// review, one of a check while that review is open, and a second round with a review brief.
#[test]
fn briefs_of_a_build_with_every_repair_and_a_review_brief() {
    let w = world("briefs-feature", ODD);
    attempt(&w, "design", 1, &ends(&[&write_draft(&["## Problem", "Half done."])], json!({"status": "blocked", "summary": "s", "question": "How often?"})));
    attempt(&w, "design", 2, &design_session());
    attempt(&w, "implement", 3, &answers(&["it stops after three tries"]));
    attempt(&w, "review", 1, &review_session(&[("blocking", "the retry never stops"), ("minor", "a bad name")]));
    attempt(&w, "review", 2, &review_session(&[]));
    let id = run(&w, &["start-build", "Add retry", "--lane", "feature", "--review-brief", "Only risks block.", "--json"], 3);
    run(&w, &["resume-build", &id, "--answer", "Three times.", "--json"], 0);
    let steps = ["design#1 blocked", "design#2 ok", "implement#1 ok", "verify#1 rejected", "implement#2 ok", "verify#2 ok", "review#1 rejected"];
    let more = ["implement#3 ok", "verify#3 rejected", "implement#4 ok", "verify#4 ok", "review#2 ok"];
    let went: Vec<String> = closed(&w.log(&id)).into_iter().filter(|s| !s.starts_with("setup") && !s.starts_with("record")).collect();
    assert_eq!(went, [&steps[..], &more].concat());
    check_build(&w, &id, "feature");
}

/// The same lane with the review before the tests: tests that fail on what a review accepted, then
/// a round about that and one about its own findings.
#[test]
fn briefs_of_a_build_with_the_review_first() {
    let w = world("briefs-first", &format!("{QUICK}{}", ODD.replace("$((n % 2)) = 0", "$n != 2")));
    attempt(&w, "design", 1, &design_session());
    w.reviews_accept();
    for n in [1, 3] {
        attempt(&w, "review", n, &review_session(&[("blocking", &format!("wrong in round {n}"))]));
    }
    let id = run(&w, &["start-build", "Add retry", "--lane", "feature", "--json"], 0);
    let rounds = ["review#1 rejected", "review#2 ok", "verify#1 rejected", "review#3 rejected", "review#4 ok", "verify#2 ok"];
    let went: Vec<String> = closed(&w.log(&id)).into_iter().filter(|s| s.starts_with("review") || s.starts_with("verify")).collect();
    assert_eq!(went, rounds);
    check_build(&w, &id, "review-first");
}

/// What a review said of a commit that a reset left, and of one that a reset went back to.
#[test]
fn briefs_after_a_reset() {
    let w = world("briefs-reset", ODD);
    attempt(&w, "judge", 1, &review_session(&[("blocking", "the first attempt is wrong")]));
    attempt(&w, "judge", 2, &review_session(&[]));
    let body = [
        "lane.change('first')",
        "first = lane.head",
        "assert not lane.review('judge').ok",
        "lane.reset(lane.base)",
        "lane.change('second')",
        "lane.change('fix', repair=lane.check())",
        "assert lane.review('judge').ok",
        "lane.reset(first)",
        "lane.change('again', repair=lane.check())",
        "lane.fail('enough')",
    ];
    let id = run(&w, &["start-build", "Add retry", "--lane", &lane(&w, "lane.py", &body), "--json"], 1);
    assert!(closed(&w.log(&id)).contains(&"again#1 ok".to_string()), "{:?}", closed(&w.log(&id)));
    check_build(&w, &id, "reset");
}

/// The same where the review comes first: failed tests of a commit that was left, and of one that
/// was not.
#[test]
fn briefs_after_a_reset_with_the_review_first() {
    let w = world("briefs-reset-first", &format!("{QUICK}{ODD}"));
    w.sessions_of("judge", &review_session(&[]));
    let body = [
        "lane.change('first')",
        "lane.review('judge')",
        "assert not lane.check().ok",
        "lane.reset(lane.base)",
        "lane.change('second')",
        "lane.review('judge')",
        "lane.change('fix', repair=lane.check())",
        "lane.review('judge')",
        "lane.fail('enough')",
    ];
    let id = run(&w, &["start-build", "Add retry", "--lane", &lane(&w, "lane.py", &body), "--json"], 1);
    assert!(closed(&w.log(&id)).contains(&"judge#3 ok".to_string()), "{:?}", closed(&w.log(&id)));
    check_build(&w, &id, "reset-review-first");
}

/// Two reviewers, one of them and the worker with an agent file, in two rounds.
#[test]
fn briefs_of_several_reviewers() {
    let entries = "[classes.worker]\nagent = \"worker.md\"\n[[reviewers]]\nname = \"api\"\nagent = \"api.md\"\n[[reviewers]]\nname = \"general\"\n";
    let w = world("briefs-reviewers", &format!("{ODD}{entries}"));
    for (file, text) in [("worker.md", "Commit messages are short."), ("api.md", "Times are in milliseconds.")] {
        commit_file(&w.repo(), file, &format!("---\nname: a\ndescription: d\n---\n\n{text}\n"));
    }
    w.sessions_of("review", &review_session(&[]));
    for n in 2..40 {
        w.script(&format!("{n:02}-review-a1.api"), &review_session(&[("blocking", "the time is in seconds")]));
        w.script(&format!("{n:02}-review-a1.general"), &review_session(&[("minor", "a bad name")]));
    }
    attempt(&w, "fix", 1, &answers(&["now in milliseconds"]));
    let body = ["lane.change()", "lane.change('fix', repair=lane.review())", "assert lane.check().ok", "lane.review()", "lane.finish()"];
    let id = run(&w, &["start-build", "Add retry", "--lane", &lane(&w, "lane.py", &body), "--json"], 0);
    check_build(&w, &id, "reviewers");
}

/// What a script gives: an author with a prompt, a text, a file and a schema, results as inputs,
/// and a command to repair.
#[test]
fn briefs_of_what_a_script_gives() {
    let w = world("briefs-script", ODD);
    attempt(&w, "plan", 1, &ends(&[], json!({"status": "ok", "summary": "split", "data": {"parts": ["a", "b"]}})));
    w.sessions_of("review", &review_session(&[("minor", "a bad name")]));
    w.lane("style.md", "# Style\n\nShort names.\n");
    let body = [
        "schema = {'type': 'object', 'required': ['parts']}",
        "plan = lane.author('plan', prompt='Split it.', inputs=['Two parts.', Path(__file__).parent / 'style.md'], schema=schema)",
        "lane.change(prompt='Do part a.', inputs=[plan])",
        "ran = lane.run('lint', ['sh', '-c', 'echo linted; echo oops >&2; exit 3'])",
        "lane.change('fix', repair=ran)",
        "seen = lane.review(prompt='Judge part a.', inputs=[plan, ran])",
        "lane.change('more', inputs=[lane.check(), seen])",
        "lane.fail('enough')",
    ];
    let id = run(&w, &["start-build", "Add retry", "--lane", &lane(&w, "lane.py", &body), "--json"], 1);
    assert!(closed(&w.log(&id)).contains(&"more#1 ok".to_string()), "{:?}", closed(&w.log(&id)));
    check_build(&w, &id, "script");
}

/// A correction drops an answered question and a rejected review: the briefs after it have neither.
#[test]
fn briefs_after_a_correction() {
    let w = world("briefs-corrected", ODD);
    attempt(&w, "b", 1, &ends(&[], json!({"status": "blocked", "summary": "s", "question": "Which port?"})));
    w.sessions_of("review", &review_session(&[("blocking", "the retry never stops")]));
    let body = ["lane.change('a')", "lane.change('b')", "lane.review()", "lane.review()", "lane.fail('enough')"];
    let file = lane(&w, "lane.py", &body);
    let id = run(&w, &["start-build", "Add retry", "--lane", &file, "--json"], 3);
    run(&w, &["resume-build", &id, "--answer", "8080", "--json"], 1);
    let fixed = lane(&w, "fixed.py", &[&body[..3], &body[4..]].concat());
    run(&w, &["resume-build", &id, "--from", "b", "--script", &fixed, "--json"], 1);
    assert_eq!(closed(&w.log(&id)).iter().filter(|s| s.starts_with("review")).count(), 3);
    check_build(&w, &id, "corrected");
}
