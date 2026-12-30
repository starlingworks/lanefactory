//! Build discovery under the state root: the builds of a
//! repository, the newest one, the ones not cancelled, and loading one build: its
//! log to look at it, its lane script too to go on with it.
//!
//! A build folder without `events.jsonl`, or whose first line is not a complete
//! `build.created` naming the folder, is an orphan and is skipped by [`list`]. A build
//! whose log an older lanefactory wrote is listed (from the envelope and the `id` and
//! `repo` of its first line, nothing else decoded) so that the commands that pick it
//! refuse it by name instead of passing it over (M2 contract section 3).

use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use crate::event::{Event, EventData, LineError, Outcome};
use crate::fold::repos_problem;
use crate::layout::{BuildPaths, Layout};
use crate::log::{self, LogError, Snapshot};

/// A build of the repository, from its `build.created`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildRef {
    pub id: String,
    /// `ts` of `build.created` (RFC 3339 UTC, so it sorts as text).
    pub created: String,
}

/// Whether `id` can name a build folder: one non-empty path component.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains('/') && !id.contains('\0')
}

/// The build id, the repository and `ts` of a log file's first line when it is a
/// `build.created`; `None` for an orphan (also one whose `repos` the fold refuses). A first
/// line of an older log version yields the same three values from the raw JSON.
fn first_created(events: &Path) -> Option<(String, String, String)> {
    let f = File::open(events).ok()?;
    let mut line = Vec::new();
    BufReader::new(f).read_until(b'\n', &mut line).ok()?;
    if line.pop() != Some(b'\n') {
        return None;
    }
    match Event::parse_line(&line) {
        Ok(Event { ts, data: EventData::BuildCreated(b), .. }) if repos_problem(&b).is_none() => Some((b.id.clone(), b.only_repo().repo.clone(), ts)),
        Err(LineError::Older(_)) => {
            let v: serde_json::Value = serde_json::from_slice(&line).ok()?;
            if v.get("kind")?.as_str()? != "build.created" {
                return None;
            }
            let text = |x: &serde_json::Value| x.as_str().map(str::to_string);
            // Version 3 names it in the entry of its one repository.
            let repo = text(&v["data"]["repo"]).or_else(|| text(&v["data"]["repos"][0]["repo"]))?;
            Some((text(&v["data"]["id"])?, repo, text(&v["ts"])?))
        }
        _ => None,
    }
}

/// The builds whose repository is `repo`, in folder-name order.
pub fn list(layout: &Layout, repo: &str) -> io::Result<Vec<BuildRef>> {
    let dir = layout.builds();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some((created_id, created_repo, ts)) = first_created(&layout.build(&id).events()) else {
            continue;
        };
        if created_id == id && created_repo == repo {
            out.push(BuildRef { id, created: ts });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// The most recently created build: newest `created`, ties broken by the larger id.
pub fn newest(refs: &[BuildRef]) -> Option<&BuildRef> {
    refs.iter().max_by(|a, b| (&a.created, &a.id).cmp(&(&b.created, &b.id)))
}

/// The ids of `refs` whose outcome is not `cancelled`. A build whose log cannot be loaded
/// counts as not cancelled (nothing shows it closed).
pub fn open_ones(layout: &Layout, refs: &[BuildRef]) -> Vec<String> {
    refs.iter().filter(|r| !matches!(load(layout, &r.id), Ok(l) if l.snap.fold.outcome == Some(Outcome::Cancelled))).map(|r| r.id.clone()).collect()
}

/// The ids of `refs` that `resume-build` may pick by default: no outcome, `blocked`,
/// `limit` `time` or `usage`, `limit` `sessions`, or an open merge attempt to reconcile (M2.1). A build whose log cannot be loaded counts too, so that the
/// command names it in its refusal instead of passing it over (as [`open_ones`]).
pub fn resumable_ones(layout: &Layout, refs: &[BuildRef]) -> Vec<String> {
    refs.iter()
        .filter(|r| match load(layout, &r.id) {
            Ok(l) => {
                let f = &l.snap.fold;
                matches!(f.outcome, None | Some(Outcome::Blocked)) || f.resumable_limit() || f.session_limited() || f.merge_open()
            }
            Err(_) => true,
        })
        .map(|r| r.id.clone())
        .collect()
}

/// A loaded build.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub paths: BuildPaths,
    pub snap: Snapshot,
}

/// The lane script in the build folder, in the version in force, compared with the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCopy {
    /// 1, or the number a correction gave it.
    pub version: u32,
    /// The file's name in the `lane` folder of its version.
    pub file: String,
    pub hash: String,
}

/// Why a build could not be loaded.
#[derive(Debug)]
pub enum LoadError {
    /// No folder with a log of that name (or the log has no `build.created`).
    NoSuchBuild(String),
    /// An older lanefactory ran a TOML lane in the build of that name ([`load_to_change`] only).
    TomlLane(String),
    /// The copy of the lane script is missing, unreadable or not the build's ([`load_to_continue`] only).
    Lane(String),
    /// The log is unreadable, corrupt, newer or older.
    Log(LogError),
}

impl LoadError {
    /// A refusal (exit 2) rather than an I/O or log error: no such build, a build of a TOML
    /// lane, or a log an older lanefactory wrote (refused with exit 2 by every command).
    pub fn is_refusal(&self) -> bool {
        matches!(self, LoadError::NoSuchBuild(_) | LoadError::TomlLane(_) | LoadError::Log(LogError::Older { .. }))
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NoSuchBuild(id) => write!(f, "no such build {id}"),
            LoadError::TomlLane(id) => write!(
                f,
                "build {id} was written by an older lanefactory: it ran a TOML lane, which this version neither continues nor cancels; show-build shows it"
            ),
            LoadError::Lane(m) => f.write_str(m),
            LoadError::Log(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

/// Loads build `id` to look at it: the log alone, as a reader (`LOCK_SH`, incomplete suffix
/// ignored, nothing written).
pub fn load(layout: &Layout, id: &str) -> Result<Loaded, LoadError> {
    if !valid_id(id) {
        return Err(LoadError::NoSuchBuild(id.to_string()));
    }
    let paths = layout.build(id);
    // An empty log is left by a `build.created` append that failed: an orphan.
    if !std::fs::metadata(paths.events()).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Err(LoadError::NoSuchBuild(id.to_string()));
    }
    let snap = log::read(&paths.events()).map_err(LoadError::Log)?;
    if snap.fold.build.is_none() {
        return Err(LoadError::NoSuchBuild(id.to_string()));
    }
    Ok(Loaded { paths, snap })
}

/// [`load`] for a command that goes on with the build or cancels it: one of a TOML lane is
/// refused, whatever its state.
pub fn load_to_change(layout: &Layout, id: &str) -> Result<Loaded, LoadError> {
    let loaded = load(layout, id)?;
    match loaded.snap.fold.build.as_ref().is_some_and(|b| b.script.is_none()) {
        true => Err(LoadError::TomlLane(id.to_string())),
        false => Ok(loaded),
    }
}

/// Reads what a loaded build needs to go on: the copy of its lane script, which must be the one
/// the log names.
pub fn load_to_continue(loaded: &Loaded) -> Result<ScriptCopy, LoadError> {
    let fold = &loaded.snap.fold;
    let version = fold.script_version();
    let hash = crate::script::folder_hash(&loaded.paths, version).map_err(|m| LoadError::Lane(format!("the build's copy of its lane: {m}")))?;
    if Some(&hash) != fold.script_sha256() {
        let dir = crate::layout::script_dir(version);
        let named = if version == 1 { "lane_hash" } else { "the hash in the log" };
        return Err(LoadError::Lane(format!("the build's copy of its lane ({dir}/) does not match {named}")));
    }
    let file = fold.script_file().ok_or_else(|| LoadError::Lane("the log names no lane script".into()))?.to_string();
    Ok(ScriptCopy { version, file, hash })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::ScriptFile;
    use crate::script::FrozenScript;
    use crate::testutil::TempDir;
    use crate::util::StepClock;

    fn make(layout: &Layout, id: &str, repo: &str, clock: &StepClock) {
        let lane = FrozenScript::builtin("skeleton").unwrap();
        let p = layout.build(id);
        std::fs::create_dir_all(&p.dir).unwrap();
        lane.write(&p).unwrap();
        let mut data = crate::testutil::created(id);
        (data.lane, data.lane_hash) = ("skeleton".into(), lane.hash());
        data.script = Some(ScriptFile { file: format!("script/lane/{}", lane.file), api: 1 });
        data.repos[0].repo = repo.into();
        data.state_root = layout.root.to_string_lossy().into_owned();
        log::create(&p.events(), clock, |f| crate::reducer::create(f, data)).unwrap();
    }

    #[test]
    fn list_newest_and_open() {
        let tmp = TempDir::new("builds");
        let layout = Layout::new(tmp.path());
        assert!(list(&layout, "/r/.git").unwrap().is_empty(), "no builds folder yet");
        let clock = StepClock::golden();
        make(&layout, "b-2", "/r/.git", &clock);
        make(&layout, "a-1", "/r/.git", &clock);
        make(&layout, "c-other", "/other/.git", &clock);
        // Orphans: no log, an empty log, a torn first line, a folder name that differs.
        std::fs::create_dir_all(layout.build("orphan").dir).unwrap();
        std::fs::create_dir_all(layout.build("empty").dir).unwrap();
        std::fs::write(layout.build("empty").events(), b"").unwrap();
        std::fs::create_dir_all(layout.build("torn").dir).unwrap();
        std::fs::write(layout.build("torn").events(), b"{\"v\":1").unwrap();
        std::fs::create_dir_all(layout.build("renamed").dir).unwrap();
        std::fs::copy(layout.build("a-1").events(), layout.build("renamed").events()).unwrap();

        let refs = list(&layout, "/r/.git").unwrap();
        let ids: Vec<_> = refs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["a-1", "b-2"]);
        assert_eq!(newest(&refs).unwrap().id, "a-1", "created second");
        let tie = [BuildRef { id: "x".into(), created: "t".into() }, BuildRef { id: "y".into(), created: "t".into() }];
        assert_eq!(newest(&tie).unwrap().id, "y");
        assert_eq!(open_ones(&layout, &refs), ["a-1", "b-2"]);

        let l = load(&layout, "a-1").unwrap();
        assert_eq!(l.snap.fold.build.unwrap().id, "a-1");
        for bad in ["orphan", "empty", "nope", "..", "a/b", ""] {
            assert!(matches!(load(&layout, bad), Err(LoadError::NoSuchBuild(_))), "{bad}");
        }
        assert!(matches!(load(&layout, "torn"), Err(LoadError::NoSuchBuild(_))), "a torn first line is no build yet");
    }

    #[test]
    fn a_log_of_an_unreadable_version_is_refused() {
        let tmp = TempDir::new("builds-version");
        let layout = Layout::new(tmp.path());
        let p = layout.build("a-1");
        std::fs::create_dir_all(&p.dir).unwrap();
        let load_with = |v: u64| {
            std::fs::write(p.events(), format!("{{\"v\":{v}}}\n")).unwrap();
            load(&layout, "a-1").unwrap_err()
        };
        assert!(matches!(load_with(0), LoadError::Log(LogError::Corrupt { line: 1, .. })));
        for old in 1..=3 {
            assert!(matches!(load_with(old), LoadError::Log(LogError::Older { line: 1, v }) if v == old));
        }
        assert!(matches!(load_with(4), LoadError::Log(LogError::Corrupt { line: 1, .. })));
        assert!(matches!(load_with(5), LoadError::Log(LogError::Newer { line: 1, v: 5 })));
    }

    /// Looking at a build needs its log alone; going on needs the copy of its script that the
    /// log's `lane_hash` names.
    #[test]
    fn only_going_on_reads_the_copy_of_the_script() {
        let tmp = TempDir::new("builds-lane");
        let layout = Layout::new(tmp.path());
        make(&layout, "a-1", "/r/.git", &StepClock::golden());
        let looked_at = || load(&layout, "a-1").unwrap();
        let on = || load_to_continue(&looked_at());
        let hash = FrozenScript::builtin("skeleton").unwrap().hash();
        let right = || assert_eq!(on().unwrap(), ScriptCopy { version: 1, file: "skeleton.py".into(), hash: hash.clone() });
        right();
        let refused = |want: &str| {
            let e = on().unwrap_err();
            assert!(matches!(e, LoadError::Lane(_)) && e.to_string().starts_with(want), "{e}");
            assert_eq!(looked_at().snap.fold.build.unwrap().id, "a-1");
        };
        let other = "the build's copy of its lane (script/) does not match lane_hash";
        // Changed, then missing: the lane file and the helper beside it.
        let script = layout.build("a-1").resolve("script");
        for file in ["lane/skeleton.py", "helper/lanefactory.py"] {
            let file = script.join(file);
            let stored = std::fs::read(&file).unwrap();
            std::fs::write(&file, [&stored[..], b"\n"].concat()).unwrap();
            refused(other);
            std::fs::remove_file(&file).unwrap();
            refused(other);
            std::fs::write(&file, stored).unwrap();
            right();
        }
        std::fs::remove_dir_all(&script).unwrap();
        refused("the build's copy of its lane: cannot read ");
    }

    #[test]
    fn corrupt_log_is_a_log_error_and_counts_as_open() {
        let tmp = TempDir::new("builds-corrupt");
        let layout = Layout::new(tmp.path());
        let clock = StepClock::golden();
        make(&layout, "a-1", "/r/.git", &clock);
        let ev = layout.build("a-1").events();
        let mut bytes = std::fs::read(&ev).unwrap();
        bytes.extend_from_slice(b"not json\n");
        std::fs::write(&ev, bytes).unwrap();
        assert!(matches!(load(&layout, "a-1"), Err(LoadError::Log(LogError::Corrupt { line: 2, .. }))));
        let refs = list(&layout, "/r/.git").unwrap();
        assert_eq!(open_ones(&layout, &refs), ["a-1"]);
    }
}
