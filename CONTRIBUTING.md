---
description: How to build, check, install and change lanefactory itself - the checks, the smoke cases, installing from main with versions, the layout and the working rules
read_when: about to change code, tests or documents of lanefactory, or to install it with scripts/install.sh
skip_when: you only want to use the tool (docs/using.md)
---
# Changing lanefactory

## Build and check

The toolchain is pinned in `rust-toolchain.toml`; rustup picks it up by itself. If yours is not on
`PATH`, a file `toolchain.rc` one level above the main checkout can put it there; the scripts and
`.lanefactory/env.sh` source it when it exists.

    cargo build --locked
    cargo test --locked --lib               # unit tests, the fast ones
    cargo test --locked --test e2e_review   # one file of black-box tests
    ci/check.sh                             # everything; must exit 0 before a change is done

`ci/check.sh` runs a toolchain pin check, `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`,
and static musl release builds for Linux x86_64 and aarch64 (aarch64 links with
`rust-lld`; its tests run under `qemu-aarch64` when present). Steps whose tool or target
is missing print `SKIP:` and do not fail the script. `ci/check.sh --rest` leaves out clippy and
`cargo test`: it is for the build's gate, which has just run them, and is not a full check.

The tests kill processes, so on Linux cargo starts every test binary in its own PID namespace
(`.cargo/config.toml`, `ci/isolate.sh`), also for a plain `cargo test`. Without `unshare` or user
namespaces they fail instead of running. A test binary started by hand, or another cargo `runner`
setting, is not protected.

## Working rules

- **The contracts are what the code follows:** `docs/m2-contract.md`, which wins, and
  `docs/m1-contract.md`. A change of behaviour changes the text with it, and `docs/using.md` when a user
  sees it. Where a text is ambiguous, take the smallest reading and write it down there. Reasons go
  into `docs/decisions.md`, whose numbers never change.
- **Tests:** unit tests in-crate under `#[cfg(test)]`; what is seen from outside gets a black-box test
  in `tests/`. They use the fake runtimes only, never a real `claude` or `codex`, and no network.
- **Real sessions are manual checks** (`scripts/smoke.sh`, `scripts/smoke-launch.sh`), in throwaway
  repositories with a state root of their own. Start your own from `env -i`: the environment
  of an agent session sets variables that change a launch.
- **Goldens are compared byte for byte.** `LANEFACTORY_BLESS=1 cargo test` rewrites them; read the
  difference before you commit it.
- **Nothing that varies per build, step or token** may enter the agent definition, the settings, the
  system prompt or the first message. That start is shared between sessions through the prompt cache,
  and the launch and brief goldens pin it.
- **The core is synchronous,** with few dependencies: `libc`, `serde`, `serde_json`, `toml`. A new crate
  needs its reason in the commit message.
- **No cost or USD fields** in code, events, output or fixtures; the runtime's raw stream is the one
  exception (D44). No personal paths, names, addresses or project names in committed files.
- **Commits:** files staged by name, short plain messages.

## Smoke cases and installing from `main`

    scripts/smoke.sh [--binary FILE] [CASE...]    # default: the installed binary, all cases
    scripts/verify.sh [CASE...]                   # ci/check.sh on a clone of main, then the smoke cases
    scripts/install.sh [--verify]                 # build main and install it beside the main checkout
    scripts/install.sh --use VERSION              # go back to an installed version

`smoke.sh` runs small builds with real agent sessions (`claude` and `codex` logged in; also needs
`jq`) in throwaway repositories, and prints one line per case; all cases take about three minutes. The
script's header lists the cases. Exit 0 all passed, 1 a case failed (its folder is kept and named).
`check-lane` and `refused-goal` start no agents.

`install.sh` takes the committed `main`, not the working tree. `--to FILE` installs elsewhere than
`bin/lanefactory`. Each version has its own file, which never changes, and the installed name is a
link to the one in use:

    bin/lanefactory          -> lanefactory.versions/<commit>-<checksum>/lanefactory
    bin/lanefactory.commit   -> lanefactory.versions/<commit>-<checksum>/commit

- **Installing** does not wait for builds. A running build keeps the version it started with to its
  end, also for the sessions it starts later; a new build or a resume uses the newest.
- **The first install over a plain file** refuses with exit 3 while
  a lanefactory runs from it, because a running build starts that file again. This happens only
  once: the install turns the file into a link and keeps the old binary as a version.
- **Going back**, also while builds run: `scripts/install.sh --use VERSION`, with a name from
  `ls bin/lanefactory.versions`.
- **What is installed**: `cat bin/lanefactory.commit` prints the commit and the checksum.
- **Removing a version** is up to you; the script never deletes one. First see whether a process
  still runs from it, then remove its folder, never the one `readlink bin/lanefactory` names:

      ls -l /proc/[0-9]*/exe 2>/dev/null | grep -F 'lanefactory.versions/VERSION/'
      rm -r bin/lanefactory.versions/VERSION

  A process of another user or container can hide its executable and is then not listed;
  `pgrep -a lanefactory` shows it, but not its version. When in doubt, keep the version.

## Layout

- `src/main.rs`: the binary, a thin wrapper over the library `src/lib.rs`. The Rust modules are internal
  to the program and carry no compatibility promise. `docs/model.md` says which holds what.
- `src/lanes/`: the built-in lanes; `src/python/`: the helper module that lane scripts import;
  `src/texts/`: role texts and shared rules of the sessions; `src/adapters/`: data of the Claude Code adapter.
- `tests/`: integration tests; most use the library, and those of behaviour seen from outside run the
  built binary; `tests/common/`: their helpers;
  `tests/fixtures/`: goldens, the fake runtimes, recorded streams and old logs.
- `scripts/`: the scripts above, and `smoke-launch.sh`, which launches one real session (cheapest model,
  trivial prompt) and prints the parsed stream; `scripts/lib.sh` is what `verify.sh` and `install.sh` share.
