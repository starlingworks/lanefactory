//! The Claude Code `stream-json` parser (contract section 7, "Usage parse", "How a hook
//! stop appears", "How refusals appear"): the session id, the usage of each message id,
//! and the closing `result` event with its `terminal_reason` and `permission_denials[]`.
//! The core sees what [`crate::claude::parse_stream`] takes from it.
//!
//! The parser reads the raw `stream.jsonl` a session wrote. It never fails: a complete
//! line that is not a JSON object is counted and skipped, and bytes after the last newline
//! that do not parse are reported as a torn tail (the process was stopped mid-write).

use std::io::{self, BufRead};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

use crate::runtime::UsageLimit;

/// Token counts of one message or of the whole session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    fn of(usage: Option<&Value>) -> Self {
        let n = |k: &str| usage.and_then(|u| u.get(k)).and_then(Value::as_u64).unwrap_or(0);
        Self { input: n("input_tokens"), cache_read: n("cache_read_input_tokens"), cache_write: n("cache_creation_input_tokens"), output: n("output_tokens") }
    }
}

/// The usage of one message id, from the last `assistant` event that carried it (the
/// per-event `output_tokens` is provisional; a later event for the same id supersedes it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageUsage {
    pub message_id: String,
    pub tokens: Tokens,
}

/// One entry of `result.permission_denials[]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Denial {
    pub tool_name: String,
    pub tool_use_id: String,
    pub tool_input: Value,
}

/// The closing `result` event (the last one in the stream).
#[derive(Debug, Clone, PartialEq)]
pub struct FinalResult {
    pub subtype: Option<String>,
    pub is_error: bool,
    /// `hook_stopped` when the result hook ended the session.
    pub terminal_reason: Option<String>,
    pub stop_reason: Option<String>,
    pub num_turns: Option<u64>,
    /// `result.usage`: the session totals, including the final output counts.
    pub totals: Tokens,
    pub permission_denials: Vec<Denial>,
}

/// What a stream says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamSummary {
    /// From `system/init`, else the first event that carries one.
    pub session_id: Option<String>,
    /// `system/init.claude_code_version`.
    pub cli_version: Option<String>,
    /// `system/init.model`.
    pub model: Option<String>,
    /// One entry per message id, in the order the ids first appeared.
    pub messages: Vec<MessageUsage>,
    pub result: Option<FinalResult>,
    /// Bytes after the last newline that are not a JSON object.
    pub torn_tail: bool,
    /// Complete lines that are not a JSON object.
    pub bad_lines: usize,
    /// The account's usage limit ([`usage_limit`]).
    pub usage_limit: Option<UsageLimit>,
}

impl StreamSummary {
    /// The sum of the per-message usage (output counts provisional).
    pub fn message_totals(&self) -> Tokens {
        self.messages.iter().fold(Tokens::default(), |a, m| Tokens {
            input: a.input + m.tokens.input,
            cache_read: a.cache_read + m.tokens.cache_read,
            cache_write: a.cache_write + m.tokens.cache_write,
            output: a.output + m.tokens.output,
        })
    }
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

/// The last second of the year 9999: a later `resetsAt` is no time in epoch seconds.
const MAX_EPOCH_S: f64 = 253_402_300_799.0;

/// Whether `v` says that the account's usage limit is reached. Inferred: no real stream
/// that ended at a limit was available, so the rules are narrow and anything else is not a
/// limit. Either of:
/// - a `rate_limit_event` whose top-level `rate_limit_info.status` is `rejected`, with its
///   `resetsAt` (epoch seconds). `overageStatus` is not looked at (allowed events carry
///   `rejected` there too) and `allowed_warning` is not a limit;
/// - an `assistant` event the CLI made itself (`message.model` `<synthetic>`) with `error`
///   `rate_limit` and a text, which is the message, unless that says "not your usage limit"
///   (a short throttle by the server has the same error).
fn usage_limit(v: &Value) -> Option<UsageLimit> {
    match v.get("type")?.as_str()? {
        "rate_limit_event" => {
            let info = v.get("rate_limit_info")?;
            if info.get("status")?.as_str()? != "rejected" {
                return None;
            }
            let at = info.get("resetsAt").and_then(Value::as_f64).filter(|s| (0.0..=MAX_EPOCH_S).contains(s));
            let resets = at.map(|s| crate::util::rfc3339_ms(UNIX_EPOCH + Duration::from_secs(s as u64)));
            Some(UsageLimit::new(None, resets.as_deref()))
        }
        "assistant" => {
            let msg = v.get("message")?;
            if v.get("error")?.as_str()? != "rate_limit" || msg.get("model")?.as_str()? != "<synthetic>" {
                return None;
            }
            let texts: Vec<&str> = msg.get("content")?.as_array()?.iter().filter_map(|c| c.get("text")?.as_str()).collect();
            let text = texts.join(" ");
            let limit = UsageLimit::new(Some(&text), None);
            (!text.contains("not your usage limit") && limit.message.is_some()).then_some(limit)
        }
        _ => None,
    }
}

/// Whether `v` is a `rate_limit_event` whose top-level `rate_limit_info.status` is
/// `allowed` or `allowed_warning`: the session may go on.
fn recovered(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("rate_limit_event")
        && matches!(v.pointer("/rate_limit_info/status").and_then(Value::as_str), Some("allowed" | "allowed_warning"))
}

/// Parses a whole stream held in memory.
pub fn parse(bytes: &[u8]) -> StreamSummary {
    parse_reader(bytes).expect("reading a slice cannot fail")
}

/// Parses a stream line by line; at most one line is held in memory.
pub fn parse_reader<R: BufRead>(mut r: R) -> io::Result<StreamSummary> {
    let mut s = StreamSummary::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            return Ok(s);
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        // A last event written whole but without its newline still counts.
        let complete = line.last() == Some(&b'\n');
        match serde_json::from_slice::<Value>(&line) {
            Ok(v) if v.is_object() => s.event(&v),
            _ if complete => s.bad_lines += 1,
            _ => s.torn_tail = true,
        }
    }
}

impl StreamSummary {
    fn event(&mut self, v: &Value) {
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let subtype = v.get("subtype").and_then(Value::as_str);
        if kind == "system" && subtype == Some("init") {
            if let Some(id) = str_of(v, "session_id") {
                self.session_id = Some(id);
            }
            // A later init without the fields keeps what an earlier one said.
            if let Some(version) = str_of(v, "claude_code_version") {
                self.cli_version = Some(version);
            }
            if let Some(model) = str_of(v, "model") {
                self.model = Some(model);
            }
        } else if self.session_id.is_none() {
            self.session_id = str_of(v, "session_id");
        }
        if let Some(limit) = usage_limit(v) {
            self.usage_limit = Some(limit.or(self.usage_limit.take()));
        } else if recovered(v) {
            // Only a `rate_limit_event` gives a limit without a message: the session got
            // past that one. The CLI's own message stays.
            self.usage_limit = self.usage_limit.take().filter(|l| l.message.is_some());
        }
        match kind {
            "assistant" => {
                let Some(msg) = v.get("message") else { return };
                let Some(id) = str_of(msg, "id") else { return };
                // No usage object, no usage to record (not an all-zero one).
                let Some(usage) = msg.get("usage").filter(|u| u.is_object()) else { return };
                let tokens = Tokens::of(Some(usage));
                match self.messages.iter_mut().find(|m| m.message_id == id) {
                    Some(m) => m.tokens = tokens,
                    None => self.messages.push(MessageUsage { message_id: id, tokens }),
                }
            }
            "result" => {
                let permission_denials = v
                    .get("permission_denials")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|d| Denial {
                                tool_name: str_of(d, "tool_name").unwrap_or_default(),
                                tool_use_id: str_of(d, "tool_use_id").unwrap_or_default(),
                                tool_input: d.get("tool_input").cloned().unwrap_or(Value::Null),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.result = Some(FinalResult {
                    subtype: subtype.map(str::to_string),
                    is_error: v.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                    terminal_reason: str_of(v, "terminal_reason"),
                    stop_reason: str_of(v, "stop_reason"),
                    num_turns: v.get("num_turns").and_then(Value::as_u64),
                    totals: Tokens::of(v.get("usage")),
                    permission_denials,
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: serde_json::Value) -> String {
        format!("{v}\n")
    }

    fn assistant(id: &str, out: u64) -> String {
        line(serde_json::json!({"type":"assistant","session_id":"s1","message":{"id":id,"usage":{
            "input_tokens":2,"cache_read_input_tokens":10,"cache_creation_input_tokens":5,"output_tokens":out}}}))
    }

    #[test]
    fn last_event_of_a_message_wins_and_order_is_first_seen() {
        let text = [assistant("m1", 3), assistant("m2", 4), assistant("m1", 9)].concat();
        let s = parse(text.as_bytes());
        assert_eq!(s.session_id.as_deref(), Some("s1"));
        let ids: Vec<_> = s.messages.iter().map(|m| (m.message_id.as_str(), m.tokens.output)).collect();
        assert_eq!(ids, [("m1", 9), ("m2", 4)]);
        assert_eq!(s.message_totals().cache_read, 20);
        assert!(s.result.is_none());
    }

    #[test]
    fn torn_tail_and_bad_lines() {
        let mut text = assistant("m1", 1);
        text.push_str("not json\n");
        text.push_str(r#"{"type":"assistant","message":{"id":"m2""#);
        let s = parse(text.as_bytes());
        assert!(s.torn_tail);
        assert_eq!(s.bad_lines, 1);
        assert_eq!(s.messages.len(), 1);
        // A whole object without its newline is not torn.
        let s = parse(assistant("m3", 1).trim_end().as_bytes());
        assert!(!s.torn_tail);
        assert_eq!(s.messages.len(), 1);
        assert_eq!(parse(b""), StreamSummary::default());
    }

    #[test]
    fn a_later_init_keeps_known_fields_and_usage_needs_a_usage_object() {
        let text = [
            line(serde_json::json!({"type":"system","subtype":"init","session_id":"s1","claude_code_version":"2.1.352","model":"m"})),
            line(serde_json::json!({"type":"system","subtype":"init","session_id":"s2"})),
            line(serde_json::json!({"type":"assistant","message":{"id":"m0"}})),
            assistant("m1", 1),
        ]
        .concat();
        let s = parse(text.as_bytes());
        assert_eq!(s.session_id.as_deref(), Some("s2"), "the newest init's id");
        assert_eq!((s.cli_version.as_deref(), s.model.as_deref()), (Some("2.1.352"), Some("m")));
        let ids: Vec<_> = s.messages.iter().map(|m| m.message_id.as_str()).collect();
        assert_eq!(ids, ["m1"], "an assistant event without usage adds no message");
    }

    #[test]
    fn the_usage_limit_and_what_is_not_one() {
        let of = |events: &[Value]| parse(events.iter().map(|v| line(v.clone())).collect::<String>().as_bytes()).usage_limit;
        let rate = |info: Value| serde_json::json!({"type":"rate_limit_event","rate_limit_info":info,"session_id":"s"});
        let said = |error: &str, model: &str, text: &str| serde_json::json!({"type":"assistant","error":error,"message":{"id":"m","model":model,"content":[{"type":"text","text":text}]}});
        let limit = |message: Option<&str>, resets: Option<&str>| Some(UsageLimit { message: message.map(Into::into), resets: resets.map(Into::into) });
        let rejected = rate(serde_json::json!({"status":"rejected","resetsAt":1798250400,"rateLimitType":"seven_day"}));
        let resets = Some("2026-12-26T02:00:00.000Z");
        assert_eq!(of(std::slice::from_ref(&rejected)), limit(None, resets));
        for odd in [serde_json::json!("soon"), Value::Null, serde_json::json!(-1), serde_json::json!(1.8e18)] {
            assert_eq!(of(&[rate(serde_json::json!({"status":"rejected","resetsAt":odd}))]), limit(None, None), "{odd}");
        }
        for text in ["You've hit your weekly limit · resets 2am (Europe/Berlin)", "You've hit your monthly spend limit", "You're out of usage credits"] {
            let e = said("rate_limit", "<synthetic>", text);
            assert_eq!(of(std::slice::from_ref(&e)), limit(Some(text), None));
            // Each form adds what the other does not say, in both orders.
            assert_eq!(of(&[rejected.clone(), e.clone()]), limit(Some(text), resets));
            assert_eq!(of(&[e, rejected.clone()]), limit(Some(text), resets));
        }
        for not in [
            rate(serde_json::json!({"status":"allowed","overageStatus":"rejected","resetsAt":1798250400})),
            rate(serde_json::json!({"status":"allowed_warning","resetsAt":1798250400})),
            rate(serde_json::json!({"overage":{"status":"rejected"}})),
            serde_json::json!({"type":"rate_limit_event","status":"rejected"}),
            said("rate_limit", "<synthetic>", "Server is temporarily limiting requests (not your usage limit)"),
            said("rate_limit", "claude-opus-5-5", "You've hit your weekly limit"),
            said("overloaded", "<synthetic>", "You've hit your weekly limit"),
            said("rate_limit", "<synthetic>", ""),
            serde_json::json!({"type":"user","error":"rate_limit","message":{"model":"<synthetic>","content":[{"text":"limit"}]}}),
        ] {
            assert_eq!(of(std::slice::from_ref(&not)), None, "{not}");
        }
        for name in ["hook-stop.jsonl", "refusals.jsonl"] {
            assert_eq!(parse(&fixture(name)).usage_limit, None, "{name}");
        }
    }

    #[test]
    fn a_later_allowed_event_drops_only_the_limit_of_a_rejected_event() {
        let of = |events: &[Value]| parse(events.iter().map(|v| line(v.clone())).collect::<String>().as_bytes()).usage_limit;
        let rate = |status: &str| serde_json::json!({"type":"rate_limit_event","rate_limit_info":{"status":status,"resetsAt":1798250400},"session_id":"s"});
        let text = "You've hit your weekly limit";
        let said =
            serde_json::json!({"type":"assistant","error":"rate_limit","message":{"id":"m","model":"<synthetic>","content":[{"type":"text","text":text}]}});
        let resets = Some("2026-12-26T02:00:00.000Z".to_string());
        for status in ["allowed", "allowed_warning"] {
            assert_eq!(of(&[rate("rejected"), rate(status)]), None, "{status}");
            assert_eq!(of(&[said.clone(), rate(status)]), Some(UsageLimit { message: Some(text.into()), resets: None }), "{status}");
            let both = Some(UsageLimit { message: Some(text.into()), resets: resets.clone() });
            assert_eq!(of(&[rate("rejected"), said.clone(), rate(status)]), both, "{status}");
            // A rejection after the recovery is a limit again.
            assert_eq!(of(&[rate("rejected"), rate(status), rate("rejected")]), Some(UsageLimit { message: None, resets: resets.clone() }));
        }
    }

    #[test]
    fn edge_cases() {
        let result = |subtype: &str, denials: serde_json::Value| line(serde_json::json!({"type":"result","subtype":subtype,"permission_denials":denials}));
        // (name, input, bad_lines, torn_tail, session id, message ids, result subtype)
        type Case<'a> = (&'a str, Vec<u8>, usize, bool, Option<&'a str>, Vec<&'a str>, Option<&'a str>);
        let cases: Vec<Case> = vec![
            ("non-object JSON lines", b"[1]\n3\n\"s\"\nnull\n".to_vec(), 4, false, None, vec![], None),
            ("non-object tail", b"[1]".to_vec(), 0, true, None, vec![], None),
            (
                "invalid UTF-8 line",
                [&b"{\"type\":\"x\",\"session_id\":\"\xff\"}\n"[..], assistant("m1", 1).as_bytes()].concat(),
                1,
                false,
                Some("s1"),
                vec!["m1"],
                None,
            ),
            ("CRLF line ends", assistant("m1", 1).replace('\n', "\r\n").into_bytes(), 0, false, Some("s1"), vec!["m1"], None),
            (
                "two results, last wins",
                [result("first", serde_json::json!([])), result("second", serde_json::json!([]))].concat().into_bytes(),
                0,
                false,
                None,
                vec![],
                Some("second"),
            ),
            (
                "no init: first event with an id",
                [
                    line(serde_json::json!({"type":"user"})),
                    line(serde_json::json!({"type":"user","session_id":"s2"})),
                    line(serde_json::json!({"type":"user","session_id":"s3"})),
                ]
                .concat()
                .into_bytes(),
                0,
                false,
                Some("s2"),
                vec![],
                None,
            ),
        ];
        for (name, input, bad, torn, sid, ids, subtype) in cases {
            let s = parse(&input);
            assert_eq!((s.bad_lines, s.torn_tail), (bad, torn), "{name}");
            assert_eq!(s.session_id.as_deref(), sid, "{name}");
            assert_eq!(s.messages.iter().map(|m| m.message_id.as_str()).collect::<Vec<_>>(), ids, "{name}");
            assert_eq!(s.result.as_ref().and_then(|r| r.subtype.as_deref()), subtype, "{name}");
        }
        // Denials with missing keys keep their place with empty values.
        let s = parse(result("success", serde_json::json!([{"tool_name":"Bash"}, {}])).as_bytes());
        let d = &s.result.unwrap().permission_denials;
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].tool_name.as_str(), d[0].tool_use_id.as_str(), &d[0].tool_input), ("Bash", "", &Value::Null));
        assert_eq!((d[1].tool_name.as_str(), d[1].tool_use_id.as_str()), ("", ""));
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream").join(name)).unwrap()
    }

    fn usage_of(s: &StreamSummary) -> Vec<(&str, u64, u64, u64, u64)> {
        s.messages.iter().map(|m| (m.message_id.as_str(), m.tokens.input, m.tokens.cache_read, m.tokens.cache_write, m.tokens.output)).collect()
    }

    #[test]
    fn hook_stop_fixture() {
        let s = parse(&fixture("hook-stop.jsonl"));
        assert_eq!(s.session_id.as_deref(), Some("11111111-0000-4000-8000-000000000001"));
        assert_eq!((s.cli_version.as_deref(), s.model.as_deref()), (Some("2.1.352"), Some("claude-opus-5-5")));
        assert_eq!((s.bad_lines, s.torn_tail), (0, false));
        assert_eq!(usage_of(&s), [("msg_01Example000000000000001", 2, 0, 3553, 24), ("msg_01Example000000000000002", 2, 3553, 61, 24)]);
        let r = s.result.unwrap();
        assert_eq!(
            (r.subtype.as_deref(), r.is_error, r.terminal_reason.as_deref(), r.stop_reason.as_deref(), r.num_turns),
            (Some("success"), false, Some("hook_stopped"), Some("tool_use"), Some(3))
        );
        assert_eq!(r.totals, Tokens { input: 4, cache_read: 3553, cache_write: 3614, output: 108 });
        assert!(r.permission_denials.is_empty());
    }

    #[test]
    fn the_reader_parses_like_the_slice() {
        for name in ["hook-stop.jsonl", "refusals.jsonl"] {
            let bytes = fixture(name);
            assert_eq!(parse_reader(std::io::BufReader::with_capacity(7, &bytes[..])).unwrap(), parse(&bytes), "{name}");
        }
        let mut torn = assistant("m1", 1);
        torn.push_str("bad\n{\"type\"");
        assert_eq!(parse_reader(std::io::BufReader::with_capacity(3, torn.as_bytes())).unwrap(), parse(torn.as_bytes()));
    }

    #[test]
    fn refusals_fixture() {
        let s = parse(&fixture("refusals.jsonl"));
        assert_eq!(s.session_id.as_deref(), Some("22222222-0000-4000-8000-000000000002"));
        assert_eq!(s.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!((s.bad_lines, s.torn_tail), (0, false));
        assert_eq!(s.messages.len(), 8, "one per message id");
        let thinking = s.messages.iter().find(|m| m.message_id == "msg_01Example000000000000004").unwrap();
        assert_eq!((thinking.tokens.cache_read, thinking.tokens.cache_write, thinking.tokens.output), (3578, 235, 7));
        let r = s.result.unwrap();
        assert_eq!((r.terminal_reason.as_deref(), r.num_turns), (Some("hook_stopped"), Some(9)));
        assert_eq!(r.totals, Tokens { input: 16, cache_read: 33639, cache_write: 1959, output: 1038 });
        let names: Vec<&str> = r.permission_denials.iter().map(|d| d.tool_name.as_str()).collect();
        assert_eq!(names, ["Bash", "Read", "Bash", "Bash"]);
        assert_eq!(r.permission_denials[3].tool_input["command"], "cat secret.txt");
    }
}
