//! Build id and slug (contract section 8).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The longest goal slug.
pub const SLUG_MAX: usize = 40;
/// The longest domain slug.
pub const DOMAIN_MAX: usize = 20;
/// The highest numeric suffix tried.
pub const SUFFIX_MAX: u32 = 99;
/// The slug used when nothing qualifies.
const FALLBACK: &str = "build";
/// A repository folder name too generic to be a domain; its parent folder's name is used.
const GENERIC_FOLDER: &str = "src";

/// The slug of a goal: its first line with an ASCII letter or digit, lowercased, every
/// maximal run of characters outside `[a-z0-9]` turned into one `-`, trimmed of `-`, and
/// cut to at most 40 characters at a `-` where possible. `build` when no line qualifies.
pub fn slug(goal: &str) -> String {
    match goal.lines().find(|l| l.bytes().any(|b| b.is_ascii_alphanumeric())) {
        Some(line) => slug_text(line, SLUG_MAX),
        None => FALLBACK.to_string(),
    }
}

/// The domain part of a build id: the explicit value from the caller
/// (`start-build --domain`) if given, else the profile's `domain`, else the name of the
/// repository folder, except that a folder named `src` gives its parent folder's name.
/// Slugged with the goal-slug rule, cut to 20 characters; `build` when nothing qualifies.
pub fn domain(explicit: Option<&str>, profile: Option<&str>, repo: &Path) -> String {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let folder = match name(repo) {
        Some(n) if n == GENERIC_FOLDER => repo.parent().and_then(name).or(Some(n)),
        other => other,
    };
    let raw = explicit.or(profile).unwrap_or_else(|| folder.as_deref().unwrap_or(""));
    slug_text(raw, DOMAIN_MAX)
}

/// The charset and cut rule shared by goal and domain slugs: lowercased, every maximal
/// run outside `[a-z0-9]` turned into one `-`, trimmed of `-`, cut to `max` characters
/// at the last `-` within the limit (else a hard cut); `build` when empty.
fn slug_text(text: &str, max: usize) -> String {
    let mut s = String::with_capacity(text.len());
    for c in text.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-');
    if s.is_empty() {
        return FALLBACK.to_string();
    }
    // All characters are ASCII now, so byte offsets are character offsets.
    if s.len() <= max {
        return s.to_string();
    }
    let p = &s[..max];
    if s.as_bytes()[max] == b'-' {
        p.to_string()
    } else if let Some(i) = p.rfind('-') {
        p[..i].to_string()
    } else {
        p.to_string()
    }
}

/// The id candidates in order: `<domain>-<slug>-<date>`, then `-2` … `-99`.
pub fn candidates(domain: &str, slug: &str, date: &str) -> impl Iterator<Item = String> {
    let base = format!("{domain}-{slug}-{date}");
    std::iter::once(base.clone()).chain((2..=SUFFIX_MAX).map(move |n| format!("{base}-{n}")))
}

/// Why no id could be claimed (exit 2).
#[derive(Debug)]
pub enum ClaimError {
    /// Every candidate up to `-99` is taken.
    Exhausted(String),
    /// Creating the build folder failed for a reason other than "exists", or checking the
    /// branch failed.
    Io(PathBuf, io::Error),
}

impl fmt::Display for ClaimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClaimError::Exhausted(base) => write!(f, "no free build id for {base} (tried up to -{SUFFIX_MAX})"),
            ClaimError::Io(p, e) => write!(f, "cannot create build folder {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for ClaimError {}

/// Claims a build id: the first candidate whose branch `lanefactory/<candidate>` does not exist
/// (`branch_exists`) and whose folder `builds/<candidate>` is created exclusively here.
/// Returns the id and the created folder.
pub fn claim_id(
    builds: &Path,
    domain: &str,
    slug: &str,
    date: &str,
    mut branch_exists: impl FnMut(&str) -> io::Result<bool>,
) -> Result<(String, PathBuf), ClaimError> {
    for id in candidates(domain, slug, date) {
        let dir = builds.join(&id);
        match branch_exists(&format!("lanefactory/{id}")) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => return Err(ClaimError::Io(dir, e)),
        }
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ClaimError::Io(dir, e)),
        }
    }
    Err(ClaimError::Exhausted(format!("{domain}-{slug}-{date}")))
}

/// Whether branch `name` exists in the repository at `repo` (`git rev-parse --verify`).
pub fn git_branch_exists(repo: &Path, name: &str) -> io::Result<bool> {
    let out = crate::util::git_command(repo)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{name}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    match out.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(io::Error::other(format!("git rev-parse failed: {out}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_table() {
        let forty = "a".repeat(40);
        let cases: &[(&str, &str)] = &[
            ("", "build"),
            ("   \n\t\n", "build"),
            ("!!! ??? ***", "build"),
            ("--- \n*** \nAdd retry", "add-retry"),
            ("# Add retry to the HTTP client\n\nmore text", "add-retry-to-the-http-client"),
            ("Add retry", "add-retry"),
            ("  Fix: crash on empty input!  ", "fix-crash-on-empty-input"),
            ("Café au lait für alle", "caf-au-lait-f-r-alle"),
            ("日本語 only then ascii 42", "only-then-ascii-42"),
            (&forty, &forty),
            // 41 characters, no separator: cut at character 40.
            (&("b".repeat(41)), &("b".repeat(40))),
            // 40 characters then a separator at 41: kept whole.
            (&format!("{} tail", "c".repeat(40)), &("c".repeat(40))),
            // Longer than 40, a '-' in the first 40: cut at the last one.
            ("implement the retry policy for outgoing requests now", "implement-the-retry-policy-for-outgoing"),
            // Character 41 is a letter and the last '-' is early.
            (&format!("ab {}", "d".repeat(45)), "ab"),
        ];
        for (goal, want) in cases {
            assert_eq!(slug(goal), *want, "goal {goal:?}");
            assert!(slug(goal).len() <= SLUG_MAX);
        }
    }

    #[test]
    fn domain_precedence_and_rule() {
        let repo = Path::new("/src/Payments_Service");
        assert_eq!(domain(Some("Billing API"), Some("profile"), repo), "billing-api");
        assert_eq!(domain(None, Some("ledger"), repo), "ledger");
        assert_eq!(domain(None, None, repo), "payments-service");
        assert_eq!(domain(None, None, Path::new("/")), "build");
        assert_eq!(domain(Some("!!!"), Some("ledger"), repo), "build");
        // 20 characters kept whole; longer cut at the last '-' within 20, else hard cut.
        assert_eq!(domain(Some(&"a".repeat(20)), None, repo), "a".repeat(20));
        assert_eq!(domain(Some(&format!("{} tail", "c".repeat(20))), None, repo), "c".repeat(20));
        assert_eq!(domain(Some("customer-identity-platform"), None, repo), "customer-identity");
        assert_eq!(domain(Some(&"b".repeat(25)), None, repo), "b".repeat(20));
        assert_eq!(domain(Some("Café-Ünit"), None, repo), "caf-nit");
    }

    #[test]
    fn a_src_folder_gives_its_parents_name() {
        assert_eq!(domain(None, None, Path::new("/w/Widget Factory/src")), "widget-factory");
        assert_eq!(domain(None, None, Path::new("/src")), "src", "no parent name: keep src");
        assert_eq!(domain(None, None, Path::new("/w/src/api")), "api");
        assert_eq!(domain(None, None, Path::new("/w/x/Src")), "src", "only the exact name src");
        assert_eq!(domain(None, Some("ledger"), Path::new("/w/x/src")), "ledger");
        assert_eq!(domain(Some("api"), None, Path::new("/w/x/src")), "api");
    }

    #[test]
    fn candidate_order() {
        let c: Vec<String> = candidates("svc", "x", "20261219").collect();
        assert_eq!(c.len(), 99);
        assert_eq!(c[0], "svc-x-20261219");
        assert_eq!(c[1], "svc-x-20261219-2");
        assert_eq!(c[98], "svc-x-20261219-99");
    }

    #[test]
    fn claim_skips_existing_folder_and_branch() {
        let tmp = crate::testutil::TempDir::new("claim");
        let builds = tmp.path().join("builds");
        fs::create_dir(&builds).unwrap();
        fs::create_dir(builds.join("svc-add-retry-20261219")).unwrap();
        let taken = |b: &str| Ok(b == "lanefactory/svc-add-retry-20261219-2");
        let (id, dir) = claim_id(&builds, "svc", "add-retry", "20261219", taken).unwrap();
        assert_eq!(id, "svc-add-retry-20261219-3");
        assert!(dir.is_dir());
        let (id, _) = claim_id(&builds, "svc", "add-retry", "20261219", |_| Ok(false)).unwrap();
        assert_eq!(id, "svc-add-retry-20261219-2");
    }

    #[test]
    fn claim_exhausts_and_fails_on_other_errors() {
        let tmp = crate::testutil::TempDir::new("claim2");
        let builds = tmp.path().join("builds");
        fs::create_dir(&builds).unwrap();
        assert!(matches!(claim_id(&builds, "svc", "x", "20261219", |_| Ok(true)), Err(ClaimError::Exhausted(_))));
        // `builds` is a file: create_dir fails with ENOTDIR, not EEXIST.
        let file = tmp.path().join("not-a-dir");
        fs::write(&file, b"").unwrap();
        assert!(matches!(claim_id(&file, "svc", "x", "20261219", |_| Ok(false)), Err(ClaimError::Io(..))));
        // A failing branch check is an error too.
        assert!(matches!(claim_id(&builds, "svc", "x", "20261219", |_| Err(io::Error::other("git broke"))), Err(ClaimError::Io(..))));
    }
}
