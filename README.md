# Lanefactory

Lets AI agents dispatch self-contained coding jobs (feature, design, review, mockup: define your own
process) that they don't have to babysit. The agent defines the input and the desired output, and
gets a high-quality result, tested and reviewed.

You, or the agent you work with, write down what is wanted in `goal.md`:

    Add --format csv to the list command, with the columns and order of the table.
    The default output stays as it is. Test fields with commas and quotes.

and hand it over:

    lanefactory start-build --goal-file goal.md

One session writes a short design, another implements it, your tests run, and a separate session
reviews the commit. What the tests or the review reject goes back for repair: at most five changes,
and the third rejected review ends the build. The tests run outside the agent's session, a reviewer
cannot change the commit it judges, and a commit that failed your tests cannot pass.

You get back:

- **A result you can act on:** an exit code (pass, fail, a question for you, a limit reached), a
  handoff file with the commits, tests, review rounds and open findings, and the command to run next
  if something is left to do.
- **A branch of its own:** a pass is merged into the branch you started from if there is no conflict;
  `--no-merge` leaves that to you. Nothing is pushed.
- **No sandbox:** Claude Code sessions run shell commands as your user, without asking
  ([limits](#limits-to-know-first)).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/lanes-dark.svg">
  <img src="docs/images/lanes-light.svg" width="520" alt="Three lanes. direct, for a small fix: an agent session makes the change, then the tool runs your tests; failed tests go back to the change step for repair, and after 4 changes the build fails with the reason. feature, the default: an agent session writes a design, another makes the change, the tool runs your tests, and two separate sessions review, both of which must accept; failed tests and rejected reviews go back to the change step until a limit is reached. A pass is merged if there is no conflict. until-cat-purrs.py, an example of your own process: an agent session builds the feature, another reviews it, the script parses a webcam feed and the sound from a microphone, and your check asks whether the cat purrs. A hiss goes back to the build step; a purr is a pass, and it is merged.">
</picture>

The diagram shows `feature` with [two reviewers](docs/using.md#two-reviewers), for example one on
Claude Code and one on Codex: they work at the same time, and both must accept. Without that setting
one session reviews. `until-cat-purrs.py` is not included; [your own lane](#a-lane-is-a-python-script) can be
any process you can write in Python.

If your profile names a [quick test command](docs/using.md#a-quick-test-command), `feature` reviews
first and then runs the full tests on the commit the review accepted.

## What a build looks like

This one changed Lanefactory itself: it removed calls from the lane API that had never been built.
Two reviewers were configured. One of them found that an edited test no longer covered a case it used
to cover, so the change went back once. From `lanefactory show-build`, shortened:

    call: design design a1 ok; 200.5 s
    call: implement change a1 ok; 181.6 s
    call: verify check a1 ok; 336.6 s
    call: review review a1 rejected; 67.8 s
      reviewer: claude: ok, 0 blocking, 3 minor
      reviewer: codex: rejected, 1 blocking, 1 minor
    call: implement#2 change a1 ok; 59.5 s
    call: verify#2 check a1 ok; 367.7 s
    call: review#2 review a1 ok; 52.0 s
    state: stopped outcome: pass verify: full merge: merged review: ok holds: none

That is about 21 minutes, more than half of it the project's own tests.

## A lane is a Python script

The process is not fixed. This is the whole of `direct`, the lane for a small fix that the tests can
judge:

```python
def main(lane):                                          # no review: a small fix, the tests decide
    repair = None
    for _ in range(4):
        lane.change("implement", repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        repair = lane.check("verify")
        if repair.ok:
            return lane.finish(review=False)             # recorded and shown as `review: none`
    lane.fail("four attempts without passing tests")
```

`feature` is 23 lines. The script sets the order of the steps, not the verdict: Lanefactory runs each
step, records it, and allows a pass only for a commit that passed your tests. To make a process of
your own, start from an existing one and commit it with your repository:

    mkdir -p .lanefactory/lanes
    lanefactory check-lane feature --print > .lanefactory/lanes/mine.py
    lanefactory check-lane .lanefactory/lanes/mine.py        # a dry run: no agents, no tests
    git add .lanefactory/lanes && git commit -m "Add the lane mine"
    lanefactory start-build --goal-file goal.md --lane mine

[`examples/lanes/`](examples/lanes/) has five more to copy: `task`, `upgrade`, `planned`, `migrate`
and `attempts`. The guide explains [how to write one](docs/using.md#write-your-own-lane).

## Quick start

### What it needs

- Linux. macOS has not been tried; on Windows use WSL.
- `git`, and `python3` 3.9 or later.
- The Claude Code CLI (`claude`), installed and logged in. The Codex CLI (`codex`) only if your
  profile names it. Sessions run on your own account and use up its limits.
- To build it: the Rust toolchain that `rust-toolchain.toml` pins (rustup installs it by itself) and
  a C linker.

### Install

In a checkout of this repository:

    cargo build --release
    target/release/lanefactory --version

Then copy `target/release/lanefactory` to a folder on your `PATH`.

### The first build

In the repository you want to change, commit a file `.lanefactory/profile.toml` that says how its tests
run. For a Rust project:

    schema = 1

    [[tests]]
    run = ["cargo", "test", "--quiet"]
    kind = "cargo"          # leave this line out for anything but cargo

The tests must leave the worktree clean, so ignore what they write in `.gitignore`. Then write
`goal.md` and start, here without the automatic merge:

    lanefactory start-build --goal-file goal.md --no-merge

The first line is the build's id. The command stays in the foreground until the build ends, which can
take from minutes to hours; an agent runs it as a background task and reads the exit code and, with
`--json`, the last line. After such a pass the last line names the merge to run:
`git merge lanefactory/<id>`.

| Exit code | Meaning |
|:-|:-|
| 0 | pass, or a lane of your own found nothing to change |
| 1 | fail, with the reason in the handoff, or an error that stopped the build |
| 3 | a session has a question; `lanefactory resume-build <id> --answer "..."` goes on |
| 4 | a limit: sessions, time, usage of your account, or a step without a result |

The guide has [the other codes and what to do after each](docs/using.md#5-read-the-final-line-and-act-on-the-exit-code).
Everything is recorded in one event log per build, outside your repository: `lanefactory show-build`
prints the state, and `lanefactory resume-build` continues a build that was interrupted.

## Limits to know first

- **No sandbox on Claude Code.** Sessions run shell commands as your user, without asking. A short
  deny list guards against mistakes, not against a hostile repository. Use a container or a virtual
  machine for code you do not trust ([more on this](docs/using.md#9-safety-and-known-limits)).
- **A pass is only as good as your tests and your goal.** `direct` has no review, and its result says
  `review: none`.
- **The merge is on by default.** If your branch moved during the build, the work is rebased onto it
  and merged without running the tests again. `merge_tests = true` in the profile runs them first,
  `merge = false` or `--no-merge` turns the merge off.
- **It uses your account.** Each step is a session of its own; a build has at most 12 unless you
  change `max_sessions`.
- **Version 0.x.** Commands, exit codes and output may still change.

## Documents

- [`docs/using.md`](docs/using.md): the guide. Profile, goal files, lanes, exit codes, questions,
  resuming, the merge, reviewers, Codex.
- [`docs/primer-template.md`](docs/primer-template.md): a start for the page every session reads about
  your repository.
- [`docs/model.md`](docs/model.md): how it works inside; [`docs/decisions.md`](docs/decisions.md): why.
- [`CONTRIBUTING.md`](CONTRIBUTING.md): build, check and change lanefactory itself.

## Licence

Lanefactory is source-available, not open source. You may use it for noncommercial purposes
([PolyForm Noncommercial 1.0.0](LICENSE.md)). Companies of up to 3 people may also use it
commercially ([additional permission](LICENSE-SMALL-COMPANIES.md)).
