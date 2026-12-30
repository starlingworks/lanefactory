//! An [`Engine`] without agents, git or commands: every call succeeds unless a canned
//! result is set for its id. `check-lane` uses it for the dry run, the tests for everything
//! else.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::event::Snapshot;
use crate::replay::{CallRecord, FAILED, Request};
use crate::schema;
use crate::scripthost::{EndKind, Engine, Performed, Reply, StopReason};
use crate::sha256;

/// A result set for one call id.
#[derive(Debug, Clone)]
pub enum Canned {
    /// Result fields that replace the ordinary ones. `"ok": false` makes it a rejection;
    /// `"unchanged": true` leaves head where it is.
    Fields(Value),
    /// The agent cannot do the work.
    Failed(String),
    Stop(StopReason, String),
}

pub struct FakeEngine {
    base: Snapshot,
    /// The head before the first call.
    start: Snapshot,
    canned: BTreeMap<String, Canned>,
    /// How often each call was performed.
    pub effects: BTreeMap<String, u32>,
}

/// What the finished calls say about the commits, for `finish`.
#[derive(Default)]
struct Evidence {
    /// The newest check of each commit.
    checks: BTreeMap<String, bool>,
    /// The newest review of each label: the commit and whether it accepted it.
    reviews: BTreeMap<String, (String, bool)>,
}

impl Evidence {
    fn of(finished: &[CallRecord]) -> Evidence {
        let mut found = Evidence::default();
        for record in finished {
            let Some(outcome) = record.outcome().filter(|o| o.verdict != FAILED) else { continue };
            // Neither operation moves head, so the head after the call is the one it judged.
            let (head, ok) = (outcome.head.to_string(), outcome.verdict == "ok");
            match record.op.as_str() {
                "check" => {
                    found.checks.insert(head, ok);
                }
                "review" => {
                    let label = record.call.split('#').next().unwrap_or(&record.call);
                    found.reviews.insert(label.to_string(), (head, ok));
                }
                _ => {}
            }
        }
        found
    }
}

impl FakeEngine {
    pub fn new(base: &Snapshot, start: &Snapshot) -> FakeEngine {
        FakeEngine { base: base.clone(), start: start.clone(), canned: BTreeMap::new(), effects: BTreeMap::new() }
    }

    pub fn can(&mut self, call: &str, result: Canned) {
        self.canned.insert(call.to_string(), result);
    }

    fn finish(&self, request: &Request, head: &Snapshot, finished: &[CallRecord]) -> Performed {
        let refused = |m: &str| Performed::Stop { reason: StopReason::Refused, message: m.to_string() };
        if *head == self.base {
            return refused("finish needs a change, and head is still the base commit: end with lane.done() or lane.fail()");
        }
        let head = head.to_string();
        let Evidence { checks, reviews } = Evidence::of(finished);
        let wants_review = request.args.get("review") != Some(&json!(false));
        if reviews.values().any(|(at, ok)| !ok && (wants_review || *at == head)) {
            return refused("the newest review rejected the change: repair it and call lane.review() again before finish");
        }
        if wants_review && !reviews.values().any(|(at, _)| *at == head) {
            return refused("finish needs a review of the final commit: call lane.review() first, or write lane.finish(review=False)");
        }
        if checks.get(&head) == Some(&false) {
            return Performed::End { kind: EndKind::Fail, review: None, summary: "the tests do not pass at the final commit".into() };
        }
        let review = if wants_review { "ok" } else { "none" };
        Performed::End { kind: EndKind::Pass, review: Some(review.into()), summary: String::new() }
    }
}

/// The commit a made-up change leaves: the same for the same call on the same head.
fn commit_of(call: &str, head: &Snapshot) -> String {
    sha256::hex(format!("{call} on {head}").as_bytes())[..40].to_string()
}

fn text(request: &Request, arg: &str) -> String {
    request.args.get(arg).and_then(Value::as_str).unwrap_or("").to_string()
}

impl Engine for FakeEngine {
    fn perform(&mut self, request: &Request, head: &Snapshot, finished: &[CallRecord]) -> Performed {
        let call = request.call.as_str();
        *self.effects.entry(call.to_string()).or_insert(0) += 1;
        let canned = match self.canned.get(call) {
            Some(Canned::Failed(why)) => return Performed::Failed(why.clone()),
            Some(Canned::Stop(reason, message)) => return Performed::Stop { reason: *reason, message: message.clone() },
            Some(Canned::Fields(v)) => v.as_object().cloned().unwrap_or_default(),
            None => Map::new(),
        };
        let mut after = head.clone();
        let commits = match request.op.as_str() {
            "change" => canned.get("unchanged") != Some(&json!(true)),
            "run" => request.args.contains_key("commit") && canned.get("ok") != Some(&json!(false)),
            _ => false,
        };
        if commits && canned.get("files") != Some(&json!([])) {
            after = Snapshot::of_only_repo(&commit_of(call, head));
        }
        let files = if after == *head { json!([]) } else { json!(["changed.txt"]) };
        let commit = after.only_commit();
        let data = request.args.get("schema").map(schema::made_up);
        let fields = match request.op.as_str() {
            "design" => json!({"note": "# A made-up design\n"}),
            "author" => json!({"data": data.unwrap_or(json!({}))}),
            "change" => json!({"commit": commit, "files": files, "unchanged": after == *head, "data": data}),
            "check" => json!({"ok": true, "failures": []}),
            "review" => json!({"ok": true, "findings": []}),
            "run" => json!({"ok": true, "exit": 0, "timed_out": false, "output": "", "errors": "",
                "path": format!("{call}/output.txt"), "commit": commit, "files": files}),
            "reset" => {
                let to = request.args.get("to").cloned().unwrap_or(Value::Null);
                after = match to {
                    Value::String(commit) => Snapshot::of_only_repo(&commit),
                    map => match serde_json::from_value(map) {
                        Ok(s) => s,
                        Err(e) => return Performed::Stop { reason: StopReason::Refused, message: format!("reset: {e}") },
                    },
                };
                json!({})
            }
            "finish" => return self.finish(request, head, finished),
            "done" if *head != self.start => {
                let message = "done needs head where the build started: call lane.reset() first, or end with lane.finish()";
                return Performed::Stop { reason: StopReason::Refused, message: message.into() };
            }
            "done" => return Performed::End { kind: EndKind::Done, review: None, summary: text(request, "summary") },
            "fail" => return Performed::End { kind: EndKind::Fail, review: None, summary: text(request, "reason") },
            other => return Performed::Stop { reason: StopReason::Refused, message: format!("unknown operation {other}") },
        };
        let mut fields = fields.as_object().cloned().unwrap_or_default();
        fields.extend(canned);
        let ok = fields.get("ok") != Some(&json!(false));
        let verdict = if ok { "ok" } else { "rejected" };
        Performed::Value(Reply { verdict: verdict.into(), summary: String::new(), fields, head: after })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::{CallState, Outcome};

    fn request(call: &str, op: &str, args: Value) -> Request {
        Request { call: call.into(), op: op.into(), args: args.as_object().unwrap().clone(), line: None }
    }

    fn call(e: &mut FakeEngine, call: &str, op: &str, args: Value, head: &Snapshot) -> Performed {
        e.perform(&request(call, op, args), head, &[])
    }

    fn finished(call: &str, op: &str, args: Value, verdict: &str, head: &Snapshot) -> CallRecord {
        let (outcome, _) = Outcome::split(call, verdict, "", Map::new(), head.clone());
        CallRecord { state: CallState::Finished(outcome), ..CallRecord::open(&request(call, op, args)) }
    }

    fn value(p: Performed) -> Reply {
        match p {
            Performed::Value(r) => r,
            other => panic!("no value: {other:?}"),
        }
    }

    #[test]
    fn finish_needs_a_change_and_an_accepting_review_of_it() {
        let base = Snapshot::of_only_repo("b");
        let mut e = FakeEngine::new(&base, &base);
        let refused = |p: Performed, fix: &str| match p {
            Performed::Stop { reason: StopReason::Refused, message } => assert!(message.contains(fix), "{message}"),
            other => panic!("not refused: {other:?}"),
        };
        refused(call(&mut e, "finish", "finish", json!({}), &base), "lane.done()");
        let head = value(call(&mut e, "implement", "change", json!({}), &base)).head;
        assert_ne!(head, base);
        refused(call(&mut e, "finish", "finish", json!({}), &head), "lane.finish(review=False)");
        refused(call(&mut e, "done", "done", json!({"summary": "x"}), &head), "lane.reset()");
        assert_eq!(
            call(&mut e, "finish", "finish", json!({"review": false}), &head),
            Performed::End { kind: EndKind::Pass, review: Some("none".into()), summary: String::new() }
        );

        let mut done = vec![finished("review", "review", json!({}), "rejected", &head)];
        let mut finish = |args: Value, done: &[CallRecord]| e.perform(&request("finish", "finish", args), &head, done);
        refused(finish(json!({}), &done), "rejected");
        refused(finish(json!({"review": false}), &done), "rejected");
        // An open review says nothing yet.
        done.push(CallRecord::open(&request("review#2", "review", json!({}))));
        refused(finish(json!({}), &done), "rejected");
        done[1] = finished("review#2", "review", json!({}), "ok", &head);
        let pass = Performed::End { kind: EndKind::Pass, review: Some("ok".into()), summary: String::new() };
        assert_eq!(finish(json!({}), &done), pass);

        done.push(finished("verify", "check", json!({}), "rejected", &head));
        assert!(matches!(finish(json!({}), &done), Performed::End { kind: EndKind::Fail, .. }));
    }

    #[test]
    fn data_is_made_up_from_the_schema() {
        let base = Snapshot::of_only_repo("b");
        let mut e = FakeEngine::new(&base, &base);
        let schema = json!({"type": "object", "properties": {"parts": {"type": "array", "items": {"type": "string"}}}});
        for op in ["author", "change"] {
            let data = value(call(&mut e, op, op, json!({"schema": schema}), &base)).fields["data"].clone();
            assert_eq!((data["parts"].as_array().map(Vec::len), schema::misfits(&schema, &data, "data", 9)), (Some(1), vec![]), "{op}");
        }
        assert_eq!(value(call(&mut e, "plain", "change", json!({}), &base)).fields["data"], Value::Null);
    }

    #[test]
    fn only_changes_commits_and_resets_move_head() {
        let base = Snapshot::of_only_repo("b");
        let mut e = FakeEngine::new(&base, &base);
        for (op, args) in [("design", json!({})), ("author", json!({})), ("check", json!({})), ("review", json!({})), ("run", json!({}))] {
            assert_eq!(value(call(&mut e, op, op, args, &base)).head, base, "{op}");
        }
        let updated = value(call(&mut e, "update", "run", json!({"commit": "Update"}), &base));
        assert_eq!(updated.fields["files"], json!(["changed.txt"]));
        assert_eq!(value(call(&mut e, "reset", "reset", json!({"to": base}), &updated.head)).head, base);
        e.can("implement", Canned::Fields(json!({"unchanged": true})));
        assert_eq!(value(call(&mut e, "implement", "change", json!({}), &base)).head, base);
    }
}
