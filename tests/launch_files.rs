//! The constant request prefix of a build's sessions: the agent
//! definition file, the settings file and the first message are pinned byte for byte, and
//! do not change with the build, the step folder or the token; neither does `prefix_hash`.
//! Per-step values live in `mcp.json` only. Specs are built the way the driver builds
//! them, through `launch::build_spec`. `LANEFACTORY_BLESS=1` rewrites the golden files.

mod common;

use common::check_fixture;
use lanefactory::claude::{AGENTS_FILE, MCP_FILE, SETTINGS_FILE};
use lanefactory::event::StepOpened;
use lanefactory::launch::{BuildEnv, FIRST_MESSAGE, LaunchError, SessionSpec, build_spec, build_spec_for, session_options_for};
use lanefactory::runtime::Launch;
use lanefactory::work::{BlockType, RunsAs};

const DEFINITION: &str = "You are a step agent of a lanefactory build.\n";

fn env(build: &str) -> BuildEnv {
    BuildEnv::for_tests("/state", build, format!("/state/worktrees/{build}"), "/opt/claude/bin/claude", "/opt/lanefactory/bin/lanefactory")
        .with_definition("worker", DEFINITION)
        .with_model("worker", "claude-haiku-5-5")
}

fn opened(n: u32, attempt: u32, token: &str) -> StepOpened {
    StepOpened {
        n,
        block: "implement".into(),
        kind: BlockType::Change,
        op: lanefactory::work::Work::Change,
        attempt,
        use_n: 1,
        try_n: 1,
        args_sha256: "a".into(),
        token: token.into(),
        dir: format!("steps/{n:02}-implement-a{attempt}"),
        runs_as: RunsAs::Session,
        repair_of: None,
        reviewers: vec![],
        ending: None,
        line: None,
    }
}

fn spec_in(env: &BuildEnv, n: u32, attempt: u32, token: &str) -> SessionSpec {
    build_spec(env, &opened(n, attempt, token)).unwrap()
}

fn spec(build: &str, n: u32, attempt: u32, token: &str) -> SessionSpec {
    spec_in(&env(build), n, attempt, token)
}

/// The launch the spec's runtime makes, with an empty driver environment.
fn launch(s: &SessionSpec) -> Launch {
    s.runtime.launch(&s.input, |_| None)
}

fn file(s: &SessionSpec, name: &str) -> Vec<u8> {
    launch(s).files.into_iter().find(|(p, _)| p.file_name().is_some_and(|n| n == name)).unwrap().1
}

#[test]
fn launch_files_are_pinned() {
    let s = spec("api-retry-20261219", 2, 1, "feedfacefeedfacefeedfacefeedface");
    check_fixture("golden/launch/agents.json", &file(&s, AGENTS_FILE));
    check_fixture("golden/launch/settings.json", &file(&s, SETTINGS_FILE));
}

#[test]
fn the_prefix_does_not_depend_on_the_build_step_or_token() {
    let a = spec("api-retry-20261219", 2, 1, "feedfacefeedfacefeedfacefeedface");
    let b = spec("web-login-20270101", 5, 3, "0123456789abcdef0123456789abcdef");
    assert_eq!(file(&a, AGENTS_FILE), file(&b, AGENTS_FILE));
    assert_eq!(file(&a, SETTINGS_FILE), file(&b, SETTINGS_FILE));
    assert_eq!(launch(&a).args.last(), launch(&b).args.last());
    assert_eq!(launch(&a).args.last().unwrap(), FIRST_MESSAGE);
    assert_eq!(launch(&a).prefix_hash, launch(&b).prefix_hash);
    assert_ne!(file(&a, MCP_FILE), file(&b, MCP_FILE), "per-step values go to mcp.json");
    // Environment-file values are not part of the prefix either.
    let c = spec_in(&env("api-retry-20261219").with_env_extra([("PATH", "/env/bin"), ("TOKEN", "s3cr3t")]), 2, 1, "t");
    assert_eq!(launch(&c).prefix_hash, launch(&a).prefix_hash);
    for (_, bytes) in launch(&c).files {
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("s3cr3t") && !text.contains("/env/bin"), "no environment value in a launch file");
    }
}

#[test]
fn the_prefix_changes_with_model_rules_and_shell_cap_but_not_effort() {
    let base = spec("api-retry-20261219", 2, 1, "t");
    let h = launch(&base).prefix_hash;
    let model = spec_in(&env("api-retry-20261219").with_model("worker", "opus"), 2, 1, "t");
    let rules = spec_in(&env("api-retry-20261219").with_definition("worker", "Other rules.\n"), 2, 1, "t");
    let cap = spec_in(&env("api-retry-20261219").with_wait_window_s(120), 2, 1, "t");
    let no_cap = spec_in(&env("api-retry-20261219").with_wait_window_s(0), 2, 1, "t");
    for (what, s) in [("model", &model), ("rule text", &rules), ("shell cap", &cap), ("no shell cap", &no_cap)] {
        assert_ne!(launch(s).prefix_hash, h, "{what}");
    }
    assert_ne!(file(&rules, AGENTS_FILE), file(&base, AGENTS_FILE), "the rules are the definition body");
    let mut effort_env = env("api-retry-20261219");
    effort_env.classes.by_name.get_mut("worker").unwrap().effort = Some("max".into());
    let effort = spec_in(&effort_env, 2, 1, "t");
    assert_eq!(effort.input.effort.as_deref(), Some("max"));
    assert_eq!(launch(&effort).prefix_hash, h, "effort is passed as --effort only");
    assert_eq!(file(&effort, AGENTS_FILE), file(&base, AGENTS_FILE));
    assert_eq!(file(&effort, SETTINGS_FILE), file(&base, SETTINGS_FILE));
}

/// A feature-lane build with the adapter's default classes: author `fable`/`medium`,
/// reviewer `fable`/`medium`, worker `opus`/`medium`.
fn feature_env() -> BuildEnv {
    BuildEnv::for_tests("/state", "api-retry-20261219", "/state/worktrees/api-retry-20261219", "/opt/claude/bin/claude", "/opt/lanefactory/bin/lanefactory")
}

/// The spec and the definition key of the session of `step` on `class`.
fn on_class(class: Option<&str>, e: &BuildEnv, step: &StepOpened) -> Result<(SessionSpec, String), LaunchError> {
    Ok((build_spec_for(e, step, class, None)?, session_options_for(e, step, class, None)?.definition))
}

fn session_step(n: u32, block: &str, kind: BlockType) -> StepOpened {
    StepOpened {
        n,
        block: block.into(),
        kind,
        op: lanefactory::work::Work::Change,
        attempt: 1,
        use_n: 1,
        try_n: 1,
        args_sha256: "a".into(),
        token: format!("{n:032x}"),
        dir: format!("steps/{n:02}-{block}-a1"),
        runs_as: RunsAs::Session,
        repair_of: None,
        reviewers: vec![],
        ending: None,
        line: None,
    }
}

/// M2 contract section 10, test 2:
/// the class stays in the definition key, but no class enters the prompt bytes, so two
/// classes on one model share the request prefix; effort is a flag only.
#[test]
fn author_and_reviewer_on_one_model_share_the_prefix() {
    let e = feature_env();
    let spec = |e: &BuildEnv, o: &StepOpened, class: &str| on_class(Some(class), e, o).unwrap().0;
    let design_step = session_step(2, "design", BlockType::Author);
    let review_step = session_step(5, "review", BlockType::Review);
    let design = spec(&e, &design_step, "author");
    let review = spec(&e, &review_step, "reviewer");
    assert_eq!((design.input.model.as_str(), design.input.effort.as_deref()), ("fable", Some("medium")));
    assert_eq!((review.input.model.as_str(), review.input.effort.as_deref()), ("fable", Some("medium")));
    assert_eq!(file(&design, AGENTS_FILE), file(&review, AGENTS_FILE));
    assert_eq!(file(&design, SETTINGS_FILE), file(&review, SETTINGS_FILE));
    assert_eq!(launch(&design).args.last().unwrap(), FIRST_MESSAGE);
    assert_eq!(launch(&review).args.last().unwrap(), FIRST_MESSAGE);
    assert_eq!(launch(&design).prefix_hash, launch(&review).prefix_hash);
    // The definition key still names the class.
    let key = |o: &StepOpened, class: &str| on_class(Some(class), &e, o).unwrap().1;
    assert_ne!(key(&design_step, "author"), key(&review_step, "reviewer"));

    // Another model splits the prefix: the worker by default, the reviewer when moved.
    let implement = spec(&e, &session_step(3, "implement", BlockType::Change), "worker");
    assert_eq!(implement.input.model, "opus");
    assert_ne!(launch(&implement).prefix_hash, launch(&design).prefix_hash);
    let moved = spec(&feature_env().with_model("reviewer", "opus"), &review_step, "reviewer");
    assert_ne!(launch(&moved).prefix_hash, launch(&design).prefix_hash);
    assert_eq!(launch(&moved).prefix_hash, launch(&implement).prefix_hash, "reviewer and worker on one model");
    // Non-session blocks have no launch.
    let record = StepOpened { runs_as: RunsAs::Command, ..session_step(6, "record", BlockType::Op) };
    assert!(on_class(None, &e, &record).is_err());
}

/// A review on the worker class, as in the direct lane: its launch is the implement
/// step's in every prefix byte (definition key, agent file, settings, first message,
/// model and effort); the reviewer can read the implement session's cached prefix.
#[test]
fn direct_implement_and_review_share_the_prefix_and_the_definition() {
    let e = feature_env();
    let spec = |e: &BuildEnv, o: &StepOpened| on_class(Some("worker"), e, o).unwrap().0;
    let implement_step = session_step(2, "implement", BlockType::Change);
    let review_step = session_step(4, "review", BlockType::Review);
    let implement = spec(&e, &implement_step);
    let review = spec(&e, &review_step);
    assert_eq!((review.input.model.as_str(), review.input.effort.as_deref()), ("opus", Some("medium")));
    assert_eq!((review.input.model.as_str(), review.input.effort.as_deref()), (implement.input.model.as_str(), implement.input.effort.as_deref()));
    assert_eq!(file(&implement, AGENTS_FILE), file(&review, AGENTS_FILE));
    assert_eq!(file(&implement, SETTINGS_FILE), file(&review, SETTINGS_FILE));
    assert_eq!(launch(&implement).args.last().unwrap(), FIRST_MESSAGE);
    assert_eq!(launch(&review).args.last().unwrap(), FIRST_MESSAGE);
    assert_eq!(launch(&implement).prefix_hash, launch(&review).prefix_hash);
    let key = |o: &StepOpened| on_class(Some("worker"), &e, o).unwrap().1;
    assert_eq!(key(&implement_step), key(&review_step));
    // A profile override of the worker moves both together.
    let moved = feature_env().with_model("worker", "sonnet");
    let (i, r) = (spec(&moved, &implement_step), spec(&moved, &review_step));
    assert_eq!((i.input.model.as_str(), r.input.model.as_str()), ("sonnet", "sonnet"));
    assert_eq!(launch(&i).prefix_hash, launch(&r).prefix_hash);
}
