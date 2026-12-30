//! The runtime interface: everything the core asks of a coding-agent runtime. Internal,
//! with no stability promise. [`RuntimeId`] is a closed list; each method is a `match` into
//! the runtime's own module (Claude Code: [`crate::claude`]; Codex: [`crate::codex`]).
//!
//! Per runtime: the adapter data, the launch (files, arguments, environment,
//! `prefix_hash`), the stream parse, whether a session ends itself once its result is
//! accepted, whether its usage is per request, the preflight and the login check, the
//! environment-file names that never reach a session, and those that reach its own only.
//! Everything else about a session is the core's ([`crate::session`]).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::claude;
use crate::codex;
use crate::work::BlockType;

/// A runtime, by the id written in profiles (`classes.<name>.runtime`) and logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RuntimeId {
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
}

impl fmt::Display for RuntimeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An adapter's default model and effort for one class.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterClass {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// An adapter's data file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterData {
    /// The adapter id a profile names as `runtime`.
    pub adapter: String,
    /// The executable name looked up on `PATH`.
    pub executable: String,
    /// The accepted `effort` words.
    pub efforts: Vec<String>,
    pub classes: BTreeMap<String, AdapterClass>,
}

/// Everything one session launch needs, whatever the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInput {
    pub model: String,
    /// `None` passes no effort to the runtime.
    pub effort: Option<String>,
    /// The definition body (the agent's system prompt), from the definition snapshot.
    pub definition: String,
    /// The built-in tools the session is offered, a subset of [`claude::BUILTIN_TOOLS`] in its
    /// order; the caller sees to that. Codex has no such list and ignores it.
    pub tools: Vec<&'static str>,
    /// The `lanefactory` executable the runtime starts as `mcp-server` (Claude Code: also
    /// as `hook-result`).
    pub tool_exe: PathBuf,
    /// The resolved state root, passed to the tool as `LANEFACTORY_HOME`.
    pub state_root: PathBuf,
    pub build_id: String,
    /// The session's folder, absolute; the launch files go here. The step folder or, with a
    /// `reviewer`, that reviewer's folder in it.
    pub step_dir: PathBuf,
    /// The reviewer the session is, in a review step with several.
    pub reviewer: Option<String>,
    pub token: String,
    /// The working directory: the build's worktree.
    pub worktree: PathBuf,
    /// The git folders a commit in the worktree writes to: the repository's common directory
    /// and the worktree's own git directory, absolute. Codex adds them to its write sandbox;
    /// Claude Code refuses pushes in the repository of the first ([`claude::git_config`]).
    pub git_dirs: Vec<PathBuf>,
    pub first_message: String,
    /// Variables from the environment file (section 7); `PATH` here replaces the driver's.
    /// The launch leaves out the driver's own variables ([`RuntimeId::driver_owned`]).
    pub env_extra: BTreeMap<String, String>,
    /// The cap on one shell call in milliseconds; `None` sets none (`wait_window_s` = 0). Codex has no such cap and ignores it.
    pub shell_cap_ms: Option<u64>,
    /// The type of the step's block: it picks Codex's sandbox. Claude Code does not use it.
    pub block_type: BlockType,
    /// Extra runtime arguments; empty for a build's sessions (the smoke example passes
    /// `--no-session-persistence`).
    pub extra_args: Vec<String>,
}

impl SessionInput {
    /// The step folder's name (`LANEFACTORY_STEP`).
    pub fn step_name(&self) -> String {
        let dir = if self.reviewer.is_some() { self.step_dir.parent() } else { Some(self.step_dir.as_path()) };
        dir.and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Checks what the launch files rely on: `tool_exe`, `state_root`, `step_dir`,
    /// `worktree` and `git_dirs` are absolute and UTF-8 (the runtime starts the tool with the worktree as
    /// cwd; the files hold the paths as text), and the step folder has a name
    /// (`LANEFACTORY_STEP`).
    pub fn validate(&self) -> Result<(), String> {
        let paths = [("tool_exe", &self.tool_exe), ("state_root", &self.state_root), ("step_dir", &self.step_dir), ("worktree", &self.worktree)];
        for (name, p) in paths.into_iter().chain(self.git_dirs.iter().map(|d| ("git_dirs", d))) {
            if p.to_str().is_none() {
                return Err(format!("{name} {} is not UTF-8", p.display()));
            }
            if !p.is_absolute() {
                return Err(format!("{name} {} is not absolute", p.display()));
            }
        }
        if self.step_name().is_empty() {
            return Err(format!("step_dir {} has no folder name", self.step_dir.display()));
        }
        Ok(())
    }
}

/// What a runtime makes of a [`SessionInput`]; the core writes the files and spawns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The launch files as (path, bytes), all in the step folder.
    pub files: Vec<(PathBuf, Vec<u8>)>,
    /// The argument list after the program.
    pub args: Vec<OsString>,
    /// The session's whole environment (it starts empty).
    pub env: BTreeMap<String, OsString>,
    /// Recorded in `session.started`.
    pub prefix_hash: String,
}

/// The usage of one message id (Codex: of one turn).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecord {
    pub message_id: String,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// The account's usage limit as a session's stream tells it. Each adapter has one function
/// that recognises it (`stream::usage_limit`, `codex::usage_limit`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageLimit {
    /// The CLI's own message.
    pub message: Option<String>,
    /// When the limit resets, as text.
    pub resets: Option<String>,
}

impl UsageLimit {
    /// The longest message kept, in characters.
    pub const MESSAGE_MAX: usize = 300;
    /// The longest reset text kept, in characters.
    pub const RESETS_MAX: usize = 100;

    /// Both texts on one line and cut; an empty one is none.
    pub fn new(message: Option<&str>, resets: Option<&str>) -> Self {
        let line = |s: &str, max: usize| {
            let words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect();
            let text: String = words.join(" ").chars().take(max).collect();
            (!text.is_empty()).then_some(text)
        };
        Self { message: message.and_then(|m| line(m, Self::MESSAGE_MAX)), resets: resets.and_then(|r| line(r, Self::RESETS_MAX)) }
    }

    /// This limit, with what it does not say taken from an `earlier` one of the same stream.
    pub fn or(self, earlier: Option<UsageLimit>) -> Self {
        let earlier = earlier.unwrap_or_default();
        Self { message: self.message.or(earlier.message), resets: self.resets.or(earlier.resets) }
    }
}

/// What a session's stdout says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamSummary {
    pub session_id: Option<String>,
    /// One record per message id, in the order the ids first appeared.
    pub usage: Vec<UsageRecord>,
    /// The session's final output token count; `None` when the stream does not close with
    /// one.
    pub output_final: Option<u64>,
    /// Complete lines that could not be read and were skipped.
    pub bad_lines: usize,
    /// Whether the stream ends in an incomplete line.
    pub torn_tail: bool,
    /// The account's usage limit, when the stream shows it.
    pub usage_limit: Option<UsageLimit>,
}

impl RuntimeId {
    /// Every runtime this binary knows.
    pub const ALL: &'static [RuntimeId] = &[RuntimeId::ClaudeCode, RuntimeId::Codex];

    /// The id as profiles and logs write it.
    pub fn as_str(self) -> &'static str {
        match self {
            RuntimeId::ClaudeCode => "claude-code",
            RuntimeId::Codex => "codex",
        }
    }

    pub fn parse(s: &str) -> Option<RuntimeId> {
        Self::ALL.iter().copied().find(|r| r.as_str() == s)
    }

    /// The embedded adapter data.
    pub fn data(self) -> AdapterData {
        let text = match self {
            RuntimeId::ClaudeCode => claude::ADAPTER_TOML,
            RuntimeId::Codex => codex::ADAPTER_TOML,
        };
        toml::from_str(text).expect("embedded adapter data parses")
    }

    /// The launch of one session. `get` reads the driver's environment.
    pub fn launch(self, input: &SessionInput, get: impl Fn(&str) -> Option<OsString>) -> Launch {
        match self {
            RuntimeId::ClaudeCode => claude::launch(input, get),
            RuntimeId::Codex => codex::launch(input, get),
        }
    }

    /// Parses a session's stdout, holding at most one line in memory.
    pub fn parse_stream(self, reader: impl BufRead) -> io::Result<StreamSummary> {
        match self {
            RuntimeId::ClaudeCode => claude::parse_stream(reader),
            RuntimeId::Codex => codex::parse_stream(reader),
        }
    }

    /// Whether the session ends itself, in-process, once its result is accepted.
    pub fn stops_on_result(self) -> bool {
        match self {
            // The `PostToolUse` hook on the result tool (`lanefactory hook-result`).
            RuntimeId::ClaudeCode => true,
            // A hook's `continue: false` is ignored; the turn ends one request later.
            RuntimeId::Codex => false,
        }
    }

    /// Whether the stream tells the usage of each request, not only of a whole turn.
    pub fn per_request_usage(self) -> bool {
        match self {
            RuntimeId::ClaudeCode => true,
            RuntimeId::Codex => false,
        }
    }

    /// What must hold before a build's first session, looked up on `path`: the absolute
    /// path of the executable, or why the runtime cannot be used (one line).
    pub fn preflight(self, path: Option<&OsStr>) -> Result<PathBuf, String> {
        let exe = self.data().executable;
        path.and_then(|p| crate::repo::find_on_path(&exe, p)).ok_or_else(|| format!("runtime {exe} not found on PATH"))
    }

    /// The command that exits 0 when the runtime `exe` is logged in, in the environment of
    /// a session with the environment-file variables `env_extra`; `None` for a runtime
    /// without a check. `get` reads the driver's environment.
    pub fn login_check(self, exe: &Path, env_extra: &BTreeMap<String, String>, get: impl Fn(&str) -> Option<OsString>) -> Option<Command> {
        match self {
            RuntimeId::ClaudeCode => None,
            RuntimeId::Codex => Some(codex::login_check(exe, env_extra, get)),
        }
    }

    /// Whether an environment-file variable is the driver's own and so never reaches a
    /// session from the file.
    pub fn driver_owned(self, name: &str) -> bool {
        match self {
            RuntimeId::ClaudeCode => claude::driver_owned(name),
            RuntimeId::Codex => codex::driver_owned(name),
        }
    }

    /// The variables that carry this runtime's login: from the environment file they reach
    /// its own sessions only (D98). Codex names none: its login variables go to every process.
    pub fn login_vars(self) -> &'static [&'static str] {
        match self {
            RuntimeId::ClaudeCode => claude::LOGIN_VARS,
            RuntimeId::Codex => &[],
        }
    }
}

/// The runtime whose login the variable `name` carries ([`RuntimeId::login_vars`]).
pub fn login_owner(name: &str) -> Option<RuntimeId> {
    RuntimeId::ALL.iter().copied().find(|r| r.login_vars().contains(&name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const CC: RuntimeId = RuntimeId::ClaudeCode;
    const CODEX: RuntimeId = RuntimeId::Codex;

    #[test]
    fn ids_round_trip_and_match_the_adapter_data() {
        for &r in RuntimeId::ALL {
            assert_eq!(RuntimeId::parse(r.as_str()), Some(r));
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
            assert_eq!(serde_json::from_value::<RuntimeId>(r.as_str().into()).unwrap(), r);
            assert_eq!(r.data().adapter, r.as_str());
        }
        assert_eq!(CC.to_string(), "claude-code");
        assert_eq!(CC.data().executable, "claude");
        assert_eq!((CODEX.to_string().as_str(), CODEX.data().executable.as_str()), ("codex", "codex"));
        assert_eq!(RuntimeId::parse("gemini"), None);
        assert!(serde_json::from_str::<RuntimeId>("\"gemini\"").is_err());
    }

    #[test]
    fn what_the_core_does_for_a_runtime() {
        assert!(CC.stops_on_result() && CC.per_request_usage());
        assert!(!CODEX.stops_on_result() && !CODEX.per_request_usage());
        assert!(CC.login_check(Path::new("/x"), &BTreeMap::new(), |_| None).is_none());
        let cmd = CODEX.login_check(Path::new("/x"), &BTreeMap::new(), |_| None).unwrap();
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["login", "status"]);
    }

    #[test]
    fn preflight_finds_the_executable_or_says_why_not() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("preflight");
        let missing = Err("runtime claude not found on PATH".to_string());
        assert_eq!(CC.preflight(Some(tmp.path().as_os_str())), missing);
        assert_eq!(CC.preflight(None), missing);
        assert_eq!(CODEX.preflight(Some(tmp.path().as_os_str())), Err("runtime codex not found on PATH".to_string()));
        let exe = tmp.path().join("claude");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(CC.preflight(Some(tmp.path().as_os_str())), Ok(exe));
    }

    #[test]
    fn driver_owned_names() {
        for k in ["BASH_MAX_TIMEOUT_MS", "FORCE_PROMPT_CACHING_5M", "MCP_TIMEOUT", "LANEFACTORY_TOKEN"] {
            assert!(CC.driver_owned(k), "{k}");
        }
        assert!(!CC.driver_owned("PATH") && !CC.driver_owned("CARGO_HOME"));
        assert!(CODEX.driver_owned("LANEFACTORY_TOKEN") && !CODEX.driver_owned("CODEX_HOME"));
    }

    #[test]
    fn login_variables_have_an_owner() {
        for k in ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_AWS_API_KEY"] {
            assert_eq!(login_owner(k), Some(CC), "{k}");
        }
        for k in ["PATH", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "ANTHROPIC_BASE_URL"] {
            assert_eq!(login_owner(k), None, "{k}");
        }
        assert!(CODEX.login_vars().is_empty());
    }

    #[test]
    fn the_stream_as_the_core_reads_it() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream/hook-stop.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let s = CC.parse_stream(text.as_bytes()).unwrap();
        assert_eq!(s.session_id.as_deref(), Some("11111111-0000-4000-8000-000000000001"));
        let record = |id: &str, cache_read, cache_write| UsageRecord { message_id: id.into(), input: 2, cache_read, cache_write, output: 24 };
        assert_eq!(s.usage, [record("msg_01Example000000000000001", 0, 3553), record("msg_01Example000000000000002", 3553, 61)]);
        assert_eq!((s.output_final, s.bad_lines, s.torn_tail), (Some(108), 0, false));
        // Without the closing result: no final count; skipped lines and the tail are told.
        let kept: String = text.lines().filter(|l| !l.contains(r#""type":"result""#)).map(|l| format!("{l}\n")).collect();
        let s = CC.parse_stream(format!("{kept}not json\n{{\"type\"").as_bytes()).unwrap();
        assert_eq!((s.usage.len(), s.output_final, s.bad_lines, s.torn_tail), (2, None, 1, true));
    }

    #[test]
    fn a_usage_limit_is_one_line_and_cut() {
        let l = UsageLimit::new(Some(" You've hit\n\tyour \u{1b} limit "), Some(" \n"));
        assert_eq!(l, UsageLimit { message: Some("You've hit your limit".into()), resets: None });
        let l = UsageLimit::new(Some(&"ä".repeat(400)), Some(&"x".repeat(400)));
        assert_eq!((l.message.unwrap().chars().count(), l.resets.unwrap().len()), (300, 100));
    }

    #[test]
    fn validate_paths() {
        let input = || SessionInput {
            model: "m".into(),
            effort: None,
            definition: String::new(),
            tools: vec![],
            tool_exe: "/opt/lanefactory".into(),
            state_root: "/state".into(),
            build_id: "b".into(),
            step_dir: "/state/builds/b/steps/02-implement-a1".into(),
            reviewer: None,
            token: "t".into(),
            worktree: "/state/worktrees/b".into(),
            git_dirs: vec!["/repo/.git".into()],
            first_message: String::new(),
            env_extra: BTreeMap::new(),
            shell_cap_ms: None,
            block_type: BlockType::Change,
            extra_args: vec![],
        };
        assert_eq!(input().validate(), Ok(()));
        let mut s = input();
        s.worktree = "wt".into();
        assert!(s.validate().unwrap_err().contains("worktree"));
        let mut s = input();
        s.git_dirs.push(".git".into());
        assert!(s.validate().unwrap_err().contains("git_dirs .git is not absolute"));
        let mut s = input();
        s.step_dir = "/".into();
        assert!(s.validate().unwrap_err().contains("no folder name"));
    }
}
