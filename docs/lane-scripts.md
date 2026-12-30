---
description: How lanes work as Python scripts, and why - the engine starts the script and runs one recorded, guarded call at a time; the public API, state, log and replay, the guarantees the engine enforces, dry run, protocol, rejected alternatives, trade-offs, decisions that are hard to reverse, where the code and the tests are, and what is open
read_when: changing the call set, the helper, the protocol, the log's call ids, replay, corrections or the pass rule, or asking why lanes are replayed Python scripts and not data, `next(state)` or an embedded language
skip_when: you want to write a lane (docs/using.md, "Write your own lane"; examples/lanes/) or need exact fields and refusals (docs/m2-contract.md section 14)
lifecycle: living
---
# Lanes as scripts

Every build is driven by a lane, a Python script: a built-in one, one of the repository, or a file. This document says how that works and which reasons still bind a change. The exact rules, events, messages and refusals are in `docs/m2-contract.md` section 14 (it wins), the modules and the script's view of the log in `docs/model.md`, how to write a lane in `docs/using.md` section 3. The decision is D77.
`docs/decisions.md` names slices and older section numbers of this file: they are of its history in Git, and what still holds of them is in the sections below; what the lanes of older versions did otherwise is in `docs/using.md` section 3.

## 1. Goals and non-goals

| Goal | Met when |
|:-|:-|
| G1. A new lane needs no Rust and no new configuration key | a repository adds one with a file in `.lanefactory/lanes/`, with the calls of section 3 only |
| G2. A person can read a lane | `feature` fits on one screen, and each line says what happens next |
| G3. Decisions during a build | a lane can branch on a test result, loop over a list found at run time, and run its own commands and sessions |
| G4. The guarantees do not depend on the script | each rule in section 5 has one engine check, and a test with a script that breaks it |
| G5. Survives crash, Ctrl-C and usage limits | killed at any point, a resumed build repeats at most the one open call and ends the same |
| G6. A script mistake does not lose paid work | the user fixes the script and continues the same build |
| G7. Cheap in tokens | no model is needed to route; sessions keep sharing the cached start |

Non-goals: sandboxing scripts; a general workflow engine; parallel calls and several repositories now (both stay possible); translating scripts back to data; resuming a model session.

## 2. The design on one page

A lane is a Python file with `def main(lane)`. `lanefactory` stays the program you start. It creates the build, makes the worktree, starts the script as a child process, and answers its requests one at a time. The script says *what comes next*; the engine does it, records it and enforces the rules.

    start-build --lane feature
      engine: lock, build.created, setup ---- starts ----> python3 lane.py
        <-- {"call":"implement","op":"change","args":{...},"line":"feature.py:5"}
        checks limits, writes step.opened, runs the session, records step.result
        --> {"call":"implement","result":{...},"head":{"main":"3f2c.."}}
        <-- {"call":"finish","op":"finish",...}
      engine: checks the pass rule, writes the handoff and outcome.set, merges

- **State is the log.** The script process holds nothing that matters.
- **Resume is replay.** The script starts again from the top. A call with a recorded result gets it back at once; the first call without one runs for real.
- **The rule for authors:** plain Python between calls must give the same answers again. Commands, sessions, git and the network go through `lane`.
- **Four ways a call can go:** a rejection is a value; an agent that cannot do the work raises `Failed`; a broken environment stops the build; a script mistake stops the build.
- **Stopped is not ended.** `resume-build` continues a stopped build, with a corrected script if needed. An old answer is never reused silently after an edit.
- **Each lane decides about review.** `finish()` without a review of the final commit is refused with the fix; a lane without review says `finish(review=False)`, and the outcome shows `review: none`. No profile key turns review on or off.
- **Repositories write their own lanes:** `.lanefactory/lanes/<name>.py` at the base commit, chosen with `--lane <name>`, wins over a built-in of the same name.
- **The built-in lanes are ordinary lanes** and take the path of any other. The profile keeps facts about the repository: tests, models, reviewers, merge policy, session limit.

Why the engine drives: it owns the lock, signals, process groups and merge in one process, and resume needs a parent that can restart the script. Why Python: agents write it well, people can read it, and it needs no new crate. The price is `python3`, 3.9 or later, on the machine, even for `direct`.

## 3. The public API (version 1)

`docs/using.md` section 3 has the calls with their arguments and results, `src/python/lanefactory.py` their code. Here is what a change of them has to keep.

**Values, no call:** `lane.goal`, `lane.args`, `lane.base`, `lane.head`, `lane.review_first`. Base and head are **snapshots**, maps from repository to commit as in the log; `str()` gives the commit while there is one repository. `review_first` (D92) is the same in every run of a build. `accepted` and `feature` follow it; a lane that does not read it keeps its own order.

**Calls:** `design`, `author`, `change`, `check`, `review`, `run`, `reset`, and the endings `finish`, `done`, `fail`. The label comes first and names the call; it has a default where one name is usual. Everything else is given by keyword, except the command of `run` and the text or snapshot that is all a `reset`, `done` or `fail` takes. `with lane.scope(name):` prefixes the labels inside it.

- `by` names a class of the profile, never a model. `review` has no `by`: it uses all reviewers.
- `change` is `unchanged` when the agent says that nothing needs to change, or when it disputes every blocking finding of a review with an answer. It must say so; just not committing is refused.
- A `check` does not run again at a commit that already passed.
- The next review with the same label and scope after a rejection sees that round's findings and the change since. Another label or scope is a fresh look.
- The `prompt` of a review says what it is to judge; without one it judges the whole goal. `accepted` gives its prompt to the reviews too: in a lane that works in parts they would otherwise judge the whole goal and block what later parts are to do. So such a lane ends with `accepted(lane, change_first=False)`, not with a bare `review`, whose rejection nobody would repair.
- A `schema` has a root of `type` `object`, since `data` of the `result` tool is one, and stays small, since the brief has it uncut. A result that does not fit is refused while the agent can still correct it. All this goes through the `data` field the tool already has, so neither its own schema nor the cached prefix changes.
- `data` of a `change` is there only with a `schema`: what a session puts there unasked is not given to the script.
- A design among the `inputs` is the brief's `# Design`; every other input is cut at a limit, with a pointer to the whole. `prompt` is never cut.
- A judge of attempts should name an attempt, not a commit: a name is easier to get right, and the script has the commits.
- A lane name has letters, digits, `_` and `-`; a value of `--lane` that ends in `.py` is a file.
- `lane.args` belong to the build: a resume and a corrected script get the same ones.

**`run`** starts a command in the worktree, with the environment of the profile's tests. A non-zero exit and a timeout are values; a command that cannot be started stops the build. Without `commit` it may leave no trace: new files are saved under a ref and removed, since a file left behind would reach the tests of a commit that does not have it, and a changed tracked file stops the build after exit 0. After a failure anything may be left; it is saved and taken back. Only the engine commits and moves the branch.

*How often it runs.* For effects outside the repository **at least once**: a crash after the command but before its receipt runs it again, with the same `LANEFACTORY_RUN_ID`, which is the key for such effects. The repository changes **exactly once**: each try starts at the clean recorded head, after a resume has stopped what an earlier try left running, and a receipt, stored before the branch moves, ends the time in which the command runs again.

**`reset`** goes to the base or to a head of the kept history. A commit that only a saved ref holds, or that only a dropped call had, is no target.

**What goes wrong, and what happens**

| Case | Result |
|:-|:-|
| A check or review rejects; a command exits non-zero | a value |
| The agent reports that it cannot do the work; `accepted` runs out of tries or finds nothing changed | raises `Failed`. Uncaught, the build ends `fail`, exit 1. A lane over many parts may catch it |
| The environment broke: a test command is missing, killed or timed out, a runtime does not start, a brief is over its cap | the build stops, exit 1, and does not raise `Failed`, so a lane that catches that cannot throw work away. A plain resume tries the call again |
| The agent has a question | the build is `blocked`, exit 3; the answer goes into that call's next attempt |
| A script error, a replay mismatch, a refused `finish` or `done` | the build stops, exit 1, with call, line and the command to continue |
| Usage limit; step timeout; session limit | ends `limit`, exit 4; continues with `resume-build`, for the session limit with `--max-sessions N` |
| Session without a result; Ctrl-C | section 4 |

**One helper,** `accepted`, is built of public calls only (`src/python/lanefactory.py`): change, check and review, repaired until both accept. Only a rejecting review counts as a round. `change_first=False` judges what is there and repairs only if needed.

**Not in version 1.** Each can come later as an optional argument, a new call or an optional log field with a default, so old scripts and logs stay valid:

| Left out | Meanwhile |
|:-|:-|
| A limit set by the script | the profile's `max_sessions` (default 12) and `--max-sessions N` on start and resume |
| `check(only=)` | `run` for a quick look |
| `review(since=)` | name the start commit in the prompt and review everything at the end. It costs some tokens |
| `review(by=)`, a prompt per reviewer | both reviewers get the same prompt. A real loss for a security lane that wants two different instructions |
| `author(role=)`, new class names | `design` is its own call; three attempts by three different models need new class names |
| A dry run with injected rejections | the all-`ok` run and the static check of names |
| Passing on a docs-only test set | the full tests need no tokens |

Rejected: author-written keys for every call, overlaying files, votes among reviewers. `ask`, `at=` and a snapshot as an input were taken out because nothing needed them (D95).

## 4. State, log and replay

**Call ids.** Scope path plus label, plus `#n` from the second use on: `implement`, `implement#2`, `billing/verify`. The helper computes them, so the same program gives the same ids. A single global counter would break later parallel branches: when two of them come in another order it gives false mismatches, scoped ids do not. The log has the label with its scope as `block`, and `use` (the `#n`) and `try` beside it. `setup`, `final-check` and `record` are labels of the engine's own steps, refused in a script.

**One record per call.** The host writes no records in a build: a finished call has its `step.result` and nothing else, so nothing has to be kept in step with the log. What the script is told is a pure projection of the log, the same the first time and in every replay (`docs/model.md`, "A script's records are a view of the log"). A result is read back from its record before the script gets it, also the first time, so that a replay gives the same digits of a number.

**Where a result lives.** Small fields are in the event. `output`, `errors`, `data` and notes are always files, however small, with their SHA-256 in the event; `files` is computed from the two recorded commits. A replay compares the hashes, and a missing or different file stops the build. The log therefore stays small, though the driver reads all of it every turn.

**The frozen copy.** A build runs its own copy of the lane's folder and of the helper, and `lane_hash` is the hash of both. An edit in the repository does nothing until the user gives it to the build.

**Replay rules**
1. Finished calls must be asked for in the recorded order, with the same id, operation and argument hash. A new call is accepted only after all of them. An uncaught `Failed` or an ending before the last finished call is a mismatch too.
2. Any difference stops the build before new work and names the call and the arguments that differ. With an unchanged script this means that the script is not repeatable, for example because of a clock.
3. A call that was opened but has no result runs again, with the arguments the script gives now. If the script asks for another call instead, one with another label or operation, the open one is dropped: the history no longer shows it and its `#n` is free again, while `attempt` goes on counting. A `reset` whose `head.set` is in the log cannot be dropped so: the head has moved and the script does not know it.
4. The engine brings branch and worktree to the log's head only after it knows the next call. The same session call asked for again finds the worktree as it is, and its brief tells of the earlier work. In every other case, also for a check asked for again, leftovers are saved under a ref, then removed. An ending the engine reads from the log (a question, a limit) leaves the work for the call that goes on after it.
5. The helper catches the common mistakes (section 7).

**Endings of the script.** `finish`, `done` and `fail` have no event of their own: the answer to one is admitted as the `ending` of the `step.opened` of the record step, before the handoff is written. After that the script is not asked again, also not after a crash. A refused one is an error without an outcome and leaves the call open, so a corrected script may ask for something else there.

**Correcting a script during a build** (`docs/m2-contract.md` section 14, "Corrections"):
- `--script FILE.py` uses the new version. An edited argument on a finished call stops the build at that call (rule 2).
- `--from CALL` drops that call and everything after it, moves head back and continues there. It works with or without `--script`, also after `fail` or `limit`, not after `pass`, `done` or `cancelled`. Spent sessions stay counted.
- `--keep-changed` accepts the old results of finished calls whose arguments changed. A lane over many parts needs it: its recipe is an input of every part, so a better recipe at part 14 of 30 would otherwise redo parts 1 to 13. Each kept result is remembered with the hash of the new arguments and the hash and file of the script: a plain resume needs no option, any other change stops again.

Inserting a call before finished work means `--from` there, and the later work is dropped. That is the price of rule 1. One event, `corrected`, stands for the new version, the rewind and the option: a crash cannot leave one without the other. Step numbers, which name folders and saved refs, are never used again, so calls can be counted anew after a rewind without two steps meeting in a folder. `reset` moves head and drops no call; it has its own event, `head.set`.

**Endings without a result**

| Ending | Costs a session | What happens |
|:-|:-|:-|
| Recognised usage limit | yes | ends `limit`, no other session is started; plain resume |
| No result | yes | one immediate retry, then the build stops, exit 1; plain resume. The sixth at the same call ends the build `limit`, and only `--from` continues |
| Step timeout | yes | ends `limit`; plain resume. Counts among the six |
| Ctrl-C, crash | yes | plain resume. Does not count among the six, because it says nothing about the session |
| A runtime that cannot be started | no | the build stops; plain resume. Not among the six |

The six are counted per call: one that was dropped starts anew. The session limit comes first. It counts every step that started a session, also one that ended with a question; two reviewers count as one, a check and a `run` not at all. A resume gives no credit: `--max-sessions` raises the limit. A usage limit that is not recognised counts as "no result".

**Compatibility.** Within API version 1 only optional arguments, calls and result fields are added. An argument left at its default is not sent, so a later optional one keeps old hashes. For the log D72 applies.

**Builds of an older version.** A `build.created` without `script` ran a lane that was no script. It can be shown and nothing else, and no new one is made. The fold has one set of rules and applies it to those logs too. `resume-build` and `cancel-build` refuse such a build before they take the driver lock, since taking it would create `driver.lock` where there is none: "nothing written" includes that file.

**Walk-through: `feature`**
1. `design`, `implement`, `verify` are recorded and `review` rejected. `implement#2` has committed, and the machine dies before the result is recorded. The branch is one commit ahead of the log.
2. `resume-build` closes the step `driver-lost`. Four calls answer from the log. The script asks for `implement#2`, the open call, so the worktree stays as it is. A new session finds the commit and may return it, since it descends from the recorded head.
3. The account's usage limit is reached. The build ends `limit`, and after the reset a plain `resume-build` continues with `implement#2`.

## 5. Guarantees and where the engine enforces them

| Guarantee | How | Where |
|:-|:-|:-|
| A pass needs all profile tests passed at exactly the final commit | `finish` looks for a passed check of that commit anywhere in the build. If there is none, the engine runs one; if that rejects, the build ends `fail`. The rule looks at the commit and not at the order of the calls, so it is the same for tests before the review and after it (D92); so is the next one | `src/rules.rs`, `src/fold.rs` |
| A pass has a review unless the lane says otherwise | `finish()` needs a review at the final commit, and the newest review of *each* label at it must be `ok`. Without one it is refused with a message that names the fix. With `review=False` the outcome, the handoff and `show-build` say `review: none`. A newest review that rejected the final commit always refuses, also with `review=False`. Reviews of other commits do not count, for or against. There is no profile or machine key for this | `src/rules.rs`, `src/fold.rs` |
| All reviewers took part | version 1 has no way to use fewer. If `review(by=)` comes, the outcome must say "partial" | `src/reviewers.rs` |
| `done` hides nothing | refused when head is not the base commit. Exit 0; **exit 5** when the newest check or a review of that commit rejected | `src/rules.rs`, `src/fold.rs`; the exit code in `src/report.rs` |
| An empty change does not pass | `finish` and `review` with head at base are refused | `src/rules.rs`, `src/fold.rs`; the `review` call: `src/scriptchooser.rs` |
| Spending is bounded | the session limit; the step time limit; six endings without a result; 500 calls per build; 10 minutes without a request from the script | `src/rules.rs`, `src/session.rs`, `src/scripthost.rs` |
| Only the engine moves the branch and merges | `reset` takes only recorded heads; a command that commits or moves the branch stops the build; the merge takes the passed commit | `src/rules.rs`, `src/command.rs`, `src/merge.rs` |
| Results are valid | commit checks, reviewers changed nothing, both reviews joined, disputes answered | `src/mcp.rs`, `src/fold.rs` |
| One open step, one driver, whole log lines | | `src/reducer.rs`, `src/lock.rs`, `src/log.rs` |

- **The engine's own check** is a step with the label `final-check`. The history does not show it, so a script that runs again from the top is not told of a call it never made. After a correction only one that rejected or failed is made again; one that passed counts as any passed check of the final commit.
- **Checks and reviews are of a commit.** So a `reset` needs no rule of its own for them. The reports do have one: they speak of the head's reviews and checks, since the newest may be those of an attempt that lost.
- **A repeated check** names the commit that was tested in `evidence`, apart from the head. That the two are the same is one guard, `reducer::close_repeated_check`.
- **An `author` that leaves a trace after its result** stops the build although the result is good: what a session leaves without saying so is for the user to see. The resume keeps it under a ref and does not ask the session again.
- **What a review session leaves after its result** is kept under a ref, and the build goes on at the reviewed commit. The recheck before a pass (`Driver::recheck_after_review`) is still needed: when the record step of an admitted ending is run again, the script is not asked and nothing is put back, so a changed worktree has to stop the build there.
- **There is no rule "a check after every change" or "a review only after a check".** Both would block sound lanes (a test that must fail first; a review of a red branch), and the pass rule protects the result.
- **Tests after a rebase** are off by default, on purpose: when the target moved, the merge rebases and merges a tree that was not tested as a whole (D53, D54), and an approval given before it covers another commit. A profile with `merge_tests = true` has the full tests run on the rebased commit first (D90, D91); a lane whose approval must hold for what is merged ends with `finish(merge=False)`.

The built-in `direct` and `skeleton` end with `finish(review=False)` after passed tests; `feature` has a review by the profile's reviewers. Reviewers of the profile, or the machine's defaults (D76), apply to every lane that calls `review`.

**Which lane calls `review`** is decided from the text of the lane's folder (`script::FrozenScript::may_review`). A dry run cannot say it: it takes one way through the script. So a lane that has the word and never comes to it freezes reviewers it does not use.

**Definitions** are made in setup for every class with a model, whatever the lane calls, since a resumed driver could not make them. With them come their runtimes: a build whose profile puts `scout` on Codex needs `codex`. A profile that is to do without Claude Code names a runtime for all four classes; with two `[[reviewers]]`, which exclude `[classes.reviewer]`, for the other three and both reviewers.

## 6. Dry run, `check-lane` and `show-build`

`start-build` refuses a lane with a syntax error, without `main`, or that uses an unknown `lane.` name or keyword anywhere in the file, also on paths that rarely run. The parameter of `main` must be called `lane`, because the check looks for that name; modules beside the lane are not checked.

Then it runs the script once against a fake engine with everything `ok`, and once more as a replay. A problem there is only a **warning**: a script that depends on a real result can fail on a made-up one. A `finish()` reached without a review shows up here as the refusal with its fix. For a built-in lane this run is left out; the tests make it.

`lanefactory check-lane NAME|FILE.py` does the same without a build and prints the calls. A name is looked up as `--lane` does, so a repository lane is checked before its first build. `lane.goal` is empty, `--arg` gives `lane.args`, `lane.review_first` is false, prints of the lane go to stderr, and the run stops after 30 s without a request. Only here, and in the tests, the host keeps records of its own (`Records` in `src/replay.rs`) and asks an `Engine`. That engine gets the finished records with each call and keeps nothing in memory that `finish` needs, so its answer holds after a resume too.

`show-build` reads only the log: the past is exact, and the future cannot be shown. A stopped build shows the reason and the command that continues it (`docs/m2-contract.md` section 14, "Shown").

## 7. The protocol and the helper

The runner and the helper are embedded in the binary; a build has its copy, a check a private temporary folder. One JSON object per line, strictly alternating, a line of the script at most 4 MiB:

| From | Line |
|:-|:-|
| host, first | `{"api":1,"goal","args","base","head","review_first"}`; an older helper ignores a key it does not know |
| script, first | `{"hello":1,"python":"3.12.3"}` |
| script, per call | `{"call","op","args","line"}` |
| host, per call | `{"call","result":{..},"head"}`, or `{"call","failed":"reason","head"}`, or `{"call","stop":"reason"}`: the answer to an ending call and to every stop |
| script, last | `{"error":{"type","message","file","line","traceback"}}`, or `{"failed":"reason","file","line"}` for an uncaught `Failed`, or `{"returned":true}` |

**Arguments on the wire.** The hash is the SHA-256 of the arguments as JSON with sorted keys and no white space. An input that is a result is `{"result":"<call id>"}`, a text `{"text"}`, a `Path` `{"file","sha256"}`: each form has its own tag.

| Subject | Rule |
|:-|:-|
| Exceptions | besides `Failed` the helper has `LaneError`, a mistake in the script, and `Stopped`, which ends the script when the engine stops the run. `Stopped` is no `Exception`, so `except Exception` does not catch it |
| Labels and scope names | letters, digits, `.`, `_` and `-`, starting with a letter or digit. `reset`, `finish`, `done` and `fail` are their own labels |
| `Path` inputs | must lie in the script's folder; a relative one starts there |
| Arguments | plain JSON values; a set is refused, since it has no order |
| Guards | starting a process, connecting or binding a socket, opening a file for writing are script errors. Deleting or renaming a file is not caught |
| Repeatability | the hash seed is fixed, and of the environment the script has only `PATH`, `HOME` and `LANG` |
| Import path | the script's folder comes after everything else, installed packages included: a `bisect.py` beside a lane shadows nothing, and an installed package wins over a file beside the lane |
| `print` | goes to a log file of the build, not into the protocol |

## 8. Alternatives that were rejected

Three writers made the same lanes for A and B, each on their own.

- **A. The script is replayed (chosen).** Loops, function calls and custom logic between two calls stay ordinary code. All three writers found it easier to read, and shorter. Its risk was a silent old answer after an edit; replay rule 2 removes it.
- **B. `next(state)`, the state saved with each step.** It came closest: the state is open, there is no replay rule, and an edited script only has to fit the saved state. But loops become phase names, indexes and saved fields, and all three writers made mistakes with hand-made call names that the engine could not see. A `next(state)` loop inside a lane gains nothing, because it is still replayed; a real B needs one more log field and its own resume rule.
- **C. The script calls the CLI.** The script then has the lock, the signals and the lifetime. After a crash nobody restarts it, and it still needs A or B to know where it was.
- **D. An embedded language** (Starlark, Rhai, Lua) could forbid clocks and files and keep one static binary, but needs a crate and is read by fewer people. The protocol is plain JSON lines, so another host can come later.
- **E. Lanes as data,** generated or with a routing hook: each need (a list, a condition, a way back) becomes another key.
- **F. An agent chooses each step at run time:** flexible, but it pays tokens for routing, is not repeatable, and leaves nothing to read.
- **G. A verified graph** proves routes before the start, but the author writes every binding and guard in JSON.

## 9. Trade-offs: what is lost

1. **No proof before the start.** A fault on a rare path shows only when it is reached. The name check and a corrected script soften this.
2. **No fixed picture of the future** in `show-build`.
3. **A discipline for authors:** plain code must be repeatable. The guards catch the usual slips, not all; a changing value that only affects an `if` shows only when the calls differ.
4. **Python is a requirement** of a tool that ships as one static binary, also for the built-in lanes.
5. **More freedom to be wasteful.** The engine prevents a false pass and unbounded spending, not a poor lane.
6. **A test that hangs because of the change stops the build** instead of going back to the agent, since a timeout counts as a broken environment. The user continues with `--from implement#n` and a better prompt.
7. **`fail` is not final.** `--from` and `--script` can reopen it; callers that treat exit 1 as the end must know.
8. **An unreviewed pass is one keyword away.** `finish(review=False)` is visible in the script and in the outcome, but no repository or machine setting can forbid it.
9. **A repository lane can shadow a built-in** of the same name, so `--lane feature` can mean different things in two repositories. `start-build` names the file it uses.
10. **A rebased merge is not tested** unless the profile sets `merge_tests = true` (section 5).

## 10. Decisions that are hard to reverse

1. **What a call id means**, and that all events key on it.
2. **Replay as the resume rule**, and that a difference stops.
3. **Rejection as value, the agent's failure as exception, a broken environment as stop.** Changing this later silently changes every `except Failed`.
4. **`lane` as an argument, snapshots as maps.** They keep parallel branches and several repositories open: later `lane.parallel({name: function})` and `run(repo=)`. A check always covers the whole snapshot.
5. **`run` at least once,** with one run id for all tries, and its change of the repository exactly once.
6. **Python for the built-in lanes.**
7. **Review decided in the lane:** `finish()` refuses without a review unless `review=False`, with no profile key; the outcome `done`, exit 5, and "stopped without an outcome".
8. **Lane lookup by name:** `.lanefactory/lanes/<name>.py` at the base commit first, then the built-in.

Easy to change: numeric limits, `accepted`, the dry run, `show-build`, the guards.

## 11. Where the code and the tests are

| Part | Code | Tests |
|:-|:-|:-|
| Built-in lanes; a lane by name; the frozen copy and its versions | `src/lanes/`, `src/script.rs`, `src/repo.rs` | `tests/e2e_start.rs`, `tests/e2e_repo_lane.rs` |
| The helper, the runner, the name check | `src/python/` | `tests/lane_scripts.rs`, `tests/check_lane.rs` |
| The process, the protocol, the time limits | `src/scripthost.rs` | `tests/lane_scripts.rs` |
| The replay rules, pure; the fake engine; `check-lane` | `src/replay.rs`, `src/fakeengine.rs`, `src/checklane.rs` | `tests/lane_scripts.rs` (stopped at four points of every call and resumed), `tests/check_lane.rs` |
| The script as the chooser of a build; the log as its records | `src/scriptchooser.rs`, `src/chooser.rs`, `src/history.rs` | `tests/e2e_script.rs`, `tests/e2e_lane_calls.rs` |
| The engine's rules and the admission of a call or an ending | `src/rules.rs`, `src/reducer.rs`, `src/fold.rs` | `tests/e2e_rules.rs`; `tests/script_routes.rs` holds the routes of generated builds against `tests/fixtures/script-routes.txt` |
| `prompt`, `inputs`, `data` and a command in the brief | `src/brief.rs`, `src/brief_sources.rs`, `src/schema.rs` | `tests/briefs.rs`, `tests/e2e_author.rs` |
| `author` and its data | `src/mcp.rs`, `src/work.rs` | `tests/e2e_author.rs` |
| `run`: run id, receipt, processes | `src/command.rs`, `src/gate.rs` | `tests/e2e_run.rs`, `tests/run_crash.rs` |
| The way back to the head, saved work, `reset` | `src/restore.rs`, `src/driver.rs` | `tests/e2e_reset.rs`, `tests/reset_crash.rs` |
| Corrections | `src/reducer.rs`, `src/driver.rs`, `src/builds.rs` | `tests/e2e_correct.rs`, `tests/correct_crash.rs` |
| `show-build` and the handoff | `src/report.rs`, `src/record.rs` | `tests/e2e_show_cancel.rs` |
| A build that ran no script | `src/builds.rs`, `src/cancel.rs`, `src/report.rs` | `tests/e2e_v1_log.rs`, on `tests/fixtures/v4-feature/` |
| Lanes killed at every event of their log | | `tests/script_crash.rs`, on the built-in lanes and `tests/fixtures/lanes/` |
| Lanes to copy | `examples/lanes/` | `tests/example_lanes.rs` |

## 12. Open questions, and what was not checked

1. **Should a review be able to send the work back to design?** It needs one optional field on a finding (`about: design`) and a few lines in `feature.py`.
2. **Should a build wait for a usage limit to reset and continue alone?** The reset time is known when the runtime reports it.
3. **A lane that only reviews a branch** needs a start whose head is that branch's commit and whose base is the merge base (`--source BRANCH`). The build must have its own branch there, because a review session requires one.
4. **`show-build`** has no total time and no hint of what comes next.
5. **`max_sessions` in the machine's configuration** does not exist; the profile and `--max-sessions` set it.
6. **Not checked:** how the runtimes really end at a usage limit. The recognition is inferred, so it is narrow (`docs/m2-contract.md` section 13).
7. **Not checked:** Python versions other than 3.12. The helper's files parse as 3.9 syntax; no 3.9 interpreter ran them.
