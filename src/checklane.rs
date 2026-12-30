//! `lanefactory check-lane NAME|FILE.py`: the names a lane uses, then a dry run on the fake
//! engine with every result ok, and the same again as a replay. With `--print` it writes the
//! lane of a name instead. Wrong names refuse; a problem in the dry run is a warning, because
//! made-up results can break a good lane. `start-build` checks its lane the same way.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::cli::{Args, CmdError};
use crate::event::Snapshot;
use crate::fakeengine::FakeEngine;
use crate::gate::Gated;
use crate::replay::MemRecords;
use crate::repo::{Repo, run_captured};
use crate::script::{CHECKER, FrozenScript, HelperDir, LANE_NAMES, LANES, Python, valid_lane_name};
use crate::scripthost::{self, Init, Options, Prints, RunEnd, Stop};

/// How long the lane may run without a request in the dry run, where every answer is at once.
pub const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Checked {
    problem: Option<Problem>,
}

#[derive(Deserialize)]
struct Problem {
    line: u64,
    message: String,
}

/// The end of a check that a signal interrupted (exit 130).
pub fn interrupted() -> CmdError {
    CmdError { message: "the check was interrupted".into(), exit: 130 }
}

/// Checks the lane `lane` with the arguments `args`, a file or the name of a lane of the
/// repository of `cwd` or of a built-in; returns what the command prints.
pub fn check(lane: &str, args: &Args, cwd: &Path, stop: &AtomicBool) -> Result<String, CmdError> {
    let find = || Python::find(std::env::var_os("PATH").as_deref()).map_err(CmdError::refused);
    if valid_lane_name(lane) {
        let Named { copy, shown, differs } = named(lane, cwd)?;
        let python = find()?;
        let dir = copy.unpack().map_err(|e| CmdError::io(format!("cannot check {shown}: {e}")))?;
        let file = dir.path(&copy.file);
        check_names(&file, &shown, &python, stop)?;
        return Ok(check_run(&file, args, python, stop)? + &differs);
    }
    let file = &cwd.join(lane);
    if file.extension().is_none_or(|e| e != "py") {
        return Err(CmdError::refused(format!("{lane} is not a Python file (.py)")));
    }
    if !file.is_file() {
        return Err(CmdError::refused(format!("no lane file {lane}")));
    }
    let python = find()?;
    check_names(file, lane, &python, stop)?;
    check_run(file, args, python, stop)
}

/// The lane file that a build of the lane `name` started now would have: `check-lane NAME
/// --print`. A difference between checkout and commit is said on stderr.
pub fn print(name: &str, cwd: &Path) -> Result<Vec<u8>, CmdError> {
    if !valid_lane_name(name) {
        return Err(CmdError::refused(format!("--print takes the name of a lane, not {name}")));
    }
    let named = named(name, cwd)?;
    eprint!("{}", named.differs);
    Ok(named.copy.text().to_vec())
}

/// A lane by its name, as a build started now would have it.
struct Named {
    copy: FrozenScript,
    /// How messages call its file.
    shown: String,
    /// A warning when the checkout has another one.
    differs: String,
}

/// The lane `name` of the repository at the base commit, else the built-in.
fn named(name: &str, cwd: &Path) -> Result<Named, CmdError> {
    let refused = |e: String| CmdError::refused(e);
    let repo = Repo::discover(cwd).map_err(|e| refused(e.to_string()))?;
    let (target, base) = repo.target_and_base(None).map_err(|e| refused(e.to_string()))?;
    let Some(copy) = FrozenScript::at(&repo, &base, name).map_err(refused)? else {
        let copy = FrozenScript::builtin(name).ok_or_else(|| refused(unknown(&repo, name, &base, &target)))?;
        let shown = format!("{} (built-in)", copy.file);
        let differs = match uncommitted(&repo, name) {
            "" => String::new(),
            _ => format!("warning: {LANES}/{name}.py in the checkout is not committed; this check and a build take the built-in lane\n"),
        };
        return Ok(Named { copy, shown, differs });
    };
    let checkout = FrozenScript::read(&repo.toplevel.join(LANES).join(&copy.file));
    let differs = match checkout {
        Ok(c) if c.hash() == copy.hash() => String::new(),
        _ => format!("warning: {LANES} in the checkout is not as committed; this check and a build read commit {base} of {target}\n"),
    };
    Ok(Named { copy, shown: format!("{LANES}/{name}.py"), differs })
}

/// Why there is no lane `name`.
pub fn unknown(repo: &Repo, name: &str, base: &str, target: &str) -> String {
    format!(
        "unknown lane {name}: there is no {LANES}/{name}.py at commit {base} of {target}{}, and no built-in lane of that name ({})",
        uncommitted(repo, name),
        LANE_NAMES.join(", ")
    )
}

fn uncommitted(repo: &Repo, name: &str) -> &'static str {
    let there = repo.toplevel.join(LANES).join(format!("{name}.py")).is_file();
    if there { " (the checkout has one that is not committed there)" } else { "" }
}

/// Refuses a lane with a syntax error, without `main`, with an unknown name or with a wrong argument.
/// The messages name the file as `shown`.
pub fn check_names(file: &Path, shown: &str, python: &Python, stop: &AtomicBool) -> Result<(), CmdError> {
    let io = |e: std::io::Error| CmdError::io(format!("cannot check {shown}: {e}"));
    let helper = HelperDir::write().map_err(io)?;
    let lane = std::path::absolute(file).map_err(io)?;
    let command = python.command(&helper.path(CHECKER), &lane);
    let Gated::Done(out) = run_captured(command, stop, Some(TIMEOUT)).map_err(io)? else { return Err(interrupted()) };
    let checked: Checked = serde_json::from_slice(&out.stdout).map_err(|_| {
        let errors = String::from_utf8_lossy(&out.stderr);
        CmdError::refused(format!("cannot check {shown}: {}", errors.lines().last().unwrap_or("the check gave no answer")))
    })?;
    match checked.problem {
        Some(p) => Err(CmdError::refused(format!("{shown}:{}: {}", p.line, p.message))),
        None => Ok(()),
    }
}

/// The arguments of a build as the script's first line has them.
pub fn script_args(args: &Args) -> Map<String, Value> {
    args.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect()
}

/// What a dry run shows: the calls and the ending, and each problem as one line.
pub struct DryRun {
    pub text: String,
    pub problems: Vec<String>,
}

fn check_run(file: &Path, args: &Args, python: Python, stop: &AtomicBool) -> Result<String, CmdError> {
    let run = dry_run(file, "", args, python, Prints::Stderr, TIMEOUT, stop);
    if stop.load(Ordering::SeqCst) {
        return Err(interrupted());
    }
    Ok(run.text + &run.problems.iter().map(|p| format!("warning: {p}\n")).collect::<String>())
}

/// Runs the lane on the fake engine, then again from its records. `stop` interrupts it; what
/// it returns then says nothing.
pub fn dry_run(file: &Path, goal: &str, args: &Args, python: Python, prints: Prints, timeout: Duration, stop: &AtomicBool) -> DryRun {
    let base = Snapshot::of_only_repo(&"1".repeat(40));
    let init = Init { goal: goal.to_string(), args: script_args(args), base: base.clone(), head: base.clone(), review_first: false };
    let mut records = MemRecords::default();
    let mut engine = FakeEngine::new(&base, &base);
    let mut options = Options { python: Some(python), prints, timeout, interrupt: Some(stop), ..Options::default() };
    let first = scripthost::run(file, &init, &mut records, &mut engine, &options);

    let width = |f: &dyn Fn(usize) -> usize| (0..records.calls.len()).map(f).max().unwrap_or(0);
    let calls = width(&|i| records.calls[i].call.len());
    let ops = width(&|i| records.calls[i].op.len());
    let mut text = String::new();
    let mut problems = vec![];
    for c in &records.calls {
        text.push_str(&format!("{:calls$}  {:ops$}  {}\n", c.call, c.op, c.line.as_deref().unwrap_or("-")));
    }
    match &first {
        RunEnd::Ended { kind, review, summary } => {
            let review = review.as_ref().map_or(String::new(), |r| format!(" review: {r}"));
            let summary = if summary.is_empty() { String::new() } else { format!(": {}", one_line(summary)) };
            text.push_str(&format!("ending: {}{review}{summary}\n", kind.as_str()));
            // The same again from the records: a lane that is not repeatable shows here.
            options.prints = Prints::Discard;
            let made = records.calls.len();
            match scripthost::run(file, &init, &mut records, &mut engine, &options) {
                RunEnd::Stopped(stop) => problems.push(problem("the replay of the dry run stopped", &stop)),
                again if again != first || records.calls.len() != made => {
                    problems.push("the replay of the dry run ended differently: the lane is not repeatable".into());
                }
                _ => {}
            }
        }
        RunEnd::Stopped(stop) => problems.push(problem("the dry run stopped", stop)),
    }
    DryRun { text, problems }
}

fn problem(what: &str, stop: &Stop) -> String {
    let at = stop.line.as_ref().map_or(String::new(), |l| format!(" at {l}"));
    format!("{what}{at}: {}", one_line(&stop.message))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
