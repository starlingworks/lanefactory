//! The Claude Code runtime behind [`crate::runtime`] (contract section 7, the measured launch
//! manifest and permission rules): the adapter data, the agent definition,
//! settings and MCP configuration files of the step folder, the argument list and the
//! environment of one session, and its stream in the core's terms ([`crate::stream`] is
//! the parser).
//!
//! Frozen names: MCP server `lane`, tools `mcp__lane__brief` and `mcp__lane__result`,
//! allow-list entry `mcp__lane`, hook matcher `mcp__lane__result`. Permission mode `auto`
//! (this tool's name) maps to `--permission-mode dontAsk` with the allow and deny lists in
//! the settings file; `auto` is never passed to the runtime.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::mcp::REVIEWER_VAR;
use crate::runtime::{Launch, RuntimeId, SessionInput, StreamSummary, UsageRecord};

/// The embedded adapter data ([`RuntimeId::data`]).
pub const ADAPTER_TOML: &str = include_str!("adapters/claude-code.toml");
/// The MCP server name (frozen: it is part of the request prefix).
pub const MCP_SERVER: &str = "lane";
/// The brief tool's full name.
pub const TOOL_BRIEF: &str = "mcp__lane__brief";
/// The result tool's full name; also the hook matcher.
pub const TOOL_RESULT: &str = "mcp__lane__result";
/// The agent name in the definition file; one constant name for every build and step so
/// the request prefix is shared.
pub const AGENT_NAME: &str = "lane-step";
/// The definition's description.
pub const AGENT_DESCRIPTION: &str = "A step agent of a lanefactory build.";
/// The per-call timeout of the MCP server entry, in milliseconds (contract
/// section 7).
pub const MCP_TIMEOUT_MS: u64 = 60_000;
/// The hook timeout in seconds (the definition specimen's value).
pub const HOOK_TIMEOUT_S: u64 = 5;

/// `bashOutputMaxChars` of the settings file. Measured in M1.5 (CLI
/// 2.1.352): a real setting, the number of characters of a successful shell command's
/// output the model receives inline (the runtime's default is 30,000, clamped to 4,000 to
/// 128,000); longer output is saved to a file outside the worktree and the model gets a
/// 2 KB preview and the path. It does not appear in the tool descriptions, so it stays out
/// of the request prefix. 40,000 raises the default.
pub const BASH_OUTPUT_MAX_CHARS: u64 = 40_000;
/// The session variables that carry the shell-call cap. Measured in M1.5:
/// a shell call that reaches the cap is moved to the background, not killed (it keeps
/// running, up to the runtime's 10-minute background limit or the end of the session),
/// and both values appear in the Bash tool's description, which is why the cap is a
/// `prefix_hash` input.
pub const SHELL_CAP_VARS: [&str; 2] = ["BASH_DEFAULT_TIMEOUT_MS", "BASH_MAX_TIMEOUT_MS"];
/// The prompt-cache variable, set to `1` for the 5-minute lifetime.
pub const CACHE_VAR: &str = "FORCE_PROMPT_CACHING_5M";
/// The variable that turns the user's auto-memory off, set to `1` (D9). Without it the first
/// message holds the memory index of the main checkout's project, whatever
/// `--setting-sources` and `omitClaudeMd` say.
pub const NO_MEMORY_VAR: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";
/// The runtime's auto-compaction window variable; it overrides any settings file. Set to
/// [`COMPACT_WINDOW_DEFAULT`] unless the environment file names it, so a lower window in
/// the user's own settings does not reach a session.
pub const COMPACT_WINDOW_VAR: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
/// The auto-compaction window of a session, in tokens, when the environment file sets none.
pub const COMPACT_WINDOW_DEFAULT: &str = "400000";
/// The runtime's MCP timeout variables. The driver sets none: the per-call timeout is the
/// `timeout` key of `mcp.json`.
pub const MCP_TIMEOUT_VARS: [&str; 2] = ["MCP_TIMEOUT", "MCP_TOOL_TIMEOUT"];

/// The variables that give Claude Code a login (names found in the program text of CLI
/// 2.1.358). From the environment file they reach Claude Code sessions only (D98); other
/// modules ask [`RuntimeId::login_vars`] or [`crate::runtime::login_owner`].
/// `ANTHROPIC_CUSTOM_HEADERS` can carry an authorisation header. Not here: paths and
/// addresses (`CLAUDE_CONFIG_DIR`, `ANTHROPIC_BASE_URL`), the cloud providers' own logins
/// (`AWS_*`, Google), and further token names that a program hosting Claude Code sets for it
/// (for example `CLAUDE_CODE_HOST_CREDS_FILE`, `CLAUDE_TRUSTED_DEVICE_TOKEN`).
pub const LOGIN_VARS: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
];

/// Whether an environment-file variable is the driver's own and so never reaches a
/// session from the file: the shell-cap, cache and auto-memory variables, the MCP
/// timeout variables and any `LANEFACTORY_*` name.
pub fn driver_owned(name: &str) -> bool {
    SHELL_CAP_VARS.contains(&name) || [CACHE_VAR, NO_MEMORY_VAR].contains(&name) || MCP_TIMEOUT_VARS.contains(&name) || name.starts_with("LANEFACTORY_")
}

/// File names of the launch files in the step folder.
pub const AGENTS_FILE: &str = "agents.json";
pub const SETTINGS_FILE: &str = "settings.json";
pub const MCP_FILE: &str = "mcp.json";
/// The git configuration that applies inside the target repository only ([`git_repo_conf`]).
pub const GIT_REPO_FILE: &str = "git-repo.conf";
/// The git configuration that applies everywhere in the session ([`git_all_conf`]).
pub const GIT_ALL_FILE: &str = "git-all.conf";

/// Every built-in tool a definition may expose; a session's are [`SessionInput::tools`].
pub const BUILTIN_TOOLS: &[&str] = &["Bash", "Read", "Write", "Edit", "Glob", "Grep"];

/// Mode `auto`'s allow list: every built-in tool and the step's MCP
/// server, whatever the session's own tools are. Anything unlisted is refused under `dontAsk`.
pub fn auto_allow() -> Vec<String> {
    BUILTIN_TOOLS.iter().map(|t| t.to_string()).chain([format!("mcp__{MCP_SERVER}")]).collect()
}

/// Mode `auto`'s deny list: the measured rules (contract section 7). The push rule
/// covers a push typed as a command and nothing that only holds the word; git itself refuses
/// the pushes it misses ([`git_config`], D87). A guard against honest mistakes, not a security
/// boundary.
pub const AUTO_DENY: &[&str] = &[
    "Read(**/.secrets/**)",
    "Edit(**/.secrets/**)",
    "Read(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Read(~/.config/gh/**)",
    "Read(~/.claude/.credentials.json)",
    "Bash(sudo:*)",
    "Bash(rm -rf /:*)",
    "Bash(rm -rf ~:*)",
    "Bash(git push*)",
];

/// Single-quotes `s` for `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn pretty(v: &Value) -> Vec<u8> {
    let mut b = serde_json::to_vec_pretty(v).expect("JSON values serialise");
    b.push(b'\n');
    b
}

pub fn agents_path(input: &SessionInput) -> PathBuf {
    input.step_dir.join(AGENTS_FILE)
}

pub fn settings_path(input: &SessionInput) -> PathBuf {
    input.step_dir.join(SETTINGS_FILE)
}

pub fn mcp_path(input: &SessionInput) -> PathBuf {
    input.step_dir.join(MCP_FILE)
}

/// The hook's command line. `LANEFACTORY_HOME` is set on the command itself so the
/// session's own environment (which the model's Bash sees) stays the manifest's.
pub fn hook_command(input: &SessionInput) -> String {
    format!("LANEFACTORY_HOME={} {} hook-result", sh_quote(&input.state_root.to_string_lossy()), sh_quote(&input.tool_exe.to_string_lossy()))
}

/// `agents.json`: one definition with an explicit `tools` list (the session's and the two MCP tools), `omitClaudeMd` and the
/// `PostToolUse` hook on the result tool.
pub fn agents_json(input: &SessionInput) -> Value {
    let tools: Vec<String> = input.tools.iter().map(|t| t.to_string()).chain([TOOL_BRIEF.to_string(), TOOL_RESULT.to_string()]).collect();
    json!({
        AGENT_NAME: {
            "description": AGENT_DESCRIPTION,
            "prompt": input.definition,
            "tools": tools,
            "omitClaudeMd": true,
            "hooks": {
                "PostToolUse": [{
                    "matcher": TOOL_RESULT,
                    "hooks": [{"type": "command", "command": hook_command(input), "timeout": HOOK_TIMEOUT_S}]
                }]
            }
        }
    })
}

/// `settings.json`: no attribution, the shell output cap, mode `auto`'s allow and deny
/// lists.
pub fn settings_json() -> Value {
    json!({
        "attribution": {"commit": "", "pr": ""},
        "bashOutputMaxChars": BASH_OUTPUT_MAX_CHARS,
        "permissions": {"allow": auto_allow(), "deny": AUTO_DENY}
    })
}

/// `mcp.json`: the `lane` server with the step's variables, which reach the server but
/// not the model.
pub fn mcp_json(input: &SessionInput) -> Value {
    let mut config = json!({
        "mcpServers": {
            MCP_SERVER: {
                "type": "stdio",
                "command": input.tool_exe.to_string_lossy(),
                "args": ["mcp-server"],
                "env": {
                    "LANEFACTORY_HOME": input.state_root.to_string_lossy(),
                    "LANEFACTORY_BUILD": input.build_id,
                    "LANEFACTORY_STEP": input.step_name(),
                    "LANEFACTORY_TOKEN": input.token,
                },
                "timeout": MCP_TIMEOUT_MS
            }
        }
    });
    if let Some(r) = &input.reviewer {
        config["mcpServers"][MCP_SERVER]["env"][REVIEWER_VAR] = r.as_str().into();
    }
    config
}

/// The transports refused inside the target repository. Each is named beside the general key,
/// which a user's own `protocol.<name>.allow` would beat.
const GIT_TRANSPORTS: [&str; 6] = ["file", "ssh", "https", "http", "git", "ext"];
/// The scheme pushes are sent to outside the target repository; no transport has this name.
const PUSH_REFUSED: &str = "lanefactory-push-refused://";
/// The address starts whose pushes go to [`PUSH_REFUSED`].
const PUSH_PREFIXES: [&str; 5] = ["https://", "http://", "ssh://", "git://", "git@"];

/// `git-repo.conf`: no transport at all, so neither push nor fetch, to any address.
pub fn git_repo_conf() -> String {
    let mut s = String::from("# lanefactory: nothing is pushed or fetched in the target repository of a build.\n");
    s.push_str("[protocol]\n\tallow = never\n");
    for t in GIT_TRANSPORTS {
        s.push_str(&format!("[protocol \"{t}\"]\n\tallow = never\n"));
    }
    s
}

/// `git-all.conf`: pushes to a network address are refused, fetches over https are not; ssh is
/// off, since no address prefix can list the host aliases of a user's ssh configuration.
pub fn git_all_conf() -> String {
    let mut s = String::from("# lanefactory: no push to a network address from a build's session.\n");
    s.push_str(&format!("[url \"{PUSH_REFUSED}\"]\n"));
    for p in PUSH_PREFIXES {
        s.push_str(&format!("\tpushInsteadOf = {p}\n"));
    }
    s.push_str("[protocol \"ssh\"]\n\tallow = never\n");
    s
}

/// The git configuration pairs of a session (D87): the two files above, the first of them for
/// the repository of `git_dirs[0]`. The key with the closing slash matches its worktrees and
/// submodules, the one without the main checkout.
pub fn git_config(input: &SessionInput) -> Vec<(String, OsString)> {
    let mut pairs = vec![("include.path".to_string(), input.step_dir.join(GIT_ALL_FILE).into())];
    if let Some(common) = input.git_dirs.first() {
        let mut pattern = String::new();
        for c in common.to_string_lossy().chars() {
            if matches!(c, '\\' | '*' | '?' | '[' | ']') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        for end in ["", "/"] {
            pairs.push((format!("includeIf.gitdir:{pattern}{end}.path"), input.step_dir.join(GIT_REPO_FILE).into()));
        }
    }
    pairs
}

/// The launch files as (path, bytes).
pub fn files(input: &SessionInput) -> Vec<(PathBuf, Vec<u8>)> {
    vec![
        (agents_path(input), pretty(&agents_json(input))),
        (settings_path(input), pretty(&settings_json())),
        (mcp_path(input), pretty(&mcp_json(input))),
        (input.step_dir.join(GIT_REPO_FILE), git_repo_conf().into_bytes()),
        (input.step_dir.join(GIT_ALL_FILE), git_all_conf().into_bytes()),
    ]
}

/// The argument list after the program: the manifest's flag set with the files above,
/// `--allowedTools` before `--output-format` (variadic, never last), the first message
/// last.
pub fn args(input: &SessionInput) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["-p".into(), "--agents".into(), agents_path(input).into()];
    a.extend(["--agent".into(), AGENT_NAME.into(), "--model".into(), input.model.clone().into()]);
    if let Some(e) = &input.effort {
        a.extend(["--effort".into(), e.into()]);
    }
    a.extend(["--setting-sources".into(), "".into(), "--settings".into(), settings_path(input).into()]);
    a.extend(["--strict-mcp-config".into(), "--mcp-config".into(), mcp_path(input).into()]);
    a.push("--disable-slash-commands".into());
    a.extend(["--permission-mode".into(), "dontAsk".into()]);
    a.extend(["--allowedTools".into(), auto_allow().join(",").into()]);
    a.extend(input.extra_args.iter().map(OsString::from));
    a.extend(["--output-format".into(), "stream-json".into(), "--verbose".into()]);
    a.push(input.first_message.clone().into());
    a
}

/// The session's whole environment (it starts empty): `HOME` and `USER` from the
/// driver, `PATH` from the environment file else the driver, `LANG=C.UTF-8`,
/// `TERM=dumb`, then the environment file's variables except the driver's own
/// ([`driver_owned`]), then `CLAUDE_CODE_AUTO_COMPACT_WINDOW=400000` unless the file set
/// it, then the driver's own, which win: `FORCE_PROMPT_CACHING_5M=1`,
/// `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and, with a shell cap, `BASH_DEFAULT_TIMEOUT_MS` and
/// `BASH_MAX_TIMEOUT_MS`; last the pairs of [`git_config`] as `GIT_CONFIG_COUNT/KEY/VALUE`,
/// numbered after the file's own so that both count and ours win. `get` reads the driver's
/// environment.
pub fn env(input: &SessionInput, get: impl Fn(&str) -> Option<OsString>) -> BTreeMap<String, OsString> {
    let mut env = BTreeMap::new();
    for k in ["HOME", "USER", "PATH"] {
        if let Some(v) = get(k) {
            env.insert(k.to_string(), v);
        }
    }
    env.insert("LANG".into(), "C.UTF-8".into());
    env.insert("TERM".into(), "dumb".into());
    for (k, v) in input.env_extra.iter().filter(|(k, _)| !driver_owned(k)) {
        env.insert(k.clone(), v.into());
    }
    env.entry(COMPACT_WINDOW_VAR.into()).or_insert_with(|| COMPACT_WINDOW_DEFAULT.into());
    env.insert(CACHE_VAR.into(), "1".into());
    env.insert(NO_MEMORY_VAR.into(), "1".into());
    if let Some(ms) = input.shell_cap_ms {
        for k in SHELL_CAP_VARS {
            env.insert(k.into(), ms.to_string().into());
        }
    }
    // A count git could not read would fail every git command; it is replaced.
    let own = input.env_extra.get("GIT_CONFIG_COUNT").and_then(|n| n.trim().parse::<u32>().ok()).map_or(0, |n| n as usize);
    let pairs = git_config(input);
    env.insert("GIT_CONFIG_COUNT".into(), (own + pairs.len()).to_string().into());
    for (i, (key, value)) in pairs.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{}", own + i), key.into());
        env.insert(format!("GIT_CONFIG_VALUE_{}", own + i), value);
    }
    env
}

/// `prefix_hash`: the hex SHA-256 over the length-prefixed parts
/// `lane-prefix-1`, adapter id, model, the `agents.json` and `settings.json` bytes, the
/// MCP server name, the canonical JSON of the tool list, the first message and the
/// shell cap in milliseconds as decimal text (empty when off). Effort, paths, token,
/// build id and environment-file values are not inputs. Computed from the same values
/// that write the files.
pub fn prefix_hash(input: &SessionInput) -> String {
    let agents = pretty(&agents_json(input));
    let settings = pretty(&settings_json());
    let tools = serde_json::to_vec(&crate::mcp::tools_list()).expect("JSON values serialise");
    let cap = input.shell_cap_ms.map(|ms| ms.to_string()).unwrap_or_default();
    crate::sha256::hex_parts(&[
        b"lane-prefix-1",
        RuntimeId::ClaudeCode.as_str().as_bytes(),
        input.model.as_bytes(),
        &agents,
        &settings,
        MCP_SERVER.as_bytes(),
        &tools,
        input.first_message.as_bytes(),
        cap.as_bytes(),
    ])
}

/// The launch of one session: the files, the arguments, the environment and the
/// `prefix_hash` above.
pub fn launch(input: &SessionInput, get: impl Fn(&str) -> Option<OsString>) -> Launch {
    Launch { files: files(input), args: args(input), env: env(input, get), prefix_hash: prefix_hash(input) }
}

/// The session's `stream-json` output in the core's terms; the final output count is the
/// closing `result.usage`'s.
pub fn parse_stream(reader: impl BufRead) -> io::Result<StreamSummary> {
    let s = crate::stream::parse_reader(reader)?;
    Ok(StreamSummary {
        session_id: s.session_id,
        usage: s
            .messages
            .into_iter()
            .map(|m| UsageRecord {
                message_id: m.message_id,
                input: m.tokens.input,
                cache_read: m.tokens.cache_read,
                cache_write: m.tokens.cache_write,
                output: m.tokens.output,
            })
            .collect(),
        output_final: s.result.map(|r| r.totals.output),
        bad_lines: s.bad_lines,
        torn_tail: s.torn_tail,
        usage_limit: s.usage_limit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::FIRST_MESSAGE;
    use crate::work::BlockType;

    fn spec() -> SessionInput {
        SessionInput {
            model: "claude-haiku-5-5".into(),
            effort: Some("low".into()),
            definition: "You are a step agent.".into(),
            tools: BUILTIN_TOOLS.to_vec(),
            tool_exe: "/opt/it's/lanefactory".into(),
            state_root: "/state".into(),
            build_id: "api-x-20261219".into(),
            step_dir: "/state/builds/api-x-20261219/steps/02-implement-a1".into(),
            reviewer: None,
            token: "t0k".into(),
            worktree: "/state/worktrees/api-x-20261219".into(),
            git_dirs: vec![],
            first_message: FIRST_MESSAGE.into(),
            env_extra: BTreeMap::from([("PATH".into(), "/env/bin".into()), ("EXTRA".into(), "1".into())]),
            extra_args: vec![],
            shell_cap_ms: Some(200_000),
            block_type: BlockType::Change,
        }
    }

    #[test]
    fn argument_list_follows_the_manifest() {
        let s = spec();
        let a: Vec<String> = args(&s).iter().map(|x| x.to_string_lossy().into_owned()).collect();
        let d = "/state/builds/api-x-20261219/steps/02-implement-a1";
        let want = [
            "-p",
            "--agents",
            &format!("{d}/agents.json"),
            "--agent",
            "lane-step",
            "--model",
            "claude-haiku-5-5",
            "--effort",
            "low",
            "--setting-sources",
            "",
            "--settings",
            &format!("{d}/settings.json"),
            "--strict-mcp-config",
            "--mcp-config",
            &format!("{d}/mcp.json"),
            "--disable-slash-commands",
            "--permission-mode",
            "dontAsk",
            "--allowedTools",
            "Bash,Read,Write,Edit,Glob,Grep,mcp__lane",
            "--output-format",
            "stream-json",
            "--verbose",
            "Call the brief tool and follow it.",
        ];
        assert_eq!(a, want);
        assert!(!a.iter().any(|x| x == "auto"), "the tool's mode name never reaches the runtime");
        let mut no_effort = s.clone();
        no_effort.effort = None;
        assert!(!args(&no_effort).iter().any(|x| x == "--effort"));
        let mut extra = s.clone();
        extra.extra_args = vec!["--no-session-persistence".into()];
        let a = args(&extra);
        let at = a.iter().position(|x| x == "--no-session-persistence").unwrap();
        assert_eq!(a[at + 1], "--output-format");
    }

    #[test]
    fn environment_starts_empty() {
        let s = spec();
        let driver = |k: &str| match k {
            "HOME" => Some(OsString::from("/h")),
            "USER" => Some("u".into()),
            "PATH" => Some("/driver/bin".into()),
            "CLAUDE_CODE_ENTRYPOINT" | "ANTHROPIC_API_KEY" => Some("x".into()),
            _ => None,
        };
        let env = super::env(&s, driver);
        let keys: Vec<_> = env.keys().map(String::as_str).collect();
        let want = [
            "BASH_DEFAULT_TIMEOUT_MS",
            "BASH_MAX_TIMEOUT_MS",
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "EXTRA",
            "FORCE_PROMPT_CACHING_5M",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "HOME",
            "LANG",
            "PATH",
            "TERM",
            "USER",
        ];
        assert_eq!(keys, want);
        assert_eq!(env["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "400000");
        assert_eq!(env["PATH"], "/env/bin");
        assert_eq!((&env["BASH_DEFAULT_TIMEOUT_MS"], &env["BASH_MAX_TIMEOUT_MS"]), (&"200000".into(), &"200000".into()));
        let mut plain = s.clone();
        plain.env_extra.clear();
        assert_eq!(super::env(&plain, driver)["PATH"], "/driver/bin");
    }

    #[test]
    fn the_drivers_own_variables_win_over_the_environment_file() {
        let mut s = spec();
        for k in [
            "BASH_DEFAULT_TIMEOUT_MS",
            "BASH_MAX_TIMEOUT_MS",
            "FORCE_PROMPT_CACHING_5M",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "MCP_TIMEOUT",
            "MCP_TOOL_TIMEOUT",
            "LANEFACTORY_HOME",
            "LANEFACTORY_TOKEN",
        ] {
            s.env_extra.insert(k.into(), "from-file".into());
        }
        s.env_extra.insert("LANG".into(), "de_DE.UTF-8".into());
        let env = super::env(&s, |_| None);
        assert_eq!(env["BASH_DEFAULT_TIMEOUT_MS"], "200000");
        assert_eq!(env["BASH_MAX_TIMEOUT_MS"], "200000");
        assert_eq!(env["FORCE_PROMPT_CACHING_5M"], "1");
        assert_eq!(env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
        for k in ["MCP_TIMEOUT", "MCP_TOOL_TIMEOUT", "LANEFACTORY_HOME", "LANEFACTORY_TOKEN"] {
            assert!(!env.contains_key(k), "{k}");
        }
        assert_eq!(env["LANG"], "de_DE.UTF-8", "the file may still override the other variables");
        s.env_extra.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), "1000000".into());
        assert_eq!(super::env(&s, |_| None)["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "1000000", "the file's window stays");
        // `wait_window_s = 0`: no cap, also not from the file.
        s.shell_cap_ms = None;
        let env = super::env(&s, |_| None);
        assert!(!env.contains_key("BASH_DEFAULT_TIMEOUT_MS") && !env.contains_key("BASH_MAX_TIMEOUT_MS"));
    }

    #[test]
    fn a_session_gets_the_login_of_the_environment_file_only() {
        let mut s = spec();
        let driver = |k: &str| Some(OsString::from(format!("driver-{k}")));
        assert!(LOGIN_VARS.iter().all(|k| !super::env(&s, driver).contains_key(*k)));
        for k in LOGIN_VARS {
            s.env_extra.insert(k.to_string(), format!("file-{k}"));
        }
        let env = super::env(&s, driver);
        for k in LOGIN_VARS {
            assert_eq!(env[*k], *format!("file-{k}"));
        }
    }

    #[test]
    fn git_configuration_pairs_follow_the_environment_files_own() {
        let mut s = spec();
        s.git_dirs = vec![r"/r[1]*\?/.git".into(), "/unused".into()];
        let d = "/state/builds/api-x-20261219/steps/02-implement-a1";
        let ours = [
            ("include.path".to_string(), format!("{d}/git-all.conf")),
            (r"includeIf.gitdir:/r\[1\]\*\\\?/.git.path".to_string(), format!("{d}/git-repo.conf")),
            (r"includeIf.gitdir:/r\[1\]\*\\\?/.git/.path".to_string(), format!("{d}/git-repo.conf")),
        ];
        // The file's count, and the number of our first pair; one git could not read is dropped.
        for (count, first) in [(None, 0), (Some("2"), 2), (Some(""), 0), (Some("x"), 0), (Some("-1"), 0)] {
            s.env_extra.retain(|k, _| !k.starts_with("GIT_CONFIG"));
            if let Some(n) = count {
                s.env_extra.insert("GIT_CONFIG_COUNT".into(), n.into());
                s.env_extra.insert("GIT_CONFIG_KEY_0".into(), "user.name".into());
            }
            let env = super::env(&s, |_| None);
            assert_eq!(env["GIT_CONFIG_COUNT"], *(first + 3).to_string(), "{count:?}");
            for (i, (k, v)) in ours.iter().enumerate() {
                assert_eq!(env[&format!("GIT_CONFIG_KEY_{}", first + i)], **k);
                assert_eq!(env[&format!("GIT_CONFIG_VALUE_{}", first + i)], **v);
            }
            assert!(first == 0 || env["GIT_CONFIG_KEY_0"] == "user.name");
        }
    }

    #[test]
    fn prefix_hash_inputs() {
        let s = spec();
        let h = prefix_hash(&s);
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        // Not inputs: effort, step folder, token, build id, worktree, environment file,
        // block type.
        let mut same = s.clone();
        same.effort = Some("max".into());
        same.step_dir = "/state/builds/other-20270101/steps/05-implement-a3".into();
        same.token = "other".into();
        same.build_id = "other-20270101".into();
        same.worktree = "/state/worktrees/other-20270101".into();
        same.env_extra.clear();
        same.block_type = BlockType::Review;
        assert_eq!(prefix_hash(&same), h);
        // Inputs: model, definition body, first message, shell cap (on, off, value).
        let changes: [fn(&mut SessionInput); 5] = [
            |s| s.model = "opus".into(),
            |s| s.definition.push('x'),
            |s| s.first_message.push('x'),
            |s| s.shell_cap_ms = None,
            |s| s.shell_cap_ms = Some(30_000),
        ];
        for change in changes {
            let mut d = s.clone();
            change(&mut d);
            assert_ne!(prefix_hash(&d), h);
        }
    }

    /// Fewer tools change the definition and so the hash, and neither the arguments nor the settings.
    #[test]
    fn a_session_with_fewer_tools() {
        let all = spec();
        let mut few = all.clone();
        few.tools = vec!["Bash", "Read", "Glob", "Grep"];
        assert_eq!(agents_json(&few)["lane-step"]["tools"], json!(["Bash", "Read", "Glob", "Grep", "mcp__lane__brief", "mcp__lane__result"]));
        assert_ne!(prefix_hash(&few), prefix_hash(&all));
        assert_eq!(args(&few), args(&all));
        let settings = |s: &SessionInput| files(s).into_iter().find(|(p, _)| *p == settings_path(s)).unwrap().1;
        assert_eq!(settings(&few), settings(&all));
    }

    #[test]
    fn launch_files() {
        let s = spec();
        let settings = settings_json();
        assert_eq!(settings["attribution"], json!({"commit": "", "pr": ""}));
        assert_eq!(settings["bashOutputMaxChars"], 40000);
        assert_eq!(settings["permissions"]["allow"], json!(["Bash", "Read", "Write", "Edit", "Glob", "Grep", "mcp__lane"]));
        assert_eq!(settings["permissions"]["deny"].as_array().unwrap().len(), 10);
        let push: Vec<_> = AUTO_DENY.iter().filter(|r| r.contains("push")).collect();
        assert_eq!(push, [&"Bash(git push*)"], "text that only holds the word is not refused");
        let agents = agents_json(&s);
        let def = &agents["lane-step"];
        assert_eq!(def["omitClaudeMd"], json!(true));
        assert_eq!(def["tools"], json!(["Bash", "Read", "Write", "Edit", "Glob", "Grep", "mcp__lane__brief", "mcp__lane__result"]));
        let hook = &def["hooks"]["PostToolUse"][0];
        assert_eq!(hook["matcher"], "mcp__lane__result");
        assert_eq!(hook["hooks"][0]["command"], r"LANEFACTORY_HOME='/state' '/opt/it'\''s/lanefactory' hook-result");
        assert_eq!(hook["hooks"][0]["timeout"], 5);
        let mcp = &mcp_json(&s)["mcpServers"]["lane"];
        assert_eq!(mcp["args"], json!(["mcp-server"]));
        assert_eq!(mcp["timeout"], 60000);
        assert_eq!(mcp["env"]["LANEFACTORY_STEP"], "02-implement-a1");
        assert_eq!(mcp["env"]["LANEFACTORY_TOKEN"], "t0k");
        // Every tool of the definition is covered by the allow list.
        let allow = auto_allow();
        for t in def["tools"].as_array().unwrap() {
            let t = t.as_str().unwrap();
            assert!(allow.iter().any(|a| a == t || t.starts_with(&format!("{a}__"))), "{t}");
        }
    }
}
