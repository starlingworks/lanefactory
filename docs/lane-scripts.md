---
description: Accepted design, slices 2 to 5, 6a and 6b of 7 built (every lane is a script; protocol, replay and `check-lane` on a fake engine; the split of "what comes next" from "what happened", and the engine's own rules for passes and retries; a lane file that drives a real build; lanes of a repository by name and the everyday calls; corrections during a build; author steps with data, and arguments; commands with `run`), of lanes as lightweight Python scripts - the engine starts the script and runs one recorded, guarded call at a time; the public API, state, log and replay, the guarantees the engine enforces, dry run, example lanes, alternatives, trade-offs, decisions that are hard to reverse, the code changes and the build order in slices
read_when: building lane scripts or any of their slices, writing a repository lane, changing the call set, the log's call ids, replay or the pass rule, or asking why lanes are not TOML, `next(state)` or an embedded language
skip_when: you need the lanes as built today (docs/model.md, src/lanes/) or how to use the tool now (docs/using.md)
lifecycle: draft
---
# Lanes as scripts

**Accepted design; slices 2 to 5 and 6a are built: every new build is driven by a script, a built-in lane, one of the repository or a file, with the everyday calls, `author` steps that return data, arguments, commands (`run`) and the way back to an earlier commit (`reset`), and `resume-build` corrects its script (sections 17 to 23; how to write one: `docs/using.md` section 3).** Decided on 2026-12-25 (D77); sections 1 to 13 are the design as it was accepted, so "today" in them is the tool before lane scripts. What slice 2 built, and where it reads this document more exactly, is in section 14, slice 3 in sections 15 and 16, slice 4a in section 17, slice 4b in section 18, slice 4c in section 19, slice 5a in section 20, slice 5b in section 21, slice 5c in section 22, slice 6a in section 23. `docs/model.md` describes what the code does.
Evidence comes from modelled lanes (written for several task types by separate authors) and from a prototype on a fake engine: a real script helper against a fake engine with a real log file, no agents, no git (section 7).
**[assumed]** marks what was not checked.

## 1. Goals and non-goals

| Goal | Met when |
|:-|:-|
| G1. A new lane needs no Rust and no new configuration key | the modelled lanes run with the calls of section 3 only; a repository adds one with a file in `.lanefactory/lanes/` |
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
- The built-in lanes are scripts too, and there is no lane TOML (section 24). The profile keeps facts about the repository: tests, models, reviewers, merge policy, session limit.

Why the engine drives: it already owns the lock, signals, process groups and merge in one process (`src/driver.rs`), and resume needs a parent that can restart the script. Why Python: agents write it well, people can read it, and it needs no new crate. The cost is `python3` (3.9 or later **[assumed]**, tried on 3.12) on the machine, even for `direct`.

## 3. The public API (version 1)

**Values, no call:** `lane.goal`, `lane.args` (from `start-build --arg k=v`), `lane.base`, `lane.head`, `lane.review_first`. Base and head are **snapshots**, maps from repository to commit as in the log today; `str()` gives the commit while there is one repository. `review_first` (D92) is a boolean, the same in every run of a build: true when its profile has `quick_check`, and then a lane has a change reviewed before it calls `check` for it. `accepted` and `feature` do; a lane that does not read it keeps its own order.

**Calls.** The label comes first and names the call; it has a default where one name is usual. Everything else is given by keyword, except the command of `run`.

| Call | Does | Fields of the result |
|:-|:-|:-|
| `design(label="design", prompt, inputs)` | Today's design step with its lint; changes nothing | a note, passed on through `inputs` |
| `author(label, prompt, inputs, schema, by="author")` | Any other session that changes nothing: planner, threat note, judge | `data`, checked against `schema` |
| `change(label="implement", prompt, inputs, repair, schema, by="worker")` | A session that leaves a new commit on head. `repair` takes a check or review that rejected, or any run result; the engine writes its digest, findings or output into the brief, as today | `commit`, `files` (changed paths), `unchanged`, `data` |
| `check(label="verify")` | All the profile's tests, at head; `failures` names the entry that decided, and is empty when the check passed | `ok`, `failures` |
| `review(label="review", prompt, inputs)` | All the profile's reviewers in parallel, on base..head; `prompt` says what the review is to judge, without one the whole goal | `ok`, `findings` (severity, text, where, reviewer) |
| `run(label, argv, commit, timeout_s=600)` | Any command (rules below) | `ok`, `exit`, `timed_out`, `output`, `errors`, `path`, `commit`, `files` |
| `reset(to)` | Moves head and branch to a snapshot this build recorded; dropped commits stay as refs | none |
| `finish(report, review, merge)` | Asks for a pass (section 5). `review=False` says this lane has no review of the final commit; `merge=False` turns the merge off; nothing turns it on | does not return |
| `done(summary)` | Ends well with nothing to merge | does not return |
| `fail(reason)` | Ends the build `fail` | does not return |

`with lane.scope(name):` prefixes the labels inside it. All results also have `call`, `verdict` and `summary`.

**Dropped.** The call `ask` was dropped before the first release because nothing needed it. The argument `at=` of `check` and `run` was dropped before the first release because nothing needed it. A snapshot as an entry of `inputs` was dropped before the first release because nothing needed it.

**Details that authors need**
- `inputs` is a list of results, texts, or files beside the script (`Path`). The engine puts each into the brief, cut with a pointer to the whole when long. `prompt` holds at most 8,000 characters.
- `by` names one of the profile's classes (today `author`, `worker`, `scout`, `reviewer`), never a model.
- `change` is `unchanged` when the agent says that nothing needs to change, or when it disputes every blocking finding of a review with an answer, as today. The agent must say so; just not committing is still refused.
- `check` does not run again when this exact commit already passed.
- The next review with the same label and scope after a rejection sees that round's findings and the change since, as today. Another label or scope is a fresh look.
- `schema` knows `type`, `required`, `properties`, `items` and `enum`; anything else is a script error. A bad result is refused while the agent can still correct it, through the `data` object that the `result` tool already has (`src/mcp.rs`), so the tool's schema and the cached prefix do not change.

**`run`**

| Question | Rule |
|:-|:-|
| Folder | the worktree |
| Environment | the same as the profile's tests: a fixed allow-list plus the environment file (`src/gate.rs`). Proxy and registry settings belong in that file |
| `output`, `errors` | stdout (up to 256 KiB) and the last 8 KiB of stderr, separately; `path` names the full stdout file |
| Non-zero exit, timeout | a value: `ok` is false. A command that cannot be started stops the build |
| Without `commit` | it must leave tracked files alone: after exit 0 a changed one stops the build. New files are saved under a ref and removed |
| `commit="message"` | the engine commits what changed. On a non-zero exit nothing is committed, the changes are saved under a ref and the worktree is clean again. With no change, `files` is empty and `commit` is head |
| **How often it runs** | **at least once.** A crash after the command but before the record runs it again. The repository still changes once: a receipt is stored before the branch moves, and from it on the command does not run again. The command gets `LANEFACTORY_BUILD`, `LANEFACTORY_CALL` and `LANEFACTORY_RUN_ID`, the same id in every such try; one with an outside effect uses that id as its key or must be harmless twice |
| Commits, HEAD, the branch | only the engine commits and moves them; a command that does stops the build, with everything put back and its work under a ref |

**What goes wrong, and what happens**

| Case | Result |
|:-|:-|
| A check or review rejects; a command exits non-zero | a value |
| The agent reports that it cannot do the work; `accepted` runs out of tries | raises `Failed`. Uncaught, the build ends `fail`, exit 1. A lane over many parts may catch it |
| The environment broke: a test command is missing, killed or timed out, a runtime does not start, a brief is over its cap | the build stops, exit 1. A plain resume tries that call again |
| The agent has a question | the build is `blocked`, exit 3; the answer goes into that call's next attempt |
| A script error, a replay mismatch, a refused `finish` or `done` | the build stops, exit 1, with call, line and the command to continue |
| Usage limit; session without a result; Ctrl-C | the build stops (section 4) |
| Step timeout; session limit | ends `limit`, exit 4; continues with `resume-build`, for the session limit with `--max-sessions N` |

**One helper**, public calls only, imported from `lanefactory`. The models contain this loop again and again, and `change_first=False` covers "judge what is there, repair only if needed":

```python
def accepted(lane, *, prompt=None, inputs=None, repair=None, tries=5, rounds=3, change_first=True):
    """Change, check, review, repaired until check and review accept head; with lane.review_first the
    review comes before the check. Returns the accepting review. change_first=False judges
    the present head first. The reviews get the prompt too: they judge what it asks for, no more.
    Raises Failed when tries or rounds run out, or when nothing was changed. Only rejected reviews
    count as rounds."""
    _at_least_one("tries", tries); _at_least_one("rounds", rounds)    # else a script error
    rejected = 0
    for n in range(tries + 1):
        if n or change_first:
            if n == tries + (not change_first): break
            lane.change(prompt=prompt, inputs=inputs, repair=repair)
            if lane.head == lane.base: raise Failed("the agent found nothing to change")
        if not lane.review_first:
            repair = lane.check()
            if not repair.ok: continue
        repair = review = lane.review(prompt=prompt, inputs=inputs)
        if not review.ok:
            rejected += 1
            if rejected == rounds: break
            continue
        if lane.review_first:
            repair = lane.check()
            if not repair.ok: continue
        return review
    raise Failed(f"not accepted after {rejected} rejected reviews; newest result: {repair.call}")
```

**Cut from version 1.** Each can come later as an optional argument, a new call or an optional log field with a default, so old scripts and logs stay valid:

| Cut | Meanwhile |
|:-|:-|
| `limit` | profile key `max_sessions` (default 12) and `--max-sessions N` on start and resume |
| `check(only=)` | `run` for a quick look |
| `review(since=)` | no modelled lane is wrong without it: milestones name the start commit in the prompt and review everything at the end. It costs some tokens |
| `review(by=)`, a prompt per reviewer | both reviewers get the same prompt. This is a real loss for the security model, which wanted two different instructions |
| `author(role=)`, new class names | `design` is its own call. Attempts by three different models need new class names |
| Dry run with injected rejections | the all-`ok` run and the static check of names |
| Passing on a docs-only test set | the full tests run once at the end and cost no tokens |

Rejected: author-written keys for every call, overlaying files, votes among reviewers.

## 4. State, log and replay

**Call ids.** Scope path plus label, plus `#n` from the second use on: `implement`, `implement#2`, `billing/verify`. The helper computes them, so the same program gives the same ids. A single global counter would break later parallel branches: in the modelled lane with competing attempts over two repositories it gave false mismatches in 11 of 15 resumes, scoped ids in none.

**Log version 4** (built in slice 3a, D78, as far as section 15 says). The field name `block` stays and holds the label (with its scope path); `use` and `try` beside it give the call id, `#n` from the second use on, and which try of the call the step is.

| Kind | Change from version 3 |
|:-|:-|
| `build.created` | built: `script` (file, API version); `lane_hash` is the hash of the frozen folder and helper. built in 4b: `max_sessions`. Later: `args` |
| `script.started`, `script.stopped` (new, built) | API version, hash, Python version; the reason, call, line and message. Not an outcome |
| `step.opened` | built: `op`, `use`, `try`, `args_sha256`, the full arguments in `call.json` in the step folder; the record step has the admitted `ending` (outcome, origin, question, limit kind, review policy). `line` (built) |
| `step.result` | built: `files`, path and SHA-256 of each result file |
| `step.interrupted` | built: the reasons `usage-limit` and `could-not-run` |
| `corrected`, `call.kept` (new, built) | from `resume-build` with `--script`, `--from`, `--keep-changed`; a result kept with other arguments |
| `head.set` (new, built in 5c) | from `reset` |
| `outcome.set` | adds `done` (built); for a pass, `review` (`ok` or `none`) |

Build state comes from the log alone (built). The build keeps a frozen copy of the script folder and helper.

**Where a result lives.** Small fields are in the event. `output`, `errors`, `data` and notes are files in the step folder, with their SHA-256 in the event. `files` is computed from the two recorded commits. A replay reads the file and checks the hash; a difference stops the build. The log therefore stays small, though the driver reads all of it every turn (`src/driver.rs`). For sessions the MCP server already writes `result.json` before the event (`src/mcp.rs`, `accept_result`); the hash is in the event since slice 3a.

**Replay rules**
1. Finished calls must be asked for in the recorded order, with the same id, operation and argument hash. A new call is accepted only after all of them.
2. Any difference stops the build before new work and names the call and the arguments that differ. With an unchanged script this means that the script is not repeatable, for example because of a clock.
3. A call that was opened but has no result runs again, with the arguments the script gives now. If the script asks for another call instead, the open one is dropped and its leftovers are saved.
4. The engine brings branch and worktree to the log's head only after it knows the next call. For the retry of the same session call it leaves the worktree alone and tells the agent about earlier work, as today (`src/brief.rs`). In every other case leftovers are saved as a commit under a ref, then removed.
5. The helper catches the common mistakes: sets as arguments; starting processes, opening sockets or writing files. `print` goes to a log file. The hash seed is fixed, and the script's folder comes last on the import path, so a `bisect.py` beside a lane shadows nothing.

**Correcting a script during a build** (built, section 19). An edit in the repository does nothing until the user asks:
- `resume-build ID --script PATH` uses the new version. An edited argument on a finished call stops the build at that call (rule 2).
- `--from CALL` drops that call and everything after it, moves head back and continues there. It works with or without `--script`, also after `fail` or `limit`, not after `pass`, `done` or `cancelled`. Spent sessions stay counted.
- `--keep-changed` accepts the old results of finished calls whose arguments changed. The modelled migration needs it: its recipe is an input of every part, so a better recipe at part 14 of 30 would otherwise redo parts 1 to 13. The full command is then `--script fixed.py --keep-changed --from part-14/implement`. Kept results are marked in `show-build`.

Inserting a call before finished work means `--from` there, and the later work is dropped. That is the price of rule 1.

**Endings without a result** (built in slice 3b, section 16)

| Ending | Costs a session | What happens |
|:-|:-|:-|
| Recognised usage limit | no | the build stops at once; plain resume |
| No result | yes | one immediate retry, then the build stops; plain resume. The sixth at the same call ends the build `limit`, and only `--from` continues |
| Step timeout | yes | ends `limit`, as today; plain resume. Counts among the six |
| Ctrl-C, crash | yes | plain resume. Does not count among the six, because it says nothing about the session |

A resume gives no credit any more, but for a usage limit, which is free; an answer to a question keeps its credit. Two reviewers count as one session, as today.
Until a runtime's usage-limit ending is recognised, it counts as "no result" and costs two sessions per stop. `--max-sessions` and `--from` keep such a build alive.

**Compatibility.** Within API version 1 only optional arguments, calls and result fields are added. Version 3 builds are refused as older (built), as D68 did for versions 1 and 2; finish running builds first. From the first release D72 applies.

**Walk-through: `feature`**
1. `design`, `implement`, `verify` are recorded and `review` rejected. `implement#2` has committed, and the machine dies before the result is recorded. The branch is one commit ahead of the log.
2. `resume-build` closes the step `driver-lost` as today (`src/reducer.rs`). Four calls answer from the log. The script asks for `implement#2`, the open call, so the worktree stays as it is. A new session finds the commit and may return it, since it descends from the recorded head.
3. The usage limit hits. Today this ends `blocked`, and someone has to invent an answer to continue (`src/session.rs`, `src/fold.rs`, `src/reducer.rs`). Here the build stops, and plain `resume-build` later continues with `implement#2`.

## 5. Guarantees and where the engine enforces them

| Guarantee | How | Where |
|:-|:-|:-|
| A pass needs all profile tests passed at exactly the final commit | `finish` looks for a passed check of that commit anywhere in the build. If there is none, the engine runs one; if that rejects, the build ends `fail`. The rule looks at the commit and not at the order of the calls, so it is the same for tests before the review and after it (D92); so is the next one | built: `src/rules.rs`, `src/fold.rs` |
| A pass has a review unless the lane says otherwise | `finish()` needs a review at the final commit, and the newest review of *each* label must be `ok`. Without one it is refused with a message that names the fix: call `lane.review()` first, or write `finish(review=False)`. With `review=False` the outcome, the handoff and `show-build` say `review: none`. A newest review that rejected the final commit always refuses, also with `review=False`. There is no profile or machine key for this | built: `src/rules.rs`, `src/fold.rs` |
| All reviewers took part | version 1 has no way to use fewer. If `review(by=)` comes, the outcome must say "partial" | `src/reviewers.rs` |
| `done` hides nothing | refused when head is not where the build started. Exit 0; **exit 5** when the newest check or a review of that commit rejected | built: `src/rules.rs`, `src/fold.rs`; the exit code in `src/report.rs` |
| An empty change does not pass | `finish` and `review` with head at base are refused | built for the pass: `src/rules.rs`, `src/fold.rs`; the `review` call: `src/scriptchooser.rs` |
| Spending is bounded | `max_sessions`; step time limit; six endings without a result; 500 calls per build; 10 minutes without a request from the script | reducer, driver |
| Only the engine moves the branch and merges | `reset` takes only recorded snapshots; the merge takes the passed commit | reducer, `src/merge.rs` |
| Results are valid | commit checks, reviewers changed nothing, both reviews joined, disputes answered: unchanged | `src/mcp.rs`; `src/fold.rs` |
| One open step, one driver, whole log lines | unchanged | `src/log.rs`, `src/lock.rs` |

**How `direct` passes:** with `finish(review=False)` after passed tests; the tests decide. As a TOML lane, before slice 6, it had one review by the `worker` class (D49, D51). `skeleton` also ends with `review=False`. `feature` keeps its review by the profile's reviewers. A lane that calls `review` uses the profile's reviewers, or the machine's defaults (D76), whatever the lane.

Two rules of the TOML lanes are gone: "a check after every change" and "a review only after a check". Both blocked modelled lanes (a test that must fail first; a review of a red branch), and the pass rule protects the result.

**Accepted: no tests after a rebase.** This is the default; since D90 and D91 a profile with `merge_tests = true` has the full tests run on the rebased commit before the target moves. As accepted in this design: if the target moved, the merge rebases and merges a tree that was never tested (`src/merge.rs`; D53, D54). This was accepted on purpose; it is not a defect. An approval given before the merge then covers a different commit, so the security lane ends with `finish(merge=False)`.

## 6. Dry run and `show-build`

`start-build` refuses a lane with a syntax error, without `main`, or that uses an unknown `lane.` name or keyword anywhere in the file, also on paths that rarely run. It also runs the script once against a fake engine with everything `ok`, and once more as a replay. A problem there is only a **warning**: with fake data, `migrate` cannot parse its list, and `upgrade` misses its argument `package`. A `finish()` reached without a review shows up here as the refusal with its fix. `lanefactory check-lane NAME|FILE` does the same without a build and prints the calls; a name is looked up as `--lane` does, so a repository lane is checked before its first build.

`show-build` reads only the log. The planned form; what is built is in section 18:

    lane migrate.py (script 2)   sessions 9 of 40   head 3f2c91a
      list-parts          run      ok        0:02
      billing/implement   change   ok        8:10   kept, inputs changed
      billing/quick       run      ok        0:40
      orders/implement    change   running   4:12   opus   migrate.py:32
    next: decided by migrate.py

The past is exact. The future cannot be shown. A stopped build shows the reason and the command that continues it.

## 7. Example lanes

All modelled lanes ran in the prototype on a fake engine: ten lanes, 40 scenarios, killed at each point before, during and after every call and resumed, 1,085 runs. All ended the same. In 244 of them the kill fell between effect and record, and each repeated only the open call. The four below are copied from it.

**`feature`**, with today's limits (implement 5, review 3):

```python
def main(lane):
    note = lane.design()
    repair, rejected = None, 0
    for _ in range(5):
        lane.change("implement", inputs=[note], repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        if not lane.review_first:
            repair = lane.check("verify")                # the profile's tests
            if not repair.ok:
                continue
        repair = lane.review("review", inputs=[note])    # the profile's reviewers, side by side
        if not repair.ok:
            rejected += 1
            if rejected == 3:
                return lane.fail("three reviews rejected the change")
            continue
        if lane.review_first:                            # the profile has a quick_check
            repair = lane.check("verify")                # the tests, on the commit the review accepted
            if not repair.ok:
                continue
        return lane.finish()                             # the engine decides whether this is a pass
    lane.fail("five attempts without an accepted change")
```

**`direct`**, with no review:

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

Differences from today: no review session, and used-up attempts end `fail` (exit 1), not `limit` (exit 4). They can be continued with `--script` or `--from`.

**`upgrade`**: no worker session when the tests pass, only the review. A repository that wants none copies it and ends with `finish(review=False)`.

```python
from lanefactory import accepted

def main(lane):
    package = lane.args["package"]
    update = lane.run("update", ["cargo", "update", "-p", package], commit=f"Update {package}")
    if not update.ok:
        return lane.fail(f"cargo update failed: {update.errors}")
    if not update.files:
        return lane.done(f"{package} is already up to date")
    accepted(lane, change_first=False, inputs=[update],
             prompt=f"{package} was updated. Make the code pass again. Do not pin it back.")
    lane.finish()
```

**`migrate`**: many parts; a failed part is dropped and reported. A test tool that breaks does not raise `Failed`, so it cannot make this lane throw work away. Started with `--max-sessions 90` or so.

```python
import json
from pathlib import Path
from lanefactory import Failed, accepted

RECIPE = Path(__file__).with_name("recipe.md")

def main(lane):
    found = lane.run("list-parts", ["scripts/list-call-sites", "--json"])
    parts = json.loads(found.output)                     # [{"id": "...", "paths": [...]}]
    done, skipped = [], []
    for part in parts:
        with lane.scope(part["id"]):
            start = lane.head
            try:
                migrate(lane, part)
                done.append(part["id"])
            except Failed as why:
                lane.reset(start)                        # drop the half-done part; its commits stay as refs
                skipped.append(f"{part['id']}: {why}")
        if len(skipped) > max(2, len(parts) // 5):
            return lane.fail(f"too many parts failed: {skipped}")
    if lane.head == lane.base:
        return lane.done(f"nothing to migrate; skipped: {skipped}")
    with lane.scope("whole"):                            # one review of everything, not one per part
        accepted(lane, change_first=False, inputs=[RECIPE, found])
    lane.finish(report={"done": done, "skipped": skipped})

def migrate(lane, part):
    repair = None
    for _ in range(2):
        lane.change(prompt="Migrate this part only:\n" + json.dumps(part), inputs=[RECIPE], repair=repair)
        repair = lane.run("quick", ["scripts/quick-check"])   # a quick look; the full tests run at the end
        if repair.ok:
            return
    raise Failed("the quick check still fails")
```

The other six: **bug** (a failing test proven on the old code, and again at the end, with its `red.sh`), **milestones** (the plan is `data`), **performance** (keeps only faster commits), **competing attempts** (`reset(lane.base)`, a judge with an `enum` of commits, `reset(winner)`), **security** (threat note, fresh look), and **review-only** (`check`, `review`, `done`). Review-only is started with `--source BRANCH`: base is the merge base, head is the branch's commit, and the build has its own branch there, because a review session requires one (`src/mcp.rs`).

**Write your own lane.** A repository puts `.lanefactory/lanes/<name>.py` on its base branch and starts it with `--lane <name>`; it is read at the base commit, as other `.lanefactory/` files are (D25). It wins over a built-in of the same name, and `start-build` says which file it uses. `--lane FILE.py` runs a file that is not committed. The guide gets a short section with a copyable starting point, `feature` or `direct` above.

## 8. Alternatives, compared on written lanes

| | A. Script replayed (chosen) | B. `next(state)`, state saved with each step | C. Script calls the CLI | D. Embedded language | E. Data lanes, generated or with a routing hook |
|:-|:-|:-|:-|:-|:-|
| `feature` / milestones (writer 1) | 18 / 25 lines | 28 / 34 | as A | as A | 11 lines of TOML / not possible |
| milestones / backport (writer 2) | 23 / 21 | 37 / 22 | | | |
| performance / bisection (writer 3) | 33 / 14 | 61 / 39 | | | |
| Shared repair loop | a function call | possible as a small sub-machine; its state and its call names are the author's job | as A | as A | copy the blocks |
| Killed between calls | same end | same end | nobody restarts the script | as A | works today |
| Edit during a build | order must match; edited calls need a decision | **easier**: only the saved state must fit | undefined | as A | not possible |
| Must be repeatable | the whole script | one step | whole script | can be forced | nothing |
| New dependency | `python3` | `python3` | `python3` | a crate, and a language fewer people read | none |

Lines are non-blank, counted by each writer, on the first version of the API.

- **B came closest**, and it is the more literal reading of "a state machine representation". It saves state openly, needs no replay rule and takes edits more easily. A won because three authors, writing separately, each found A easier to read, and because loops, calls and "custom logic in between" stay ordinary code. In B they become phase names, indexes and saved fields. All three also made mistakes with hand-made call names in B; the engine could not see them. A was chosen; no later switch is planned.
- B can reuse a repair loop. A `next(state)` loop written inside A gives none of B's advantages, because it is still replayed; a real B needs one more log field, the saved state, and its own resume rule.
- A's risk was a silent old answer after an edit. Replay rule 2 removes it.
- **C** gives the script the lock, signals and lifetime. After a crash the engine cannot restart it, and the script still needs A or B to know where it was.
- **D** (Starlark, Rhai, Lua) could forbid clocks and files and keep one static binary. The protocol is plain JSON lines, so another host can come later.
- **E** turns each need (a list, a condition, a way back) into another key, which D24 warned about.
- **F. An agent chooses each step at run time**: flexible, but it pays tokens for routing, is not repeatable, and leaves nothing to read.
- **G. A verified graph** proves routes before the start, but the author writes every binding and guard in JSON.

## 9. Trade-offs: what is lost

1. **No proof before the start.** A fault on a rare path shows only when it is reached. The name check and a corrected script soften this.
2. **No fixed picture of the future** in `show-build`.
3. **A discipline for authors:** plain code must be repeatable. The guards catch the usual slips, not all; a changing value that only affects an `if` shows only when the calls differ.
4. **Python becomes a requirement** for a tool that ships as one static binary, also for the built-in lanes. Accepted.
5. **More freedom to be wasteful.** The engine prevents a false pass and unbounded cost, not a poor lane.
6. **A test that hangs because of the change stops the build** instead of going back to the agent, since a timeout counts as a broken environment (today it fails the build). The user continues with `--from implement#n` and a better prompt.
7. **`fail` is no longer final.** `--from` and `--script` can reopen it; callers that treat exit 1 as the end must know.
8. **An unreviewed pass is one keyword away.** `finish(review=False)` is visible in the script and in the outcome, but no repository or machine setting can forbid it. `direct` uses it.
9. **A repository lane can shadow a built-in** of the same name, so `--lane feature` can mean different things in two repositories. `start-build` names the file it uses.
10. **A rebased merge is not tested** (accepted, section 5), unless the profile sets `merge_tests = true` (D91).

## 10. Decisions that are hard to reverse

1. **What a call id means**, and that all events key on it.
2. **Replay as the resume rule**, and that a difference stops.
3. **Rejection as value, the agent's failure as exception, a broken environment as stop.** Changing this later silently changes every `except Failed`.
4. **`lane` as an argument, snapshots as maps.** They keep parallel branches and several repositories open: later `lane.parallel({name: function})` and `run(repo=)`. A check always covers the whole snapshot.
5. **`run` at least once,** with one run id for all tries, and its change of the repository exactly once (section 21).
6. **Python for the built-in lanes.**
7. **Review decided in the lane:** `finish()` refuses without a review unless `review=False`, with no profile key; the outcome `done`, exit 5, and "stopped without an outcome".
8. **Lane lookup by name:** `.lanefactory/lanes/<name>.py` at the base commit first, then the built-in.

Easy to change: numeric limits, `accepted`, the dry run, `show-build`, the guards.

## 11. What changes in the code, and the build order

| Part | Fate |
|:-|:-|
| `log.rs`, `lock.rs`, `session.rs`, `runtime.rs`, `claude.rs`, `codex.rs`, `cache.rs`, `definition.rs`, `digest.rs`, `reviewers.rs`, `merge.rs` | kept; the runtimes learn to recognise a usage limit |
| `gate.rs` | kept; adds a runner for `run` |
| `fold.rs` | facts stay; cursor, `repair`, `advance`, `stop`, caps and credits go (`:616-630`, `:688-718`, the routing in `:899-989`). Checks and reviews are kept per commit and label instead of "newest of a kind" |
| `reducer.rs` | `open_step` (`:85-150`) admits a call instead of comparing with the cursor; the rules for `finish` and `done` |
| `driver.rs` | `turn` (`:830`) reads a request and replays or runs it; `brief_text` (`:1040`) takes `prompt`, `inputs` and `repair` from the call |
| `brief.rs`, `mcp.rs` | prompt and input sections; the `data` check; `unchanged`; no lane file to read |
| start of a build (`driver.rs`, `setup.rs`) | `--lane NAME` looks in `.lanefactory/lanes/` at the base commit, then among the built-ins; `--lane FILE.py`; the start names the file used |
| `setup.rs` | builds the session definitions for all classes the profile allows, not only those the lane uses. They are only files. A resumed driver could not build them (`src/driver.rs`) |
| `profile.rs` | `max_sessions` (built); in the machine config beside `[[reviewers]]` it is not built. No `review` key. The machine's default reviewers apply to every lane that calls `review`, not only `feature` |
| `lane.rs`, `src/lanes/*.toml` | deleted in 6b |

Slices. Each leaves a working tool, and none needs a later one:

1. **Recognise a usage limit.** First capture how each CLI really ends at one. Then add the reason `usage-limit`, stop, and allow plain resume. It is useful without scripts and additive in log version 3. The other "no result" rules wait for slice 3: changing them in version 3 would make existing logs that ended that way unreadable (`src/fold.rs`, `outcome.set` must equal the pending outcome).
2. **Built (section 14). Protocol and replay on a fake engine, in Rust:** `check-lane`, the helper, the name check, replay rules, stops. Nothing in the real build path changes.
3. **Split routing from facts in the fold.** Built. Slice 3a (section 15): log version 4; the TOML lane is one "chooser" that asks for the next call, and what it does is unchanged. Slice 3b (section 16): the engine's own rules of sections 4 and 5 for passes and for endings without a result.
4. **Scripts in real builds, and repository lanes:** `start-build --lane FILE.py`, and `--lane <name>` from `.lanefactory/lanes/<name>.py` at the base commit (D25), winning over a built-in and named at the start; `check-lane`; `design`, `change`, `check`, `review`, `scope`, `inputs`, `repair`, `accepted`, `finish` (with `review=False`), `done`, `fail`; `--script`, `--from`, `--keep-changed`, `--max-sessions`; the finish rule; definitions in setup; the guide's "write your own lane" section. TOML lanes stay the default. In three parts:
   - **4a. Built (section 17). A lane file drives a real build:** `start-build --lane FILE.py` with `change` (`repair`), `check`, `review`, `scope`, `finish`, `fail`; freezing, resume by replay, saved leftovers, the stops.
   - **4b. Built (section 18). The other calls and repository lanes:** `design`, `done`, `inputs`, `prompt`, `accepted`, `finish(review=, merge=, report=)`, `--max-sessions`, `review` refused at the base commit, the dry run at the start, `--lane <name>` from the repository, `check-lane NAME`, the guide.
   - **4c. Built (section 19). Correcting a script during a build:** `--script`, `--from`, `--keep-changed`.
5. **Custom steps.** In three builds:
   - **5a. Built (section 20). Reviews that know their part, author steps, arguments:** `prompt` of a review and of `accepted`, `author`, `schema=`, `by=`, `--arg`.
   - **5b. Built (section 21). Commands:** `run` with `commit` and `timeout_s`.
   - **5c. Built (section 22). Going back:** `reset`, with `head.set`.
   **Trial before the TOML goes:** real builds of `feature.py` and of one lane that loops over a found list, `migrate`, as a check of quality. What they show is fixed before slice 6; there is no switch to B.
6. **Built-in lanes become scripts.** In three parts:
   - **6a. Built (section 23).** `feature`, `direct` and `skeleton` are scripts (`direct` and `skeleton` without review); every new build is a script build.
   - **6b. Built (section 24).** `lane.rs`, the list chooser and the TOML are gone. A build that ran one is shown, not continued.
   - **6c.** `show-build` by calls.
7. **The rest:** `--source`. Later, if wanted: the cuts of section 3, parallel branches, several repositories.

Records updated with 6a (D86): D24 is replaced, D72 applies to scripts, D75 and D76 cover every lane that calls `review`, D49 and D51 (the review of `direct`) are gone. The planned `no-change` outcome became `done`. Not ordered then: tests after a rebase (built later as the option `merge_tests`, D90 and D91).

## 12. Open questions

Settled (D77): replay (A); `python3`, also for built-in lanes; each lane decides about review; no tests after a rebase. Still open, none blocks a slice:

1. **Should a review be able to send the work back to design?** It needs one optional field on a finding (`about: design`) and about six lines in `feature.py`. Recommended: yes, after slice 6.
2. **Should a build wait for a usage limit to reset and continue alone?** Recommended: later, once slice 1 shows whether the runtimes report the reset time.
3. **Default of 12 sessions per build, raised by the profile or `--max-sessions`?** Recommended: yes. A 30-part migration needs 45 to 80 by the estimate of its modelled lane.

## 13. Not checked

- Bringing the branch back to head and saving leftovers are built and tested with the fake runtime (section 17); engine commits came with slice 5b (section 21).
- How Claude Code and Codex really end at a usage limit. Slice 1 and "costs no session" depend on it. The recorded Claude streams contain `rate_limit_event` only with status `allowed` (`tests/fixtures/stream/hook-stop.jsonl`).
- The size of the change in `fold.rs`; it was judged by reading.
- The brief's cut order with several long inputs.
- Python versions other than 3.12. The helper's files parse as 3.9 syntax; no 3.9 interpreter ran them.

## 14. Slice 2 as built

| Part | Where |
|:-|:-|
| The helper `lanefactory`, the runner, the name check; embedded in the binary, written to a private temporary folder for each run | `src/python/`, `src/script.rs` |
| The host: `python3`, the protocol, the limits, the end of the child | `src/scripthost.rs` |
| The replay rules, pure, over the trait `Records`; records in memory | `src/replay.rs` |
| The fake engine, with canned results by call id | `src/fakeengine.rs` |
| `lanefactory check-lane FILE.py` (since 4b also `NAME`) | `src/checklane.rs` |

Slice 2 left it unused by builds; since slice 4a a build uses the host, the replay rules and the helper, but not `Records` and `Engine` (section 17). The example lanes of section 7 are in `tests/fixtures/lanes/`; `tests/lane_scripts.rs` stops them at four points of every call (before the record is opened, after it, after the effect, after the result is recorded) and resumes them with a new engine.

`Engine::perform` gets the finished records before the call. What `finish` needs to know, the newest checks and reviews, comes from them and not from the engine's memory, so it holds after a resume and after `--from`.

**The protocol.** One JSON object per line, strictly alternating.

| From | Line |
|:-|:-|
| host, first | `{"api":1,"goal","args","base","head","review_first"}`; a helper from before `review_first` (D92) ignores it |
| script, first | `{"hello":1,"python":"3.12.3"}` |
| script, per call | `{"call","op","args","line"}` |
| host, per call | `{"call","result":{..},"head"}`, or `{"call","failed":"reason","head"}`, or `{"call","stop":"reason"}`: the answer to an ending call and to every stop |
| script, last | `{"error":{"type","message","file","line","traceback"}}`, or `{"failed":"reason","file","line"}` for an uncaught `Failed`, or `{"returned":true}` |

**Arguments on the wire.** One left at its default is not sent, so a later optional argument keeps old hashes. The hash is the SHA-256 of the arguments as JSON with sorted keys and no white space. An input that is a result is `{"result":"<call id>"}`, a text `{"text"}`, a `Path` `{"file","sha256"}`: each form has its own tag.

**Readings taken**

| Question | Reading |
|:-|:-|
| Exceptions | besides `Failed` the helper has `LaneError`, a mistake in the script, and `Stopped`, which ends the script when the engine stops the run. `Stopped` is no `Exception`, so `except Exception` does not catch it |
| Labels and scope names | letters, digits, `.`, `_` and `-`, starting with a letter or digit. `reset`, `finish`, `done` and `fail` are their own labels |
| `Path` inputs | must lie in the script's folder; a relative one starts there |
| Text of a design | is the field `note` of the result |
| `reset(to)` | a snapshot or a commit id, as a text |
| Uncaught `Failed` | ends the build `fail`, without a record of its own. If finished calls remain that the script did not reach, it is a mismatch |
| No request within the time limit | a script error; the 501st call is the limit |
| Refused `finish`, `done` | the call stays open; a corrected script may ask for something else there |
| `--from` after `finish` | refused after a `finish` that passed, not after one that ended `fail` |
| `--keep-changed` | the record keeps its old arguments and is marked `kept`. The build remembers it for these arguments and this version of the script (`call.kept`, section 19): a plain resume needs no option, any other change stops again |
| Result files | `output`, `errors`, `data` and `note` are always files, however small. A missing file counts as changed |
| Numbers in results | a result is read back from its record before the script gets it, also the first time, so that a replay gives the same digits |
| Guards | starting a process, connecting or binding a socket, opening a file for writing. Deleting or renaming a file is not caught |
| Import path | the script's folder comes after everything else, installed packages included, so an installed package wins over a file beside the lane |
| `check-lane` | takes a file, since slice 4b also a name, and since slice 5a `--arg`; `lane.goal` is empty. Prints of the lane go to stderr. It checks the names in the given file, not in modules beside it, and wants the parameter of `main` to be called `lane`, because it looks for that name. The dry run stops after 30 s without a request |

## 15. Slice 3a as built

What a build did was unchanged by it; `docs/model.md` describes the parts and `docs/m2-contract.md` section 3 the log. For the slices to come:

| Part | Where |
|:-|:-|
| What happened, from the log alone: every step with its call, the checks and reviews per commit and label, the admitted ending | `src/fold.rs` |
| What a chooser is told: finished calls, the unfinished one, sessions, head, limit; `call.json` and result files compared with the log | `src/history.rs` |
| The interface, `Chooser::next(&History)`, answering with a call, an ending or a stop | `src/chooser.rs` |
| Admission: `open_call`, `admit_ending` | `src/reducer.rs` |

- The script chooser of slice 4 took the place of the list chooser, which ran the TOML lanes until slice 6b. It needs no change of the fold or of the events above; `script.*`, `head.set`, `rewound`, the outcome `done` and `line` are additions of their slices. Slice 4a added `script.*` and `line`.
- **The ending is on the record step.** `finish`, `done` and `fail` do not get an event of their own: their answer is admitted as the `ending` of the `step.opened` of the record step, before the handoff is written. After that the chooser is not asked again, also not after a crash.
- Whether a pass needs a review is recorded with the ending (`review_policy`); slice 3b enforces it (section 16).
- An open call is dropped by asking for another one, that is for another label or operation; the history then no longer shows it and its number is free again, so the logged `use` is the `#n` the helper counts. `attempt` goes on counting. `setup` and `record` are labels of the engine's own steps; slice 4 refuses them in a script. Saving the leftovers of a dropped call (rule 3) comes with slice 4.
- The engine's own arguments (`CallArgs` in `src/chooser.rs`) are apart from the script's, which slice 4 keeps as sent under one key of their own in `call.json`; a replay compares what is under that key.
- A recorded file, `routes.txt`, held what the engine before the split answered for every reachable state of the TOML lanes, and a test compared the list chooser with it. Slice 3b recorded it once more (section 16). Both are gone since the generated builds run the lane scripts (section 17).

## 16. Slice 3b as built

The engine has its own rules between the chooser and the admission, `src/rules.rs` (`settle`); `docs/m2-contract.md` section 3 has them as a table. A script chooser of slice 4 comes under them without a change.

- **`finish`** becomes the ending `pass`; `review=False` is `review_policy` `none`. The message of a refused pass says "waive it"; slice 4 puts `finish(review=False)` there. A refusal is an error without an outcome, so a corrected script can go on.
- **The engine's check** is a step with the label `final-check`. The history does not show it, so a script that runs again from the top is not asked about a call it never made. Slice 4 refuses the label in a script beside `setup` and `record`.
- **Reviews count at the final commit only.** An older commit's rejection does not refuse, and its `ok` does not count.
- **Endings** are counted per call: a dropped call starts anew, and the session limit comes first.
- **Corrections to section 4.** A driver that is stopped or lost, or a runtime that cannot be started, costs its attempt as well, since no resume credits it. The stop after two endings exits 1, as after a runtime that cannot be started.
- **Until slice 4** has `--from` and `--max-sessions`, a build ended by the sixth ending or by its session limit cannot be continued, and `resume-build` says so.
- **Not built here:** the refusal of `review` with head at base; `direct` keeps its review until slice 6.

What changed in the recorded sequences of the TOML lanes (`routes.txt`, now gone), beside `= pass full/unreviewed` becoming `= pass full/none` in `skeleton`; a line without an ending that has no result is otherwise the same byte for byte:

    before  implement#1 no-result, implement#2 no-result, record#1, = blocked ..., answer implement, implement#3
    after   implement#1 no-result, implement#2 no-result, stop, resume implement, implement#3

    before  each `resume` after such an ending raised the cap and the session limit by one
    after   `hit rounds` and `hit sessions` come at the lane's own cap and limit

## 17. Slice 4a as built

`start-build --lane FILE.py` puts a script in the chooser's place. The rules, events, messages and refusals are in `docs/m2-contract.md` section 14; what a script's records are made of is the table in `docs/model.md`, "A script's records are a view of the log".

| Part | Where |
|:-|:-|
| The chooser of a script; the projection of the log into a script's records | `src/scriptchooser.rs` |
| The way back to the head, saved work | `src/restore.rs` |
| What a build freezes, and its hash | `src/script.rs` (`FrozenScript`) |
| Stops, repeated checks, `could-not-run` | `src/driver.rs`, `src/reducer.rs`, `src/fold.rs` |
| Tests | `tests/e2e_script.rs`, `tests/script_crash.rs`, `tests/script_routes.rs` |

**Corrections to the sections above**

- **The host writes no records.** Section 14's `Records` file stays with `check-lane`. In a build a finished call has one record, its `step.result`; there is nothing to keep in step with the log.
- **`lane_hash` stays** and holds the hash of the frozen copy, so one field says for every build what drives it. `script` in `build.created` has the file and the API version.
- **Ids for 4c.** Folder names and saved refs carry the number of the step in the build, which is never used again. A rewind can therefore drop calls and count `#n` anew without two steps meeting in a folder.
- **The tested commit is apart from the head.** `evidence` in the event has the commit; that it must be the head is one guard, `reducer::close_repeated_check`.
- **Rule 3, dropped leftovers.** They are saved only once the script asked for something else, so a retry finds its work in place. A check asked for again counts as something else: it needs the head. An ending the engine reads from the log leaves the work for the call that goes on after an answer or a limit.
- **A broken environment** at a check is the interruption `could-not-run`.
- **Section 5's limits:** 10 minutes and 500 calls hold; `max_sessions` came with 4b. The six endings without a result per call hold.

**`feature` as a script and as TOML** (what the TOML lanes did until they went in slice 6b). `tests/fixtures/lanes/feature.py` is the lane `feature`, `feature-nodesign.py` the same without its design step. `tests/script_routes.rs` ran about 1,600 generated builds of the first and 1,100 of the second, the same results given to the TOML lane and the script, and found the same steps, repairs, stops and endings but for the rows below. That comparison was made a last time before the test let go of the TOML lanes. Now the test runs the scripts alone, the three built-in lanes and `feature-nodesign.py`, and holds their routes against `tests/fixtures/script-routes.txt`, one line per build; a second test asserts that the file has every way a build can end. `tests/e2e_script.rs` checks the briefs of a build with a failed test and a rejecting review. The first five rows are what the comparison of generated builds found; the rows from the leftover files on were outside it:

| Difference | TOML lane | Script |
|:-|:-|:-|
| The rounds are used up | ends `limit` `rounds` (exit 4) at the cap | ends `fail` (exit 1) with the script's own reason |
| Attempts without a result (stopped, lost, timed out, no result) | count against the cap | are no rounds of the script; the engine's six per call hold |
| Sessions that ended with a question or at the usage limit | are left out of the session limit | count: the limit is of all sessions the build used, and `--max-sessions` raises it |
| The check after a disputed finding, at a commit that passed | runs the tests again, which may give another result | runs nothing, and names the check that ran |
| A check that could not run (`spawn`, `signal`, `timeout`) | `failed`, the build ends `fail` | `could-not-run`: the build stops, a plain resume runs the check again |
| Untracked files the tests left | still in the worktree when the repair starts | kept under a ref and removed; the brief says so |
| A build stopped during setup | cancelled and started again | a plain resume runs the setup again |
| A runtime or environment file that fails on a resume | refused, exit 2 | the stop `environment` at the call that needs it, exit 1 |
| `reopened.block` of a plain resume between two calls | the step that comes next | the newest step: the script is not asked for it |
| The brief of a change | | one more sentence in `# Ending`: how to end with nothing to change (4b) |
| A change that finds nothing to do | refused; the agent reports `failed` | may end `unchanged`; `feature.py` then ends `fail` (4b) |
| The design note | `design.md` in the build folder | `design.md` in the step folder of each design (4b) |

## 18. Slice 4b as built

Rules, events, messages and refusals are in `docs/m2-contract.md` section 14, how to write a lane in `docs/using.md` section 3.

| Part | Where |
|:-|:-|
| A lane by name: its folder read from the base commit | `src/script.rs` (`FrozenScript::at`), `src/repo.rs` (`tree`, `blob`) |
| The dry run before a start; `check-lane NAME`; the end by a signal | `src/driver.rs` (`ScriptLane::check`), `src/checklane.rs` |
| The calls and arguments there are, for the name check and at run time | `Lane` in `src/python/lanefactory.py`, read by `src/python/lane_check.py`; `BUILT` in `src/scriptchooser.rs` |
| `prompt` and `inputs` in the brief | `src/brief_sources.rs` (`given`) |
| `done`, the session limit | `src/rules.rs`, `src/reducer.rs`, `src/fold.rs` |
| `show-build`, the handoff | `src/report.rs`, `src/record.rs` |
| Tests | `tests/e2e_lane_calls.rs`, `tests/e2e_repo_lane.rs`, `tests/script_crash.rs` (a repository lane killed at every event), `tests/script_routes.rs`, `tests/check_lane.rs`, `tests/e2e_show_cancel.rs` |

**Corrections to the sections above**

- **A lane name** has letters, digits, `_` and `-`; a value of `--lane` that ends in `.py` is a file.
- **Section 3, `inputs`.** A design result becomes the section `# Design`, one per call. Everything else is cut at 6,000 characters a part. `prompt` is never cut.
- **`done` and `finish` add no event.** Their arguments are optional fields of the admitted ending; the outcome `done` is a new value of log version 4.
- **Section 6.** `show-build` keeps its order, a head line, a line per call, the cache lines and a line `stopped:` or `ended:` (the request that ended the build, from the record step's `call.json`); the total time, the marks for kept results and `next: decided by` are not built.
- **Section 11, setup.** Definitions are made for every class with a model. A build of slice 4a that is resumed has fewer, and stops at a call that needs a missing one.
- **`max_sessions`** counts sessions, not calls: a check is free, and so is a step whose session never started. A build that was made without the field (4a) has no limit.
- **A limit `no-result`** is continued with `--from` (4c, section 19).
- **Later slices:** `author`, `schema=`, `by=` and `--arg` came with 5a, `run` with 5b, `reset` with 5c.

## 19. Slice 4c as built

Rules, events, messages and refusals are in `docs/m2-contract.md` section 14, what to do when a lane stops in `docs/using.md` section 5.

| Part | Where |
|:-|:-|
| What can be corrected, and the events of it | `src/reducer.rs` (`correct`, `calls_kept`) |
| The versions of a script | `src/script.rs` (`store`, `next_version`), `src/builds.rs` |
| Dropped steps; the kept history and events | `src/fold.rs` (`go_back`, `kept_steps`), `src/history.rs` (`kept_events`) |
| Refs first, then the move | `src/restore.rs` (`save`, `go`) |
| The order of a correction, and its end after a crash | `src/driver.rs` (`before_corrected`, `finish_correction`) |
| Kept results in the replay | `src/replay.rs`, `src/scriptchooser.rs` |
| `show-build`, the handoff | `src/report.rs`, `src/record.rs` |

**Tests:** `tests/e2e_correct.rs` runs the three options end to end; `tests/correct_crash.rs` has the tests that end the driver at each step of a correction (the points `Stored`, `Corrected`, `Back` and those of `restore` in `src/driver.rs`). Unit tests are in `src/event.rs`, `src/reducer.rs`, `src/replay.rs`, `src/restore.rs`, `src/record.rs` and `src/cli.rs`.

**Corrections to the sections above**

- **Section 4.** One event, `corrected`, stands for the new version, the rewind and the option, instead of `rewound`: a crash cannot leave one without the other.
- **The open point on `--keep-changed`** is settled: the build remembers each kept result with the hash of the new arguments and the hash and lane file of the script.
- **`reset` (slice 5c)** moves head and drops no call; it gets `head.set`, and `corrected` stays as it is.

## 20. Slice 5a as built

Rules, events, messages and refusals are in `docs/m2-contract.md` section 14, how to use it in `docs/using.md` section 3 (with the recipe of a planner that returns a list).

| Part | Where |
|:-|:-|
| What a review is told of its `prompt`; `# Data`; the endings | `src/brief.rs` (`LANE_REVIEW_LEAD`, `DATA_LEAD`, `AUTHOR_ENDING`), `src/texts/role-author.md` |
| The op `author` and its result | `src/work.rs` (`Work::Author`), `src/event.rs` (`AuthorDetail`), `src/mcp.rs` (`accept_author`), `src/driver.rs` (`recheck_after_author`) |
| Schemas: well-formed, fitting, made up for the dry run | `src/schema.rs`; the same checks for the script in `src/python/lanefactory.py` |
| Data accepted and read back | `src/mcp.rs` (`wanted_data`), `src/brief_sources.rs` (`data_of`), `src/scriptchooser.rs` (`project`) |
| `--arg` | `src/cli.rs`, `src/driver.rs`, `src/checklane.rs` |
| Two gaps of slice 4c: the final check after a correction; refs written after `corrected` | `src/rules.rs` (`settle_pass`); `src/driver.rs` (`finish_correction`), `src/reducer.rs` (`refs_saved`), `src/restore.rs` (`refs_since`) |

**Tests:** `tests/e2e_author.rs` has each argument, field and way to fail, live and on replay, and the corrections of such builds; `tests/script_crash.rs` kills a lane over the list of an author (`planned.py`) at every event; `tests/briefs.rs` pins the wording; the gaps of 4c are in `tests/e2e_correct.rs` and `tests/correct_crash.rs`.

**Corrections to the sections above**

- **Section 3, `accepted`.** The first version gave its `prompt` to the changes only. In a lane that works in parts each part's review then judged the whole goal and blocked what later parts were to do.
- **Section 3, `schema`.** The root needs `type` `object`, since `data` of the `result` tool is one. Properties it does not name are allowed. At most 8,000 bytes: it is in the brief uncut.
- **`data` of a change** is there only with a `schema`; what a session puts there unasked is not given to the script.
- **`by`** is checked by name when the call is made. `review` has none.
- **An `author` with a trace after its result** stops the build although the result is good: what a session leaves without saying so is for the user to see. The resume keeps it under a ref and does not ask the session again.
- **Arguments** belong to the build. A corrected script gets the same ones.

## 21. Slice 5b as built

Rules, events, messages and refusals are in `docs/m2-contract.md` section 14, how to use it in `docs/using.md` section 3 (with the recipe "a custom command").

| Part | Where |
|:-|:-|
| The run id, the receipt, what becomes of a command's changes, its end after a crash | `src/command.rs` |
| The process: folder, environment, time limit, two output files | `src/gate.rs` (`run_command`) |
| The order of it in a build | `src/driver.rs` (`run_command`) |
| Arguments, and the fields of the result | `src/scriptchooser.rs` (`RunArgs`, `project`) |
| The op and its result in the log | `src/work.rs` (`Work::Run`), `src/event.rs` (`RunDetail`), `src/fold.rs` |
| Refs, and the size of large ones | `src/restore.rs` (`save`, `go`, `large`) |
| A command as `repair` and as an input | `src/brief_sources.rs` (`run_repair`, `run_input`) |

**Tests:** `tests/e2e_run.rs` has each argument, field, stop and commit rule, live and on replay; a driver killed in the middle of a command, and commands that leave a process behind, are there too; `tests/run_crash.rs` ends the driver at the points `Ran`, `Committed`, `Receipt` and `Moved`; `tests/script_crash.rs` kills the lane `bump.py` at every event; `tests/briefs.rs` pins the wording of a repair.

**Corrections to the sections above**

- **Section 3, `run`: "at least once" was too weak for the repository.** A crash between the commit and its record would have made the change twice. Now the command starts at the clean recorded head each time, after a resume has stopped what an earlier try left running, and a receipt, stored before the branch moves, ends the time in which it runs again. For effects outside, at least once stays the promise, and the run id is the key.
- **New files without `commit`** are saved and removed: a file left behind would have reached the tests of a commit that does not have it.
- **A changed tracked file without `commit`** stops the build only after exit 0. A failed command may leave anything; it is saved and taken back.
- **Section 7, `migrate`,** runs since 5c.
- **The leftovers of 5a:** lanes in parts end with `accepted(lane, change_first=False)`, since a rejecting `lane.review("whole")` stopped the build with nothing repaired; the lead-in of a narrowed review names the design beside the goal; an `enum` compares numbers by value; the search for misfits of data stops at the most it reports.
- **The final check after a correction** (section 20): only one that rejected or failed is made again. One that passed counts as any passed check of the final commit.

## 22. Slice 5c as built

Rules, event, order and refusals are in `docs/m2-contract.md` section 14, how to use it in `docs/using.md` section 3 (with the recipe "two attempts"). With it slice 5 is complete.

| Part | Where |
|:-|:-|
| Which commits are targets; a reset that was cut off is not passed over | `src/rules.rs` (`reset_target`, `settle`), `src/fold.rs` (`recorded_head`) |
| The event and the result | `src/event.rs` (`HeadSet`, `ResetDetail`), `src/fold.rs` (`head_set_problem`, `reset_problem`), `src/reducer.rs` (`set_head`) |
| The order of it: ref, event, branch and worktree, result | `src/driver.rs` (`run_reset`), `src/restore.rs` (`save`, `go`) |
| The argument, and what the script is told | `src/scriptchooser.rs` (`ResetArgs`, `project`) |
| The line below the call; reviews and checks of the head in the reports | `src/report.rs` (`ResetLine`), `src/record.rs`, `src/fold.rs` (`reported_review`) |

**Tests:** `tests/e2e_reset.rs` has the targets, the refusals, `--from` around a reset and what counts at a commit reached again; `tests/reset_crash.rs` ends the driver at every point of a reset, also of the one that completes it; `tests/script_crash.rs` kills `migrate.py` and `attempts.py` at every event.

**Corrections to the sections above**

- **Section 3, `reset`.** The target is the base or a head of the kept history; a commit that only a saved ref holds, or only a dropped call had, is none.
- **Section 4, rule 3.** A call without a result can be replaced by another one, but not a `reset` whose `head.set` is in the log: the head has moved and the script does not know it.
- **Section 5.** The evidence needed no change: checks and reviews were already kept per commit. The reports did, since they spoke of the newest review and check, which after a reset may be those of the attempt that lost.
- **Section 7, competing attempts.** The judge names an attempt, not a commit: a name is easier to get right, and the script has the commits.

## 23. Slice 6a as built

`feature`, `direct` and `skeleton` are the scripts of section 7, `skeleton` being `direct` with three attempts. `--lane NAME`, the profile's `lane` and the default start them through the path of any other lane. Rules and messages are in `docs/m2-contract.md` sections 8 and 14, the changes a user notices in `docs/using.md` section 3.

| Part | Where |
|:-|:-|
| The built-in lanes; whether a lane may review | `src/lanes/*.py`, `src/script.rs` (`BUILTIN`, `FrozenScript::builtin`, `may_review`) |
| The start by name; the two warnings | `src/driver.rs` (`prepare`, `ScriptLane::builtin`) |
| `check-lane` of a built-in, `--print` | `src/checklane.rs` (`named`, `print`), `src/cli.rs` |
| The runtimes and reviewers of a build, without the blocks of a lane | `src/profile.rs` (`runtimes_defined`, `runtime_check`, `with_machine_reviewers`), `src/setup.rs` |
| The words for what a step does | `src/work.rs` (`BlockType`, `Work`, `RunsAs`) |

**Tests:** the end-to-end tests of the default lanes run on the scripts. `tests/e2e_start.rs` starts each by name, by profile and by default; `tests/script_crash.rs` kills each at every event; `tests/check_lane.rs` checks and prints them, and holds `feature` and `direct` equal to the files in `tests/fixtures/lanes`; `tests/script_routes.rs` holds the routes of all three against a recorded file. The test programs, one after another on the same machine (24 cores, shared), took 176 s before this slice and 183 s after it; 8 s are the kills of the three lanes.

**Corrections to the sections above**

- **Section 17's table** is the difference between a build of an older version and one of this, for every lane. Four rows are in the guide by name: the rounds, a check that cannot run, the review of `direct`, the session limit.
- **Two more differences** that the table does not have. With a lane file, a stop at a runtime that does not start prints the `error:` line, or the error object with `--json`, as every stop of a script does; a build started with a built-in lane prints its final line, as a TOML build did, and the error on stderr. What a review session leaves after its result is kept under a ref and the build passes at the reviewed commit; a TOML build stops there until someone cleans the worktree.
- **`build.created.lane` of a built-in lane** is its name, as before, not the name of a file. Who reads the final line sees no change.
- **Section 11, `profile.rs`.** "Every lane that calls `review`" is decided from the text of the lane's folder. A dry run cannot say it: it takes one way through the script. So a lane that has the word and never comes to it freezes reviewers it does not use.
- **Section 11, `setup.rs`.** With the definitions of all classes come their runtimes: a build whose profile puts `scout` on Codex needs `codex`, whatever its lane calls. A profile that is to do without Claude Code names a runtime for all four classes; with two `[[reviewers]]`, which exclude `[classes.reviewer]`, for the other three and both reviewers.
- **The dry run at the start** is left out for a built-in lane: the tests make it once for all.

## 24. Slice 6b as built

A lane is a Python script and nothing else: the parser of TOML lanes, their files, the list chooser and `lane.json` are gone. What an older `build.created` means is in `docs/m2-contract.md` section 4.

| Part | Where |
|:-|:-|
| The refusal of a build without a script, by `resume-build` and `cancel-build` | `src/builds.rs` (`load_to_change`, `LoadError::TomlLane`), `src/cancel.rs` (`lock_and_load`) |
| Showing one | `src/report.rs` (`steps`, `next_commands`) |
| No new one | `src/reducer.rs` (`create`) |
| Tests | `tests/e2e_v1_log.rs`, on the log `tests/fixtures/v4-feature/` |

- **One set of rules in the fold.** It applies those of a script build to every log. The log of a build of a TOML lane in the tests folds under them as well.
- **The refusal comes before the driver lock** is taken, since taking it would create `driver.lock` where there is none; "nothing written" includes that file.
- **The recheck after a review stays** (`Driver::recheck_after_review`). In a script build it matters when the record step of an admitted ending is run again: the script is not asked then and nothing is put back, so a changed worktree has to stop the build there.
