//! The profile (`.lanefactory/profile.toml` at the base commit), the machine config and the
//! model classes (contract section 1).
//!
//! Both files are TOML with unknown keys refused at every level. The machine config has
//! the keys `env_file` and `[[reviewers]]`; the latter serves a profile that names no
//! reviewer ([`with_machine_reviewers`]). Class defaults come from the embedded data file of the adapter
//! the class's `runtime` names ([`RuntimeId::data`]), the only place a model name lives in
//! the binary; a profile class overrides them key by key.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::agentfile::{AgentFile, AgentFiles};
use crate::event::Evidence;
use crate::gate::{TestEntry, TestKind};
use crate::runtime::RuntimeId;
use crate::script::valid_lane_name;

/// The profile's `schema` value M1 reads.
pub const PROFILE_SCHEMA: i64 = 1;
/// `wait_window_s` when the profile does not set it (D11).
pub const DEFAULT_WAIT_WINDOW_S: u64 = 200;
/// The bounds of a non-zero `wait_window_s`.
pub const WAIT_WINDOW_RANGE: std::ops::RangeInclusive<u64> = 30..=240;
/// The bounds of `step_timeout_m`.
pub const STEP_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=1440;
/// `timeout_s` of a `[[tests]]` entry when not set.
pub const DEFAULT_TEST_TIMEOUT_S: u64 = 600;
/// The class names; any other refuses.
pub const CLASS_NAMES: &[&str] = &["author", "worker", "scout", "reviewer"];
/// The class of a session block that names none.
pub const WORKER: &str = "worker";
/// The class of design steps.
pub const AUTHOR: &str = "author";
/// The class of the reviewers `[[reviewers]]` names, and of the blocks they serve.
pub const REVIEWER: &str = "reviewer";
/// The most `[[reviewers]]` entries.
pub const MAX_REVIEWERS: usize = 2;
/// The longest reviewer name, in characters.
pub const REVIEWER_NAME_MAX: usize = 32;
/// The runtime of a class whose `runtime` is not set.
pub const DEFAULT_RUNTIME: RuntimeId = RuntimeId::ClaudeCode;

/// A refused profile, machine config or class set (exit 2). The text is one line and
/// names the file and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileError(pub String);

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProfileError {}

fn refuse<T>(m: impl Into<String>) -> Result<T, ProfileError> {
    Err(ProfileError(m.into()))
}

/// A TOML or shape error as one line: the parser's message and, when known, the line.
fn toml_error(file: &str, text: &str, e: &toml::de::Error) -> ProfileError {
    let msg = e.message().replace('\n', " ");
    match e.span() {
        Some(span) => {
            let line = text.as_bytes()[..span.start.min(text.len())].iter().filter(|&&b| b == b'\n').count() + 1;
            ProfileError(format!("{file}: {} (line {line})", msg.trim()))
        }
        None => ProfileError(format!("{file}: {}", msg.trim())),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    schema: Option<i64>,
    lane: Option<String>,
    max_sessions: Option<i64>,
    max_cpus: Option<i64>,
    domain: Option<String>,
    env_file: Option<String>,
    wait_window_s: Option<i64>,
    step_timeout_m: Option<i64>,
    cache_paths_allowed: Option<Vec<String>>,
    merge: Option<bool>,
    merge_tests: Option<bool>,
    /// Any value, so that [`quick_check`] can name the key in every refusal.
    quick_check: Option<toml::Value>,
    tests: Option<Vec<RawTest>>,
    classes: Option<BTreeMap<String, RawClass>>,
    reviewers: Option<Vec<RawReviewer>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTest {
    run: Vec<String>,
    timeout_s: Option<i64>,
    kind: Option<String>,
    evidence: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClass {
    runtime: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReviewer {
    name: String,
    runtime: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
}

/// One `[classes.<name>]` table of the profile, or the keys of a `[[reviewers]]` entry, as
/// written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassOverride {
    pub runtime: Option<String>,
    pub model: Option<String>,
    /// `Some("")` passes no effort to the runtime.
    pub effort: Option<String>,
    /// The path of a Claude Code agent file in the repository; of a reviewer or the worker only.
    pub agent: Option<String>,
}

/// A parsed, checked profile with its defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The name of a lane: one of the repository ([`crate::script::LANES`]) or a built-in.
    pub lane: String,
    /// The most sessions of a build.
    pub max_sessions: u32,
    /// The most CPUs of each test command, session and run of the environment file.
    pub max_cpus: u32,
    pub domain: Option<String>,
    pub env_file: Option<String>,
    pub wait_window_s: u64,
    pub step_timeout_m: u64,
    /// Repository-relative paths the cache-file refusal of implement acceptance leaves
    /// alone ([`cache_path_allowed`]). Empty when not set.
    pub cache_paths_allowed: Vec<String>,
    /// Whether a build merges its verified branch into the target after a pass (D53;
    /// default on, `merge = false` turns it off, `start-build --no-merge` wins).
    pub merge: bool,
    /// Whether the merge runs the full `tests` on a rebased commit before the target moves
    /// (D91; default off).
    pub merge_tests: bool,
    /// The argument list of the repository's quick test command, which the brief of a change
    /// step names; lanefactory does not run it. `None` when not set.
    pub quick_check: Option<Vec<String>>,
    pub tests: Vec<TestEntry>,
    pub classes: BTreeMap<String, ClassOverride>,
    /// The `[[reviewers]]` entries, name and keys, in their order; empty when not set.
    pub reviewers: Vec<(String, ClassOverride)>,
}

const PROFILE_FILE: &str = "profile.toml";

/// `max_sessions` when the profile does not set it.
pub const DEFAULT_MAX_SESSIONS: u32 = 12;

/// `max_cpus` when the profile does not set it.
pub const DEFAULT_MAX_CPUS: u32 = 8;

/// The lane of a build when neither `--lane` nor the profile names one.
pub const DEFAULT_LANE: &str = "feature";

fn int_in(key: &str, v: i64, ok: impl Fn(u64) -> bool, rule: &str) -> Result<u64, ProfileError> {
    match u64::try_from(v) {
        Ok(u) if ok(u) => Ok(u),
        _ => refuse(format!("{PROFILE_FILE}: `{key}` = {v} is out of range ({rule})")),
    }
}

fn no_whitespace(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_whitespace)
}

/// An entry of `cache_paths_allowed`: a repository-relative path (a file, or a folder with
/// or without a trailing `/`) with no empty, `.` or `..` component and no backslash.
fn valid_allowed_path(p: &str) -> bool {
    let body = p.strip_suffix('/').unwrap_or(p);
    !body.is_empty() && !p.contains('\\') && body.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Whether `path` (repository-relative, as git prints it) is exempted by an entry of
/// `allowed`: it equals the entry, or lies inside it as a folder (the entry, without a
/// trailing `/`, followed by `/`). A sibling of an entry is not exempted.
pub fn cache_path_allowed(path: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|entry| {
        let dir = entry.strip_suffix('/').unwrap_or(entry);
        path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The value of `quick_check`, checked: a non-empty list of strings whose first, the program
/// name, is not empty.
fn quick_check(v: toml::Value) -> Result<Vec<String>, ProfileError> {
    let argv: Option<Vec<String>> = match v {
        toml::Value::Array(items) => items.into_iter().map(|i| if let toml::Value::String(s) = i { Some(s) } else { None }).collect(),
        _ => None,
    };
    match argv {
        None => refuse(format!("{PROFILE_FILE}: `quick_check` must be a list of strings, like `run` of `[[tests]]`")),
        Some(a) if a.is_empty() => refuse(format!("{PROFILE_FILE}: `quick_check` must be a non-empty argument list")),
        Some(a) if a[0].is_empty() => refuse(format!("{PROFILE_FILE}: `quick_check[0]` (the program name) must not be empty")),
        Some(a) => Ok(a),
    }
}

/// Whether `s` is a reviewer name: a lower-case letter, then lower-case letters, digits and
/// `-`, at most [`REVIEWER_NAME_MAX`] characters. It names a folder of the step folder.
pub fn valid_reviewer_name(s: &str) -> bool {
    s.len() <= REVIEWER_NAME_MAX
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The keys of the class or reviewer `at` of `file`, checked.
fn class_override(file: &str, at: &str, c: RawClass) -> Result<ClassOverride, ProfileError> {
    if let Some(m) = &c.model
        && !no_whitespace(m)
    {
        return refuse(format!("{file}: `{at}.model` must be non-empty without whitespace"));
    }
    if let Some(r) = &c.runtime
        && r.is_empty()
    {
        return refuse(format!("{file}: `{at}.runtime` must not be empty"));
    }
    if let Some(a) = &c.agent
        && !(a.ends_with(".md") && valid_allowed_path(a))
    {
        return refuse(format!(
            "{file}: `{at}.agent` = \"{a}\" must be the path of an agent file in the repository, for example \".claude/agents/reviewer.md\""
        ));
    }
    Ok(ClassOverride { runtime: c.runtime, model: c.model, effort: c.effort, agent: c.agent })
}

/// The `[[reviewers]]` entries of `file`, checked: one to [`MAX_REVIEWERS`] with unique names.
fn reviewers(file: &str, raw: Vec<RawReviewer>) -> Result<Vec<(String, ClassOverride)>, ProfileError> {
    if raw.is_empty() || raw.len() > MAX_REVIEWERS {
        return refuse(format!("{file}: `reviewers` has {} entries; it takes 1 to {MAX_REVIEWERS}", raw.len()));
    }
    let mut out: Vec<(String, ClassOverride)> = Vec::with_capacity(raw.len());
    for (i, r) in raw.into_iter().enumerate() {
        let name = r.name;
        if !valid_reviewer_name(&name) {
            return refuse(format!(
                "{file}: `reviewers[{i}].name` = \"{name}\" must be a lower-case letter, then lower-case letters, digits or `-`, \
                 at most {REVIEWER_NAME_MAX} characters"
            ));
        }
        if out.iter().any(|(n, _)| *n == name) {
            return refuse(format!("{file}: `reviewers[{i}].name` = \"{name}\" is used twice"));
        }
        let keys = class_override(file, &format!("reviewers[{i}]"), RawClass { runtime: r.runtime, model: r.model, effort: r.effort, agent: r.agent })?;
        out.push((name, keys));
    }
    Ok(out)
}

impl Profile {
    /// Parses and checks the profile bytes: `schema` = 1 required, `lane` the
    /// name of a lane, which `start-build` looks up at the base commit (default
    /// [`DEFAULT_LANE`]), `max_sessions` and `max_cpus` 1 or more,
    /// `cache_paths_allowed` repository-relative paths, `merge` a boolean (default true),
    /// `quick_check` an argument list,
    /// at least one `[[tests]]` entry with a non-empty `run` list and a full entry after every
    /// selected one, the value
    /// rules of each key, class names and keys. The effort words and the
    /// runtime are checked against the adapter by [`Classes::resolve`].
    pub fn parse(bytes: &[u8]) -> Result<Profile, ProfileError> {
        let text = std::str::from_utf8(bytes).map_err(|_| ProfileError(format!("{PROFILE_FILE}: not UTF-8")))?;
        let raw: RawProfile = toml::from_str(text).map_err(|e| toml_error(PROFILE_FILE, text, &e))?;
        match raw.schema {
            None => return refuse(format!("{PROFILE_FILE}: `schema` is required")),
            Some(PROFILE_SCHEMA) => {}
            Some(v) => return refuse(format!("{PROFILE_FILE}: `schema` = {v} is not supported (only 1)")),
        }
        // `lane` is optional: the default is `feature`.
        let lane = match raw.lane {
            None => DEFAULT_LANE.to_string(),
            Some(l) if valid_lane_name(&l) => l,
            Some(l) => {
                return refuse(format!("{PROFILE_FILE}: `lane` = \"{l}\" is not the name of a lane (letters, digits, `_` and `-`)"));
            }
        };
        let max_sessions = match raw.max_sessions {
            None => DEFAULT_MAX_SESSIONS,
            Some(v) => int_in("max_sessions", v, |u| u >= 1 && u <= u32::MAX.into(), "at least 1")? as u32,
        };
        let max_cpus = match raw.max_cpus {
            None => DEFAULT_MAX_CPUS,
            Some(v) => int_in("max_cpus", v, |u| u >= 1 && u <= u32::MAX.into(), "at least 1")? as u32,
        };
        if raw.env_file.as_deref() == Some("") {
            return refuse(format!("{PROFILE_FILE}: `env_file` must not be empty"));
        }
        let wait_window_s = match raw.wait_window_s {
            None => DEFAULT_WAIT_WINDOW_S,
            Some(v) => int_in("wait_window_s", v, |u| u == 0 || WAIT_WINDOW_RANGE.contains(&u), "0 or 30 to 240")?,
        };
        let step_timeout_m = match raw.step_timeout_m {
            None => crate::reducer::step_timeout_m(None),
            Some(v) => int_in("step_timeout_m", v, |u| STEP_TIMEOUT_RANGE.contains(&u), "1 to 1440")?,
        };
        let cache_paths_allowed = raw.cache_paths_allowed.unwrap_or_default();
        for (i, p) in cache_paths_allowed.iter().enumerate() {
            if !valid_allowed_path(p) {
                return refuse(format!(
                    "{PROFILE_FILE}: `cache_paths_allowed[{i}]` = \"{p}\" must be a repository-relative path without empty, `.` or `..` parts"
                ));
            }
        }
        let quick_check = raw.quick_check.map(quick_check).transpose()?;
        let raw_tests = raw.tests.unwrap_or_default();
        if raw_tests.is_empty() {
            return refuse(format!("{PROFILE_FILE}: the [[tests]] list is empty or missing"));
        }
        let mut tests: Vec<TestEntry> = Vec::with_capacity(raw_tests.len());
        for (i, t) in raw_tests.into_iter().enumerate() {
            if t.run.is_empty() {
                return refuse(format!("{PROFILE_FILE}: `tests[{i}].run` must be a non-empty argument list"));
            }
            let timeout_s = match t.timeout_s {
                None => DEFAULT_TEST_TIMEOUT_S,
                Some(v) => int_in(&format!("tests[{i}].timeout_s"), v, |u| u >= 1, "at least 1")?,
            };
            let kind = match t.kind.as_deref() {
                None => TestKind::Generic,
                Some(w) => {
                    TestKind::from_word(w).ok_or_else(|| ProfileError(format!("{PROFILE_FILE}: `tests[{i}].kind` = \"{w}\" is not one of generic, cargo")))?
                }
            };
            let evidence = match t.evidence.as_deref() {
                None | Some("full") => Evidence::Full,
                Some("selected") => Evidence::Selected,
                Some(w) => return refuse(format!("{PROFILE_FILE}: `tests[{i}].evidence` = \"{w}\" is not one of full, selected")),
            };
            if evidence == Evidence::Selected && t.kind.is_some() {
                return refuse(format!("{PROFILE_FILE}: `tests[{i}].kind` is not for an entry with evidence \"selected\", whose command prints a report"));
            }
            tests.push(TestEntry { argv: t.run, timeout_s, kind, evidence });
        }
        if tests.last().is_some_and(|t| t.evidence == Evidence::Selected) {
            let i = tests.len() - 1;
            return refuse(format!("{PROFILE_FILE}: `tests[{i}].evidence` = \"selected\" needs an entry with evidence \"full\" after it"));
        }
        let mut classes = BTreeMap::new();
        for (name, c) in raw.classes.unwrap_or_default() {
            if !CLASS_NAMES.contains(&name.as_str()) {
                return refuse(format!("{PROFILE_FILE}: unknown class `classes.{name}` (known: {})", CLASS_NAMES.join(", ")));
            }
            if c.agent.is_some() && name != WORKER {
                let why = if name == REVIEWER { "write it as a `[[reviewers]]` entry" } else { "`agent` is for `[[reviewers]]` and `[classes.worker]`" };
                return refuse(format!("{PROFILE_FILE}: `classes.{name}.agent`: {why}"));
            }
            let keys = class_override(PROFILE_FILE, &format!("classes.{name}"), c)?;
            classes.insert(name, keys);
        }
        let reviewers = match raw.reviewers {
            None => vec![],
            Some(_) if classes.contains_key(REVIEWER) => {
                return refuse(format!(
                    "{PROFILE_FILE}: `[[reviewers]]` and `[classes.{REVIEWER}]` cannot both be set; give each reviewer its own keys in `[[reviewers]]`"
                ));
            }
            Some(r) => reviewers(PROFILE_FILE, r)?,
        };
        Ok(Profile {
            lane,
            max_sessions,
            max_cpus,
            domain: raw.domain,
            env_file: raw.env_file,
            wait_window_s,
            step_timeout_m,
            cache_paths_allowed,
            merge: raw.merge.unwrap_or(true),
            merge_tests: raw.merge_tests.unwrap_or(false),
            quick_check,
            tests,
            classes,
            reviewers,
        })
    }

    /// The entries that may have an `agent`: where each is in the file, the name of a reviewer
    /// (none for the worker) and its keys. The reviewers in their order, then the worker.
    fn agent_entries(&self) -> Vec<(String, Option<&str>, &ClassOverride)> {
        let reviewers = self.reviewers.iter().enumerate().map(|(i, (name, c))| (format!("reviewers[{i}]"), Some(name.as_str()), c));
        let worker = self.classes.get(WORKER).map(|c| (format!("classes.{WORKER}"), None, c));
        reviewers.chain(worker).collect()
    }

    /// The agent files the profile names, each with the entry that names it first.
    pub fn agent_paths(&self) -> Vec<(String, &str)> {
        let mut out: Vec<(String, &str)> = Vec::new();
        for (at, _, c) in self.agent_entries() {
            if let Some(path) = c.agent.as_deref()
                && !out.iter().any(|(_, p)| *p == path)
            {
                out.push((at, path));
            }
        }
        out
    }
}

/// The refusal of the `agent` of the entry `at` whose file `path` is not in the commit `base`.
pub fn agent_missing(at: &str, path: &str, base: &str, target: &str) -> ProfileError {
    ProfileError(format!("{PROFILE_FILE}: `{at}.agent`: {path} is not in commit {base} of {target}; commit it there"))
}

/// The machine config (`$XDG_CONFIG_HOME/lanefactory/config.toml`, else
/// `$HOME/.config/lanefactory/config.toml`): `env_file` and `[[reviewers]]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MachineConfig {
    /// The file it was read from; `None` when no file exists.
    pub path: Option<PathBuf>,
    pub env_file: Option<String>,
    /// The `[[reviewers]]` entries, under the rules of the profile's; empty when not set.
    /// Only `start-build` uses them ([`with_machine_reviewers`]).
    pub reviewers: Vec<(String, ClassOverride)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMachine {
    env_file: Option<String>,
    reviewers: Option<Vec<RawReviewer>>,
}

impl MachineConfig {
    /// The machine config's path named by the environment: `$XDG_CONFIG_HOME` when it is
    /// absolute, else `$HOME/.config`; `None` when neither is usable.
    pub fn path_from_env(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
        let base = get("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| get("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|h| h.join(".config")))?;
        Some(base.join("lanefactory").join("config.toml"))
    }

    /// Reads the machine config. A missing file means no keys; an unreadable file, bad
    /// TOML, an unknown key or a bad value refuses, whether or not a build uses it.
    pub fn load(get: impl Fn(&str) -> Option<OsString>) -> Result<MachineConfig, ProfileError> {
        match Self::path_from_env(get) {
            Some(p) => Self::load_from(&p),
            None => Ok(MachineConfig::default()),
        }
    }

    /// Reads the machine config at `path` (see [`MachineConfig::load`]).
    pub fn load_from(path: &Path) -> Result<MachineConfig, ProfileError> {
        let name = path.display().to_string();
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MachineConfig::default()),
            Err(e) => return refuse(format!("{name}: {e}")),
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| ProfileError(format!("{name}: not UTF-8")))?;
        let raw: RawMachine = toml::from_str(text).map_err(|e| toml_error(&name, text, &e))?;
        if raw.env_file.as_deref() == Some("") {
            return refuse(format!("{name}: `env_file` must not be empty"));
        }
        let reviewers = match raw.reviewers {
            None => vec![],
            Some(r) => {
                if let Some(i) = r.iter().position(|r| r.agent.is_some()) {
                    return refuse(format!("{name}: `reviewers[{i}].agent` belongs in a repository's profile"));
                }
                reviewers(&name, r)?
            }
        };
        // Resolved here only to check the runtimes and effort words under this file's name.
        for (i, (_, keys)) in reviewers.iter().enumerate() {
            resolve_class(&name, &format!("reviewers[{i}]"), REVIEWER, keys.clone(), &AgentFiles::new())?;
        }
        Ok(MachineConfig { path: Some(path.to_path_buf()), env_file: raw.env_file, reviewers })
    }
}

/// The environment file in force: the machine config's value, else the profile's.
pub fn effective_env_file<'a>(machine: &'a MachineConfig, profile: &'a Profile) -> Option<&'a str> {
    machine.env_file.as_deref().or(profile.env_file.as_deref())
}

/// `s` as a TOML basic string.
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

/// The profile a build freezes when the machine config's reviewers apply to it:
/// the bytes of the repository's `profile` with the machine's entries added at the end under
/// a comment that names their file, and those bytes parsed. `None` when they do not apply:
/// the machine config has none, the profile has `[[reviewers]]` or `[classes.reviewer]`
/// (the repository wins as a whole), or the lane never reviews ([`crate::script::FrozenScript::may_review`]).
pub fn with_machine_reviewers(bytes: &[u8], profile: &Profile, machine: &MachineConfig, may_review: bool) -> Result<Option<(Vec<u8>, Profile)>, ProfileError> {
    let Some(path) = machine.path.as_ref().filter(|_| !machine.reviewers.is_empty()) else { return Ok(None) };
    if !profile.reviewers.is_empty() || profile.classes.contains_key(REVIEWER) || !may_review {
        return Ok(None);
    }
    let path = path.display().to_string();
    let mut out = bytes.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut text = format!("\n# Reviewers from the machine config {} (the profile names none):\n", toml_string(&path));
    for (i, (name, c)) in machine.reviewers.iter().enumerate() {
        text.push_str(if i == 0 { "[[reviewers]]\n" } else { "\n[[reviewers]]\n" });
        for (key, value) in [("name", Some(name)), ("runtime", c.runtime.as_ref()), ("model", c.model.as_ref()), ("effort", c.effort.as_ref())] {
            if let Some(v) = value {
                text.push_str(&format!("{key} = {}\n", toml_string(v)));
            }
        }
    }
    out.extend_from_slice(text.as_bytes());
    // The build reads only the frozen file from here on, so it must hold the same entries.
    match Profile::parse(&out) {
        Ok(p) if p.reviewers == machine.reviewers => Ok(Some((out, p))),
        _ => refuse(format!("{path}: the `[[reviewers]]` entries cannot be added to the build's profile")),
    }
}

/// One resolved class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassSpec {
    pub runtime: RuntimeId,
    /// `None` when neither the profile nor the adapter names one.
    pub model: Option<String>,
    /// `None` passes no effort to the runtime.
    pub effort: Option<String>,
    /// The agent file of a reviewer or the worker. Its model and effort are in the two above;
    /// its text and tools count in the steps of [`crate::launch::agent_of`].
    pub agent: Option<AgentFile>,
}

/// The four classes, adapter defaults overridden key by key by the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classes {
    pub by_name: BTreeMap<String, ClassSpec>,
    /// The reviewers, by name in the profile's order, when there are several: they take the
    /// place of the class `reviewer` in review blocks. Empty with none or one, which is the
    /// class itself.
    pub reviewers: Vec<(String, ClassSpec)>,
}

/// What a session on `class` cannot do without: the tools, any one of which will do, and
/// what for.
fn needed_tools(class: &str) -> &'static [(&'static [&'static str], &'static str)] {
    if class == REVIEWER {
        &[(&["Bash"], "to read the change with git"), (&["Read"], "to read files")]
    } else {
        &[(&["Bash"], "to commit"), (&["Read"], "to read files"), (&["Edit", "Write"], "to change files")]
    }
}

/// The agent file the entry `at` of `file` names for `class`, checked for that use.
fn agent_for(file: &str, at: &str, class: &str, runtime: RuntimeId, path: &str, agents: &AgentFiles) -> Result<AgentFile, ProfileError> {
    if runtime != RuntimeId::ClaudeCode {
        return refuse(format!("{file}: `{at}.agent` needs the runtime {}, not {runtime}", RuntimeId::ClaudeCode));
    }
    let Some(agent) = agents.get(path) else { return refuse(format!("{file}: `{at}.agent`: the build has no copy of {path}")) };
    for (tools, what_for) in needed_tools(class) {
        if !tools.iter().any(|t| agent.tools.contains(t)) {
            let tools = tools.join(" or ");
            return refuse(format!("{file}: `{at}.agent`: {path} leaves a {class} without {tools}, which it needs {what_for}; add {tools} to its `tools`"));
        }
    }
    Ok(agent.clone())
}

/// One class resolved against the adapter its `runtime` names; `at` is where its keys are in
/// `file`. Model and effort are the entry's, else its agent file's, else the adapter's.
fn resolve_class(file: &str, at: &str, class: &str, p: ClassOverride, agents: &AgentFiles) -> Result<ClassSpec, ProfileError> {
    let runtime = match p.runtime {
        None => DEFAULT_RUNTIME,
        Some(r) => RuntimeId::parse(&r).ok_or_else(|| {
            let known: Vec<&str> = RuntimeId::ALL.iter().map(|k| k.as_str()).collect();
            ProfileError(format!("{file}: `{at}.runtime` = \"{r}\" is unknown (known: {})", known.join(", ")))
        })?,
    };
    let adapter = runtime.data();
    let default = adapter.classes.get(class);
    let agent = p.agent.map(|path| agent_for(file, at, class, runtime, &path, agents)).transpose()?;
    let of_agent = |get: fn(&AgentFile) -> &Option<String>| agent.as_ref().and_then(|a| get(a).clone());
    let model = p.model.or_else(|| of_agent(|a| &a.model)).or_else(|| default.and_then(|d| d.model.clone()));
    let effort = match p.effort {
        Some(e) if e.is_empty() => None,
        Some(e) if adapter.efforts.contains(&e) => Some(e),
        Some(e) => {
            return refuse(format!("{file}: `{at}.effort` = \"{e}\" is not one of {} or \"\"", adapter.efforts.join(", ")));
        }
        None => of_agent(|a| &a.effort).or_else(|| default.and_then(|d| d.effort.clone()).filter(|e| !e.is_empty())),
    };
    Ok(ClassSpec { runtime, model, effort, agent })
}

impl Classes {
    /// Resolves every class name against the adapter its `runtime` names (default
    /// [`DEFAULT_RUNTIME`]). Refuses an unknown `runtime` and an effort outside that
    /// adapter's list. A class without a model is refused only at a call that uses it.
    /// `agents` has the files of [`Profile::agent_paths`];
    /// one that leaves its entry without a tool the step needs is refused, and so is one on
    /// another runtime than Claude Code.
    pub fn resolve(profile: &Profile, agents: &AgentFiles) -> Result<Classes, ProfileError> {
        let mut by_name = BTreeMap::new();
        for &name in CLASS_NAMES {
            let p = profile.classes.get(name).cloned().unwrap_or_default();
            by_name.insert(name.to_string(), resolve_class(PROFILE_FILE, &format!("classes.{name}"), name, p, agents)?);
        }
        let mut reviewers = Vec::new();
        for (i, (name, p)) in profile.reviewers.iter().enumerate() {
            reviewers.push((name.clone(), resolve_class(PROFILE_FILE, &format!("reviewers[{i}]"), REVIEWER, p.clone(), agents)?));
        }
        // One reviewer is the class `reviewer` with its keys: nothing names it anywhere.
        if reviewers.len() == 1 {
            by_name.extend(reviewers.pop().map(|(_, spec)| (REVIEWER.to_string(), spec)));
        }
        Ok(Classes { by_name, reviewers })
    }

    /// What `start-build` says of each entry of `profile`, which these classes are of, that
    /// names an agent file: the file and the commit it is read at, what its sessions run with,
    /// what of the file was left out and which of its values the profile replaces.
    pub fn agent_lines(&self, profile: &Profile, base: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (_, reviewer, keys) in profile.agent_entries() {
            let (who, spec) = match reviewer {
                None => (WORKER.to_string(), self.get(WORKER)),
                // One reviewer is the class itself.
                Some(r) => {
                    let own = self.reviewers.iter().find(|(name, _)| name == r).map(|(_, spec)| spec);
                    (format!("{REVIEWER} {r}"), own.or_else(|| self.get(REVIEWER)))
                }
            };
            let Some((spec, a)) = spec.and_then(|s| Some((s, s.agent.as_ref()?))) else { continue };
            let runs_on: Vec<&str> = [&spec.model, &spec.effort].into_iter().flatten().map(String::as_str).collect();
            let commit = base.get(..7).unwrap_or(base);
            let mut line = format!("{who}: agent {} at {commit}, {}, tools {}", a.path, runs_on.join(" "), a.tools.join(" "));
            if !a.left_out.is_empty() {
                line.push_str(&format!("; left out: {}", a.left_out.join(", ")));
            }
            for (key, own, of_file) in [("model", &keys.model, &a.model), ("effort", &keys.effort, &a.effort)] {
                if let (Some(own), Some(of_file)) = (own, of_file)
                    && own != of_file
                {
                    line.push_str(&format!("; the profile's {key} replaces {of_file}"));
                }
            }
            out.push(line);
        }
        out
    }

    pub fn get(&self, name: &str) -> Option<&ClassSpec> {
        self.by_name.get(name)
    }

    /// The definitions of a new build: of every class with a model and of every reviewer,
    /// whatever its lane asks for.
    pub fn definitions_of_all(&self) -> BTreeMap<String, (&str, Option<&ClassSpec>)> {
        let classes = self.by_name.iter().filter(|(_, spec)| spec.model.is_some()).map(|(name, spec)| (name.clone(), (name.as_str(), Some(spec))));
        classes.chain(self.reviewers.iter().map(|(name, spec)| (reviewer_key(name), (REVIEWER, Some(spec))))).collect()
    }

    /// The runtimes a new build needs: of [`Classes::definitions_of_all`], but not of the class
    /// `reviewer` beside several reviewers. The profile cannot set it then, and only a call with
    /// `by="reviewer"` uses it; its runtime is looked up before that call.
    pub fn runtimes_defined(&self) -> BTreeSet<RuntimeId> {
        let all = self.definitions_of_all().into_iter().filter(|(key, _)| self.reviewers.is_empty() || key != REVIEWER);
        all.filter_map(|(_, (_, spec))| spec).map(|c| c.runtime).collect()
    }

    /// The runtimes of one step's sessions: of its `reviewers`, else of its `class`.
    pub fn runtimes_of(&self, class: Option<&str>, reviewers: &[String]) -> BTreeSet<RuntimeId> {
        if reviewers.is_empty() {
            return self.get(class.unwrap_or(WORKER)).map(|c| c.runtime).into_iter().collect();
        }
        self.reviewers.iter().filter(|(name, _)| reviewers.contains(name)).map(|(_, c)| c.runtime).collect()
    }
}

/// The key of a reviewer's definition where the others are named by class.
pub fn reviewer_key(name: &str) -> String {
    format!("{REVIEWER}/{name}")
}

/// Where the runtime executables were found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeLookup {
    /// No environment file: every runtime needed, found on the inherited `PATH` at this
    /// absolute path.
    Found(BTreeMap<RuntimeId, PathBuf>),
    /// An environment file is configured: `setup` looks them up after sourcing it.
    InSetup,
}

/// `start-build`'s runtime check for the runtimes `needed`: with an environment
/// file configured it is left to `setup`; without one each runtime's preflight must pass
/// on the inherited `path`, else the build is refused.
pub fn runtime_check(needed: &BTreeSet<RuntimeId>, env_file_configured: bool, path: Option<&OsStr>) -> Result<RuntimeLookup, ProfileError> {
    if env_file_configured {
        return Ok(RuntimeLookup::InSetup);
    }
    preflight_all(needed, path).map(RuntimeLookup::Found).map_err(ProfileError)
}

/// The preflight of the runtimes `needed` on `path`: each one's executable, or the first
/// failure.
pub fn preflight_all(needed: &BTreeSet<RuntimeId>, path: Option<&OsStr>) -> Result<BTreeMap<RuntimeId, PathBuf>, String> {
    needed.iter().map(|&r| Ok((r, r.preflight(path)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    const MIN: &str = "schema = 1\nlane = \"skeleton\"\n[[tests]]\nrun = [\"cargo\", \"test\"]\n";

    fn err(text: &str) -> String {
        Profile::parse(text.as_bytes()).unwrap_err().0
    }

    /// The classes of a profile that names no agent file.
    fn without_agents(p: &Profile) -> Result<Classes, ProfileError> {
        Classes::resolve(p, &AgentFiles::new())
    }

    #[test]
    fn minimal_profile_gets_the_defaults() {
        let p = Profile::parse(MIN.as_bytes()).unwrap();
        assert_eq!(p.lane, "skeleton");
        assert_eq!(p.domain, None);
        assert_eq!(p.env_file, None);
        assert_eq!(p.wait_window_s, 200);
        assert_eq!(p.step_timeout_m, 90);
        assert_eq!(p.tests, vec![TestEntry { argv: vec!["cargo".into(), "test".into()], timeout_s: 600, kind: TestKind::Generic, evidence: Evidence::Full }]);
        assert!(p.classes.is_empty());
        assert!(p.cache_paths_allowed.is_empty());
        assert!(p.merge, "D53: merge is on by default");
    }

    #[test]
    fn merge_is_a_boolean() {
        assert!(!Profile::parse(format!("merge = false\n{MIN}").as_bytes()).unwrap().merge);
        assert!(Profile::parse(format!("merge = true\n{MIN}").as_bytes()).unwrap().merge);
        assert!(err(&format!("merge = \"no\"\n{MIN}")).contains("(line 1)"));
    }

    #[test]
    fn merge_tests_is_a_boolean_that_is_off_by_default() {
        let of = |line: &str| Profile::parse(format!("{line}{MIN}").as_bytes()).unwrap().merge_tests;
        assert!(!of("") && !of("merge_tests = false\n") && of("merge_tests = true\n"));
        for bad in ["\"yes\"", "1"] {
            let e = err(&format!("merge_tests = {bad}\n{MIN}"));
            assert!(e.contains("profile.toml") && e.contains("(line 1)") && !e.contains('\n'), "{e}");
        }
    }

    #[test]
    fn every_key() {
        let text = r#"
schema = 1
lane = "skeleton"
domain = "api"
env_file = ".lanefactory/env.sh"
wait_window_s = 30
step_timeout_m = 1440
max_sessions = 30

[[tests]]
run = ["cargo", "test", "--quiet"]
timeout_s = 1

[[tests]]
run = ["make", "lint"]
kind = "cargo"

[classes.worker]
runtime = "claude-code"
model = "sonnet"
effort = "high"

[classes.reviewer]
effort = ""
"#;
        let p = Profile::parse(text.as_bytes()).unwrap();
        assert_eq!(p.domain.as_deref(), Some("api"));
        assert_eq!(p.env_file.as_deref(), Some(".lanefactory/env.sh"));
        assert_eq!((p.wait_window_s, p.step_timeout_m, p.max_sessions), (30, 1440, 30));
        assert_eq!(Profile::parse(MIN.as_bytes()).unwrap().max_sessions, 12, "the default");
        assert_eq!(p.tests.len(), 2);
        assert_eq!(p.tests[0].timeout_s, 1);
        assert_eq!(p.tests[1].timeout_s, 600);
        assert_eq!((p.tests[0].kind, p.tests[1].kind), (TestKind::Generic, TestKind::Cargo));
        let w = &p.classes["worker"];
        assert_eq!(w.model.as_deref(), Some("sonnet"));
        assert_eq!(w.effort.as_deref(), Some("high"));
        assert_eq!(p.classes["reviewer"].effort.as_deref(), Some(""));
        // wait_window_s 0 turns the cap off; 240 is the upper bound.
        for ok in ["wait_window_s = 0", "wait_window_s = 240", "step_timeout_m = 1"] {
            Profile::parse(format!("{ok}\n{MIN}").as_bytes()).unwrap();
        }
    }

    #[test]
    fn max_cpus_is_a_whole_number_of_1_or_more() {
        let of = |line: &str| Profile::parse(format!("{line}\n{MIN}").as_bytes());
        assert_eq!(of("").unwrap().max_cpus, 8, "the default, also of an older profile");
        for n in [1, 8, 100_000] {
            assert_eq!(of(&format!("max_cpus = {n}")).unwrap().max_cpus, n);
        }
        for bad in ["0", "-1", "4294967296"] {
            let e = of(&format!("max_cpus = {bad}")).unwrap_err().to_string();
            assert!(e.contains(&format!("`max_cpus` = {bad} is out of range")), "{e}");
        }
        for bad in ["2.5", "\"3\"", "true", "[4]"] {
            let e = of(&format!("max_cpus = {bad}")).unwrap_err().to_string();
            assert!(e.contains("line 1"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_selected_entry_needs_a_full_one_after_it() {
        let entries = |words: &[&str]| {
            let of = |w: &&str| if w.is_empty() { "[[tests]]\nrun = [\"t\"]\n".into() } else { format!("[[tests]]\nrun = [\"t\"]\nevidence = \"{w}\"\n") };
            format!("schema = 1\nquick_check = [\"q\"]\n{}", words.iter().map(of).collect::<String>())
        };
        let read = |words: &[&str]| -> Vec<Evidence> { Profile::parse(entries(words).as_bytes()).unwrap().tests.iter().map(|t| t.evidence).collect() };
        assert_eq!(read(&["", "full"]), [Evidence::Full, Evidence::Full]);
        assert_eq!(read(&["selected", "selected", ""]), [Evidence::Selected, Evidence::Selected, Evidence::Full]);
        for (words, says) in [
            (&["some", ""][..], "`tests[0].evidence` = \"some\" is not one of full, selected"),
            (&["selected"], "`tests[0].evidence` = \"selected\" needs an entry with evidence \"full\" after it"),
            (&["", "selected"], "`tests[1].evidence` = \"selected\" needs"),
        ] {
            assert!(err(&entries(words)).contains(says), "{}", err(&entries(words)));
        }
        let kind = entries(&["selected", ""]).replacen("evidence", "kind = \"generic\"\nevidence", 1);
        assert!(err(&kind).contains("`tests[0].kind` is not for an entry with evidence \"selected\""), "{}", err(&kind));
    }

    #[test]
    fn refusals_name_the_key() {
        assert!(err(&format!("{MIN}bogus = 1\n")).contains("bogus"));
        assert!(err(&format!("{MIN}[classes.worker]\nmodle = \"x\"\n")).contains("modle"));
        assert!(err(&MIN.replace("run =", "timeout = 3\nrun =")).contains("timeout"));
        assert!(err(&format!("{MIN}[classes.boss]\nmodel = \"x\"\n")).contains("classes.boss"));
        assert!(err(&MIN.replace("schema = 1", "schema = 2")).contains("`schema` = 2"));
        assert!(err(&MIN.replace("schema = 1\n", "")).contains("`schema` is required"));
        // `lane` is optional from M2 task 5 on: the default is `feature`.
        assert_eq!(Profile::parse(MIN.replace("lane = \"skeleton\"\n", "").as_bytes()).unwrap().lane, DEFAULT_LANE);
        assert_eq!(DEFAULT_LANE, "feature");
        // Any name can be a lane of the repository; what is none refuses.
        assert_eq!(Profile::parse(MIN.replace("skeleton", "full").as_bytes()).unwrap().lane, "full");
        for bad in ["", "a/b", "../a", "a.py", "-a", "a b"] {
            assert!(err(&MIN.replace("skeleton", bad)).contains("is not the name of a lane"), "{bad:?}");
        }
        for bad in ["max_sessions = 0", "max_sessions = -1", "max_sessions = \"3\""] {
            assert!(err(&format!("{bad}\n{MIN}")).contains(if bad.contains('"') { "line 1" } else { "max_sessions" }), "{bad}");
        }
        assert!(err(&format!("{MIN}kind = \"tap\"\n")).contains("tests[0].kind"), "there is no TAP kind");
        assert!(err("schema = 1\nlane = \"skeleton\"\n").contains("[[tests]]"));
        assert!(err("schema = 1\nlane = \"skeleton\"\ntests = []\n").contains("[[tests]]"));
        assert!(err(&MIN.replace("[\"cargo\", \"test\"]", "[]")).contains("tests[0].run"));
        assert!(err(&format!("{MIN}timeout_s = 0\n")).contains("tests[0].timeout_s"));
        for bad in ["wait_window_s = 29", "wait_window_s = 241", "wait_window_s = -1"] {
            assert!(err(&format!("{bad}\n{MIN}")).contains("wait_window_s"), "{bad}");
        }
        for bad in ["step_timeout_m = 0", "step_timeout_m = 1441"] {
            assert!(err(&format!("{bad}\n{MIN}")).contains("step_timeout_m"), "{bad}");
        }
        assert!(err(&format!("env_file = \"\"\n{MIN}")).contains("env_file"));
        assert!(err(&format!("{MIN}[classes.worker]\nmodel = \"a b\"\n")).contains("classes.worker.model"));
        assert!(err(&format!("{MIN}[classes.worker]\nmodel = \"\"\n")).contains("classes.worker.model"));
        let toml = err("schema = 1\nlane = \n");
        assert!(toml.starts_with("profile.toml:") && toml.contains("line 2"), "{toml}");
        assert!(!toml.contains('\n'));
        assert!(Profile::parse(b"\xff").unwrap_err().0.contains("UTF-8"));
    }

    #[test]
    fn quick_check_is_an_argument_list() {
        let of = |line: &str| Profile::parse(format!("{line}\n{MIN}").as_bytes()).unwrap().quick_check;
        assert_eq!(of(""), None);
        let want = ["python3", ".lanefactory/select-tests.py"].map(String::from).to_vec();
        assert_eq!(of("quick_check = [\"python3\", \".lanefactory/select-tests.py\"]"), Some(want));
        assert_eq!(of("quick_check = [\"t\", \"\"]"), Some(vec!["t".into(), "".into()]), "a later argument may be empty");
        for (bad, rule) in [
            ("[]", "`quick_check` must be a non-empty argument list"),
            ("[\"\"]", "`quick_check[0]` (the program name) must not be empty"),
            ("[\"\", \"a\"]", "`quick_check[0]` (the program name) must not be empty"),
            ("\"make quick\"", "`quick_check` must be a list of strings"),
            ("3", "`quick_check` must be a list of strings"),
            ("true", "`quick_check` must be a list of strings"),
            ("{ run = [\"a\"] }", "`quick_check` must be a list of strings"),
            ("[\"a\", 1]", "`quick_check` must be a list of strings"),
            ("[[\"a\"]]", "`quick_check` must be a list of strings"),
        ] {
            let e = err(&format!("quick_check = {bad}\n{MIN}"));
            assert!(e.starts_with("profile.toml: ") && e.contains(rule), "{bad}: {e}");
        }
    }

    #[test]
    fn classes_merge_adapter_defaults_key_by_key() {
        let p = Profile::parse(MIN.as_bytes()).unwrap();
        let c = without_agents(&p).unwrap();
        let w = c.get("worker").unwrap();
        assert_eq!((w.model.as_deref(), w.effort.as_deref()), (Some("opus"), Some("medium")));
        assert_eq!(c.get("author").unwrap().model.as_deref(), Some("fable"));
        let s = c.get("scout").unwrap();
        assert_eq!((s.model.as_deref(), s.effort.as_deref()), (Some("haiku"), Some("low")));
        let r = c.get("reviewer").unwrap();
        assert_eq!((r.model.as_deref(), r.effort.as_deref()), (Some("fable"), Some("medium")), "the author's effort");
        assert_eq!(c.by_name.len(), 4);

        let p = Profile::parse(format!("{MIN}[classes.author]\neffort = \"high\"\n[classes.worker]\neffort = \"\"\nmodel = \"sonnet\"\n").as_bytes()).unwrap();
        let c = without_agents(&p).unwrap();
        let au = c.get("author").unwrap();
        assert_eq!((au.model.as_deref(), au.effort.as_deref()), (Some("fable"), Some("high")));
        let w = c.get("worker").unwrap();
        assert_eq!((w.model.as_deref(), w.effort.as_deref()), (Some("sonnet"), None));
    }

    #[test]
    fn lane_values_are_kept_as_they_are() {
        let lane_of = |name: &str| Profile::parse(MIN.replace("skeleton", name).as_bytes()).unwrap().lane;
        assert_eq!(lane_of("skeleton"), "skeleton");
        assert_eq!(lane_of("direct"), "direct");
        assert_eq!(lane_of("feature"), "feature");
    }

    #[test]
    fn cache_paths_allowed_entries_and_matching() {
        let p = Profile::parse(format!("cache_paths_allowed = [\"tests/fixtures/pyc/\", \"data/a.pyc\"]\n{MIN}").as_bytes()).unwrap();
        assert_eq!(p.cache_paths_allowed, ["tests/fixtures/pyc/", "data/a.pyc"]);
        let allowed = &p.cache_paths_allowed;
        for path in ["tests/fixtures/pyc/x.pyc", "tests/fixtures/pyc/__pycache__/y.pyc", "data/a.pyc"] {
            assert!(cache_path_allowed(path, allowed), "{path}");
        }
        // Siblings and look-alikes are not exempted.
        for path in ["tests/fixtures/pycx/x.pyc", "tests/fixtures/x.pyc", "data/b.pyc", "data/a.pyc2", "x/data/a.pyc"] {
            assert!(!cache_path_allowed(path, allowed), "{path}");
        }
        assert!(cache_path_allowed("a/b/c.pyc", &["a/b".to_string()]));
        assert!(!cache_path_allowed("a/b/c.pyc", &[]));
        for bad in ["\"\"", "\"/abs\"", "\"a//b\"", "\"../a\"", "\"a/./b\"", "\"a\\\\b\"", "\"/\""] {
            let e = err(&format!("cache_paths_allowed = [{bad}]\n{MIN}"));
            assert!(e.contains("cache_paths_allowed[0]"), "{bad}: {e}");
        }
        assert!(err(&format!("cache_paths_allowed = \"a\"\n{MIN}")).contains("(line 1)"), "a list, not a string");
    }

    #[test]
    fn class_refusals() {
        let resolve = |extra: &str| without_agents(&Profile::parse(format!("{MIN}{extra}").as_bytes()).unwrap());
        let e = resolve("[classes.worker]\nruntime = \"gemini\"\n").unwrap_err().0;
        assert_eq!(e, "profile.toml: `classes.worker.runtime` = \"gemini\" is unknown (known: claude-code, codex)");
        let e = resolve("[classes.worker]\nruntime = \"codex\"\neffort = \"ultra\"\n").unwrap_err().0;
        assert_eq!(e, "profile.toml: `classes.worker.effort` = \"ultra\" is not one of low, medium, high, xhigh, max or \"\"");
        let e = resolve("[classes.scout]\neffort = \"extreme\"\n").unwrap_err().0;
        assert!(e.contains("classes.scout.effort") && e.contains("extreme"), "{e}");
    }

    #[test]
    fn codex_classes_get_that_adapters_defaults() {
        let resolve = |extra: &str| without_agents(&Profile::parse(format!("{MIN}{extra}").as_bytes()).unwrap()).unwrap();
        let all: String = CLASS_NAMES.iter().map(|c| format!("[classes.{c}]\nruntime = \"codex\"\n")).collect();
        let c = resolve(&all);
        for (class, model, effort) in [
            ("worker", "gpt-6.3-astra", "medium"),
            ("reviewer", "gpt-6.3-astra", "medium"),
            ("author", "gpt-6.3-astra", "high"),
            ("scout", "gpt-6-luna", "low"),
        ] {
            let want = ClassSpec { runtime: RuntimeId::Codex, model: Some(model.into()), effort: Some(effort.into()), agent: None };
            assert_eq!(c.by_name[class], want, "{class}");
        }
        // One class on Codex with its own model and effort; the others stay as they were.
        let c = resolve("[classes.reviewer]\nruntime = \"codex\"\nmodel = \"m\"\neffort = \"max\"\n");
        assert_eq!(c.by_name["reviewer"], ClassSpec { runtime: RuntimeId::Codex, model: Some("m".into()), effort: Some("max".into()), agent: None });
        assert_eq!(c.by_name["worker"], resolve("").by_name["worker"]);
    }

    #[test]
    fn reviewers_resolve_against_their_runtimes_and_each_have_a_definition() {
        let parse = |extra: &str| Profile::parse(format!("{MIN}{extra}").as_bytes()).unwrap();
        let resolve = |extra: &str| without_agents(&parse(extra)).unwrap();
        let two = "[[reviewers]]\nname = \"a\"\n[[reviewers]]\nname = \"b-2\"\nruntime = \"codex\"\neffort = \"max\"\n";
        assert_eq!(parse("").reviewers, []);
        let c = resolve(two);
        let spec = |runtime, model: &str, effort: &str| ClassSpec { runtime, model: Some(model.into()), effort: Some(effort.into()), agent: None };
        let want = [("a".to_string(), spec(RuntimeId::ClaudeCode, "fable", "medium")), ("b-2".to_string(), spec(RuntimeId::Codex, "gpt-6.3-astra", "max"))];
        assert_eq!(c.reviewers, want);
        let keys: Vec<_> = c.definitions_of_all().into_keys().collect();
        assert_eq!(keys, ["author", "reviewer", "reviewer/a", "reviewer/b-2", "scout", "worker"]);
        // The runtimes of one step: of its class, or of the reviewers it names.
        assert_eq!(c.runtimes_of(Some("reviewer"), &["a".into(), "b-2".into()]), BTreeSet::from([RuntimeId::ClaudeCode, RuntimeId::Codex]));
        assert_eq!(c.runtimes_of(None, &["b-2".into()]), BTreeSet::from([RuntimeId::Codex]));
        assert_eq!(c.runtimes_of(None, &[]), BTreeSet::from([RuntimeId::ClaudeCode]));

        // One entry is the class `reviewer` with those keys.
        let one = resolve("[[reviewers]]\nname = \"x\"\nruntime = \"codex\"\n");
        assert_eq!(one, resolve("[classes.reviewer]\nruntime = \"codex\"\n"));
    }

    #[test]
    fn reviewer_refusals() {
        let entry = |name: &str| format!("[[reviewers]]\nname = \"{name}\"\n");
        let e = |extra: &str| err(&format!("{MIN}{extra}"));
        assert!(e(&(entry("a") + &entry("a"))).contains("`reviewers[1].name` = \"a\" is used twice"));
        assert!(e(&(entry("a") + &entry("b") + &entry("c"))).contains("`reviewers` has 3 entries; it takes 1 to 2"));
        assert!(err(&format!("reviewers = []\n{MIN}")).contains("`reviewers` has 0 entries"));
        for bad in ["", "A", "1a", "a b", "a/b", "..", "-a", "a_b", &"a".repeat(REVIEWER_NAME_MAX + 1)] {
            assert!(e(&entry(bad)).contains("`reviewers[0].name`"), "{bad}");
        }
        assert!(valid_reviewer_name(&"a".repeat(REVIEWER_NAME_MAX)));
        assert!(e("[[reviewers]]\nruntime = \"codex\"\n").contains("name"));
        assert!(e(&(entry("a") + "colour = \"x\"\n")).contains("colour"));
        assert!(e(&(entry("a") + "model = \"\"\n")).contains("`reviewers[0].model`"));
        let both = e(&(entry("a") + "[classes.reviewer]\nmodel = \"m\"\n"));
        assert!(both.contains("`[[reviewers]]` and `[classes.reviewer]` cannot both be set"), "{both}");
        let resolve = |extra: String| without_agents(&Profile::parse(format!("{MIN}{extra}").as_bytes()).unwrap()).unwrap_err().0;
        assert!(resolve(entry("a") + &entry("b") + "runtime = \"gemini\"\n").contains("`reviewers[1].runtime` = \"gemini\" is unknown"));
        assert!(resolve(entry("a") + "effort = \"extreme\"\n").contains("`reviewers[0].effort`"));
    }

    #[test]
    fn the_agent_key_and_where_it_may_stand() {
        let e = |extra: &str| err(&format!("{MIN}{extra}"));
        let two = |keys: &str| format!("[[reviewers]]\nname = \"a\"\n[[reviewers]]\nname = \"b\"\n{keys}");
        for bad in ["reviewer", "", "/a.md", "../a.md", "a//b.md", "./a.md", "a.md/", "~/.claude/agents/"] {
            let want =
                format!("`reviewers[1].agent` = \"{bad}\" must be the path of an agent file in the repository, for example \".claude/agents/reviewer.md\"");
            assert_eq!(e(&two(&format!("agent = \"{bad}\"\n"))), format!("profile.toml: {want}"));
        }
        assert!(e("[classes.worker]\nagent = \"coder\"\n").starts_with("profile.toml: `classes.worker.agent` = \"coder\" must be"));
        for class in ["author", "scout"] {
            let want = format!("profile.toml: `classes.{class}.agent`: `agent` is for `[[reviewers]]` and `[classes.worker]`");
            assert_eq!(e(&format!("[classes.{class}]\nagent = \"a.md\"\n")), want);
        }
        assert_eq!(e("[classes.reviewer]\nagent = \"a.md\"\n"), "profile.toml: `classes.reviewer.agent`: write it as a `[[reviewers]]` entry");
        let p = Profile::parse(format!("{MIN}{}[classes.worker]\nagent = \"w.md\"\n", two("agent = \"w.md\"\n")).as_bytes()).unwrap();
        assert_eq!(p.agent_paths(), [("reviewers[1]".to_string(), "w.md")], "one file, named by its first entry");
        let tmp = TempDir::new("machine-agent");
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "[[reviewers]]\nname = \"a\"\nagent = \"a.md\"\n").unwrap();
        let want = format!("{}: `reviewers[0].agent` belongs in a repository's profile", cfg.display());
        assert_eq!(MachineConfig::load_from(&cfg).unwrap_err().0, want);
    }

    #[test]
    fn model_and_effort_come_from_the_profile_then_the_agent_file_then_the_class() {
        let base = "0123456789abcdef";
        let run = |keys: &str, fields: &str| {
            let p = Profile::parse(format!("{MIN}[[reviewers]]\nname = \"a\"\nagent = \"a.md\"\n{keys}").as_bytes()).unwrap();
            let file = crate::agentfile::parse("a.md", format!("---\nname: a\ndescription: d\n{fields}---\nx\n").as_bytes()).unwrap();
            let c = Classes::resolve(&p, &AgentFiles::from([("a.md".into(), file)]))?;
            let lines = c.agent_lines(&p, base);
            assert_eq!(lines.len(), 1);
            let spec = c.by_name["reviewer"].clone();
            Ok::<_, ProfileError>((spec.model.unwrap(), spec.effort, lines[0].clone()))
        };
        let all = "tools Bash Read Write Edit Glob Grep";
        for (keys, fields, model, effort, line) in [
            ("", "", "fable", Some("medium"), format!("fable medium, {all}")),
            ("", "model: sonnet\neffort: high\n", "sonnet", Some("high"), format!("sonnet high, {all}")),
            ("", "model: inherit\n", "fable", Some("medium"), format!("fable medium, {all}")),
            (
                "model = \"opus\"\neffort = \"\"\n",
                "model: sonnet\neffort: high\ntools: Bash, Read, WebFetch\nmemory: user\n",
                "opus",
                None,
                "opus, tools Bash Read; left out: WebFetch, memory; the profile's model replaces sonnet; the profile's effort replaces high".into(),
            ),
            ("model = \"sonnet\"\n", "model: sonnet\n", "sonnet", Some("medium"), format!("sonnet medium, {all}")),
        ] {
            let want = (model.to_string(), effort.map(str::to_string), format!("reviewer a: agent a.md at 0123456, {line}"));
            assert_eq!(run(keys, fields).unwrap(), want);
        }
        let e = run("runtime = \"codex\"\n", "").unwrap_err().0;
        assert_eq!(e, "profile.toml: `reviewers[0].agent` needs the runtime claude-code, not codex");
    }

    #[test]
    fn an_agent_file_must_leave_the_tools_its_step_needs() {
        let file = |tools: &str| crate::agentfile::parse("a.md", format!("---\nname: a\ndescription: d\ntools: {tools}\n---\nx\n").as_bytes()).unwrap();
        let resolve = |entry: &str, tools: &str| {
            let p = Profile::parse(format!("{MIN}{entry}agent = \"a.md\"\n").as_bytes()).unwrap();
            Classes::resolve(&p, &AgentFiles::from([("a.md".into(), file(tools))])).map(|_| ()).map_err(|e| e.0)
        };
        let (reviewer, worker) = ("[[reviewers]]\nname = \"a\"\n", "[classes.worker]\n");
        for (entry, tools) in [(reviewer, "Bash, Read"), (worker, "Bash, Read, Edit"), (worker, "Bash, Read, Write")] {
            assert_eq!(resolve(entry, tools), Ok(()));
        }
        for (entry, tools, at, class, lacks, what_for) in [
            (reviewer, "Read, Grep", "reviewers[0]", "reviewer", "Bash", "to read the change with git"),
            (reviewer, "[]", "reviewers[0]", "reviewer", "Bash", "to read the change with git"),
            (reviewer, "Bash", "reviewers[0]", "reviewer", "Read", "to read files"),
            (worker, "Read, Edit", "classes.worker", "worker", "Bash", "to commit"),
            (worker, "Bash, Edit", "classes.worker", "worker", "Read", "to read files"),
            (worker, "Bash, Read", "classes.worker", "worker", "Edit or Write", "to change files"),
        ] {
            let want = format!("profile.toml: `{at}.agent`: a.md leaves a {class} without {lacks}, which it needs {what_for}; add {lacks} to its `tools`");
            assert_eq!(resolve(entry, tools), Err(want));
        }
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn machine_config_path_and_keys() {
        assert_eq!(MachineConfig::path_from_env(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])), Some(PathBuf::from("/x/lanefactory/config.toml")));
        assert_eq!(MachineConfig::path_from_env(env(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/h")])), Some(PathBuf::from("/h/.config/lanefactory/config.toml")));
        assert_eq!(MachineConfig::path_from_env(env(&[])), None);
        assert_eq!(MachineConfig::load(env(&[])).unwrap(), MachineConfig::default());

        let tmp = TempDir::new("machine");
        let dir = tmp.path().join("lanefactory");
        std::fs::create_dir_all(&dir).unwrap();
        let xdg = tmp.path().to_str().unwrap().to_string();
        let pairs = [("XDG_CONFIG_HOME", xdg.as_str())];
        // Missing file: no keys.
        assert_eq!(MachineConfig::load(env(&pairs)).unwrap().env_file, None);
        std::fs::write(dir.join("config.toml"), "env_file = \"~/work.env\"\n").unwrap();
        let m = MachineConfig::load(env(&pairs)).unwrap();
        assert_eq!(m.env_file.as_deref(), Some("~/work.env"));
        let p = Profile::parse(format!("env_file = \"p.env\"\n{MIN}").as_bytes()).unwrap();
        assert_eq!(effective_env_file(&m, &p), Some("~/work.env"));
        assert_eq!(effective_env_file(&MachineConfig::default(), &p), Some("p.env"));
        std::fs::write(dir.join("config.toml"), "env_file = \"a\"\nmodel = \"x\"\n").unwrap();
        let e = MachineConfig::load(env(&pairs)).unwrap_err().0;
        assert!(e.contains("model") && e.contains("config.toml"), "{e}");
    }

    #[test]
    fn machine_reviewers_follow_the_profiles_rules_under_their_own_file() {
        let tmp = TempDir::new("machine-reviewers");
        let cfg = tmp.path().join("config.toml");
        let load = |text: &str| {
            std::fs::write(&cfg, text).unwrap();
            MachineConfig::load_from(&cfg)
        };
        let entry = |name: &str| format!("[[reviewers]]\nname = \"{name}\"\n");
        assert_eq!(load("env_file = \"e\"\n").unwrap().reviewers, []);
        let two = entry("a") + "effort = \"\"\n" + &entry("b") + "runtime = \"codex\"\nmodel = \"m\"\neffort = \"max\"\n";
        let m = load(&format!("env_file = \"e\"\n{two}")).unwrap();
        assert_eq!(m.env_file.as_deref(), Some("e"));
        assert_eq!(m.reviewers, Profile::parse(format!("{MIN}{two}").as_bytes()).unwrap().reviewers);
        for (text, want) in [
            ("reviewers = []\n".to_string(), "`reviewers` has 0 entries; it takes 1 to 2"),
            (entry("a") + &entry("b") + &entry("c"), "`reviewers` has 3 entries; it takes 1 to 2"),
            (entry("A"), "`reviewers[0].name` = \"A\""),
            (entry("a") + &entry("a"), "`reviewers[1].name` = \"a\" is used twice"),
            ("[[reviewers]]\nmodel = \"m\"\n".to_string(), "missing field `name`"),
            (entry("a") + "colour = \"x\"\n", "colour"),
            (entry("a") + "model = \"\"\n", "`reviewers[0].model` must be non-empty"),
            (entry("a") + "runtime = \"\"\n", "`reviewers[0].runtime` must not be empty"),
            (entry("a") + &entry("b") + "runtime = \"gemini\"\n", "`reviewers[1].runtime` = \"gemini\" is unknown"),
            (entry("a") + "effort = \"extreme\"\n", "`reviewers[0].effort` = \"extreme\" is not one of"),
        ] {
            let e = load(&text).unwrap_err().0;
            assert!(e.starts_with(&format!("{}: ", cfg.display())) && e.contains(want), "{text}: {e}");
            assert!(!e.contains(PROFILE_FILE) && !e.contains('\n'), "{text}: {e}");
        }
    }

    #[test]
    fn machine_reviewers_are_added_to_the_frozen_profile_when_they_apply() {
        let over = |runtime: Option<&str>, model: Option<&str>, effort: Option<&str>| ClassOverride {
            runtime: runtime.map(str::to_string),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            agent: None,
        };
        let machine = MachineConfig {
            path: Some(PathBuf::from("/x/a\"b\n/config.toml")),
            env_file: Some("machine.env".into()),
            reviewers: vec![("a".into(), over(None, Some("q\"b\\s\u{1}\u{7f}"), Some(""))), ("b".into(), over(Some("codex"), None, None))],
        };
        let freeze = |text: &str, m: &MachineConfig, may_review: bool| {
            with_machine_reviewers(text.as_bytes(), &Profile::parse(text.as_bytes()).unwrap(), m, may_review).unwrap()
        };
        let added = "\n# Reviewers from the machine config \"/x/a\\\"b\\u000A/config.toml\" (the profile names none):\n\
                     [[reviewers]]\nname = \"a\"\nmodel = \"q\\\"b\\\\s\\u0001\\u007F\"\neffort = \"\"\n\n\
                     [[reviewers]]\nname = \"b\"\nruntime = \"codex\"\n";
        let class = format!("{MIN}[classes.worker]\nmodel = \"m\"\n");
        for text in [MIN, MIN.trim_end(), &class] {
            let (bytes, p) = freeze(text, &machine, true).unwrap();
            assert_eq!(String::from_utf8(bytes).unwrap(), format!("{}\n{added}", text.trim_end()));
            // Nothing but the reviewers differs, the environment file neither.
            let own = Profile::parse(text.as_bytes()).unwrap();
            assert_eq!(p, Profile { reviewers: machine.reviewers.clone(), ..own });
        }
        // The repository wins as a whole; a lane without a review and an empty config change nothing.
        for own in ["[[reviewers]]\nname = \"p\"\n", "[classes.reviewer]\neffort = \"low\"\n", "[classes.reviewer]\n"] {
            assert_eq!(freeze(&format!("{MIN}{own}"), &machine, true), None, "{own}");
        }
        assert_eq!(freeze(MIN, &machine, false), None);
        assert_eq!(freeze(MIN, &MachineConfig { reviewers: vec![], ..machine.clone() }, true), None);
        assert_eq!(freeze(MIN, &MachineConfig::default(), true), None);
    }

    fn executable(dir: &Path, name: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Every class with a model and every reviewer counts, whatever the lane calls; a class
    /// without a model does not.
    #[test]
    fn a_new_build_needs_the_runtimes_its_profile_defines() {
        let resolve = |extra: &str| without_agents(&Profile::parse(format!("{MIN}{extra}").as_bytes()).unwrap()).unwrap();
        let both = BTreeSet::from([RuntimeId::ClaudeCode, RuntimeId::Codex]);
        assert_eq!(resolve("").runtimes_defined(), BTreeSet::from([RuntimeId::ClaudeCode]));
        let mut c = resolve("[classes.scout]\nruntime = \"codex\"\n");
        assert_eq!(c.runtimes_defined(), both);
        c.by_name.get_mut("scout").unwrap().model = None;
        assert_eq!(c.runtimes_defined(), BTreeSet::from([RuntimeId::ClaudeCode]));
        assert_eq!(resolve("[[reviewers]]\nname = \"a\"\n[[reviewers]]\nname = \"b\"\nruntime = \"codex\"\n").runtimes_defined(), both);
        let all: String = CLASS_NAMES.iter().map(|c| format!("[classes.{c}]\nruntime = \"codex\"\n")).collect();
        assert_eq!(resolve(&all).runtimes_defined(), BTreeSet::from([RuntimeId::Codex]));
        // The class `reviewer` cannot be set beside `[[reviewers]]`, so its default does not count.
        let mut two: String = ["author", "worker", "scout"].iter().map(|c| format!("[classes.{c}]\nruntime = \"codex\"\n")).collect();
        two.push_str("[[reviewers]]\nname = \"a\"\nruntime = \"codex\"\n[[reviewers]]\nname = \"b\"\nruntime = \"codex\"\n");
        assert_eq!(resolve(&two).runtimes_defined(), BTreeSet::from([RuntimeId::Codex]));
    }

    #[test]
    fn runtime_check_both_branches() {
        let c = without_agents(&Profile::parse(MIN.as_bytes()).unwrap()).unwrap();
        let needed = c.runtimes_defined();
        let tmp = TempDir::new("runtime");
        let empty = tmp.path().join("empty");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        executable(&bin, "claude");
        let path = std::env::join_paths([&empty, &bin]).unwrap();
        assert_eq!(runtime_check(&needed, false, Some(&path)).unwrap(), RuntimeLookup::Found(BTreeMap::from([(RuntimeId::ClaudeCode, bin.join("claude"))])));
        let missing = std::env::join_paths([&empty]).unwrap();
        let e = runtime_check(&needed, false, Some(&missing)).unwrap_err().0;
        assert_eq!(e, "runtime claude not found on PATH");
        assert!(runtime_check(&needed, false, None).is_err());
        // With an environment file the lookup waits for setup, whatever PATH holds.
        assert_eq!(runtime_check(&needed, true, Some(&missing)).unwrap(), RuntimeLookup::InSetup);
    }
}
