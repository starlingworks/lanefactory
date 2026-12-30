//! The event log's envelope and per-kind payloads (contract section 3).
//!
//! One JSON object per line: `{"v":4,"seq":<n>,"ts":"…","kind":"…","data":{…}}`. Payloads
//! are strict: every field is required (absent optional values are `null`, never
//! omitted) and unknown fields are refused. A line is decoded by the decoder of its version,
//! from [`OLDEST_READABLE_VERSION`] to [`LOG_VERSION`]: only version 4 today (M2 contract
//! section 3). A log of version 1 to 3 is refused as written by an older lanefactory, with
//! no decoding.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::runtime::RuntimeId;
use crate::work::{BlockType, RunsAs, Work};

/// The log schema version this binary writes, and the newest it reads.
pub const LOG_VERSION: u64 = 4;
/// The oldest log version this binary reads. Once a version is published it stays when
/// [`LOG_VERSION`] is raised: a published version keeps its decoder (D72).
pub const OLDEST_READABLE_VERSION: u64 = 4;
/// The oldest log version a lanefactory ever wrote; versions from here below
/// [`OLDEST_READABLE_VERSION`] are refused as older, a lower `v` is corruption.
pub const FIRST_LOG_VERSION: u64 = 1;

/// Refuses a `v` outside the readable versions.
pub fn check_version(v: u64) -> Result<(), LineError> {
    if v > LOG_VERSION {
        return Err(LineError::Newer(v));
    }
    if (FIRST_LOG_VERSION..OLDEST_READABLE_VERSION).contains(&v) {
        return Err(LineError::Older(v));
    }
    if v < FIRST_LOG_VERSION {
        return Err(LineError::Corrupt(format!("unknown log version {v}")));
    }
    Ok(())
}

/// Deserialises an `Option` field that must be present (possibly `null`): with
/// `deserialize_with`, serde reports a missing field instead of defaulting to `None`.
pub(crate) fn nullable<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d)
}

macro_rules! word_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

word_enum!(
    /// A build outcome. `done`: a script ended its build without a change.
    Outcome { Pass = "pass", Done = "done", Fail = "fail", Blocked = "blocked", Limit = "limit", Cancelled = "cancelled" }
);
word_enum!(
    /// A step verdict computed by the core.
    Verdict { Ok = "ok", Rejected = "rejected", Failed = "failed", Blocked = "blocked" }
);
word_enum!(
    /// The kind of limit that stopped a build. `no-result`: one call ended without a result
    /// as often as it may.
    LimitKind { Rounds = "rounds", Sessions = "sessions", Time = "time", Usage = "usage", NoResult = "no-result" }
);
word_enum!(
    /// Why a step closed without a result. `spawn-failed`: the runtime could not be
    /// spawned after the retries (D38). `usage-limit`: the session ended at
    /// the account's usage limit. `could-not-run`: a check whose command
    /// is missing, was killed or ran out of time, a session whose brief could not be made, or a
    /// command that could not start or did what only the engine may do.
    InterruptReason {
        NoResult = "no-result",
        Timeout = "timeout",
        DriverStopped = "driver-stopped",
        Cancelled = "cancelled",
        SpawnFailed = "spawn-failed",
        DriverLost = "driver-lost",
        UsageLimit = "usage-limit",
        CouldNotRun = "could-not-run",
    }
);
word_enum!(
    /// Who appended a `step.result`.
    ResultBy { Driver = "driver", Mcp = "mcp" }
);
word_enum!(
    /// Who appended an `outcome.set`.
    OutcomeBy { Driver = "driver", CancelBuild = "cancel-build" }
);
word_enum!(
    /// Why a driver released the build.
    ReleaseReason { Finished = "finished", Interrupted = "interrupted", Error = "error" }
);
word_enum!(
    /// The verification level of a build (`verify` in `outcome.set` and the final line).
    VerifyLevel { Full = "full", None = "none" }
);
word_enum!(
    /// Review status. Of a pass: `ok`, or `none` when no review judged the final commit and
    /// the ending waived it. Else the verdict of the newest review step, `unreviewed` without.
    Review { Unreviewed = "unreviewed", Ok = "ok", Rejected = "rejected", None = "none" }
);
word_enum!(
    /// What an ending asks of the reviews: a pass with `required` needs a review of the final
    /// commit, `none` waives it. A review that rejected that commit refuses either.
    ReviewPolicy { Required = "required", None = "none" }
);
word_enum!(
    /// The severity of a review finding: any `blocking` finding rejects the commit.
    Severity { Blocking = "blocking", Minor = "minor" }
);
word_enum!(
    /// Why a build was reopened: `answer` (a blocked build answered) or `retry` (a
    /// stopped build continued).
    ReopenReason { Answer = "answer", Retry = "retry" }
);
word_enum!(
    /// Why a build stopped without an ending: the script raised, hung or broke the
    /// protocol; it does not fit the calls in the log; a result file changed; the engine
    /// refused what it asked for; something outside the script is broken; too many calls.
    StopCause {
        ScriptError = "script-error",
        ReplayMismatch = "replay-mismatch",
        ChangedFile = "changed-file",
        Refused = "refused",
        Environment = "environment",
        Calls = "calls",
    }
);
word_enum!(
    /// What a gate entry speaks for: the whole suite, or only the tests its command selected. A
    /// gate record is always `full`.
    Evidence { Full = "full", Selected = "selected" }
);
word_enum!(
    /// Result of one gate entry run. `no-answer`: a selected entry reported `partial` or
    /// `unavailable`.
    GateResult { Pass = "pass", Fail = "fail", Error = "error", NoAnswer = "no-answer" }
);
word_enum!(
    /// Reason of a gate entry that did not pass. `report`: the command of a selected entry ended,
    /// but its report cannot be used.
    GateReason {
        Spawn = "spawn",
        Timeout = "timeout",
        Signal = "signal",
        WorktreeChanged = "worktree-changed",
        Exit = "exit",
        Report = "report",
    }
);
word_enum!(
    /// The verdict of the report a selected entry's command writes (`selecting-gate.md`).
    SelectedVerdict { Pass = "pass", Fail = "fail", Partial = "partial", Unavailable = "unavailable" }
);

/// A step named by block and attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRef {
    pub block: String,
    pub attempt: u32,
}

/// The name of the one repository a build accepts.
pub const MAIN_REPO: &str = "main";

/// The state of the work: the commit of every repository of the build, by repository name.
/// Written as a JSON object, `{"main":"<commit>"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot(BTreeMap<String, String>);

impl Snapshot {
    /// The snapshot of a build of the one repository [`MAIN_REPO`].
    pub fn of_only_repo(commit: &str) -> Snapshot {
        Snapshot(BTreeMap::from([(MAIN_REPO.to_string(), commit.to_string())]))
    }

    /// The commit of the one repository. The fold accepts only snapshots that name exactly
    /// the build's repositories, so every snapshot of a folded log has it.
    pub fn only_commit(&self) -> &str {
        &self.0[MAIN_REPO]
    }

    /// The commit of the repository `name`.
    pub fn commit_of(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    /// The repository names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

impl std::fmt::Display for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

/// One repository of a build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoEntry {
    /// The name snapshots, gate entries and merge events use; [`MAIN_REPO`].
    pub name: String,
    /// The repository path (its git common directory).
    pub repo: String,
    pub root_commit: String,
    pub target: String,
    pub base: String,
    /// The build branch.
    pub branch: String,
    pub profile_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildCreated {
    pub id: String,
    pub lane: String,
    pub lane_hash: String,
    /// The repositories of the build; the fold accepts exactly one, named [`MAIN_REPO`].
    pub repos: Vec<RepoEntry>,
    pub state_root: String,
    pub goal_sha256: String,
    /// The lanefactory that created the build ([`crate::BUILD`]); a bare version in older logs.
    pub tool: String,
    /// Whether the build merges its verified branch into the target after a pass (M2.1
    /// verdicts, merge mechanics step 1): frozen here, so every resume uses it. Written
    /// only when true; absent (merge off) reads as false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub merge: bool,
    /// Whether that merge runs the full tests on a rebased commit first (D91), and the log so
    /// needs their record: frozen here. Written only when true; absent reads as false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub merge_tests: bool,
    /// Whether the lane has a change reviewed before the full tests run on it (D92): set at the
    /// start of a build whose profile has `quick_check`, and frozen here, so every resume
    /// keeps the order. Written only when true; absent reads as false, the tests first.
    #[serde(default, skip_serializing_if = "is_false")]
    pub review_first: bool,
    /// The `--review-brief` text (D67): frozen here, so every resume uses it. Written only
    /// when given; absent (no brief) reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_brief: Option<String>,
    /// The lane script: `lane` is then the file name, or the name of a built-in lane, and
    /// `lane_hash` that of the build's copy ([`crate::script::folder_hash`]). Absent only in the
    /// log of an older lanefactory's build with a TOML lane, which this version shows and
    /// neither continues nor cancels.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "script_object")]
    pub script: Option<ScriptFile>,
    /// The most sessions the build may use, until a `reopened` names another number.
    /// Without it the build has no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
    /// `start-build --arg`, by key: what the script sees as `lane.args`. Written only when
    /// there are any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub args: BTreeMap<String, String>,
    /// The agent files the profile names (`docs/agent-files.md`), one entry per file: the
    /// build uses its own copies of them. Written only when there are any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentCopy>,
}

/// An agent file as it was at the base commit, kept in the build folder
/// ([`crate::layout::BuildPaths::agent`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCopy {
    /// Its path in the repository.
    pub path: String,
    pub sha256: String,
    /// The fields and tool entries that do not count in a build.
    pub left_out: Vec<String>,
}

/// Reads a `script` that is there: a JSON object and nothing else. Serde alone would take
/// `null` for an absent one, and an array for the fields in order.
fn script_object<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ScriptFile>, D::Error> {
    let fields = Map::deserialize(d)?;
    serde_json::from_value(Value::Object(fields)).map(Some).map_err(serde::de::Error::custom)
}

/// The script a build was created with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptFile {
    /// The lane file in the build's copy, relative to the build folder.
    pub file: String,
    /// The version of the helper's API.
    pub api: u64,
}

impl ScriptFile {
    /// The file's name in the lane's folder.
    pub fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }
}

impl BuildCreated {
    /// The one repository of the build, for code that does Git work in the one worktree.
    /// Valid on a `build.created` the fold accepted (it refuses any other count).
    pub fn only_repo(&self) -> &RepoEntry {
        &self.repos[0]
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverStarted {
    pub pid: u32,
    pub started: String,
    pub host: String,
    /// The driver's argument list.
    pub command: Vec<String>,
    /// The driver's lanefactory ([`crate::BUILD`]). Written only when it is another one than
    /// `build.created` names; absent reads as the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverReleased {
    pub pid: u32,
    pub reason: ReleaseReason,
}

/// The ending the build was admitted to, on the `step.opened` of the record step: from here
/// on the build finishes with it, whatever happens to the record step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmittedEnding {
    pub outcome: Outcome,
    pub origin: Origin,
    #[serde(deserialize_with = "nullable")]
    pub limit_kind: Option<LimitKind>,
    #[serde(deserialize_with = "nullable")]
    pub question: Option<String>,
    pub review_policy: ReviewPolicy,
    /// `finish(merge=False)`: a pass is not merged, whatever the build says. Written only when
    /// false.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub merge: bool,
    /// `finish(report=)`, for the handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<serde_json::Value>,
    /// `done(summary)`; on the outcome `done`, and written only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepOpened {
    pub n: u32,
    /// The label of the call.
    pub block: String,
    #[serde(rename = "type")]
    pub kind: BlockType,
    /// What the step does.
    pub op: Work,
    /// The count of opens of the label.
    pub attempt: u32,
    /// Which call of the label this is: a later call with the same label is no retry.
    #[serde(rename = "use")]
    pub use_n: u32,
    /// Which try of that call.
    #[serde(rename = "try")]
    pub try_n: u32,
    /// The SHA-256 of the call's arguments, `call.json` in the step folder.
    pub args_sha256: String,
    pub token: String,
    /// The step folder, relative to the build folder: `steps/<nn>-<block>-a<attempt>`.
    pub dir: String,
    pub runs_as: RunsAs,
    #[serde(deserialize_with = "nullable")]
    pub repair_of: Option<StepRef>,
    /// The names of the reviewers of a review step with several, in the profile's order.
    /// Written only then; absent reads as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    /// The admitted ending; on a record step, and written only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<AdmittedEnding>,
    /// Where the script asks for the call, `file:line` in the lane's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStarted {
    pub block: String,
    pub attempt: u32,
    pub pid: u32,
    pub pgid: u32,
    pub started: String,
    pub prefix_hash: String,
    pub definition: String,
    pub runtime: RuntimeId,
    pub model: String,
    /// `None` when no effort was passed to the runtime.
    #[serde(deserialize_with = "nullable")]
    pub effort: Option<String>,
    /// The reviewer this session is, in a step opened with `reviewers`; written only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// The path of the agent file whose text is in the session's brief; written only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// One per message id; for Codex one per turn, with the message id
/// `<thread id>:turn-<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub block: String,
    pub attempt: u32,
    pub session_id: String,
    pub message_id: String,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// As in `session.started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
}

/// The accepted review of one reviewer of a step opened with `reviewers`. It does not close
/// the step: the driver joins the reviews into the step's one `step.result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRecorded {
    pub block: String,
    pub attempt: u32,
    pub reviewer: String,
    /// The reviewed snapshot: the head.
    pub snapshot: Snapshot,
    /// `ok`, `rejected` or `failed`; the first two follow from `findings`.
    pub verdict: Verdict,
    pub summary: String,
    pub findings: Vec<Finding>,
    /// Path of the reviewer's `result.json`, relative to the build folder.
    pub result: String,
    /// The SHA-256 of the bytes the MCP server wrote there.
    pub result_sha256: String,
}

impl ReviewRecorded {
    /// The reviewer's `result.json` as it was accepted.
    pub fn file(&self) -> ResultFile {
        ResultFile { path: self.result.clone(), sha256: self.result_sha256.clone() }
    }
}

/// What the command of a selected entry reported. All null: its answer was not looked at (it
/// could not start, was stopped or killed, or changed the worktree).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedRun {
    #[serde(deserialize_with = "nullable")]
    pub verdict: Option<SelectedVerdict>,
    /// How many tests ran, when the report says so.
    #[serde(deserialize_with = "nullable")]
    pub tests: Option<u64>,
    /// The report's summary on one line, cut at 300 characters.
    #[serde(deserialize_with = "nullable")]
    pub summary: Option<String>,
    /// Why the report cannot be used, on one line.
    #[serde(deserialize_with = "nullable")]
    pub problem: Option<String>,
}

/// One gate entry run (contract section 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateEntry {
    pub gate: String,
    pub index: u32,
    /// The name of the repository the entry ran in.
    pub repo: String,
    pub argv: Vec<String>,
    pub result: GateResult,
    #[serde(deserialize_with = "nullable")]
    pub exit: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    pub signal: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<GateReason>,
    pub duration_ms: u64,
    /// The merged output file, relative to the build folder.
    pub out: String,
    pub evidence: Evidence,
    /// The failure digest written from `out` (`gates/<i>-<gate>.digest.md`), relative to
    /// the build folder; null when none was written.
    #[serde(deserialize_with = "nullable")]
    pub digest: Option<String>,
    /// Only on an entry with evidence `selected`, and always there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<SelectedRun>,
}

impl GateEntry {
    pub fn is_selected(&self) -> bool {
        self.evidence == Evidence::Selected
    }

    /// `verdict` or `no result (<reason>)` of a selected entry.
    pub fn selected_answer(&self) -> String {
        match (self.selected.as_ref().and_then(|s| s.verdict), self.reason) {
            (Some(v), _) => v.to_string(),
            (None, Some(r)) => format!("no result ({r})"),
            (None, None) => "no result".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyRecorded {
    pub block: String,
    pub attempt: u32,
    pub snapshot: Snapshot,
    #[serde(deserialize_with = "nullable")]
    pub contract: Option<String>,
    pub evidence: Evidence,
    pub verdict: Verdict,
    pub gates: Vec<GateEntry>,
}

/// The gate entry that decided a check step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRef {
    pub gate: String,
    pub index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupDetail {
    /// Repository name to the path of its worktree; empty when setup failed.
    pub worktrees: BTreeMap<String, String>,
    /// Model class to definition snapshot key; with several reviewers `reviewer/<name>` for
    /// each of them.
    pub definitions: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeDetail {
    pub summary: String,
    #[serde(deserialize_with = "nullable")]
    pub question: Option<String>,
    /// Path of `result.json`, relative to the build folder.
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckDetail {
    #[serde(deserialize_with = "nullable")]
    pub gate: Option<GateRef>,
    /// The check that passed this commit before, when this step ran no command; written only
    /// then. The commit tested is its `snapshot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<CheckEvidence>,
}

/// The step whose `verify.recorded` passed `snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckEvidence {
    pub block: String,
    pub attempt: u32,
    pub snapshot: Snapshot,
}

/// The result of a design step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignDetail {
    pub summary: String,
    #[serde(deserialize_with = "nullable")]
    pub question: Option<String>,
    /// Path of `result.json`, relative to the build folder.
    pub result: String,
}

/// The result of an `author` step. Its data, when it gave any, is a file of the step
/// ([`crate::layout::DATA`]) that `files` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorDetail {
    pub summary: String,
    #[serde(deserialize_with = "nullable")]
    pub question: Option<String>,
    /// Path of `result.json`, relative to the build folder.
    pub result: String,
}

/// One review finding, as the reviewer gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub severity: Severity,
    pub text: String,
    /// `file:line` or another location; null when none was given.
    #[serde(rename = "where", deserialize_with = "nullable")]
    pub location: Option<String>,
    /// Who reported it, in the joined result of a step with several reviewers; written only
    /// then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
}

/// The numbers of blocking and minor findings.
pub fn finding_counts(findings: &[Finding]) -> (u32, u32) {
    let blocking = findings.iter().filter(|f| f.severity == Severity::Blocking).count();
    (blocking as u32, (findings.len() - blocking) as u32)
}

/// The result of a review step. The verdict follows from `findings`: `rejected` with a
/// blocking finding, `ok` without one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewDetail {
    pub summary: String,
    pub findings: Vec<Finding>,
    /// Path of `result.json`, relative to the build folder.
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordDetail {
    pub outcome: Outcome,
}

/// The result of a command of a lane script. `files` has its output and its receipt
/// ([`crate::command`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunDetail {
    /// Null when a signal ended it.
    #[serde(deserialize_with = "nullable")]
    pub exit: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    pub signal: Option<i32>,
    /// It was stopped at its `timeout_s`.
    pub timed_out: bool,
    pub run_id: String,
    /// Path of `receipt.json`, relative to the build folder.
    pub receipt: String,
}

impl RunDetail {
    /// Whether the command succeeded: it ended by itself with exit code 0.
    pub fn ok(&self) -> bool {
        self.exit == Some(0) && !self.timed_out
    }

    /// How it ended, as a predicate: `exited with code 3`.
    pub fn ended(&self) -> String {
        match (self.timed_out, self.exit, self.signal) {
            (true, ..) => "was stopped at its time limit".into(),
            (_, Some(code), _) => format!("exited with code {code}"),
            (_, None, Some(signal)) => format!("was ended by signal {signal}"),
            (_, None, None) => "ended".into(),
        }
    }
}

/// The result of a `reset` of a lane script: the head is `to`, moved there by the step's
/// [`HeadSet`] or there already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResetDetail {
    pub to: Snapshot,
}

/// The block-specific part of a `step.result`, named by the field `detail` (the names of
/// [`Work`]) and decoded strictly as that kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "detail", rename_all = "lowercase")]
pub enum ResultDetail {
    Setup(SetupDetail),
    Change(ChangeDetail),
    Check(CheckDetail),
    Design(DesignDetail),
    Author(AuthorDetail),
    Review(ReviewDetail),
    Record(RecordDetail),
    Run(RunDetail),
    Reset(ResetDetail),
}

impl ResultDetail {
    /// The work this detail is the result of.
    pub fn work(&self) -> Work {
        match self {
            ResultDetail::Setup(_) => Work::Setup,
            ResultDetail::Change(_) => Work::Change,
            ResultDetail::Check(_) => Work::Check,
            ResultDetail::Design(_) => Work::Design,
            ResultDetail::Author(_) => Work::Author,
            ResultDetail::Review(_) => Work::Review,
            ResultDetail::Record(_) => Work::Record,
            ResultDetail::Run(_) => Work::Run,
            ResultDetail::Reset(_) => Work::Reset,
        }
    }
}

/// One artifact a step recorded, in one of two forms ([`artifact_form`]): a file has its
/// path relative to the build folder and its SHA-256, an artifact tied to a commit names
/// the snapshot. Its verdict is that of its `step.result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    /// One of those that [`Work::outputs`] names.
    pub kind: String,
    #[serde(deserialize_with = "nullable")]
    pub path: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub sha256: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub snapshot: Option<Snapshot>,
}

impl Artifact {
    /// A file with these bytes at `path`, relative to the build folder.
    pub fn file(kind: &str, path: &str, bytes: &[u8]) -> Artifact {
        Artifact { kind: kind.into(), path: Some(path.into()), sha256: Some(crate::sha256::hex(bytes)), snapshot: None }
    }

    /// An artifact tied to `snapshot`.
    pub fn at_snapshot(kind: &str, snapshot: &Snapshot) -> Artifact {
        Artifact { kind: kind.into(), path: None, sha256: None, snapshot: Some(snapshot.clone()) }
    }

    /// Whether the entry has exactly the fields of its kind's form.
    pub fn has_its_form(&self) -> bool {
        let fields = (self.path.is_some(), self.sha256.is_some(), self.snapshot.is_some());
        match artifact_form(&self.kind) {
            ArtifactForm::Snapshot => fields == (false, false, true),
            ArtifactForm::File => fields == (true, true, false),
        }
    }
}

/// What an [`Artifact`] entry names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactForm {
    Snapshot,
    File,
}

/// The entry form of an artifact kind; a kind not named here is a file.
pub fn artifact_form(kind: &str) -> ArtifactForm {
    match kind {
        "commit" | "gate-record" | "diff-findings" => ArtifactForm::Snapshot,
        _ => ArtifactForm::File,
    }
}

/// Whether a step whose op records `kind` does so when it closes with `verdict`: a check
/// always has its gate record, a review its findings once it judged, any other product
/// exists only on `ok`.
pub fn recorded_on(kind: &str, verdict: Verdict) -> bool {
    match kind {
        "gate-record" => true,
        "diff-findings" => matches!(verdict, Verdict::Ok | Verdict::Rejected),
        _ => verdict == Verdict::Ok,
    }
}

/// A result file of a step that is not an artifact: its path relative to the build folder
/// and its SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultFile {
    pub path: String,
    pub sha256: String,
}

impl ResultFile {
    /// The entry of a file with these bytes.
    pub fn of(path: impl Into<String>, bytes: &[u8]) -> ResultFile {
        ResultFile { path: path.into(), sha256: crate::sha256::hex(bytes) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepResult {
    pub block: String,
    #[serde(rename = "type")]
    pub kind: BlockType,
    pub attempt: u32,
    pub verdict: Verdict,
    pub by: ResultBy,
    pub reason: Option<String>,
    /// What the step produced, one entry per kind; empty when it produced nothing.
    pub artifacts: Vec<Artifact>,
    /// The other files the step left: each session's `result.json`, a check's output and
    /// digest files, a command's output and receipt.
    pub files: Vec<ResultFile>,
    #[serde(flatten)]
    pub detail: ResultDetail,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepResultCommon {
    block: String,
    #[serde(rename = "type")]
    kind: BlockType,
    attempt: u32,
    verdict: Verdict,
    by: ResultBy,
    #[serde(deserialize_with = "nullable")]
    reason: Option<String>,
    artifacts: Vec<Artifact>,
    files: Vec<ResultFile>,
}

impl StepResult {
    /// The file with the data of the session, when the step recorded it.
    pub fn data_file(&self) -> Option<&ResultFile> {
        self.files.iter().find(|f| f.path.rsplit('/').next() == Some(crate::layout::DATA))
    }

    /// The entry of an artifact kind this step recorded.
    pub fn artifact(&self, kind: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| a.kind == kind)
    }

    /// The snapshot a commit-tied artifact kind of this step names.
    pub fn artifact_snapshot(&self, kind: &str) -> Option<&Snapshot> {
        self.artifact(kind)?.snapshot.as_ref()
    }

    fn from_value(value: Value) -> Result<Self, String> {
        let Value::Object(mut map) = value else {
            return Err("data is not an object".into());
        };
        let mut common = Map::new();
        for key in ["block", "type", "attempt", "verdict", "by", "reason", "artifacts", "files"] {
            if let Some(v) = map.remove(key) {
                common.insert(key.to_string(), v);
            }
        }
        let c: StepResultCommon = typed(Value::Object(common))?;
        // What is left is `detail` and the fields of the kind it names.
        let detail = typed(Value::Object(map))?;
        Ok(StepResult {
            block: c.block,
            kind: c.kind,
            attempt: c.attempt,
            verdict: c.verdict,
            by: c.by,
            reason: c.reason,
            artifacts: c.artifacts,
            files: c.files,
            detail,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepInterrupted {
    pub block: String,
    pub attempt: u32,
    pub reason: InterruptReason,
    #[serde(deserialize_with = "nullable")]
    pub exit: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    pub signal: Option<i32>,
}

/// A start of the build's script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptStarted {
    pub api: u64,
    /// The hash of the copy that runs, as `lane_hash`.
    pub sha256: String,
    /// The version of Python.
    pub python: String,
}

/// A build that stopped without an ending; a plain `resume-build` continues it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptStopped {
    pub reason: StopCause,
    /// The call it stopped at, and where the script asks for it; null when not known.
    #[serde(deserialize_with = "nullable")]
    pub call: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub line: Option<String>,
    pub message: String,
}

/// A correction by `resume-build --script`, `--from` or `--keep-changed`:
/// one line, so that a crash leaves all of it or nothing. Each part is written only when given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Corrected {
    /// The version of the lane that is in force from here on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<Back>,
    /// `--keep-changed`: until the next step opens or the script stops, a finished call asked
    /// for with other arguments keeps its result ([`CallKept`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_changed: bool,
    /// `--answer` and `--max-sessions`, for the `reopened` that follows: a driver that finds
    /// none after a crash writes it with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
}

/// A later version of a build's lane, in `script-<version>/` of the build folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptVersion {
    /// 2 or more; the one the build was created with is 1.
    pub version: u32,
    /// The name of the lane file in its folder.
    pub file: String,
    /// The hash of the copy, as `lane_hash`.
    pub sha256: String,
    /// The version of the helper's API.
    pub api: u64,
}

/// Where a correction takes the build back to. What it drops (`step`) and where head goes
/// (`head`) are apart: neither follows from the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Back {
    /// The first dropped call and the ordinal of its first step; every step from there on is
    /// dropped. Null when only the ending of the build is taken back.
    #[serde(deserialize_with = "nullable")]
    pub call: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub step: Option<u32>,
    /// The head from here on, and the one before.
    pub head: Snapshot,
    pub was: Snapshot,
    /// The refs that keep the dropped commits and the uncommitted work.
    pub refs: Vec<String>,
}

/// The head moved by the open `reset` step of a lane script, before branch and worktree follow.
/// No call is dropped by it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeadSet {
    pub block: String,
    pub attempt: u32,
    /// The head from here on, and the one before.
    pub to: Snapshot,
    pub was: Snapshot,
    /// The refs that keep the head before and whatever else was on the branch.
    pub refs: Vec<String>,
}

/// Refs that keep work of a build and were written after the event that moved its head, a
/// `corrected` or a `head.set`: files that showed only once the branch was back, or what a
/// driver found that finished the way back of a correction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefsSaved {
    /// The number of steps the build had opened: the first number in the names of the refs.
    pub step: u32,
    pub refs: Vec<String>,
}

/// A finished call whose result was kept although a corrected script asked for it with other
/// arguments: the same request of the same version of the script is accepted from here on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallKept {
    pub call: String,
    /// The ordinal of the step that has the result.
    pub step: u32,
    /// The SHA-256 of the new arguments as the script sent them.
    pub args_sha256: String,
    /// The version of the script that sent them: the hash of its folder, and the lane file in
    /// it, since one folder may hold several lanes.
    pub script: String,
    pub file: String,
}

/// A closed build reopened by `resume-build` (written from M2 task 5 on).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reopened {
    pub reason: ReopenReason,
    /// The block the build continues at.
    pub block: String,
    /// The answer (`answer` only).
    #[serde(deserialize_with = "nullable")]
    pub answer: Option<String>,
    /// The outcome that was set before the reopen, if any.
    #[serde(deserialize_with = "nullable")]
    pub after: Option<Outcome>,
    /// `resume-build --max-sessions`: the build's new session limit. Written only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sessions: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitHit {
    pub limit_kind: LimitKind,
    pub block: String,
    #[serde(deserialize_with = "nullable")]
    pub attempt: Option<u32>,
    pub value: u64,
    /// `usage` only, each left out when unknown: the runtime whose account is at its limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeId>,
    /// The CLI's own message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// When the limit resets, as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<String>,
}

impl LimitHit {
    /// A limit without the details of a `usage` limit.
    pub fn new(limit_kind: LimitKind, block: impl Into<String>, attempt: Option<u32>, value: u64) -> Self {
        Self { limit_kind, block: block.into(), attempt, value, runtime: None, message: None, resets: None }
    }
}

/// The details of a `limit.hit` `usage`; null where unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UsageStop {
    pub runtime: Option<RuntimeId>,
    pub message: Option<String>,
    pub resets: Option<String>,
}

impl std::fmt::Display for UsageStop {
    /// `<runtime>`, then `: <message>` and `; resets <resets>` when known.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.runtime.map_or("unknown runtime", RuntimeId::as_str))?;
        if let Some(m) = &self.message {
            write!(f, ": {m}")?;
        }
        if let Some(r) = &self.resets {
            write!(f, "; resets {r}")?;
        }
        Ok(())
    }
}

/// Where an ending came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub block: String,
    #[serde(deserialize_with = "nullable")]
    pub attempt: Option<u32>,
    #[serde(deserialize_with = "nullable")]
    pub verdict: Option<Verdict>,
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeSet {
    pub outcome: Outcome,
    pub verify: VerifyLevel,
    pub review: Review,
    #[serde(deserialize_with = "nullable")]
    pub origin: Option<Origin>,
    #[serde(deserialize_with = "nullable")]
    pub limit_kind: Option<LimitKind>,
    #[serde(deserialize_with = "nullable")]
    pub question: Option<String>,
    pub snapshot: Snapshot,
    pub by: OutcomeBy,
    #[serde(deserialize_with = "nullable")]
    pub after: Option<Outcome>,
}

/// The start of a merge attempt (M2.1 merge mechanics step 3), appended before any Git
/// mutation: the repository, its target branch, the target's tip `t` read before the attempt (null only when the
/// target could not be read) and the repository's verified commit `v` (in `outcome.set.snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeStarted {
    /// The name of the repository merged, as in the other merge events.
    pub repo: String,
    pub target: String,
    #[serde(deserialize_with = "nullable")]
    pub t: Option<String>,
    pub v: String,
}

/// The merge commit made, before it is published (step 7): `r` the build tip after the
/// rebase (`v` when none was needed), `m` the merge commit with parents `t` and `r`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergePrepared {
    pub repo: String,
    pub r: String,
    pub m: String,
}

/// The profile's full tests on the commit a merge attempt rebased to, before the target is
/// touched: the evidence of the merge itself, tied to `commit`. What `verify.recorded` says of
/// the verified commit stays as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeTested {
    pub repo: String,
    /// The build tip after the rebase.
    pub commit: String,
    /// `ok` or `failed`.
    pub verdict: Verdict,
    /// Why it failed when no gate entry says it.
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<String>,
    /// The entries that ran, up to the first that did not pass; all with evidence `full`.
    pub gates: Vec<GateEntry>,
    pub files: Vec<ResultFile>,
    /// The commit with the same tree that passed before, written only when no run was needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_tree: Option<String>,
}

impl MergeTested {
    /// The entry that decided a failed run: the last one, as a run stops there. None when every
    /// entry passed and `reason` says what was wrong all the same.
    pub fn decided_by(&self) -> Option<&GateEntry> {
        self.gates.last().filter(|g| self.verdict != Verdict::Ok && g.result != GateResult::Pass)
    }

    /// The digest, else the output, of the last entry of a failed run: of the one that decided, or
    /// of the last that ran when what was wrong was found after it.
    pub fn output(&self) -> Option<&str> {
        self.gates.last().filter(|_| self.verdict != Verdict::Ok).map(|g| g.digest.as_deref().unwrap_or(&g.out))
    }

    /// Why it failed: the reason of the entry that decided, else `reason`.
    pub fn why(&self) -> Option<String> {
        match self.decided_by() {
            Some(g) => Some(g.reason.map_or("error", |r| r.as_str()).to_string()),
            None => self.reason.clone(),
        }
    }
}

/// The target moved while the rebased commit was tested: `t` is its tip after the tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeMoved {
    pub repo: String,
    pub t: String,
}

/// The end of a merge attempt (steps 9, 10 and 12): `rebased` is false unless `merged`;
/// `commit` is the commit the target now holds (null unless `merged`). No reason field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeEnded {
    pub repo: String,
    pub merged: bool,
    pub rebased: bool,
    #[serde(deserialize_with = "nullable")]
    pub commit: Option<String>,
    /// The lanefactory ([`crate::BUILD`]) that ended the attempt a dead driver left open, which
    /// writes no `driver.started`. Written only when it is another one than `build.created` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// An event payload; the variant gives the `kind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventData {
    BuildCreated(BuildCreated),
    DriverStarted(DriverStarted),
    DriverReleased(DriverReleased),
    StepOpened(StepOpened),
    SessionStarted(SessionStarted),
    Usage(Usage),
    ReviewRecorded(ReviewRecorded),
    VerifyRecorded(VerifyRecorded),
    StepResult(StepResult),
    StepInterrupted(StepInterrupted),
    LimitHit(LimitHit),
    OutcomeSet(OutcomeSet),
    Reopened(Reopened),
    MergeStarted(MergeStarted),
    MergeTested(MergeTested),
    MergeMoved(MergeMoved),
    MergePrepared(MergePrepared),
    MergeEnded(MergeEnded),
    ScriptStarted(ScriptStarted),
    ScriptStopped(ScriptStopped),
    Corrected(Corrected),
    CallKept(CallKept),
    RefsSaved(RefsSaved),
    HeadSet(HeadSet),
}

impl Serialize for EventData {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            EventData::BuildCreated(d) => d.serialize(s),
            EventData::DriverStarted(d) => d.serialize(s),
            EventData::DriverReleased(d) => d.serialize(s),
            EventData::StepOpened(d) => d.serialize(s),
            EventData::SessionStarted(d) => d.serialize(s),
            EventData::Usage(d) => d.serialize(s),
            EventData::ReviewRecorded(d) => d.serialize(s),
            EventData::VerifyRecorded(d) => d.serialize(s),
            EventData::StepResult(d) => d.serialize(s),
            EventData::StepInterrupted(d) => d.serialize(s),
            EventData::LimitHit(d) => d.serialize(s),
            EventData::OutcomeSet(d) => d.serialize(s),
            EventData::Reopened(d) => d.serialize(s),
            EventData::MergeStarted(d) => d.serialize(s),
            EventData::MergeTested(d) => d.serialize(s),
            EventData::MergeMoved(d) => d.serialize(s),
            EventData::MergePrepared(d) => d.serialize(s),
            EventData::MergeEnded(d) => d.serialize(s),
            EventData::ScriptStarted(d) => d.serialize(s),
            EventData::ScriptStopped(d) => d.serialize(s),
            EventData::Corrected(d) => d.serialize(s),
            EventData::CallKept(d) => d.serialize(s),
            EventData::RefsSaved(d) => d.serialize(s),
            EventData::HeadSet(d) => d.serialize(s),
        }
    }
}

/// Every kind of log version 4.
pub const KINDS: &[&str] = &[
    "build.created",
    "driver.started",
    "driver.released",
    "step.opened",
    "session.started",
    "usage",
    "review.recorded",
    "verify.recorded",
    "step.result",
    "step.interrupted",
    "limit.hit",
    "outcome.set",
    "reopened",
    "merge.started",
    "merge.tested",
    "merge.moved",
    "merge.prepared",
    "merge.ended",
    "script.started",
    "script.stopped",
    "corrected",
    "call.kept",
    "refs.saved",
    "head.set",
];

fn typed<T: DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| e.to_string())
}

impl EventData {
    pub fn kind(&self) -> &'static str {
        match self {
            EventData::BuildCreated(_) => "build.created",
            EventData::DriverStarted(_) => "driver.started",
            EventData::DriverReleased(_) => "driver.released",
            EventData::StepOpened(_) => "step.opened",
            EventData::SessionStarted(_) => "session.started",
            EventData::Usage(_) => "usage",
            EventData::ReviewRecorded(_) => "review.recorded",
            EventData::VerifyRecorded(_) => "verify.recorded",
            EventData::StepResult(_) => "step.result",
            EventData::StepInterrupted(_) => "step.interrupted",
            EventData::LimitHit(_) => "limit.hit",
            EventData::OutcomeSet(_) => "outcome.set",
            EventData::Reopened(_) => "reopened",
            EventData::MergeStarted(_) => "merge.started",
            EventData::MergeTested(_) => "merge.tested",
            EventData::MergeMoved(_) => "merge.moved",
            EventData::MergePrepared(_) => "merge.prepared",
            EventData::MergeEnded(_) => "merge.ended",
            EventData::ScriptStarted(_) => "script.started",
            EventData::ScriptStopped(_) => "script.stopped",
            EventData::Corrected(_) => "corrected",
            EventData::CallKept(_) => "call.kept",
            EventData::RefsSaved(_) => "refs.saved",
            EventData::HeadSet(_) => "head.set",
        }
    }

    /// Log version 4's payload decoder; `None` for an unknown kind. A later version adds a
    /// decoder for the kinds whose shape it changes and keeps this one for version 4.
    pub fn from_kind(kind: &str, data: Value) -> Option<Result<EventData, String>> {
        Some(match kind {
            "build.created" => typed(data).map(EventData::BuildCreated),
            "driver.started" => typed(data).map(EventData::DriverStarted),
            "driver.released" => typed(data).map(EventData::DriverReleased),
            "step.opened" => typed(data).map(EventData::StepOpened),
            "session.started" => typed(data).map(EventData::SessionStarted),
            "usage" => typed(data).map(EventData::Usage),
            "review.recorded" => typed(data).map(EventData::ReviewRecorded),
            "verify.recorded" => typed(data).map(EventData::VerifyRecorded),
            "step.result" => StepResult::from_value(data).map(EventData::StepResult),
            "step.interrupted" => typed(data).map(EventData::StepInterrupted),
            "limit.hit" => typed(data).map(EventData::LimitHit),
            "outcome.set" => typed(data).map(EventData::OutcomeSet),
            "reopened" => typed(data).map(EventData::Reopened),
            "merge.started" => typed(data).map(EventData::MergeStarted),
            "merge.tested" => typed(data).map(EventData::MergeTested),
            "merge.moved" => typed(data).map(EventData::MergeMoved),
            "merge.prepared" => typed(data).map(EventData::MergePrepared),
            "merge.ended" => typed(data).map(EventData::MergeEnded),
            "script.started" => typed(data).map(EventData::ScriptStarted),
            "script.stopped" => typed(data).map(EventData::ScriptStopped),
            "corrected" => typed(data).map(EventData::Corrected),
            "call.kept" => typed(data).map(EventData::CallKept),
            "refs.saved" => typed(data).map(EventData::RefsSaved),
            "head.set" => typed(data).map(EventData::HeadSet),
            _ => return None,
        })
    }
}

/// One log line: envelope plus payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub v: u64,
    pub seq: u64,
    pub ts: String,
    pub data: EventData,
}

#[derive(Serialize)]
struct Envelope<'a> {
    v: u64,
    seq: u64,
    ts: &'a str,
    kind: &'a str,
    data: &'a EventData,
}

/// Why a complete line was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineError {
    /// `v` is higher than [`LOG_VERSION`].
    Newer(u64),
    /// `v` is a version an older lanefactory wrote (from [`FIRST_LOG_VERSION`] up to
    /// below [`OLDEST_READABLE_VERSION`]); it is not decoded.
    Older(u64),
    /// Anything else: bad JSON, missing or unknown field, unknown kind.
    Corrupt(String),
}

impl Event {
    /// The line for this event, ending in `\n`. JSON escapes keep raw newlines out.
    pub fn to_line(&self) -> String {
        let env = Envelope { v: self.v, seq: self.seq, ts: &self.ts, kind: self.data.kind(), data: &self.data };
        let mut s = serde_json::to_string(&env).expect("envelope serialises");
        s.push('\n');
        s
    }

    /// Parses one complete line (without its `\n`).
    pub fn parse_line(line: &[u8]) -> Result<Event, LineError> {
        let corrupt = |m: &str| LineError::Corrupt(m.to_string());
        let value: Value = serde_json::from_slice(line).map_err(|e| LineError::Corrupt(e.to_string()))?;
        let Value::Object(mut map) = value else {
            return Err(corrupt("not a JSON object"));
        };
        let v = map.get("v").and_then(Value::as_u64).ok_or_else(|| corrupt("missing or invalid `v`"))?;
        check_version(v)?;
        if map.len() != 5 {
            return Err(corrupt("envelope must have exactly v, seq, ts, kind, data"));
        }
        let seq = map.get("seq").and_then(Value::as_u64).ok_or_else(|| corrupt("missing or invalid `seq`"))?;
        let ts = match map.remove("ts") {
            Some(Value::String(s)) => s,
            _ => return Err(corrupt("missing or invalid `ts`")),
        };
        let kind = match map.remove("kind") {
            Some(Value::String(s)) => s,
            _ => return Err(corrupt("missing or invalid `kind`")),
        };
        let data = match map.remove("data") {
            Some(d @ Value::Object(_)) => d,
            _ => return Err(corrupt("missing or invalid `data`")),
        };
        // The envelope is the same in every version; the payload's decoder is that of `v`.
        // A later version adds its arm and keeps version 4's.
        let decoded = match v {
            4 => EventData::from_kind(&kind, data),
            _ => unreachable!("log version {v} is readable but has no decoder"),
        };
        let data = decoded.ok_or_else(|| LineError::Corrupt(format!("unknown kind `{kind}`")))?.map_err(|e| LineError::Corrupt(format!("{kind}: {e}")))?;
        Ok(Event { v, seq, ts, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened() -> EventData {
        EventData::StepOpened(StepOpened {
            n: 1,
            block: "setup".into(),
            kind: BlockType::Op,
            op: crate::work::Work::Setup,
            attempt: 1,
            use_n: 1,
            try_n: 1,
            args_sha256: "a".into(),
            token: "00".repeat(16),
            dir: "steps/01-setup-a1".into(),
            runs_as: RunsAs::Command,
            repair_of: None,
            reviewers: vec![],
            ending: None,
            line: None,
        })
    }

    #[test]
    fn envelope_shape_and_round_trip() {
        let e = Event { v: LOG_VERSION, seq: 3, ts: "2026-12-19T09:00:00.000Z".into(), data: opened() };
        let line = e.to_line();
        assert!(line.starts_with(r#"{"v":4,"seq":3,"ts":"2026-12-19T09:00:00.000Z","kind":"step.opened","data":{"#));
        assert!(line.ends_with("}\n"));
        assert!(line.contains(r#""repair_of":null"#), "absent optional values are null");
        let back = Event::parse_line(line.trim_end().as_bytes()).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn every_readable_version_has_a_decoder_and_the_others_are_refused() {
        let parse = |v: u64| Event::parse_line(Event { v, seq: 1, ts: "t".into(), data: opened() }.to_line().trim_end().as_bytes());
        for v in OLDEST_READABLE_VERSION..=LOG_VERSION {
            assert_eq!(parse(v).unwrap().v, v);
        }
        assert_eq!(parse(1), Err(LineError::Older(1)));
        assert_eq!(parse(2), Err(LineError::Older(2)));
        assert_eq!(parse(3), Err(LineError::Older(3)));
        assert_eq!(parse(5), Err(LineError::Newer(5)));
        assert_eq!(parse(0), Err(LineError::Corrupt("unknown log version 0".into())));
    }

    #[test]
    fn step_result_flattens_detail_and_round_trips() {
        let e = Event {
            v: LOG_VERSION,
            seq: 9,
            ts: "t".into(),
            data: EventData::StepResult(StepResult {
                block: "verify".into(),
                kind: BlockType::Check,
                attempt: 1,
                verdict: Verdict::Rejected,
                by: ResultBy::Driver,
                reason: None,
                artifacts: vec![Artifact::at_snapshot("gate-record", &Snapshot::of_only_repo("c1"))],
                files: vec![],
                detail: ResultDetail::Check(CheckDetail { gate: Some(GateRef { gate: "tests".into(), index: 0 }), evidence: None }),
            }),
        };
        let line = e.to_line();
        assert!(
            line.contains(
                r#""reason":null,"artifacts":[{"kind":"gate-record","path":null,"sha256":null,"snapshot":{"main":"c1"}}],"files":[],"detail":"check","gate":{"#
            ),
            "{line}"
        );
        assert_eq!(Event::parse_line(line.trim_end().as_bytes()).unwrap(), e);
    }

    #[test]
    fn strictness() {
        let ok = r#"{"v":4,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished"}}"#;
        assert!(Event::parse_line(ok.as_bytes()).is_ok());
        let newer = r#"{"v":5,"seq":1,"ts":"t","kind":"whatever","data":{}}"#;
        assert_eq!(Event::parse_line(newer.as_bytes()), Err(LineError::Newer(5)));
        // A line of version 1, 2 or 3 is refused as older, whatever its payload; it is not decoded.
        let older = r#"{"v":1,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished"}}"#;
        assert_eq!(Event::parse_line(older.as_bytes()), Err(LineError::Older(1)));
        let older = r#"{"v":1,"seq":1,"ts":"t","kind":"later.kind","data":{}}"#;
        assert_eq!(Event::parse_line(older.as_bytes()), Err(LineError::Older(1)));
        let older = r#"{"v":2,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished"}}"#;
        assert_eq!(Event::parse_line(older.as_bytes()), Err(LineError::Older(2)));
        let older = r#"{"v":3,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished"}}"#;
        assert_eq!(Event::parse_line(older.as_bytes()), Err(LineError::Older(3)));
        for bad in [
            r#"{"v":4,"seq":1,"ts":"t","kind":"no.such","data":{}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished","x":1}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"nope"}}"#,
            r#"{"v":0,"seq":1,"ts":"t","kind":"driver.released","data":{"pid":1,"reason":"finished"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"driver.released"}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.interrupted","data":{"block":"b","attempt":1,"reason":"timeout","exit":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[],"files":[],"detail":"check","gate":null,"summary":"x"}}"#,
            // A result without `files`; one without `artifacts`; entries without a field and with an unknown one; a review finding with an unknown severity.
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[],"detail":"check","gate":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"files":[],"detail":"check","gate":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[{"kind":"gate-record","path":null,"snapshot":{"main":"c"}}],"files":[],"detail":"check","gate":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[{"kind":"gate-record","path":null,"sha256":null,"snapshot":{"main":"c"},"verdict":"ok"}],"files":[],"detail":"check","gate":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"review","type":"review","attempt":1,"verdict":"ok","by":"mcp","reason":null,"artifacts":[],"files":[],"detail":"review","summary":"s","findings":[{"severity":"major","text":"x","where":null}],"result":"r"}}"#,
            // A gate entry without `digest`; a reopen without `after`.
            r#"{"v":4,"seq":1,"ts":"t","kind":"verify.recorded","data":{"block":"verify","attempt":1,"snapshot":{"main":"c"},"contract":null,"evidence":"full","verdict":"ok","gates":[{"gate":"tests","index":0,"repo":"main","argv":["true"],"result":"pass","exit":0,"signal":null,"reason":null,"duration_ms":1,"out":"o","evidence":"full"}]}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"reopened","data":{"reason":"retry","block":"implement","answer":null}}"#,
            // Only the five merge kinds exist, each strict.
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.tested","data":{"repo":"main","commit":"r","verdict":"ok","gates":[],"files":[]}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.tested","data":{"repo":"main","commit":"r","verdict":"ok","reason":null,"gates":[],"files":[],"tree":"x"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.moved","data":{"repo":"main"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.moved","data":{"repo":"main","t":"t","n":1}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.done","data":{"commit":"c","target":"main"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.started","data":{"repo":"main","target":"main","v":"c"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.ended","data":{"repo":"main","merged":false,"rebased":false,"commit":null,"reason":"x"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.prepared","data":{"repo":"main","r":"a"}}"#,
            // The shapes of one commit and one repository.
            r#"{"v":4,"seq":1,"ts":"t","kind":"build.created","data":{"id":"b","lane":"skeleton","lane_hash":"h","repo":"/r/.git","root_commit":"r","target":"main","base":"b","branch":"lanefactory/b","state_root":"/s","goal_sha256":"g","profile_sha256":"p","tool":"t"}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"verify.recorded","data":{"block":"verify","attempt":1,"commit":"c","contract":null,"evidence":"full","verdict":"ok","gates":[]}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{"block":"b","type":"check","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[{"kind":"gate-record","path":null,"sha256":null,"commit":"c"}],"files":[],"detail":"check","gate":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"outcome.set","data":{"outcome":"cancelled","verify":"none","review":"unreviewed","origin":null,"limit_kind":null,"question":null,"commit":"c","by":"cancel-build","after":null}}"#,
            r#"{"v":4,"seq":1,"ts":"t","kind":"merge.prepared","data":{"r":"a","m":"b"}}"#,
            "not json",
            "",
        ] {
            assert!(matches!(Event::parse_line(bad.as_bytes()), Err(LineError::Corrupt(_))), "{bad}");
        }
    }

    fn round_trip(data: EventData) -> String {
        let e = Event { v: LOG_VERSION, seq: 1, ts: "t".into(), data };
        let line = e.to_line();
        assert_eq!(Event::parse_line(line.trim_end().as_bytes()).unwrap(), e, "{line}");
        line
    }

    #[test]
    fn a_driver_names_its_tool_only_when_it_has_one() {
        let old = r#"{"v":4,"seq":1,"ts":"t","kind":"driver.started","data":{"pid":1,"started":"s","host":"h","command":["l"]}}"#;
        let EventData::DriverStarted(d) = Event::parse_line(old.as_bytes()).unwrap().data else { panic!() };
        assert_eq!(d.tool, None);
        assert_eq!(round_trip(EventData::DriverStarted(d.clone())).trim_end(), old);
        let line = round_trip(EventData::DriverStarted(DriverStarted { tool: Some("0.0.1 (abcdef0)".into()), ..d }));
        assert!(line.contains(r#""command":["l"],"tool":"0.0.1 (abcdef0)"}"#), "{line}");
    }

    #[test]
    fn script_kinds_and_fields_round_trip_and_are_written_only_in_script_builds() {
        let EventData::StepOpened(mut o) = opened() else { panic!() };
        assert!(!round_trip(EventData::StepOpened(o.clone())).contains("\"line\""));
        o.line = Some("lane.py:3".into());
        assert!(round_trip(EventData::StepOpened(o)).contains(r#""line":"lane.py:3""#));
        let none = serde_json::to_string(&CheckDetail { gate: None, evidence: None }).unwrap();
        assert!(!none.contains("evidence"), "{none}");
        let evidence = CheckEvidence { block: "verify".into(), attempt: 1, snapshot: Snapshot::of_only_repo("c1") };
        let some = CheckDetail { gate: None, evidence: Some(evidence) };
        let text = serde_json::to_string(&some).unwrap();
        assert_eq!(serde_json::from_str::<CheckDetail>(&text).unwrap(), some, "{text}");

        let line = round_trip(EventData::ScriptStarted(ScriptStarted { api: 1, sha256: "h".into(), python: "3.12.3".into() }));
        assert!(line.contains(r#""kind":"script.started","data":{"api":1,"sha256":"h","python":"3.12.3"}"#), "{line}");
        let stopped = ScriptStopped { reason: StopCause::ReplayMismatch, call: None, line: None, message: "m".into() };
        let line = round_trip(EventData::ScriptStopped(stopped));
        assert!(line.contains(r#""data":{"reason":"replay-mismatch","call":null,"line":null,"message":"m"}"#), "{line}");
    }

    #[test]
    fn a_reviewer_is_written_only_when_there_is_one() {
        let EventData::StepOpened(mut o) = opened() else { panic!() };
        assert!(!round_trip(EventData::StepOpened(o.clone())).contains("reviewer"));
        o.reviewers = vec!["a".into(), "b".into()];
        assert!(round_trip(EventData::StepOpened(o)).contains(r#""reviewers":["a","b"]"#));
        let finding = Finding { severity: Severity::Minor, text: "t".into(), location: None, reviewer: None };
        assert!(!serde_json::to_string(&finding).unwrap().contains("reviewer"));
        let review = ReviewRecorded {
            block: "review".into(),
            attempt: 1,
            reviewer: "a".into(),
            snapshot: Snapshot::of_only_repo("c1"),
            verdict: Verdict::Ok,
            summary: "s".into(),
            findings: vec![finding],
            result: "steps/05-review-a1/a/result.json".into(),
            result_sha256: crate::sha256::hex(b""),
        };
        let line = round_trip(EventData::ReviewRecorded(review));
        assert!(line.contains(r#""kind":"review.recorded","data":{"block":"review","attempt":1,"reviewer":"a","#), "{line}");
    }

    #[test]
    fn session_started_names_its_runtime_model_and_effort() {
        let data = |effort: Option<&str>| {
            EventData::SessionStarted(SessionStarted {
                block: "implement".into(),
                attempt: 1,
                pid: 10,
                pgid: 10,
                started: "s".into(),
                prefix_hash: "p".into(),
                definition: "d".into(),
                runtime: RuntimeId::ClaudeCode,
                model: "opus".into(),
                effort: effort.map(str::to_string),
                reviewer: None,
                agent: None,
            })
        };
        let line = round_trip(data(Some("medium")));
        let tail = r#","runtime":"claude-code","model":"opus","effort":"medium"}}"#;
        assert!(line.trim_end().ends_with(tail), "{line}");
        assert!(round_trip(data(None)).contains(r#""effort":null"#));
        let EventData::SessionStarted(started) = data(None) else { panic!() };
        let with = round_trip(EventData::SessionStarted(SessionStarted { agent: Some("a.md".into()), ..started }));
        assert!(with.contains(r#""effort":null,"agent":"a.md"}"#) && !line.contains("agent"), "{with}");
        // Each of the three is required, and the runtime must be a known one.
        for (from, to) in [(r#""runtime":"claude-code","#, ""), (r#""model":"opus","#, ""), (r#","effort":"medium""#, ""), ("claude-code", "other")] {
            let bad = line.trim_end().replace(from, to);
            assert_ne!(bad, line.trim_end());
            assert!(matches!(Event::parse_line(bad.as_bytes()), Err(LineError::Corrupt(_))), "{bad}");
        }
    }

    #[test]
    fn step_kinds_and_fields_round_trip() {
        let design = |verdict, artifacts| {
            EventData::StepResult(StepResult {
                block: "design".into(),
                kind: BlockType::Author,
                attempt: 1,
                verdict,
                by: ResultBy::Mcp,
                reason: None,
                artifacts,
                files: vec![crate::event::ResultFile::of("steps/02-design-a1/result.json", b"")],
                detail: ResultDetail::Design(DesignDetail { summary: "s".into(), question: None, result: "steps/02-design-a1/result.json".into() }),
            })
        };
        let line = round_trip(design(Verdict::Ok, vec![Artifact::file("note", "design.md", b"")]));
        let entry = format!(r#""artifacts":[{{"kind":"note","path":"design.md","sha256":"{}","snapshot":null}}]"#, crate::sha256::hex(b""));
        assert!(line.contains(&entry), "{line}");
        let line = round_trip(design(Verdict::Blocked, vec![]));
        let files = format!(r#""files":[{{"path":"steps/02-design-a1/result.json","sha256":"{}"}}]"#, crate::sha256::hex(b""));
        let want =
            format!(r#""reason":null,"artifacts":[],{files},"detail":"design","summary":"s","question":null,"result":"steps/02-design-a1/result.json"}}"#);
        assert!(line.contains(&want), "{line}");

        let line = round_trip(EventData::StepResult(StepResult {
            block: "review".into(),
            kind: BlockType::Review,
            attempt: 1,
            verdict: Verdict::Rejected,
            by: ResultBy::Mcp,
            reason: None,
            artifacts: vec![Artifact::at_snapshot("diff-findings", &Snapshot::of_only_repo("c1"))],
            files: vec![crate::event::ResultFile::of("steps/05-review-a1/result.json", b"")],
            detail: ResultDetail::Review(ReviewDetail {
                summary: "s".into(),
                findings: vec![
                    Finding { severity: Severity::Blocking, text: "t".into(), location: Some("src/a.rs:3".into()), reviewer: None },
                    Finding { severity: Severity::Minor, text: "m".into(), location: None, reviewer: None },
                ],
                result: "steps/05-review-a1/result.json".into(),
            }),
        }));
        assert!(
            line.contains(r#""findings":[{"severity":"blocking","text":"t","where":"src/a.rs:3"},{"severity":"minor","text":"m","where":null}]"#),
            "{line}"
        );

        let line = round_trip(EventData::VerifyRecorded(VerifyRecorded {
            block: "verify".into(),
            attempt: 1,
            snapshot: Snapshot::of_only_repo("c"),
            contract: None,
            evidence: Evidence::Full,
            verdict: Verdict::Ok,
            gates: vec![GateEntry {
                gate: "tests".into(),
                index: 0,
                repo: MAIN_REPO.into(),
                argv: vec!["true".into()],
                result: GateResult::Pass,
                exit: Some(0),
                signal: None,
                reason: None,
                duration_ms: 1,
                out: "steps/04-verify-a1/gates/0-tests.out".into(),
                evidence: Evidence::Full,
                digest: None,
                selected: None,
            }],
        }));
        assert!(line.contains(r#""evidence":"full","digest":null}"#), "{line}");
        let run = SelectedRun { verdict: Some(SelectedVerdict::Partial), tests: Some(0), summary: Some("s".into()), problem: None };
        let text = serde_json::to_string(&run).unwrap();
        assert_eq!(text, r#"{"verdict":"partial","tests":0,"summary":"s","problem":null}"#);
        assert_eq!(serde_json::from_str::<SelectedRun>(&text).unwrap(), run);
        assert!(line.contains(r#""attempt":1,"snapshot":{"main":"c"},"contract":null"#), "{line}");
        assert!(line.contains(r#""gate":"tests","index":0,"repo":"main","argv""#), "{line}");
        let line = round_trip(EventData::OutcomeSet(OutcomeSet {
            outcome: Outcome::Cancelled,
            verify: VerifyLevel::None,
            review: Review::Unreviewed,
            origin: None,
            limit_kind: None,
            question: None,
            snapshot: Snapshot::of_only_repo("c"),
            by: OutcomeBy::CancelBuild,
            after: None,
        }));
        assert!(line.contains(r#""question":null,"snapshot":{"main":"c"},"by":"cancel-build""#), "{line}");

        let line = round_trip(EventData::Reopened(Reopened {
            reason: ReopenReason::Answer,
            block: "design".into(),
            answer: Some("Port 8080.".into()),
            after: Some(Outcome::Blocked),
            max_sessions: None,
        }));
        assert!(line.contains(r#""kind":"reopened","data":{"reason":"answer","block":"design","answer":"Port 8080.","after":"blocked"}"#), "{line}");
        round_trip(EventData::StepInterrupted(StepInterrupted {
            block: "implement".into(),
            attempt: 2,
            reason: InterruptReason::DriverLost,
            exit: None,
            signal: None,
        }));
        assert_eq!(Review::Rejected.as_str(), "rejected");
        assert!(KINDS.contains(&"reopened"));
    }

    #[test]
    fn a_result_names_its_detail_kind_and_is_decoded_by_that_name() {
        let line = |detail: &str, fields: &str| {
            let name = if detail.is_empty() { String::new() } else { format!(r#""detail":{detail},"#) };
            format!(
                r#"{{"v":4,"seq":1,"ts":"t","kind":"step.result","data":{{"block":"b","type":"op","attempt":1,"verdict":"ok","by":"driver","reason":null,"artifacts":[],"files":[],{name}{fields}}}}}"#
            )
        };
        let kinds = [
            (Work::Setup, r#""worktrees":{"main":"/w"},"definitions":{}"#),
            (Work::Record, r#""outcome":"pass""#),
            (Work::Design, r#""summary":"s","question":null,"result":"r""#),
            (Work::Author, r#""summary":"s","question":null,"result":"r""#),
            (Work::Change, r#""summary":"s","question":null,"result":"r""#),
            (Work::Check, r#""gate":null"#),
            (Work::Review, r#""summary":"s","findings":[],"result":"r""#),
            (Work::Run, r#""exit":0,"signal":null,"timed_out":false,"run_id":"i","receipt":"r""#),
            (Work::Reset, r#""to":{"main":"c"}"#),
        ];
        let corrupt = |l: String| assert!(matches!(Event::parse_line(l.as_bytes()), Err(LineError::Corrupt(_))), "{l}");
        for (work, fields) in kinds {
            let text = line(&format!("\"{}\"", work.as_str()), fields);
            let e = Event::parse_line(text.as_bytes()).unwrap();
            let EventData::StepResult(r) = &e.data else { panic!("{text}") };
            assert_eq!(r.detail.work(), work);
            assert_eq!(e.to_line().trim_end(), text);
            // No name, a name of no kind, a name that is no string, another kind's name.
            corrupt(line("", fields));
            corrupt(line(r#""merge""#, fields));
            corrupt(line("null", fields));
            // A design, an author and a change result have the same fields; the fold compares the name.
            for (other, _) in kinds.iter().filter(|(_, f)| *f != fields) {
                corrupt(line(&format!("\"{}\"", other.as_str()), fields));
            }
            corrupt(line(&format!("\"{}\"", work.as_str()), &format!(r#"{fields},"stub":true"#)));
        }
    }

    /// Only a build of a TOML lane ended at the `rounds` limit: its logs stay readable.
    #[test]
    fn a_limit_of_rounds_is_read() {
        let line = r#"{"v":4,"seq":23,"ts":"2026-12-19T09:00:22.000Z","kind":"limit.hit","data":{"limit_kind":"rounds","block":"implement","attempt":null,"value":3}}"#;
        let e = Event::parse_line(line.as_bytes()).unwrap();
        assert_eq!(e.data, EventData::LimitHit(LimitHit::new(LimitKind::Rounds, "implement", None, 3)));
        assert_eq!(e.to_line().trim_end(), line);
    }

    #[test]
    fn a_correction_writes_only_what_was_asked_for() {
        let at = Snapshot::of_only_repo;
        let back = Back { call: Some("fix#2".into()), step: Some(4), head: at("a"), was: at("b"), refs: vec!["r".into()] };
        let line = round_trip(EventData::Corrected(Corrected { back: Some(back), ..Corrected::default() }));
        let want = r#""data":{"back":{"call":"fix#2","step":4,"head":{"main":"a"},"was":{"main":"b"},"refs":["r"]}}"#;
        assert!(line.contains(want), "{line}");
        let script = ScriptVersion { version: 2, file: "l.py".into(), sha256: "h".into(), api: 1 };
        let line = round_trip(EventData::Corrected(Corrected { script: Some(script), keep_changed: true, ..Corrected::default() }));
        assert!(line.contains(r#""data":{"script":{"version":2,"file":"l.py","sha256":"h","api":1},"keep_changed":true}"#), "{line}");
        let line = round_trip(EventData::Corrected(Corrected { keep_changed: true, answer: Some("a".into()), max_sessions: Some(9), ..Corrected::default() }));
        assert!(line.contains(r#""data":{"keep_changed":true,"answer":"a","max_sessions":9}"#), "{line}");
        round_trip(EventData::CallKept(CallKept { call: "fix".into(), step: 2, args_sha256: "a".into(), script: "h".into(), file: "l.py".into() }));
        let line = round_trip(EventData::RefsSaved(RefsSaved { step: 4, refs: vec!["r".into()] }));
        assert!(line.contains(r#""kind":"refs.saved","data":{"step":4,"refs":["r"]}"#), "{line}");
        let set = HeadSet { block: "a/reset".into(), attempt: 2, to: at("a"), was: at("b"), refs: vec!["r".into()] };
        let line = round_trip(EventData::HeadSet(set));
        assert!(line.contains(r#""kind":"head.set","data":{"block":"a/reset","attempt":2,"to":{"main":"a"},"was":{"main":"b"},"refs":["r"]}"#), "{line}");
        assert!(["corrected", "call.kept", "refs.saved", "head.set"].iter().all(|k| KINDS.contains(k)));
    }

    #[test]
    fn merge_kinds_round_trip_and_the_frozen_selection_is_written_only_when_on() {
        let line = round_trip(EventData::MergeStarted(MergeStarted { repo: MAIN_REPO.into(), target: "main".into(), t: None, v: "c".into() }));
        assert!(line.contains(r#""kind":"merge.started","data":{"repo":"main","target":"main","t":null,"v":"c"}"#), "{line}");
        let line = round_trip(EventData::MergePrepared(MergePrepared { repo: MAIN_REPO.into(), r: "r".into(), m: "m".into() }));
        assert!(line.contains(r#""kind":"merge.prepared","data":{"repo":"main","r":"r","m":"m"}"#), "{line}");
        let ended = MergeEnded { repo: MAIN_REPO.into(), merged: true, rebased: true, commit: Some("m".into()), tool: None };
        let line = round_trip(EventData::MergeEnded(ended.clone()));
        assert!(line.contains(r#""kind":"merge.ended","data":{"repo":"main","merged":true,"rebased":true,"commit":"m"}"#), "{line}");
        let line = round_trip(EventData::MergeEnded(MergeEnded { tool: Some("0.0.1 (abcdef0)".into()), ..ended }));
        assert!(line.contains(r#""commit":"m","tool":"0.0.1 (abcdef0)"}"#), "{line}");
        let mut tested = MergeTested {
            repo: MAIN_REPO.into(),
            commit: "r".into(),
            verdict: Verdict::Failed,
            reason: Some("w".into()),
            gates: vec![],
            files: vec![ResultFile { path: "merge/r1/gates/0-tests.out".into(), sha256: "h".into() }],
            same_tree: None,
        };
        let line = round_trip(EventData::MergeTested(tested.clone()));
        let want = r#""kind":"merge.tested","data":{"repo":"main","commit":"r","verdict":"failed","reason":"w","gates":[],"files":[{"path":"merge/r1/gates/0-tests.out","sha256":"h"}]}"#;
        assert!(line.contains(want), "{line}");
        (tested.verdict, tested.reason, tested.files, tested.same_tree) = (Verdict::Ok, None, vec![], Some("c".into()));
        let line = round_trip(EventData::MergeTested(tested));
        assert!(line.contains(r#""verdict":"ok","reason":null,"gates":[],"files":[],"same_tree":"c"}"#), "{line}");
        let line = round_trip(EventData::MergeMoved(MergeMoved { repo: MAIN_REPO.into(), t: "t2".into() }));
        assert!(line.contains(r#""kind":"merge.moved","data":{"repo":"main","t":"t2"}"#), "{line}");
        for k in ["merge.started", "merge.tested", "merge.moved", "merge.prepared", "merge.ended"] {
            assert!(KINDS.contains(&k));
        }
        let mut created = BuildCreated { max_sessions: Some(12), ..crate::testutil::created("b") };
        let script = r#""script":{"file":"script/lane/l.py","api":1},"max_sessions":12"#;
        let line = round_trip(EventData::BuildCreated(created.clone()));
        assert!(line.contains(&format!(r#""tool":"t",{script}}}"#)), "{line}");
        assert!(!line.contains("merge") && !line.contains("review_first"), "off is not written: {line}");
        assert!(!line.contains("review_brief"), "absent when not given: {line}");
        created.merge = true;
        let line = round_trip(EventData::BuildCreated(created.clone()));
        assert!(line.contains(&format!(r#""tool":"t","merge":true,{script}}}"#)), "{line}");
        let on = BuildCreated { merge_tests: true, ..created.clone() };
        let line = round_trip(EventData::BuildCreated(on));
        assert!(line.contains(&format!(r#""merge":true,"merge_tests":true,{script}}}"#)), "{line}");
        let first = BuildCreated { review_first: true, ..created.clone() };
        let line = round_trip(EventData::BuildCreated(first));
        assert!(line.contains(&format!(r#""merge":true,"review_first":true,{script}}}"#)), "{line}");
        // D67: the review brief round-trips, and a log line without it loads.
        created.review_brief = Some("Be quick.\nOnly risks block.".into());
        let line = round_trip(EventData::BuildCreated(created.clone()));
        assert!(line.contains(&format!(r#""merge":true,"review_brief":"Be quick.\nOnly risks block.",{script}}}"#)), "{line}");
        let absent = r#"{"v":4,"seq":1,"ts":"t","kind":"build.created","data":{"id":"b","lane":"skeleton","lane_hash":"h","repos":[{"name":"main","repo":"/r/.git","root_commit":"r","target":"main","base":"b","branch":"lanefactory/b","profile_sha256":"p"}],"state_root":"/s","goal_sha256":"g","tool":"t"}}"#;
        let EventData::BuildCreated(d) = Event::parse_line(absent.as_bytes()).unwrap().data else { panic!() };
        assert_eq!((d.merge, d.merge_tests, d.review_first, &d.review_brief, &d.args), (false, false, false, &None, &BTreeMap::new()));
        // So does a line without a script, that of a build of a TOML lane.
        assert_eq!((&d.script, d.max_sessions), (&None, None));
        let without = round_trip(EventData::BuildCreated(d));
        assert!(!without.contains("script") && !without.contains("max_sessions"), "{without}");
        // Arguments round-trip, by key; without any the field is not written.
        assert!(!line.contains("args"), "{line}");
        created.args = [("b", "2"), ("a", "x=y")].map(|(k, v)| (k.to_string(), v.to_string())).into();
        let line = round_trip(EventData::BuildCreated(created.clone()));
        assert!(line.contains(r#""args":{"a":"x=y","b":"2"}"#), "{line}");
        // So do the agent files.
        assert!(!line.contains("agents"), "{line}");
        created.agents = vec![AgentCopy { path: "a.md".into(), sha256: "h".into(), left_out: vec!["memory".into()] }];
        let line = round_trip(EventData::BuildCreated(created));
        assert!(line.contains(r#""agents":[{"path":"a.md","sha256":"h","left_out":["memory"]}]}"#), "{line}");
    }

    /// Absent is a build of a TOML lane, an object a build of a script; nothing else is read.
    #[test]
    fn a_script_that_is_there_must_be_an_object() {
        let created = |script: &str| {
            let line = format!(
                r#"{{"v":4,"seq":1,"ts":"t","kind":"build.created","data":{{"id":"b","lane":"l.py","lane_hash":"h","repos":[],"state_root":"/s","goal_sha256":"g","tool":"t"{script}}}}}"#
            );
            Event::parse_line(line.as_bytes()).map(|e| match e.data {
                EventData::BuildCreated(d) => d.script,
                other => panic!("{other:?}"),
            })
        };
        assert_eq!(created(""), Ok(None));
        let object = created(r#","script":{"file":"script/lane/l.py","api":1}"#);
        assert_eq!(object, Ok(Some(ScriptFile { file: "script/lane/l.py".into(), api: 1 })));
        for bad in ["null", r#"["script/lane/l.py",1]"#, r#""script/lane/l.py""#, "{}", r#"{"file":"l.py","api":1,"more":1}"#] {
            let got = created(&format!(r#","script":{bad}"#));
            assert!(matches!(got, Err(LineError::Corrupt(_))), "{bad}: {got:?}");
        }
    }
}
