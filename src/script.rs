//! The Python side of lane scripts: the helper `lanefactory`, the runner and the checker,
//! embedded in the binary and written to a temporary folder for a run, and the `python3`
//! that runs them.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::layout::{BuildPaths, HELPER_DIR as HELPER, LANE_DIR as LANE, create_dir_synced, rename_synced, script_dir, write_synced};
use crate::repo::Repo;
use crate::sha256;
use crate::util::{RandomTokens, TokenSource};

const FILES: [(&str, &str); 3] = [
    ("lanefactory.py", include_str!("python/lanefactory.py")),
    (RUNNER, include_str!("python/lane_runner.py")),
    (CHECKER, include_str!("python/lane_check.py")),
];

/// Runs a lane for [`crate::scripthost`].
pub const RUNNER: &str = "lane_runner.py";
/// Checks a lane's names for [`crate::checklane`].
pub const CHECKER: &str = "lane_check.py";

/// The built-in lanes: name and text.
pub const BUILTIN: [(&str, &str); 3] =
    [("feature", include_str!("lanes/feature.py")), ("direct", include_str!("lanes/direct.py")), ("skeleton", include_str!("lanes/skeleton.py"))];
/// Their names, as a refusal lists them.
pub const LANE_NAMES: [&str; 3] = [BUILTIN[0].0, BUILTIN[1].0, BUILTIN[2].0];

/// The oldest Python that runs lanes.
pub const OLDEST: (u32, u32) = (3, 9);

/// Files in a temporary folder of their own, removed on drop: the Python files, or a copy of a
/// lane's folder ([`FrozenScript::unpack`]).
pub struct HelperDir(PathBuf);

impl HelperDir {
    pub fn write() -> io::Result<HelperDir> {
        HelperDir::with(FILES.iter().map(|(name, text)| (*name, text.as_bytes())))
    }

    fn with<'a>(files: impl Iterator<Item = (&'a str, &'a [u8])>) -> io::Result<HelperDir> {
        let dir = std::env::temp_dir().join(format!("lanefactory-script-{}", RandomTokens.token()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let dir = HelperDir(dir);
        for (name, bytes) in files {
            let path = dir.0.join(name);
            std::fs::create_dir_all(path.parent().expect("a file has a folder"))?;
            std::fs::write(path, bytes)?;
        }
        Ok(dir)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for HelperDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where a repository has its lanes.
pub const LANES: &str = ".lanefactory/lanes";

/// Whether `s` can name a lane: letters, digits, `_` and `-`, starting with none of the last.
pub fn valid_lane_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The most files of a lane's folder, and their bytes together.
pub const FOLDER_FILES: usize = 200;
pub const FOLDER_BYTES: u64 = 4 * 1024 * 1024;

/// What a build freezes of its lane: every file of the lane's folder, dot entries and
/// `__pycache__` left out, and the helper that runs it. Paths are relative to the build
/// folder's `script/`, `lane/...` and `helper/...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenScript {
    /// The name of the lane file in its folder.
    pub file: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl FrozenScript {
    /// Reads the folder of the lane `file`. The error says what the build cannot take.
    pub fn read(file: &Path) -> Result<FrozenScript, String> {
        let name = file.file_name().and_then(OsStr::to_str).ok_or("the lane file has no UTF-8 name")?.to_string();
        let folder = file.parent().ok_or("the lane file has no folder")?;
        let files = read_folder(folder, LANE).map_err(|e| match e {
            FolderError::Io(p, e) => format!("cannot read {}: {e}", p.display()),
            FolderError::Refused(why) => {
                format!("the lane's folder {} {why}; keep the lane in a folder of its own", folder.display())
            }
        })?;
        FrozenScript::of(name, files)
    }

    /// The lane `<name>.py` of a repository: every file below [`LANES`] at `commit`, read from
    /// git and never from the checkout. None when the commit has no such lane; the error says
    /// what the build cannot take.
    pub fn at(repo: &Repo, commit: &str, name: &str) -> Result<Option<FrozenScript>, String> {
        let file = format!("{name}.py");
        let tree = repo.tree(commit, LANES).map_err(|e| e.to_string())?;
        if !tree.iter().any(|f| f.path == file) {
            return Ok(None);
        }
        let refused = |why: String| format!("{LANES} at {commit} {why}");
        let hidden = |path: &str| path.split('/').any(|n| n.starts_with('.') || n == "__pycache__");
        let mut files = BTreeMap::new();
        let mut bytes = 0;
        for f in tree.iter().filter(|f| !hidden(&f.path)) {
            let Some(size) = f.size.filter(|_| f.mode.starts_with("100")) else {
                let what = if f.mode == "120000" { "a symlink" } else { "a file that is not regular" };
                return Err(refused(format!("holds {what} ({})", f.path)));
            };
            bytes += size;
            if files.len() == FOLDER_FILES || bytes > FOLDER_BYTES {
                return Err(refused(too_large()));
            }
            files.insert(format!("{LANE}/{}", f.path), repo.blob(&f.oid).map_err(|e| e.to_string())?);
        }
        FrozenScript::of(file, files).map(Some)
    }

    /// The built-in lane `name`, a folder with the one file `<name>.py`; None for another name.
    pub fn builtin(name: &str) -> Option<FrozenScript> {
        let (name, text) = BUILTIN.iter().find(|(n, _)| *n == name)?;
        let file = format!("{name}.py");
        let files = BTreeMap::from([(format!("{LANE}/{file}"), text.as_bytes().to_vec())]);
        Some(FrozenScript::of(file, files).expect("the lane file is there"))
    }

    /// The bytes of the lane file.
    pub fn text(&self) -> &[u8] {
        &self.files[&format!("{LANE}/{}", self.file)]
    }

    /// Whether the lane may call `review`: a Python file of its folder has `.review` or the
    /// word `accepted`, the helper's loop that reviews. False is certain enough to warn.
    pub fn may_review(&self) -> bool {
        let of_lane = |path: &str| path.starts_with(&format!("{LANE}/")) && path.ends_with(".py");
        self.files.iter().filter(|(path, _)| of_lane(path)).any(|(_, text)| {
            let text = String::from_utf8_lossy(text);
            has_attribute(&text, "review") || has_word(&text, "accepted")
        })
    }

    /// The copy of a lane's folder `files`, with the helper beside it.
    fn of(file: String, mut files: BTreeMap<String, Vec<u8>>) -> Result<FrozenScript, String> {
        if !files.contains_key(&format!("{LANE}/{file}")) {
            return Err(format!("the lane file {file} is not a regular file, or starts with a dot"));
        }
        files.extend(FILES.map(|(n, text)| (format!("{HELPER}/{n}"), text.as_bytes().to_vec())));
        Ok(FrozenScript { file, files })
    }

    /// The lane's folder in a temporary folder, to check the lane as the build will have it.
    pub fn unpack(&self) -> io::Result<HelperDir> {
        let prefix = format!("{LANE}/");
        HelperDir::with(self.files.iter().filter_map(|(path, bytes)| Some((path.strip_prefix(&prefix)?, bytes.as_slice()))))
    }

    /// The hash of the copy ([`hash_of`]).
    pub fn hash(&self) -> String {
        hash_of(&self.files)
    }

    /// Writes the copy into a new build folder.
    pub fn write(&self, paths: &BuildPaths) -> io::Result<()> {
        self.write_into(&paths.resolve(&script_dir(1)))
    }

    /// Stores the copy as the version `version` of the build's lane: whole, or not at all. A
    /// version that is there already, left by a correction that did not get into the log, is
    /// this one ([`next_version`]).
    pub fn store(&self, paths: &BuildPaths, version: u32) -> io::Result<()> {
        let to = paths.resolve(&script_dir(version));
        if to.exists() {
            return Ok(());
        }
        let new = paths.resolve("script.new");
        if new.exists() {
            std::fs::remove_dir_all(&new)?;
        }
        self.write_into(&new)?;
        rename_synced(&new, &to)
    }

    fn write_into(&self, dir: &Path) -> io::Result<()> {
        for (rel, bytes) in &self.files {
            let path = dir.join(rel);
            create_dir_synced(path.parent().expect("a file has a folder"))?;
            write_synced(&path, bytes)?;
        }
        Ok(())
    }
}

/// The number of the next version of a build's lane whose copy has the hash `hash`, after the
/// version `now`: the first free one, or the one of a folder with that very copy which no log
/// names. Nothing stored is written over.
pub fn next_version(paths: &BuildPaths, now: u32, hash: &str) -> u32 {
    let free = |v: &u32| !paths.resolve(&script_dir(*v)).exists() || folder_hash(paths, *v).is_ok_and(|h| h == hash);
    (now + 1..).find(free).expect("a number is free")
}

/// The hash of the version `version` of a build's lane as its copy is now; of the first one the
/// `lane_hash` of a build.
pub fn folder_hash(paths: &BuildPaths, version: u32) -> Result<String, String> {
    let mut all = BTreeMap::new();
    for name in [LANE, HELPER] {
        let rel = format!("{}/{name}", script_dir(version));
        all.extend(read_folder(&paths.dir.join(&rel), name).map_err(|e| match e {
            FolderError::Io(p, e) => format!("cannot read {}: {e}", p.display()),
            FolderError::Refused(why) => format!("{rel} {why}"),
        })?);
    }
    Ok(hash_of(&all))
}

/// The SHA-256 over one line `<path> NUL <SHA-256>` per file, sorted by path.
fn hash_of(files: &BTreeMap<String, Vec<u8>>) -> String {
    let lines: String = files.iter().map(|(path, bytes)| format!("{path}\0{}\n", sha256::hex(bytes))).collect();
    sha256::hex(lines.as_bytes())
}

/// Whether `text` has `word` with no letter, digit or `_` after it, nor before one that starts
/// with a letter.
fn has_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        let joined = word.starts_with(part) && text[..i].ends_with(part);
        !joined && !text[i + word.len()..].starts_with(part)
    })
}

/// Whether `text` has `.name`, also with white space after the dot, as Python allows.
fn has_attribute(text: &str, name: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    let after = |i: usize| text[i + 1..].trim_start_matches(|c: char| c.is_whitespace() || c == '\\');
    text.match_indices('.').any(|(i, _)| after(i).strip_prefix(name).is_some_and(|rest| !rest.starts_with(part)))
}

fn too_large() -> String {
    format!("holds more than {FOLDER_FILES} files or {} MiB", FOLDER_BYTES / (1024 * 1024))
}

enum FolderError {
    Io(PathBuf, io::Error),
    Refused(String),
}

/// The files below `folder`, each named `<name>/<path>`.
fn read_folder(folder: &Path, name: &str) -> Result<BTreeMap<String, Vec<u8>>, FolderError> {
    let mut out = BTreeMap::new();
    let mut bytes = 0;
    let mut open = vec![(folder.to_path_buf(), name.to_string())];
    while let Some((dir, prefix)) = open.pop() {
        let io = |e| FolderError::Io(dir.clone(), e);
        for entry in std::fs::read_dir(&dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let path = entry.path();
            let file_name = entry.file_name();
            let Some(n) = file_name.to_str() else {
                return Err(FolderError::Refused(format!("holds a file whose name is not UTF-8 ({})", path.display())));
            };
            if n.starts_with('.') || n == "__pycache__" {
                continue;
            }
            let rel = format!("{prefix}/{n}");
            // Of the entry itself: a link is not followed.
            let meta = entry.metadata().map_err(io)?;
            if meta.is_dir() {
                open.push((path, rel));
                continue;
            }
            if !meta.is_file() {
                let what = if meta.is_symlink() { "a symlink" } else { "a file that is not regular" };
                return Err(FolderError::Refused(format!("holds {what} ({})", path.display())));
            }
            bytes += meta.len();
            if out.len() == FOLDER_FILES || bytes > FOLDER_BYTES {
                return Err(FolderError::Refused(too_large()));
            }
            out.insert(rel, std::fs::read(&path).map_err(|e| FolderError::Io(path.clone(), e))?);
        }
    }
    Ok(out)
}

/// A `python3` that is new enough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Python {
    pub exe: PathBuf,
    /// For example `3.12.3`.
    pub version: String,
}

impl Python {
    /// The `python3` on `path`; the error says that Python 3.9 or later is needed.
    pub fn find(path: Option<&OsStr>) -> Result<Python, String> {
        let need = format!("lane scripts need Python {}.{} or later", OLDEST.0, OLDEST.1);
        let exe = path.and_then(|p| crate::repo::find_on_path("python3", p)).ok_or_else(|| format!("{need}: python3 not found on PATH"))?;
        let out = clean_command(&exe)
            .args(["-I", "-S", "-c", "import sys; print('%d.%d.%d' % sys.version_info[:3])"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{need}: {} does not start: {e}", exe.display()))?;
        let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
        match version_of(&version) {
            Some(v) if out.status.success() && v >= OLDEST => Ok(Python { exe, version }),
            Some(_) if out.status.success() => Err(format!("{need}: {} is Python {version}", exe.display())),
            _ => Err(format!("{need}: {} does not say its version", exe.display())),
        }
    }

    /// `python3 -s -B -u SCRIPT LANE` with the cleared environment of a lane.
    pub fn command(&self, script: &Path, lane: &Path) -> Command {
        let mut cmd = clean_command(&self.exe);
        cmd.args(["-s", "-B", "-u"]).arg(script).arg(lane);
        cmd
    }
}

/// Major and minor of a version text.
fn version_of(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split('.').map(str::parse);
    Some((parts.next()?.ok()?, parts.next()?.ok()?))
}

/// A command with nothing of this process's environment but `PATH`, `HOME` and `LANG`, and
/// a fixed hash seed, so that a lane gives the same answers in every run.
fn clean_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear().env("LANG", "C.UTF-8").env("PYTHONHASHSEED", "0").env("PYTHONIOENCODING", "utf-8");
    for k in ["PATH", "HOME", "LANG"] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(version_of("3.12.3"), Some((3, 12)));
        assert!(version_of("3.10.0").unwrap() >= OLDEST);
        assert!(version_of("3.8.19").unwrap() < OLDEST);
        assert_eq!(version_of(""), None);
        assert_eq!(version_of("Python 3"), None);
    }

    #[test]
    fn the_copy_of_a_lane_has_its_folder_and_a_hash_of_every_file() {
        let tmp = crate::testutil::TempDir::new("freeze");
        let lane = tmp.path().join("lanes");
        std::fs::create_dir_all(lane.join("parts")).unwrap();
        std::fs::create_dir_all(lane.join("__pycache__")).unwrap();
        std::fs::create_dir_all(lane.join(".git")).unwrap();
        for (name, text) in [("a.py", "A"), ("parts/b.txt", "B"), ("__pycache__/a.pyc", "x"), (".git/config", "x"), (".hidden", "x")] {
            std::fs::write(lane.join(name), text).unwrap();
        }
        let frozen = FrozenScript::read(&lane.join("a.py")).unwrap();
        let names: Vec<&str> = frozen.files.keys().map(String::as_str).collect();
        let helper = ["helper/lane_check.py", "helper/lane_runner.py", "helper/lanefactory.py"];
        assert_eq!(names, [&helper[..], &["lane/a.py", "lane/parts/b.txt"]].concat());

        let paths = BuildPaths { dir: tmp.path().join("build") };
        frozen.write(&paths).unwrap();
        assert_eq!(folder_hash(&paths, 1).unwrap(), frozen.hash());
        // Any change of the copy changes the hash: a byte, a name, a new file, the helper.
        for (file, text) in [("lane/a.py", "A2"), ("lane/new.py", ""), ("helper/lanefactory.py", "")] {
            let file = paths.dir.join("script").join(file);
            let before = std::fs::read(&file).ok();
            std::fs::write(&file, text).unwrap();
            assert_ne!(folder_hash(&paths, 1).unwrap(), frozen.hash(), "{}", file.display());
            match before {
                Some(b) => std::fs::write(&file, b).unwrap(),
                None => std::fs::remove_file(&file).unwrap(),
            }
        }
        assert_eq!(folder_hash(&paths, 1).unwrap(), frozen.hash());

        assert!(FrozenScript::read(&lane.join(".hidden")).unwrap_err().contains("starts with a dot"));
        std::os::unix::fs::symlink("a.py", lane.join("c.py")).unwrap();
        assert!(FrozenScript::read(&lane.join("a.py")).unwrap_err().contains("holds a symlink"));
        std::fs::remove_file(lane.join("c.py")).unwrap();
        std::fs::write(lane.join("big"), vec![0; FOLDER_BYTES as usize]).unwrap();
        assert!(FrozenScript::read(&lane.join("a.py")).unwrap_err().contains("more than 200 files or 4 MiB"));
        std::fs::remove_file(lane.join("big")).unwrap();
        (0..FOLDER_FILES).for_each(|i| std::fs::write(lane.join(format!("f{i}")), "").unwrap());
        assert!(FrozenScript::read(&lane.join("a.py")).unwrap_err().contains("more than 200 files or 4 MiB"));
    }

    #[test]
    fn a_built_in_lane_is_a_folder_with_one_file() {
        let tmp = crate::testutil::TempDir::new("builtin");
        for (i, (name, text)) in BUILTIN.into_iter().enumerate() {
            let lane = FrozenScript::builtin(name).unwrap();
            assert_eq!((lane.file.as_str(), lane.text()), (format!("{name}.py").as_str(), text.as_bytes()));
            // As the same file in a folder of its own.
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join(&lane.file), text).unwrap();
            assert_eq!(FrozenScript::read(&dir.join(&lane.file)).unwrap().hash(), lane.hash());
            assert_eq!(LANE_NAMES[i], name);
            assert_eq!(lane.may_review(), name == "feature", "{name}");
        }
        assert_eq!(FrozenScript::builtin("full"), None);
    }

    #[test]
    fn a_lane_may_review_when_its_folder_says_so() {
        let of = |path: &str, text: &str| {
            let files = BTreeMap::from([("lane/a.py".to_string(), b"def main(lane): pass".to_vec()), (format!("lane/{path}"), text.as_bytes().to_vec())]);
            FrozenScript::of("a.py".into(), files).unwrap().may_review()
        };
        for text in [
            "lane.review()",
            "x = lane.review\n",
            "f(lane.review, 1)",
            "from lanefactory import accepted",
            "accepted(lane)",
            "lane.review",
            "lane. review()",
            "lane.\\\n    review()",
        ] {
            assert!(of("parts/b.py", text), "{text}");
            assert!(!of("notes.md", text), "{text}");
        }
        for text in ["lane.finish(review=False)", "lane.reviews", "lane.review_all()", "unaccepted", "accepted_all()", "# no review", ""] {
            assert!(!of("b.py", text), "{text}");
        }
    }

    #[test]
    fn the_helper_folder_is_private_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = HelperDir::write().unwrap();
        let path = dir.0.clone();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(dir.path(RUNNER).is_file() && dir.path("lanefactory.py").is_file());
        drop(dir);
        assert!(!path.exists());
    }
}
