//! Cache health of a build, for `show-build`: per session the first request's cache read
//! and write, the session's totals and the gap since the previous session ended; for the
//! build the share of input-side tokens read from the cache. Computed from the log alone:
//! `session.started` opens a session, its `usage` events (one per message id, appended in
//! the order the messages first appear in the stream, so the first is the first request)
//! and the closing `step.result` or `step.interrupted` of the same block and attempt
//! belong to it. The sessions of a review step with several reviewers are told apart by the
//! reviewer the events name. A runtime without per-request usage (Codex: one `usage` event per turn)
//! has neither a first request nor a request count. No cost or price is computed.
//!
//! [`add_launch_and_output`] then adds what `show-build` tells beyond the counts: the model
//! and effort of each session's launch (`session.started`) and its final output count,
//! read from the step folder's `stream.jsonl` by its runtime (the per-message counts of
//! the `usage` events are provisional and undercount output many times over).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use serde::Serialize;

use crate::event::{Event, EventData};
use crate::runtime::RuntimeId;
use crate::util::parse_rfc3339_ms;

/// Token counts as the `usage` events carry them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    fn add(&mut self, input: u64, cache_read: u64, cache_write: u64, output: u64) {
        self.input += input;
        self.cache_read += cache_read;
        self.cache_write += cache_write;
        self.output += output;
    }

    /// Input, cache read and cache write: every token on the input side of a request.
    pub fn input_side(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
}

/// The input side of a session's first request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FirstRequest {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// One session of the build.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionCache {
    pub block: String,
    pub attempt: u32,
    /// The reviewer the session is, in a review step with several; written only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// The runtime's session id from the first `usage` event; null without one.
    pub session_id: Option<String>,
    /// `ts` of `session.started`.
    pub started: String,
    /// The newest `ts` of the session's `usage` events and its step's closing event; null
    /// while neither exists.
    pub ended: Option<String>,
    /// Seconds from the previous session's end to this session's start; null for the
    /// first session or when the previous one has no end. The previous session of a reviewer
    /// is that of the step before.
    pub gap_s: Option<f64>,
    /// The number of `usage` events (requests); null for a runtime without per-request
    /// usage, as is `first_request`.
    pub requests: Option<u32>,
    pub first_request: Option<FirstRequest>,
    pub totals: Tokens,
    /// The model and effort of the launch, set by [`add_launch_and_output`]; the effort is
    /// null when none was passed.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The session's final output tokens from its stream (`output_final`); null
    /// when not read or the stream has no closing result (then `totals.output`, the
    /// provisional per-message sum, is all there is).
    pub output_final: Option<u64>,
    /// The session's folder relative to the build folder: the step folder of the step's
    /// `step.opened`, or the reviewer's in it.
    #[serde(skip)]
    pub dir: Option<String>,
    /// The launch as `session.started` records it.
    #[serde(skip)]
    pub launched: Launched,
}

/// The runtime, model and effort of a session, from its `session.started`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launched {
    pub runtime: RuntimeId,
    pub model: String,
    pub effort: Option<String>,
}

impl SessionCache {
    /// The best output count known: the final one, else the per-message sum.
    pub fn output(&self) -> u64 {
        self.output_final.unwrap_or(self.totals.output)
    }
}

/// The cache health of a build.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CacheHealth {
    pub sessions: Vec<SessionCache>,
    /// Every `usage` event of the build.
    pub totals: Tokens,
    /// `totals` input plus cache read plus cache write.
    pub input_side: u64,
    /// Cache read over `input_side`, between 0 and 1 (four decimals); null without input.
    pub read_share: Option<f64>,
    /// The build's output tokens: `totals.output` with each session's per-message sum
    /// replaced by its `output_final` where known.
    pub output: u64,
}

fn round(x: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (x * f).round() / f
}

/// The cache health of the events of one build, in log order.
pub fn of(events: &[Event]) -> CacheHealth {
    let mut sessions: Vec<SessionCache> = Vec::new();
    let mut totals = Tokens::default();
    // The step folder of the newest `step.opened` of each block and attempt.
    let mut dirs: Vec<(String, u32, String)> = Vec::new();
    // The index of the newest session of a block, attempt and reviewer.
    let find = |sessions: &[SessionCache], block: &str, attempt: u32, reviewer: Option<&str>| {
        sessions.iter().rposition(|s| s.block == block && s.attempt == attempt && s.reviewer.as_deref() == reviewer)
    };
    let end = |s: &mut SessionCache, ts: &str| {
        let later = s.ended.as_deref().is_none_or(|e| parse_rfc3339_ms(ts) >= parse_rfc3339_ms(e));
        if later {
            s.ended = Some(ts.to_string());
        }
    };
    // The end of a step is the end of its session, or of the session of each reviewer.
    let close = |sessions: &mut [SessionCache], block: &str, attempt: u32, ts: &str| {
        sessions.iter_mut().filter(|s| s.block == block && s.attempt == attempt).for_each(|s| end(s, ts));
    };
    for e in events {
        match &e.data {
            EventData::StepOpened(o) => dirs.push((o.block.clone(), o.attempt, o.dir.clone())),
            EventData::SessionStarted(d) => {
                let beside = |p: &&SessionCache| p.reviewer.is_some() && p.block == d.block && p.attempt == d.attempt;
                let gap_s = sessions.iter().rev().find(|p| !beside(p)).and_then(|p| {
                    let prev = parse_rfc3339_ms(p.ended.as_deref()?)?;
                    let now = parse_rfc3339_ms(&e.ts)?;
                    Some(round((now - prev) as f64 / 1000.0, 3))
                });
                sessions.push(SessionCache {
                    block: d.block.clone(),
                    attempt: d.attempt,
                    reviewer: d.reviewer.clone(),
                    session_id: None,
                    started: e.ts.clone(),
                    ended: None,
                    gap_s,
                    requests: d.runtime.per_request_usage().then_some(0),
                    first_request: None,
                    totals: Tokens::default(),
                    model: None,
                    effort: None,
                    output_final: None,
                    dir: dirs.iter().rev().find(|(b, a, _)| *b == d.block && *a == d.attempt).map(|x| match &d.reviewer {
                        None => x.2.clone(),
                        Some(r) => format!("{}/{r}", x.2),
                    }),
                    launched: Launched { runtime: d.runtime, model: d.model.clone(), effort: d.effort.clone() },
                });
            }
            EventData::Usage(u) => {
                totals.add(u.input, u.cache_read, u.cache_write, u.output);
                if let Some(i) = find(&sessions, &u.block, u.attempt, u.reviewer.as_deref()) {
                    let s = &mut sessions[i];
                    s.session_id.get_or_insert_with(|| u.session_id.clone());
                    if let Some(n) = &mut s.requests {
                        *n += 1;
                        s.first_request.get_or_insert(FirstRequest { input: u.input, cache_read: u.cache_read, cache_write: u.cache_write });
                    }
                    s.totals.add(u.input, u.cache_read, u.cache_write, u.output);
                    end(s, &e.ts);
                }
            }
            EventData::StepResult(r) => close(&mut sessions, &r.block, r.attempt, &e.ts),
            EventData::StepInterrupted(r) => close(&mut sessions, &r.block, r.attempt, &e.ts),
            _ => {}
        }
    }
    let input_side = totals.input_side();
    let read_share = (input_side > 0).then(|| round(totals.cache_read as f64 / input_side as f64, 4));
    let output = totals.output;
    CacheHealth { sessions, totals, input_side, read_share, output }
}

/// Adds each session's model and effort from its `session.started` and its final output
/// count from its step folder under `build_dir`, and recomputes the build's `output`. A
/// stream that is missing leaves the count null.
pub fn add_launch_and_output(c: &mut CacheHealth, build_dir: &Path) {
    for s in &mut c.sessions {
        s.model = Some(s.launched.model.clone());
        s.effort = s.launched.effort.clone();
        let Some(dir) = s.dir.as_deref().map(|d| build_dir.join(d)) else { continue };
        if let Ok(f) = File::open(dir.join(crate::layout::STREAM))
            && let Ok(summary) = s.launched.runtime.parse_stream(BufReader::new(f))
        {
            s.output_final = summary.output_final;
        }
    }
    let replaced: u64 = c.sessions.iter().map(|s| s.totals.output).sum();
    let best: u64 = c.sessions.iter().map(SessionCache::output).sum();
    c.output = c.totals.output.saturating_sub(replaced) + best;
}

/// The human form: one `cache:` line per session, then one for the build.
pub fn human(c: &CacheHealth) -> String {
    let mut s = String::new();
    for x in &c.sessions {
        let id = x.session_id.as_deref().map_or("none", |i| i.get(..8).unwrap_or(i));
        let gap = x.gap_s.map_or("none".to_string(), |g| format!("{g:.1} s"));
        let launch = match (&x.model, &x.effort) {
            (Some(m), Some(e)) => format!(" ({m} {e})"),
            (Some(m), None) => format!(" ({m})"),
            _ => String::new(),
        };
        let provisional = if x.output_final.is_some() { "" } else { " (per message, provisional)" };
        let t = &x.totals;
        let totals = format!("totals input {} read {} write {} output {}{provisional}", t.input, t.cache_read, t.cache_write, x.output());
        let usage = match (&x.first_request, x.requests) {
            (_, None) => totals,
            (Some(f), Some(n)) => format!("first request read {} write {}; {totals} in {n} requests", f.cache_read, f.cache_write),
            (None, Some(_)) => "no usage recorded".to_string(),
        };
        let who = x.reviewer.as_ref().map(|r| format!(" reviewer {r}")).unwrap_or_default();
        s.push_str(&format!("cache: {} a{}{who} session {id}{launch}: {usage}; gap {gap}\n", x.block, x.attempt));
    }
    let share = c.read_share.map_or("none".to_string(), |r| format!("{:.1}%", r * 100.0));
    s.push_str(&format!(
        "cache: build: {} sessions, input {} read {} write {} output {}; input-side {} tokens, {share} read from cache\n",
        c.sessions.len(),
        c.totals.input,
        c.totals.cache_read,
        c.totals.cache_write,
        c.output,
        c.input_side
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(seq: u64, ts: &str, kind: &str, data: serde_json::Value) -> Event {
        let line = json!({"v": crate::event::LOG_VERSION, "seq": seq, "ts": ts, "kind": kind, "data": data}).to_string();
        Event::parse_line(line.as_bytes()).unwrap()
    }

    fn started(seq: u64, ts: &str, block: &str, attempt: u32) -> Event {
        ev(
            seq,
            ts,
            "session.started",
            json!({"block": block, "attempt": attempt, "pid": 10, "pgid": 10, "started": "x",
                   "prefix_hash": "h", "definition": "d", "runtime": "claude-code", "model": "opus",
                   "effort": if attempt == 1 { json!("medium") } else { json!(null) }}),
        )
    }

    fn usage(seq: u64, ts: &str, block: &str, attempt: u32, msg: &str, t: [u64; 4]) -> Event {
        ev(
            seq,
            ts,
            "usage",
            json!({"block": block, "attempt": attempt, "session_id": "0123456789abcdef", "message_id": msg,
                   "input": t[0], "cache_read": t[1], "cache_write": t[2], "output": t[3]}),
        )
    }

    fn interrupted(seq: u64, ts: &str, block: &str, attempt: u32) -> Event {
        ev(seq, ts, "step.interrupted", json!({"block": block, "attempt": attempt, "reason": "no-result", "exit": 0, "signal": null}))
    }

    #[test]
    fn sessions_first_requests_totals_gaps_and_the_share() {
        let events = vec![
            started(1, "2026-12-19T10:00:00.000Z", "implement", 1),
            usage(2, "2026-12-19T10:01:00.000Z", "implement", 1, "m1", [3, 0, 4000, 10]),
            usage(3, "2026-12-19T10:01:00.000Z", "implement", 1, "m2", [1, 4000, 500, 20]),
            interrupted(4, "2026-12-19T10:01:00.500Z", "implement", 1),
            started(5, "2026-12-19T10:01:30.250Z", "implement", 2),
            usage(6, "2026-12-19T10:02:00.000Z", "implement", 2, "m3", [2, 3800, 200, 5]),
            started(7, "2026-12-19T10:03:00.000Z", "implement", 3),
        ];
        let c = of(&events);
        assert_eq!(c.sessions.len(), 3);
        let a = &c.sessions[0];
        assert_eq!(a.first_request, Some(FirstRequest { input: 3, cache_read: 0, cache_write: 4000 }));
        assert_eq!(a.totals, Tokens { input: 4, cache_read: 4000, cache_write: 4500, output: 30 });
        assert_eq!((a.requests, a.gap_s, a.ended.as_deref()), (Some(2), None, Some("2026-12-19T10:01:00.500Z")));
        assert_eq!(a.session_id.as_deref(), Some("0123456789abcdef"));
        let b = &c.sessions[1];
        assert_eq!((b.gap_s, b.first_request.unwrap().cache_read), (Some(29.75), 3800));
        let n = &c.sessions[2];
        assert_eq!((n.gap_s, n.requests, n.first_request, n.ended.as_deref()), (Some(60.0), Some(0), None, None));
        assert_eq!(c.totals, Tokens { input: 6, cache_read: 7800, cache_write: 4700, output: 35 });
        assert_eq!((c.input_side, c.read_share), (12506, Some(0.6237)));
        assert_eq!(
            human(&c),
            "cache: implement a1 session 01234567: first request read 0 write 4000; totals input 4 read 4000 write 4500 output 30 (per message, provisional) in 2 requests; gap none\n\
             cache: implement a2 session 01234567: first request read 3800 write 200; totals input 2 read 3800 write 200 output 5 (per message, provisional) in 1 requests; gap 29.8 s\n\
             cache: implement a3 session none: no usage recorded; gap 60.0 s\n\
             cache: build: 3 sessions, input 6 read 7800 write 4700 output 35; input-side 12506 tokens, 62.4% read from cache\n"
        );
    }

    /// Codex: usage per turn, so totals but no first request and no request count.
    #[test]
    fn a_session_without_per_request_usage() {
        let mut start = started(1, "2026-12-19T10:00:00.000Z", "review", 1);
        let EventData::SessionStarted(d) = &mut start.data else { unreachable!() };
        (d.runtime, d.model) = (RuntimeId::Codex, "gpt-6.3-astra".into());
        let mut silent = start.clone();
        let EventData::SessionStarted(d) = &mut silent.data else { unreachable!() };
        d.attempt = 2;
        silent.ts = "2026-12-19T10:01:02.000Z".into();
        let mut c = of(&[
            start,
            usage(2, "2026-12-19T10:01:00.000Z", "review", 1, "t:turn-1", [200, 800, 50, 70]),
            interrupted(3, "2026-12-19T10:01:00.000Z", "review", 1),
            silent,
        ]);
        add_launch_and_output(&mut c, Path::new("/nonexistent"));
        c.sessions[0].output_final = Some(70);
        let v = serde_json::to_value(&c.sessions[0]).unwrap();
        for k in ["requests", "first_request"] {
            assert_eq!(v.get(k), Some(&json!(null)), "{k}");
        }
        assert_eq!((v["session_id"].as_str(), &v["totals"]["cache_read"]), (Some("0123456789abcdef"), &json!(800)));
        let h = human(&c);
        assert!(
            h.starts_with(
                "cache: review a1 session 01234567 (gpt-6.3-astra medium): totals input 200 read 800 write 50 output 70; gap none\n\
             cache: review a2 session none (gpt-6.3-astra medium): totals input 0 read 0 write 0 output 0 (per message, provisional); gap 2.0 s\n"
            ),
            "{h}"
        );
    }

    #[test]
    fn a_build_without_sessions() {
        let c = of(&[]);
        assert_eq!((c.sessions.len(), c.input_side, c.read_share), (0, 0, None));
        assert_eq!(human(&c), "cache: build: 0 sessions, input 0 read 0 write 0 output 0; input-side 0 tokens, none read from cache\n");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(
            v,
            json!({"sessions": [], "totals": {"input": 0, "cache_read": 0, "cache_write": 0, "output": 0},
                   "input_side": 0, "read_share": null, "output": 0})
        );
    }

    fn opened(seq: u64, n: u32, block: &str, attempt: u32) -> Event {
        ev(
            seq,
            "2026-12-19T10:00:00.000Z",
            "step.opened",
            json!({"n": n, "block": block, "type": "change", "op": "change", "attempt": attempt, "use": 1, "try": 1,
                   "args_sha256": "a", "ending": null, "token": "t",
                   "dir": format!("steps/{n:02}-{block}-a{attempt}"), "runs_as": "session", "repair_of": null}),
        )
    }

    /// The final output count comes from the step folder's stream; a session
    /// whose stream has no closing result keeps its per-message output. The model and the
    /// effort come from the log (no `argv.json` here).
    #[test]
    fn the_launch_and_the_final_output() {
        let events = vec![
            opened(1, 2, "implement", 1),
            started(2, "2026-12-19T10:00:00.000Z", "implement", 1),
            usage(3, "2026-12-19T10:01:00.000Z", "implement", 1, "m1", [3, 0, 4000, 10]),
            usage(4, "2026-12-19T10:01:00.000Z", "implement", 1, "m2", [1, 4000, 500, 20]),
            interrupted(5, "2026-12-19T10:01:00.500Z", "implement", 1),
            opened(6, 3, "implement", 2),
            started(7, "2026-12-19T10:01:30.000Z", "implement", 2),
            usage(8, "2026-12-19T10:02:00.000Z", "implement", 2, "m3", [2, 3800, 200, 5]),
        ];
        let mut c = of(&events);
        assert_eq!(c.sessions[0].dir.as_deref(), Some("steps/02-implement-a1"));
        assert_eq!(c.output, 35);
        let d = crate::testutil::TempDir::new("cache-step-files");
        let a1 = d.path().join("steps/02-implement-a1");
        std::fs::create_dir_all(&a1).unwrap();
        let stream = [
            json!({"type": "assistant", "message": {"id": "m1", "usage": {"output_tokens": 10}}}),
            json!({"type": "result", "subtype": "success", "usage": {"input_tokens": 4, "output_tokens": 900}}),
        ];
        std::fs::write(a1.join("stream.jsonl"), stream.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();
        // The second session's folder has a stream without a closing result.
        let a2 = d.path().join("steps/03-implement-a2");
        std::fs::create_dir_all(&a2).unwrap();
        std::fs::write(a2.join("stream.jsonl"), format!("{}\n", stream[0])).unwrap();
        add_launch_and_output(&mut c, d.path());
        let (a, b) = (&c.sessions[0], &c.sessions[1]);
        assert_eq!((a.model.as_deref(), a.effort.as_deref(), a.output_final), (Some("opus"), Some("medium"), Some(900)));
        assert_eq!((b.model.as_deref(), b.effort.as_deref(), b.output_final), (Some("opus"), None, None));
        assert_eq!((a.output(), b.output()), (900, 5));
        assert_eq!(c.totals.output, 35, "the log's per-message totals stay as they are");
        assert_eq!(c.output, 905);
        let h = human(&c);
        assert!(h.contains("cache: implement a1 session 01234567 (opus medium): first request read 0 write 4000; totals input 4 read 4000 write 4500 output 900 in 2 requests"), "{h}");
        assert!(h.contains("output 5 (per message, provisional) in 1 requests"), "{h}");
        assert!(h.ends_with("cache: build: 2 sessions, input 6 read 7800 write 4700 output 905; input-side 12506 tokens, 62.4% read from cache\n"), "{h}");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!((v["output"].clone(), v["sessions"][0]["output_final"].clone()), (json!(905), json!(900)));
        assert!(v["sessions"][0].get("dir").is_none(), "the step folder is not an output key");
    }

    /// Two reviewers: usage goes to the reviewer the event names, the step's end ends both,
    /// and the gap of each is to the session before the step.
    #[test]
    fn the_sessions_of_reviewers_are_told_apart() {
        let with = |mut e: Event, r: &str| {
            match &mut e.data {
                EventData::SessionStarted(d) => d.reviewer = Some(r.into()),
                EventData::Usage(d) => d.reviewer = Some(r.into()),
                _ => panic!(),
            }
            e
        };
        let events = vec![
            started(1, "2026-12-19T10:00:00.000Z", "implement", 1),
            interrupted(2, "2026-12-19T10:01:00.000Z", "implement", 1),
            with(started(3, "2026-12-19T10:01:10.000Z", "review", 1), "a"),
            with(started(4, "2026-12-19T10:01:12.000Z", "review", 1), "b"),
            with(usage(5, "2026-12-19T10:02:00.000Z", "review", 1, "m1", [1, 0, 0, 5]), "a"),
            with(usage(6, "2026-12-19T10:03:00.000Z", "review", 1, "m2", [2, 0, 0, 7]), "b"),
            interrupted(7, "2026-12-19T10:04:00.000Z", "review", 1),
        ];
        let c = of(&events);
        let got: Vec<_> = c.sessions[1..].iter().map(|s| (s.reviewer.as_deref(), s.totals.output, s.gap_s, s.ended.as_deref())).collect();
        let end = Some("2026-12-19T10:04:00.000Z");
        assert_eq!(got, [(Some("a"), 5, Some(10.0), end), (Some("b"), 7, Some(12.0), end)]);
        let text = human(&c);
        assert!(text.contains("cache: review a1 reviewer a session ") && text.contains("cache: review a1 reviewer b session "), "{text}");
    }
}
