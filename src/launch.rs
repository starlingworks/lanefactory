//! Launch inputs: [`BuildEnv`], what a build's
//! sessions and gates are started from, and [`build_spec`], the one function that builds a
//! session's [`SessionSpec`]. A `BuildEnv` lives in driver memory only and is never written:
//! it holds environment-file values.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::agentfile::{AgentFile, AgentFiles};
use crate::definition::{self, Definition};
use crate::event::StepOpened;
use crate::gate::GateEnv;
use crate::layout::Layout;
use crate::profile::{ClassSpec, Classes, Profile, REVIEWER, WORKER, reviewer_key};
use crate::runtime::{RuntimeId, SessionInput};
use crate::session::SessionOptions;
use crate::work::{BlockType, RunsAs};

/// The first message of every session (contract section 7, launch folder): identical for
/// every build and step; build details reach the model through the brief.
pub const FIRST_MESSAGE: &str = "Call the brief tool and follow it.";

/// Everything a build's sessions and gates are launched from, made by `setup`.
#[derive(Debug, Clone)]
pub struct BuildEnv {
    /// The state root.
    pub layout: Layout,
    pub build_id: String,
    /// The `lanefactory` executable the runtime starts as `mcp-server` and `hook-result`.
    pub tool_exe: PathBuf,
    /// The executable, absolute, of every runtime an enabled session block
    /// uses.
    pub runtimes: BTreeMap<RuntimeId, PathBuf>,
    pub profile: Profile,
    pub classes: Classes,
    /// Class to definition, for every class an enabled session block uses; `reviewer/<name>`
    /// for each of several reviewers.
    pub definitions: BTreeMap<String, Definition>,
    /// The environment file's variables and those of [`crate::cpus::server_env`]; never written
    /// anywhere.
    pub env_extra: BTreeMap<String, String>,
    /// The build's worktree, absolute.
    pub worktree: PathBuf,
    /// The worktree's git folders ([`SessionInput::git_dirs`]).
    pub git_dirs: Vec<PathBuf>,
    /// Extra runtime arguments ([`SessionInput::extra_args`]); empty for a build.
    pub extra_args: Vec<String>,
}

/// What one session is started from: its runtime, that runtime's executable and the
/// runtime-neutral input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpec {
    pub runtime: RuntimeId,
    pub exe: PathBuf,
    pub input: SessionInput,
}

/// Why a launch spec could not be built (a driver error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError(pub String);

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchError {}

impl BuildEnv {
    /// The shell-call cap in milliseconds: `wait_window_s * 1000`, none for 0.
    pub fn shell_cap_ms(&self) -> Option<u64> {
        let s = self.profile.wait_window_s;
        (s > 0).then(|| s * 1000)
    }

    /// The gate variables of a check step of this build, with the environment file's
    /// variables and the allowed part of the driver's environment `driver`.
    pub fn gate_env(&self, block: &str, commit: &str, base: &str, driver: &[(OsString, OsString)]) -> GateEnv {
        GateEnv {
            build: self.build_id.clone(),
            block: block.to_string(),
            commit: commit.to_string(),
            base: base.to_string(),
            goal: self.layout.build(&self.build_id).goal(),
            extra: self.env_extra.clone(),
            driver: crate::gate::filter_env(driver.iter().cloned()),
            max_cpus: Some(self.profile.max_cpus),
        }
    }

    /// A `BuildEnv` for tests and the smoke example: the minimal profile (one `[[tests]]`
    /// entry `true`, defaults otherwise), the default classes on Claude Code,
    /// and for each class with a model a definition of the shared rules with no primer and
    /// an empty file map. No environment file and no git folders.
    pub fn for_tests(
        state_root: impl Into<PathBuf>,
        build_id: &str,
        worktree: impl Into<PathBuf>,
        runtime: impl Into<PathBuf>,
        tool_exe: impl Into<PathBuf>,
    ) -> BuildEnv {
        let profile = Profile::parse(b"schema = 1\nlane = \"skeleton\"\n[[tests]]\nrun = [\"true\"]\n").expect("the test profile parses");
        let classes = Classes::resolve(&profile, &AgentFiles::new()).expect("the default classes resolve");
        let rules = crate::texts::SHARED_RULES;
        let definitions = classes
            .by_name
            .iter()
            .filter(|(_, c)| c.model.is_some())
            .map(|(name, c)| {
                let key = definition::key(c.runtime.as_str(), name, rules, b"", "");
                let def = Definition { key, body: definition::body(rules, "", "") };
                (name.clone(), def)
            })
            .collect();
        BuildEnv {
            layout: Layout::new(state_root),
            build_id: build_id.to_string(),
            tool_exe: tool_exe.into(),
            runtimes: BTreeMap::from([(RuntimeId::ClaudeCode, runtime.into())]),
            profile,
            classes,
            definitions,
            env_extra: BTreeMap::new(),
            worktree: worktree.into(),
            git_dirs: vec![],
            extra_args: vec![],
        }
    }

    /// The environment file's variables replaced (test constructor).
    pub fn with_env_extra<K: Into<String>, V: Into<String>>(mut self, vars: impl IntoIterator<Item = (K, V)>) -> Self {
        self.env_extra = vars.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        self
    }

    /// The definition of `class` replaced by `body`, keyed as if `body` were the shared
    /// rules (test constructor).
    pub fn with_definition(mut self, class: &str, body: &str) -> Self {
        let runtime = self.classes.get(class).expect("a known class").runtime;
        let def = Definition { key: definition::key(runtime.as_str(), class, body, b"", ""), body: body.to_string() };
        self.definitions.insert(class.to_string(), def);
        self
    }

    /// The model of `class` replaced (test constructor).
    pub fn with_model(mut self, class: &str, model: &str) -> Self {
        if let Some(c) = self.classes.by_name.get_mut(class) {
            c.model = Some(model.to_string());
        }
        self
    }

    /// `wait_window_s` replaced (test constructor; not range-checked).
    pub fn with_wait_window_s(mut self, s: u64) -> Self {
        self.profile.wait_window_s = s;
        self
    }

    fn step_dir(&self, opened: &StepOpened) -> PathBuf {
        self.layout.build(&self.build_id).resolve(&opened.dir)
    }

    fn definition_of(&self, class: &str) -> Result<&Definition, LaunchError> {
        self.definitions.get(class).ok_or_else(|| LaunchError(format!("class {class} has no definition")))
    }
}

/// What the session of `opened` starts with: the class spec and the definition of the
/// call's `class` (else `worker`) or, for a `reviewer` of a step with several, of that
/// reviewer.
fn used<'a>(
    env: &'a BuildEnv,
    opened: &StepOpened,
    class: Option<&str>,
    reviewer: Option<&str>,
) -> Result<(String, &'a ClassSpec, &'a Definition), LaunchError> {
    if opened.runs_as != RunsAs::Session {
        return Err(LaunchError(format!("step {} does not run as a session", opened.block)));
    }
    let class = class.unwrap_or(WORKER);
    let (key, spec) = match reviewer {
        None => (class.to_string(), env.classes.get(class)),
        Some(r) => (reviewer_key(r), env.classes.reviewers.iter().find(|(n, _)| n == r).map(|(_, s)| s)),
    };
    let spec = spec.ok_or_else(|| LaunchError(format!("unknown class {key}")))?;
    let definition = env.definition_of(&key)?;
    Ok((key, spec, definition))
}

/// The agent file whose text and tool list the session of `opened` gets: the one of its
/// class in a review on the class `reviewer`, or of one of several reviewers, and in a change
/// on the class `worker`. Any other step on such a class has its model and effort only.
pub fn agent_of<'a>(env: &'a BuildEnv, opened: &StepOpened, class: Option<&str>, reviewer: Option<&str>) -> Result<Option<&'a AgentFile>, LaunchError> {
    let (_, spec, _) = used(env, opened, class, reviewer)?;
    let serves = match opened.kind {
        BlockType::Review => reviewer.is_some() || class == Some(REVIEWER),
        BlockType::Change => class.unwrap_or(WORKER) == WORKER,
        _ => false,
    };
    Ok(spec.agent.as_ref().filter(|_| serves))
}

/// The spec of the session of an opened session step: the runtime (with its executable),
/// model and effort of the call's `class`, the class's definition body, the step folder,
/// token and block type of `opened`, the constant first message, the environment file's
/// variables and the shell cap, and the tools of its agent file ([`agent_of`]), else all six. With a `reviewer` of a step with several, that reviewer's
/// class spec, definition and folder in the step folder. The only constructor of a
/// [`SessionSpec`].
pub fn build_spec_for(env: &BuildEnv, opened: &StepOpened, class: Option<&str>, reviewer: Option<&str>) -> Result<SessionSpec, LaunchError> {
    let agent = agent_of(env, opened, class, reviewer)?;
    let (class, spec, definition) = used(env, opened, class, reviewer)?;
    let model = spec.model.clone().ok_or_else(|| LaunchError(format!("class {class} has no model")))?;
    let runtime = spec.runtime;
    let exe = env.runtimes.get(&runtime).ok_or_else(|| LaunchError(format!("runtime {runtime} of class {class} has no executable")))?;
    let step_dir = env.step_dir(opened);
    let input = SessionInput {
        model,
        effort: spec.effort.clone(),
        definition: definition.body.clone(),
        tools: agent.map_or_else(|| crate::claude::BUILTIN_TOOLS.to_vec(), |a| a.tools.clone()),
        tool_exe: env.tool_exe.clone(),
        state_root: env.layout.root.clone(),
        build_id: env.build_id.clone(),
        step_dir: reviewer.map_or(step_dir.clone(), |r| step_dir.join(r)),
        reviewer: reviewer.map(str::to_string),
        token: opened.token.clone(),
        worktree: env.worktree.clone(),
        git_dirs: env.git_dirs.clone(),
        first_message: FIRST_MESSAGE.to_string(),
        env_extra: env.env_extra.clone(),
        shell_cap_ms: env.shell_cap_ms(),
        block_type: opened.kind,
        extra_args: env.extra_args.clone(),
    };
    Ok(SessionSpec { runtime, exe: exe.clone(), input })
}

/// [`build_spec_for`] the one session of a step on the class `worker`.
pub fn build_spec(env: &BuildEnv, opened: &StepOpened) -> Result<SessionSpec, LaunchError> {
    build_spec_for(env, opened, None, None)
}

/// The session options of `opened` (with a `reviewer`, of its session): the profile's step
/// timeout and number of CPUs, the definition key and the path of its agent file ([`agent_of`]).
pub fn session_options_for(env: &BuildEnv, opened: &StepOpened, class: Option<&str>, reviewer: Option<&str>) -> Result<SessionOptions, LaunchError> {
    let (_, _, definition) = used(env, opened, class, reviewer)?;
    let agent = agent_of(env, opened, class, reviewer)?.map(|a| a.path.clone());
    Ok(SessionOptions { agent, max_cpus: Some(env.profile.max_cpus), ..SessionOptions::new(env.profile.step_timeout_m, definition.key.clone()) })
}

/// [`session_options_for`] the one session of a step on the class `worker`.
pub fn session_options(env: &BuildEnv, opened: &StepOpened) -> Result<SessionOptions, LaunchError> {
    session_options_for(env, opened, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(n: u32, block: &str, attempt: u32, token: &str) -> StepOpened {
        StepOpened {
            n,
            block: block.into(),
            kind: if block == "implement" { BlockType::Change } else { BlockType::Op },
            op: crate::work::Work::Change,
            attempt,
            use_n: 1,
            try_n: 1,
            args_sha256: "a".into(),
            token: token.into(),
            dir: crate::layout::step_dir(n, block, attempt),
            runs_as: if block == "implement" { RunsAs::Session } else { RunsAs::Command },
            repair_of: None,
            reviewers: vec![],
            ending: None,
            line: None,
        }
    }

    fn env() -> BuildEnv {
        BuildEnv::for_tests("/state", "api-x-20261219", "/state/worktrees/api-x-20261219", "/opt/claude", "/opt/lanefactory")
    }

    #[test]
    fn spec_from_the_build_env_and_the_opened_step() {
        let e = env().with_env_extra([("PATH", "/env/bin")]);
        let o = opened(2, "implement", 1, "t0k");
        let spec = build_spec(&e, &o).unwrap();
        assert_eq!((spec.runtime, spec.exe), (RuntimeId::ClaudeCode, PathBuf::from("/opt/claude")));
        let s = spec.input;
        assert_eq!(s.block_type, BlockType::Change);
        assert_eq!((s.model.as_str(), s.effort.as_deref()), ("opus", Some("medium")), "adapter defaults for worker");
        assert_eq!(s.step_dir, PathBuf::from("/state/builds/api-x-20261219/steps/02-implement-a1"));
        assert_eq!((s.token.as_str(), s.first_message.as_str()), ("t0k", FIRST_MESSAGE));
        assert_eq!(s.definition, e.definitions["worker"].body);
        assert_eq!(s.tools, crate::claude::BUILTIN_TOOLS);
        assert_eq!(s.shell_cap_ms, Some(200_000), "default wait_window_s 200");
        assert_eq!(s.env_extra["PATH"], "/env/bin");
        assert_eq!(s.validate(), Ok(()));
        let opts = session_options(&e, &o).unwrap();
        assert_eq!(opts.definition, e.definitions["worker"].key);
        assert_eq!(opts.step_timeout_m, 90);
        assert_eq!(build_spec(&e.clone().with_wait_window_s(0), &o).unwrap().input.shell_cap_ms, None);
        // Only session blocks; a class needs a model and a definition.
        assert!(build_spec(&e, &opened(1, "setup", 1, "t")).unwrap_err().0.contains("does not run as a session"));
        let mut no_def = e.clone();
        no_def.definitions.clear();
        assert!(build_spec(&no_def, &o).unwrap_err().0.contains("no definition"));
        let mut no_exe = e.clone();
        no_exe.runtimes.clear();
        assert!(build_spec(&no_exe, &o).unwrap_err().0.contains("runtime claude-code of class worker has no executable"));
        let mut no_model = e.clone();
        no_model.classes.by_name.get_mut("worker").unwrap().model = None;
        assert!(build_spec(&no_model, &o).unwrap_err().0.contains("no model"));
    }

    #[test]
    fn a_reviewer_gets_its_own_spec_definition_and_folder() {
        let mut e = env();
        let spec = ClassSpec { runtime: RuntimeId::Codex, model: Some("m".into()), effort: None, agent: None };
        e.classes.reviewers = vec![("b".into(), spec)];
        e.runtimes.insert(RuntimeId::Codex, "/opt/codex".into());
        let definition = Definition { key: "k".into(), ..e.definitions["worker"].clone() };
        e.definitions.insert(reviewer_key("b"), definition);
        let o = StepOpened { kind: BlockType::Review, runs_as: RunsAs::Session, reviewers: vec!["b".into()], ..opened(5, "review", 1, "t") };
        let s = build_spec_for(&e, &o, Some("reviewer"), Some("b")).unwrap();
        assert_eq!((s.runtime, s.exe, s.input.model.as_str()), (RuntimeId::Codex, PathBuf::from("/opt/codex"), "m"));
        assert_eq!(s.input.step_dir, e.step_dir(&o).join("b"));
        assert_eq!(s.input.reviewer.as_deref(), Some("b"));
        assert_eq!(session_options_for(&e, &o, Some("reviewer"), Some("b")).unwrap().definition, "k");
        assert!(build_spec_for(&e, &o, Some("reviewer"), Some("c")).unwrap_err().0.contains("unknown class reviewer/c"));
    }

    /// The agent of a class counts in its own kind of step; the other steps on the class run on
    /// its model and effort alone.
    #[test]
    fn an_agent_file_serves_only_its_own_kind_of_step() {
        let mut e = env();
        let agent = |path: &str| crate::agentfile::parse(path, b"---\nname: a\ndescription: d\ntools: Bash, Read\n---\nx\n").unwrap();
        for (class, path) in [("reviewer", "r.md"), ("worker", "w.md")] {
            let c = e.classes.by_name.get_mut(class).unwrap();
            (c.agent, c.model) = (Some(agent(path)), Some("from-the-file".into()));
        }
        let several = ClassSpec { agent: Some(agent("b.md")), ..e.classes.by_name["reviewer"].clone() };
        e.classes.reviewers = vec![("b".into(), several)];
        e.definitions.insert(reviewer_key("b"), e.definitions["reviewer"].clone());
        for (kind, class, reviewer, want) in [
            (BlockType::Review, Some("reviewer"), None, Some("r.md")),
            (BlockType::Review, Some("reviewer"), Some("b"), Some("b.md")),
            (BlockType::Review, Some("worker"), None, None),
            (BlockType::Review, None, None, None),
            (BlockType::Change, None, None, Some("w.md")),
            (BlockType::Change, Some("worker"), None, Some("w.md")),
            (BlockType::Change, Some("reviewer"), None, None),
            (BlockType::Author, Some("reviewer"), None, None),
            (BlockType::Author, Some("worker"), None, None),
        ] {
            let o = StepOpened { kind, runs_as: RunsAs::Session, ..opened(5, "x", 1, "t") };
            let input = build_spec_for(&e, &o, class, reviewer).unwrap().input;
            let all = crate::claude::BUILTIN_TOOLS;
            assert_eq!(input.tools, if want.is_some() { &all[..2] } else { all }, "{kind:?} {class:?}");
            assert_eq!(input.model, "from-the-file", "{kind:?} {class:?}");
            assert_eq!(session_options_for(&e, &o, class, reviewer).unwrap().agent.as_deref(), want, "{kind:?} {class:?}");
        }
    }

    #[test]
    fn gate_env_carries_the_environment_file() {
        let e = env().with_env_extra([("CARGO_HOME", "/c")]);
        let driver = [("HOME".into(), "/h".into()), ("SECRET".into(), "x".into())];
        let g = e.gate_env("verify", "c1", "b0", &driver);
        assert_eq!(g.driver, [("HOME".into(), "/h".into())], "only the allowed part is kept");
        assert_eq!(g.goal, PathBuf::from("/state/builds/api-x-20261219/goal.md"));
        assert_eq!((g.build.as_str(), g.block.as_str(), g.commit.as_str(), g.base.as_str()), ("api-x-20261219", "verify", "c1", "b0"));
        assert_eq!(g.extra["CARGO_HOME"], "/c");
        assert_eq!(g.max_cpus, Some(e.profile.max_cpus));
    }
}
