//! The design note of a design step (M2 contract sections 2, 5 and 6): where the author drafts it, the mechanical design lint
//! the MCP server runs on the copy at `result`, and the `## Files` entries the brief's
//! `# Files` section is made from.
//!
//! The lint: the note is UTF-8 and 1 to [`NOTE_MAX_BYTES`] bytes; each of [`HEADINGS`] is
//! a whole Markdown heading line (outside code fences), once, with at least one non-empty
//! line before the next heading of level 1 or 2 (a `###` sub-heading is part of the section
//! above it); every non-empty line under `## Files`, a sub-heading included, is `- <path>` or
//! `- <path> (new)` with a normalised repository-relative path (optionally in backticks)
//! that is a file at the start commit unless marked `(new)`; at most [`FILES_MAX`]
//! entries. Every problem found is reported, so one refusal names them all.

use std::collections::HashSet;

/// Where the author writes the draft, relative to the worktree (never committed).
pub const DRAFT_PATH: &str = ".lanefactory/design.draft.md";
/// The accepted note, in the build folder (`paths.design`).
pub const DESIGN_FILE: &str = "design.md";
/// The draft of a `blocked` design step, moved into its step folder.
pub const BLOCKED_DRAFT: &str = "design.draft.md";
/// The attempt-local copy of the draft in the step folder that the lint runs on.
pub const LINT_COPY: &str = "design.copy.md";
/// The largest accepted note, in bytes; also the brief's `# Draft` cap in characters.
pub const NOTE_MAX_BYTES: usize = 12_000;
/// The most `## Files` entries.
pub const FILES_MAX: usize = 40;
/// The required headings, in the order the role text gives them.
pub const HEADINGS: [&str; 5] = ["## Problem", "## Approach", "## Files", "## Acceptance", "## Out of scope"];
/// The most problems one refusal lists.
const PROBLEMS_SHOWN: usize = 12;

/// One `## Files` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// The repository-relative path as written (backticks removed).
    pub path: String,
    /// Marked ` (new)`.
    pub new: bool,
}

/// Whether `line` opens or closes a fenced code block.
fn is_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

/// The level of a Markdown ATX heading line (`#` to `######` and a space or nothing), or
/// `None` for another line.
fn heading_level(line: &str) -> Option<usize> {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return None;
    }
    let hashes = t.bytes().take_while(|&b| b == b'#').count();
    ((1..=6).contains(&hashes) && t[hashes..].chars().next().is_none_or(|c| c == ' ' || c == '\t')).then_some(hashes)
}

/// The note's sections: each heading line of level 1 or 2 outside code fences with the
/// lines up to the next such heading, so a `###` sub-heading belongs to the section above
/// it.
fn sections(text: &str) -> Vec<(&str, Vec<&str>)> {
    let mut out: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if is_fence(line) {
            fenced = !fenced;
        } else if !fenced && heading_level(line).is_some_and(|l| l <= 2) {
            out.push((line.trim_end(), Vec::new()));
            continue;
        }
        if let Some((_, body)) = out.last_mut() {
            body.push(line);
        }
    }
    out
}

/// Whether `p` is a normalised repository-relative path: not empty, not absolute, no
/// empty, `.` or `..` component, no trailing `/`.
pub fn normalised(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Parses one non-empty `## Files` line: `- <path>` or `- <path> (new)`.
fn file_entry(line: &str) -> Option<FileEntry> {
    let rest = line.trim().strip_prefix("- ")?.trim();
    let (rest, new) = match rest.strip_suffix("(new)") {
        Some(r) if r.ends_with(' ') => (r.trim_end(), true),
        _ => (rest, false),
    };
    let path = match rest.strip_prefix('`').and_then(|r| r.strip_suffix('`')) {
        Some(p) => p,
        None => rest,
    };
    (!path.is_empty()).then(|| FileEntry { path: path.to_string(), new })
}

/// The `## Files` entries of a note (one that passed the lint), in order.
pub fn files(text: &str) -> Vec<FileEntry> {
    sections(text)
        .into_iter()
        .filter(|(h, _)| *h == "## Files")
        .flat_map(|(_, body)| body.into_iter().filter(|l| !l.trim().is_empty()).filter_map(file_entry).collect::<Vec<_>>())
        .collect()
}

/// The design lint. `at_start` holds the files of the start commit. The note's text, or
/// every problem found.
pub fn lint<'a>(bytes: &'a [u8], at_start: &HashSet<String>) -> Result<&'a str, Vec<String>> {
    if bytes.is_empty() {
        return Err(vec!["the note is empty".into()]);
    }
    if bytes.len() > NOTE_MAX_BYTES {
        return Err(vec![format!("the note is more than {NOTE_MAX_BYTES} bytes; shorten it")]);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| vec!["the note is not UTF-8".to_string()])?;
    let secs = sections(text);
    let mut problems = Vec::new();
    for h in HEADINGS {
        let found: Vec<&Vec<&str>> = secs.iter().filter(|(l, _)| *l == h).map(|(_, b)| b).collect();
        match found.as_slice() {
            [] => problems.push(format!("no `{h}` heading line")),
            [body] if body.iter().all(|l| l.trim().is_empty()) => problems.push(format!("the `{h}` section is empty")),
            [_] => {}
            _ => problems.push(format!("`{h}` appears {} times; give it once", found.len())),
        }
    }
    let files_body = secs.iter().find(|(l, _)| *l == "## Files").map(|(_, b)| b.as_slice()).unwrap_or(&[]);
    let mut n = 0;
    for line in files_body.iter().filter(|l| !l.trim().is_empty()) {
        n += 1;
        let Some(e) = file_entry(line) else {
            problems.push(format!("`## Files` line `{}` is not `- <path>` or `- <path> (new)`", line.trim()));
            continue;
        };
        if !normalised(&e.path) {
            problems.push(format!("`## Files` path `{}` is not a normalised path relative to the repository root", e.path));
        } else if !e.new && !at_start.contains(&e.path) {
            problems.push(format!("`## Files` path `{}` is not a file at the start commit; mark a new file `(new)`", e.path));
        }
    }
    if n > FILES_MAX {
        problems.push(format!("`## Files` lists {n} paths, more than {FILES_MAX}"));
    }
    if problems.is_empty() {
        Ok(text)
    } else {
        if problems.len() > PROBLEMS_SHOWN {
            let more = problems.len() - PROBLEMS_SHOWN;
            problems.truncate(PROBLEMS_SHOWN);
            problems.push(format!("{more} more"));
        }
        Err(problems)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> HashSet<String> {
        ["src/lib.rs", "README.md", "docs/a b.md"].into_iter().map(String::from).collect()
    }

    fn note(files: &str) -> String {
        format!(
            "# Retry\n\n## Problem\nRequests fail on a flaky network.\n\n## Approach\nWrap send in a loop.\n\n\
             ## Files\n{files}\n## Acceptance\n- three tries\n\n## Out of scope\nBackoff.\n"
        )
    }

    #[test]
    fn a_good_note_passes_and_lists_its_files() {
        let text = note("- src/lib.rs\n- `docs/a b.md`\n- src/retry.rs (new)\n");
        assert_eq!(lint(text.as_bytes(), &tree()), Ok(text.as_str()));
        assert_eq!(
            files(&text),
            [
                FileEntry { path: "src/lib.rs".into(), new: false },
                FileEntry { path: "docs/a b.md".into(), new: false },
                FileEntry { path: "src/retry.rs".into(), new: true },
            ]
        );
    }

    fn problems(text: &str) -> Vec<String> {
        lint(text.as_bytes(), &tree()).unwrap_err()
    }

    #[test]
    fn size_and_encoding() {
        assert_eq!(problems(""), ["the note is empty"]);
        assert_eq!(lint(b"\xff\xfe", &tree()).unwrap_err(), ["the note is not UTF-8"]);
        let long = note("- src/lib.rs\n") + &"x".repeat(NOTE_MAX_BYTES);
        assert_eq!(problems(&long), ["the note is more than 12000 bytes; shorten it"]);
        let pad = NOTE_MAX_BYTES - note("- src/lib.rs\n").len();
        let exact = note("- src/lib.rs\n") + &"y".repeat(pad);
        assert!(lint(exact.as_bytes(), &tree()).is_ok());
    }

    #[test]
    fn headings_are_whole_lines_outside_fences_once_and_not_empty() {
        let text = note("- src/lib.rs\n").replace("## Approach\n", "## Approach and plan\n");
        assert_eq!(problems(&text), ["no `## Approach` heading line"]);
        let text = note("- src/lib.rs\n").replace("## Problem\n", "```\n## Problem\n```\n");
        assert!(problems(&text).contains(&"no `## Problem` heading line".to_string()));
        let text = note("- src/lib.rs\n").replace("Backoff.\n", "\n   \n");
        assert_eq!(problems(&text), ["the `## Out of scope` section is empty"]);
        let text = note("- src/lib.rs\n") + "## Problem\nagain\n";
        assert_eq!(problems(&text), ["`## Problem` appears 2 times; give it once"]);
        // A heading of level 1 or 2 ends the section above it.
        let text = note("- src/lib.rs\n").replace("Backoff.\n", "## Later\nBackoff.\n");
        assert_eq!(problems(&text), ["the `## Out of scope` section is empty"]);
        // A deeper heading does not; `## Approach` with only steps passes.
        let text = note("- src/lib.rs\n").replace("Wrap send in a loop.\n", "### Step 1\nWrap send in a loop.\n");
        assert!(lint(text.as_bytes(), &tree()).is_ok(), "{:?}", lint(text.as_bytes(), &tree()));
        // Trailing spaces after a heading are allowed.
        let text = note("- src/lib.rs\n").replace("## Problem\n", "## Problem  \n");
        assert!(lint(text.as_bytes(), &tree()).is_ok());
        let none = problems("just text\n");
        assert_eq!(none.len(), 5, "{none:?}");
    }

    #[test]
    fn files_entries() {
        let cases = [
            ("src/lib.rs\n", "`## Files` line `src/lib.rs` is not `- <path>` or `- <path> (new)`"),
            ("- src/lib.rs: add retry\n", "`## Files` path `src/lib.rs: add retry` is not a file at the start commit"),
            ("- /etc/passwd\n", "`## Files` path `/etc/passwd` is not a normalised path"),
            ("- src/../x.rs (new)\n", "`## Files` path `src/../x.rs` is not a normalised path"),
            ("- ./src/lib.rs\n", "`## Files` path `./src/lib.rs` is not a normalised path"),
            ("- src/\n", "`## Files` path `src/` is not a normalised path"),
            ("- src/gone.rs\n", "`## Files` path `src/gone.rs` is not a file at the start commit; mark a new file `(new)`"),
            ("- src\n", "`## Files` path `src` is not a file at the start commit"),
        ];
        for (files, want) in cases {
            let p = problems(&note(files));
            assert!(p.len() == 1 && p[0].starts_with(want), "{files:?}: {p:?}");
        }
        // Entries below a sub-heading are linted and listed; the
        // sub-heading itself is not an entry.
        let text = note("- src/lib.rs\n### Tests\n- src/gone.rs\n- tests/retry.rs (new)\n");
        assert_eq!(
            problems(&text),
            [
                "`## Files` line `### Tests` is not `- <path>` or `- <path> (new)`",
                "`## Files` path `src/gone.rs` is not a file at the start commit; mark a new file `(new)`"
            ]
        );
        let paths: Vec<String> = files(&text).into_iter().map(|e| e.path).collect();
        assert_eq!(paths, ["src/lib.rs", "src/gone.rs", "tests/retry.rs"]);
        let many: String = (0..=FILES_MAX).map(|i| format!("- f{i}.rs (new)\n")).collect();
        assert_eq!(problems(&note(&many)), ["`## Files` lists 41 paths, more than 40"]);
        let max: String = (0..FILES_MAX).map(|i| format!("- f{i}.rs (new)\n")).collect();
        assert_eq!(files(&note(&max)).len(), FILES_MAX);
        assert!(lint(note(&max).as_bytes(), &tree()).is_ok());
        // Every problem is reported, up to a limit.
        let bad: String = (0..20).map(|i| format!("- gone{i}.rs\n")).collect();
        let p = problems(&note(&bad));
        assert_eq!(p.len(), PROBLEMS_SHOWN + 1);
        assert_eq!(p.last().unwrap(), "8 more");
    }
}
