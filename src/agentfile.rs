//! A Claude Code agent file (`.claude/agents/*.md`) as a reviewer or the worker of a build
//! (`docs/agent-files.md`, sections 4.2, 4.3 and 4.7): [`parse`], the only code that knows the
//! format. Nothing here depends on who uses the file; that is [`crate::profile::Classes`]'s.
//!
//! The front matter is read line by line, without a YAML crate. What this reader does not
//! know for sure it refuses with the line, and what a session does not get it names in
//! [`AgentFile::left_out`].

use std::collections::BTreeMap;
use std::fmt;

use crate::claude::BUILTIN_TOOLS;
use crate::runtime::RuntimeId;
use crate::sha256;

/// The most bytes of an agent file's text.
pub const TEXT_MAX: usize = 16_000;

/// A parsed agent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFile {
    /// Its path in the repository.
    pub path: String,
    /// Of the file's bytes.
    pub sha256: String,
    /// The body, trimmed.
    pub text: String,
    /// `None` when the file names none, or `inherit`.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The part of [`BUILTIN_TOOLS`] the file allows, in its order.
    pub tools: Vec<&'static str>,
    /// The fields and tool entries that count for nothing here, or not as written, in file
    /// order.
    pub left_out: Vec<String>,
}

/// The agent files a profile names, by path.
pub type AgentFiles = BTreeMap<String, AgentFile>;

/// Why an agent file is refused: one line that starts with its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFileError(pub String);

impl fmt::Display for AgentFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AgentFileError {}

/// One field of the front matter.
struct Field<'a> {
    key: &'a str,
    line: usize,
    /// What follows the colon, trimmed.
    value: &'a str,
    /// The lines that belong to it, without blank lines and comments.
    below: Vec<&'a str>,
}

/// A line without its end, LF or CRLF.
fn bare(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The key and the value of a line that opens a field: a key of letters, digits, `_`, `-` and
/// `.` directly before a colon, then white space or nothing.
fn opens(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    let starts = key.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let ends = value.is_empty() || value.starts_with([' ', '\t']);
    (starts && ends && key.chars().all(known)).then(|| (key, value.trim()))
}

/// `value` without a comment, which starts at a `#` at its start or after white space.
fn without_comment(value: &str) -> &str {
    let mut before = ' ';
    for (i, c) in value.char_indices() {
        if c == '#' && before.is_whitespace() {
            return value[..i].trim_end();
        }
        before = c;
    }
    value
}

/// Whether nothing but white space and a comment is left after a closing quote or bracket.
fn is_over(rest: &str) -> bool {
    rest.trim().is_empty() || (rest.starts_with([' ', '\t']) && rest.trim_start().starts_with('#'))
}

/// The text of a quoted value and what follows its closing quote. An escape is not read.
fn quoted(value: &str) -> Option<(&str, &str)> {
    let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let (text, rest) = value[1..].split_once(quote)?;
    (!text.is_empty() && !text.contains('\\')).then_some((text, rest))
}

/// A plain value that means itself: no null, no other YAML form.
fn plain(value: &str) -> Option<&str> {
    let first = value.chars().next()?;
    let null = matches!(value, "~" | "null" | "Null" | "NULL");
    // `*` alone is every tool, a name after it is an alias.
    let alias = first == '*' && value[1..].starts_with(|c: char| !c.is_whitespace() && c != ',');
    let list = value == "-" || value.starts_with("- ") || value.starts_with("-\t");
    let mapping = value.ends_with(':') || value.contains(": ") || value.contains(":\t");
    let odd = "&!|>%@`{}[],?\"'#".contains(first);
    (!null && !alias && !list && !mapping && !odd).then_some(value)
}

/// A value on one line, plain or in quotes, a comment after it. `None` for no value and for
/// every other form.
fn scalar(value: &str) -> Option<&str> {
    match quoted(value) {
        Some((text, rest)) => is_over(rest).then_some(text),
        None => plain(without_comment(value)),
    }
}

/// The elements of `[a, "b"]` on one line. A comma inside parentheses does not split.
fn bracketed(value: &str) -> Option<Vec<&str>> {
    let mut rest = value.strip_prefix('[')?.trim_start();
    let mut out = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(']') {
            return is_over(after).then_some(out);
        }
        let after = if rest.starts_with(['\'', '"']) {
            let (text, after) = quoted(rest)?;
            out.push(text);
            after.trim_start()
        } else {
            let mut depth = 0usize;
            let end = rest.char_indices().find_map(|(i, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    ',' if depth == 0 => return Some(i),
                    ']' => return Some(i),
                    _ => {}
                }
                None
            })?;
            let element = rest[..end].trim_end();
            if element.contains(['[', '{', '}']) || without_comment(element) != element {
                return None;
            }
            out.push(plain(element)?);
            &rest[end..]
        };
        rest = match after.strip_prefix(',') {
            Some(more) => more.trim_start(),
            None if after.starts_with(']') => after,
            None => return None,
        };
    }
}

/// Whether every parenthesis in `text` has its partner and every quote stands inside
/// parentheses with its partner there. A quote elsewhere is part of no name.
fn is_closed(text: &str) -> bool {
    let (mut depth, mut open) = (0usize, None);
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 || (depth == 1 && open.is_some()) => return false,
            ')' => depth -= 1,
            '\'' | '"' if depth == 0 => return false,
            '\'' | '"' if open.is_none() => open = Some(c),
            _ if open == Some(c) => open = None,
            _ => {}
        }
    }
    depth == 0
}

/// A list of tools split at commas and white space outside parentheses; `None` when a quote or
/// a parenthesis is open.
fn split_tools(text: &str) -> Option<Vec<&str>> {
    if !is_closed(text) {
        return None;
    }
    let mut out = Vec::new();
    let (mut depth, mut from) = (0usize, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 && (c == ',' || c.is_whitespace()) => {
                out.push(&text[from..i]);
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[from..]);
    out.retain(|e| !e.is_empty());
    Some(out)
}

impl<'a> Field<'a> {
    /// No value and no line that belongs to it.
    fn is_empty(&self) -> bool {
        self.below.is_empty() && matches!(without_comment(self.value), "" | "\"\"" | "''" | "[]" | "{}" | "~" | "null")
    }

    /// Its value when that is one line without an open quote or parenthesis.
    fn one_line(&self) -> Option<&'a str> {
        if self.below.is_empty() { scalar(self.value).filter(|v| is_closed(v)) } else { None }
    }

    /// The entries of `tools` or `disallowedTools`.
    fn tools(&self) -> Option<Vec<&'a str>> {
        let values = if !self.below.is_empty() {
            if !without_comment(self.value).is_empty() {
                return None;
            }
            // Every item at the same depth; a deeper one would go on with the item above it.
            let indent = |line: &'a str| &line[..line.len() - line.trim_start().len()];
            let first = indent(self.below[0]);
            let item = |line: &&'a str| {
                let item = line.trim().strip_prefix('-').filter(|r| r.starts_with([' ', '\t']))?;
                (indent(line) == first).then(|| scalar(item.trim_start())).flatten()
            };
            self.below.iter().map(item).collect::<Option<Vec<_>>>()?
        } else if self.value.starts_with('[') {
            bracketed(self.value)?
        } else {
            vec![scalar(self.value)?]
        };
        Some(values.into_iter().map(split_tools).collect::<Option<Vec<_>>>()?.concat())
    }
}

/// The front matter's fields and the text after it.
fn split(text: &str) -> Result<(Vec<Field<'_>>, &str), String> {
    let mut at = 0;
    let mut fields: Vec<Field<'_>> = Vec::new();
    for (i, whole) in text.split_inclusive('\n').enumerate() {
        at += whole.len();
        let (n, line) = (i + 1, bare(whole));
        if n == 1 {
            if line != "---" {
                break;
            }
            continue;
        }
        if line == "---" {
            return Ok((fields, &text[at..]));
        }
        let start = line.trim_start();
        let unreadable = || format!("line {n} cannot be read");
        // A lone CR is a line end in YAML, so what follows it could be a field of its own.
        if line.contains('\r') {
            return Err(unreadable());
        }
        if start.is_empty() || start.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) || line == "-" || line.starts_with("- ") {
            fields.last_mut().ok_or_else(unreadable)?.below.push(line);
            continue;
        }
        let (key, value) = opens(line).ok_or_else(unreadable)?;
        if fields.iter().any(|f| f.key == key) {
            return Err(format!("`{key}` on line {n} is given twice"));
        }
        fields.push(Field { key, line: n, value, below: vec![] });
    }
    let started = text.split_inclusive('\n').next().is_some_and(|l| bare(l) == "---");
    Err(if started { "the front matter has no end" } else { "no front matter on line 1" }.into())
}

/// Which of [`BUILTIN_TOOLS`] `entries` name. An entry with a pattern stands for the whole
/// tool; it and one that names none of the six go into `left_out`.
fn named(entries: &[&str], left_out: &mut Vec<String>) -> Vec<&'static str> {
    let mut out = Vec::new();
    for &entry in entries {
        let name = if entry.ends_with(')') { entry.split('(').next().unwrap_or(entry) } else { entry };
        if entry == "*" {
            out.extend(BUILTIN_TOOLS);
            continue;
        }
        let tool = BUILTIN_TOOLS.iter().find(|t| **t == name);
        out.extend(tool);
        if tool.is_none() || name != entry {
            left_out.push(entry.to_string());
        }
    }
    out
}

fn read(path: &str, bytes: &[u8]) -> Result<AgentFile, String> {
    let file = std::str::from_utf8(bytes).map_err(|_| "not UTF-8")?;
    let (fields, body) = split(file)?;
    let (mut model, mut effort, mut left_out) = (None, None, Vec::new());
    let (mut allowed, mut denied) = (BUILTIN_TOOLS.to_vec(), Vec::new());
    for f in &fields {
        let odd = || format!("`{}` on line {} has a form that is not supported", f.key, f.line);
        match f.key {
            "name" | "description" | "color" => {}
            "model" => {
                let m = f.one_line().filter(|m| !m.contains(char::is_whitespace)).ok_or_else(odd)?;
                model = Some(m.to_string()).filter(|m| m != "inherit");
            }
            "effort" => {
                let e = f.one_line().ok_or_else(odd)?;
                let words = &RuntimeId::ClaudeCode.data().efforts;
                if !words.iter().any(|w| w == e) {
                    return Err(format!("`effort` = \"{e}\" is not one of {}", words.join(", ")));
                }
                effort = Some(e.to_string());
            }
            "tools" => allowed = named(&f.tools().ok_or_else(odd)?, &mut left_out),
            "disallowedTools" => denied = named(&f.tools().ok_or_else(odd)?, &mut left_out),
            "hooks" | "skills" | "mcpServers" | "initialPrompt" => {
                if !f.is_empty() {
                    return Err(format!("`{}` is not supported, use a copy of the file without it", f.key));
                }
            }
            "permissionMode" if f.is_empty() || f.one_line() == Some("dontAsk") => {}
            "omitClaudeMd" if f.is_empty() || f.one_line() == Some("true") => {}
            "memory" | "maxTurns" | "autoCompactWindow" | "background" | "isolation" | "experimental" if f.is_empty() => {}
            other => left_out.push(other.to_string()),
        }
    }
    for key in ["name", "description"] {
        if !fields.iter().any(|f| f.key == key && !f.is_empty()) {
            return Err(format!("`{key}` is missing"));
        }
    }
    let text = body.trim();
    if text.is_empty() {
        return Err("the text is empty".into());
    }
    if text.len() > TEXT_MAX {
        return Err(format!("the text has {} bytes, more than {TEXT_MAX}", text.len()));
    }
    let tools = BUILTIN_TOOLS.iter().copied().filter(|t| allowed.contains(t) && !denied.contains(t)).collect();
    Ok(AgentFile { path: path.to_string(), sha256: sha256::hex(bytes), text: text.to_string(), model, effort, tools, left_out })
}

/// Parses the agent file `path` with the content `bytes`.
pub fn parse(path: &str, bytes: &[u8]) -> Result<AgentFile, AgentFileError> {
    read(path, bytes).map_err(|why| AgentFileError(format!("{path}: {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "---\nname: r\ndescription: d\n";

    /// A file with `more` after `name` and `description`, so its first line is line 4.
    fn file(more: &str) -> String {
        format!("{HEAD}{more}\n---\nBe strict.\n")
    }

    fn ok(more: &str) -> AgentFile {
        parse("a.md", file(more).as_bytes()).unwrap_or_else(|e| panic!("{more:?}: {e}"))
    }

    fn err(text: &str) -> String {
        let e = parse("a.md", text.as_bytes()).expect_err(text).0;
        assert!(!e.contains('\n'), "{e}");
        e.strip_prefix("a.md: ").unwrap_or_else(|| panic!("{e}")).to_string()
    }

    fn odd(key: &str) -> String {
        format!("`{key}` on line 4 has a form that is not supported")
    }

    #[test]
    fn the_whole_file_with_either_line_end() {
        let text = "---\n\n# who\nname: reviewer\ndescription: Reviews: all of it # really\ntools: Read, Bash\nmodel: sonnet\n\
                    effort: high\ncolor: red\n---\n\n  You review.\n\n---\nMore.\n\n";
        for text in [text.to_string(), text.replace('\n', "\r\n")] {
            let a = parse(".claude/agents/r.md", text.as_bytes()).unwrap();
            assert_eq!((a.path.as_str(), a.sha256.as_str()), (".claude/agents/r.md", sha256::hex(text.as_bytes()).as_str()));
            assert_eq!(a.text.replace('\r', ""), "You review.\n\n---\nMore.");
            assert_eq!((a.model.as_deref(), a.effort.as_deref()), (Some("sonnet"), Some("high")));
            assert_eq!((a.tools, a.left_out), (vec!["Bash", "Read"], vec![]));
        }
        let a = ok("");
        assert_eq!((a.model, a.effort, a.tools, a.left_out), (None, None, BUILTIN_TOOLS.to_vec(), vec![]));
    }

    #[test]
    fn one_line_values_of_model_and_effort() {
        for (value, want) in [
            ("opus", Some("opus")),
            ("'opus'", Some("opus")),
            ("\"opus\"", Some("opus")),
            ("opus # the big one", Some("opus")),
            ("\"opus\"\t# the big one", Some("opus")),
            ("  a#b  ", Some("a#b")),
            ("claude-x[1m]", Some("claude-x[1m]")),
            ("inherit", None),
        ] {
            assert_eq!(ok(&format!("model: {value}")).model.as_deref(), want, "{value}");
        }
        for word in &RuntimeId::ClaudeCode.data().efforts {
            assert_eq!(ok(&format!("effort: '{word}'")).effort.as_ref(), Some(word));
        }
        assert_eq!(err(&file("effort: extreme")), "`effort` = \"extreme\" is not one of low, medium, high, xhigh, max");
        assert_eq!(err(&file("model: a b")), odd("model"), "no white space, as in the profile");
    }

    #[test]
    fn every_form_of_a_tool_list() {
        for form in [
            " Read, Bash",
            " Read Bash",
            " Read,Bash # two",
            " 'Read, Bash'",
            " \"Read Bash\" # two",
            " [Read, Bash]",
            " [ Read, \"Bash\", ]  # two",
            " ['Read, Bash']",
            " [Read Bash]",
            "\n  - Read\n  - Bash",
            "\n- Read\n\n# and\n- \"Bash\" # it",
            " # two\n  - Read, Bash",
        ] {
            let a = ok(&format!("tools:{form}"));
            assert_eq!((a.tools, a.left_out), (vec!["Bash", "Read"], vec![]), "{form:?}");
            let a = ok(&format!("disallowedTools:{form}"));
            assert_eq!((a.tools, a.left_out), (vec!["Write", "Edit", "Glob", "Grep"], vec![]), "{form:?}");
        }
    }

    #[test]
    fn what_the_tool_lists_leave() {
        let all = BUILTIN_TOOLS;
        for (fields, tools, left_out) in [
            ("tools: *", all, &[][..]),
            ("tools: \"*\"", all, &[]),
            ("tools: []", &[], &[]),
            ("disallowedTools: []", all, &[]),
            ("disallowedTools: *", &[], &[]),
            ("tools: Grep, Bash, Grep", &["Bash", "Grep"], &[]),
            ("tools: Read, WebFetch, Agent, mcp__x, bash", &["Read"], &["WebFetch", "Agent", "mcp__x", "bash"]),
            ("tools: Bash(git log:*), Bash(git diff *, x) Read", &["Bash", "Read"], &["Bash(git log:*)", "Bash(git diff *, x)"]),
            ("tools: [Bash(git log:*), Bash(a, b), Read]", &["Bash", "Read"], &["Bash(git log:*)", "Bash(a, b)"]),
            ("tools: Bash(echo \"it's\"), Read # it's (", &["Bash", "Read"], &["Bash(echo \"it's\")"]),
            ("disallowedTools: Bash(rm:*)", &["Read", "Write", "Edit", "Glob", "Grep"], &["Bash(rm:*)"]),
            ("tools: Read, Bash\ndisallowedTools: Bash, WebSearch", &["Read"], &["WebSearch"]),
            ("disallowedTools: Bash\ntools: Read, Bash", &["Read"], &[]),
        ] {
            let a = ok(fields);
            assert_eq!((a.tools, a.left_out), (tools.to_vec(), left_out.iter().map(|s| s.to_string()).collect()), "{fields}");
        }
    }

    #[test]
    fn other_forms_of_the_four_fields_are_refused_with_the_line() {
        for key in ["model", "effort", "tools", "disallowedTools"] {
            for form in [
                "",
                " # none",
                " ~",
                " null",
                " \"\"",
                " ''",
                " {}",
                " |\n  opus",
                " >\n  opus",
                " high\n  more",
                " \"high\n  more\"",
                " \"a\\tb\"",
                " 'a\\b'",
                " &a high",
                " *a",
                " !!str high",
                " \"high",
                " 'high",
                " \"high\" more",
                " \"high\"#x",
                " [Read,\n  Bash]",
                " a: b",
                " - Read",
                " @x",
                " {a: b}",
                "\n  a: b",
                "\n  high",
                " high(",
                " high)",
                " )high(",
                " (high",
                " high\"",
                " hi'gh",
                " \"high(\"",
                " \"high'\"",
                " high(\"x)",
                " high(  # )",
            ] {
                assert_eq!(err(&file(&format!("{key}:{form}"))), odd(key), "{key}:{form:?}");
            }
        }
        for form in [
            " Bash(git",
            " Bash(echo #x)",
            " Read)",
            " [Bash(git]",
            " [Read",
            " [Read,, Bash]",
            " [Read] x",
            " [[Read]]",
            " [Read, \"Bash]",
            " [Read, &a]",
            " [\"a\\b\"]",
            " [\"\"]",
            " [{a: b}]",
            " Read\n  - Bash",
            "\n  - Read\n    - Bash",
            "\n  - Read\n    more",
            "\n  -",
            "\n  - - Read",
            "\n  - a: b",
            "\n  - |",
            "\n  - [Read]",
            "\n  - \"Read",
            "\n  - Bash(git",
            "\n  -Read",
            " Write, \"Edit",
            " Write 'Edit",
            " Write, Edit\"",
            " Write\", \"Edit",
            " Write, \"Edit\"",
            " \"Write, 'Edit\"",
            " [Write, Edit\"]",
            " [\"Write, 'Edit\"]",
            "\n  - Write\n  - Edit'",
            "\n  - Write, \"Edit",
            " Read, Bash(echo \"x)",
            " Bash(echo 'x), Bash(echo y')",
        ] {
            for key in ["tools", "disallowedTools"] {
                assert_eq!(err(&file(&format!("{key}:{form}"))), odd(key), "{key}:{form:?}");
            }
        }
        for key in ["model", "effort"] {
            for form in [" []", " [high]", "\n  - high"] {
                assert_eq!(err(&file(&format!("{key}:{form}"))), odd(key), "{key}:{form:?}");
            }
        }
    }

    #[test]
    fn every_other_field_by_its_row() {
        let empty = ["", " # none", " \"\"", " ''", " []", " {}", " ~", " null", "\n\n  # none"];
        let filled = [" x", " |", " [", " 'a' # b", "\n  PreToolUse:\n    - matcher: Bash", "\n- x"];
        for key in ["hooks", "skills", "mcpServers", "initialPrompt"] {
            for form in empty {
                assert_eq!(ok(&format!("{key}:{form}")).left_out, Vec::<String>::new(), "{key}:{form:?}");
            }
            for form in filled {
                let want = format!("`{key}` is not supported, use a copy of the file without it");
                assert_eq!(err(&file(&format!("{key}:{form}"))), want, "{key}:{form:?}");
            }
        }
        for key in ["memory", "maxTurns", "autoCompactWindow", "background", "isolation", "experimental", "permissionMode", "omitClaudeMd"] {
            for form in empty {
                assert_eq!(ok(&format!("{key}:{form}")).left_out, Vec::<String>::new(), "{key}:{form:?}");
            }
            for form in filled {
                assert_eq!(ok(&format!("{key}:{form}")).left_out, [key], "{key}:{form:?}");
            }
        }
        for (field, left_out) in [
            ("permissionMode: dontAsk", &[][..]),
            ("permissionMode: 'dontAsk' # it is", &[]),
            ("permissionMode: bypassPermissions", &["permissionMode"]),
            ("omitClaudeMd: true", &[]),
            ("omitClaudeMd: false", &["omitClaudeMd"]),
            ("color: red", &[]),
            ("color:\n  a: b", &[]),
            ("disalowedTools: Bash", &["disalowedTools"]),
            ("whatever:", &["whatever"]),
            ("Hooks: x", &["Hooks"]),
            ("permissionMode: plan\ntools: Read, WebFetch\nmaxTurns: 3", &["permissionMode", "WebFetch", "maxTurns"]),
        ] {
            assert_eq!(ok(field).left_out, left_out, "{field}");
        }
        assert_eq!(ok("disalowedTools: Bash").tools, BUILTIN_TOOLS, "a misspelt field takes nothing away, but is seen");
    }

    #[test]
    fn name_and_description_must_not_be_empty() {
        let text = |name: &str, description: &str| format!("---\nname:{name}\ndescription:{description}\n---\nx\n");
        for form in ["", " \"\"", " ~ # none", "\n  # none"] {
            assert_eq!(err(&text(form, " d")), "`name` is missing", "{form:?}");
            assert_eq!(err(&text(" n", form)), "`description` is missing", "{form:?}");
        }
        for form in [" Use it: always", " |\n  Two\n  lines", " \"a\n  b\"", "\n  below"] {
            parse("a.md", text(" n", form).as_bytes()).unwrap_or_else(|e| panic!("{form:?}: {e}"));
        }
        assert_eq!(err("---\n---\nx\n"), "`name` is missing");
        assert_eq!(err("---\nname: n\n---\nx\n"), "`description` is missing");
    }

    #[test]
    fn lines_that_cannot_be_read() {
        for line in
            ["just text", "\"hooks\": x", "hooks : x", "hooks:x", "? hooks", "<<: *x", "...", "--- x", "-x", "]", "}", "a b: c", ": x", "color: red\rhooks: x"]
        {
            assert_eq!(err(&file(line)), "line 4 cannot be read", "{line:?}");
        }
        for first in ["  indented: x", "- item", "-"] {
            assert_eq!(err(&format!("---\n# a\n{first}\nname: n\n---\nx\n")), "line 3 cannot be read", "{first:?}");
        }
        assert_eq!(err(&file("tools: Read\n\ntools: Bash")), "`tools` on line 6 is given twice");
        assert_eq!(err(&file("hooks:\nname: b").replace('\n', "\r\n")), "`name` on line 5 is given twice");
    }

    #[test]
    fn file_errors() {
        for text in ["", "Be strict.\n", "\n---\nname: n\n---\nx\n", "--- \nname: n\n---\nx\n", "\u{feff}---\nname: n\n---\nx\n"] {
            assert_eq!(err(text), "no front matter on line 1", "{text:?}");
        }
        for text in ["---", "---\n", "---\nname: n\n", "---\nname: n\n ---\n"] {
            assert_eq!(err(text), "the front matter has no end", "{text:?}");
        }
        for body in ["", "\n", "\n \r\n\t\n"] {
            assert_eq!(err(&format!("{HEAD}---{body}")), "the text is empty", "{body:?}");
        }
        let of = |n: usize| format!("{HEAD}---\n\n{}\n\n", "é".repeat(n / 2));
        assert_eq!(parse("a.md", of(TEXT_MAX).as_bytes()).unwrap().text.len(), TEXT_MAX);
        assert_eq!(err(&of(TEXT_MAX + 2)), "the text has 16002 bytes, more than 16000");
        assert_eq!(parse("x/a.md", b"---\n\xff").unwrap_err().to_string(), "x/a.md: not UTF-8");
    }
}
