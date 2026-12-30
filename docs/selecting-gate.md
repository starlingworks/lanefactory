---
description: The report a command that runs only the tests a change affects prints (one JSON object, four verdicts, the exit codes), used by the profile key `quick_check` and by `[[tests]]` entries with `evidence = "selected"`; and those entries - what each answer leads to, the one check of a build they may decide, changed worktrees, broken commands, what is kept and shown, and what is not planned
read_when: writing an adapter for a tool that picks the tests a change affects, or using, changing or reviewing selected `[[tests]]` entries
skip_when: you only want to set the profile keys (docs/using.md, section 1) or need the gate runner's exact rules (docs/m2-contract.md, sections 7 and 8)
lifecycle: draft
---
# Selected tests: the report and the `[[tests]]` entries

A tool that picks the tests a change affects plugs into a repository's builds through a
command of the repository, usually a small adapter script that calls the tool and prints the
report below. lanefactory knows no such tool.

## 1. The report

Used in two places. For `quick_check` (profile, `using.md` section 1) the worker of a change step
runs the command and reads the report itself; lanefactory does neither. For a selected `[[tests]]`
entry (section 2) lanefactory runs the command and reads the report.

What the worker does with the answer (its brief says so; D92):

| Answer of `quick_check` | The worker |
|:-|:-|
| `pass`, `partial` | goes on |
| `fail` | repairs, or says in its summary why the failure is not from its change |
| none: `unavailable`, the command cannot run, a broken report, a timeout, or a `partial` that says no test is affected | runs the tests that cover its change and names them in its summary |

A profile with `quick_check` also has each change reviewed before the full tests run on it
(`using.md`, section 1). That order does not depend on the answer.

The command prints one JSON object. If the variable `LANEFACTORY_GATE_OUT` is set, it also
writes the object to that path: a selected entry gets the variable, a session does not.

    {"gate_schema": 1, "verdict": "fail", "tests": 214, "summary": "1 of 214 tests failed",
     "findings": [{"text": "FooTests.Bar: expected 3, found 4", "where": "tests/FooTests.cs:41"}]}

All five keys are required and no others are allowed. The object is at most 256 KiB.

| Key | Value |
|:-|:-|
| `gate_schema` | 1, the version of this report |
| `verdict` | `pass`, `fail`, `partial` or `unavailable` |
| `tests` | a whole number or null: how many tests ran |
| `summary` | a text, not empty |
| `findings` | a list of objects with `text` and `where` (a text or null); empty unless the verdict is `fail` |

| Verdict | Meaning | Exit code |
|:-|:-|:-|
| `pass` | every selected test passed and the whole change is covered; `tests` is not 0 | 0 |
| `fail` | a selected test or the build failed | 1 |
| `partial` | some or all of the change has no test that answered, also when no test is affected; the summary says which | 0 |
| `unavailable` | the tool could not answer | 0 |

Anything else means that the command itself is broken: another exit code, no report, a report
that breaks a rule above, or an exit code that does not belong to the verdict. A script that
crashes with exit code 1 prints no report, so a crash is never taken for a failing test.

## 2. Selected entries

A `[[tests]]` entry with `evidence = "selected"` runs a command that prints the report of section
1. It can reject a check early; only the full tests can pass one (D88, D89).

    [[tests]]
    run = ["python3", ".lanefactory/select-gate.py"]
    timeout_s = 120
    evidence = "selected"

    [[tests]]
    run = ["cargo", "test", "--quiet"]

- **The key.** `evidence` is `"full"` (the default) or `"selected"`. Refused when the profile
  loads: another word, a selected entry with no full entry after it, `kind` on a selected entry.
- **Running.** The entry runs in its place in the list, like any test, and gets
  `LANEFACTORY_GATE_OUT`: a path in the build folder where no file is when the command starts. The
  report is read from there, never from the output, once the command and every process of its
  process group have ended.

| What the command did | The entry in the log | The check |
|:-|:-|:-|
| left only new untracked files in the worktree, whatever it answered | `fail`, `worktree-changed` | `rejected`: goes to the repair |
| changed the worktree in another way | `error`, `worktree-changed` | `failed`: ends a built-in lane; `resume-build BUILD --from CALL` goes on from there |
| `fail`, exit code 1 | `fail`, `exit` | `rejected`; later entries do not run |
| `pass`, exit code 0 | `pass` | goes on to the next entry |
| `partial` or `unavailable`, exit code 0 | `no-answer` | goes on |
| could not start, ran out of time, was killed by a signal | `error`, `spawn`, `timeout`, `signal` | goes on |
| gave no report or one that breaks a rule of section 1 | `error`, `report`, with the problem | goes on |

- **Once per build.** After a closed check that a selected entry decided (a `fail` or a changed
  worktree), selected entries stay out of every later check of the build, the engine's own check of
  the final commit included, also when a correction dropped that check. So a wrong failure (a test
  that is flaky, fails at the base too, or is not in the full suite) takes one repair: one round of
  the lane and one session. A check that was cut off is not closed; it runs again from its first
  entry.
- **The repair** gets the summary, up to 20 findings and the end of the output. When the change did
  not cause the failure, it may answer without a commit (`data` `{"unchanged": true}`); the next
  check then runs the full tests on the same commit.
- **A pass is always full.** The log refuses an accepted gate record unless its evidence is `full`,
  its last entry is full, every full entry passed and no selected entry failed or changed the
  worktree. `verify` in the final line stays `full` or `none`.
- **What is kept.** The gate entry has evidence `selected` and the field `selected`: verdict, test
  count, summary (one line, at most 300 characters) and the problem of a report that cannot be used
  (`m2-contract.md`, section 7). The report is kept as `gates/<i>-tests.report.json` with its
  SHA-256 in the step's result; one over 256 KiB, or that is no regular file, is removed.
- **What is shown.** The review brief marks these entries. The handoff has a line for each run, for
  each later check they stayed out of, and when the full tests passed a commit they had rejected.
  `selecting` in the JSON of the final line and of `show-build` counts the answers; the human final
  line names it only when a run was `unavailable` or broken.
- **Not planned:** a pass on selected evidence, selected and full tests side by side, a rerun
  at the base commit.
- **Independent of `quick_check`.** A repository may use either, both or none. A selected entry
  adds its own time to every check it does not reject, so keep it only when it saves more time than
  it takes.
