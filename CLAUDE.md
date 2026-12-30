# Primer for agents working in this repository

- Rust, single crate and binary `lanefactory` (`src/main.rs` thin, logic in `src/lib.rs`). Edition 2024,
  toolchain pinned in `rust-toolchain.toml`. Layout and full rules: `CONTRIBUTING.md`.
- Before finishing any change, run `ci/check.sh`; it must exit 0. Do not add skips. In a
  lanefactory build session run what `.lanefactory/primer.md` requires instead: the gate runs the rest.
- `cargo` must be on `PATH`. If it is not, look for a file `toolchain.rc` one level above the main
  checkout and source it first.
- Tests: unit tests in-crate under `#[cfg(test)]`; integration tests in `tests/`. Most of these use
  the library; those of behaviour seen from outside run the built binary via
  `env!("CARGO_BIN_EXE_lanefactory")` and check stdout, stderr and exit code.
  All use the fake runtimes only, never the real `claude` or `codex` binary.
- Run tests through cargo only, never a test binary by hand: `ci/isolate.sh` gives each its own
  PID namespace, so that a wrong kill cannot reach the login session.
- `docs/m2-contract.md` (wins) and `docs/m1-contract.md` are what the code follows: a change of
  behaviour changes their text with it.
- Core is synchronous: no async runtime. Few dependencies; each new crate needs a stated
  reason in the commit message.
- 0.x: the CLI contract (commands, exit codes, final-line fields) is unstable, but change
  it only when the task asks for it, and update the black-box tests and `docs/using.md` with it.
- No personal paths, usernames, emails or private project names in committed files; no cost or
  USD fields (D44 is the one exception).
- Commit only when asked: files staged by name, plain messages, no AI attribution, no amend, no hook
  skipping.
