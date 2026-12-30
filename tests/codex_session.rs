//! One Codex session for a session step: the argument list the child sees for both
//! sandboxes in a linked worktree, its environment and instructions file, the usage of its
//! turns, the stop after an accepted result and the close without one. The runtime is
//! `tests/fixtures/fake-codex.sh`; no test starts the real Codex or uses the network.

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::world::{becomes_gone, ok_session};
use common::*;
use lanefactory::event::*;
use lanefactory::launch::{BuildEnv, SessionSpec, build_spec, session_options};
use lanefactory::profile::ClassSpec;
use lanefactory::repo::Repo;
use lanefactory::runtime::RuntimeId;
use lanefactory::session::{self, BuildCtx, Closed, Ended, RESULT_GRACE, SessionOptions, SessionRun};
use lanefactory::work::BlockType;

const DEFINITION: &str = "You are a step agent.\n";

/// A started build at implement attempt 1 whose worktree is a linked worktree of `repo`
/// and whose worker runs on the fake Codex.
struct Bench {
    h: Harness,
    step: StepOpened,
    repo: PathBuf,
    worktree: PathBuf,
}

fn ctx(h: &Harness) -> BuildCtx<'_> {
    h.ctx()
}

/// A real `PATH`, a marker value for anything else.
fn driver_env(k: &str) -> Option<OsString> {
    if k == "PATH" { std::env::var_os("PATH") } else { Some(OsString::from(format!("driver-{k}"))) }
}

impl Bench {
    fn new(tag: &str) -> Self {
        let h = Harness::new(tag);
        let root = h.tmp.path();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let base = commit_file(&repo, "README", "base\n");
        let worktree = root.join("worktrees").join(ID);
        git(&repo, &["worktree", "add", "-q", "-b", &format!("lanefactory/{ID}"), worktree.to_str().unwrap()]);
        h.create_at(&base);
        h.driver_started();
        h.setup_ok();
        let step = session::open_call(ctx(&h), &h.call("implement"), "feedfacefeedfacefeedfacefeedface").unwrap();
        lanefactory::brief::write(&h.paths.resolve(&step.dir), "the brief\n").unwrap();
        Self { h, step, repo, worktree }
    }

    fn env(&self, fake: &[(&str, &str)]) -> BuildEnv {
        let mut env =
            BuildEnv::for_tests(self.h.tmp.path(), ID, &self.worktree, "/nonexistent", env!("CARGO_BIN_EXE_lanefactory")).with_env_extra(fake.iter().copied());
        let class = ClassSpec { runtime: RuntimeId::Codex, model: Some("gpt-6.3-astra".into()), effort: Some("medium".into()), agent: None };
        env.classes.by_name.insert("worker".into(), class);
        env.runtimes.insert(RuntimeId::Codex, fixture("fake-codex.sh"));
        env.git_dirs = Repo::discover(&self.repo).unwrap().git_dirs(&self.worktree).unwrap();
        env.with_definition("worker", DEFINITION)
    }

    fn spec(&self, fake: &[(&str, &str)]) -> SessionSpec {
        build_spec(&self.env(fake), &self.step).unwrap()
    }

    fn opts(&self) -> SessionOptions {
        let mut o = session_options(&self.env(&[]), &self.step).unwrap();
        assert_eq!((o.result_grace, RESULT_GRACE), (RESULT_GRACE, Duration::from_secs(120)));
        o.kill_grace = Duration::from_millis(200);
        o
    }

    fn run(&self, spec: &SessionSpec, opts: &SessionOptions) -> SessionRun {
        let step = StepRef { block: self.step.block.clone(), attempt: self.step.attempt };
        session::run_step(ctx(&self.h), &step, spec, opts, driver_env, &AtomicBool::new(false)).unwrap()
    }

    fn events_after_open(&self) -> Vec<Event> {
        let ev = lanefactory::log::read(&self.h.paths.events()).unwrap().events;
        let at = ev.iter().rposition(|e| matches!(e.data, EventData::StepOpened(_))).unwrap();
        ev[at + 1..].to_vec()
    }

    fn kinds_after_open(&self) -> Vec<&'static str> {
        self.events_after_open().iter().map(|e| e.data.kind()).collect()
    }
}

fn text(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

#[test]
fn what_the_child_sees_in_both_sandboxes() {
    for (kind, tag) in [(BlockType::Change, "codex-argv-write"), (BlockType::Review, "codex-argv-read")] {
        let b = Bench::new(tag);
        let rec = b.h.tmp.path().join("rec");
        std::fs::create_dir_all(&rec).unwrap();
        let mut spec = b.spec(&[("FAKE_RECORD", &text(&rec))]);
        spec.input.block_type = kind;
        let run = b.run(&spec, &b.opts());
        // Exited with no accepted result: `no-result`, as on Claude Code.
        assert_eq!((run.ended, run.exit, run.closed), (Ended::Exited, Some(0), Closed::Interrupted(InterruptReason::NoResult)));
        assert_eq!(b.kinds_after_open(), ["session.started", "usage", "step.interrupted"]);

        let common = b.repo.join(".git").canonicalize().unwrap();
        let dir = b.h.paths.resolve(&b.step.dir);
        let sandbox = match kind {
            BlockType::Review => vec!["-s".to_string(), "read-only".into()],
            _ => {
                let own = common.join("worktrees").join(ID);
                assert!(own.is_dir(), "the worktree's own git folder");
                ["-s", "workspace-write", "--add-dir", &text(&common), "--add-dir", &text(&own)].map(String::from).into()
            }
        };
        let lane = |k: &str, v: &str| ["-c".to_string(), format!("mcp_servers.lane.{k}={v}")];
        let set = |k: &str, v: &str| ["-c".to_string(), format!("{k}={v}")];
        let mut want: Vec<String> = ["exec", "--ignore-user-config", "--ignore-rules", "--skip-git-repo-check", "-C"].map(String::from).into();
        want.extend([text(&b.worktree), "-m".into(), "gpt-6.3-astra".into()]);
        want.extend(set("model_reasoning_effort", "medium"));
        want.extend(set("approval_policy", "never"));
        want.extend(set("model_instructions_file", &text(&dir.join("instructions.md"))));
        want.extend(set("include_apps_instructions", "false"));
        want.extend(set("skills.include_instructions", "false"));
        want.extend(set("project_doc_max_bytes", "0"));
        want.extend(lane("command", env!("CARGO_BIN_EXE_lanefactory")));
        want.extend(lane("args", "[\"mcp-server\"]"));
        want.extend(lane("env.LANEFACTORY_HOME", &format!("\"{}\"", text(b.h.tmp.path()))));
        want.extend(lane("env.LANEFACTORY_BUILD", &format!("\"{ID}\"")));
        want.extend(lane("env.LANEFACTORY_STEP", "\"02-implement-a1\""));
        want.extend(lane("env.LANEFACTORY_TOKEN", "\"feedfacefeedfacefeedfacefeedface\""));
        want.extend(lane("env.LANEFACTORY_INSTRUCTIONS", "\"1\""));
        want.extend(lane("default_tools_approval_mode", "approve"));
        want.extend(lane("tool_timeout_sec", "600"));
        want.extend(sandbox);
        want.extend(["--json".into(), "Call the brief tool and follow it.".into()]);
        let args = std::fs::read_to_string(rec.join("args")).unwrap();
        assert_eq!(args.lines().collect::<Vec<_>>(), want);

        assert_eq!(std::fs::read_to_string(rec.join("cwd")).unwrap().trim(), text(&b.worktree));
        let env = std::fs::read_to_string(rec.join("env")).unwrap();
        let mut keys: Vec<&str> = env.lines().filter_map(|l| l.split_once('=')).map(|(k, _)| k).collect();
        keys.retain(|k| !matches!(*k, "PWD" | "OLDPWD" | "SHLVL" | "_"));
        keys.sort();
        assert_eq!(keys, ["CODEX_HOME", "FAKE_RECORD", "HOME", "LANG", "PATH", "TERM", "USER"]);
        assert!(env.lines().any(|l| l == "CODEX_HOME=driver-CODEX_HOME"), "{env}");
        assert_eq!(std::fs::read_to_string(dir.join("instructions.md")).unwrap(), DEFINITION);
        for f in ["agents.json", "settings.json", "mcp.json"] {
            assert!(!dir.join(f).exists(), "{f}");
        }
    }
}

/// The script commits and reports `ok` over the real MCP server, then the process stays:
/// the group is stopped after the grace, the step stays closed by its result and the
/// turn's usage is still written.
#[test]
fn a_session_that_outlives_its_result_is_stopped_after_the_grace() {
    let b = Bench::new("codex-after-result");
    let tmp = b.h.tmp.path();
    let (script, out, child) = (tmp.join("script"), tmp.join("mcp.out"), tmp.join("child.pid"));
    std::fs::write(&script, ok_session().join("\n") + "\n").unwrap();
    let fake = [("FAKE_MCP", text(&script)), ("FAKE_MCP_OUT", text(&out)), ("FAKE_CHILD", text(&child)), ("FAKE_SLEEP", "60".into())];
    let fake: Vec<(&str, &str)> = fake.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut opts = b.opts();
    opts.result_grace = Duration::from_secs(2);
    let t0 = Instant::now();
    let run = b.run(&b.spec(&fake), &opts);
    let took = t0.elapsed();
    let replies = std::fs::read_to_string(&out).unwrap();
    assert!(replies.lines().next().unwrap().contains("mcp__lane__brief"), "the server names its tools: {replies}");
    assert!(replies.contains("the brief") && replies.contains("accepted"), "{replies}");
    assert_eq!((run.ended, run.closed), (Ended::AfterResult, Closed::Elsewhere));
    assert!(took >= Duration::from_secs(2) && took < Duration::from_secs(30), "{took:?}");
    assert_eq!(b.kinds_after_open(), ["session.started", "step.result", "usage"], "nothing closes the step again");
    assert_eq!(b.h.finished(), ["setup", "implement"], "the build goes on");
    assert!(becomes_gone(run.pid.unwrap().into()));
    assert!(becomes_gone(std::fs::read_to_string(&child).unwrap().trim().parse().unwrap()), "the whole group is stopped");
}

#[test]
fn a_session_that_ends_after_its_result_is_not_stopped() {
    let b = Bench::new("codex-own-end");
    let script = b.h.tmp.path().join("script");
    std::fs::write(&script, ok_session().join("\n") + "\n").unwrap();
    let run = b.run(&b.spec(&[("FAKE_MCP", &text(&script)), ("FAKE_SLEEP", "1")]), &b.opts());
    assert_eq!((run.ended, run.exit, run.closed), (Ended::Exited, Some(0), Closed::Elsewhere));
}

#[test]
fn turns_become_usage_events() {
    let b = Bench::new("codex-usage");
    let run = b.run(&b.spec(&[("FAKE_STREAM", &text(&fixture("stream/codex-turns.jsonl"))), ("FAKE_TORN", "1")]), &b.opts());
    assert_eq!((run.usage_written, run.stream.output_final, run.stream.torn_tail), (2, Some(45), true));
    let thread = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    let usage: Vec<_> = b
        .events_after_open()
        .into_iter()
        .filter_map(|e| match e.data {
            EventData::Usage(u) => Some((u.session_id, u.message_id, [u.input, u.cache_read, u.cache_write, u.output])),
            _ => None,
        })
        .collect();
    let want = |n: u32, t: [u64; 4]| (thread.to_string(), format!("{thread}:turn-{n}"), t);
    assert_eq!(usage, [want(1, [315, 24448, 0, 122]), want(2, [5396, 24704, 512, 45])]);
}
