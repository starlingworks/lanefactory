//! `lanefactory hook-result` (contract section 7, frozen as measured): the `PostToolUse`
//! hook on the result tool. It reads the runtime's hook input on stdin and prints
//! `{"continue":false,"stopReason":…}` exactly when `tool_name` is `mcp__lane__result` and
//! the tool's reply was the single text block `accepted`; otherwise it prints nothing.
//! It always exits 0, so a hook problem never fails a tool call.

use std::io::{self, Read, Write};

use serde_json::{Value, json};

use crate::claude::TOOL_RESULT;
use crate::mcp::ACCEPTED;

/// The `stopReason` of the stop answer.
pub const STOP_REASON: &str = "lanefactory: the step's result was accepted";
/// The most hook input read, in bytes; a longer input is drained and gets no answer.
pub const MAX_INPUT: usize = 8 << 20;

/// Whether `content` is exactly one text block reading `accepted`.
fn is_accepted(content: &Value) -> bool {
    match content.as_array().map(Vec::as_slice) {
        Some([block]) => block.get("type") == Some(&json!("text")) && block.get("text") == Some(&json!(ACCEPTED)),
        _ => false,
    }
}

/// The answer to one hook input: the stop object, or `None` (print nothing). The measured
/// `tool_response` is the MCP content array; the result object form
/// (`{"content":[…]}` without `isError: true`) is taken too.
pub fn answer(input: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(input).ok()?;
    if v.get("tool_name").and_then(Value::as_str) != Some(TOOL_RESULT) {
        return None;
    }
    let response = v.get("tool_response")?;
    let accepted = match response {
        Value::Array(_) => is_accepted(response),
        Value::Object(o) => o.get("isError") != Some(&json!(true)) && o.get("content").is_some_and(is_accepted),
        _ => false,
    };
    accepted.then(|| json!({"continue": false, "stopReason": STOP_REASON}))
}

/// Reads at most [`MAX_INPUT`] bytes, draining the rest; `None` when the input was longer.
fn read_capped(r: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    r.by_ref().take(MAX_INPUT as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > MAX_INPUT {
        io::copy(r, &mut io::sink())?;
        return Ok(None);
    }
    Ok(Some(buf))
}

/// `lanefactory hook-result`: always exit 0.
pub fn main() -> i32 {
    let input = match read_capped(&mut io::stdin().lock()) {
        Ok(Some(b)) => b,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("lanefactory hook-result: cannot read stdin: {e}");
            return 0;
        }
    };
    if let Some(a) = answer(&input) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{a}").and_then(|()| out.flush());
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(tool: &str, response: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "session_id": "s", "hook_event_name": "PostToolUse", "tool_name": tool,
            "tool_input": {"status": "ok", "summary": "x"}, "tool_response": response,
            "tool_use_id": "toolu_x", "mcp_server": {"name": "lane", "source": "dynamic"}
        }))
        .unwrap()
    }

    #[test]
    fn stops_exactly_on_an_accepted_result() {
        let accepted = json!([{"type": "text", "text": "accepted"}]);
        let stop = answer(&envelope("mcp__lane__result", accepted.clone())).unwrap();
        assert_eq!(serde_json::to_string(&stop).unwrap(), r#"{"continue":false,"stopReason":"lanefactory: the step's result was accepted"}"#);
        let wrapped = json!({"content": accepted});
        assert!(answer(&envelope("mcp__lane__result", wrapped)).is_some());
        let no = [
            envelope("mcp__lane__brief", accepted.clone()),
            envelope("mcp__step__result", accepted.clone()),
            envelope("mcp__lane__result", json!([{"type": "text", "text": "refused: token mismatch"}])),
            envelope("mcp__lane__result", json!({"content": accepted, "isError": true})),
            envelope("mcp__lane__result", json!([{"type": "text", "text": "accepted"}, {"type": "text", "text": "x"}])),
            envelope("mcp__lane__result", json!([{"type": "text", "text": "accepted "}])),
            envelope("mcp__lane__result", json!("accepted")),
            b"not json".to_vec(),
            b"{}".to_vec(),
        ];
        for input in no {
            assert_eq!(answer(&input), None, "{}", String::from_utf8_lossy(&input));
        }
    }

    #[test]
    fn oversize_input_is_drained() {
        let big = vec![b' '; MAX_INPUT + 10];
        let mut r = io::Cursor::new(big);
        assert_eq!(read_capped(&mut r).unwrap(), None);
        assert_eq!(r.position() as usize, MAX_INPUT + 10);
        let mut r = io::Cursor::new(b"{}".to_vec());
        assert_eq!(read_capped(&mut r).unwrap(), Some(b"{}".to_vec()));
    }
}
