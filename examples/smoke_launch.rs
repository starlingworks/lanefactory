//! Manual smoke check of the M1.2 adapter, run by `scripts/smoke-launch.sh`: launches ONE
//! real runtime session through `session::run_step` in a throwaway repository and prints
//! the parsed summary. The spec comes from `launch::build_spec`, as a build's does: the
//! constant first message, a short smoke definition and a brief that asks for one word.
//! Not run by tests or `ci/check.sh` (it is compiled by both).
//!
//! Usage: smoke_launch RUNTIME MODEL WORKDIR TOOL_EXE
//! (WORKDIR holds a git repository `repo/`; the state root is created under it.)

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use lanefactory::brief;
use lanefactory::chooser::{Call, CallArgs};
use lanefactory::event::*;
use lanefactory::launch::{BuildEnv, build_spec, session_options};
use lanefactory::layout::Layout;
use lanefactory::log;
use lanefactory::reducer;
use lanefactory::script::FrozenScript;
use lanefactory::scripthost;
use lanefactory::session::{self, BuildCtx};
use lanefactory::util::{RandomTokens, SystemClock, TokenSource};
use lanefactory::work::{BlockType, Work};

const PROMPT: &str = "Reply with the single word: ready. Do not use any other tool and do not call result.\n";
const DEFINITION: &str = "You are a smoke-test agent. Call the brief tool once, then answer in one word.\n";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [runtime, model, work, tool_exe] = args.as_slice() else {
        eprintln!("usage: smoke_launch RUNTIME MODEL WORKDIR TOOL_EXE");
        std::process::exit(2);
    };
    let work = PathBuf::from(work).canonicalize()?;
    let repo = work.join("repo");
    let root = work.join("state");
    let id = "smoke-launch-20261219";
    let layout = Layout::new(&root);
    let paths = layout.build(id);
    std::fs::create_dir_all(&paths.dir)?;
    let lane = FrozenScript::builtin("skeleton").expect("a built-in lane");
    let clock = SystemClock;
    let ctx = BuildCtx { paths: &paths, clock: &clock };

    // A build log up to an open implement step (setup is skipped: the repository is the
    // worktree).
    let created = BuildCreated {
        id: id.into(),
        lane: "skeleton".into(),
        lane_hash: lane.hash(),
        repos: vec![RepoEntry {
            name: MAIN_REPO.into(),
            repo: repo.join(".git").display().to_string(),
            root_commit: "0".repeat(40),
            target: "main".into(),
            base: "0".repeat(40),
            branch: format!("lanefactory/{id}"),
            profile_sha256: lanefactory::sha256::hex(b""),
        }],
        state_root: root.display().to_string(),
        goal_sha256: lanefactory::sha256::hex(PROMPT.as_bytes()),
        tool: lanefactory::VERSION.into(),
        merge: false,
        merge_tests: false,
        review_first: false,
        review_brief: None,
        agents: vec![],
        script: Some(ScriptFile { file: format!("{}/{}", lanefactory::layout::SCRIPT_LANE, lane.file), api: scripthost::API }),
        max_sessions: None,
        args: Default::default(),
    };
    log::create(&paths.events(), &clock, |f| reducer::create(f, created))?;
    let setup = session::open_call(ctx, &Call::new("setup", Work::Setup, &CallArgs::default()), &RandomTokens.token())?;
    let setup_ok = StepResult {
        block: setup.block,
        kind: BlockType::Op,
        attempt: setup.attempt,
        verdict: Verdict::Ok,
        by: ResultBy::Driver,
        reason: None,
        artifacts: vec![],
        files: vec![],
        detail: ResultDetail::Setup(SetupDetail { worktrees: BTreeMap::new(), definitions: BTreeMap::new() }),
    };
    log::append(&paths.events(), &clock, |f| reducer::close_result(f, None, setup_ok))?;
    let step = session::open_call(ctx, &Call::new("implement", Work::Change, &CallArgs::default()), &RandomTokens.token())?;

    let mut env = BuildEnv::for_tests(&root, id, repo, runtime, tool_exe).with_definition("worker", DEFINITION).with_model("worker", model);
    for c in env.classes.by_name.values_mut() {
        c.effort = None;
    }
    env.extra_args = vec!["--no-session-persistence".into()];
    brief::write(&paths.resolve(&step.dir), PROMPT)?;
    let spec = build_spec(&env, &step)?;
    let mut opts = session_options(&env, &step)?;
    opts.timeout = std::time::Duration::from_secs(120);
    let step_ref = StepRef { block: step.block.clone(), attempt: step.attempt };
    let run = session::run_step(ctx, &step_ref, &spec, &opts, |k| std::env::var_os(k), &AtomicBool::new(false))?;

    // The summary: no session id, no account data, no environment values.
    // Read by Claude Code's own parser, which tells more than the runtime interface.
    let stream = std::fs::File::open(paths.resolve(&step.dir).join(lanefactory::layout::STREAM))?;
    let s = &lanefactory::stream::parse_reader(std::io::BufReader::new(stream))?;
    println!("cli_version: {}", s.cli_version.as_deref().unwrap_or("?"));
    println!("model: {}", s.model.as_deref().unwrap_or("?"));
    println!("session_id: {}", if s.session_id.is_some() { "present" } else { "absent" });
    println!("ended: {:?}, exit: {:?}, signal: {:?}", run.ended, run.exit, run.signal);
    println!("step closed: {:?}", run.closed);
    for m in &s.messages {
        let t = m.tokens;
        println!("message: input {} cache_read {} cache_write {} output {}", t.input, t.cache_read, t.cache_write, t.output);
    }
    match &s.result {
        Some(r) => {
            let t = r.totals;
            println!(
                "result: subtype {:?} is_error {} terminal_reason {:?} stop_reason {:?} turns {:?}",
                r.subtype, r.is_error, r.terminal_reason, r.stop_reason, r.num_turns
            );
            println!("totals: input {} cache_read {} cache_write {} output {}", t.input, t.cache_read, t.cache_write, t.output);
            println!("permission_denials: {}", r.permission_denials.len());
        }
        None => println!("result: none"),
    }
    println!("usage events written: {}", run.usage_written);
    println!("torn tail: {}, bad lines: {}", s.torn_tail, s.bad_lines);
    let kinds: Vec<&str> = log::read(&paths.events())?.events.iter().map(|e| e.data.kind()).collect();
    println!("log: {}", kinds.join(" "));
    Ok(())
}
