//! The review loop end to end (M2 contract section 10, test 5; M2 task 3): `start-build
//! --lane feature` with the fake runtime. A review that passes after its accept checks
//! refused every Git-visible change and every budget breach; a review rejected,
//! repaired with a commit, rejected again and answered by a rebuttal with an unchanged
//! commit, then passed; three rejections ending `fail` with the reason of the lane and
//! no repair session; and a write after the review's result kept out of the pass. M2.1: the round-2 brief shows the change since the reviewed commit, the
//! whole-change command and the no-change line after a rebuttal; a gate repair after
//! a review repair keeps the open findings.

mod common;

use common::git;
use common::world::*;
use lanefactory::design::DRAFT_PATH;
use serde_json::{Value, json};

const TESTS: &str = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt\"]\n";

const NOTE: &[&str] = &[
    "## Problem",
    "Requests fail on a flaky network.",
    "",
    "## Approach",
    "Retry three times.",
    "",
    "## Files",
    "- README",
    "- retry.txt (new)",
    "",
    "## Acceptance",
    "- a request is tried three times",
    "",
    "## Out of scope",
    "Backoff.",
];

/// Git with an identity, for the fake sessions' commits.
const GIT: &str = "git -c user.name=fake -c user.email=fake@localhost -c commit.gpgsign=false";

/// The design session: writes the note and reports `ok`.
fn design_session() -> Vec<String> {
    let quoted: Vec<String> = NOTE.iter().map(|l| format!("'{l}'")).collect();
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(format!("!mkdir -p .lanefactory && printf '%s\\n' {} > {DRAFT_PATH}", quoted.join(" ")));
    s.push(call(2, "result", json!({"status": "ok", "summary": "retry design"})));
    s
}

fn blocking(text: &str, at: &str) -> Value {
    json!({"severity": "blocking", "text": text, "where": at})
}

fn minor(text: &str) -> Value {
    json!({"severity": "minor", "text": text, "where": "retry.txt:1"})
}

/// A review session that reads its brief and reports `ok` with `findings`.
fn review_session(findings: Value) -> Vec<String> {
    let mut s = initialize();
    s.push(call(1, "brief", json!({})));
    s.push(call(2, "result", json!({"status": "ok", "summary": "reviewed", "findings": findings})));
    s
}

/// A world with the design session scripted and every other session committing.
fn world(tag: &str) -> World {
    let w = World::new(tag, TESTS);
    w.script("02-design-a1", &design_session());
    w.script("default", &ok_session());
    w
}

fn start(w: &World) -> std::process::Output {
    w.run(&["start-build", "Add retry", "--lane", "feature", "--json"])
}

fn opened(events: &[Value]) -> Vec<String> {
    events.iter().filter(|e| e["kind"] == "step.opened").map(|e| format!("{}-a{}", e["data"]["block"].as_str().unwrap(), e["data"]["attempt"])).collect()
}

fn results<'a>(events: &'a [Value], block: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["kind"] == "step.result" && e["data"]["block"] == block).map(|e| &e["data"]).collect()
}

fn read(path: std::path::PathBuf) -> String {
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn headings(text: &str) -> Vec<&str> {
    text.lines().filter(|l| l.starts_with("# ")).collect()
}

fn refusals(path: std::path::PathBuf) -> Vec<String> {
    read(path).lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["reason"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_review_passes_after_its_checks_refuse_every_change_and_budget_breach() {
    let w = world("e2e-review-ok");
    let long = "t".repeat(701);
    let nine: Vec<Value> = (0..9).map(|i| blocking(&format!("b{i}"), "retry.txt:1")).collect();
    let mut r = initialize();
    r.push(call(1, "brief", json!({})));
    r.push(call(2, "result", json!({"status": "blocked", "summary": "s", "question": "Which?"})));
    r.push(call(3, "result", json!({"status": "ok", "summary": "s", "commit": "a".repeat(40)})));
    r.push(call(4, "result", json!({"status": "ok", "summary": "s", "findings": nine})));
    r.push(call(5, "result", json!({"status": "ok", "summary": "s", "findings": [blocking(&long, &"w".repeat(201))]})));
    // A scratch file in the worktree.
    r.push("!echo x > scratch.txt".into());
    r.push(call(6, "result", json!({"status": "ok", "summary": "s", "findings": []})));
    // A detached HEAD with the branch moved back.
    r.push(
        "!rm scratch.txt && b=$(git symbolic-ref --short HEAD) && echo \"$b\" > \"$(git rev-parse --git-dir)/lf-branch\" && \
         git checkout -q --detach && git branch -f \"$b\" HEAD~1"
            .into(),
    );
    r.push(call(7, "result", json!({"status": "ok", "summary": "s", "findings": []})));
    // Back on the branch, which has a new commit.
    r.push(format!(
        "!b=$(cat \"$(git rev-parse --git-dir)/lf-branch\") && git branch -f \"$b\" HEAD && git checkout -q \"$b\" && \
         {GIT} commit -q --allow-empty -m extra"
    ));
    r.push(call(8, "result", json!({"status": "ok", "summary": "s", "findings": []})));
    r.push("!git reset -q --hard HEAD~1".into());
    r.push(call(9, "result", json!({"status": "ok", "summary": "looks right", "findings": [minor("name the constant")]})));
    w.script("05-review-a1", &r);

    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["lane"].as_str(), v["review"].as_str()), (Some("pass"), Some("feature"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(opened(&events), ["setup-a1", "design-a1", "implement-a1", "verify-a1", "review-a1", "record-a1"]);
    let review = results(&events, "review");
    assert_eq!(review.len(), 1);
    let implement = results(&events, "implement")[0];
    assert_eq!((review[0]["verdict"].as_str(), review[0]["by"].as_str()), (Some("ok"), Some("mcp")));
    assert_eq!(commit_of(review[0]), commit_of(implement), "the reviewed commit is the verified one");
    assert_eq!(review[0]["findings"], json!([minor("name the constant")]));
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!((set["data"]["review"].as_str(), set["data"]["origin"]["block"].as_str()), (Some("ok"), Some("review")));
    // M2 task 6: the final line names the commit, the stored design and the findings.
    assert_eq!(v["commit"], commit_of(implement));
    assert_eq!(v["paths"]["design"], w.build(&id).join("steps/02-design-a1/design.md").to_string_lossy().as_ref());
    assert_eq!(v["findings"], json!({"blocking": 0, "minor": 1}));

    let b = w.build(&id);
    let refused = refusals(b.join("steps/05-review-a1/refused.jsonl"));
    let wants = [
        "a review step cannot end blocked",
        "a review step returns no commit",
        "9 blocking findings, more than 8",
        "`findings[0].text` of a blocking finding is longer than 700 characters; `findings[0].where` of a blocking finding is longer than 200",
        "the worktree is not clean; a review changes nothing, restore or remove: ?? scratch.txt",
        "HEAD is detached, not on branch lanefactory/",
        "not at the verified commit",
    ];
    assert_eq!(refused.len(), wants.len(), "{refused:#?}");
    for (got, want) in refused.iter().zip(wants) {
        assert!(got.contains(want), "{want:?} in {got:?}");
    }

    // The review ran on the reviewer class with the review brief.
    let sessions: Vec<&Value> = events.iter().filter(|e| e["kind"] == "session.started").collect();
    let setup = results(&events, "setup")[0];
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[2]["data"]["definition"], setup["definitions"]["reviewer"]);
    let brief = read(b.join("steps/05-review-a1/brief.md"));
    assert_eq!(headings(&brief), ["# Role", "# Goal", "# Design", "# Gates", "# Diff", "# Worktree", "# Ending"]);
    assert!(brief.starts_with(&format!("# Role\n\n{}", lanefactory::texts::ROLE_REVIEW)));
    assert!(brief.ends_with(lanefactory::brief::REVIEW_ENDING));
    assert!(brief.contains("- tests 0: [\"sh\",\"-c\",\"test -f retry.txt\"]: pass in "), "{brief}");
    assert!(brief.contains(" retry.txt | 1 +\n") && brief.contains("+03-implement-a1\n"), "{brief}");

    let handoff = read(b.join("handoff.md"));
    for want in [
        "- Goal: Add retry\n- Outcome: pass\n",
        "- Review: ok\n",
        &format!("- Design: {}\n", b.join("steps/02-design-a1/design.md").display()),
        "## Commits\n\n- ",
        " 03-implement-a1\n",
        "## Review rounds\n\n- Attempt 1: commit ",
        ", ok, 0 blocking and 1 minor findings\n",
        "## Open findings\n\n- minor: name the constant (retry.txt:1)\n",
    ] {
        assert!(handoff.contains(want), "{want:?} in\n{handoff}");
    }
}

#[test]
fn a_rejection_is_repaired_then_answered_by_a_rebuttal_then_passes() {
    let w = world("e2e-review-repair");
    w.script("05-review-a1", &review_session(json!([blocking("No test for three tries.", "retry.txt:1"), minor("tidy")])));
    w.script("08-review-a2", &review_session(json!([blocking("The count is wrong.", "retry.txt:1"), blocking("Not logged.", "retry.txt:2")])));
    w.script("11-review-a3", &review_session(json!([])));
    // The rebuttal: no change; refused without answers and with the wrong number of them.
    let mut rebut = initialize();
    rebut.push(call(1, "brief", json!({})));
    rebut.push("!true".into());
    rebut.push(call(2, "result", json!({"status": "ok", "summary": "no change", "commit": "@HEAD@"})));
    rebut.push(call(3, "result", json!({"status": "ok", "summary": "no change", "commit": "@HEAD@", "data": {"responses": ["one"]}})));
    let answers = ["The count is three, as the design says.", "Logging is out of scope."];
    rebut.push(call(4, "result", json!({"status": "ok", "summary": "both findings are wrong", "commit": "@HEAD@", "data": {"responses": answers}})));
    w.script("09-implement-a3", &rebut);

    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str(), v["verify"].as_str()), (Some("pass"), Some("ok"), Some("full")));
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        [
            "setup-a1",
            "design-a1",
            "implement-a1",
            "verify-a1",
            "review-a1",
            "implement-a2",
            "verify-a2",
            "review-a2",
            "implement-a3",
            "verify-a3",
            "review-a3",
            "record-a1"
        ]
    );
    let repair_of: Vec<&Value> =
        events.iter().filter(|e| e["kind"] == "step.opened" && e["data"]["block"] == "implement").map(|e| &e["data"]["repair_of"]).collect();
    assert_eq!(repair_of, [&Value::Null, &json!({"block": "review", "attempt": 1}), &json!({"block": "review", "attempt": 2})]);
    let verdicts: Vec<&str> = results(&events, "review").iter().map(|r| r["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["rejected", "rejected", "ok"]);
    let implement = results(&events, "implement");
    assert_ne!(commit_of(implement[1]), commit_of(implement[0]), "the first repair commits");
    assert_eq!(commit_of(implement[2]), commit_of(implement[1]), "the rebuttal keeps the commit (A7)");
    let verified: Vec<&str> = results(&events, "verify").iter().map(|r| commit_of(r)).collect();
    assert_eq!(verified[2], commit_of(implement[1]), "verify runs again on the unchanged commit");

    let b = w.build(&id);
    let refused = refusals(b.join("steps/09-implement-a3/refused.jsonl"));
    assert_eq!(refused.len(), 2, "{refused:#?}");
    assert!(refused[0].contains("is the start commit of this step; after a review that is accepted only as a rebuttal"), "{}", refused[0]);
    assert!(refused[1].contains("`data.responses` must be a list of 2 strings") && refused[1].contains("it has 1 items"), "{}", refused[1]);

    // The repair brief carries the findings; the next review sees them and the answer.
    let repair = read(b.join("steps/06-implement-a2/brief.md"));
    assert_eq!(headings(&repair), ["# Role", "# Goal", "# Design", "# Files", "# Repair", "# Worktree", "# Ending"]);
    assert!(repair.contains("with these blocking findings. Fix every one; where a finding is wrong, say why in `summary`.\n\n1. No test for three tries.\n   Where: retry.txt:1\n"), "{repair}");
    assert!(repair.contains("Minor findings, optional: fix one only where it is cheap and inside the goal.\n\n- tidy (where: retry.txt:1)\n"), "{repair}");
    let second = read(b.join("steps/08-review-a2/brief.md"));
    assert_eq!(headings(&second), ["# Role", "# Goal", "# Design", "# Gates", "# Diff", "# Earlier findings", "# Worktree", "# Ending"]);
    assert!(
        second.contains(
            "1. No test for three tries.\n   Where: retry.txt:1\n\nThe repair step (step implement attempt 2) answered:\n\nSummary: appended to retry.txt\n"
        ),
        "{second}"
    );
    // Round 2 reviews the change since the commit round 1 judged, and names the
    // command for the whole change.
    let base = events[0]["data"]["repos"][0]["base"].as_str().unwrap();
    let (c1, c2) = (commit_of(implement[0]), commit_of(implement[1]));
    assert!(second.contains(&format!("The change since the last reviewed commit {c1}: `git diff --stat {c1}..{c2}`")), "{second}");
    assert!(second.contains(&format!("\nWhole change: git diff --no-ext-diff --no-color --no-textconv {base}..{c2}\n\n# Earlier findings\n")), "{second}");
    assert!(second.contains("+06-implement-a2"), "the increment: {second}");
    assert!(!second.contains("+03-implement-a1"), "the first round's change is not repeated: {second}");
    let third = read(b.join("steps/11-review-a3/brief.md"));
    assert!(
        third.contains(
            "Summary: both findings are wrong\n\nResponses, one per finding above:\n\n1. The count is three, as the design says.\n2. Logging is out of scope.\n"
        ),
        "{third}"
    );
    assert!(
        third.contains(&format!("# Diff\n\nNo change since {c2}: the repair answered the findings without a commit.\n\nWhole change: git diff --no-ext-diff --no-color --no-textconv {base}..{c2}\n")),
        "{third}"
    );
    let rebuttal_brief = read(b.join("steps/09-implement-a3/brief.md"));
    assert!(rebuttal_brief.contains("end `ok` with `commit` the start commit and `data` `{\"responses\": [...]}`: 2 strings"), "{rebuttal_brief}");

    let handoff = read(b.join("handoff.md"));
    assert!(handoff.contains(", rejected, 1 blocking and 1 minor findings\n- Attempt 2: commit "), "{handoff}");
    assert!(handoff.contains(", ok, 0 blocking and 0 minor findings\n"), "{handoff}");
    assert!(!handoff.contains("## Open findings"), "the last round left nothing open: {handoff}");
}

/// A gate rejection after a review repair; the gate repair's brief keeps the
/// review's blocking findings after the gate content (no minor ones, no rebuttal
/// instruction), and the gates run again on the rebuttal-free repair as always.
#[test]
fn a_gate_repair_after_a_review_repair_keeps_the_open_findings() {
    // The tests fail on the first review repair's commit only.
    let tests = "[[tests]]\nrun = [\"sh\", \"-c\", \"test -f retry.txt && { ! grep -q implement-a2 retry.txt || grep -q implement-a3 retry.txt; }\"]\n";
    let w = World::new("e2e-review-gate-after", tests);
    w.script("02-design-a1", &design_session());
    w.script("default", &ok_session());
    w.script("05-review-a1", &review_session(json!([blocking("No test for three tries.", "retry.txt:1"), minor("tidy")])));
    w.script("10-review-a2", &review_session(json!([])));
    let (id, v) = finished(&start(&w), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        ["setup-a1", "design-a1", "implement-a1", "verify-a1", "review-a1", "implement-a2", "verify-a2", "implement-a3", "verify-a3", "review-a2", "record-a1"]
    );
    let repair_of: Vec<&Value> =
        events.iter().filter(|e| e["kind"] == "step.opened" && e["data"]["block"] == "implement").map(|e| &e["data"]["repair_of"]).collect();
    assert_eq!(repair_of, [&Value::Null, &json!({"block": "review", "attempt": 1}), &json!({"block": "verify", "attempt": 2})]);
    let reviewed = commit_of(results(&events, "review")[0]).to_string();
    let b = w.build(&id);
    let gate = read(b.join("steps/08-implement-a3/brief.md"));
    assert_eq!(headings(&gate), ["# Role", "# Goal", "# Design", "# Files", "# Repair", "# Worktree", "# Ending"]);
    let open = format!(
        "\nOpen review findings (commit {reviewed}); an earlier repair answered them, keep those fixes:\n\n1. No test for three tries.\n   Where: retry.txt:1\n"
    );
    let at = gate.find(&open).unwrap_or_else(|| panic!("{gate}"));
    assert!(gate.find("The previous attempt was rejected by the `tests` gate").unwrap() < at, "after the gate content: {gate}");
    assert!(!gate.contains("tidy") && !gate.contains("responses"), "{gate}");
    // The review repair's own brief is unchanged: findings, minor ones, the rebuttal rule.
    let review_repair = read(b.join("steps/06-implement-a2/brief.md"));
    assert!(!review_repair.contains("Open review findings") && review_repair.contains("- tidy (where: retry.txt:1)\n"), "{review_repair}");
}

#[test]
fn three_rejections_end_the_build_fail_without_a_repair_session() {
    let w = world("e2e-review-cap");
    for step in ["05-review-a1", "08-review-a2", "11-review-a3"] {
        w.script(step, &review_session(json!([blocking(&format!("{step} is wrong"), "retry.txt:1"), minor("tidy")])));
    }
    let (id, v) = finished(&start(&w), 1);
    assert_eq!((v["outcome"].as_str(), &v["limit_kind"], v["review"].as_str()), (Some("fail"), &Value::Null, Some("rejected")));
    assert_eq!(v["findings"], json!({"blocking": 1, "minor": 1}));
    // The human form of show-build: one line per call, the ending and the findings.
    let human = stdout(&w.run(&["show-build", &id]));
    assert_eq!(human.lines().filter(|l| l.starts_with("call: ")).count(), 12, "{human}");
    assert!(human.contains("\ncall: review#3 review a1 rejected; ") || human.contains("\ncall: review#3 review a3 rejected; "), "{human}");
    assert!(human.contains(": three reviews rejected the change\n") && human.contains("\nfindings: 1 blocking, 1 minor\n"), "{human}");
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        [
            "setup-a1",
            "design-a1",
            "implement-a1",
            "verify-a1",
            "review-a1",
            "implement-a2",
            "verify-a2",
            "review-a2",
            "implement-a3",
            "verify-a3",
            "review-a3",
            "record-a1"
        ]
    );
    assert_eq!(events.iter().filter(|e| e["kind"] == "session.started").count(), 7, "design, three implements, three reviews");
    let last_review = results(&events, "review")[2];
    assert!(!kinds(&events).contains(&"limit.hit"));
    let set = events.iter().find(|e| e["kind"] == "outcome.set").unwrap();
    assert_eq!(set["data"]["snapshot"]["main"], commit_of(last_review), "the findings stay with the reviewed commit");
    assert_eq!((set["data"]["review"].as_str(), set["data"]["verify"].as_str()), (Some("rejected"), Some("full")));
    assert_eq!(set["data"]["origin"]["reason"], "three reviews rejected the change");
    let handoff = read(w.build(&id).join("handoff.md"));
    assert!(handoff.contains("- Outcome: fail\n") && handoff.contains("- Review: rejected\n"), "{handoff}");
    assert!(handoff.contains("## Open findings\n\n- blocking: 11-review-a3 is wrong (retry.txt:1)\n- minor: tidy (retry.txt:1)\n"), "{handoff}");
}

/// The pass is of the reviewed commit, and what came after the review is kept under a ref.
#[test]
fn a_write_after_the_review_result_is_no_part_of_the_pass() {
    let w = World::new("e2e-review-late", TESTS);
    w.script("02-design-a1", &design_session());
    w.script("default", &ok_session());
    // The session's own last step, after its result was accepted (no
    // background writer racing the end of the session).
    let mut r = initialize();
    r.push(call(1, "brief", json!({})));
    r.push(call(2, "result", json!({"status": "ok", "summary": "fine", "findings": []})));
    r.push("!!echo late > late.txt".into());
    w.script("05-review-a1", &r);

    let o = start(&w);
    let (id, v) = finished(&o, 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(v["commit"], commit_of(results(&events, "implement")[0]));
    let wt = w.root().join("worktrees").join(&id);
    assert_eq!((git(&wt, &["status", "--porcelain"]).as_str(), git(&wt, &["rev-parse", "HEAD"]).into()), ("", v["commit"].clone()));
    let saved = w.saved();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(stderr(&o).contains(&format!("kept what step 5 left beyond the log as {}", saved[0].0)), "{}", stderr(&o));
    assert_eq!(git(&w.repo(), &["show", &format!("{}:late.txt", saved[0].0)]), "late");
}

/// A driver that finds the ending admitted asks the script nothing and brings nothing
/// back, so what is in the worktree since then stops it before the record step.
#[test]
fn a_write_after_the_admitted_ending_stops_the_build_until_the_worktree_is_clean() {
    let w = world("e2e-review-recheck");
    w.script("02-design-a1", &design_session());
    w.script("default", &ok_session());
    w.reviews_accept();
    let last_opened = |w: &World| w.log(&w.only_build()).last().map(|e| (e["kind"].clone(), e["data"]["block"].clone()));
    let dies =
        |p: lanefactory::driver::Point| matches!(p, lanefactory::driver::Point::Logged(_)) && last_opened(&w) == Some(("step.opened".into(), "record".into()));
    w.start_here("feature", Some(&dies), |_| {});
    let id = w.only_build();
    let wt = w.root().join("worktrees").join(&id);
    std::fs::write(wt.join("late.txt"), "late\n").unwrap();
    let o = w.run(&["resume-build", &id, "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    let want = "after the review session of step review attempt 1 exited: the worktree is not clean";
    assert!(stdout(&o).contains(want) && stdout(&o).contains("late.txt"), "{}", stdout(&o));
    assert!(!w.log(&id).iter().any(|e| e["kind"] == "outcome.set"), "never a pass");
    std::fs::remove_file(wt.join("late.txt")).unwrap();
    let (_, v) = finished(&w.run(&["resume-build", &id, "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
}

/// D67: the `--review-brief` text is frozen in `build.created`, follows `# Goal` in the
/// review brief of every round, also after a `resume-build`, stays out of the design and
/// implement briefs, and reaches the handoff.
#[test]
fn the_review_brief_reaches_every_review_round_after_a_resume_and_the_handoff() {
    let w = world("e2e-review-brief");
    let mut ask = initialize();
    ask.push(call(1, "brief", json!({})));
    ask.push(call(2, "result", json!({"status": "blocked", "summary": "needs a decision", "question": "Which port?"})));
    w.script("02-design-a1", &ask);
    w.script("04-design-a2", &design_session());
    w.script("07-review-a1", &review_session(json!([blocking("No test for three tries.", "retry.txt:1")])));
    w.script("10-review-a2", &review_session(json!([])));
    let text = "The goal is fast iteration.\nBlock only on significant risks.";
    let file = w.root().with_file_name("review-brief.md");
    std::fs::write(&file, format!("\n{text}\n")).unwrap();
    let (id, v) = finished(&w.run(&["start-build", "Add retry", "--lane", "feature", "--review-brief-file", file.to_str().unwrap(), "--json"]), 3);
    std::fs::remove_file(&file).unwrap(); // the text is frozen: the resume does not read the file
    assert_eq!(v["question"], "Which port?");
    let events = w.log(&id);
    assert_eq!(events[0]["data"]["review_brief"], text);
    let (_, v) = finished(&w.run(&["resume-build", &id, "--answer", "8080", "--json"]), 0);
    assert_eq!((v["outcome"].as_str(), v["review"].as_str()), (Some("pass"), Some("ok")));
    let events = w.log(&id);
    assert_eq!(
        opened(&events),
        ["setup-a1", "design-a1", "record-a1", "design-a2", "implement-a1", "verify-a1", "review-a1", "implement-a2", "verify-a2", "review-a2", "record-a2"]
    );
    let b = w.build(&id);
    let section = format!("# Goal\n\nAdd retry\n\n# Review brief\n\n{}\n\n{text}\n\n# Answers\n", lanefactory::brief::REVIEW_BRIEF_LEAD);
    for step in ["07-review-a1", "10-review-a2"] {
        let brief = read(b.join(format!("steps/{step}/brief.md")));
        assert!(brief.contains(&section), "{step}: {brief}");
    }
    for step in ["04-design-a2", "05-implement-a1", "08-implement-a2"] {
        assert!(!read(b.join(format!("steps/{step}/brief.md"))).contains("Review brief"), "{step}");
    }
    let handoff = read(b.join("handoff.md"));
    assert!(handoff.contains(&format!("## Goal\n\nAdd retry\n\n## Review brief\n\n{text}\n\n## Gate record\n")), "{handoff}");
}

/// D67: a lane that never calls `review` warns once on stderr and runs; the final line
/// is unchanged and the brief stays in `build.created`.
#[test]
fn a_review_brief_on_a_lane_that_never_reviews_warns_and_runs() {
    let w = world("e2e-review-brief-skeleton");
    let o = w.run(&["start-build", "Add retry", "--lane", "skeleton", "--review-brief", "Be quick.", "--json"]);
    let (id, v) = finished(&o, 0);
    assert_eq!((v["outcome"].as_str(), v["lane"].as_str()), (Some("pass"), Some("skeleton")));
    let warning = "start-build: warning: lane skeleton never calls review; the review brief is not used\n";
    assert_eq!(stderr(&o).matches(warning).count(), 1, "{}", stderr(&o));
    assert_eq!(w.log(&id)[0]["data"]["review_brief"], "Be quick.");
}
