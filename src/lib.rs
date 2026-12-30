//! Lanefactory: the code behind the `lanefactory` binary.
//!
//! The program runs coding-agent sessions on a build branch (design, implement, test gates,
//! review, merge), in the order a lane says, and records each build in an append-only event log
//! under a state root. 0.x: the command names, exit codes and output fields are unstable.
//! The Rust modules are internal to the program and carry no compatibility promise.
//!
//! - Commands: the command line ([`cli`]), finding builds ([`builds`]), `cancel-build`
//!   ([`cancel`]), the lock a driver holds ([`lock`]), the stop flag ([`signals`]).
//! - State: the state root's layout ([`layout`]), build ids ([`slug`]), the events ([`event`]) and
//!   how they are appended ([`log`]), the build state folded from them ([`fold`]), the guards that
//!   decide what may be appended ([`reducer`]), the words for steps ([`work`]).
//! - Configuration: the profile, machine config and model classes ([`profile`]), the agent files a
//!   profile names ([`agentfile`]), the environment file ([`envfile`]), facts about the repository
//!   ([`repo`]).
//! - The build loop: the driver ([`driver`]), setup ([`setup`]), the calls so far ([`history`]), who
//!   says what comes next ([`chooser`]), the rules that hold whatever it says ([`rules`]), the way
//!   back to the logged head ([`restore`]), the handoff ([`record`]).
//! - Lanes: Python scripts with their embedded helper ([`script`]), their host ([`scripthost`]),
//!   replay ([`replay`]), a script as the chooser of a build ([`scriptchooser`]), its commands
//!   ([`command`]) and data schemas ([`schema`]), `check-lane` ([`checklane`]) on an engine with
//!   canned results ([`fakeengine`]).
//! - Sessions: the runtime interface ([`runtime`]), Claude Code ([`claude`]) and its stream parser
//!   ([`stream`]), the Codex CLI ([`codex`]), the agent definition ([`definition`]), the launch
//!   inputs ([`launch`]), one session ([`session`]), several reviewers at once ([`reviewers`]).
//! - What a session sees: the `brief` and `result` tools ([`mcp`]), the hook on the result tool
//!   ([`hook`]), the brief ([`brief`]) and what it is told ([`brief_sources`]), rules and role texts
//!   ([`texts`]), the design note ([`design`]).
//! - Tests and merge: the gate runner ([`gate`]), the digest of a failure ([`digest`]), the
//!   automatic merge after a pass ([`merge`]).
//! - Output: the final line and step lines ([`report`]), cache health ([`cache`]).
//! - The machine: CPU priority, the CPUs of a command, and the variables that keep build servers
//!   inside the build ([`cpus`]).
//! - Helpers: [`sha256`], [`util`].

pub mod agentfile;
pub mod brief;
pub mod brief_sources;
pub mod builds;
pub mod cache;
pub mod cancel;
pub mod checklane;
pub mod chooser;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod command;
pub mod cpus;
pub mod definition;
pub mod design;
pub mod digest;
pub mod driver;
pub mod envfile;
pub mod event;
pub mod fakeengine;
pub mod fold;
pub mod gate;
pub mod gitlock;
pub mod history;
pub mod hook;
pub mod launch;
pub mod layout;
pub mod lock;
pub mod log;
pub mod mcp;
pub mod merge;
pub mod profile;
pub mod record;
pub mod reducer;
pub mod replay;
pub mod repo;
pub mod report;
pub mod restore;
pub mod reviewers;
pub mod rules;
pub mod runtime;
pub mod schema;
pub mod script;
pub mod scriptchooser;
pub mod scripthost;
pub mod session;
pub mod setup;
pub mod sha256;
pub mod signals;
pub mod slug;
pub mod stream;
pub mod texts;
pub mod util;
pub mod work;

#[cfg(test)]
pub(crate) mod testutil;

/// The crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The crate version and the source it was built from (`build.rs`): `0.0.1 (<short commit>)`,
/// `0.0.1 (<short commit>, modified)` or `0.0.1 (commit unknown)`. The log records it.
pub const BUILD: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("LANEFACTORY_SOURCE"), ")");

/// The text printed by `lanefactory --version`.
pub fn version_line() -> String {
    format!("lanefactory {BUILD}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_binary_and_version() {
        assert_eq!(version_line(), format!("lanefactory {BUILD}"));
        let source = BUILD.strip_prefix(VERSION).and_then(|s| s.strip_prefix(" (")?.strip_suffix(')')).expect(BUILD);
        let commit = source.strip_suffix(", modified").unwrap_or(source);
        let named = commit.len() >= 7 && commit.bytes().all(|b| b.is_ascii_hexdigit());
        assert!(named || source == "commit unknown", "{BUILD}");
        assert!(VERSION.starts_with("0."), "0.x until the contract is stable");
    }
}
