//! The Codex CLI runtime behind [`crate::runtime`] (`codex exec`, measured on codex-cli
//! 0.175.0): the adapter data, the instructions file, the argument list with the MCP result
//! port and the sandbox per block type, the environment, and the `--json` stream parse.
//!
//! Codex has no tool allow-list and no in-process stop: the sandbox is the only fence, and
//! the core stops a session that outlives its accepted result ([`crate::session`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::claude::MCP_SERVER;
use crate::mcp::{INSTRUCTIONS_VAR, REVIEWER_VAR};
use crate::runtime::{Launch, RuntimeId, SessionInput, StreamSummary, UsageLimit, UsageRecord, login_owner};
use crate::work::BlockType;

/// The embedded adapter data ([`RuntimeId::data`]).
pub const ADAPTER_TOML: &str = include_str!("adapters/codex.toml");
/// The launch file in the step folder that replaces Codex's base instructions.
pub const INSTRUCTIONS_FILE: &str = "instructions.md";
/// The per-call limit of the step's MCP server in seconds (Codex's default is 60; the
/// result tool runs Git checks).
pub const TOOL_TIMEOUT_S: u64 = 600;

/// Whether an environment-file variable is the driver's own and so never reaches a
/// session from the file.
pub fn driver_owned(name: &str) -> bool {
    name.starts_with("LANEFACTORY_")
}

/// `s` as a TOML basic string: Codex parses the value after `-c key=` as TOML.
fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn instructions_path(input: &SessionInput) -> PathBuf {
    input.step_dir.join(INSTRUCTIONS_FILE)
}

/// The argument list after the program. The paths are UTF-8 ([`SessionInput::validate`]).
pub fn args(input: &SessionInput) -> Vec<OsString> {
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut a: Vec<String> = ["exec", "--ignore-user-config", "--ignore-rules", "--skip-git-repo-check", "-C"].map(String::from).into();
    a.extend([text(&input.worktree), "-m".into(), input.model.clone()]);
    let mut set = |key: &str, value: &str| a.extend(["-c".to_string(), format!("{key}={value}")]);
    if let Some(e) = &input.effort {
        set("model_reasoning_effort", e);
    }
    set("approval_policy", "never");
    set("model_instructions_file", &text(&instructions_path(input)));
    set("include_apps_instructions", "false");
    set("skills.include_instructions", "false");
    set("project_doc_max_bytes", "0");
    let server = format!("mcp_servers.{MCP_SERVER}");
    set(&format!("{server}.command"), &text(&input.tool_exe));
    set(&format!("{server}.args"), r#"["mcp-server"]"#);
    for (k, v) in [
        ("LANEFACTORY_HOME", text(&input.state_root).as_str()),
        ("LANEFACTORY_BUILD", &input.build_id),
        ("LANEFACTORY_STEP", &input.step_name()),
        ("LANEFACTORY_TOKEN", &input.token),
        (INSTRUCTIONS_VAR, "1"),
    ] {
        set(&format!("{server}.env.{k}"), &toml_string(v));
    }
    if let Some(r) = &input.reviewer {
        set(&format!("{server}.env.{REVIEWER_VAR}"), &toml_string(r));
    }
    set(&format!("{server}.default_tools_approval_mode"), "approve");
    set(&format!("{server}.tool_timeout_sec"), &TOOL_TIMEOUT_S.to_string());
    if input.block_type == BlockType::Review {
        a.extend(["-s".into(), "read-only".into()]);
    } else {
        a.extend(["-s".into(), "workspace-write".into()]);
        for dir in &input.git_dirs {
            a.extend(["--add-dir".into(), text(dir)]);
        }
    }
    a.extend(input.extra_args.iter().cloned());
    a.extend(["--json".into(), input.first_message.clone()]);
    a.into_iter().map(OsString::from).collect()
}

/// The session's whole environment (it starts empty): `HOME`, `USER`, `PATH` and
/// `CODEX_HOME` (the login) from the driver, `LANG=C.UTF-8`, `TERM=dumb`, then the
/// environment file's variables `extra` except the driver's own ([`driver_owned`]) and the
/// login of another runtime ([`login_owner`]). `get` reads the driver's environment.
pub fn env(extra: &BTreeMap<String, String>, get: impl Fn(&str) -> Option<OsString>) -> BTreeMap<String, OsString> {
    let mut env = BTreeMap::new();
    for k in ["HOME", "USER", "PATH", "CODEX_HOME"] {
        if let Some(v) = get(k) {
            env.insert(k.to_string(), v);
        }
    }
    env.insert("LANG".into(), "C.UTF-8".into());
    env.insert("TERM".into(), "dumb".into());
    let foreign = |k: &str| login_owner(k).is_some_and(|r| r != RuntimeId::Codex);
    for (k, v) in extra.iter().filter(|(k, _)| !driver_owned(k) && !foreign(k)) {
        env.insert(k.clone(), v.into());
    }
    env
}

/// `prefix_hash`: the hex SHA-256 over the length-prefixed parts `lane-prefix-1`, adapter
/// id, model, the instructions, the MCP server name, the tool list and the first message.
fn prefix_hash(input: &SessionInput) -> String {
    let tools = serde_json::to_vec(&crate::mcp::tools_list()).expect("JSON values serialise");
    crate::sha256::hex_parts(&[
        b"lane-prefix-1",
        RuntimeId::Codex.as_str().as_bytes(),
        input.model.as_bytes(),
        input.definition.as_bytes(),
        MCP_SERVER.as_bytes(),
        &tools,
        input.first_message.as_bytes(),
    ])
}

/// The launch of one session. The shell-call cap has no Codex counterpart and is ignored.
pub fn launch(input: &SessionInput, get: impl Fn(&str) -> Option<OsString>) -> Launch {
    Launch {
        files: vec![(instructions_path(input), input.definition.clone().into_bytes())],
        args: args(input),
        env: env(&input.env_extra, get),
        prefix_hash: prefix_hash(input),
    }
}

/// `codex login status` in the session environment: exit 0 when logged in.
pub fn login_check(exe: &Path, extra: &BTreeMap<String, String>, get: impl Fn(&str) -> Option<OsString>) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(["login", "status"]).env_clear().envs(env(extra, get));
    cmd
}

/// Whether the `turn.failed` event `v` says that the account's usage limit is reached.
/// Inferred: no real stream that ended at a limit was available, so the rule is narrow and
/// anything else is not a limit: `error.message` contains "hit your usage limit" (the word
/// before it is written with U+2019). What follows "try again at" is the reset time as the
/// CLI wrote it, without the closing full stop.
fn usage_limit(v: &Value) -> Option<UsageLimit> {
    let message = v.get("error")?.get("message")?.as_str()?;
    if !message.contains("hit your usage limit") {
        return None;
    }
    let resets = message.split_once("try again at").map(|(_, at)| at.trim());
    Some(UsageLimit::new(Some(message), resets.map(|at| at.strip_suffix('.').unwrap_or(at))))
}

/// Parses `codex exec --json` output, holding at most one line in memory. Usage is per
/// turn: one record per `turn.completed`. `input_tokens` includes the cached tokens, and
/// `output_tokens` the reasoning tokens.
pub fn parse_stream(mut reader: impl BufRead) -> io::Result<StreamSummary> {
    let mut s = StreamSummary::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(s);
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        // A last event written whole but without its newline still counts.
        let complete = line.last() == Some(&b'\n');
        let event = serde_json::from_slice::<Value>(&line).ok();
        let Some((event, kind)) = event.as_ref().and_then(|v| Some((v, v.get("type")?.as_str()?))) else {
            if complete {
                s.bad_lines += 1;
            } else {
                s.torn_tail = true;
            }
            continue;
        };
        match kind {
            "thread.started" if s.session_id.is_none() => {
                s.session_id = event.get("thread_id").and_then(Value::as_str).map(str::to_string);
            }
            "turn.completed" => {
                let Some(usage) = event.get("usage").filter(|u| u.is_object()) else { continue };
                let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
                let cached = n("cached_input_tokens");
                let output = n("output_tokens");
                s.usage.push(UsageRecord {
                    message_id: format!("{}:turn-{}", s.session_id.as_deref().unwrap_or_default(), s.usage.len() + 1),
                    input: n("input_tokens").saturating_sub(cached),
                    cache_read: cached,
                    cache_write: n("cache_write_input_tokens"),
                    output,
                });
                s.output_final = Some(output);
            }
            "turn.failed" => {
                if let Some(limit) = usage_limit(event) {
                    s.usage_limit = Some(limit.or(s.usage_limit.take()));
                }
            }
            // `error` carries a message, which stays in `stream.jsonl`, as does that of any
            // other `turn.failed`.
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::FIRST_MESSAGE;

    fn input(block_type: BlockType) -> SessionInput {
        SessionInput {
            model: "gpt-6.3-astra".into(),
            effort: Some("medium".into()),
            definition: "You are a step agent.\n".into(),
            tools: crate::claude::BUILTIN_TOOLS.to_vec(),
            tool_exe: "/opt/lanefactory".into(),
            state_root: "/state".into(),
            build_id: "api-x-20261219".into(),
            step_dir: "/state/builds/api-x-20261219/steps/02-implement-a1".into(),
            reviewer: None,
            token: "t0k".into(),
            worktree: "/state/worktrees/api-x-20261219".into(),
            git_dirs: vec!["/repo/.git".into(), "/repo/.git/worktrees/api-x-20261219".into()],
            first_message: FIRST_MESSAGE.into(),
            env_extra: BTreeMap::new(),
            shell_cap_ms: Some(200_000),
            block_type,
            extra_args: vec![],
        }
    }

    fn strings(input: &SessionInput) -> Vec<String> {
        args(input).into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    /// The whole argument list with `sandbox` in its place.
    fn want(sandbox: &[&str]) -> Vec<String> {
        let head = [
            "exec",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "-C",
            "/state/worktrees/api-x-20261219",
            "-m",
            "gpt-6.3-astra",
            "-c",
            "model_reasoning_effort=medium",
            "-c",
            "approval_policy=never",
            "-c",
            "model_instructions_file=/state/builds/api-x-20261219/steps/02-implement-a1/instructions.md",
            "-c",
            "include_apps_instructions=false",
            "-c",
            "skills.include_instructions=false",
            "-c",
            "project_doc_max_bytes=0",
            "-c",
            "mcp_servers.lane.command=/opt/lanefactory",
            "-c",
            r#"mcp_servers.lane.args=["mcp-server"]"#,
            "-c",
            r#"mcp_servers.lane.env.LANEFACTORY_HOME="/state""#,
            "-c",
            r#"mcp_servers.lane.env.LANEFACTORY_BUILD="api-x-20261219""#,
            "-c",
            r#"mcp_servers.lane.env.LANEFACTORY_STEP="02-implement-a1""#,
            "-c",
            r#"mcp_servers.lane.env.LANEFACTORY_TOKEN="t0k""#,
            "-c",
            r#"mcp_servers.lane.env.LANEFACTORY_INSTRUCTIONS="1""#,
            "-c",
            "mcp_servers.lane.default_tools_approval_mode=approve",
            "-c",
            "mcp_servers.lane.tool_timeout_sec=600",
        ];
        head.iter().chain(sandbox).chain(&["--json", "Call the brief tool and follow it."]).map(|s| s.to_string()).collect()
    }

    #[test]
    fn argument_list_per_sandbox() {
        assert_eq!(strings(&input(BlockType::Review)), want(&["-s", "read-only"]));
        let write = ["-s", "workspace-write", "--add-dir", "/repo/.git", "--add-dir", "/repo/.git/worktrees/api-x-20261219"];
        for kind in [BlockType::Change, BlockType::Author] {
            assert_eq!(strings(&input(kind)), want(&write));
        }
        let mut plain = input(BlockType::Change);
        plain.effort = None;
        plain.extra_args = vec!["--extra".into()];
        let a = strings(&plain);
        assert!(!a.iter().any(|x| x.contains("model_reasoning_effort")));
        assert_eq!(a[a.len() - 3..], ["--extra", "--json", FIRST_MESSAGE]);
    }

    #[test]
    fn environment_values_are_toml_strings() {
        for s in ["1", "", "a b", r#"q"b\s"#, "line\nbreak\t\u{7f}", "é/ü"] {
            let quoted = toml_string(s);
            let v: toml::Table = toml::from_str(&format!("v = {quoted}")).unwrap_or_else(|e| panic!("{quoted}: {e}"));
            assert_eq!(v["v"].as_str(), Some(s));
            assert!(!quoted.contains('\n'));
        }
        assert_eq!(toml_string("1"), r#""1""#);
    }

    #[test]
    fn the_definition_is_the_instructions_file() {
        let i = input(BlockType::Change);
        let l = launch(&i, |_| None);
        assert_eq!(l.files, [(i.step_dir.join("instructions.md"), b"You are a step agent.\n".to_vec())]);
        // Per-step values are no `prefix_hash` inputs; the model and the definition are.
        let mut same = input(BlockType::Review);
        same.token = "other".into();
        same.effort = None;
        assert_eq!(launch(&same, |_| None).prefix_hash, l.prefix_hash);
        for change in [(|i| i.model.push('x')) as fn(&mut SessionInput), |i| i.definition.push('x'), |i| i.first_message.push('x')] {
            let mut other = i.clone();
            change(&mut other);
            assert_ne!(launch(&other, |_| None).prefix_hash, l.prefix_hash);
        }
    }

    #[test]
    fn environment_starts_empty_and_carries_the_login_folder() {
        let driver = |k: &str| match k {
            "HOME" | "USER" | "PATH" | "CODEX_HOME" | "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" => Some(OsString::from(format!("driver-{k}"))),
            _ => None,
        };
        let extra = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let got = env(&extra(&[("PATH", "/env/bin"), ("EXTRA", "1"), ("LANEFACTORY_TOKEN", "x")]), driver);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["CODEX_HOME", "EXTRA", "HOME", "LANG", "PATH", "TERM", "USER"]);
        assert_eq!((&got["PATH"], &got["CODEX_HOME"]), (&"/env/bin".into(), &"driver-CODEX_HOME".into()));
        assert_eq!((&got["LANG"], &got["TERM"]), (&"C.UTF-8".into(), &"dumb".into()));
        assert_eq!(env(&extra(&[("CODEX_HOME", "/file")]), driver)["CODEX_HOME"], "/file");
        assert!(!env(&BTreeMap::new(), |_| None).contains_key("CODEX_HOME"));
    }

    #[test]
    fn no_login_of_claude_code_reaches_a_session_or_the_login_check() {
        let logins = RuntimeId::ClaudeCode.login_vars();
        let mut extra: BTreeMap<String, String> = logins.iter().map(|k| (k.to_string(), "x".to_string())).collect();
        extra.insert("EXTRA".into(), "1".into());
        let got = env(&extra, |_| None);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["EXTRA", "LANG", "TERM"]);
        let check = login_check(Path::new("/x"), &extra, |_| None);
        let names: Vec<_> = check.get_envs().map(|(k, _)| k.to_str().unwrap()).collect();
        assert_eq!(names, ["EXTRA", "LANG", "TERM"]);
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream").join(name)).unwrap()
    }

    const THREAD: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";

    #[test]
    fn one_usage_record_per_turn() {
        let s = parse_stream(fixture("codex-turns.jsonl").as_slice()).unwrap();
        assert_eq!(s.session_id.as_deref(), Some(THREAD));
        let record =
            |n: u32, input, cache_read, cache_write, output| UsageRecord { message_id: format!("{THREAD}:turn-{n}"), input, cache_read, cache_write, output };
        // 24763 - 24448 and 30100 - 24704; the reasoning tokens (64, 10) are not added.
        assert_eq!(s.usage, [record(1, 315, 24448, 0, 122), record(2, 5396, 24704, 512, 45)]);
        assert_eq!((s.output_final, s.bad_lines, s.torn_tail), (Some(45), 0, false));
    }

    #[test]
    fn the_usage_limit_and_what_is_not_one() {
        let of = |kind: &str, message: &str| {
            let v = serde_json::json!({"type": kind, "message": message, "error": {"message": message}});
            parse_stream(format!("{v}\n").as_bytes()).unwrap().usage_limit
        };
        let text = "You\u{2019}ve hit your usage limit. Upgrade to Pro or try again at Dec 28th, 2026 9:15 PM.";
        let l = of("turn.failed", text).unwrap();
        assert_eq!((l.message.as_deref(), l.resets.as_deref()), (Some(text), Some("Dec 28th, 2026 9:15 PM")));
        let l = of("turn.failed", "You\u{2019}ve hit your usage limit.").unwrap();
        assert_eq!((l.message.as_deref(), l.resets), (Some("You\u{2019}ve hit your usage limit."), None));
        assert_eq!(of("turn.failed", "exceeded retry limit, last status: 429 Too Many Requests; try again at 9:15 PM."), None);
        assert_eq!(of("error", text), None);
        assert_eq!(parse_stream(fixture("codex-failed.jsonl").as_slice()).unwrap().usage_limit, None);
    }

    /// `error` and `turn.failed` are ordinary lines; a line without a type is a bad one.
    #[test]
    fn a_failed_turn_a_bad_line_and_a_torn_tail() {
        let s = parse_stream(fixture("codex-failed.jsonl").as_slice()).unwrap();
        assert_eq!(s.session_id.as_deref(), Some(THREAD));
        assert_eq!((s.usage.len(), s.output_final, s.bad_lines, s.torn_tail), (0, None, 0, false));
        let mut bytes = fixture("codex-turns.jsonl");
        bytes.extend_from_slice(b"not json\n{\"no\":\"type\"}\n[1]\n{\"type\":\"turn.comp");
        let s = parse_stream(bytes.as_slice()).unwrap();
        assert_eq!((s.usage.len(), s.output_final, s.bad_lines, s.torn_tail), (2, Some(45), 3, true));
    }
}
