//! The definition snapshot (contract section 2): the
//! agent's system prompt per model class, built from the shared rules, the project's primer
//! at the base commit and a map of the base commit's tracked files, stored once under
//! `<root>/definitions/<key>/` and never rewritten.
//!
//! `key` = lowercase hex SHA-256 over the length-prefixed parts `lane-definition-1`,
//! adapter id, class, shared rules, primer bytes (empty if absent), file map. Nothing that
//! varies by build, step or token is an input, so builds of one repository state share the
//! definition and its request prefix.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use crate::layout::{Layout, create_dir_synced, write_synced};
use crate::sha256;

/// The primer's path in the repository, read at the base commit.
pub const PRIMER_PATH: &str = ".lanefactory/primer.md";
/// A primer above this many bytes fails `setup` (no silent truncation).
pub const PRIMER_CAP: usize = 8_000;
/// The file map's line limit.
pub const FILE_MAP_LINES: usize = 300;
/// The files of a definition folder.
pub const DEFINITION_FILE: &str = "definition.md";
pub const INPUTS_FILE: &str = "inputs.json";

/// A definition: its key and its body (the agent's system prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub key: String,
    pub body: String,
}

/// Why a definition could not be made (`setup` `failed` with this text).
#[derive(Debug)]
pub enum DefinitionError {
    /// The primer has this many bytes, more than [`PRIMER_CAP`].
    PrimerTooLarge(usize),
    PrimerNotUtf8,
    Io(PathBuf, io::Error),
}

impl fmt::Display for DefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DefinitionError::PrimerTooLarge(n) => {
                write!(f, "{PRIMER_PATH} has {n} bytes, more than its limit of {PRIMER_CAP}")
            }
            DefinitionError::PrimerNotUtf8 => write!(f, "{PRIMER_PATH} is not UTF-8"),
            DefinitionError::Io(p, e) => write!(f, "cannot write the definition {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for DefinitionError {}

/// The file map of a tracked file list (`git ls-tree -r --name-only -z <base>`): the paths
/// byte-sorted, one per line, when there are at most [`FILE_MAP_LINES`]; otherwise one line
/// `<dir>/ <count>` per directory prefix of up to two levels and one line per root file,
/// byte-sorted, cut to [`FILE_MAP_LINES`] lines of which the last is `(<n> more)`, `n` the
/// lines left out. Every line ends in `\n`.
pub fn file_map(paths: &[String]) -> String {
    let mut sorted: Vec<&str> = paths.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let lines: Vec<String> = if sorted.len() <= FILE_MAP_LINES {
        sorted.iter().map(|p| p.to_string()).collect()
    } else {
        // Key: a root file's name, or a directory prefix ending in `/` with its count.
        let mut groups: std::collections::BTreeMap<String, Option<usize>> = Default::default();
        for p in &sorted {
            let parts: Vec<&str> = p.split('/').collect();
            if parts.len() == 1 {
                groups.insert(p.to_string(), None);
            } else {
                let depth = (parts.len() - 1).min(2);
                let prefix = format!("{}/", parts[..depth].join("/"));
                *groups.entry(prefix).or_insert(Some(0)).get_or_insert(0) += 1;
            }
        }
        groups
            .into_iter()
            .map(|(k, n)| match n {
                Some(n) => format!("{k} {n}"),
                None => k,
            })
            .collect()
    };
    let mut out = String::new();
    let shown = if lines.len() > FILE_MAP_LINES { FILE_MAP_LINES - 1 } else { lines.len() };
    for l in &lines[..shown] {
        out.push_str(l);
        out.push('\n');
    }
    if shown < lines.len() {
        out.push_str(&format!("({} more)\n", lines.len() - shown));
    }
    out
}

/// The definition key.
pub fn key(adapter: &str, class: &str, rules: &str, primer: &[u8], map: &str) -> String {
    sha256::hex_parts(&[b"lane-definition-1", adapter.as_bytes(), class.as_bytes(), rules.as_bytes(), primer, map.as_bytes()])
}

/// The definition body: the shared rules, `## Project notes` with the primer when it is
/// not empty, `## Files` with the file map.
pub fn body(rules: &str, primer: &str, map: &str) -> String {
    let mut out = rules.to_string();
    let mut section = |heading: &str, text: &str| {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("\n## {heading}\n\n{text}"));
        if !text.is_empty() && !text.ends_with('\n') {
            out.push('\n');
        }
    };
    if !primer.is_empty() {
        section("Project notes", primer);
    }
    section("Files", map);
    out
}

/// `inputs.json`: the schema, adapter, class and the SHA-256 of each content input.
pub fn inputs_json(adapter: &str, class: &str, rules: &str, primer: &[u8], map: &str) -> Vec<u8> {
    let v = json!({
        "schema": 1,
        "adapter": adapter,
        "class": class,
        "shared_rules_sha256": sha256::hex(rules.as_bytes()),
        "primer_sha256": sha256::hex(primer),
        "file_map_sha256": sha256::hex(map.as_bytes()),
    });
    let mut b = serde_json::to_vec(&v).expect("JSON values serialise");
    b.push(b'\n');
    b
}

/// Checks the primer (at most [`PRIMER_CAP`] bytes, UTF-8) and gives its text; an absent
/// primer is empty.
pub fn check_primer(primer: Option<&[u8]>) -> Result<&str, DefinitionError> {
    let bytes = primer.unwrap_or_default();
    if bytes.len() > PRIMER_CAP {
        return Err(DefinitionError::PrimerTooLarge(bytes.len()));
    }
    std::str::from_utf8(bytes).map_err(|_| DefinitionError::PrimerNotUtf8)
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Makes sure the definition of `class` exists under the state root and gives its key and
/// body. An existing `<key>` folder is reused unread. Otherwise both files are written to
/// a staging folder `<key>.tmp-<pid>-<n>`, which is renamed to `<key>`; when another
/// process published the key first, its populated folder counts as success and only the
/// staging folder is removed. The `definitions` folder is synced before
/// returning, so the key may be recorded in the `setup` result.
pub fn ensure(layout: &Layout, adapter: &str, class: &str, primer: Option<&[u8]>, map: &str) -> Result<Definition, DefinitionError> {
    ensure_with(layout, adapter, class, crate::texts::SHARED_RULES, primer, map)
}

/// [`ensure`] with the shared rules given.
pub fn ensure_with(layout: &Layout, adapter: &str, class: &str, rules: &str, primer: Option<&[u8]>, map: &str) -> Result<Definition, DefinitionError> {
    let primer_text = check_primer(primer)?;
    let primer_bytes = primer_text.as_bytes();
    let def = Definition { key: key(adapter, class, rules, primer_bytes, map), body: body(rules, primer_text, map) };
    let target = layout.definition(&def.key);
    let parent = target.parent().expect("a definition folder has a parent").to_path_buf();
    let io_err = |p: &Path| {
        let p = p.to_path_buf();
        move |e: io::Error| DefinitionError::Io(p, e)
    };
    if !target.exists() {
        create_dir_synced(&parent).map_err(io_err(&parent))?;
        static N: AtomicU64 = AtomicU64::new(0);
        let staging = parent.join(format!("{}.tmp-{}-{}", def.key, std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&staging);
        let staged = (|| {
            fs::create_dir(&staging)?;
            write_synced(&staging.join(DEFINITION_FILE), def.body.as_bytes())?;
            write_synced(&staging.join(INPUTS_FILE), &inputs_json(adapter, class, rules, primer_bytes, map))
        })();
        if let Err(e) = staged {
            let _ = fs::remove_dir_all(&staging);
            return Err(io_err(&staging)(e));
        }
        if let Err(e) = fs::rename(&staging, &target) {
            let _ = fs::remove_dir_all(&staging);
            let populated = fs::read_dir(&target).is_ok_and(|mut d| d.next().is_some());
            if !populated {
                return Err(io_err(&target)(e));
            }
        }
    }
    sync_dir(&parent).map_err(io_err(&parent))?;
    Ok(def)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn paths(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("f{i:04}")).collect()
    }

    #[test]
    fn key_vectors() {
        let k = key("claude-code", "worker", "rules\n", b"", "a.rs\n");
        assert_eq!(k, "dbf8573ae4b9212ea21b86c44b0d67e2eb03261c14ac8398232693974a7139b9");
        // The encoding: 8-byte big-endian length, then the bytes, for each part.
        let mut buf = Vec::new();
        for p in [&b"lane-definition-1"[..], b"claude-code", b"worker", b"rules\n", b"", b"a.rs\n"] {
            buf.extend_from_slice(&(p.len() as u64).to_be_bytes());
            buf.extend_from_slice(p);
        }
        assert_eq!(k, sha256::hex(&buf));
        // Each input counts.
        for other in [
            key("other", "worker", "rules\n", b"", "a.rs\n"),
            key("claude-code", "author", "rules\n", b"", "a.rs\n"),
            key("claude-code", "worker", "rules2\n", b"", "a.rs\n"),
            key("claude-code", "worker", "rules\n", b"notes", "a.rs\n"),
            key("claude-code", "worker", "rules\n", b"", "b.rs\n"),
        ] {
            assert_ne!(other, k);
        }
    }

    #[test]
    fn file_map_lists_up_to_300_paths_byte_sorted() {
        let map = file_map(&["src/b.rs".into(), "Z".into(), "a".into(), "src/a.rs".into(), "a".into()]);
        assert_eq!(map, "Z\na\nsrc/a.rs\nsrc/b.rs\n");
        let map = file_map(&paths(300));
        assert_eq!(map.lines().count(), 300);
        assert!(map.starts_with("f0000\n") && map.ends_with("f0299\n"));
        assert_eq!(file_map(&[]), "");
    }

    #[test]
    fn file_map_above_300_paths_groups_by_two_level_prefix() {
        let mut p: Vec<String> = (0..200).map(|i| format!("src/core/m{i}.rs")).collect();
        p.extend((0..100).map(|i| format!("src/x{i}.rs")));
        p.extend((0..5).map(|i| format!("docs/a/b/c/d{i}.md")));
        p.push("README.md".into());
        p.push("Cargo.toml".into());
        assert_eq!(file_map(&p), "Cargo.toml\nREADME.md\ndocs/a/ 5\nsrc/ 100\nsrc/core/ 200\n");
    }

    #[test]
    fn file_map_is_cut_at_300_lines() {
        let p: Vec<String> = (0..450).map(|i| format!("d{i:03}/f")).collect();
        let map = file_map(&p);
        let lines: Vec<&str> = map.lines().collect();
        assert_eq!(lines.len(), 300);
        assert_eq!(lines[0], "d000/ 1");
        assert_eq!(lines[298], "d298/ 1");
        assert_eq!(lines[299], "(151 more)");
    }

    #[test]
    fn body_and_primer() {
        let b = body("rules\n", "", "a.rs\n");
        assert_eq!(b, "rules\n\n## Files\n\na.rs\n");
        let b = body("rules\n", "Use tabs.", "a.rs\n");
        assert_eq!(b, "rules\n\n## Project notes\n\nUse tabs.\n\n## Files\n\na.rs\n");
        assert!(check_primer(None).unwrap().is_empty());
        assert!(check_primer(Some(&[b'x'; PRIMER_CAP])).is_ok());
        let err = check_primer(Some(&[b'x'; PRIMER_CAP + 1])).unwrap_err();
        assert_eq!(err.to_string(), ".lanefactory/primer.md has 8001 bytes, more than its limit of 8000");
        assert!(matches!(check_primer(Some(b"\xff")), Err(DefinitionError::PrimerNotUtf8)));
    }

    #[test]
    fn ensure_writes_once_and_reuses_an_existing_key() {
        let tmp = TempDir::new("definition");
        let layout = Layout::new(tmp.path());
        let d = ensure(&layout, "claude-code", "worker", None, "a.rs\n").unwrap();
        assert_eq!(d.key, key("claude-code", "worker", crate::texts::SHARED_RULES, b"", "a.rs\n"));
        assert!(d.body.starts_with(crate::texts::SHARED_RULES) && !d.body.contains("## Project notes"));
        let dir = layout.definition(&d.key);
        assert_eq!(fs::read_to_string(dir.join(DEFINITION_FILE)).unwrap(), d.body);
        let inputs: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(INPUTS_FILE)).unwrap()).unwrap();
        assert_eq!(inputs["schema"], 1);
        assert_eq!(inputs["class"], "worker");
        assert_eq!(inputs["primer_sha256"], sha256::hex(b""));
        assert_eq!(inputs["file_map_sha256"], sha256::hex(b"a.rs\n"));
        assert_eq!(inputs.as_object().unwrap().len(), 6);
        // Reused unread: a changed file stays as it is.
        fs::write(dir.join(DEFINITION_FILE), "tampered").unwrap();
        let again = ensure(&layout, "claude-code", "worker", None, "a.rs\n").unwrap();
        assert_eq!(again, d);
        assert_eq!(fs::read_to_string(dir.join(DEFINITION_FILE)).unwrap(), "tampered");
        // A primer gives another key; an empty primer is the absent one.
        let p = ensure(&layout, "claude-code", "worker", Some(b"Use tabs.\n"), "a.rs\n").unwrap();
        assert_ne!(p.key, d.key);
        assert!(p.body.contains("## Project notes\n\nUse tabs.\n"));
        assert_eq!(ensure(&layout, "claude-code", "worker", Some(b""), "a.rs\n").unwrap().key, d.key);
        // A primer over the cap writes nothing.
        let big = vec![b'x'; PRIMER_CAP + 1];
        assert!(matches!(ensure(&layout, "claude-code", "worker", Some(&big), "a.rs\n"), Err(DefinitionError::PrimerTooLarge(8001))));
        let names: Vec<_> = fs::read_dir(tmp.path().join("definitions")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "no staging folder left: {names:?}");
    }

    #[test]
    fn concurrent_publication_of_one_key_succeeds_everywhere() {
        let tmp = TempDir::new("definition-race");
        let layout = Layout::new(tmp.path());
        let map = file_map(&paths(50));
        let keys: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|_| s.spawn(|| ensure(&layout, "claude-code", "worker", Some(b"notes\n"), &map).unwrap().key)).collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(keys.windows(2).all(|w| w[0] == w[1]));
        let names: Vec<_> = fs::read_dir(tmp.path().join("definitions")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(&keys[0])], "one folder, no staging left");
        let dir = layout.definition(&keys[0]);
        assert!(fs::read_to_string(dir.join(DEFINITION_FILE)).unwrap().contains("notes"));
        assert!(dir.join(INPUTS_FILE).is_file());
    }
}
