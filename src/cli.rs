//! The command line (contract section 1): argument parsing, the final line in its human
//! and `--json` forms, the refusal and error object, and the dispatch of `show-build` and
//! `cancel-build`, and the dispatch of `start-build` and `resume-build` to
//! [`crate::driver`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use crate::builds;
use crate::cache::{self, CacheHealth};
use crate::cancel;
use crate::event::AgentCopy;
use crate::layout::{Layout, resolve_state_root};
use crate::lock;
use crate::repo::Repo;
use crate::report::{self, FinalLine, ScriptLine, StepLine, ToolLine};
use crate::util::SystemClock;

/// The usage text printed after a usage error.
pub const USAGE: &str = "usage: lanefactory start-build ([--] \"GOAL\" | --goal-file F) [--lane NAME|FILE.py] [--arg KEY=VALUE]... [--max-sessions N] [--target BRANCH] [--domain NAME] [--no-merge] [--review-brief TEXT | --review-brief-file F] [--json]
       lanefactory resume-build [BUILD] [--answer TEXT | --answer-file F] [--script FILE.py] [--from CALL] [--keep-changed] [--max-sessions N] [--json]
       lanefactory show-build [BUILD] [--json]
       lanefactory cancel-build [BUILD] [--json]
       lanefactory check-lane (NAME|FILE.py [--arg KEY=VALUE]... | NAME --print)
       lanefactory --version";

/// A command that failed: the one-line message and the process exit code (2 refused or
/// usage, 1 I/O or log error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdError {
    pub message: String,
    pub exit: i32,
}

impl CmdError {
    /// A refusal or usage error (exit 2).
    pub fn refused(m: impl Into<String>) -> Self {
        CmdError { message: m.into(), exit: 2 }
    }

    /// An I/O or log error (exit 1).
    pub fn io(m: impl Into<String>) -> Self {
        CmdError { message: m.into(), exit: 1 }
    }
}

/// Where `start-build` takes its goal, or its review brief, from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalSource {
    Text(String),
    File(PathBuf),
}

/// The arguments of a lane script, by key.
pub type Args = BTreeMap<String, String>;

/// The most bytes the arguments of a lane script may have together, as JSON.
pub const ARGS_MAX: usize = 16_000;

/// `start-build`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartArgs {
    pub goal: GoalSource,
    /// `--lane`: the name of a lane, of the repository or a built-in, or a lane file, which ends
    /// in `.py`.
    pub lane: Option<String>,
    /// `--arg`: what the lane script sees as `lane.args`.
    pub args: Args,
    /// `--max-sessions`: the session limit of the build in place of the profile's.
    pub max_sessions: Option<u32>,
    pub target: Option<String>,
    pub domain: Option<String>,
    /// `--no-merge`: the build does not merge after a pass, whatever the profile says.
    pub no_merge: bool,
    /// `--review-brief` or `--review-brief-file`: text for the review steps only (D67).
    pub review_brief: Option<GoalSource>,
    pub json: bool,
}

/// Where `resume-build` takes its answer from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerSource {
    /// `--answer TEXT`, already checked by [`check_answer`].
    Text(String),
    /// `--answer-file F`, read and checked when the command runs.
    File(PathBuf),
}

/// `resume-build`'s arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeArgs {
    pub build: Option<String>,
    pub answer: Option<AnswerSource>,
    /// `--max-sessions`: a new session limit for the build.
    pub max_sessions: Option<u32>,
    /// `--script`: a lane file to go on with, in place of the build's.
    pub script: Option<String>,
    /// `--from`: the id of a call; it and every later one are dropped.
    pub from: Option<String>,
    /// `--keep-changed`: finished calls whose arguments changed keep their results.
    pub keep_changed: bool,
    pub json: bool,
}

impl ResumeArgs {
    /// Whether the build is to be corrected and not only continued.
    pub fn corrects(&self) -> bool {
        self.script.is_some() || self.from.is_some() || self.keep_changed
    }
}

/// The value of `--max-sessions`: a whole number, 1 or more.
fn max_sessions_of(v: &str) -> Result<u32, String> {
    v.parse().ok().filter(|n| *n >= 1).ok_or_else(|| format!("--max-sessions takes a whole number of 1 or more, not {v}"))
}

/// Adds the value of one `--arg`, `KEY=VALUE`, to `args`. It is split at the first `=`; a key is
/// what the label of a call may be.
fn add_arg(args: &mut Args, given: &str) -> Result<(), String> {
    let Some((key, value)) = given.split_once('=') else {
        return Err(format!("--arg takes KEY=VALUE, not {given:?}"));
    };
    let letters = |c: char| c.is_ascii_alphanumeric();
    if !key.starts_with(letters) || !key.chars().all(|c| letters(c) || "._-".contains(c)) {
        return Err(format!("the key of an --arg starts with a letter or digit and has only letters, digits, '.', '_' and '-', not {key:?}"));
    }
    if args.insert(key.into(), value.into()).is_some() {
        return Err(format!("--arg {key} given twice"));
    }
    let size = serde_json::to_string(args).map_or(0, |s| s.len());
    if size > ARGS_MAX {
        return Err(format!("the --arg values have {size} bytes as JSON, more than the limit of {ARGS_MAX}"));
    }
    Ok(())
}

/// An answer's text as stored: surrounding white space removed; refused when that leaves
/// nothing or more than [`crate::fold::ANSWER_MAX`] characters.
pub fn check_answer(text: &str) -> Result<String, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("the answer is empty".into());
    }
    let n = t.chars().count();
    if n > crate::fold::ANSWER_MAX {
        return Err(format!("the answer has {n} characters, more than the limit of {}", crate::fold::ANSWER_MAX));
    }
    Ok(t.to_string())
}

/// A parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Version,
    McpServer,
    HookResult,
    Start(StartArgs),
    Resume(ResumeArgs),
    Show {
        build: Option<String>,
        json: bool,
    },
    Cancel {
        build: Option<String>,
        json: bool,
    },
    /// `check-lane NAME|FILE.py` ([`crate::checklane`]).
    CheckLane {
        lane: String,
        args: Args,
    },
    /// `check-lane NAME --print`.
    PrintLane {
        lane: String,
    },
}

/// Whether `--json` appears among the arguments (so a usage error can be printed in the
/// requested form).
pub fn wants_json(args: &[String]) -> bool {
    args.iter().skip(1).any(|a| a == "--json")
}

/// Splits `--name=value` into its parts.
fn split_flag(a: &str) -> (&str, Option<&str>) {
    match a.split_once('=') {
        Some((n, v)) if n.starts_with("--") => (n, Some(v)),
        _ => (a, None),
    }
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some(cmd) = args.first() else {
        return Err("no command given".into());
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "--version" | "-V" if rest.is_empty() => Ok(Command::Version),
        "mcp-server" if rest.is_empty() => Ok(Command::McpServer),
        "hook-result" if rest.is_empty() => Ok(Command::HookResult),
        "show-build" | "cancel-build" => {
            let mut build = None;
            let mut json = false;
            for a in rest {
                if a == "--json" {
                    json = true;
                } else if a.starts_with('-') {
                    return Err(format!("unknown option {a} for {cmd}"));
                } else if build.is_some() {
                    return Err(format!("{cmd} takes at most one BUILD"));
                } else {
                    build = Some(a.clone());
                }
            }
            Ok(if cmd == "show-build" { Command::Show { build, json } } else { Command::Cancel { build, json } })
        }
        "check-lane" => {
            let (mut lane, mut args, mut print) = (None, Args::new(), false);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match split_flag(a) {
                    ("--arg", inline) => add_arg(&mut args, inline.or_else(|| it.next().map(String::as_str)).ok_or("--arg needs a value")?)?,
                    ("--print", None) => print = true,
                    _ if a.starts_with('-') => return Err(format!("unknown option {a} for check-lane")),
                    _ if lane.is_some() => return Err("check-lane takes one NAME or FILE.py".into()),
                    _ => lane = Some(a.clone()),
                }
            }
            let lane: String = lane.ok_or("check-lane takes one NAME or FILE.py")?;
            if print && !args.is_empty() {
                return Err("--print takes no --arg: it checks nothing".into());
            }
            Ok(if print { Command::PrintLane { lane } } else { Command::CheckLane { lane, args } })
        }
        "start-build" => parse_start(rest).map(Command::Start),
        "resume-build" => parse_resume(rest).map(Command::Resume),
        other => Err(format!("unknown command {other}")),
    }
}

fn parse_start(rest: &[String]) -> Result<StartArgs, String> {
    let mut goal_text: Option<String> = None;
    let mut goal_file: Option<PathBuf> = None;
    let mut target = None;
    let mut domain = None;
    let mut lane = None;
    let mut args = Args::new();
    let mut max_sessions = None;
    let mut no_merge = false;
    let mut review_brief = None;
    let mut json = false;
    let mut operands = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        // After `--` every argument is an operand (a goal may start with `-`).
        if !operands && a == "--" {
            operands = true;
            continue;
        }
        if operands {
            if goal_text.is_some() {
                return Err("start-build takes one GOAL".into());
            }
            goal_text = Some(a.clone());
            continue;
        }
        let (name, inline) = split_flag(a);
        let mut value = |flag: &str| -> Result<String, String> {
            match inline {
                Some(v) => Ok(v.to_string()),
                None => it.next().cloned().ok_or_else(|| format!("{flag} needs a value")),
            }
        };
        let once = |slot_set: bool, flag: &str| {
            if slot_set { Err(format!("{flag} given twice")) } else { Ok(()) }
        };
        match name {
            "--json" if inline.is_none() => json = true,
            "--no-merge" if inline.is_none() => {
                once(no_merge, name)?;
                no_merge = true;
            }
            "--goal-file" => {
                once(goal_file.is_some(), name)?;
                goal_file = Some(PathBuf::from(value(name)?));
            }
            "--target" => {
                once(target.is_some(), name)?;
                target = Some(value(name)?);
            }
            "--domain" => {
                once(domain.is_some(), name)?;
                domain = Some(value(name)?);
            }
            "--review-brief" | "--review-brief-file" => {
                if review_brief.is_some() {
                    return Err("give one --review-brief or --review-brief-file".into());
                }
                let v = value(name)?;
                review_brief = Some(if name == "--review-brief" { GoalSource::Text(v) } else { GoalSource::File(PathBuf::from(v)) });
            }
            "--lane" => {
                once(lane.is_some(), name)?;
                let v = value(name)?;
                if !crate::driver::is_lane_file(&v) && !crate::script::valid_lane_name(&v) {
                    return Err(format!("--lane takes the name of a lane (letters, digits, _ and -) or a FILE.py, not {v}"));
                }
                lane = Some(v);
            }
            "--arg" => add_arg(&mut args, &value(name)?)?,
            "--max-sessions" => {
                once(max_sessions.is_some(), name)?;
                max_sessions = Some(max_sessions_of(&value(name)?)?);
            }
            _ if a.starts_with('-') => return Err(format!("unknown option {a} for start-build")),
            _ => {
                if goal_text.is_some() {
                    return Err("start-build takes one GOAL".into());
                }
                goal_text = Some(a.clone());
            }
        }
    }
    let goal = match (goal_text, goal_file) {
        (Some(t), None) => GoalSource::Text(t),
        (None, Some(f)) => GoalSource::File(f),
        (Some(_), Some(_)) => return Err("give either GOAL or --goal-file, not both".into()),
        (None, None) => return Err("start-build needs a GOAL or --goal-file".into()),
    };
    Ok(StartArgs { goal, lane, args, max_sessions, target, domain, no_merge, review_brief, json })
}

fn parse_resume(rest: &[String]) -> Result<ResumeArgs, String> {
    let mut build = None;
    let mut answer: Option<AnswerSource> = None;
    let mut max_sessions = None;
    let (mut script, mut from, mut keep_changed) = (None, None, false);
    let mut json = false;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        let (name, inline) = split_flag(a);
        let mut value = |flag: &str| -> Result<String, String> {
            match inline {
                Some(v) => Ok(v.to_string()),
                None => it.next().cloned().ok_or_else(|| format!("{flag} needs a value")),
            }
        };
        match name {
            "--json" if inline.is_none() => json = true,
            "--keep-changed" if inline.is_none() => keep_changed = true,
            "--script" | "--from" => {
                let given = if name == "--script" { &mut script } else { &mut from };
                if given.is_some() {
                    return Err(format!("{name} given twice"));
                }
                *given = Some(value(name)?);
            }
            "--answer" | "--answer-file" => {
                if answer.is_some() {
                    return Err("give one --answer or --answer-file".into());
                }
                let v = value(name)?;
                answer = Some(if name == "--answer" { AnswerSource::Text(check_answer(&v)?) } else { AnswerSource::File(PathBuf::from(v)) });
            }
            "--max-sessions" => {
                if max_sessions.is_some() {
                    return Err(format!("{name} given twice"));
                }
                max_sessions = Some(max_sessions_of(&value(name)?)?);
            }
            _ if a.starts_with('-') => return Err(format!("unknown option {a} for resume-build")),
            _ if build.is_some() => return Err("resume-build takes at most one BUILD".into()),
            _ => build = Some(a.clone()),
        }
    }
    if from.is_some() && answer.is_some() {
        return Err("--from drops the call that asked; give no answer with it".into());
    }
    Ok(ResumeArgs { build, answer, max_sessions, script, from, keep_changed, json })
}

/// The length of the commit in the `branch:` line.
pub const SHORT_COMMIT: usize = 12;

/// The human form of the final line: the state line (ending ` limit: <kind>` for a limit
/// outcome), a `usage limit: <runtime>: <message>; resets <time>` line for the limit kind
/// `usage` (message and time when known), a `question:` line for a blocked outcome with its line breaks folded into
/// spaces, then when present `branch: <branch> @ <short commit>`, `tests: none (the full tests did
/// not run on <short commit>)` when a build that reviews first ended so (D92), `merged: <target> @
/// <short merge commit>` (M2.1), `merge-tests: <verdict> @ <short rebased commit>` with why it
/// failed, where the output is and how often the target moved, or `merge-tests: none` when a
/// rebased commit was merged untested, `design: <path>`,
/// `handoff: <path>`, `findings: <b> blocking, <m> minor` (M2 contract section 1) and
/// `selecting: no result in <k> of <n> runs (<reasons>)` when a selected entry gave none,
/// then one `next:` line per entry.
pub fn human_final(f: &FinalLine) -> String {
    let outcome = f.outcome.map_or("none", |o| o.as_str());
    let holds = if f.holds.is_empty() { "none".to_string() } else { f.holds.join(",") };
    let mut s = format!("state: {} outcome: {} verify: {} merge: {} review: {} holds: {}", f.state, outcome, f.verify, f.merge, f.review, holds);
    if let Some(k) = f.limit_kind {
        s.push_str(&format!(" limit: {}", k.as_str()));
    }
    s.push('\n');
    if let Some(u) = &f.usage_limit {
        s.push_str(&format!("usage limit: {u}\n"));
    }
    if let Some(q) = &f.question {
        let folded: Vec<&str> = q.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect();
        s.push_str(&format!("question: {}\n", folded.join(" ")));
    }
    if let Some(c) = &f.commit {
        s.push_str(&format!("branch: {} @ {}\n", f.branch, c.get(..SHORT_COMMIT).unwrap_or(c)));
        if f.head_tests.is_some() {
            s.push_str(&format!("tests: none (the full tests did not run on {})\n", c.get(..SHORT_COMMIT).unwrap_or(c)));
        }
    }
    if let Some(m) = &f.merge_commit {
        s.push_str(&format!("merged: {} @ {}\n", f.target, m.get(..SHORT_COMMIT).unwrap_or(m)));
    }
    if let Some(t) = &f.merge_tests {
        s.push_str(&format!("merge-tests: {}\n", t.as_ref().map_or("none".to_string(), |t| t.human())));
    }
    if let Some(d) = &f.paths.design {
        s.push_str(&format!("design: {d}\n"));
    }
    if let Some(h) = &f.paths.handoff {
        s.push_str(&format!("handoff: {h}\n"));
    }
    if let Some(n) = f.findings {
        s.push_str(&format!("findings: {} blocking, {} minor\n", n.blocking, n.minor));
    }
    if let Some(none) = f.selecting.as_ref().and_then(|x| x.human()) {
        s.push_str(&format!("selecting: {none}\n"));
    }
    for n in &f.next {
        s.push_str(&format!("next: {n}\n"));
    }
    s
}

/// Prints the final line on stdout, as one JSON object or in the human form.
pub fn print_final(f: &FinalLine, json: bool) {
    let mut out = std::io::stdout().lock();
    let text = if json { format!("{}\n", f.to_json()) } else { human_final(f) };
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// The refusal and error object (`--json`, without newline).
pub fn error_json(msg: &str, exit: i32) -> String {
    #[derive(serde::Serialize)]
    struct ErrorObject<'a> {
        schema: u32,
        error: &'a str,
        exit: i32,
    }
    serde_json::to_string(&ErrorObject { schema: 1, error: msg, exit }).expect("error object serialises")
}

/// Prints an error: the object on stdout with `--json`, else `error: <msg>` on stderr.
/// The message is cut to its first line.
pub fn print_error(msg: &str, exit: i32, json: bool) {
    let line = msg.lines().next().unwrap_or("");
    if json {
        println!("{}", error_json(line, exit));
    } else {
        eprintln!("error: {line}");
    }
}

fn env(k: &str) -> Option<OsString> {
    std::env::var_os(k)
}

/// The state root and the repository of the current directory (exit 2 on either).
fn root_and_repo() -> Result<(Layout, Repo), CmdError> {
    let root = resolve_state_root(env).map_err(|e| CmdError::refused(e.to_string()))?;
    let cwd = std::env::current_dir().map_err(|e| CmdError::refused(format!("current directory: {e}")))?;
    let repo = Repo::discover(&cwd).map_err(|e| CmdError::refused(e.to_string()))?;
    Ok((Layout::new(root), repo))
}

/// What `show-build` prints: the final line, the build's steps (M2 task 6) and its cache
/// health.
#[derive(Debug, Clone)]
pub struct Shown {
    pub line: FinalLine,
    pub tool: ToolLine,
    /// The build's agent files.
    pub agents: Vec<AgentCopy>,
    pub steps: Vec<StepLine>,
    pub cache: CacheHealth,
    /// None for a build of an older lanefactory without a script.
    pub script: Option<ScriptLine>,
}

impl Shown {
    /// What `show-build` prints for a folded build and its events; `driver_running` as
    /// [`FinalLine::of`]. `None` before `build.created`.
    pub fn of(fold: &crate::fold::Fold, events: &[crate::event::Event], driver_running: bool) -> Option<Shown> {
        Some(Shown {
            line: FinalLine::of(fold, driver_running)?,
            tool: ToolLine::of(fold.build.as_ref()?, events),
            agents: fold.build.as_ref()?.agents.clone(),
            steps: report::steps_of(fold, events),
            cache: cache::of(events),
            script: ScriptLine::of(fold, events),
        })
    }

    /// The `--json` form: the final-line object with `tool`, `resumed_with`, `steps` and `cache` keys
    /// added, `agents` when the build has agent files, of a build with a script also `sessions`, `max_sessions`, `stopped`, `ended`, `script` (the version in
    /// force) and `corrections` (without newline).
    pub fn to_json(&self) -> String {
        let mut v = serde_json::to_value(self.line.printed()).expect("final line serialises");
        v["tool"] = self.tool.tool.as_str().into();
        v["resumed_with"] = self.tool.resumed_with.clone().into();
        v["steps"] = serde_json::to_value(&self.steps).expect("steps serialise");
        v["cache"] = serde_json::to_value(&self.cache).expect("cache health serialises");
        if !self.agents.is_empty() {
            v["agents"] = serde_json::to_value(&self.agents).expect("agent files serialise");
        }
        if let Some(s) = &self.script {
            v["sessions"] = s.sessions.into();
            v["max_sessions"] = s.max_sessions.into();
            v["stopped"] = serde_json::to_value(&s.stopped).expect("a stop serialises");
            v["ended"] = serde_json::to_value(&s.ended).expect("an ending serialises");
            v["script"] = serde_json::json!({"version": s.version, "file": s.lane, "sha256": s.sha256});
            v["corrections"] = serde_json::to_value(&s.corrections).expect("corrections serialise");
        }
        v.to_string()
    }

    /// The human form: the `lanefactory:` line, the `step:` lines, the `cache:` lines, then the
    /// final line (still the last). Before the steps are a line for the lane script and
    /// one for each agent file. There is also one for each correction after
    /// the steps, and one that says why its script stopped, or which request ended the build,
    /// after the cache lines.
    pub fn human(&self) -> String {
        let (lane, why) = self.script.as_ref().map(|s| (s.human(), s.human_stopped() + &s.human_ended())).unwrap_or_default();
        let corrections: String = self.script.iter().flat_map(|s| &s.corrections).map(|c| format!("correction: {}\n", c.human())).collect();
        format!(
            "{}\n{lane}{}{}{corrections}{}{why}{}",
            self.tool.human(),
            report::human_agents(&self.agents),
            report::human_steps(&self.steps),
            cache::human(&self.cache),
            human_final(&self.line)
        )
    }
}

/// `show-build [BUILD]`: the final line and cache health of BUILD, else of the
/// repository's newest build. Reads only.
pub fn show_build(build: Option<&str>) -> Result<Shown, CmdError> {
    let (layout, repo) = root_and_repo()?;
    let id = match build {
        Some(b) => b.to_string(),
        None => {
            let refs = builds::list(&layout, &repo.id()).map_err(|e| CmdError::refused(format!("builds: {e}")))?;
            builds::newest(&refs).map(|r| r.id.clone()).ok_or_else(|| CmdError::refused("no build for this repository"))?
        }
    };
    let loaded = builds::load(&layout, &id).map_err(|e| CmdError::refused(e.to_string()))?;
    let running = lock::probe_running(&loaded.paths.driver_lock()).map_err(|e| CmdError::refused(format!("driver.lock: {e}")))?;
    let mut shown = Shown::of(&loaded.snap.fold, &loaded.snap.events, running).expect("loaded build has build.created");
    cache::add_launch_and_output(&mut shown.cache, &loaded.paths.dir);
    if let Some(s) = &mut shown.script {
        s.add_request(&loaded.paths, &loaded.snap.events);
    }
    Ok(shown)
}

/// `cancel-build [BUILD]`: BUILD, else the repository's one build that is not cancelled.
pub fn cancel_build(build: Option<&str>) -> Result<FinalLine, CmdError> {
    let (layout, repo) = root_and_repo()?;
    let id = match build {
        Some(b) => b.to_string(),
        None => {
            let refs = builds::list(&layout, &repo.id()).map_err(|e| CmdError::refused(format!("builds: {e}")))?;
            let open = builds::open_ones(&layout, &refs);
            match open.as_slice() {
                [one] => one.clone(),
                [] => return Err(CmdError::refused("no open build for this repository")),
                many => {
                    return Err(CmdError::refused(format!("several open builds for this repository ({}); name one", many.join(", "))));
                }
            }
        }
    };
    let deps = cancel::Deps { clock: &SystemClock, procs: &cancel::RealProcesses, stop: cancel::STOP_TIMES, lock_wait: lock::LOCK_WAIT };
    cancel::run(&layout, &id, &deps)
}

/// `start-build` with the real clock, tokens, process facts and environment, and the
/// SIGINT/SIGTERM stop flag.
fn start_build(a: &StartArgs, args: &[String]) -> i32 {
    crate::cpus::lower_priority();
    let stop = crate::signals::install();
    let fail = |m: String| {
        print_error(&m, 1, a.json);
        1
    };
    let me = match crate::util::ProcessFacts::current() {
        Ok(m) => m,
        Err(e) => return fail(format!("cannot read this process's start time: {e}")),
    };
    let tool_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(format!("cannot find the lanefactory executable: {e}")),
    };
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            print_error(&format!("current directory: {e}"), 2, a.json);
            return 2;
        }
    };
    let deps = crate::driver::Deps {
        clock: &SystemClock,
        tokens: &crate::util::RandomTokens,
        me,
        env: &env,
        env_vars: std::env::vars_os().collect(),
        cwd,
        tool_exe,
        command: std::iter::once("lanefactory".to_string()).chain(args.iter().cloned()).collect(),
        times: crate::driver::TIMES,
        merge_faults: &crate::merge::no_faults,
        dies: None,
    };
    crate::driver::start(a, &deps, stop, &mut std::io::stdout())
}

/// `resume-build` with the real clock, tokens, process facts, environment and processes,
/// and the SIGINT/SIGTERM stop flag.
fn resume_build(a: &ResumeArgs, args: &[String]) -> i32 {
    crate::cpus::lower_priority();
    let stop = crate::signals::install();
    let fail = |m: String| {
        print_error(&m, 1, a.json);
        1
    };
    let me = match crate::util::ProcessFacts::current() {
        Ok(m) => m,
        Err(e) => return fail(format!("cannot read this process's start time: {e}")),
    };
    let tool_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => return fail(format!("cannot find the lanefactory executable: {e}")),
    };
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            print_error(&format!("current directory: {e}"), 2, a.json);
            return 2;
        }
    };
    let deps = crate::driver::Deps {
        clock: &SystemClock,
        tokens: &crate::util::RandomTokens,
        me,
        env: &env,
        env_vars: std::env::vars_os().collect(),
        cwd,
        tool_exe,
        command: std::iter::once("lanefactory".to_string()).chain(args.iter().cloned()).collect(),
        times: crate::driver::TIMES,
        merge_faults: &crate::merge::no_faults,
        dies: None,
    };
    let stopper = crate::driver::Stopper { procs: &cancel::RealProcesses, times: cancel::STOP_TIMES };
    crate::driver::resume(a, &deps, &stopper, stop, &mut std::io::stdout())
}

fn finish(r: Result<FinalLine, CmdError>, json: bool) -> i32 {
    match r {
        Ok(f) => {
            print_final(&f, json);
            0
        }
        Err(e) => {
            print_error(&e.message, e.exit, json);
            e.exit
        }
    }
}

/// Runs the command line (`args` without the program name); returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    let cmd = match parse(&args) {
        Ok(c) => c,
        Err(m) => {
            let json = wants_json(&args);
            print_error(&m, 2, json);
            if !json {
                eprintln!("{USAGE}");
            }
            return 2;
        }
    };
    match cmd {
        Command::Version => {
            println!("{}", crate::version_line());
            0
        }
        Command::McpServer => crate::mcp::main(),
        Command::HookResult => crate::hook::main(),
        Command::PrintLane { lane } => {
            let cwd = std::env::current_dir().map_err(|e| CmdError::refused(format!("current directory: {e}")));
            match cwd.and_then(|cwd| crate::checklane::print(&lane, &cwd)) {
                Ok(text) => {
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(&text).and_then(|()| out.flush());
                    0
                }
                Err(e) => {
                    print_error(&e.message, e.exit, false);
                    e.exit
                }
            }
        }
        Command::CheckLane { lane, args } => {
            let stop = crate::signals::install();
            let cwd = std::env::current_dir().map_err(|e| CmdError::refused(format!("current directory: {e}")));
            match cwd.and_then(|cwd| crate::checklane::check(&lane, &args, &cwd, stop)) {
                Ok(text) => {
                    print!("{text}");
                    0
                }
                Err(e) => {
                    print_error(&e.message, e.exit, false);
                    e.exit
                }
            }
        }
        Command::Show { build, json } => match show_build(build.as_deref()) {
            Ok(shown) => {
                let text = if json { format!("{}\n", shown.to_json()) } else { shown.human() };
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
                0
            }
            Err(e) => finish(Err(e), json),
        },
        Command::Cancel { build, json } => finish(cancel_build(build.as_deref()), json),
        Command::Start(a) => start_build(&a, &args),
        Command::Resume(a) => resume_build(&a, &args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Command, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn show_and_cancel() {
        assert_eq!(p(&["show-build"]), Ok(Command::Show { build: None, json: false }));
        assert_eq!(p(&["show-build", "--json", "x-1"]), Ok(Command::Show { build: Some("x-1".into()), json: true }));
        assert_eq!(p(&["cancel-build", "x-1", "--json"]), Ok(Command::Cancel { build: Some("x-1".into()), json: true }));
        assert!(p(&["show-build", "a", "b"]).is_err());
        assert!(p(&["cancel-build", "--force"]).is_err());
        assert!(p(&["mcp-server", "x"]).is_err());
        assert!(p(&[]).is_err());
        assert!(p(&["frobnicate"]).is_err());
        assert_eq!(p(&["--version"]), Ok(Command::Version));
        assert_eq!(p(&["hook-result"]), Ok(Command::HookResult));
    }

    #[test]
    fn start_arguments() {
        let s = |args: &[&str]| match p(args) {
            Ok(Command::Start(a)) => Ok(a),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e),
        };
        let a = s(&["start-build", "Add retry", "--target", "main", "--domain=api", "--json"]).unwrap();
        assert_eq!(a.goal, GoalSource::Text("Add retry".into()));
        assert_eq!((a.target.as_deref(), a.domain.as_deref(), a.json), (Some("main"), Some("api"), true));
        let a = s(&["start-build", "--goal-file", "g.md"]).unwrap();
        assert_eq!(a.goal, GoalSource::File("g.md".into()));
        assert!(s(&["start-build"]).is_err());
        assert!(s(&["start-build", "a", "--goal-file", "g"]).is_err());
        assert!(s(&["start-build", "a", "b"]).is_err());
        assert!(s(&["start-build", "a", "--target"]).is_err());
        assert!(s(&["start-build", "a", "--target", "x", "--target", "y"]).is_err());
        for bad in ["", "-x", "a/b", "feature.toml"] {
            assert!(s(&["start-build", "a", "--lane", bad]).unwrap_err().contains("--lane takes the name of a lane"), "{bad}");
        }
        assert_eq!(s(&["start-build", "a", "--lane", "full"]).unwrap().lane.as_deref(), Some("full"), "looked up at the base commit");
        assert_eq!(s(&["start-build", "a", "--max-sessions", "3"]).unwrap().max_sessions, Some(3));
        assert!(s(&["start-build", "a", "--max-sessions", "3", "--max-sessions=4"]).is_err());
        for bad in ["0", "-1", "x", "", "4294967296"] {
            assert!(s(&["start-build", "a", "--max-sessions", bad]).unwrap_err().contains("1 or more"), "{bad}");
        }
        // `--arg` repeats, each key once; it is split at the first `=` and may be empty.
        let args = |given: &[&str]| s(&[&["start-build", "a"], given].concat()).map(|a| a.args);
        assert_eq!(args(&[]), Ok(Args::new()));
        let want = Args::from([("a.b-c_1".into(), "x=y".into()), ("n".into(), String::new())]);
        assert_eq!(args(&["--arg", "n=", "--arg=a.b-c_1=x=y"]), Ok(want));
        assert_eq!(args(&["--arg", "n=1", "--arg", "n=1"]), Err("--arg n given twice".into()));
        assert_eq!(args(&["--arg", "n"]), Err("--arg takes KEY=VALUE, not \"n\"".into()));
        assert_eq!(args(&["--arg"]), Err("--arg needs a value".into()));
        for bad in ["=1", "-n=1", "a b=1", "é=1", ".a=1"] {
            assert!(args(&["--arg", bad]).unwrap_err().contains("the key of an --arg"), "{bad}");
        }
        // {"n":""} are 8 of the bytes.
        assert!(args(&["--arg", &format!("n={}", "x".repeat(ARGS_MAX - 8))]).is_ok());
        assert!(args(&["--arg", &format!("n={}", "x".repeat(ARGS_MAX - 7))]).unwrap_err().contains("16001 bytes"));
        assert!(s(&["start-build", "a", "--lane"]).is_err());
        assert!(s(&["start-build", "a", "--lane", "direct", "--lane", "direct"]).is_err());
        assert_eq!(s(&["start-build", "a"]).unwrap().lane, None);
        // `direct` is its own stored lane, no longer the alias of `skeleton`.
        assert_eq!(s(&["start-build", "a", "--lane", "direct"]).unwrap().lane.as_deref(), Some("direct"));
        assert_eq!(s(&["start-build", "a", "--lane=skeleton"]).unwrap().lane.as_deref(), Some("skeleton"));
        assert_eq!(s(&["start-build", "a", "--lane", "feature"]).unwrap().lane.as_deref(), Some("feature"));
        // A lane script, by its file.
        assert_eq!(s(&["start-build", "a", "--lane", "lanes/mine.py"]).unwrap().lane.as_deref(), Some("lanes/mine.py"));
        assert!(s(&["start-build", "a", "--json=1"]).is_err());
        // `--no-merge`, once, without a value.
        assert!(!s(&["start-build", "a"]).unwrap().no_merge);
        assert!(s(&["start-build", "a", "--no-merge"]).unwrap().no_merge);
        assert!(s(&["start-build", "a", "--no-merge", "--no-merge"]).is_err());
        assert!(s(&["start-build", "a", "--no-merge=1"]).is_err());
        // D67: `--review-brief` or `--review-brief-file`, one of them, with no length limit.
        assert_eq!(s(&["start-build", "a"]).unwrap().review_brief, None);
        assert_eq!(s(&["start-build", "a", "--review-brief", "Be quick."]).unwrap().review_brief, Some(GoalSource::Text("Be quick.".into())));
        assert_eq!(s(&["start-build", "a", "--review-brief-file=b.md"]).unwrap().review_brief, Some(GoalSource::File("b.md".into())));
        assert!(s(&["start-build", "a", "--review-brief", "x", "--review-brief-file", "y"]).unwrap_err().contains("give one"));
        assert!(s(&["start-build", "a", "--review-brief"]).is_err());
        let long = "é".repeat(40_000);
        assert_eq!(s(&["start-build", "a", "--review-brief", &long]).unwrap().review_brief, Some(GoalSource::Text(long.clone())));
    }

    #[test]
    fn check_lane_arguments() {
        assert_eq!(p(&["check-lane", "a.py"]), Ok(Command::CheckLane { lane: "a.py".into(), args: Args::new() }));
        let args = Args::from([("n".into(), "3".into()), ("to".into(), "a=b".into())]);
        assert_eq!(p(&["check-lane", "--arg", "to=a=b", "a.py", "--arg=n=3"]), Ok(Command::CheckLane { lane: "a.py".into(), args }));
        assert_eq!(p(&["check-lane", "a.py", "--arg"]), Err("--arg needs a value".into()));
        assert_eq!(p(&["check-lane", "a.py", "--arg", "n"]), Err("--arg takes KEY=VALUE, not \"n\"".into()));
        assert_eq!(p(&["check-lane", "--print", "feature"]), Ok(Command::PrintLane { lane: "feature".into() }));
        assert_eq!(p(&["check-lane", "feature", "--print", "--arg", "n=3"]), Err("--print takes no --arg: it checks nothing".into()));
        assert_eq!(p(&["check-lane", "--print"]), Err("check-lane takes one NAME or FILE.py".into()));
        assert_eq!(p(&["check-lane"]), Err("check-lane takes one NAME or FILE.py".into()));
        assert_eq!(p(&["check-lane", "a.py", "b.py"]), Err("check-lane takes one NAME or FILE.py".into()));
        assert_eq!(p(&["check-lane", "a.py", "--json"]), Err("unknown option --json for check-lane".into()));
    }

    #[test]
    fn resume_arguments() {
        let r = |args: &[&str]| match p(args) {
            Ok(Command::Resume(a)) => Ok(a),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e),
        };
        assert_eq!(
            r(&["resume-build"]),
            Ok(ResumeArgs { build: None, answer: None, max_sessions: None, script: None, from: None, keep_changed: false, json: false })
        );
        let a = r(&["resume-build", "b-1", "--script", "fixed.py", "--from=app/fix#2", "--keep-changed"]).unwrap();
        assert_eq!((a.script.as_deref(), a.from.as_deref(), a.keep_changed, a.corrects()), (Some("fixed.py"), Some("app/fix#2"), true, true));
        assert!(!r(&["resume-build", "b-1", "--answer", "x"]).unwrap().corrects());
        for twice in ["--script", "--from"] {
            assert_eq!(r(&["resume-build", twice, "a", twice, "b"]), Err(format!("{twice} given twice")));
            assert_eq!(r(&["resume-build", twice]), Err(format!("{twice} needs a value")));
        }
        assert!(r(&["resume-build", "--from", "a", "--answer", "b"]).unwrap_err().contains("give no answer with it"));
        assert!(r(&["resume-build", "--keep-changed=1"]).is_err());
        assert_eq!(r(&["resume-build", "--max-sessions=20"]).unwrap().max_sessions, Some(20));
        assert!(r(&["resume-build", "--max-sessions", "0"]).unwrap_err().contains("1 or more"));
        assert!(r(&["resume-build", "--max-sessions", "2", "--max-sessions", "3"]).is_err());
        let a = r(&["resume-build", "b-1", "--answer", " Port 8080. ", "--json"]).unwrap();
        assert_eq!((a.build.as_deref(), a.answer, a.json), (Some("b-1"), Some(AnswerSource::Text("Port 8080.".into())), true));
        assert_eq!(r(&["resume-build", "--answer-file=a.txt"]).unwrap().answer, Some(AnswerSource::File("a.txt".into())));
        assert!(r(&["resume-build", "--answer", "a", "--answer", "b"]).is_err());
        assert!(r(&["resume-build", "--answer", "a", "--answer-file", "f"]).is_err());
        assert!(r(&["resume-build", "--answer"]).is_err());
        assert!(r(&["resume-build", "--answer", "\n \t"]).unwrap_err().contains("empty"));
        assert!(r(&["resume-build", "a", "b"]).is_err());
        assert!(r(&["resume-build", "--merge"]).is_err(), "no option for the merge");
        // At most 2,000 characters, counted as characters.
        assert_eq!(check_answer(&"é".repeat(2000)).unwrap().chars().count(), 2000);
        assert_eq!(check_answer(&"é".repeat(2001)).unwrap_err(), "the answer has 2001 characters, more than the limit of 2000");
    }

    /// `--` ends the options, so a goal may start with `-`.
    #[test]
    fn a_goal_after_double_dash_may_start_with_a_dash() {
        let s = |args: &[&str]| match p(args) {
            Ok(Command::Start(a)) => Ok(a),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e),
        };
        let a = s(&["start-build", "--json", "--", "-v flag for the CLI"]).unwrap();
        assert_eq!((a.goal, a.json), (GoalSource::Text("-v flag for the CLI".into()), true));
        let a = s(&["start-build", "--", "--json"]).unwrap();
        assert_eq!((a.goal, a.json), (GoalSource::Text("--json".into()), false));
        assert!(s(&["start-build", "-v flag"]).is_err(), "without -- it is an option");
        assert!(s(&["start-build", "--", "a", "b"]).is_err(), "still one GOAL");
        assert!(s(&["start-build", "--"]).is_err());
    }

    #[test]
    fn printing() {
        use crate::event::{Outcome, VerifyLevel};
        use crate::report::Paths;
        assert_eq!(error_json("no such build x", 2), r#"{"schema":1,"error":"no such build x","exit":2}"#);
        let mut f = FinalLine {
            schema: 1,
            build: "b-1".into(),
            state: "stopped",
            outcome: None,
            lane: "skeleton".into(),
            verify: VerifyLevel::None,
            selecting: None,
            review: "unreviewed",
            branch: "lanefactory/b-1".into(),
            commit: None,
            head_tests: None,
            target: "main".into(),
            merge: "none",
            merge_commit: None,
            merge_tests: None,
            holds: vec![],
            question: None,
            limit_kind: None,
            usage_limit: None,
            findings: None,
            step: Some("record".into()),
            paths: Paths { design: None, contract: None, handoff: None },
            next: vec!["lanefactory cancel-build b-1".into()],
        };
        assert_eq!(
            human_final(&f),
            "state: stopped outcome: none verify: none merge: none review: unreviewed holds: none\n\
             next: lanefactory cancel-build b-1\n"
        );
        f.state = "closed";
        f.outcome = Some(Outcome::Cancelled);
        f.verify = VerifyLevel::Full;
        f.next.clear();
        assert_eq!(human_final(&f), "state: closed outcome: cancelled verify: full merge: none review: unreviewed holds: none\n");
        // Lead ruling (M1.5): the question of a blocked outcome and the limit kind.
        f.state = "stopped";
        f.outcome = Some(Outcome::Blocked);
        f.verify = VerifyLevel::None;
        f.question = Some("Which port?\r\n  8080 or\n\n9090?".into());
        f.next = vec!["lanefactory cancel-build b-1".into()];
        assert_eq!(
            human_final(&f),
            "state: stopped outcome: blocked verify: none merge: none review: unreviewed holds: none\n\
             question: Which port? 8080 or 9090?\n\
             next: lanefactory cancel-build b-1\n"
        );
        f.outcome = Some(Outcome::Limit);
        f.question = None;
        f.limit_kind = Some(crate::event::LimitKind::Rounds);
        assert_eq!(
            human_final(&f),
            "state: stopped outcome: limit verify: none merge: none review: unreviewed holds: none limit: rounds\n\
             next: lanefactory cancel-build b-1\n"
        );
        // The usage limit, with what is known of it.
        f.limit_kind = Some(crate::event::LimitKind::Usage);
        let known = crate::event::UsageStop {
            runtime: Some(crate::runtime::RuntimeId::ClaudeCode),
            message: Some("You've hit your weekly limit".into()),
            resets: Some("2026-12-26T02:00:00.000Z".into()),
        };
        for (u, want) in [
            (crate::event::UsageStop { message: None, resets: None, ..known.clone() }, "claude-code"),
            (crate::event::UsageStop { message: None, ..known.clone() }, "claude-code; resets 2026-12-26T02:00:00.000Z"),
            (known, "claude-code: You've hit your weekly limit; resets 2026-12-26T02:00:00.000Z"),
        ] {
            f.usage_limit = Some(u);
            assert_eq!(
                human_final(&f),
                format!(
                    "state: stopped outcome: limit verify: none merge: none review: unreviewed holds: none limit: usage\n\
                     usage limit: {want}\n\
                     next: lanefactory cancel-build b-1\n"
                )
            );
        }
        let json: serde_json::Value = serde_json::from_str(&f.to_json()).unwrap();
        assert_eq!(
            json["usage_limit"],
            serde_json::json!({"runtime": "claude-code", "message": "You've hit your weekly limit", "resets": "2026-12-26T02:00:00.000Z"})
        );
        f.usage_limit = None;
        // M2 task 6: the branch at its short commit, the design, the handoff and the
        // findings, in that order before the next lines.
        f.outcome = Some(Outcome::Pass);
        f.limit_kind = None;
        f.verify = VerifyLevel::Full;
        f.review = "ok";
        f.commit = Some("2222222222abcdef2222222222abcdef22222222".into());
        f.paths.design = Some("/s/builds/b-1/design.md".into());
        f.paths.handoff = Some("/s/builds/b-1/handoff.md".into());
        f.findings = Some(crate::report::FindingCounts { blocking: 0, minor: 2 });
        f.next = vec!["git merge --ff-only lanefactory/b-1".into()];
        assert_eq!(
            human_final(&f),
            "state: stopped outcome: pass verify: full merge: none review: ok holds: none\n\
             branch: lanefactory/b-1 @ 2222222222ab\n\
             design: /s/builds/b-1/design.md\n\
             handoff: /s/builds/b-1/handoff.md\n\
             findings: 0 blocking, 2 minor\n\
             next: git merge --ff-only lanefactory/b-1\n"
        );
        f.head_tests = Some("none");
        assert!(human_final(&f).contains("@ 2222222222ab\ntests: none (the full tests did not run on 2222222222ab)\ndesign: "), "{}", human_final(&f));
        assert!(f.to_json().contains(r#""head_tests":"none""#));
        f.head_tests = None;
        assert!(!f.to_json().contains("head_tests"), "no key otherwise");
        // Selected entries are named only when a run gave no result.
        let mut runs = crate::report::Selecting { runs: 3, pass: 2, partial: 1, ..Default::default() };
        f.selecting = Some(runs.clone());
        assert!(!human_final(&f).contains("selecting"));
        (runs.pass, runs.unavailable, runs.error, runs.partial) = (1, 1, 1, 0);
        runs.reasons = vec!["unavailable", "timeout"];
        f.selecting = Some(runs);
        assert!(human_final(&f).contains("minor\nselecting: no result in 2 of 3 runs (unavailable, timeout)\nnext: "));
        let json: serde_json::Value = serde_json::from_str(&f.to_json()).unwrap();
        assert_eq!(json["selecting"], serde_json::json!({"runs": 3, "pass": 1, "fail": 0, "partial": 0, "unavailable": 1, "error": 1, "worktree_changed": 0}));
        f.selecting = None;
        // M2.1: after a merge, the target at the short merge commit, after the branch.
        f.merge = "merged-rebased";
        f.merge_commit = Some("3333333333abcdef3333333333abcdef33333333".into());
        f.paths.design = None;
        f.findings = None;
        f.next.clear();
        assert!(!f.to_json().contains("merge_tests"), "no key without a word on tests");
        let ok = crate::report::MergeTests { commit: "4444444444abcdef".into(), verdict: crate::event::Verdict::Ok, reason: None, out: None, moved: 0 };
        for (tests, want) in [
            (crate::report::MergeTests { moved: 1, ..ok.clone() }, "ok @ 4444444444ab target moved 1 time"),
            (
                crate::report::MergeTests {
                    verdict: crate::event::Verdict::Failed,
                    reason: Some("timeout".into()),
                    out: Some("/o".into()),
                    moved: 2,
                    ..ok.clone()
                },
                "failed @ 4444444444ab (timeout) see /o target moved 2 times",
            ),
            (ok, "ok @ 4444444444ab"),
        ] {
            f.merge_tests = Some(Some(tests));
            assert!(human_final(&f).contains(&format!("merged: main @ 3333333333ab\nmerge-tests: {want}\nhandoff: ")), "{}", human_final(&f));
        }
        let json: serde_json::Value = serde_json::from_str(&f.to_json()).unwrap();
        assert_eq!(json["merge_tests"], serde_json::json!({"commit": "4444444444abcdef", "verdict": "ok", "reason": null, "out": null, "moved": 0}));
        f.merge_tests = Some(None);
        assert!(f.to_json().contains(r#""merge_tests":null"#), "{}", f.to_json());
        assert_eq!(
            human_final(&f),
            "state: stopped outcome: pass verify: full merge: merged-rebased review: ok holds: none\n\
             branch: lanefactory/b-1 @ 2222222222ab\n\
             merged: main @ 3333333333ab\n\
             merge-tests: none\n\
             handoff: /s/builds/b-1/handoff.md\n"
        );
    }
}
