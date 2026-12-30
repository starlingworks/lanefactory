//! What the steps of a build are: their type, what they do and how they run. The log, the
//! fold and the lane scripts all speak in these words.

use serde::{Deserialize, Serialize};

/// The type of a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockType {
    Op,
    Change,
    Check,
    Author,
    Review,
}

impl BlockType {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockType::Op => "op",
            BlockType::Change => "change",
            BlockType::Check => "check",
            BlockType::Author => "author",
            BlockType::Review => "review",
        }
    }
}

/// What a step does: the one dispatch value the driver, fold, reducer and MCP server
/// share, and the name of the detail kind its `step.result` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    Setup,
    Record,
    Design,
    /// A session that changes nothing and returns data; only lane scripts ask for it.
    Author,
    Change,
    Check,
    Review,
    /// A command of a lane script (`lane.run`), which may change the head and is no session.
    Run,
    /// Head and branch back at an earlier snapshot (`lane.reset`), by the engine itself.
    Reset,
}

impl Work {
    pub fn as_str(self) -> &'static str {
        match self {
            Work::Setup => "setup",
            Work::Record => "record",
            Work::Design => "design",
            Work::Author => "author",
            Work::Change => "change",
            Work::Check => "check",
            Work::Review => "review",
            Work::Run => "run",
            Work::Reset => "reset",
        }
    }

    /// The type of the steps that do this.
    pub fn kind(self) -> BlockType {
        match self {
            Work::Setup | Work::Record | Work::Run | Work::Reset => BlockType::Op,
            Work::Design | Work::Author => BlockType::Author,
            Work::Change => BlockType::Change,
            Work::Check => BlockType::Check,
            Work::Review => BlockType::Review,
        }
    }

    /// How the steps that do this run.
    pub fn runs_as(self) -> RunsAs {
        match self {
            Work::Setup | Work::Record | Work::Check | Work::Run | Work::Reset => RunsAs::Command,
            Work::Design | Work::Author | Work::Change | Work::Review => RunsAs::Session,
        }
    }

    /// The artifact kinds such a step records (each when [`crate::event::recorded_on`] its
    /// verdict; a command its commit only when it made one).
    pub fn outputs(self) -> &'static [&'static str] {
        match self {
            Work::Setup | Work::Author | Work::Reset => &[],
            Work::Record => &["handoff"],
            Work::Design => &["note"],
            Work::Change | Work::Run => &["commit"],
            Work::Check => &["gate-record"],
            Work::Review => &["diff-findings"],
        }
    }
}

/// How a step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunsAs {
    Command,
    Session,
}
