---
description: The core model of lanefactory as the code has it now - the primitives and their modules, how they relate, how the next step is chosen, the event kinds of log version 4, the invariants with the place that enforces each, and how to extend the model
read_when: changing the core (lanes, calls, events, the fold, runtimes, gates, merge), or looking for the module that holds a concept
skip_when: you need exact field and command rules (docs/m2-contract.md, docs/m1-contract.md) or how to use the tool (docs/using.md)
lifecycle: living
---
# The core model as built

Only what the code does now; a change to the model changes this file. Reasons are in `decisions.md`, exact payloads and refusals in `m2-contract.md`.
Every build is driven by a lane script, a Python file resumed by replay (`lane-scripts.md`, D77): a built-in lane (D86), one of the repository by its name (D81), or a file (D80). A build that an older version ran with a TOML lane can be looked at and no more ("Builds of an older version" below). A script drives a build with the calls `design`, `author`, `change`, `check`, `review`, `run`, `reset`, `finish`, `done` and `fail`; it is corrected while it runs (D82), gets data and arguments (D83), runs commands of its own (D84), and goes back to an earlier commit (D85).

## Primitives

| Primitive | What it is | Module (`src/`) |
|:-|:-|:-|
| Build | One goal carried to a branch `lanefactory/<id>`; a folder under the state root with the log, the frozen goal, profile and lane, and the step folders | `driver.rs`, `layout.rs`, `builds.rs` |
| Repos, snapshot | The build's repositories (exactly one, named `main`) and a map from repository name to commit, the state of the work | `event.rs` (`RepoEntry`, `Snapshot`), `repo.rs` (Git) |
| Lane script | A Python file with `def main(lane)`: `.lanefactory/lanes/NAME.py` in the tree of the base commit, else the built-in `feature` (the default), `direct` or `skeleton`, or a file of the command line. The build freezes the file's folder and the helper under `script/`; setup makes the definitions of every class with a model and every reviewer, whatever the script will call | `script.rs` (`BUILTIN`), `lanes/*.py`, `checklane.rs` (name check and dry run), `scripthost.rs` (the process and the protocol), `replay.rs`, `python/` |
| Call | One use of a label: what it does (`op`, a `Work` of `work.rs`) and its arguments, kept in the step folder's `call.json`. Finished by a result `ok`, `rejected` or `failed` | `chooser.rs` (`Call`), `history.rs` (`PastCall`) |
| Step | One try of a call, opened with a token and closed by a result or an interruption; numbered by `use` (which call of the label, dropped ones not counted) and `try`, and by `attempt` over all steps of the label | `reducer.rs`, `driver.rs` |
| Session | One headless runtime process for a `design`, `author`, `change` or `review` step; it reads its brief and returns its result over MCP | `session.rs`, `launch.rs`, `brief.rs`, `brief_sources.rs`, `mcp.rs` |
| Reviewer | One of the two sessions of a review step whose profile has two `[[reviewers]]`, or, when the profile names no reviewer, whose machine config has two (frozen into the build's profile); they run at the same time on one commit, and the driver joins their reviews into the step's one result | `profile.rs`, `reviewers.rs` |
| Agent file | A Claude Code agent file of the base commit that a `[[reviewers]]` entry or `[classes.worker]` names by its path: its text goes into the brief of that session, its model, effort and tools into the launch. The build keeps a copy, and every session and resume uses that | `agentfile.rs` (the format), `profile.rs` (who uses it), `launch.rs` (`agent_of`), `driver.rs` (the copy) |
| Event | One line of the append-only `events.jsonl`: version, sequence number, time, kind, payload | `event.rs`, `log.rs` |
| Fold | What happened: the build's state, a pure function of the log alone | `fold.rs` |
| History | The calls in order, finished and unfinished, with arguments, result files, commits and tries, read from the fold and the step folders, every file compared with its SHA-256 in the log | `history.rs` |
| Rules | The engine's own rules over a chooser's answer: what a pass and a `done` need, how often a call may end without a result, and how many sessions a build may use | `rules.rs` (`settle`) |
| Chooser | Says what comes next from the history: a call, an ending or a stop. The lane script goes through `ScriptChooser`, which starts it once per driver | `chooser.rs`, `scriptchooser.rs` |
| Ending | How the build is to end, admitted with the record step and in the log from then on | `chooser.rs` (`Ending`), `event.rs` (`AdmittedEnding`) |
| Artifact | A product a step records: a file (path and SHA-256) or a kind tied to a snapshot; the fold keeps the newest of each kind | `event.rs`, `fold.rs` |
| Runtime adapter | What differs per coding-agent CLI (launch, stream, stop, preflight, login), chosen per model class | `runtime.rs`, `claude.rs`, `codex.rs`, `adapters/*.toml` |
| Gate | A command of the profile run with no model at a commit; one built, `tests`, with an entry per `[[tests]]`. An entry with evidence `selected` ran only some tests: it can reject a check, never pass one, and decides at most one check of a build (`Fold::selected_spent`) | `gate.rs`, `digest.rs` |
| Verdict | How a step with a result ended: `ok`, `rejected`, `failed`, `blocked` | `event.rs`; allowed ones per type in `fold.rs` |
| Outcome | How the build ended: `pass`, `done` (it changed nothing and wants no merge), `fail`, `blocked`, `limit`, `cancelled` | `event.rs`, `fold.rs` |
| Run | One execution of a command of a script (`lane.run`), a step without a session. Its run id is the same for every try after a crash or a stop, and new after `--from` or with other arguments; its folder `runs/<run id>/` has stdout, stderr, the process and the receipt | `command.rs`, `gate.rs` (`run_command`) |
| Saved work | What a dropped call, a command or a `reset` left beyond the logged head, commits and uncommitted files, kept under `refs/lanefactory/<build>/saved/` before branch and worktree go back | `restore.rs` |
| Merge | One best-effort attempt to put a passed build's commit on its target; it never changes the outcome | `merge.rs` |

`review` is the one type of step that assesses work in a session and returns a verdict. The files in `src/lanes/` say what the built-in lanes do.

## How they relate

    profile (classes, tests) + goal + lane script --frozen at creation--> build --has--> repos

      events.jsonl --fold--> what happened --with call.json, result files--> history
          ^                                                                     |
          |                                                script --> chooser <-'
          |                                                              |
          |                                               a call, an ending or a stop
          |                                                              |
          `--appends-- step (command, or sessions on a runtime) <--admitted by the reducer
                                 |
                                 `--> outcome --pass--> merge into the target

## How the next step is chosen

The driver (`driver.rs`, `turn`) reads the log, folds it and asks `reducer::next` where the build stands. With no step open, no ending admitted and no outcome set, it reads the history and asks the **chooser**, then passes the answer through `rules::settle` and has the result admitted: `reducer::open_call` opens a call, `reducer::admit_ending` the record step with its ending; a stop is an error (exit 1, no outcome). The order of the calls is the chooser's alone.

The chooser is the lane script: it is started once per driver, gets the recorded result of every finished call, and its first request without one is the answer (next section). How often a change is tried and a review may reject is written in the script; when it gives up it asks for the ending `fail` with its reason. The engine adds only its own rules.

**The engine's rules** (`rules.rs`), whatever a chooser asks for:

- **Pass.** Refused (an error, exit 1, no outcome) when `head` is the base commit, when the newest review of any label at `head` rejected it, and when no review judged `head` and the ending does not waive it (`review_policy` `none`). Without a passed check of `head`, from anywhere in the build, the engine makes its own, the step `final-check`; if that rejects or fails, the build ends `fail`. The history does not show this step, and a chooser cannot use its label.
- **Endings without a result.** One `no-result` is retried at once. The second in a row stops the build without an outcome (exit 1); a plain resume continues, and the row starts again. The sixth `no-result` or `timeout` of one call ends the build `limit` `no-result`. A usage limit, a stopped or lost driver and a runtime that did not start are not among the six. A standing `limit.hit` ends the build also when the chooser asks for a call or for another ending.
- **Done.** Refused when `head` is not the base commit.
- **Sessions.** A `design`, `author`, `change` or `review` asked for when the build has used `max_sessions` sessions is not opened; the build ends `limit` `sessions` at that call. The limit is in `build.created`, a later one in `reopened`.
- An ending the chooser asks for comes first.

Then, without the chooser:

1. The record step writes the handoff and closes; `reducer::set_outcome` appends `outcome.set` with the admitted ending. A record step that did not close runs again. On a `pass` of a build created with `merge`, unless its ending turns the merge off, the same driver then tries the merge once; when the target moved, it rebases the branch and, only in a build created with `merge_tests`, runs the full tests on the rebased commit before it touches the target. `cancel-build` sets `cancelled` without the record step.
2. `reopened` (`resume-build`): an answer, or a retry after a time or usage limit, takes the ending back and goes on at the call that asked or ran out; any other retry changes nothing, and names the unfinished call, else the newest finished one (`history::continues_at`). A build that ended `limit` `sessions` goes on only with a higher limit, one that ended `limit` `no-result` only from an earlier call or that one anew (`--from`).

Looking at a build (`builds::load`: `show-build`, and the MCP server through `log.rs`) reads the log only. `cancel-build` closes it from the log alone too; `resume-build` also compares the build's copy of its script with the log (`builds::load_to_continue`).

**Builds of an older version.** A `build.created` without `script` is the one trace of a TOML lane, which older versions ran. The fold has one set of rules and applies them to that log too. Only what shows a build asks whether the script is there: `report::steps`, which gives such a build `step:` lines, and `report::next_commands`, which names no command that would be refused. `resume-build` and `cancel-build` refuse it right after the log is read (`builds::load_to_change`), and `reducer::create` makes none.

## A script's records are a view of the log

`start-build` puts the Python script of its lane in the chooser's place (`scriptchooser.rs`, the host in `scripthost.rs`). The host keeps no records of its own: what `replay.rs` compares and answers from is made from the history by one pure function, `scriptchooser::project`. A finished call has exactly one record, its `step.result`.

| The script's records | Come from |
|:-|:-|
| A record | a call with the op `design`, `author`, `change`, `check`, `review`, `run` or `reset`, in the order of the log. `setup`, `final-check` and `record` are steps of the engine: they are never shown to the script, and it may not use their labels |
| Finished | the call's newest step has a `step.result` `ok`, `rejected` or `failed`. The unfinished call, whatever ended its tries, is the one open record at the end; a call dropped for another one is no record |
| `call` | the label, `#<use>` from the second use on. The label is the scope path and the label joined by `/` |
| `op` | the op of `step.opened` |
| arguments | the key `script` of the step's `call.json`: exactly what the script sent. The other keys are what the engine made of them (`CallArgs`). A replay compares id, op and the SHA-256 of the canonical JSON under `script`; `args_sha256` in the log is that of the whole file |
| `line` | `line` of the newest `step.opened` (`file:line` in the lane's folder); it is shown, never compared |
| `verdict` | of the `step.result`. `failed` goes out as the exception `Failed` with the `reason` |
| `summary` | of a session: its detail's `summary`. Of a check: one line that says it passed or names the entry that decided; of a `run` how the command ended; of a `failed` call the `reason` |
| `head` | the snapshot after the step |
| `design`: `note` | the text of the step's note file, compared with its SHA-256 in the log |
| `change`: `commit`, `unchanged` | the snapshots before and after the step |
| `change`: `files` | `git diff --name-only` between the two |
| `author`: `data`; `change`: `data` | the step's `data.json`, compared with its SHA-256 in the log; null when the step has none: an author that gave no data, a change whose call has no `schema` |
| `check`: `ok`, `failures` | the verdict; `gate`, `index` and `result` of the entry of the step's `verify.recorded` that decided against it. Empty when the check passed, whatever its selected entries said |
| `review`: `ok`, `findings` | the verdict; the findings of the `step.result` |
| `run`: `ok`, `exit`, `timed_out` | the detail `run` of the `step.result`; `exit` is null when a signal ended the command |
| `run`: `output`, `errors`, `path` | the first 256 KiB of `runs/<run id>/stdout.txt`, the last 8 KiB of `stderr.txt` beside it, both compared with their SHA-256 in the log; `path` is that `stdout.txt` |
| `run`: `commit`, `files` | the snapshot after the step; `git diff --name-only` between those before and after it |
| `reset` | no fields; `head` is the target |

The first answer to a call and every replay of it go through this function, from the log and the hash-checked files, so they cannot differ. Nothing in it comes from the session or the driver that ran the step.

`finish`, `done`, `fail` and an uncaught `Failed` are no records: they become the ending of the record step, whose `call.json` keeps the request (`call`, `op`, and the arguments under `script`). With an ending in the log the script is not started again; a resume compares the files of the finished calls and finishes the record step.

How a script drives a build:

- **A request waits for its call.** The first request without a finished record is the chooser's answer, and stays it until its call is finished; the script is blocked meanwhile. A resumed build starts the script again from the top.
- **`prompt` and `inputs` reach the brief alone.** They are resolved when the brief is made (`brief_sources::given`), from the history and the frozen copy, whose files are compared with the SHA-256 in the arguments. The start of a session is the same for every lane.
- **What a review is to judge** is the call's `prompt`, after a fixed lead-in of its brief; without one it is the whole goal.
- **A session may return data.** The `schema` of the call is in the brief and in `call.json`. The server that accepts the result reads it from there (`schema.rs`), refuses data that does not fit, and writes the data of an `author`, and of a `change` with a `schema`, to `data.json` before the event that names it. The tool's own schema stays as it is.
- **`by` is the class of the call**, in `call.json` under `class`; the script names no model.
- **The arguments of the script** (`lane.args`) are in `build.created` and go into the first line of every run.
- **A change may end `unchanged`**, at its start commit, when the session says so in `data.unchanged`.
- **Git is touched only when the next call is known.** The unfinished `design`, `author`, `change` or `review` asked for again finds branch and worktree as they are. Anything else, a check or an ending too, first brings them back to the logged head, with the leftovers saved. An ending the engine reads from the log (a question, a limit) leaves them alone.
- **A check of a commit that passed before runs nothing.** Its `step.result` names the check that ran in `evidence`; tests that could not run to their end (`spawn`, `signal`, `timeout`) are no result but the interruption `could-not-run`.
- **A command changes the branch through its receipt.** `run` starts at the logged head with a clean worktree. What it changed becomes one commit of the engine, or goes under refs. `receipt.json` says which, and is on storage before the branch moves; before either, what the command left running, also outside its process group, is stopped (`quiesce`), so it cannot write into the next call. A driver that finds one for the same run id completes the call from it, and one that finds none first stops what the command left running, puts everything back and runs the command again (`command.rs`). Its result is no evidence for a pass.
- **A reset moves head and drops no call.** The target is a recorded head: the base, or the head before or after a step of the kept history (`Fold::recorded_head`). The head it leaves is first put under a ref, then `head.set` moves the head in the log, then branch and worktree follow. After a crash the call is asked for again and either starts anew or finds the head there. A script that asks for something else after `head.set` is refused, since it takes another commit for head (`rules::settle`).
- **Checks and reviews are of a commit, not of a moment.** `Fold::checks` and `Fold::reviews` hold the newest verdict per commit and label, and everything that decides reads them at the head. So a reset needs no rule of its own for them, and a rewind (`back`), which derives them again from the kept steps, leaves nothing of the dropped ones at a commit that is reached again.
- **A stop is no ending.** `script.stopped`, `driver.released` `error`, exit 1, no outcome; a plain `resume-build` goes on, also with a setup that did not finish. The environment file and the runtimes are looked at again only before a step that needs them.
- **A correction is one event.** `corrected` brings a new version of the script (`script-<n>/`), a rewind (`back`), the waiver for changed arguments, or several of them. Before it only a folder and refs are added, which nothing reads; after it any driver finishes it, with the answer and the session limit given with it, which the event holds. The first step opened after it ends both the rewind and the waiver.
- **The log keeps what a rewind drops; the kept history does not.** The fold marks the steps (`StepFact.dropped`) and derives head, checks, reviews and artifacts again from the others. `Fold::kept_steps`, `History` and `history::kept_events` are what decides and informs. Numbers of steps and attempts, and the count of sessions, go on over the dropped ones.

## Event kinds

Log version 4 (`event.rs`, `KINDS`). Every line has exactly `v`, `seq`, `ts`, `kind` and `data`.

| Kind | Says |
|:-|:-|
| `build.created` | id, lane and `lane_hash`, `repos`, goal hash, `tool` (the lanefactory that created the build: its version and commit), whether to merge, `merge_tests` (whether a rebased commit is tested first), the review brief; `script` (its file in the build folder, the API version), with the file's name as lane, or `feature`, `direct` or `skeleton` for a built-in, and the hash of the frozen copy as `lane_hash`; `max_sessions` and `args`; with agent files `agents`: path, SHA-256 and what was left out of each |
| `driver.started`, `driver.released` | which process drives the build, with `tool` when its lanefactory is another one than `build.created` names; why it stopped |
| `script.started` | the script runs: API version, hash of the copy, Python version |
| `script.stopped` | the build stopped without an ending: reason, call and line when known, message |
| `step.opened` | label (`block`), op, attempt, use, try, the SHA-256 of the arguments, token, step folder, the rejection it repairs; on the record step the ending, with the `merge`, `report` and `summary` the script gave; the call's `line` |
| `session.started` | process, definition, prefix hash, runtime, model, effort; the reviewer, in a step with two; the agent file whose text it got |
| `review.recorded` | in a step with two reviewers, one reviewer's accepted review: reviewer, snapshot, verdict, summary, findings, path and SHA-256 of its `result.json`; the step stays open |
| `usage` | token counts of one message (Codex: of one turn) |
| `verify.recorded` | the gate entries of a check at a snapshot |
| `step.result` | verdict, artifacts, the SHA-256 of each result file and the detail of the op's work; of a check that ran nothing the `evidence`: label, attempt and commit of the check that did |
| `step.interrupted` | why a step closed without a result |
| `limit.hit` | `sessions`, `time`, `usage` or `no-result` (`rounds` only in a log of an older version), and the block; for `usage` the runtime, the CLI's message and the reset time when known |
| `outcome.set` | outcome, where it came from, verify level, review status, snapshot |
| `reopened` | `answer` or `retry`, and the label to continue at; a new `max_sessions` |
| `corrected` | the build was corrected: the new version of its script, the rewind, `keep_changed`, and the answer and session limit of the `reopened` that follows |
| `head.set` | the open `reset` step moved the head: `to`, `was`, and the refs that keep what it left |
| `refs.saved` | refs with work that were written after the `corrected` or the `head.set` that moved the head: the number of steps opened, and the refs no event named before |
| `call.kept` | a finished call keeps its result for other arguments: call, step, their hash, the version of the script |
| `merge.started`, `merge.prepared`, `merge.ended` | the attempt, the merge commit before it is published, the end, with `tool` when another lanefactory than `build.created` names ended an attempt that a dead driver left open |
| `merge.tested`, `merge.moved` | with `merge_tests`: the full tests on a rebased commit, or the commit whose passed tree it has; the target moved during them |

## Invariants

The guards in `reducer.rs` refuse an operation before it is written; the fold treats a line that breaks the same rule as corruption.

Tightening a `*_problem` function of `fold.rs` can make existing builds unreadable: their logs may hold what it now refuses. A new restriction belongs in the reducer or in `rules.rs`, or behind a flag recorded in the log, as `merge_prepared_problem` asks for a test only in a build created with `merge_tests`.

| Invariant | Enforced in |
|:-|:-|
| One writer at a time; whole lines only, in sequence, synced before anyone acts on them | `log.rs` (`flock` on the log for read, guard and write) |
| One driver per build | `lock.rs` (`driver.lock`, held for the driver's life) |
| The lane never changes during a build | `builds.rs` (`load_to_continue`: `lane_hash`, or the hash in the newest `corrected`, against the frozen folder and helper) |
| What a chooser is told has not changed since it was recorded | `history.rs` (`compare`: `call.json` and result files against the log; the files of the unfinished call count once it is asked for again) |
| A script gets the same answer to a call in every run, or the build stops | `scriptchooser.rs` (`project`), `replay.rs` (`decide`) |
| A change repairs only a check or review that rejected; a `run` may have ended in any way | `scriptchooser.rs` (`repaired`); not the fold, because logs written before the rule hold such steps |
| A check without a run rests on a check that ran and passed at exactly the head | `reducer.rs` (`close_repeated_check`), `fold.rs` (`evidence_problem`) |
| A command of a script changes the repository once, whatever crashes; only the engine commits what it changed and moves the branch | `command.rs` (`settle`, `complete`: the receipt first, then the branch, from the start commit only; `quiesce` and `stop_leftovers`: no process of a command writes into the next call or try) |
| Only an open `reset` step and a `corrected` take the head back, only to a recorded one, and never before a ref keeps the head they leave | `rules.rs` (`reset_target`), `reducer.rs` (`set_head`), `fold.rs` (`head_set_problem`, `corrected_problem`), `driver.rs` (`run_reset`, `before_corrected`) |
| No work beyond the logged head is thrown away | `restore.rs` (refs first, only ever added; worktree and index apart), `driver.rs` (`go_back`) |
| A build cannot change its own reviewer: an agent file is the base commit's in every session | `driver.rs` (`prepare` reads it from the commit, `claim` copies it, `resume_prepare` compares the copy with the log) |
| A step folder is one step's for good | `layout.rs` (`step_dir`: the ordinal comes first, then the label with every character but letters, digits, `-` and `_` as `_`) |
| A script uses only calls and arguments that are built | `checklane.rs` (at the start; the built-in lanes in the tests), `scriptchooser.rs` (`BUILT`, when it asks) |
| One open step; no call after an ending; use, try and attempt in sequence | `reducer.rs` (`open_call`, `admit_ending`), `fold.rs` (`opened_problem`) |
| One ending, in the log before the handoff, equal to the outcome | `reducer.rs` (`admit_ending`, `set_outcome`), `fold.rs` (`ending_problem`) |
| The session limit of a build | `rules.rs` (`settle_call`), `reducer.rs` (`reopen`) |
| `done` only at the base commit | `rules.rs` (`done_problem`), `reducer.rs` (`admit_ending`), `fold.rs` (`ending_problem`) |
| `prompt`, `inputs` and the lane change no launch file | `definition.rs`, `brief.rs`; `tests/e2e_lane_calls.rs` compares them with the goldens |
| A session's result closes only its own open step | `mcp.rs` (`served_step`), `reducer.rs` (`close_result`, token). The token: not the fold, because a `step.result` does not carry it |
| A step records exactly the products of its op that its verdict has | `fold.rs` (`artifacts_problem`), `work.rs` (`Work::outputs`), `event.rs` (`recorded_on`) |
| `pass` only with every gate entry passed at exactly `head` | `fold.rs` (`record_problem`, `passed_check`, `ending_problem`), `rules.rs` (`settle`), `reducer.rs` (`admit_ending`) |
| `pass` only of a change, with no label's newest review of `head` rejecting, and with a review of `head` or a waiver | `rules.rs` (`pass_problem`), `reducer.rs` (`admit_ending`), `fold.rs` (`ending_problem`) |
| At most two `no-result` in a row without a resume, and six endings without a result per call | `rules.rs` (`settle`), `reducer.rs` (`open_call`); not the fold, so that logs written before the rule load |
| A review is `rejected` exactly when a finding is blocking | `fold.rs` (`result_problem`) |
| A step with two reviewers ends `ok` only with an `ok` review of each, and `rejected` whenever one rejected; each reviewer gives one review per attempt, of the head | `fold.rs` (`joined_problem`, `review_problem`) |
| A change ends `ok` with a clean worktree and a new commit at the branch tip, or the same commit as an answered rebuttal or with `data.unchanged` | `mcp.rs` (`commit_checks`, `accept_result`) |
| A design, author or review step that ends `ok` left no Git-visible change (a design step: but its draft) | `mcp.rs` (`design_start_checks`, `author_checks`, `review_checks`), `driver.rs` (`recheck_after_author`, after every author session; `recheck_after_review`, before a pass) |
| Data a script gets fits the `schema` of its call, unless its result was kept with `--keep-changed` | `mcp.rs` (`wanted_data`), `scriptchooser.rs` (`perform`: a malformed schema opens no step) |
| A corrected build does not end `fail` for a `final-check` made before the correction: it is made again. One that passed still counts, as every passed check of the final commit | `rules.rs` (`settle_pass`), `fold.rs` (`corrected_after`) |
| A snapshot names exactly the build's repositories | `fold.rs` (`snapshot_problem`) |
| At most one merge attempt, only after `pass`, of the verified commit | `fold.rs` (`merge_started_problem`) |
| In a build created with `merge_tests`, a rebased commit is merged only after an `ok` `merge.tested` of exactly it, on the target tip it is merged onto; without it, as in every older log, no test record is asked for. The log can have one all the same; the outputs go by the record: tested with an `ok` one of the merged commit, else untested | `fold.rs` (`merge_prepared_problem`, `MergeState::merged_untested`) |

## How to extend it

Every change adds tests and updates `m2-contract.md`; the compiler finds the `match` arms, the rest is listed here.

- **A lane of a repository:** a Python file in its `.lanefactory/lanes/`, no code here (`using.md`, "Write your own lane").
- **A built-in lane:** a Python file in `src/lanes/` and its entry in `BUILTIN` (`script.rs`); its calls in `tests/check_lane.rs`, its kills in `tests/script_crash.rs`; `using.md`.
- **A chooser:** the driver holds a `ScriptChooser` and calls more of it than `next`: `needs_start`, `start`, `stopped`, `asked`, `parted` and `take_kept`. The trait `Chooser` has `next` alone and is the seam the tests use, as is `ScriptChooser::answer`, which takes one request without a script. So another chooser needs a change of the driver, but none of the fold or of the events.
- **A call or argument of scripts:** `BUILT` in `scriptchooser.rs` and in `python/lane_check.py`, the engine's call in `ScriptChooser::perform`, its made-up result in `fakeengine.rs`, its fields in `project` and in the table above.
- **An op:** a `Work` value with its `kind`, `runs_as` and `outputs` (`work.rs`); its detail in `ResultDetail` (`event.rs`); its arm in `Driver::run_call`. If it can end `blocked`, its question in `Fold::apply` (`fold.rs`).
- **An author role:** the same four, plus the role text in `src/texts/` and `role_text` (`texts.rs`), a `StepKind` with its ending (`brief.rs`), what its brief gets (`Sources::briefs`, `brief_sources.rs`) and an accept function called from `accept_result` (`mcp.rs`). It must ask for a question on `blocked` (`result_problem`, `fold.rs`).
- **An artifact kind:** its name in `Work::outputs` of the op (`work.rs`) and the `Artifact` entry in the producer's result. A kind tied to a snapshot also needs a line in `artifact_form`, one recorded on other verdicts than `ok` a line in `recorded_on` (`event.rs`). A reader takes it from `Fold::artifact`, or from the call's result in the history; it reaches a brief only through `brief_sources::given`.
- **A field of agent files:** its arm in `agentfile.rs` (`read`) and its row in `agent-files.md`, section 4.3; a field without an arm is left out and reported.
- **An event field:** within a version only an optional field with a serde default, written only when set, as `review_brief` in `BuildCreated`. A common field of `step.result` also goes into `StepResultCommon` and the key list of `StepResult::from_value`. Older binaries refuse a log that has the new field. The rule binds from the first release (D72).
- **A log version**, for any other change of shape: raise `LOG_VERSION`, keep `OLDEST_READABLE_VERSION`, add an arm to `Event::parse_line` (`event.rs`), and keep the old decoders. New lines get the new version, so a resumed build has both. Correct the "reads only" text in `log.rs`, and add a complete build of the new version beside `tests/fixtures/v4-feature/` with a test like `tests/golden_v4.rs`.
