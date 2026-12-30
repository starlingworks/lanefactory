//! The gate-failure digest (M2 contract section 7): a short,
//! fixed-format summary of a gate entry that did not pass, written next to its output as
//! `gates/<i>-<gate>.digest.md` and shown in the repair brief before the raw tail.
//!
//! The digest reads the last [`READ_MAX`] bytes of the entry's output with hand-written
//! matching (no regex) by the entry's `[[tests]].kind`:
//! - `generic`: a failure starts at a line containing, case-insensitively, `fail`,
//!   `error`, `panic`, `assert` or `traceback`, unless it is a runner's summary line
//!   (trimmed, `FAILED (…)` of unittest or a pytest banner that starts and ends with
//!   `===`), which starts nothing and is left out of messages; the lines after it up to a blank line, at
//!   most [`PARAGRAPH_MAX`], or up to the next such line with the same first word, belong
//!   to it; its location is the first `path:line` or
//!   `File "path", line N` in that line or the first [`WHERE_WINDOW`] lines after it.
//! - `cargo`: `error[...]` / `error:` lines with the following ` --> file:line`;
//!   `---- name stdout ----` blocks with `panicked at file:line`; totals from the
//!   `test result:` lines.
//!
//! Failures with the same name and location fold into one. The file is:
//!
//! ```text
//! RESULT: <fail|error> exit <n>          (or signal <s>; the reason in parentheses unless exit or signal)
//! TOTALS: <p> passed, <f> failed, <i> ignored     (when known)
//! UNTRACKED: <n>                         (untracked files the gate left, at most 40 listed)
//! - <path>
//! FAILURES: <n>                          (or `<20> of <n>`; absent when none was found)
//! 1. <name> | <file:line or ->
//!    <message, at most 6 lines: a longer one keeps its first 2 and last 3 around `…`>
//! ```
//!
//! A selected entry that reported `fail` has its report's summary (`SUMMARY: `), test count
//! (`TESTS: `) and findings there instead ([`render_report`]); its output is not parsed.
//!
//! A parser that finds nothing yields the header only; the brief then gives the raw tail
//! its full 6,000 characters.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::event::{GateReason, GateResult};
use crate::gate::TestKind;
use crate::layout::write_synced;

/// How much of the end of an output file is read, in bytes.
pub const READ_MAX: u64 = 1 << 20;
/// The most failures a digest lists.
pub const MAX_FAILURES: usize = 20;
/// The most message lines of one failure.
pub const MESSAGE_LINES: usize = 6;
/// How many lines after a failure's first line are searched for its location.
pub const WHERE_WINDOW: usize = 8;
/// The most lines after a failure's first line that belong to it (up to a blank line).
pub const PARAGRAPH_MAX: usize = 40;
/// The most untracked paths a digest lists.
pub const MAX_UNTRACKED: usize = 40;
/// The cap on one name or message line, in characters.
pub const LINE_CAP: usize = 300;
/// The start of the line that opens the failure list; a digest without it found nothing.
pub const FAILURES_PREFIX: &str = "FAILURES: ";

/// One failure found in the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub name: String,
    /// `file:line`, when found.
    pub location: Option<String>,
    pub message: Vec<String>,
}

/// What the parser of a kind found: the totals line (without `TOTALS: `) when known and
/// every failure, duplicates folded, in output order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub totals: Option<String>,
    pub failures: Vec<Failure>,
}

/// How the entry ended: the digest's `RESULT:` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    pub result: GateResult,
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub reason: Option<GateReason>,
}

/// The first `n` characters of `s`, with `…` when cut.
fn clip(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// A separator line (`-----`, `=====`, a lone `|`): skipped in messages.
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t == "|" || (t.len() >= 3 && t.chars().all(|c| matches!(c, '-' | '=' | '_' | '*' | '~')))
}

/// The first location in `line`: `File "path", line N`, else a `path:line` token (a path
/// with a letter and a `.` or `/`, followed by `:` and digits; not a URL).
pub fn location_in(line: &str) -> Option<String> {
    if let Some(i) = line.find("File \"") {
        let rest = &line[i + 6..];
        if let Some(end) = rest.find('"') {
            let (path, after) = (&rest[..end], &rest[end + 1..]);
            if let Some(num) = after.strip_prefix(", line ") {
                let digits: String = num.chars().take_while(char::is_ascii_digit).collect();
                if !path.is_empty() && !digits.is_empty() {
                    return Some(format!("{path}:{digits}"));
                }
            }
        }
    }
    line.split_whitespace().find_map(token_location)
}

fn token_location(token: &str) -> Option<String> {
    if token.contains("://") {
        return None;
    }
    let t = token.trim_start_matches(['(', '[', '<', '\'', '"', '`']);
    let bytes = t.as_bytes();
    let colon = (0..bytes.len().saturating_sub(1)).find(|&i| bytes[i] == b':' && bytes[i + 1].is_ascii_digit())?;
    let path = &t[..colon];
    let plausible = path.chars().any(|c| c.is_ascii_alphabetic())
        && (path.contains('.') || path.contains('/'))
        && !path.ends_with('/')
        && !path.contains(['\'', '"', '`', '(', ')']);
    if !plausible {
        return None;
    }
    let digits: String = t[colon + 1..].chars().take_while(char::is_ascii_digit).collect();
    Some(format!("{path}:{digits}"))
}

/// The lines of a failure after its first line: from `lines[start]` up to the next blank
/// line, at most [`PARAGRAPH_MAX`]; with `sibling`, also up to the next line that is a
/// [`is_generic_start`] line with the same first word (`FAILED a`, `FAILED b`).
fn paragraph<'s, 'a>(lines: &'s [&'a str], start: usize, sibling: Option<&str>) -> &'s [&'a str] {
    let rest = &lines[start.min(lines.len())..];
    let ends = |l: &&str| l.trim().is_empty() || sibling.is_some_and(|w| first_word(l) == Some(w) && is_generic_start(l));
    let n = rest.iter().take(PARAGRAPH_MAX).position(ends).unwrap_or(rest.len().min(PARAGRAPH_MAX));
    &rest[..n]
}

fn first_word(line: &str) -> Option<&str> {
    line.split_whitespace().next()
}

/// A test runner's summary line, which repeats failures already listed:
/// trimmed, unittest's `FAILED (failures=1)` or a pytest banner such as
/// `=== FAILURES ===` or `=== 1 failed in 0.1s ===`.
fn is_summary(line: &str) -> bool {
    let t = line.trim();
    (t.starts_with("FAILED (") && t.ends_with(')')) || (t.len() >= 3 && t.starts_with("===") && t.ends_with("==="))
}

/// A failure's message from its paragraph: the lines that are not separators or summary
/// lines, at most
/// [`MESSAGE_LINES`]; a longer one keeps its first two and last three lines around `…`
/// (a traceback's last line is its error).
fn message_of(par: &[&str]) -> Vec<String> {
    let lines: Vec<String> = par.iter().filter(|l| !is_rule(l) && !is_summary(l)).map(|l| clip(l.trim_end(), LINE_CAP)).collect();
    if lines.len() <= MESSAGE_LINES {
        return lines;
    }
    let mut out = lines[..2].to_vec();
    out.push("…".into());
    out.extend_from_slice(&lines[lines.len() - 3..]);
    out
}

fn is_generic_start(line: &str) -> bool {
    if is_summary(line) {
        return false;
    }
    let l = line.to_ascii_lowercase();
    ["fail", "error", "panic", "assert", "traceback"].iter().any(|w| l.contains(w))
}

fn generic(lines: &[&str]) -> Vec<Failure> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_generic_start(lines[i]) || is_rule(lines[i]) {
            i += 1;
            continue;
        }
        let par = paragraph(lines, i + 1, first_word(lines[i]));
        let location = std::iter::once(&lines[i]).chain(par.iter().take(WHERE_WINDOW)).find_map(|l| location_in(l));
        out.push(Failure { name: clip(lines[i].trim(), LINE_CAP), location, message: message_of(par) });
        i += 1 + par.len();
    }
    out
}

/// Cargo's own summary lines that repeat a failure already listed.
const CARGO_NOISE: [&str; 3] = ["error: could not compile", "error: aborting due to", "error: test failed"];

fn cargo(lines: &[&str], totals: &mut Option<[u64; 3]>) -> Vec<Failure> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim_start();
        if (t.starts_with("error[") || t.starts_with("error:")) && !CARGO_NOISE.iter().any(|n| t.starts_with(n)) {
            let par = paragraph(lines, i + 1, None);
            let location = par.iter().take(WHERE_WINDOW).find_map(|l| l.trim_start().strip_prefix("--> ").and_then(location_in));
            out.push(Failure { name: clip(t.trim_end(), LINE_CAP), location, message: message_of(par) });
            i += 1 + par.len();
        } else if let Some(name) = t.strip_prefix("---- ").and_then(|r| r.trim_end().strip_suffix(" stdout ----")) {
            let end = lines[i + 1..]
                .iter()
                .position(|l| l.starts_with("---- ") || l.trim_end() == "failures:" || l.trim_end() == "successes:")
                .map_or(lines.len(), |p| i + 1 + p);
            let block = &lines[i + 1..end];
            let (location, message) = match block.iter().position(|l| l.contains("panicked at ")) {
                Some(p) => {
                    let after = &block[p][block[p].find("panicked at ").expect("found") + 12..];
                    let location = after.split_whitespace().find_map(token_location);
                    let mut message = message_of(paragraph(block, p + 1, None));
                    if message.is_empty() {
                        message.push(clip(block[p].trim(), LINE_CAP));
                    }
                    (location, message)
                }
                None => {
                    let lines: Vec<&str> = block.iter().copied().filter(|l| !l.trim().is_empty()).collect();
                    (None, message_of(paragraph(&lines, 0, None)))
                }
            };
            out.push(Failure { name: clip(name.trim(), LINE_CAP), location, message });
            i = end;
        } else {
            if let Some(rest) = t.strip_prefix("test result: ") {
                let sum = totals.get_or_insert([0; 3]);
                for part in rest.split(';') {
                    let mut words = part.split_whitespace().rev();
                    let (Some(what), Some(n)) = (words.next(), words.next()) else { continue };
                    let Ok(n) = n.parse::<u64>() else { continue };
                    match what {
                        "passed" => sum[0] += n,
                        "failed" => sum[1] += n,
                        "ignored" => sum[2] += n,
                        _ => {}
                    }
                }
            }
            i += 1;
        }
    }
    out
}

/// Parses `text` (an entry's output) as `kind`.
pub fn parse(kind: TestKind, text: &str) -> Parsed {
    let lines: Vec<&str> = text.lines().collect();
    let mut totals = None;
    let found = match kind {
        TestKind::Generic => generic(&lines),
        TestKind::Cargo => cargo(&lines, &mut totals),
    };
    let mut seen = std::collections::HashSet::new();
    let failures = found.into_iter().filter(|f| seen.insert((f.name.clone(), f.location.clone()))).collect();
    Parsed { totals: totals.map(|[p, f, i]| format!("{p} passed, {f} failed, {i} ignored")), failures }
}

/// The digest text of an entry that ended as `ended`, with the untracked paths it left.
pub fn render(ended: Ended, parsed: &Parsed, untracked: &[String]) -> String {
    let mut out = format!("RESULT: {}", ended.result.as_str());
    if let Some(code) = ended.exit {
        out.push_str(&format!(" exit {code}"));
    }
    if let Some(sig) = ended.signal {
        out.push_str(&format!(" signal {sig}"));
    }
    if let Some(r) = ended.reason.filter(|r| !matches!(r, GateReason::Exit | GateReason::Signal)) {
        out.push_str(&format!(" ({})", r.as_str()));
    }
    out.push('\n');
    if let Some(t) = &parsed.totals {
        out.push_str(&format!("TOTALS: {t}\n"));
    }
    if !untracked.is_empty() {
        out.push_str(&format!("UNTRACKED: {}\n", untracked.len()));
        for p in untracked.iter().take(MAX_UNTRACKED) {
            out.push_str(&format!("- {p}\n"));
        }
        if untracked.len() > MAX_UNTRACKED {
            out.push_str(&format!("- ... and {} more\n", untracked.len() - MAX_UNTRACKED));
        }
    }
    let n = parsed.failures.len();
    if n > 0 {
        if n > MAX_FAILURES {
            out.push_str(&format!("{FAILURES_PREFIX}{MAX_FAILURES} of {n}\n"));
        } else {
            out.push_str(&format!("{FAILURES_PREFIX}{n}\n"));
        }
        for (i, f) in parsed.failures.iter().take(MAX_FAILURES).enumerate() {
            out.push_str(&format!("{}. {} | {}\n", i + 1, f.name, f.location.as_deref().unwrap_or("-")));
            for m in &f.message {
                out.push_str(&format!("   {m}\n"));
            }
        }
    }
    out
}

/// The digest text of a selected entry that reported `fail`: the `RESULT:` line, `SUMMARY: ` with
/// the report's summary, `TESTS: ` with how many ran when it says so, and its findings (text and
/// place) as the failures.
pub fn render_report(ended: Ended, summary: &str, tests: Option<u64>, findings: &[(String, Option<String>)]) -> String {
    let failure = |(text, place): &(String, Option<String>)| {
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let (first, rest) = lines.split_first().map_or(("-", &[][..]), |(f, r)| (f.trim(), r));
        let location = place.as_ref().map(|p| clip(&p.split_whitespace().collect::<Vec<_>>().join(" "), LINE_CAP));
        Failure { name: clip(first, LINE_CAP), location, message: message_of(rest) }
    };
    let failures = Parsed { totals: None, failures: findings.iter().map(failure).collect() };
    let text = render(ended, &failures, &[]);
    let (result, rest) = text.split_once('\n').expect("the result line");
    let ran = tests.map(|n| format!("TESTS: {n}\n")).unwrap_or_default();
    format!("{result}\nSUMMARY: {summary}\n{ran}{rest}")
}

/// The last [`READ_MAX`] bytes of `path` as text (bytes that are not UTF-8 become
/// replacement characters), starting at a line boundary when the file is longer.
pub fn read_last(path: &Path) -> io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let cut = len > READ_MAX;
    if cut {
        f.seek(SeekFrom::Start(len - READ_MAX))?;
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        // The first line is most likely partial.
        text = text.split_once('\n').map_or(String::new(), |(_, rest)| rest.to_string());
    }
    Ok(text)
}

/// Writes the digest of the entry whose output is `out` to `digest` (synced: the gate
/// record names it).
pub fn write(out: &Path, digest: &Path, kind: TestKind, ended: Ended, untracked: &[String]) -> io::Result<()> {
    let text = read_last(out)?;
    write_synced(digest, render(ended, &parse(kind, &text), untracked).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations() {
        assert_eq!(location_in("  File \"/t/test_calc.py\", line 6, in test_add").as_deref(), Some("/t/test_calc.py:6"));
        assert_eq!(location_in("thread 'x' panicked at src/lib.rs:10:5:").as_deref(), Some("src/lib.rs:10"));
        assert_eq!(location_in("at (src/a.js:3:1)").as_deref(), Some("src/a.js:3"));
        assert_eq!(location_in("tests/t.sh:12: assertion").as_deref(), Some("tests/t.sh:12"));
        for none in ["at 12:30:00", "see http://host.example:80/x", "version 1.2:3", "tests::foo ... FAILED", "dir/:3"] {
            assert_eq!(location_in(none), None, "{none}");
        }
    }

    #[test]
    fn generic_failures_fold_and_take_the_window() {
        let text = "ok 1\nERROR in step\n  at lib/x.py:4\n\nERROR in step\n  at lib/x.py:4\n\nassert failed\n";
        let p = parse(TestKind::Generic, text);
        assert_eq!(p.totals, None);
        assert_eq!(p.failures.len(), 2, "{p:?}");
        assert_eq!((p.failures[0].name.as_str(), p.failures[0].location.as_deref()), ("ERROR in step", Some("lib/x.py:4")));
        assert_eq!(p.failures[0].message, ["  at lib/x.py:4"]);
        assert_eq!((p.failures[1].name.as_str(), p.failures[1].location.as_deref()), ("assert failed", None));
    }

    #[test]
    fn messages_keep_six_lines_and_skip_rules() {
        let text = format!("FAIL: t\n-----\n{}", (1..=9).map(|i| format!("m{i}\n")).collect::<String>());
        let p = parse(TestKind::Generic, &text);
        assert_eq!(p.failures[0].message, ["m1", "m2", "…", "m7", "m8", "m9"]);
        let text = format!("FAIL: t\n-----\n{}", (1..=6).map(|i| format!("m{i}\n")).collect::<String>());
        assert_eq!(parse(TestKind::Generic, &text).failures[0].message, ["m1", "m2", "m3", "m4", "m5", "m6"]);
        // A failure owns at most 40 lines when no blank line ends it.
        let text = format!("error: a\n{}error: b\n", "x\n".repeat(PARAGRAPH_MAX));
        assert_eq!(parse(TestKind::Generic, &text).failures.len(), 2);
        // A sibling start line ends a failure; another start line does not.
        let p = parse(TestKind::Generic, "FAILED a.py::t1 - assert 1\nFAILED a.py::t2 - assert 2\n");
        assert_eq!(p.failures.len(), 2);
        let p = parse(TestKind::Generic, "FAIL: t\nTraceback (most recent call last):\nAssertionError: x\n");
        assert_eq!((p.failures.len(), p.failures[0].message.len()), (1, 2));
    }

    #[test]
    fn render_caps_failures_and_untracked_paths() {
        let parsed = Parsed {
            totals: Some("1 passed, 25 failed, 0 ignored".into()),
            failures: (0..25).map(|i| Failure { name: format!("t{i}"), location: None, message: vec!["m".into()] }).collect(),
        };
        let paths: Vec<String> = (0..45).map(|i| format!("p{i}")).collect();
        let ended = Ended { result: GateResult::Fail, exit: Some(0), signal: None, reason: Some(GateReason::WorktreeChanged) };
        let text = render(ended, &parsed, &paths);
        assert!(text.starts_with("RESULT: fail exit 0 (worktree-changed)\nTOTALS: 1 passed, 25 failed, 0 ignored\nUNTRACKED: 45\n- p0\n"), "{text}");
        assert!(text.contains("- p39\n- ... and 5 more\nFAILURES: 20 of 25\n1. t0 | -\n   m\n"), "{text}");
        assert!(text.contains("20. t19 | -\n") && !text.contains("t20"), "{text}");
        let ended = Ended { result: GateResult::Error, exit: None, signal: Some(9), reason: Some(GateReason::Signal) };
        assert_eq!(render(ended, &Parsed::default(), &[]), "RESULT: error signal 9\n");
    }

    #[test]
    fn a_report_shows_its_summary_and_at_most_twenty_findings() {
        let ended = Ended { result: GateResult::Fail, exit: Some(1), signal: None, reason: Some(GateReason::Exit) };
        let mut findings = vec![("Foo: expected 3\nfound 4\n".to_string(), Some("t/foo.x:4".to_string())), (String::new(), None)];
        let text = render_report(ended, "2 failed", Some(7), &findings);
        assert_eq!(text, "RESULT: fail exit 1\nSUMMARY: 2 failed\nTESTS: 7\nFAILURES: 2\n1. Foo: expected 3 | t/foo.x:4\n   found 4\n2. - | -\n");
        findings.resize(25, ("x".repeat(LINE_CAP * 2), None));
        let text = render_report(ended, "s", None, &findings);
        assert!(text.contains("SUMMARY: s\nFAILURES: 20 of 25\n") && !text.contains("\n21. "), "{text}");
        assert!(text.lines().all(|l| l.chars().count() < LINE_CAP + 20));
        assert_eq!(render_report(ended, "s", None, &[]), "RESULT: fail exit 1\nSUMMARY: s\n");
    }

    /// Runner summary lines start no failure and stay out of messages.
    #[test]
    fn summary_lines_start_nothing_and_stay_out_of_messages() {
        for line in ["FAILED (failures=1)", "  FAILED (errors=1, failures=2)  ", "=== FAILURES ===", "==== 1 failed, 2 passed in 0.12s ====", "==="] {
            assert!(is_summary(line) && !is_generic_start(line), "{line}");
        }
        for line in ["FAILED a.py::t - assert 1", "FAILED (see above", "== x ==", "ERROR ==="] {
            assert!(!is_summary(line), "{line}");
        }
        let p = parse(TestKind::Generic, "FAIL: t\nAssertionError: x\nFAILED (errors=1)\n=== 1 failed in 0.1s ===\n");
        assert_eq!(p.failures.len(), 1, "{p:?}");
        assert_eq!(p.failures[0].message, ["AssertionError: x"]);
    }

    #[test]
    fn long_lines_are_clipped() {
        let text = format!("error: {}\n", "x".repeat(LINE_CAP * 2));
        let p = parse(TestKind::Generic, &text);
        assert_eq!(p.failures[0].name.chars().count(), LINE_CAP + 1);
        assert!(p.failures[0].name.ends_with('…'));
    }
}
