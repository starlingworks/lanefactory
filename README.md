# Lanefactory

Lets AI agents dispatch self-contained coding jobs (feature, design, review, mockup: define your own
process) that they don't have to babysit. The agent defines the input and the desired output, and
gets a high-quality result, tested and reviewed.

`lanefactory` takes a goal for a code change and has coding agents carry it out on a branch of its
own: one session writes a short design, one implements it, your tests run, and other sessions review
the result. What the tests or the review reject goes back for repair, a bounded number of times.
It ends with an exit code, a handoff file, and the command to run next.

It is for people who already use Claude Code or the Codex CLI and want to hand over a whole change
instead of steering a session, and for agents that delegate work to other sessions.

- **The steps are a lane,** a Python script. Three come with the tool: `feature` (design, change,
  tests, review; the default), `direct` (change and tests, no review) and `skeleton` (the smallest).
  A repository can add its own.
- **The core decides, not the agent.** The full tests run outside the sessions, a review judges a
  commit that it cannot change, and no lane can pass a build whose last commit did not pass.
- **Everything is recorded** in one event log per build, outside your repository. An interrupted
  build, or one that waits for an answer, continues where it stopped.
- **After a pass the branch is merged** into the branch you started from, if that works without a
  conflict. Nothing is pushed. `--no-merge` turns the merge off.

Version 0.x: commands, exit codes and output may still change.

## Requirements

- Linux. macOS has not been tried; on Windows use WSL.
- `git`, and `python3` 3.9 or later.
- The Claude Code CLI (`claude`), installed and logged in. The Codex CLI (`codex`) only if your
  profile names it. Sessions run on your own account and use up its limits.
- To build it: the Rust toolchain that `rust-toolchain.toml` pins (rustup installs it by itself) and
  a C linker.

**Before you use it:** sessions run shell commands as your user, without asking and, on Claude Code,
without a sandbox. A short deny list guards against mistakes, not against a hostile repository. Use a
container or a virtual machine for code you do not trust
([more on this](docs/using.md#9-safety-and-known-limits)).

## Install

In a checkout of this repository:

    cargo build --release
    target/release/lanefactory --version

Then copy `target/release/lanefactory` to a folder on your `PATH`.

## A first build

In the repository you want to change, commit a file `.lanefactory/profile.toml` that says how its tests
run. For a Rust project:

    schema = 1

    [[tests]]
    run = ["cargo", "test", "--quiet"]
    kind = "cargo"          # leave this line out for anything but cargo

The tests must leave the worktree clean, so ignore what they write in `.gitignore`. Then write down
what you want and start:

    lanefactory start-build --goal-file goal.md --no-merge

The first line is the build's id. The command stays in the foreground until the build ends, which can
take from minutes to hours. The last lines say how it went and what to run next, for example
`git merge --ff-only lanefactory/<id>` after a pass. Exit code 0 is a pass, 3 a question to answer.
`lanefactory show-build` prints the state again, and `lanefactory resume-build` continues a build.

## Documents

- [`docs/using.md`](docs/using.md): the guide. Profile, goal files, lanes, exit codes, questions,
  resuming, the merge, reviewers, Codex.
- [`docs/primer-template.md`](docs/primer-template.md): a start for the page every session reads about
  your repository.
- [`docs/model.md`](docs/model.md): how it works inside; [`docs/decisions.md`](docs/decisions.md): why.
- [`CONTRIBUTING.md`](CONTRIBUTING.md): build, check and change lanefactory itself.

## Licence

The source is available for noncommercial use ([PolyForm Noncommercial 1.0.0](LICENSE.md)), and
companies of up to 3 people may also use it commercially
([additional permission](LICENSE-SMALL-COMPANIES.md)).
