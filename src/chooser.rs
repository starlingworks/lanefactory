//! What comes next in a build: a [`Chooser`] looks at the [`History`] and answers with the
//! next call, an ending or a stop. The engine admits or refuses the answer
//! ([`crate::reducer::open_call`], [`crate::reducer::admit_ending`]); the chooser changes
//! nothing itself, and the engine's own rules ([`crate::rules`]) come before what it asks for.
//! A build's chooser is its lane script ([`crate::scriptchooser`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::event::{LimitKind, Origin, Outcome, ReviewPolicy, StepRef};
use crate::history::History;
use crate::work::{BlockType, RunsAs, Work};

/// The key of `call.json` that holds the arguments as the script sent them.
pub const SCRIPT: &str = "script";

/// Says what comes next.
pub trait Chooser {
    fn next(&self, history: &History) -> Next;
}

/// The answer of a [`Chooser`].
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Call(Call),
    End(Ending),
    /// The history is not one this chooser can continue; the driver stops with this error.
    Stop(String),
}

/// A call to make: the label that names it and what it does with which arguments. Asked
/// again with the label of the unfinished call it is that call's next try.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub label: String,
    pub op: Work,
    pub kind: BlockType,
    pub runs_as: RunsAs,
    /// Written to the step's `call.json`; the engine reads [`CallArgs`] from it.
    pub args: Map<String, Value>,
    /// Where a script asks for it, `file:line`.
    pub line: Option<String>,
}

impl Call {
    pub fn new(label: impl Into<String>, op: Work, args: &CallArgs) -> Call {
        let Ok(Value::Object(args)) = serde_json::to_value(args) else { unreachable!("call arguments serialise to an object") };
        Call { label: label.into(), op, kind: op.kind(), runs_as: op.runs_as(), args, line: None }
    }
}

/// The arguments the engine knows, each absent from the map when not given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallArgs {
    /// The role text of a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The model class of a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<String>,
    /// The step whose rejection this one repairs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_of: Option<RepairOf>,
    /// The reviewers of a review step with several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
}

impl CallArgs {
    /// Reads them from a call's arguments; keys the engine does not know are left alone.
    pub fn of(args: &Map<String, Value>) -> Result<CallArgs, String> {
        serde_json::from_value(Value::Object(args.clone())).map_err(|e| format!("the arguments of the call: {e}"))
    }
}

/// A rejecting step and what it did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairOf {
    pub block: String,
    pub attempt: u32,
    pub op: Work,
}

impl RepairOf {
    pub fn step(&self) -> StepRef {
        StepRef { block: self.block.clone(), attempt: self.attempt }
    }
}

/// The limit an ending names, as its `limit.hit` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limit {
    pub kind: LimitKind,
    pub block: String,
    pub value: u64,
}

/// How the build ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending {
    /// The label of the record step.
    pub label: String,
    pub outcome: Outcome,
    pub origin: Origin,
    pub question: Option<String>,
    pub limit: Option<Limit>,
    pub review_policy: ReviewPolicy,
    /// What a script asked for, if one did.
    pub asked: Option<Asked>,
}

/// The request of a script that ends its build, kept in the `call.json` of the record step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The arguments of the record step's call.
    pub args: Map<String, Value>,
    pub line: Option<String>,
}
