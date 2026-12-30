//! The replay rules of lane scripts (`docs/lane-scripts.md`, section 4), as pure functions
//! over the records of a build's calls: no I/O, no process, no clock. The records are
//! reached through [`Records`]; [`MemRecords`] keeps them in memory.
//!
//! A resumed script runs again from the top. Its finished calls must come in the recorded
//! order with the same id, operation and arguments, and are answered from the records; only
//! then is a new call accepted. Any difference stops the run before new work.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::event::Snapshot;
use crate::sha256;

/// The result fields that are always kept as files, and their file extensions. `data` is
/// JSON, the others are texts.
const FILE_FIELDS: [(&str, &str); 4] = [("output", "txt"), ("errors", "txt"), ("data", "json"), ("note", "md")];

/// The verdict of a call whose agent could not do the work; it replays as `Failed`.
pub const FAILED: &str = "failed";

/// One request of the script.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// The call id: scope path and label, `#n` from the second use on.
    pub call: String,
    pub op: String,
    pub args: Map<String, Value>,
    /// `file:line` of the call in the script's folder.
    pub line: Option<String>,
}

/// A result file: the field it holds, its path in the records and its content's SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub field: String,
    pub path: String,
    pub sha256: String,
}

/// The recorded end of a call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub verdict: String,
    pub summary: String,
    /// The small fields of the result; the large ones are in `files`.
    pub fields: Map<String, Value>,
    pub files: Vec<FileRef>,
    /// The build's head after the call.
    pub head: Snapshot,
}

impl Outcome {
    /// The outcome of `call`, with the file fields of `fields` taken out, and the contents
    /// of those files in the order of `files`.
    pub fn split(call: &str, verdict: &str, summary: &str, mut fields: Map<String, Value>, head: Snapshot) -> (Outcome, Vec<Vec<u8>>) {
        let (mut files, mut contents) = (Vec::new(), Vec::new());
        for (field, ext) in FILE_FIELDS {
            let bytes = match fields.get(field) {
                None | Some(Value::Null) => continue,
                Some(Value::String(s)) if field != "data" => s.clone().into_bytes(),
                Some(v) => v.to_string().into_bytes(),
            };
            fields.remove(field);
            files.push(FileRef { field: field.into(), path: format!("{call}/{field}.{ext}"), sha256: sha256::hex(&bytes) });
            contents.push(bytes);
        }
        (Outcome { verdict: verdict.into(), summary: summary.into(), fields, files, head }, contents)
    }
}

/// Reads the files of `call`'s outcome through `read` and compares each with its SHA-256;
/// returns all fields of the result, those of the files included.
pub fn check_files(call: &str, outcome: &Outcome, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<Map<String, Value>, Mismatch> {
    let mut fields = outcome.fields.clone();
    for f in &outcome.files {
        let changed = || Mismatch::ChangedFile { call: call.into(), path: f.path.clone() };
        let bytes = read(&f.path).map_err(|_| changed())?;
        if sha256::hex(&bytes) != f.sha256 {
            return Err(changed());
        }
        let value = if f.field == "data" {
            serde_json::from_slice(&bytes).map_err(|_| changed())?
        } else {
            Value::String(String::from_utf8(bytes).map_err(|_| changed())?)
        };
        fields.insert(f.field.clone(), value);
    }
    Ok(fields)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CallState {
    /// Asked for and not finished: the run ended during the call.
    Open,
    Finished(Outcome),
}

/// One call of a build. Only the last record may be open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallRecord {
    pub call: String,
    pub op: String,
    pub args_sha256: String,
    pub args: Map<String, Value>,
    pub line: Option<String>,
    pub state: CallState,
    /// The result was kept although the call's arguments changed (`--keep-changed`).
    pub kept: bool,
    /// The hashes of the other arguments accepted for it before.
    #[serde(default)]
    pub accepted: Vec<String>,
}

impl CallRecord {
    /// The open record of `request`.
    pub fn open(request: &Request) -> CallRecord {
        CallRecord {
            call: request.call.clone(),
            op: request.op.clone(),
            args_sha256: args_sha256(&request.args),
            args: request.args.clone(),
            line: request.line.clone(),
            state: CallState::Open,
            kept: false,
            accepted: vec![],
        }
    }

    pub fn outcome(&self) -> Option<&Outcome> {
        match &self.state {
            CallState::Finished(o) => Some(o),
            CallState::Open => None,
        }
    }
}

/// The SHA-256 of [`canonical_args`].
pub fn args_sha256(args: &Map<String, Value>) -> String {
    sha256::hex(canonical_args(args).as_bytes())
}

/// The arguments as canonical JSON: keys sorted at every level, no white space. These are the
/// bytes of a build's `call.json`.
pub fn canonical_args(args: &Map<String, Value>) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let sorted: BTreeMap<&String, &Value> = m.iter().collect();
                out.push('{');
                for (i, (k, v)) in sorted.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(v, out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(v, out);
                }
                out.push(']');
            }
            scalar => out.push_str(&scalar.to_string()),
        }
    }
    let mut text = String::new();
    write(&Value::Object(args.clone()), &mut text);
    text
}

/// The records of one build's calls, in the order they were asked for. The errors are
/// failures of the store, not of the script.
pub trait Records {
    fn calls(&self) -> &[CallRecord];
    /// The content of a result file, by [`FileRef::path`].
    fn read_file(&self, path: &str) -> Result<Vec<u8>, String>;
    /// Appends an open record. When the last record is open, this is its next attempt and
    /// replaces it.
    fn open(&mut self, record: CallRecord) -> Result<(), String>;
    /// Finishes the open record; `contents` are the files of `outcome.files`, in order.
    fn finish(&mut self, outcome: Outcome, contents: Vec<Vec<u8>>) -> Result<(), String>;
    /// Removes the open record: the script no longer asks for that call.
    fn drop_open(&mut self) -> Result<(), String>;
    /// Keeps the first `keep` records ([`rewind`]).
    fn truncate(&mut self, keep: usize) -> Result<(), String>;
    /// Marks the record at `index` as kept with changed arguments.
    fn mark_kept(&mut self, index: usize) -> Result<(), String>;
}

/// Records in memory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemRecords {
    pub calls: Vec<CallRecord>,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl MemRecords {
    fn pop_open(&mut self) {
        if self.calls.last().is_some_and(|c| c.state == CallState::Open) {
            self.calls.pop();
        }
    }
}

impl Records for MemRecords {
    fn calls(&self) -> &[CallRecord] {
        &self.calls
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, String> {
        self.files.get(path).cloned().ok_or_else(|| format!("no file {path}"))
    }

    fn open(&mut self, record: CallRecord) -> Result<(), String> {
        self.pop_open();
        self.calls.push(record);
        Ok(())
    }

    fn finish(&mut self, outcome: Outcome, contents: Vec<Vec<u8>>) -> Result<(), String> {
        let last = self.calls.last_mut().filter(|c| c.state == CallState::Open).ok_or("no call is open")?;
        self.files.extend(outcome.files.iter().map(|f| f.path.clone()).zip(contents));
        last.state = CallState::Finished(outcome);
        Ok(())
    }

    fn drop_open(&mut self) -> Result<(), String> {
        self.pop_open();
        Ok(())
    }

    fn truncate(&mut self, keep: usize) -> Result<(), String> {
        for gone in self.calls.drain(keep.min(self.calls.len())..) {
            for f in gone.outcome().map_or(&[][..], |o| &o.files) {
                self.files.remove(&f.path);
            }
        }
        Ok(())
    }

    fn mark_kept(&mut self, index: usize) -> Result<(), String> {
        self.calls.get_mut(index).ok_or("no such record")?.kept = true;
        Ok(())
    }
}

/// A difference between the script and the records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// A finished call is asked for with other arguments; `keys` are the ones that differ.
    ChangedArguments { call: String, line: Option<String>, keys: Vec<String> },
    /// The finished call `expected` should come next. The script asked for `got` (id and
    /// operation) instead, or ended (`None`).
    DifferentCall { expected: (String, String), got: Option<(String, String)> },
    /// A result file is missing or not what was recorded.
    ChangedFile { call: String, path: String },
}

impl Mismatch {
    /// The finished call at which script and records part.
    pub fn call(&self) -> &str {
        match self {
            Mismatch::ChangedArguments { call, .. } | Mismatch::ChangedFile { call, .. } => call,
            Mismatch::DifferentCall { expected: (call, _), .. } => call,
        }
    }
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mismatch::ChangedArguments { call, keys, .. } => {
                write!(f, "the finished call {call} is asked for with other arguments: {}", keys.join(", "))
            }
            Mismatch::DifferentCall { expected: (call, op), got: Some((c, o)) } => {
                write!(f, "the script asks for {c} ({o}) where the finished call {call} ({op}) is recorded")
            }
            Mismatch::DifferentCall { expected: (call, op), got: None } => {
                write!(f, "the script ended before the finished call {call} ({op})")
            }
            Mismatch::ChangedFile { call, path } => write!(f, "the result file {path} of the finished call {call} is missing or changed"),
        }
    }
}

/// What to do with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Finished before: answer from the record.
    Answer,
    /// Finished before with other arguments, accepted: answer from the record, marked kept.
    AnswerKept,
    /// The open call again, with the arguments given now.
    Rerun,
    /// Another call where the open one stood: drop the open record, then run the call.
    DropOpen,
    /// After all records: run the call.
    Run,
    Mismatch(Mismatch),
}

/// Decides about the script's request number `position` (from 0) of this run. Other arguments
/// of a finished call are accepted with `keep_changed`, and when the record has them already.
pub fn decide(records: &[CallRecord], position: usize, request: &Request, keep_changed: bool) -> Decision {
    let Some(rec) = records.get(position) else {
        return Decision::Run;
    };
    let same_call = rec.call == request.call && rec.op == request.op;
    match (&rec.state, same_call) {
        (CallState::Open, true) => Decision::Rerun,
        (CallState::Open, false) => Decision::DropOpen,
        (CallState::Finished(_), false) => {
            Decision::Mismatch(Mismatch::DifferentCall { expected: (rec.call.clone(), rec.op.clone()), got: Some((request.call.clone(), request.op.clone())) })
        }
        (CallState::Finished(_), true) if rec.args_sha256 == args_sha256(&request.args) => Decision::Answer,
        (CallState::Finished(_), true) if keep_changed || rec.accepted.contains(&args_sha256(&request.args)) => Decision::AnswerKept,
        (CallState::Finished(_), true) => Decision::Mismatch(Mismatch::ChangedArguments {
            call: rec.call.clone(),
            line: request.line.clone(),
            keys: differing_keys(&rec.args, &request.args),
        }),
    }
}

fn differing_keys(a: &Map<String, Value>, b: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<String> = a.keys().chain(b.keys()).filter(|k| a.get(*k) != b.get(*k)).cloned().collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Checks the end of a script that made `position` requests: finished calls that it did not
/// ask for are a difference.
pub fn at_end(records: &[CallRecord], position: usize) -> Result<(), Mismatch> {
    match records.get(position) {
        Some(r) if r.outcome().is_some() => Err(Mismatch::DifferentCall { expected: (r.call.clone(), r.op.clone()), got: None }),
        _ => Ok(()),
    }
}

/// What `--from CALL` does to the records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewind {
    /// How many records stay.
    pub keep: usize,
    /// The head to go back to.
    pub head: Snapshot,
    /// The dropped calls, in order.
    pub dropped: Vec<String>,
}

/// Drops `call` and everything after it; `start_head` is the build's head before its first
/// call. Refused for an unknown call and for a build that ended `pass` or `done`.
pub fn rewind(records: &[CallRecord], call: &str, start_head: &Snapshot) -> Result<Rewind, String> {
    if let Some(CallRecord { op, state: CallState::Finished(o), .. }) = records.last()
        && matches!(op.as_str(), "finish" | "done")
        && o.verdict != "fail"
    {
        return Err(format!("the build ended {}; it cannot go back to {call}", o.verdict));
    }
    let keep = records.iter().position(|r| r.call == call).ok_or_else(|| format!("the build has no call {call}"))?;
    let head = records[..keep].iter().rev().find_map(CallRecord::outcome).map_or(start_head, |o| &o.head).clone();
    Ok(Rewind { keep, head, dropped: records[keep..].iter().map(|r| r.call.clone()).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snap(c: &str) -> Snapshot {
        Snapshot::of_only_repo(c)
    }

    fn req(call: &str, op: &str, args: Value) -> Request {
        Request { call: call.into(), op: op.into(), args: args.as_object().unwrap().clone(), line: Some("lane.py:3".into()) }
    }

    /// Three finished calls with heads c1 to c3, then an open one.
    fn records() -> MemRecords {
        let mut m = MemRecords::default();
        for (i, (call, op)) in [("implement", "change"), ("quick", "run"), ("implement#2", "change")].into_iter().enumerate() {
            m.open(CallRecord::open(&req(call, op, json!({"prompt": call})))).unwrap();
            let fields = json!({"ok": true, "output": "x\n", "data": {"b": 1}}).as_object().unwrap().clone();
            let (o, contents) = Outcome::split(call, "ok", "", fields, snap(&format!("c{}", i + 1)));
            m.finish(o, contents).unwrap();
        }
        m.open(CallRecord::open(&req("verify", "check", json!({})))).unwrap();
        m
    }

    #[test]
    fn arguments_hash_as_canonical_json() {
        let a: Map<String, Value> = serde_json::from_str(r#"{ "b": [1, {"z": 1, "a": "ü"}], "a": null }"#).unwrap();
        assert_eq!(args_sha256(&a), sha256::hex(r#"{"a":null,"b":[1,{"a":"ü","z":1}]}"#.as_bytes()));
        assert_eq!(args_sha256(&Map::new()), sha256::hex(b"{}"));
    }

    #[test]
    fn requests_are_decided_by_position() {
        let m = records();
        let r = m.calls();
        let first = req("implement", "change", json!({"prompt": "implement"}));
        assert_eq!(decide(r, 0, &first, false), Decision::Answer);
        assert_eq!(decide(r, 0, &first, true), Decision::Answer);
        assert_eq!(decide(r, 3, &req("verify", "check", json!({"at": "c"})), false), Decision::Rerun);
        assert_eq!(decide(r, 3, &req("verify", "run", json!({})), false), Decision::DropOpen);
        assert_eq!(decide(r, 3, &req("review", "review", json!({})), false), Decision::DropOpen);
        assert_eq!(decide(r, 4, &req("review", "review", json!({})), false), Decision::Run);
    }

    #[test]
    fn differences_name_the_call_and_the_arguments() {
        let m = records();
        let edited = req("quick", "run", json!({"prompt": "quick", "timeout_s": 5, "argv": ["a"]}));
        let Decision::Mismatch(why) = decide(m.calls(), 1, &edited, false) else { panic!() };
        assert_eq!(why, Mismatch::ChangedArguments { call: "quick".into(), line: Some("lane.py:3".into()), keys: vec!["argv".into(), "timeout_s".into()] });
        assert_eq!(why.to_string(), "the finished call quick is asked for with other arguments: argv, timeout_s");
        assert_eq!(decide(m.calls(), 1, &edited, true), Decision::AnswerKept);

        // Accepted once, the same arguments need no option again; any others do.
        let mut kept = m.clone();
        kept.calls[1].accepted = vec![args_sha256(&edited.args)];
        assert_eq!(decide(kept.calls(), 1, &edited, false), Decision::AnswerKept);
        assert_eq!(decide(kept.calls(), 1, &req("quick", "run", json!({"prompt": "quick"})), false), Decision::Answer);
        let other = req("quick", "run", json!({"prompt": "slow"}));
        assert!(matches!(decide(kept.calls(), 1, &other, false), Decision::Mismatch(_)));

        // Another id, or another operation under the same id, differs whatever is kept.
        for (call, op) in [("implement#2", "change"), ("quick", "check")] {
            let Decision::Mismatch(why) = decide(m.calls(), 1, &req(call, op, json!({})), true) else { panic!() };
            assert_eq!(why, Mismatch::DifferentCall { expected: ("quick".into(), "run".into()), got: Some((call.into(), op.into())) });
        }
    }

    #[test]
    fn a_script_that_ends_early_differs_while_finished_calls_remain() {
        let m = records();
        assert_eq!(at_end(m.calls(), 2), Err(Mismatch::DifferentCall { expected: ("implement#2".into(), "change".into()), got: None }));
        assert_eq!(at_end(m.calls(), 3), Ok(()), "the open call is no finished work");
        assert_eq!(at_end(m.calls(), 4), Ok(()));
    }

    #[test]
    fn large_fields_are_files_and_are_checked() {
        let mut m = records();
        let o = m.calls[1].outcome().unwrap().clone();
        assert_eq!(o.fields, *json!({"ok": true}).as_object().unwrap());
        assert_eq!(o.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["quick/output.txt", "quick/data.json"]);
        let whole = check_files("quick", &o, &|p| m.read_file(p)).unwrap();
        assert_eq!(whole, *json!({"ok": true, "output": "x\n", "data": {"b": 1}}).as_object().unwrap());

        m.files.insert("quick/output.txt".into(), b"y\n".to_vec());
        let changed = Err(Mismatch::ChangedFile { call: "quick".into(), path: "quick/output.txt".into() });
        assert_eq!(check_files("quick", &o, &|p| m.read_file(p)), changed);
        m.files.remove("quick/output.txt");
        assert_eq!(check_files("quick", &o, &|p| m.read_file(p)), changed);
    }

    #[test]
    fn rewind_drops_the_call_and_everything_after_it() {
        let mut m = records();
        let r = rewind(m.calls(), "implement#2", &snap("c0")).unwrap();
        assert_eq!(r, Rewind { keep: 2, head: snap("c2"), dropped: vec!["implement#2".into(), "verify".into()] });
        assert_eq!(rewind(m.calls(), "implement", &snap("c0")).unwrap().head, snap("c0"));
        assert_eq!(rewind(m.calls(), "nothing", &snap("c0")), Err("the build has no call nothing".into()));

        m.truncate(r.keep).unwrap();
        assert_eq!(m.calls.len(), 2);
        assert_eq!(m.files.len(), 4, "the files of dropped calls go too");
    }

    #[test]
    fn rewind_is_refused_after_a_pass_or_done_but_not_after_a_failure() {
        for (op, verdict, refused) in [("finish", "pass", true), ("done", "done", true), ("finish", "fail", false), ("fail", "fail", false)] {
            let mut m = records();
            m.open(CallRecord::open(&req(op, op, json!({})))).unwrap();
            let (o, contents) = Outcome::split(op, verdict, "", Map::new(), snap("c3"));
            m.finish(o, contents).unwrap();
            assert_eq!(rewind(m.calls(), "quick", &snap("c0")).is_err(), refused, "{op} {verdict}");
        }
    }
}
