//! Names the source the binary is built from, for `lanefactory --version` and the log: sets
//! `LANEFACTORY_SOURCE` to `<short commit>`, `<short commit>, modified` or `commit unknown`.
//! Never fails the build: without git or outside a checkout the commit is unknown.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What the binary is built from, relative to the crate root.
const SOURCES: &[&str] = &["src", "Cargo.toml", "Cargo.lock", "build.rs"];

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    for s in SOURCES {
        watch(&root.join(s));
    }
    let source = commit(&root).unwrap_or_else(|| "commit unknown".to_string());
    println!("cargo:rustc-env=LANEFACTORY_SOURCE={source}");
}

/// The commit, when the crate root is the top of a checkout: an archive unpacked inside another
/// repository does not get that repository's commit.
fn commit(root: &Path) -> Option<String> {
    if !git(root, &["rev-parse", "--show-prefix"])?.is_empty() {
        return None;
    }
    // Watched also before the first commit, which then shows. Until there is a reflog, and with
    // refs in the reftable format, the folder or table of the refs tells of a new commit.
    let head_ref = git(root, &["symbolic-ref", "-q", "HEAD"]);
    let path = |name: &str| git(root, &["rev-parse", "--git-path", name]).map(|p| root.join(p));
    let logged = path("logs/HEAD").is_some_and(|p| p.exists());
    let refs: &[&str] = if logged { &[] } else { &["refs", "reftable/tables.list"] };
    for name in ["HEAD", "logs/HEAD", "packed-refs"].iter().chain(refs).copied().chain(head_ref.as_deref()) {
        if let Some(p) = path(name) {
            watch(&p);
        }
    }
    let commit = git(root, &["rev-parse", "--short=7", "HEAD"])?;
    let mut status = vec!["status", "--porcelain", "--untracked-files=normal", "--"];
    status.extend(SOURCES);
    let modified = !git(root, &status)?.is_empty();
    Some(if modified { format!("{commit}, modified") } else { commit })
}

/// Has cargo run this script again when `path` changes. A path that does not exist would make it
/// run on every call, so it is left out.
fn watch(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// The output of a git command in `root` without its last newline; `None` when it fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let mut c = Command::new("git");
    c.arg("--no-optional-locks").args(args).current_dir(root);
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        c.env_remove(v);
    }
    let out = c.output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim_end().to_string())
}
