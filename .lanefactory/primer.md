# Project notes

Rust, one crate and binary `lanefactory`: it runs coding-agent sessions on a
build branch (design, implement, test gates, review, merge) and records them in an
append-only event log under a state root.

## Build and test

- `cargo` may not be on `PATH`. The build's environment file (`.lanefactory/env.sh`)
  makes it available in the build when a `toolchain.rc` lies one level above the main
  checkout; in another shell source that file first. No new crates, no `cargo update`.
- Build: `cargo build --locked`
- Fast tests: `cargo test --locked --lib` (unit tests); one file of black-box tests:
  `cargo test --locked --test <name>` (for example `--test e2e_review`); one test: add
  its name as a filter.
- Required before a change is done, all passing: `cargo clippy --all-targets --locked -- -D warnings`,
  `cargo test --locked --lib`, and `cargo test --locked --test <name>` for each file that covers
  behaviour you changed (the quick check runs the unit tests only). Leave all of `ci/check.sh` to
  the build's gate, which runs it after the review accepts the change.
- Run `cargo fmt --all` before each commit: `ci/check.sh` fails on unformatted code.
- `qemu-aarch64` may be missing; `ci/check.sh` then prints a SKIP line. Never add new skips.

## Layout

    src/main.rs        thin entry; all logic is in the library (src/lib.rs)
    src/*.rs           one module per concern: cli, driver, setup, gate, digest, brief,
                       merge, event, fold, reducer, report, launch, mcp, hook, ...
    src/lanes/         the built-in lanes (feature, direct, skeleton) as Python scripts, embedded
    src/texts/         agent role texts and shared rules, embedded in the prompts
    src/adapters/      runtime adapter file (Claude Code), embedded
    tests/*.rs         black-box tests: run the built binary, check stdout, stderr, exit
    tests/common/      test helpers: fixture comparison, a temp repo and state root
    tests/fixtures/    goldens (briefs, launch files, final lines, event logs, digests),
                       the fake runtime, stream and old-log fixtures
    docs/              guide (using.md), contracts (m1-, m2-contract.md), model, decisions
    ci/check.sh        the full local check

## Rules

- The contracts in `docs/m2-contract.md` (wins) and `docs/m1-contract.md` are what the code
  follows; a change of behaviour updates the contract text, and an ambiguity takes the
  smallest reading and is recorded there.
- Core is synchronous: no async runtime. Dependencies stay `libc`,
  `serde`, `serde_json`, `toml`.
- Unit tests in-crate under `#[cfg(test)]`; behaviour seen from outside gets a black-box
  test in `tests/` through `env!("CARGO_BIN_EXE_lanefactory")`. A change adds tests.
- Tests use the fake runtime (`tests/fixtures/fake-runtime.sh`) only, never the real
  `claude` binary or the network.
- 0.x CLI: commands, exit codes and final-line fields change only when the task asks; then
  update the black-box tests and `docs/using.md` with them.
- No personal paths, usernames, emails or private project names in any committed file;
  `rg -n '/home[/]' .` must print nothing. No cost or USD fields in code, events, outputs
  or fixtures.
- Token efficiency: nothing that varies per build, step or token may enter the agent
  definition, settings, system prompt or first message. The launch and brief goldens pin
  this.

## Traps

- Goldens are compared byte for byte. `LANEFACTORY_BLESS=1 cargo test` rewrites them: do
  that only for an intended change, and read the fixture diff; a golden that changed
  without the task asking for it is a bug, especially under `golden/launch/` and
  `golden/brief/` (the agent prompts).
- Logs of older versions (`tests/fixtures/v1`, `v2-direct`) must be refused cleanly, and
  published logs of the present version must keep loading: a log format change needs a
  compatibility path (D72), not a fixture edit.
- Tests start real `git` in temp folders and spawn processes. A test that leaves a file
  in the repository is wrong: the build's gates count it as a change.
- The word "cost" in a fixture fails `ci/check.sh`, even in a comment.

## Never touch

- `Cargo.lock` dependencies, `rust-toolchain.toml`, `.lanefactory/`.
- `docs/decisions.md`, unless the task asks for it; never its numbers. The licence files.
- The runtime stream fixtures (`tests/fixtures/stream/`) and the stored-log fixtures (`v1/`,
  `v2-direct/`, `v4-feature/`, `v4-script/`): edit them only when the task is about them.
