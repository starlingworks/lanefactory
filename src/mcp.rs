//! `lanefactory mcp-server` (contract section 7): the step port, a stdio JSON-RPC server
//! (`initialize`, `tools/list`, `tools/call`; also `ping` and `notifications/cancelled`)
//! with the tools `brief` and `result`, started by the runtime from the step's `mcp.json`
//! (Codex: from its arguments).
//!
//! The step comes from the server's environment (`LANEFACTORY_HOME`, `LANEFACTORY_BUILD`,
//! `LANEFACTORY_STEP`, `LANEFACTORY_TOKEN`, set in the `env` key of the `lane` entry), which
//! never reaches the model. With `LANEFACTORY_INSTRUCTIONS=1`, set for Codex only, the
//! `initialize` reply also names the two tools in `instructions`. `brief` returns the bytes of the step's `brief.md`. `result`
//! validates its arguments against the schema below itself, then accepts inside one append
//! (section 4): the open step, its token, the outcome, the commit checks against the
//! worktree (for a design step: the draft checks, the design lint on a copy of the draft
//! and the move of the note to `design.md`, M2 contract section 5; for a
//! review step: the finding budget and the branch and worktree checks;
//! for a repair after a review: the rebuttal with an unchanged commit; for an author
//! step: the branch and worktree checks of a review), the `schema` of a lane script's call for
//! `data` ([`crate::schema`]), `result.json` and `data.json`, and `step.result` with `by` `mcp`. In a review step with several reviewers
//! `LANEFACTORY_REVIEWER` names the one this server serves: its files are in that reviewer's
//! folder and its result is appended as `review.recorded`, which leaves the step open. Every
//! refused call is added to the session's `refused.jsonl`. Calls run on their own threads; a
//! cancelled call is not answered and a cancelled `result` that has not yet been accepted is not accepted.
//!
//! The tool names, descriptions and schemas are byte-stable constants: they are part of
//! every session's request prefix.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::{Map, Value, json};

use crate::chooser::SCRIPT;
use crate::design::{self, BLOCKED_DRAFT, DESIGN_FILE, DRAFT_PATH, LINT_COPY, NOTE_MAX_BYTES};
use crate::event::{
    Artifact, AuthorDetail, ChangeDetail, DesignDetail, EventData, Finding, ResultBy, ResultDetail, ResultFile, ReviewDetail, ReviewRecorded, Severity,
    Snapshot, StepResult, Verdict,
};
use crate::fold::{Fold, OpenStep};
use crate::layout::{BRIEF, BuildPaths, CALL, DATA, Layout, REFUSED, RESULT, STEPS, rename_synced, write_synced};
use crate::log::{self, AppendError, GuardError, Refusal};
use crate::reducer;
use crate::schema;
use crate::sha256;
use crate::util::{Clock, SystemClock, git_command, rfc3339_ms};
use crate::work::{BlockType, Work};

/// The `brief` tool's name on this server (the runtime calls it `mcp__lane__brief`).
pub const BRIEF_TOOL: &str = "brief";
/// The `result` tool's name on this server (`mcp__lane__result`).
pub const RESULT_TOOL: &str = "result";
pub const BRIEF_DESCRIPTION: &str = "Returns the instructions for this step. Call it first.";
pub const RESULT_DESCRIPTION: &str = "Reports the outcome of this step. Call it once, when the step is done.";
pub const BRIEF_SCHEMA: &str = r#"{"type":"object","properties":{},"additionalProperties":false}"#;
pub const RESULT_SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"required":["status","summary"],"properties":{
  "status":{"type":"string","enum":["ok","fail","blocked"]},
  "summary":{"type":"string","maxLength":2000},
  "commit":{"type":"string","pattern":"^[0-9a-f]{40,64}$"},
  "question":{"type":"string","minLength":1,"maxLength":2000},
  "findings":{"type":"array","maxItems":50,"items":{"type":"object","additionalProperties":false,"required":["severity","text"],"properties":{"severity":{"type":"string","enum":["blocking","minor"]},"text":{"type":"string","maxLength":1000},"where":{"type":"string","maxLength":300}}}},
  "data":{"type":"object"}}}"#;

/// The text of an accepted `result`; the hook stops the session on exactly this reply.
pub const ACCEPTED: &str = "accepted";
/// The prefix of every refusal.
pub const REFUSED_PREFIX: &str = "refused: ";

/// The protocol version answered when the client names none; otherwise the client's is
/// echoed (as in the measured runs).
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// The longest request line read, in bytes; a longer one is answered with an error and
/// skipped.
pub const MAX_LINE: usize = 1 << 20;
/// The largest `result` arguments accepted, in bytes of compact JSON (`data` has no cap of
/// its own in the schema).
pub const MAX_ARGUMENTS: usize = 256 * 1024;
/// Arguments larger than this, in bytes, are not copied into `refused.jsonl` (only their
/// size is).
pub const REFUSED_ARGS_CAP: usize = 64 * 1024;

pub const SUMMARY_MAX: usize = 2000;
pub const QUESTION_MAX: usize = 2000;
pub const FINDINGS_MAX: usize = 50;
pub const FINDING_TEXT_MAX: usize = 1000;
pub const FINDING_WHERE_MAX: usize = 300;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// The `tools/list` result: both tools with their constant descriptions and schemas.
pub fn tools_list() -> Value {
    let schema = |s: &str| serde_json::from_str::<Value>(s).expect("embedded schema parses");
    json!({"tools": [
        {"name": BRIEF_TOOL, "description": BRIEF_DESCRIPTION, "inputSchema": schema(BRIEF_SCHEMA)},
        {"name": RESULT_TOOL, "description": RESULT_DESCRIPTION, "inputSchema": schema(RESULT_SCHEMA)},
    ]})
}

/// The variable that adds [`INSTRUCTIONS`] to the `initialize` reply when it is `1`. Set for
/// Codex, which defers MCP tools: without their full names the model guessed a wrong one.
pub const INSTRUCTIONS_VAR: &str = "LANEFACTORY_INSTRUCTIONS";
/// The variable that names the reviewer a server serves; set only in a review step with
/// several.
pub const REVIEWER_VAR: &str = "LANEFACTORY_REVIEWER";
/// The server's `instructions`.
pub const INSTRUCTIONS: &str = "Call the tool mcp__lane__brief first for the instructions of this step, and end the step \
by calling the tool mcp__lane__result once.";

/// The step a server serves, from its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepEnv {
    /// `LANEFACTORY_HOME`: the state root, absolute.
    pub root: PathBuf,
    /// `LANEFACTORY_BUILD`: the build id.
    pub build: String,
    /// `LANEFACTORY_STEP`: the step folder's name.
    pub step: String,
    /// `LANEFACTORY_TOKEN`: the step's token.
    pub token: String,
    /// Whether [`INSTRUCTIONS_VAR`] is `1`.
    pub instructions: bool,
    /// [`REVIEWER_VAR`]: the reviewer served, in a step with several.
    pub reviewer: Option<String>,
}

/// Whether `s` is a step folder name: `<nn>-<block>-a<attempt>`, `nn` at least two digits,
/// the label as [`crate::layout::safe`] gives it.
pub fn valid_step_name(s: &str) -> bool {
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let Some((n, rest)) = s.split_once('-') else { return false };
    let Some((block, attempt)) = rest.rsplit_once("-a") else { return false };
    n.len() >= 2 && digits(n) && digits(attempt) && !block.is_empty() && crate::layout::safe(block) == block
}

impl StepEnv {
    /// Reads and checks the four variables and the optional [`INSTRUCTIONS_VAR`] and
    /// [`REVIEWER_VAR`]; `get` reads one (injected for tests).
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let var = |k: &str| -> Result<String, String> {
            let v = get(k).filter(|v| !v.is_empty()).ok_or_else(|| format!("{k} is not set"))?;
            v.into_string().map_err(|_| format!("{k} is not UTF-8"))
        };
        let root = PathBuf::from(var("LANEFACTORY_HOME")?);
        if !root.is_absolute() {
            return Err(format!("LANEFACTORY_HOME must be an absolute path, not {}", root.display()));
        }
        let build = var("LANEFACTORY_BUILD")?;
        if build.contains('/') || build == "." || build == ".." {
            return Err(format!("LANEFACTORY_BUILD is not a build id: {build}"));
        }
        let step = var("LANEFACTORY_STEP")?;
        if !valid_step_name(&step) {
            return Err(format!("LANEFACTORY_STEP is not a step folder name: {step}"));
        }
        let token = var("LANEFACTORY_TOKEN")?;
        let instructions = get(INSTRUCTIONS_VAR).is_some_and(|v| v == "1");
        let reviewer = match get(REVIEWER_VAR) {
            None => None,
            Some(_) => {
                let r = var(REVIEWER_VAR)?;
                if !crate::profile::valid_reviewer_name(&r) {
                    return Err(format!("{REVIEWER_VAR} is not a reviewer name: {r}"));
                }
                Some(r)
            }
        };
        Ok(Self { root, build, step, token, instructions, reviewer })
    }

    pub fn build_paths(&self) -> BuildPaths {
        Layout::new(&self.root).build(&self.build)
    }

    /// The step folder relative to the build folder, as `step.opened` names it.
    pub fn step_rel(&self) -> String {
        format!("{STEPS}/{}", self.step)
    }

    /// The folder of the served session relative to the build folder: the step folder or the
    /// reviewer's in it.
    pub fn session_rel(&self) -> String {
        match &self.reviewer {
            None => self.step_rel(),
            Some(r) => format!("{}/{r}", self.step_rel()),
        }
    }

    /// The folder of the served session: its brief, `result.json` and `refused.jsonl`.
    pub fn session_dir(&self) -> PathBuf {
        self.build_paths().resolve(&self.session_rel())
    }

    /// The build's worktree (`<root>/worktrees/<id>`, section 2).
    pub fn worktree(&self) -> PathBuf {
        Layout::new(&self.root).worktree(&self.build)
    }
}

/// The `result` status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Fail,
    Blocked,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Fail => "fail",
            Status::Blocked => "blocked",
        }
    }
}

/// `result` arguments that match the schema.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultArgs {
    pub status: Status,
    pub summary: String,
    pub commit: Option<String>,
    pub question: Option<String>,
    pub findings: Option<Value>,
    pub data: Option<Value>,
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// Checks `result` arguments against [`RESULT_SCHEMA`] (and [`MAX_ARGUMENTS`]); the error
/// lists every violation found. Absent arguments are an empty object.
pub fn validate_result(args: Option<&Value>) -> Result<ResultArgs, Vec<String>> {
    let empty = Map::new();
    let obj = match args {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err(vec!["the arguments must be an object".into()]),
    };
    let size = serde_json::to_vec(obj).map(|b| b.len()).unwrap_or(usize::MAX);
    if size > MAX_ARGUMENTS {
        return Err(vec![format!("the arguments are {size} bytes, more than {MAX_ARGUMENTS}")]);
    }
    let mut errs = Vec::new();
    for k in obj.keys() {
        if !["status", "summary", "commit", "question", "findings", "data"].contains(&k.as_str()) {
            errs.push(format!("unknown property `{k}`"));
        }
    }
    let status = match obj.get("status") {
        None => {
            errs.push("missing required property `status`".into());
            None
        }
        Some(Value::String(s)) if s == "ok" => Some(Status::Ok),
        Some(Value::String(s)) if s == "fail" => Some(Status::Fail),
        Some(Value::String(s)) if s == "blocked" => Some(Status::Blocked),
        Some(_) => {
            errs.push("`status` must be one of \"ok\", \"fail\", \"blocked\"".into());
            None
        }
    };
    let summary = match obj.get("summary") {
        None => {
            errs.push("missing required property `summary`".into());
            None
        }
        Some(Value::String(s)) if chars(s) > SUMMARY_MAX => {
            errs.push(format!("`summary` is longer than {SUMMARY_MAX} characters"));
            None
        }
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            errs.push("`summary` must be a string".into());
            None
        }
    };
    let commit = match obj.get("commit") {
        None => None,
        Some(Value::String(s)) if (40..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) => Some(s.clone()),
        Some(_) => {
            errs.push("`commit` must be a full commit hash: 40 to 64 lowercase hex digits".into());
            None
        }
    };
    let question = match obj.get("question") {
        None => None,
        Some(Value::String(s)) if s.is_empty() => {
            errs.push("`question` must not be empty".into());
            None
        }
        Some(Value::String(s)) if chars(s) > QUESTION_MAX => {
            errs.push(format!("`question` is longer than {QUESTION_MAX} characters"));
            None
        }
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            errs.push("`question` must be a string".into());
            None
        }
    };
    let findings = match obj.get("findings") {
        None => None,
        Some(Value::Array(items)) => {
            if items.len() > FINDINGS_MAX {
                errs.push(format!("`findings` has more than {FINDINGS_MAX} items"));
            }
            for (i, item) in items.iter().enumerate() {
                check_finding(i, item, &mut errs);
            }
            Some(Value::Array(items.clone()))
        }
        Some(_) => {
            errs.push("`findings` must be an array".into());
            None
        }
    };
    let data = match obj.get("data") {
        None => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(_) => {
            errs.push("`data` must be an object".into());
            None
        }
    };
    match (status, summary) {
        (Some(status), Some(summary)) if errs.is_empty() => Ok(ResultArgs { status, summary, commit, question, findings, data }),
        _ => Err(errs),
    }
}

fn check_finding(i: usize, item: &Value, errs: &mut Vec<String>) {
    let Value::Object(f) = item else {
        errs.push(format!("`findings[{i}]` must be an object"));
        return;
    };
    for k in f.keys() {
        if !["severity", "text", "where"].contains(&k.as_str()) {
            errs.push(format!("unknown property `findings[{i}].{k}`"));
        }
    }
    match f.get("severity") {
        Some(Value::String(s)) if s == "blocking" || s == "minor" => {}
        None => errs.push(format!("missing required property `findings[{i}].severity`")),
        Some(_) => errs.push(format!("`findings[{i}].severity` must be \"blocking\" or \"minor\"")),
    }
    match f.get("text") {
        Some(Value::String(s)) if chars(s) <= FINDING_TEXT_MAX => {}
        Some(Value::String(_)) => errs.push(format!("`findings[{i}].text` is longer than {FINDING_TEXT_MAX} characters")),
        None => errs.push(format!("missing required property `findings[{i}].text`")),
        Some(_) => errs.push(format!("`findings[{i}].text` must be a string")),
    }
    match f.get("where") {
        None => {}
        Some(Value::String(s)) if chars(s) <= FINDING_WHERE_MAX => {}
        Some(Value::String(_)) => errs.push(format!("`findings[{i}].where` is longer than {FINDING_WHERE_MAX} characters")),
        Some(_) => errs.push(format!("`findings[{i}].where` must be a string")),
    }
}

/// A tool's answer: one text block, an error (`isError`) or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub text: String,
    pub is_error: bool,
}

impl ToolReply {
    fn ok(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: false }
    }

    fn refused(why: &str) -> Self {
        Self { text: format!("{REFUSED_PREFIX}{why}"), is_error: true }
    }

    /// The `tools/call` result object.
    pub fn to_value(&self) -> Value {
        let content = json!([{"type": "text", "text": self.text}]);
        if self.is_error { json!({"content": content, "isError": true}) } else { json!({"content": content}) }
    }
}

/// Runs git in `cwd` (no `GIT_*` from this process, no optional locks); exit code and
/// trimmed stdout.
fn git(cwd: &Path, args: &[&str]) -> io::Result<(Option<i32>, String)> {
    let out = git_command(cwd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    let text = String::from_utf8(out.stdout).map_err(|_| io::Error::other("git output is not UTF-8"))?;
    Ok((out.status.code(), text.trim_end().to_string()))
}

/// The worktree checks shared by every `ok` change result: the worktree is clean and
/// `commit` is the head of `branch`.
fn clean_at_tip(worktree: &Path, branch: &str, commit: &str) -> Result<(), Refusal> {
    let refuse = |m: String| Err(Refusal(m));
    if !worktree.is_dir() {
        return refuse(format!("the worktree {} is missing", worktree.display()));
    }
    let status = match git(worktree, &["status", "--porcelain", "--untracked-files=normal"]) {
        Ok((Some(0), s)) => s,
        Ok(_) => return refuse(format!("git status failed in the worktree {}", worktree.display())),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    };
    if !status.trim().is_empty() {
        let entries: Vec<&str> = status.lines().take(10).map(str::trim).collect();
        let more = if status.lines().count() > 10 { ", …" } else { "" };
        return refuse(format!("the worktree is not clean; commit or remove: {}{more}", entries.join(", ")));
    }
    let tip = match git(worktree, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}^{{commit}}")]) {
        Ok((Some(0), t)) => t,
        Ok(_) => return refuse(format!("branch {branch} does not exist")),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    };
    if tip != commit {
        return refuse(format!("commit {commit} is not the head of branch {branch} (its head is {tip})"));
    }
    Ok(())
}

/// The commit checks of an `ok` result (section 7): the worktree is clean, `commit` is the
/// head of `branch`, descends from the fold's `head` and differs from it.
pub fn commit_checks(worktree: &Path, branch: &str, head: Option<&str>, commit: &str) -> Result<(), Refusal> {
    let refuse = |m: String| Err(Refusal(m));
    clean_at_tip(worktree, branch, commit)?;
    let Some(head) = head else {
        return refuse("the build has no start commit".into());
    };
    if commit == head {
        return refuse(format!("commit {commit} is the start commit of this step; commit your change first"));
    }
    match git(worktree, &["merge-base", "--is-ancestor", head, commit]) {
        Ok((Some(0), _)) => Ok(()),
        Ok((Some(1), _)) => refuse(format!("commit {commit} does not descend from the start commit {head}")),
        Ok(_) => refuse(format!("cannot check that commit {commit} descends from {head}")),
        Err(e) => refuse(format!("cannot run git in the worktree: {e}")),
    }
}

/// Folder names that mark a cache: a path with one of them as a component is a
/// cache file.
pub const CACHE_DIRS: &[&str] = &["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", "node_modules"];
/// File names that are cache files wherever they are (D50).
pub const CACHE_FILE_NAMES: &[&str] = &[".DS_Store"];
/// File name suffixes of cache files (D50).
pub const CACHE_SUFFIXES: &[&str] = &[".pyc", ".pyo"];
/// The most cache paths a refusal names; the rest are counted.
const CACHE_NAMED_MAX: usize = 10;

/// Whether a repository-relative path is a cache file by the fixed list: a
/// component in [`CACHE_DIRS`], a file name in [`CACHE_FILE_NAMES`] or a suffix in
/// [`CACHE_SUFFIXES`]. Only unambiguous names: `target/`, `build/` or `dist/` are left to
/// the reviewer.
pub fn is_cache_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/').any(|c| CACHE_DIRS.contains(&c))
        || CACHE_FILE_NAMES.contains(&name)
        || CACHE_SUFFIXES.iter().any(|s| name.len() > s.len() && name.ends_with(s))
}

/// The refusal of a commit that adds the cache files `paths` (at most
/// [`CACHE_NAMED_MAX`] named, then a count); `None` when there are none.
pub fn cache_refusal(paths: &[String]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let mut named = paths.iter().take(CACHE_NAMED_MAX).cloned().collect::<Vec<_>>().join(", ");
    if paths.len() > CACHE_NAMED_MAX {
        named.push_str(&format!(" and {} more", paths.len() - CACHE_NAMED_MAX));
    }
    Some(format!("the commit adds cache files ({named}); remove them from the commit and, if the tests write them, add an ignore rule"))
}

/// The cache-file check of an `ok` change result: the
/// paths added between the step's start commit `start` and `commit`, compared without
/// rename detection (a file moved into a cache path counts as added), that are cache files
/// and not exempted by the profile's `cache_paths_allowed`.
pub fn cache_checks(worktree: &Path, start: &str, commit: &str, allowed: &[String]) -> Result<(), Refusal> {
    let added = match git_bytes(worktree, &["diff", "--name-only", "--no-renames", "--diff-filter=A", "-z", start, commit, "--"]) {
        Ok((Some(0), out)) => out,
        Ok(_) => return Err(Refusal(format!("cannot list the files commit {commit} adds to {start}"))),
        Err(e) => return Err(Refusal(format!("cannot run git in the worktree: {e}"))),
    };
    let caches: Vec<String> = added
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| is_cache_path(p) && !crate::profile::cache_path_allowed(p, allowed))
        .collect();
    match cache_refusal(&caches) {
        Some(why) => Err(Refusal(why)),
        None => Ok(()),
    }
}

/// The profile's `cache_paths_allowed` of the build: from its frozen `profile.toml` when
/// the copy matches `profile_sha256` and parses, else none (the stricter reading).
fn cache_paths_allowed(paths: &BuildPaths, profile_sha256: &str) -> Vec<String> {
    match fs::read(paths.profile()) {
        Ok(bytes) if sha256::hex(&bytes) == profile_sha256 => crate::profile::Profile::parse(&bytes).map(|p| p.cache_paths_allowed).unwrap_or_default(),
        _ => vec![],
    }
}

/// The most blocking findings one review step may report.
pub const REVIEW_BLOCKING_MAX: usize = 8;

/// The most blocking findings one of `reviewers` reviewers may report: their share of
/// [`REVIEW_BLOCKING_MAX`], so the joined result keeps to it and fits the briefs.
pub fn blocking_max(reviewers: usize) -> usize {
    REVIEW_BLOCKING_MAX / reviewers.max(1)
}

/// The longest `text` of a blocking finding, in characters.
pub const REVIEW_TEXT_MAX: usize = 700;
/// The longest `text` of a blocking finding of one of `reviewers` reviewers: with several,
/// the briefs name the reviewer of each finding, and the text gives way to that line so that
/// a maximal joined review takes no more of a brief than a maximal review of one.
pub fn text_max(reviewers: usize) -> usize {
    if reviewers > 1 { REVIEW_TEXT_MAX - 60 } else { REVIEW_TEXT_MAX }
}

/// The longest `where` of a blocking finding, in characters.
pub const REVIEW_WHERE_MAX: usize = 200;
/// The longest answer to one blocking finding in `data.responses`, in characters.
pub const RESPONSE_MAX: usize = 700;

/// The findings of `result` arguments that passed the schema.
pub fn findings_of(findings: Option<&Value>) -> Vec<Finding> {
    let Some(Value::Array(items)) = findings else { return vec![] };
    items
        .iter()
        .map(|f| Finding {
            severity: if f["severity"] == "blocking" { Severity::Blocking } else { Severity::Minor },
            text: f["text"].as_str().unwrap_or_default().to_string(),
            location: f.get("where").and_then(Value::as_str).map(str::to_string),
            reviewer: None,
        })
        .collect()
}

/// The finding budget of the result of one of `reviewers` reviewers: at most
/// [`blocking_max`] blocking findings, each `text` at most [`text_max`] characters and `where`
/// at most [`REVIEW_WHERE_MAX`]. Minor findings keep the schema's limits; the brief cuts them
/// first.
pub fn review_budget(findings: &[Finding], reviewers: usize) -> Result<(), String> {
    let (max, text) = (blocking_max(reviewers), text_max(reviewers));
    let mut problems = Vec::new();
    let blocking: Vec<(usize, &Finding)> = findings.iter().enumerate().filter(|(_, f)| f.severity == Severity::Blocking).collect();
    if blocking.len() > max {
        problems.push(format!("{} blocking findings, more than {max}; merge related ones or make the lesser ones minor", blocking.len()));
    }
    for (i, f) in blocking {
        if chars(&f.text) > text {
            problems.push(format!("`findings[{i}].text` of a blocking finding is longer than {text} characters"));
        }
        if f.location.as_deref().is_some_and(|w| chars(w) > REVIEW_WHERE_MAX) {
            problems.push(format!("`findings[{i}].where` of a blocking finding is longer than {REVIEW_WHERE_MAX} characters"));
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(format!("the findings exceed the review budget: {}", problems.join("; "))) }
}

/// The answers to a review's blocking findings in `data.responses`, checked:
/// `None` when the result has none; else exactly `blocking` non-empty strings of at most
/// [`RESPONSE_MAX`] characters each, one per blocking finding in order.
pub fn responses_of(data: Option<&Value>, blocking: u32) -> Result<Option<Vec<String>>, String> {
    let Some(v) = data.and_then(|d| d.get("responses")) else { return Ok(None) };
    let shape = format!(
        "`data.responses` must be a list of {blocking} strings, one answer per blocking finding of the review in order, each 1 to {RESPONSE_MAX} characters"
    );
    let Value::Array(items) = v else { return Err(shape) };
    if items.len() != blocking as usize {
        return Err(format!("{shape}; it has {} items", items.len()));
    }
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match item.as_str() {
            Some(t) if !t.trim().is_empty() && chars(t) <= RESPONSE_MAX => out.push(t.to_string()),
            _ => return Err(format!("{shape}; item {i} is not")),
        }
    }
    Ok(Some(out))
}

/// The words the checks for a step that changes nothing have for it.
struct Reader {
    step: &'static str,
    commit: &'static str,
}

const REVIEW: Reader = Reader { step: "a review", commit: "the verified commit" };
const AUTHOR: Reader = Reader { step: "an author step", commit: "the start commit" };

/// The checks of an author step's `ok` result, and the driver's after its session exited: those
/// of [`review_checks`], at the start commit.
pub fn author_checks(wt: &Path, branch: &str, start: &str) -> Result<(), Refusal> {
    head_checks(wt, branch, start, &AUTHOR)?;
    clean_check(wt, &AUTHOR)
}

/// The checks of a review step's `ok` result and the driver's recheck after the review
/// session exited ("no lasting Git-visible changes"): HEAD is on the build's
/// branch, the branch tip is the verified commit and the worktree is clean (untracked files
/// included, ignored ones not).
pub fn review_checks(wt: &Path, branch: &str, verified: &str) -> Result<(), Refusal> {
    head_checks(wt, branch, verified, &REVIEW)?;
    clean_check(wt, &REVIEW)
}

/// What the refusal of a dirty worktree adds in a step with several reviewers.
const SHARED_WORKTREE: &str =
    "; another reviewer works in the same worktree: remove only your own files, and when the others are not yours wait and report again";

/// The checks of [`review_checks`] on HEAD and the branch.
fn head_checks(wt: &Path, branch: &str, verified: &str, reader: &Reader) -> Result<(), Refusal> {
    let Reader { step, commit } = reader;
    let refuse = |m: String| Err(Refusal(m));
    if !wt.is_dir() {
        return refuse(format!("the worktree {} is missing", wt.display()));
    }
    let want = format!("refs/heads/{branch}");
    match git(wt, &["symbolic-ref", "-q", "HEAD"]) {
        Ok((Some(0), r)) if r == want => {}
        Ok((Some(0), r)) => {
            return refuse(format!("HEAD is on {r}, not on branch {branch}; {step} changes nothing: `git checkout {branch}`"));
        }
        Ok(_) => return refuse(format!("HEAD is detached, not on branch {branch}; {step} changes nothing: `git checkout {branch}`")),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    }
    match git(wt, &["rev-parse", "--verify", "--quiet", &format!("{want}^{{commit}}")]) {
        Ok((Some(0), tip)) if tip == verified => {}
        Ok((Some(0), tip)) => {
            return refuse(format!("branch {branch} is at {tip}, not at {commit} {verified}; {step} makes no commits: `git reset --hard {verified}`"));
        }
        Ok(_) => return refuse(format!("branch {branch} does not exist")),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    }
    Ok(())
}

/// The last of [`review_checks`]: a clean worktree.
fn clean_check(wt: &Path, reader: &Reader) -> Result<(), Refusal> {
    let refuse = |m: String| Err(Refusal(m));
    let status = match git(wt, &["status", "--porcelain", "--untracked-files=all"]) {
        Ok((Some(0), s)) => s,
        Ok(_) => return refuse(format!("git status failed in the worktree {}", wt.display())),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    };
    if !status.trim().is_empty() {
        let entries: Vec<&str> = status.lines().take(10).map(str::trim).collect();
        let more = if status.lines().count() > 10 { ", …" } else { "" };
        return refuse(format!("the worktree is not clean; {} changes nothing, restore or remove: {}{more}", reader.step, entries.join(", ")));
    }
    Ok(())
}

/// The most misfits a refusal names.
const MISFITS_MAX: usize = 5;

/// The `data` of an `ok` result as the lane script's call wants it, checked: what is written
/// to [`DATA`], for an author step and for a call with a `schema`. The schema comes from the step's
/// `call.json`, which must be as `step.opened` has it.
fn wanted_data(fold: &Fold, open: &OpenStep, paths: &BuildPaths, data: Option<&Value>) -> Result<Option<Vec<u8>>, Refusal> {
    let bytes = |v: &Value| {
        let mut b = serde_json::to_vec(v).expect("JSON values serialise");
        b.push(b'\n');
        b
    };
    let file = paths.resolve(&open.dir).join(CALL);
    let refuse = |why: &str| Refusal(format!("{} {why}: the build is damaged; end this session without a result", file.display()));
    let call = fs::read(&file).map_err(|_| refuse("cannot be read"))?;
    let recorded = fold.steps.iter().find(|s| s.n == open.n).map(|s| s.args_sha256.as_str());
    if recorded != Some(sha256::hex(&call).as_str()) {
        return Err(refuse("is not as the build recorded it"));
    }
    let call: Value = serde_json::from_slice(&call).map_err(|_| refuse("is not JSON"))?;
    let Some(schema) = call.get(SCRIPT).and_then(|s| s.get("schema")) else {
        return Ok(data.filter(|_| open.op == Work::Author).map(bytes));
    };
    let Some(data) = data else {
        return Err(Refusal("status ok needs `data`: an object that fits the schema in the brief".into()));
    };
    let all = schema::misfits(schema, data, "data", MISFITS_MAX);
    if !all.is_empty() {
        let more = if all.len() > MISFITS_MAX { "; and more" } else { "" };
        let shown = &all[..all.len().min(MISFITS_MAX)];
        return Err(Refusal(format!("`data` does not fit the schema in the brief: {}{more}", shown.join("; "))));
    }
    Ok(Some(bytes(data)))
}

/// The most bytes of a `blocked` step's draft kept in its step folder.
pub const BLOCKED_DRAFT_MAX: u64 = 1 << 20;

/// What is at the draft path of a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DraftState {
    Missing,
    /// The draft or the `.lanefactory` folder is a symlink.
    Symlink,
    NotAFile,
    Tracked,
    /// A regular file git does not track.
    Regular,
}

impl DraftState {
    fn refusal(self) -> String {
        match self {
            DraftState::Missing => format!("the draft {DRAFT_PATH} is missing in the worktree; write the design note there"),
            DraftState::Symlink => format!("the draft {DRAFT_PATH} is a symlink or inside one; write the note as a regular file"),
            DraftState::NotAFile => format!("the draft {DRAFT_PATH} is not a regular file"),
            DraftState::Tracked => {
                format!("the draft {DRAFT_PATH} is tracked by git; the note must stay an untracked file (remove it from the index and from any commit)")
            }
            DraftState::Regular => String::new(),
        }
    }
}

/// Runs git in `cwd` like [`git`], with stdout as bytes.
fn git_bytes(cwd: &Path, args: &[&str]) -> io::Result<(Option<i32>, Vec<u8>)> {
    let out = git_command(cwd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    Ok((out.status.code(), out.stdout))
}

fn draft_state(wt: &Path) -> Result<DraftState, Refusal> {
    let dir = wt.join(".lanefactory");
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() => return Ok(DraftState::Symlink),
        Ok(_) => {}
        Err(_) => return Ok(DraftState::Missing),
    }
    let meta = match fs::symlink_metadata(wt.join(DRAFT_PATH)) {
        Ok(m) => m,
        Err(_) => return Ok(DraftState::Missing),
    };
    if meta.file_type().is_symlink() {
        return Ok(DraftState::Symlink);
    }
    if !meta.is_file() {
        return Ok(DraftState::NotAFile);
    }
    match git_bytes(wt, &["ls-files", "-z", "--", DRAFT_PATH]) {
        Ok((Some(0), out)) if out.is_empty() => Ok(DraftState::Regular),
        Ok((Some(0), _)) => Ok(DraftState::Tracked),
        Ok(_) => Err(Refusal(format!("git ls-files failed in the worktree {}", wt.display()))),
        Err(e) => Err(Refusal(format!("cannot run git in the worktree: {e}"))),
    }
}

/// Copies at most `max` bytes of the draft at `from` (not following a symlink) to `to`,
/// synced.
fn copy_draft(from: &Path, to: &Path, max: u64) -> io::Result<()> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(from)?;
    let mut bytes = Vec::new();
    f.take(max).read_to_end(&mut bytes)?;
    write_synced(to, &bytes)
}

/// The checks of a design step's `ok` before its draft is copied: HEAD and the
/// build's branch at the start commit, and no change in the worktree but the draft.
pub fn design_start_checks(wt: &Path, branch: &str, head: &str) -> Result<(), Refusal> {
    let refuse = |m: String| Err(Refusal(m));
    let rev = |spec: &str| match git(wt, &["rev-parse", "--verify", "--quiet", spec]) {
        Ok((Some(0), t)) => Ok(Some(t)),
        Ok(_) => Ok(None),
        Err(e) => Err(Refusal(format!("cannot run git in the worktree: {e}"))),
    };
    let now = rev("HEAD^{commit}")?.unwrap_or_else(|| "none".into());
    if now != head {
        return refuse(format!("HEAD is at {now}, not at the start commit {head}; a design step makes no commits"));
    }
    match rev(&format!("refs/heads/{branch}^{{commit}}"))? {
        Some(tip) if tip == head => {}
        Some(tip) => return refuse(format!("branch {branch} is at {tip}, not at the start commit {head}; a design step makes no commits")),
        None => return refuse(format!("branch {branch} does not exist")),
    }
    let out = match git_bytes(wt, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]) {
        Ok((Some(0), out)) => out,
        Ok(_) => return refuse(format!("git status failed in the worktree {}", wt.display())),
        Err(e) => return refuse(format!("cannot run git in the worktree: {e}")),
    };
    let draft_entry = format!("?? {DRAFT_PATH}");
    let mut others = Vec::new();
    let mut records = out.split(|&b| b == 0).filter(|r| !r.is_empty());
    while let Some(rec) = records.next() {
        let entry = String::from_utf8_lossy(rec).into_owned();
        // A rename or copy is followed by its source path.
        if entry.starts_with('R') || entry.starts_with('C') {
            records.next();
        }
        if entry != draft_entry {
            others.push(entry.trim().to_string());
        }
    }
    if !others.is_empty() {
        let more = if others.len() > 10 { ", …" } else { "" };
        others.truncate(10);
        return refuse(format!("the worktree has changes besides the draft; a design step changes nothing else: {}{more}", others.join(", ")));
    }
    Ok(())
}

/// The files of `commit`, as paths relative to the repository root.
fn files_at(wt: &Path, commit: &str) -> Result<std::collections::HashSet<String>, Refusal> {
    match git_bytes(wt, &["ls-tree", "-r", "-z", "--name-only", commit]) {
        Ok((Some(0), out)) => Ok(out.split(|&b| b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect()),
        Ok(_) => Err(Refusal(format!("cannot list the files of the start commit {commit}"))),
        Err(e) => Err(Refusal(format!("cannot run git in the worktree: {e}"))),
    }
}

/// `result.json`: the accepted arguments, absent ones as null.
fn result_json(open: &OpenStep, r: &ResultArgs) -> Vec<u8> {
    let v = json!({
        "schema": 1,
        "block": open.block,
        "attempt": open.attempt,
        "status": r.status.as_str(),
        "summary": r.summary,
        "commit": r.commit,
        "question": r.question,
        "findings": r.findings,
        "data": r.data,
    });
    let mut b = serde_json::to_vec(&v).expect("JSON values serialise");
    b.push(b'\n');
    b
}

/// The open step this server's step names, after the checks shared by both tools.
fn served_step<'a>(fold: &'a Fold, env: &StepEnv) -> Result<&'a OpenStep, Refusal> {
    if fold.outcome.is_some() {
        return Err(Refusal("an outcome is set; the build has ended".into()));
    }
    let rel = env.step_rel();
    let o = fold.open.as_ref().filter(|o| o.dir == rel).ok_or_else(|| Refusal("the step is not open".into()))?;
    if o.token != env.token {
        return Err(Refusal("token mismatch".into()));
    }
    match &env.reviewer {
        Some(r) if !o.lists(r) => Err(Refusal(format!("the step has no reviewer {r}"))),
        None if !o.reviewers.is_empty() => Err(Refusal("the step has several reviewers and this server names none".into())),
        _ => Ok(o),
    }
}

#[derive(Debug, Clone, Copy)]
enum Tool {
    Brief,
    Result,
}

/// One server: the step, the clock for time stamps, the output and the calls in flight.
pub struct Server {
    env: StepEnv,
    clock: Box<dyn Clock>,
    out: Mutex<Box<dyn Write + Send>>,
    calls: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

/// A line read with a cap.
enum Line {
    Text(Vec<u8>),
    TooLong,
}

/// Reads one line (without its `\n`) of at most `max` bytes; a longer line is consumed
/// to its end and reported as too long. `None` at the end of the input.
fn read_line_capped(r: &mut impl BufRead, max: usize) -> io::Result<Option<Line>> {
    let mut buf = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let avail = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if avail.is_empty() {
            return Ok(match (any, too_long) {
                (false, _) => None,
                (true, true) => Some(Line::TooLong),
                (true, false) => Some(Line::Text(buf)),
            });
        }
        any = true;
        let newline = avail.iter().position(|&b| b == b'\n');
        let chunk = &avail[..newline.unwrap_or(avail.len())];
        if !too_long {
            if buf.len() + chunk.len() > max {
                too_long = true;
                buf = Vec::new();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        let used = newline.map_or(avail.len(), |i| i + 1);
        r.consume(used);
        if newline.is_some() {
            return Ok(Some(if too_long { Line::TooLong } else { Line::Text(buf) }));
        }
    }
}

impl Server {
    pub fn new(env: StepEnv, clock: Box<dyn Clock>, out: Box<dyn Write + Send>) -> Self {
        Self { env, clock, out: Mutex::new(out), calls: Mutex::new(HashMap::new()) }
    }

    /// Serves requests from `input` until it ends, then waits for the calls in flight.
    pub fn serve(self: &Arc<Self>, mut input: impl BufRead) -> io::Result<()> {
        let mut workers: Vec<JoinHandle<()>> = Vec::new();
        while let Some(line) = read_line_capped(&mut input, MAX_LINE)? {
            match line {
                Line::TooLong => self.send_error(Value::Null, INVALID_REQUEST, &format!("request longer than {MAX_LINE} bytes")),
                Line::Text(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => {}
                Line::Text(bytes) => self.handle(&bytes, &mut workers),
            }
            workers.retain(|w| !w.is_finished());
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    }

    fn send(&self, msg: &Value) {
        let mut line = serde_json::to_vec(msg).expect("JSON values serialise");
        line.push(b'\n');
        let mut out = self.out.lock().unwrap_or_else(|p| p.into_inner());
        // A closed output (the runtime went away) is not an error worth reporting.
        let _ = out.write_all(&line).and_then(|()| out.flush());
    }

    fn send_result(&self, id: Value, result: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn send_error(&self, id: Value, code: i64, message: &str) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    }

    fn handle(self: &Arc<Self>, line: &[u8], workers: &mut Vec<JoinHandle<()>>) {
        let msg: Value = match serde_json::from_slice(line) {
            Ok(v) => v,
            Err(e) => return self.send_error(Value::Null, PARSE_ERROR, &format!("parse error: {e}")),
        };
        let Value::Object(msg) = msg else {
            return self.send_error(Value::Null, INVALID_REQUEST, "a request must be one JSON object (no batches)");
        };
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            if id.is_some() && (msg.contains_key("result") || msg.contains_key("error")) {
                return; // a response; this server sends no requests
            }
            return self.send_error(id.unwrap_or(Value::Null), INVALID_REQUEST, "missing method");
        };
        if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if let Some(id) = id {
                self.send_error(id, INVALID_REQUEST, "jsonrpc must be \"2.0\"");
            }
            return;
        }
        let params = msg.get("params");
        let Some(id) = id else {
            if method == "notifications/cancelled" {
                self.cancel(params);
            }
            return; // other notifications need nothing
        };
        match method {
            "initialize" => {
                let version = params.and_then(|p| p.get("protocolVersion")).and_then(Value::as_str).unwrap_or(DEFAULT_PROTOCOL_VERSION);
                let mut result = json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "lanefactory", "version": crate::VERSION},
                });
                if self.env.instructions {
                    result["instructions"] = INSTRUCTIONS.into();
                }
                self.send_result(id, result);
            }
            "ping" => self.send_result(id, json!({})),
            "tools/list" => self.send_result(id, tools_list()),
            "tools/call" => self.tools_call(id, params, workers),
            _ => self.send_error(id, METHOD_NOT_FOUND, &format!("method not found: {method}")),
        }
    }

    fn cancel(&self, params: Option<&Value>) {
        let calls = self.calls.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(rid) = params.and_then(|p| p.get("requestId"))
            && let Some(flag) = calls.get(&rid.to_string())
        {
            flag.store(true, Ordering::SeqCst);
        }
    }

    fn tools_call(self: &Arc<Self>, id: Value, params: Option<&Value>, workers: &mut Vec<JoinHandle<()>>) {
        let tool = match params.and_then(|p| p.get("name")).and_then(Value::as_str) {
            Some(BRIEF_TOOL) => Tool::Brief,
            Some(RESULT_TOOL) => Tool::Result,
            Some(other) => return self.send_error(id, INVALID_PARAMS, &format!("unknown tool: {other}")),
            None => return self.send_error(id, INVALID_PARAMS, "tools/call needs params.name"),
        };
        let args = params.and_then(|p| p.get("arguments")).cloned();
        let key = id.to_string();
        let flag = Arc::new(AtomicBool::new(false));
        self.calls.lock().unwrap_or_else(|p| p.into_inner()).insert(key.clone(), Arc::clone(&flag));
        let me = Arc::clone(self);
        let work = move || {
            if !flag.load(Ordering::SeqCst) {
                let reply = match tool {
                    Tool::Brief => me.call_brief(),
                    Tool::Result => me.call_result(args.as_ref(), &flag),
                };
                if !flag.load(Ordering::SeqCst) {
                    me.send_result(id, reply.to_value());
                }
            }
            me.calls.lock().unwrap_or_else(|p| p.into_inner()).remove(&key);
        };
        let shared = Arc::new(Mutex::new(Some(work)));
        let run = {
            let shared = Arc::clone(&shared);
            move || {
                if let Some(w) = shared.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    w()
                }
            }
        };
        match std::thread::Builder::new().name("mcp-call".into()).spawn(run) {
            Ok(h) => workers.push(h),
            // No thread to be had: serve the call on this one.
            Err(_) => {
                if let Some(w) = shared.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    w()
                }
            }
        }
    }

    /// The `brief` tool: the bytes of the step's `brief.md`, while the step is open and the
    /// token matches. Arguments are ignored.
    pub fn call_brief(&self) -> ToolReply {
        match self.read_brief() {
            Ok(text) => ToolReply::ok(text),
            Err(why) => {
                self.record_refusal(BRIEF_TOOL, None, &why);
                ToolReply::refused(&why)
            }
        }
    }

    fn read_brief(&self) -> Result<String, String> {
        let paths = self.env.build_paths();
        let snap = log::read(&paths.events()).map_err(|e| e.to_string())?;
        served_step(&snap.fold, &self.env).map_err(|r| r.0)?;
        fs::read_to_string(self.env.session_dir().join(BRIEF)).map_err(|e| format!("cannot read the step's brief.md: {e}"))
    }

    /// The `result` tool: `accepted`, or `refused: …` with the call added to
    /// `refused.jsonl`. `cancelled` is checked inside the append, so a call cancelled
    /// before its guard ran is refused, not accepted.
    pub fn call_result(&self, args: Option<&Value>, cancelled: &AtomicBool) -> ToolReply {
        match self.accept_result(args, cancelled) {
            Ok(()) => ToolReply::ok(ACCEPTED),
            Err(why) => {
                self.record_refusal(RESULT_TOOL, args, &why);
                ToolReply::refused(&why)
            }
        }
    }

    fn accept_result(&self, args: Option<&Value>, cancelled: &AtomicBool) -> Result<(), String> {
        let r = validate_result(args).map_err(|errs| format!("the arguments do not match the schema: {}", errs.join("; ")))?;
        let paths = self.env.build_paths();
        let fold = log::read(&paths.events()).map_err(|e| e.to_string())?.fold;
        // The log has what the step does; the guard checks that the step is open.
        let rel = self.env.step_rel();
        match fold.steps.iter().find(|s| s.dir == rel).map(|s| s.op) {
            Some(Work::Design) => return self.accept_design(r, &paths, cancelled),
            Some(Work::Author) => return self.accept_author(r, &paths, cancelled),
            Some(Work::Review) => return self.accept_review(r, &paths, cancelled),
            // The change path; its guard refuses every other step.
            _ => {}
        }
        match r.status {
            Status::Ok if r.commit.is_none() => {
                return Err("status ok needs commit: the full hash of the branch head".into());
            }
            Status::Blocked if r.question.is_none() => return Err("status blocked needs a question".into()),
            _ => {}
        }
        let result_rel = format!("{}/{RESULT}", self.env.step_rel());
        let data_rel = format!("{}/{DATA}", self.env.step_rel());
        let appended = log::append(&paths.events(), self.clock.as_ref(), |fold| -> Result<Vec<EventData>, GuardError> {
            if cancelled.load(Ordering::SeqCst) {
                return Err(Refusal("the call was cancelled".into()).into());
            }
            let o = served_step(fold, &self.env)?;
            if o.op != Work::Change {
                return Err(
                    Refusal(format!("step {} is a {} step; only a change, design, author or review step takes a result", o.block, o.kind.as_str())).into()
                );
            }
            let build = fold.build.as_ref().ok_or_else(|| Refusal("the build has no build.created".into()))?;
            // A repair of a review's rejection: the blocking findings to answer.
            let review_blocking =
                o.repair_of.as_ref().and_then(|s| fold.reviews.iter().find(|v| v.block == s.block && v.attempt == s.attempt)).map(|v| v.blocking);
            let json = result_json(o, &r);
            let mut files = vec![ResultFile::of(&result_rel, &json)];
            let data = match r.status {
                Status::Ok => wanted_data(fold, o, &paths, r.data.as_ref())?,
                _ => None,
            };
            files.extend(data.as_ref().map(|d| ResultFile::of(&data_rel, d)));
            let commit = match r.status {
                Status::Ok => {
                    let c = r.commit.clone().expect("checked above");
                    let responses = match review_blocking {
                        Some(n) => responses_of(r.data.as_ref(), n).map_err(Refusal)?,
                        None => None,
                    };
                    match review_blocking {
                        // A rebuttal: the commit is unchanged and every blocking finding is answered.
                        Some(n) if fold.head.as_ref().map(Snapshot::only_commit) == Some(c.as_str()) => {
                            if responses.is_none() {
                                return Err(Refusal(format!(
                                    "commit {c} is the start commit of this step; after a review that is accepted only as a rebuttal: \
                                     give `data.responses`, a list of {n} strings, one answer per blocking finding in order, saying why it is wrong"
                                ))
                                .into());
                            }
                            clean_at_tip(&self.env.worktree(), &build.only_repo().branch, &c)?;
                        }
                        // A lane script may ask for a change that turns out not to be needed.
                        None if r.data.as_ref().is_some_and(|d| d.get("unchanged") == Some(&Value::Bool(true)))
                            && fold.head.as_ref().map(Snapshot::only_commit) == Some(c.as_str()) =>
                        {
                            clean_at_tip(&self.env.worktree(), &build.only_repo().branch, &c)?;
                        }
                        _ => {
                            commit_checks(&self.env.worktree(), &build.only_repo().branch, fold.head.as_ref().map(Snapshot::only_commit), &c)?;
                            let start = fold.head.as_ref().map(Snapshot::only_commit).ok_or_else(|| Refusal("the build has no start commit".into()))?;
                            cache_checks(&self.env.worktree(), start, &c, &cache_paths_allowed(&paths, &build.only_repo().profile_sha256))?;
                        }
                    }
                    Some(c)
                }
                _ => None,
            };
            let result = StepResult {
                block: o.block.clone(),
                kind: BlockType::Change,
                attempt: o.attempt,
                verdict: match r.status {
                    Status::Ok => Verdict::Ok,
                    Status::Fail => Verdict::Failed,
                    Status::Blocked => Verdict::Blocked,
                },
                by: ResultBy::Mcp,
                reason: (r.status == Status::Fail).then(|| r.summary.clone()),
                artifacts: commit.iter().map(|c| Artifact::at_snapshot("commit", &Snapshot::of_only_repo(c))).collect(),
                files,
                detail: ResultDetail::Change(ChangeDetail {
                    summary: r.summary.clone(),
                    question: if r.status == Status::Blocked { r.question.clone() } else { None },
                    result: result_rel.clone(),
                }),
            };
            let events = reducer::close_result(fold, Some(&self.env.token), result)?;
            // The files the event names, on storage before the event (section 4).
            write_synced(&self.env.session_dir().join(RESULT), &json)?;
            if let Some(data) = &data {
                write_synced(&self.env.session_dir().join(DATA), data)?;
            }
            Ok(events)
        });
        match appended {
            Ok(_) => Ok(()),
            Err(AppendError::Refused(r)) => Err(r.0),
            Err(e) => Err(e.to_string()),
        }
    }

    /// `result` of an author step: no `commit`; `blocked` needs a question; inside one append,
    /// the open step and its token and, on `ok`, HEAD on the build's branch at the start commit,
    /// a clean worktree and the `data` the call wants, which goes to `data.json`.
    fn accept_author(&self, r: ResultArgs, paths: &BuildPaths, cancelled: &AtomicBool) -> Result<(), String> {
        if r.commit.is_some() {
            return Err("an author step returns no commit; what it returns is `data`".into());
        }
        if r.status == Status::Blocked && r.question.is_none() {
            return Err("status blocked needs a question".into());
        }
        let result_rel = format!("{}/{RESULT}", self.env.step_rel());
        let data_rel = format!("{}/{DATA}", self.env.step_rel());
        let appended = log::append(&paths.events(), self.clock.as_ref(), |fold| -> Result<Vec<EventData>, GuardError> {
            if cancelled.load(Ordering::SeqCst) {
                return Err(Refusal("the call was cancelled".into()).into());
            }
            let o = served_step(fold, &self.env)?;
            if o.op != Work::Author {
                return Err(Refusal(format!("step {} is a {} step, not an author step", o.block, o.kind.as_str())).into());
            }
            let json = result_json(o, &r);
            let mut files = vec![ResultFile::of(&result_rel, &json)];
            let mut data = None;
            let verdict = match r.status {
                Status::Ok => {
                    let build = fold.build.as_ref().ok_or_else(|| Refusal("the build has no build.created".into()))?;
                    let start = fold.head.as_ref().map(Snapshot::only_commit).ok_or_else(|| Refusal("the build has no start commit".into()))?;
                    author_checks(&self.env.worktree(), &build.only_repo().branch, start)?;
                    data = wanted_data(fold, o, paths, r.data.as_ref())?;
                    files.extend(data.as_ref().map(|d| ResultFile::of(&data_rel, d)));
                    Verdict::Ok
                }
                Status::Fail => Verdict::Failed,
                Status::Blocked => Verdict::Blocked,
            };
            let result = StepResult {
                block: o.block.clone(),
                kind: BlockType::Author,
                attempt: o.attempt,
                verdict,
                by: ResultBy::Mcp,
                reason: (verdict == Verdict::Failed).then(|| r.summary.clone()),
                artifacts: vec![],
                files,
                detail: ResultDetail::Author(AuthorDetail {
                    summary: r.summary.clone(),
                    question: r.question.clone().filter(|_| verdict == Verdict::Blocked),
                    result: result_rel.clone(),
                }),
            };
            let events = reducer::close_result(fold, Some(&self.env.token), result)?;
            // The files the event names, on storage before the event (section 4).
            write_synced(&self.env.session_dir().join(RESULT), &json)?;
            if let Some(data) = &data {
                write_synced(&self.env.session_dir().join(DATA), data)?;
            }
            Ok(events)
        });
        match appended {
            Ok(_) => Ok(()),
            Err(AppendError::Refused(r)) => Err(r.0),
            Err(e) => Err(e.to_string()),
        }
    }

    /// `result` of a design step, in this order: inside one append, the open
    /// step and its token; on `ok` the draft is refused when it is missing, a symlink or
    /// tracked, HEAD and the branch must be at the start commit and the status clean but
    /// for the draft, the draft is copied into the step folder (synced) and the design lint
    /// runs on the copy; `result.json` and the copy moved to `design.md` are on storage
    /// before `step.result` (with the copy's SHA-256). On `blocked` a draft that is a
    /// regular untracked file is copied into the step folder as `design.draft.md`. Only
    /// after the append is the worktree draft removed: a refusal or a failed append leaves
    /// it in place.
    fn accept_design(&self, r: ResultArgs, paths: &BuildPaths, cancelled: &AtomicBool) -> Result<(), String> {
        if r.commit.is_some() {
            return Err(format!("a design step returns no commit; the note is the draft file {DRAFT_PATH}"));
        }
        if r.status == Status::Blocked && r.question.is_none() {
            return Err("status blocked needs a question".into());
        }
        let wt = self.env.worktree();
        let step_dir = self.env.session_dir();
        let copy = step_dir.join(LINT_COPY);
        let result_rel = format!("{}/{RESULT}", self.env.step_rel());
        let mut moved = false;
        // A script may ask for several designs: each keeps its note in its step folder.
        let note = format!("{}/{DESIGN_FILE}", self.env.step_rel());
        let appended = log::append(&paths.events(), self.clock.as_ref(), |fold| -> Result<Vec<EventData>, GuardError> {
            if cancelled.load(Ordering::SeqCst) {
                return Err(Refusal("the call was cancelled".into()).into());
            }
            let o = served_step(fold, &self.env)?;
            if o.op != Work::Design {
                return Err(Refusal(format!("step {} is a {} step, not a design step", o.block, o.kind.as_str())).into());
            }
            let json = result_json(o, &r);
            let (verdict, artifacts) = match r.status {
                Status::Ok => {
                    let build = fold.build.as_ref().ok_or_else(|| Refusal("the build has no build.created".into()))?;
                    let head = fold.head.as_ref().map(Snapshot::only_commit).ok_or_else(|| Refusal("the build has no start commit".into()))?;
                    match draft_state(&wt)? {
                        DraftState::Regular => {}
                        other => return Err(Refusal(other.refusal()).into()),
                    }
                    design_start_checks(&wt, &build.only_repo().branch, head)?;
                    copy_draft(&wt.join(DRAFT_PATH), &copy, NOTE_MAX_BYTES as u64 + 1)?;
                    let bytes = fs::read(&copy)?;
                    let tree = files_at(&wt, head)?;
                    design::lint(&bytes, &tree)
                        .map_err(|p| Refusal(format!("the design note {DRAFT_PATH} does not pass the design check: {}", p.join("; "))))?;
                    (Verdict::Ok, vec![Artifact::file("note", note.as_str(), &bytes)])
                }
                Status::Blocked => (Verdict::Blocked, vec![]),
                Status::Fail => (Verdict::Failed, vec![]),
            };
            let result = StepResult {
                block: o.block.clone(),
                kind: BlockType::Author,
                attempt: o.attempt,
                verdict,
                by: ResultBy::Mcp,
                reason: (r.status == Status::Fail).then(|| r.summary.clone()),
                artifacts,
                files: vec![ResultFile::of(&result_rel, &json)],
                detail: ResultDetail::Design(DesignDetail {
                    summary: r.summary.clone(),
                    question: if r.status == Status::Blocked { r.question.clone() } else { None },
                    result: result_rel.clone(),
                }),
            };
            let events = reducer::close_result(fold, Some(&self.env.token), result)?;
            // The files the event names, on storage before the event (section 4).
            write_synced(&step_dir.join(RESULT), &json)?;
            match r.status {
                Status::Ok => {
                    rename_synced(&copy, &paths.resolve(&note))?;
                    moved = true;
                }
                Status::Blocked if draft_state(&wt)? == DraftState::Regular => {
                    copy_draft(&wt.join(DRAFT_PATH), &step_dir.join(BLOCKED_DRAFT), BLOCKED_DRAFT_MAX)?;
                    moved = true;
                }
                _ => {}
            }
            Ok(events)
        });
        match appended {
            Ok(_) => {
                if moved && let Err(e) = fs::remove_file(wt.join(DRAFT_PATH)) {
                    eprintln!("lanefactory mcp-server: cannot remove {DRAFT_PATH} from the worktree: {e}");
                }
                Ok(())
            }
            Err(AppendError::Refused(r)) => Err(r.0),
            Err(e) => Err(e.to_string()),
        }
    }

    /// `result` of a review step (M2 contract section 5): no `commit`
    /// and no `blocked` (a question is a blocking finding); the findings within the review
    /// budget; inside one append, the open step and its token and, on `ok`, HEAD on the
    /// build's branch, the branch tip at the verified commit and a clean worktree. The
    /// verdict follows from the findings: `rejected` with a blocking one, else `ok`. The
    /// result of one of several reviewers is recorded, once per attempt, and the step stays
    /// open.
    fn accept_review(&self, r: ResultArgs, paths: &BuildPaths, cancelled: &AtomicBool) -> Result<(), String> {
        if r.commit.is_some() {
            return Err("a review step returns no commit; it reviews the verified commit and changes nothing".into());
        }
        if r.status == Status::Blocked {
            return Err("a review step cannot end blocked; report what needs the user's decision as a blocking finding and end `ok`".into());
        }
        let findings = findings_of(r.findings.as_ref());
        // One of several reviewers has a share of the budget, known once the step is read.
        if self.env.reviewer.is_none() {
            review_budget(&findings, 1)?;
        }
        let wt = self.env.worktree();
        let result_rel = format!("{}/{RESULT}", self.env.session_rel());
        let appended = log::append(&paths.events(), self.clock.as_ref(), |fold| -> Result<Vec<EventData>, GuardError> {
            if cancelled.load(Ordering::SeqCst) {
                return Err(Refusal("the call was cancelled".into()).into());
            }
            let o = served_step(fold, &self.env)?;
            if o.op != Work::Review {
                return Err(Refusal(format!("step {} is a {} step, not a review step", o.block, o.kind.as_str())).into());
            }
            if let Some(who) = &self.env.reviewer {
                if o.reviews.contains_key(who) {
                    return Err(Refusal(format!("reviewer {who} already gave its result in this attempt")).into());
                }
                review_budget(&findings, o.reviewers.len()).map_err(Refusal)?;
            }
            let build = fold.build.as_ref().ok_or_else(|| Refusal("the build has no build.created".into()))?;
            // A script may ask for a review of a commit no check has passed; the pass needs both.
            let verified = match fold.head.as_ref().map(Snapshot::only_commit) {
                Some(h) => h,
                _ => return Err(Refusal("the build has no verified commit to review".into()).into()),
            };
            let verdict = match r.status {
                Status::Ok => {
                    head_checks(&wt, &build.only_repo().branch, verified, &REVIEW)?;
                    clean_check(&wt, &REVIEW).map_err(|r| match self.env.reviewer {
                        None => r,
                        Some(_) => Refusal(format!("{}{SHARED_WORKTREE}", r.0)),
                    })?;
                    if findings.iter().any(|f| f.severity == Severity::Blocking) { Verdict::Rejected } else { Verdict::Ok }
                }
                _ => Verdict::Failed,
            };
            let json = result_json(o, &r);
            if let Some(who) = &self.env.reviewer {
                let review = ReviewRecorded {
                    block: o.block.clone(),
                    attempt: o.attempt,
                    reviewer: who.clone(),
                    snapshot: Snapshot::of_only_repo(verified),
                    verdict,
                    summary: r.summary.clone(),
                    findings: findings.clone(),
                    result: result_rel.clone(),
                    result_sha256: sha256::hex(&json),
                };
                let events = reducer::review_recorded(fold, &self.env.token, review)?;
                write_synced(&self.env.session_dir().join(RESULT), &json)?;
                return Ok(events);
            }
            let result = StepResult {
                block: o.block.clone(),
                kind: BlockType::Review,
                attempt: o.attempt,
                verdict,
                by: ResultBy::Mcp,
                reason: (verdict == Verdict::Failed).then(|| r.summary.clone()),
                artifacts: match verdict {
                    Verdict::Failed => vec![],
                    _ => vec![Artifact::at_snapshot("diff-findings", &Snapshot::of_only_repo(verified))],
                },
                files: vec![ResultFile::of(&result_rel, &json)],
                detail: ResultDetail::Review(ReviewDetail { summary: r.summary.clone(), findings: findings.clone(), result: result_rel.clone() }),
            };
            let events = reducer::close_result(fold, Some(&self.env.token), result)?;
            // The file the event names, on storage before the event (section 4).
            write_synced(&self.env.session_dir().join(RESULT), &json)?;
            Ok(events)
        });
        match appended {
            Ok(_) => Ok(()),
            Err(AppendError::Refused(r)) => Err(r.0),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Adds a refused call to the step's `refused.jsonl` (one line, appended; arguments
    /// over [`REFUSED_ARGS_CAP`] bytes are left out, their size kept). Nothing is written
    /// when the step folder does not exist; a failure is reported on stderr only.
    fn record_refusal(&self, tool: &str, args: Option<&Value>, reason: &str) {
        let dir = self.env.session_dir();
        if !dir.is_dir() {
            eprintln!("lanefactory mcp-server: refused {tool} call not recorded (no step folder {}): {reason}", dir.display());
            return;
        }
        let size = args.map_or(0, |a| serde_json::to_vec(a).map_or(0, |b| b.len()));
        let kept = args.filter(|_| size <= REFUSED_ARGS_CAP).cloned();
        let entry = json!({
            "schema": 1,
            "ts": rfc3339_ms(self.clock.now()),
            "tool": tool,
            "reason": reason,
            "arguments": kept,
            "arguments_bytes": size,
        });
        let mut line = serde_json::to_vec(&entry).expect("JSON values serialise");
        line.push(b'\n');
        let written = OpenOptions::new().create(true).append(true).open(dir.join(REFUSED)).and_then(|mut f| f.write_all(&line).and_then(|()| f.sync_data()));
        if let Err(e) = written {
            eprintln!("lanefactory mcp-server: cannot write {REFUSED}: {e}");
        }
    }
}

/// `lanefactory mcp-server`: serves stdin and stdout until stdin ends. Exit 0, or 2 when
/// the environment does not name a step.
pub fn main() -> i32 {
    let env = match StepEnv::from_env(|k| std::env::var_os(k)) {
        Ok(e) => e,
        Err(m) => {
            eprintln!("lanefactory mcp-server: {m}");
            return 2;
        }
    };
    let server = Arc::new(Server::new(env, Box::new(SystemClock), Box::new(io::stdout())));
    match server.serve(io::stdin().lock()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("lanefactory mcp-server: cannot read stdin: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn env(root: &Path) -> StepEnv {
        StepEnv { root: root.to_path_buf(), build: "b-20261219".into(), step: "02-implement-a1".into(), token: "t".into(), instructions: false, reviewer: None }
    }

    /// Serves `input` with a server on a state root without any build; the replies, one
    /// JSON value per line.
    fn serve(input: &[u8]) -> Vec<Value> {
        serve_with(input, false)
    }

    /// [`serve`] with [`INSTRUCTIONS_VAR`] set or not.
    fn serve_with(input: &[u8], instructions: bool) -> Vec<Value> {
        let tmp = crate::testutil::TempDir::new("mcp-unit");
        let out = Shared::default();
        let env = StepEnv { instructions, ..env(tmp.path()) };
        let server = Arc::new(Server::new(env, Box::new(SystemClock), Box::new(out.clone())));
        server.serve(Cursor::new(input.to_vec())).unwrap();
        let bytes = out.0.lock().unwrap().clone();
        bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| serde_json::from_slice(l).unwrap()).collect()
    }

    fn error_code(v: &Value) -> i64 {
        v["error"]["code"].as_i64().unwrap()
    }

    #[test]
    fn bad_json_and_bad_requests() {
        let r = serve(b"{not json\n[1,2]\n{\"jsonrpc\":\"2.0\",\"id\":3}\n{\"jsonrpc\":\"1.0\",\"id\":4,\"method\":\"ping\"}\n\n");
        assert_eq!(r.len(), 4);
        assert_eq!((error_code(&r[0]), &r[0]["id"]), (PARSE_ERROR, &Value::Null));
        assert_eq!((error_code(&r[1]), &r[1]["id"]), (INVALID_REQUEST, &Value::Null));
        assert_eq!((error_code(&r[2]), &r[2]["id"]), (INVALID_REQUEST, &json!(3)));
        assert_eq!((error_code(&r[3]), &r[3]["id"]), (INVALID_REQUEST, &json!(4)));
    }

    #[test]
    fn unknown_method_and_notifications() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":"a","method":"resources/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"no/such/notification"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":7,"result":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#,
            "\n",
        );
        let r = serve(input.as_bytes());
        assert_eq!(r.len(), 2, "notifications and responses get no reply: {r:?}");
        assert_eq!((error_code(&r[0]), &r[0]["id"]), (METHOD_NOT_FOUND, &json!("a")));
        assert_eq!(r[1], json!({"jsonrpc": "2.0", "id": 5, "result": {}}));
    }

    #[test]
    fn initialize_echoes_the_protocol_version() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"c","version":"1"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            "\n",
        );
        let r = serve(input.as_bytes());
        assert_eq!(r[0]["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(r[0]["result"]["capabilities"], json!({"tools": {}}));
        assert_eq!(r[0]["result"]["serverInfo"]["name"], "lanefactory");
        assert_eq!(r[1]["result"]["protocolVersion"], DEFAULT_PROTOCOL_VERSION);
        // `instructions` only on request; nothing else changes.
        assert!(r[0]["result"].get("instructions").is_none());
        let mut with = serve_with(input.as_bytes(), true);
        let text = with[0]["result"].as_object_mut().unwrap().remove("instructions").unwrap();
        let text = text.as_str().unwrap();
        assert!(text.contains(crate::claude::TOOL_BRIEF) && text.contains(crate::claude::TOOL_RESULT), "{text}");
        assert_eq!(with[0], r[0]);
    }

    #[test]
    fn tools_list_carries_the_contract_constants() {
        let r = serve(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n");
        let tools = r[0]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "brief");
        assert_eq!(tools[0]["description"], "Returns the instructions for this step. Call it first.");
        assert_eq!(tools[0]["inputSchema"], json!({"type": "object", "properties": {}, "additionalProperties": false}));
        assert_eq!(tools[1]["name"], "result");
        assert_eq!(tools[1]["description"], "Reports the outcome of this step. Call it once, when the step is done.");
        let s = &tools[1]["inputSchema"];
        assert_eq!(s["required"], json!(["status", "summary"]));
        assert_eq!(s["properties"]["commit"]["pattern"], "^[0-9a-f]{40,64}$");
        assert_eq!(s["properties"]["findings"]["maxItems"], 50);
        // Byte-stable: the same bytes every time.
        assert_eq!(serde_json::to_vec(&tools_list()).unwrap(), serde_json::to_vec(&tools_list()).unwrap());
    }

    #[test]
    fn unknown_tool_and_missing_name() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run","arguments":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{}}"#,
            "\n",
        );
        let r = serve(input.as_bytes());
        assert_eq!((error_code(&r[0]), &r[0]["id"]), (INVALID_PARAMS, &json!(1)));
        assert!(r[0]["error"]["message"].as_str().unwrap().contains("unknown tool: run"));
        assert_eq!((error_code(&r[1]), &r[1]["id"]), (INVALID_PARAMS, &json!(2)));
    }

    #[test]
    fn oversize_line_is_answered_and_skipped() {
        let mut input = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"x":"{}"}}}}"#, "x".repeat(MAX_LINE)).into_bytes();
        input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n");
        let r = serve(&input);
        assert_eq!(r.len(), 2);
        assert_eq!((error_code(&r[0]), &r[0]["id"]), (INVALID_REQUEST, &Value::Null));
        assert_eq!(r[1]["id"], 2);
        // An oversize last line without a newline is answered too.
        let r = serve(&vec![b' '; MAX_LINE + 1]);
        assert_eq!(error_code(&r[0]), INVALID_REQUEST);
    }

    #[test]
    fn result_schema_violation_is_a_tool_error_not_a_protocol_error() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"result","arguments":{"status":"done"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"brief"}}"#,
            "\n",
        );
        let mut r = serve(input.as_bytes());
        r.sort_by_key(|v| v["id"].as_i64());
        let text = r[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(r[0]["result"]["isError"], true);
        assert!(text.starts_with("refused: the arguments do not match the schema: "), "{text}");
        assert!(text.contains("`status` must be one of") && text.contains("missing required property `summary`"), "{text}");
        // No build: brief is refused too, as a tool error.
        assert_eq!(r[1]["result"]["isError"], true);
        assert!(r[1]["result"]["content"][0]["text"].as_str().unwrap().starts_with("refused: "));
    }

    fn violations(args: Value) -> Vec<String> {
        validate_result(Some(&args)).unwrap_err()
    }

    #[test]
    fn validator_accepts_the_schema() {
        let c = "a".repeat(40);
        let ok = json!({"status": "ok", "summary": "", "commit": c, "question": "q",
            "findings": [{"severity": "minor", "text": "t", "where": "src/x.rs:1"}], "data": {"k": [1]}});
        let r = validate_result(Some(&ok)).unwrap();
        assert_eq!((r.status, r.commit.as_deref(), r.question.as_deref()), (Status::Ok, Some(c.as_str()), Some("q")));
        assert!(validate_result(Some(&json!({"status": "fail", "summary": "s".repeat(SUMMARY_MAX)}))).is_ok());
        assert!(validate_result(Some(&json!({"status": "blocked", "summary": "s", "commit": "0".repeat(64)}))).is_ok());
    }

    #[test]
    fn validator_refusals() {
        assert_eq!(validate_result(None).unwrap_err().len(), 2, "status and summary missing");
        assert_eq!(validate_result(Some(&json!([1]))).unwrap_err(), ["the arguments must be an object"]);
        let cases: &[(Value, &str)] = &[
            (json!({"status": "OK", "summary": "s"}), "`status` must be one of"),
            (json!({"status": "ok", "summary": 3}), "`summary` must be a string"),
            (json!({"status": "ok", "summary": "é".repeat(SUMMARY_MAX + 1)}), "longer than 2000"),
            (json!({"status": "ok", "summary": "s", "commit": "abc"}), "`commit` must be a full commit hash"),
            (json!({"status": "ok", "summary": "s", "commit": "A".repeat(40)}), "`commit` must be a full commit hash"),
            (json!({"status": "ok", "summary": "s", "commit": "a".repeat(65)}), "`commit` must be a full commit hash"),
            (json!({"status": "ok", "summary": "s", "commit": null}), "`commit` must be a full commit hash"),
            (json!({"status": "blocked", "summary": "s", "question": ""}), "`question` must not be empty"),
            (json!({"status": "blocked", "summary": "s", "question": "q".repeat(QUESTION_MAX + 1)}), "`question` is longer"),
            (json!({"status": "ok", "summary": "s", "extra": 1}), "unknown property `extra`"),
            (json!({"status": "ok", "summary": "s", "data": []}), "`data` must be an object"),
            (json!({"status": "ok", "summary": "s", "findings": {}}), "`findings` must be an array"),
            (json!({"status": "ok", "summary": "s", "findings": [{"text": "t"}]}), "`findings[0].severity`"),
            (json!({"status": "ok", "summary": "s", "findings": [{"severity": "major", "text": "t"}]}), "\"blocking\" or \"minor\""),
            (json!({"status": "ok", "summary": "s", "findings": [{"severity": "minor"}]}), "`findings[0].text`"),
            (json!({"status": "ok", "summary": "s", "findings": [{"severity": "minor", "text": "t".repeat(1001)}]}), "longer than 1000"),
            (json!({"status": "ok", "summary": "s", "findings": [{"severity": "minor", "text": "t", "where": "w".repeat(301)}]}), "longer than 300"),
            (json!({"status": "ok", "summary": "s", "findings": [{"severity": "minor", "text": "t", "line": 3}]}), "`findings[0].line`"),
            (json!({"status": "ok", "summary": "s", "findings": [1]}), "`findings[0]` must be an object"),
        ];
        for (args, want) in cases {
            let errs = violations(args.clone());
            assert!(errs.iter().any(|e| e.contains(want)), "{args}: {errs:?}");
        }
        let many: Vec<Value> = (0..=FINDINGS_MAX).map(|_| json!({"severity": "minor", "text": "t"})).collect();
        assert!(violations(json!({"status": "ok", "summary": "s", "findings": many}))[0].contains("more than 50"));
        let big = json!({"status": "ok", "summary": "s", "data": {"x": "y".repeat(MAX_ARGUMENTS)}});
        assert!(violations(big)[0].contains("more than 262144"));
    }

    #[test]
    fn review_budget_and_rebuttal_answers() {
        let f = |severity: &str, text: usize, at: usize| json!({"severity": severity, "text": "t".repeat(text), "where": "w".repeat(at)});
        let max: Vec<Value> = (0..REVIEW_BLOCKING_MAX).map(|_| f("blocking", REVIEW_TEXT_MAX, REVIEW_WHERE_MAX)).collect();
        let mut all = max.clone();
        // Minor findings keep the schema's limits only.
        all.extend((0..20).map(|_| f("minor", FINDING_TEXT_MAX, FINDING_WHERE_MAX)));
        let parsed = findings_of(Some(&Value::Array(all)));
        assert_eq!(parsed.iter().filter(|x| x.severity == Severity::Blocking).count(), 8);
        assert_eq!(parsed[0].location.as_deref().map(str::len), Some(REVIEW_WHERE_MAX));
        review_budget(&parsed, 1).unwrap();
        let mut nine = max.clone();
        nine.push(f("blocking", 1, 1));
        assert!(review_budget(&findings_of(Some(&Value::Array(nine))), 1).unwrap_err().contains("9 blocking findings, more than 8"));
        let e = review_budget(&findings_of(Some(&json!([f("minor", 1, 1), f("blocking", REVIEW_TEXT_MAX + 1, REVIEW_WHERE_MAX + 1)]))), 1).unwrap_err();
        assert!(e.contains("`findings[1].text`") && e.contains("`findings[1].where`"), "{e}");
        assert_eq!(findings_of(Some(&json!([{"severity": "minor", "text": "t"}])))[0].location, None);
        assert!(findings_of(None).is_empty());

        assert_eq!(responses_of(None, 2), Ok(None));
        assert_eq!(responses_of(Some(&json!({"other": 1})), 2), Ok(None));
        let two = json!({"responses": ["a", "é".repeat(RESPONSE_MAX)]});
        assert_eq!(responses_of(Some(&two), 2).unwrap().unwrap().len(), 2);
        for bad in [
            json!({"responses": ["a"]}),
            json!({"responses": "a"}),
            json!({"responses": ["a", " "]}),
            json!({"responses": ["a", 3]}),
            json!({"responses": ["a", "x".repeat(RESPONSE_MAX + 1)]}),
        ] {
            assert!(responses_of(Some(&bad), 2).unwrap_err().contains("`data.responses` must be a list of 2 strings"), "{bad}");
        }
    }

    #[test]
    fn cache_paths_by_the_fixed_list() {
        for p in [
            "pkg/__pycache__/a.cpython-312.pyc",
            "__pycache__/x",
            "a/.pytest_cache/v/cache/nodeids",
            ".mypy_cache/3.12/x.json",
            "b/.ruff_cache/CACHEDIR.TAG",
            "web/node_modules/left-pad/index.js",
            ".DS_Store",
            "docs/.DS_Store",
            "m.pyc",
            "lib/m.pyo",
        ] {
            assert!(is_cache_path(p), "{p}");
        }
        for p in ["src/pyc.rs", "a.pyc.txt", ".pyc", "target/debug/x", "build/x.o", "dist/a.whl", "my__pycache__/a", "node_modules.md", "DS_Store"] {
            assert!(!is_cache_path(p), "{p}");
        }
    }

    #[test]
    fn cache_refusal_names_ten_paths_then_counts() {
        assert_eq!(cache_refusal(&[]), None);
        let one = cache_refusal(&["a.pyc".to_string()]).unwrap();
        assert_eq!(one, "the commit adds cache files (a.pyc); remove them from the commit and, if the tests write them, add an ignore rule");
        let many: Vec<String> = (0..13).map(|i| format!("p{i}.pyc")).collect();
        let text = cache_refusal(&many).unwrap();
        assert!(text.contains("p9.pyc and 3 more);") && !text.contains("p10.pyc"), "{text}");
    }

    #[test]
    fn a_server_serves_its_own_reviewer_only() {
        let mut fold = Fold { open: Some(OpenStep::for_tests("review", &["a", "b"])), ..Fold::default() };
        let of = |reviewer: Option<&str>| StepEnv { step: "05-review-a1".into(), reviewer: reviewer.map(str::to_string), ..env(Path::new("/s")) };
        let refusal = |f: &Fold, r| served_step(f, &of(r)).unwrap_err().0;
        assert!(served_step(&fold, &of(Some("b"))).is_ok());
        assert_eq!(refusal(&fold, Some("c")), "the step has no reviewer c");
        assert!(refusal(&fold, None).contains("this server names none"));
        assert_eq!(of(Some("b")).session_rel(), "steps/05-review-a1/b");
        fold.open = Some(OpenStep::for_tests("review", &[]));
        assert!(served_step(&fold, &of(None)).is_ok());
        assert_eq!(refusal(&fold, Some("a")), "the step has no reviewer a");
    }

    #[test]
    fn reviewers_share_the_budget_of_blocking_findings() {
        assert_eq!([1, 2].map(blocking_max), [REVIEW_BLOCKING_MAX, REVIEW_BLOCKING_MAX / 2]);
        let five = findings_of(Some(&Value::Array(vec![json!({"severity": "blocking", "text": "t"}); 5])));
        assert!(review_budget(&five, 2).unwrap_err().contains("5 blocking findings, more than 4"));
        review_budget(&five[..4], 2).unwrap();
        let of = |n: usize| findings_of(Some(&json!([{"severity": "blocking", "text": "x".repeat(n)}])));
        review_budget(&of(text_max(2)), 2).unwrap();
        assert!(review_budget(&of(text_max(2) + 1), 2).unwrap_err().contains("is longer than 640 characters"));
    }

    #[test]
    fn step_environment() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v));
        let full = [("LANEFACTORY_HOME", "/state"), ("LANEFACTORY_BUILD", "b-20261219"), ("LANEFACTORY_STEP", "02-implement-a1"), ("LANEFACTORY_TOKEN", "t")];
        let e = StepEnv::from_env(vars(Box::leak(Box::new(full)))).unwrap();
        assert_eq!(e.session_dir(), PathBuf::from("/state/builds/b-20261219/steps/02-implement-a1"));
        assert_eq!(e.worktree(), PathBuf::from("/state/worktrees/b-20261219"));
        assert!(!e.instructions);
        for (value, on) in [("1", true), ("0", false)] {
            let get = |k: &str| if k == INSTRUCTIONS_VAR { Some(value.into()) } else { vars(Box::leak(Box::new(full)))(k) };
            assert_eq!(StepEnv::from_env(get).unwrap().instructions, on);
        }
        let named =
            |value: &'static str| StepEnv::from_env(move |k: &str| if k == REVIEWER_VAR { Some(value.into()) } else { vars(Box::leak(Box::new(full)))(k) });
        let of_b = named("b").unwrap();
        assert_eq!(of_b.session_dir(), PathBuf::from("/state/builds/b-20261219/steps/02-implement-a1/b"));
        for bad in ["", "../x", "A"] {
            assert!(named(bad).unwrap_err().contains(REVIEWER_VAR), "{bad}");
        }
        assert!(StepEnv::from_env(vars(&[("LANEFACTORY_HOME", "rel")])).unwrap_err().contains("absolute"));
        assert!(StepEnv::from_env(vars(&[("LANEFACTORY_HOME", "/s")])).unwrap_err().contains("LANEFACTORY_BUILD"));
        for (name, ok) in [
            ("02-implement-a1", true),
            ("100-fix-auth-a12", true),
            ("2-implement-a1", false),
            ("02-implement", false),
            ("02-App_fix_1-a1", true),
            ("02-a.b-a1", false),
            ("02-../x-a1", false),
            ("02--a1", false),
        ] {
            assert_eq!(valid_step_name(name), ok, "{name}");
        }
    }

    #[test]
    fn a_new_file_makes_a_worktree_unclean_whatever_the_user_set() {
        let tmp = crate::testutil::TempDir::new("mcp-untracked");
        let (_, tip) = crate::testutil::two_commits(tmp.path());
        crate::testutil::odd_settings(tmp.path());
        clean_at_tip(tmp.path(), "main", &tip).unwrap();
        std::fs::write(tmp.path().join("new"), "").unwrap();
        let refused = clean_at_tip(tmp.path(), "main", &tip).unwrap_err().0;
        assert!(refused.contains("not clean") && refused.contains("?? new"), "{refused}");
    }
}
