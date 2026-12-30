---
description: How a person or an agent uses `lanefactory` - setting up a repository, writing the goal file, picking the lane, printing a built-in one, running start-build in the background, reading the final line and exit codes, answering a question, continuing, cancelling, writing and checking your own lane, the automatic merge and merging by hand, primer and ignore-file advice, safety and known limits
read_when: about to hand a code change to `lanefactory`, or acting on the exit code and final line of a build
skip_when: you need the exact rules of commands, events or briefs (docs/m2-contract.md, docs/m1-contract.md)
lifecycle: draft
---
# Using `lanefactory`

`lanefactory` takes a goal for a code change and carries it through coding-agent sessions
on a branch of its own: a written design, the implementation, your tests and an independent
review (in the order section 1 describes under `quick_check`), and repairs when the tests or the review reject the change. After a pass it tries
once to merge the branch into the target branch (section 6); it gives up, with the branch
intact, whenever that is not clean and simple, and it never resets or aborts anything in
your checkout. It ends with an exit code and a final line that names the branch, its
commit, the merge result and the next command to run.

The rules behind each step are in `docs/m2-contract.md`; this page is the working guide.

## 1. Once per repository

Commit `.lanefactory/profile.toml` on the branch you build from (the target branch):

    schema = 1
    # lane = "direct"                  # optional: feature (the default), direct, skeleton or your own (section 3)
    # domain = "api"                   # optional: how build ids start (default: the name of the repository folder; section 4)
    # env_file = ".lanefactory/env.sh" # optional: variables for sessions and tests (below)
    # step_timeout_m = 90              # optional: the time limit of one session, in minutes
    # cache_paths_allowed = ["tests/fixtures/pyc"] # optional: cache files a commit may add (section 8)
    # merge = false                    # optional: no automatic merge after a pass (default: merge)
    # merge_tests = true               # optional: run the tests again on a rebased commit before it is merged (default: false)
    # max_sessions = 30                # optional: the session limit of a build (default 12)
    # max_cpus = 8                     # optional: the most CPUs of each test command and session (default 8, below)
    # quick_check = ["python3", ".lanefactory/select-tests.py"] # optional: a quick test command for the worker (below)

    [[tests]]
    run = ["cargo", "test", "--quiet"] # an argument list, run with no shell
    kind = "cargo"                     # optional: generic (the default) or cargo
    # timeout_s = 600
    # evidence = "full"                # optional: full (the default) or selected (below)

    # [classes.reviewer]               # optional: runtime, model and effort per class
    # runtime = "claude-code"          # or codex (below)
    # model = "fable"
    # effort = "high"

    # [[reviewers]]                    # optional: one or two reviewers (below)
    # name = "claude"
    # agent = ".claude/agents/reviewer.md" # optional: a Claude Code agent file (below)

- `[[tests]]` entries run in order in the build's worktree after each change; the first that
  does not pass decides. `kind = "cargo"` lets the repair brief show a digest of the failing
  tests and compile errors with their `file:line`; `generic` finds failures by keywords.
  `evidence = "selected"` is for a command that runs only some tests ("Selected tests in the
  check" below).
- Classes: `author` writes the design, `worker` implements, `reviewer` reviews. The defaults
  come with the tool (author and reviewer `fable` / `medium`, worker `opus` / `medium`).
  Classes on one model and one effort share the whole cached start of a session; another
  effort on the same model still shares the system prompt and tools but writes the last
  block (about 630 tokens) again. A profile that wants the most cache reuse sets all three
  to one model and one effort.
- `step_timeout_m` is the wall-clock limit of each session (1 to 1440 minutes, default 90).
  A session that runs out of time ends the build `limit` with `limit: time` (exit 4); a
  plain `lanefactory resume-build <id>` continues it (section 4): the step runs again as a
  new session that finds the stopped session's work in the worktree, under the same limit
  (the profile is frozen at the start of the build). A hung session is noticed only after
  the limit, so a lower value suits a lane of short sessions.
- `merge` (default `true`): after a pass the build merges into the target branch (section
  6). `merge = false`, or `start-build --no-merge` for one build, leaves the merge to you.
- `merge_tests` (default `false`): when the target moved during the build and the branch was rebased
  onto it without a conflict, the merge goes ahead without another test run. `merge_tests = true`
  runs the full `[[tests]]` on the rebased commit first and merges only what passed; section 6 says
  when to set it. Like `merge`, it is fixed when the build starts.
- `max_sessions` (1 or more, default 12) bounds the sessions of a build, whatever its lane;
  `--max-sessions N` overrides it for one build.
- `max_cpus` (1 or more, default 8) bounds the CPUs of each step of a build ("Priority and CPUs"
  below). Like the rest of the profile it is fixed when the build starts.
- A guard refuses the pushes a Claude Code session tries by mistake. It is no security boundary;
  D87 in `docs/decisions.md` lists the ways through. With it git also refuses any `fetch`,
  `ls-remote` or `git submodule update --init` inside the repository (`transport '...' not
  allowed`), and ssh anywhere. A repository that needs submodules, or a dependency over ssh,
  gets them in its environment file, which runs without these limits, as the tests do.
- `quick_check` is the argument list of a command that tests only what a change affects; the
  worker is told to use it while it works ("A quick test command" below). It also changes the
  order of a build: with it a change is reviewed first, and the full `[[tests]]` run on the
  commit the review accepted.
- Every lane is a Python script, so every build needs `python3`, 3.9 or later, on the `PATH`.
- `start-build` needs the runtime of every class and of every reviewer the profile names, also
  when the lane does not use it. With two `[[reviewers]]` the class `reviewer` does not count.
- Add a primer, `.lanefactory/primer.md` (section 7), and check the ignore file (section 8).

### Priority and CPUs

So that builds leave the machine usable, on Linux:

- **Everything a build starts runs at the lowest CPU priority** (nice 19): tests, sessions, the
  environment file, Git, and all their children. `start-build` and `resume-build` lower
  themselves first; the other commands do not. There is no key for it.
- **Each test command, `run` command and session, and the environment file while it is sourced,
  runs on at most `max_cpus` CPUs**, with all its children. They are the least busy ones when the
  process starts, and stay the same until it ends. That spreads builds over the machine, but two
  can still share CPUs. Two reviewers that work at the same time have `max_cpus` each. A number
  above what the machine allows means all allowed CPUs. Most build tools (cargo, dotnet, Gradle, `node --test`) take
  their default parallelism from it.

What the limits do not do:

- They bound CPUs, not the number of processes and not memory. An explicit `-j12` still starts 12
  processes, on 8 CPUs.
- A step can take longer than on the whole machine. The time limits are as before, so a test entry
  may need a larger `timeout_s`, or the profile a larger `max_cpus`.
- They hold for each step of each build. Nothing limits several builds together.
- A server outside the build that a test command only talks to, such as a database or a container
  daemon, is not covered: its work runs at its own priority, on its own CPUs.
- Where the kernel groups processes by session (autogroup) and the cpu cgroup controller is not in
  use, a nice value counts only among the processes of one session, not against other sessions.
- The Kotlin compiler daemon is shared too, and the variables below do not turn it off: a Gradle
  build that finds one running compiles in it. To keep that work in the build, put this in the
  environment file: `export GRADLE_OPTS="$GRADLE_OPTS -Dorg.gradle.project.kotlin.compiler.execution.strategy=in-process"`.

When a limit cannot be set, the build goes on without it and says so in one warning on stderr.

Test commands, sessions and the environment file also get these variables. The first three keep the
work out of compiler and build servers that other processes share, and leave none behind:

| Variable | Value |
|:-|:-|
| `MSBUILDDISABLENODEREUSE` | `1` |
| `UseSharedCompilation` | `false` |
| `GRADLE_OPTS` | the value `lanefactory` was started with, if any, then `-Dorg.gradle.daemon=false` |
| `PYTEST_XDIST_AUTO_NUM_WORKERS` | the number of CPUs the step gets |

A value the environment file sets for one of them wins as it stands; nothing is added to its
`GRADLE_OPTS`. To keep yours and the default, write `export GRADLE_OPTS="$GRADLE_OPTS -Xmx2g"`.
`unset` in the file does not take one away; set another value instead.

### The environment file

`env_file` names a shell file, sourced with `sh` in the build's worktree before the runtime
is looked up. **Every variable it assigns or exports reaches every session, on both
runtimes, and every test command, whatever the value is**, except for Claude's login ("Who gets
Claude's login" below) and the cases listed next.
This holds for `export NAME=value`, `export NAME`, a plain `NAME=value`, and the same lines in
a file it sources with `.`.
To pass on a variable of your own environment, with a default when it is not set, write:

    export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"

The file sees only these variables of the environment `lanefactory` was started in: `PATH`,
`HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `TZ`, `TMPDIR`, `TERM`, `LC_*` and `XDG_*`, and the
four of "Priority and CPUs" above. The test commands get them too. A session gets only `PATH`, `HOME`, `USER` and those four without your help
(with Codex also `CODEX_HOME`), and a fixed `LANG` and `TERM`; what the file does not set
stays out.

What does not work:

- A line that sets nothing when the variable already has a value: `: "${NAME:=default}"`,
  `[ -n "$NAME" ] || export NAME=default`, or only using `$NAME`. The session then lacks the
  variable. Use the form above, with no condition around it.
- Naming a variable that is not in the list, such as `export MY_TOKEN`: the file does not
  see it. Give it a value in the file.
- A plain `NAME=value` after `set +a` in the file, when the value is the one the variable
  already had. Write `export NAME=value` there.
- An export that depends on a command seeing the variable, such as
  `if printenv NAME >/dev/null; then export NAME; fi`: it is lost without a message when the
  value is unchanged (the reason follows). Test it in the shell: `if [ -n "$NAME" ]; then`.
- Names that are not yours to set. `PWD`, `OLDPWD`, `SHLVL` and `_` belong to the shell and
  never count. `LANEFACTORY_*` is never passed on. Claude Code sessions also ignore
  `BASH_DEFAULT_TIMEOUT_MS`, `BASH_MAX_TIMEOUT_MS`, `FORCE_PROMPT_CACHING_5M`,
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY`, `MCP_TIMEOUT` and `MCP_TOOL_TIMEOUT`, which `lanefactory` sets itself.

The file is usually sourced twice in a row, because a shell does not say whether a variable
was inherited or exported again with the same value. It is also sourced again on a resume
and before some later steps. So it should have no side effects: one that starts a service or
appends to a file does so each time. The values are those of the first of the two sourcings.
In the second one, commands the file runs do not see the inherited variables whose value the
file leaves as it was (except `PATH`, `HOME`, `USER` and the four) until the file exports them; the file
itself still does. A file that decides what to export by such a command can lose a variable, or
add one with the inherited value: `if ! printenv NAME >/dev/null; then export NAME; fi`.

When the second sourcing fails or runs out of time, the build goes on and one line on stderr says
`second sourcing: ... failed (<status>)` or `second sourcing: ... took longer than its time limit`: variables exported with an unchanged value are then missing in the
sessions. When the first one fails, so does the build. Both together may take 60 s. What the
file prints is never shown, since it may hold a value: an error names only the file and the
exit status. To see why a file fails, source it yourself in the project: `sh -c '. ./FILE'`.

**Who gets Claude's login.** The file can choose the Claude account of the builds, for example with
`export CLAUDE_CODE_OAUTH_TOKEN=...`. These variables carry such a login:
`CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`,
`CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`, `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`,
`CLAUDE_CODE_SESSION_ACCESS_TOKEN`, `CLAUDE_CODE_CLIENT_KEY_PASSPHRASE`, `ANTHROPIC_API_KEY`,
`ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_IDENTITY_TOKEN`, `ANTHROPIC_IDENTITY_TOKEN_FILE`,
`ANTHROPIC_AWS_API_KEY`, `ANTHROPIC_FOUNDRY_API_KEY`, `ANTHROPIC_FOUNDRY_AUTH_TOKEN` and
`ANTHROPIC_CUSTOM_HEADERS`.

- Every Claude Code session gets them, after a resume too, with everything it starts itself: the
  shell commands of the agent and so also the quick check a Claude Code worker runs.
- No Codex session gets them, nor `codex login status`, a test command, a merge test, a `run`
  command of a lane or a Git call `lanefactory` makes. Nothing is printed about it.
- It makes no difference whether the machine config or the profile names the file. Only one file is
  used, that of the machine config if it names one; the other counts only if that file sources it.

If the tests of your project call the Anthropic API, a key set as `ANTHROPIC_API_KEY` in the file
does not reach them. Set it under a name of your own, and give it to the test command in the profile:

    export MYPROJECT_ANTHROPIC_KEY="$(cat "$HOME/.config/myproject/api-key")"

    [[tests]]
    run = ["sh", "-c", "ANTHROPIC_API_KEY=\"$MYPROJECT_ANTHROPIC_KEY\" make test"]

A name of your own reaches every session and command, like any other variable, and Claude Code does
not take it for its login.

### Codex

Any class can run on the Codex CLI, for example the reviewer, with the worker on Claude Code:

    [classes.reviewer]
    runtime = "codex"

Install the Codex CLI (tested with codex-cli 0.175.0) so that `codex` is on the `PATH` of
the build, and log in once with `codex login`. If your login lives in another folder than
the default, set `CODEX_HOME` for `lanefactory` or in the environment file. A build that
uses Codex checks both before its first session: `runtime codex not found on PATH`, or
`codex is not logged in` when `codex login status` exits non-zero in the session's environment.
Claude's login variables in the environment file reach neither the check nor a Codex session.
A check that did not end within its time limit, or was ended by a signal, is reported as that:
`codex login check did not end within its time limit`, `codex login check was ended by signal <n>`.

The defaults are `gpt-6.3-astra` / `medium` for `worker` and `reviewer`, `gpt-6.3-astra` /
`high` for `author` and `gpt-6-luna` / `low` for `scout`; `model` and `effort` (`low`,
`medium`, `high`, `xhigh`, `max`, or `""` for none) override them. The review runs in Codex's
read-only sandbox; every other step may write to the worktree and the repository's git
folders. The network is off, so tests that need it fail inside a Codex session.

A Codex session does not end at its accepted result but one request later; one that is
still running after 120 s is stopped, and the build goes on.

Not supported yet:

- resuming a Codex session: `resume-build` starts a new one, as it does for Claude Code;
- prices, and usage per request: `show-build` gives a Codex session's token totals only,
  and with `--json` its `requests` and `first_request` are null;
- the shell-call cap (`wait_window_s` has no effect on a Codex session);
- a tool allow-list or deny list: Codex has none, so reading credential files is not
  blocked, and `git push` is stopped only by the network being off;
- network access in the sandbox;
- Codex's `--output-schema` and its subagents;
- stopping the session at the moment its result is accepted;
- a check of the installed Codex version.

The shared rules every session gets still use the names of Claude Code's tools.

### Two reviewers

`[[reviewers]]` gives each review step two sessions that work at the same time, for example one on Claude Code and one on Codex:

    [[reviewers]]
    name = "claude"

    [[reviewers]]
    name = "codex"
    runtime = "codex"

- `name` is required: a lower-case letter, then lower-case letters, digits or `-`, at most
  32 characters, each name once. `runtime`, `model` and `effort` are optional and default to
  the `reviewer` class of that runtime. At most two entries. `[[reviewers]]` and
  `[classes.reviewer]` cannot both be set.
- Both get the same brief for the same commit, except that the text of an agent file is only in
  the brief of the reviewer whose entry names it ("Agent files" below). Neither is told what the
  other found in this round. A pass needs an `ok` from both. A blocking finding from either sends the
  commit back to `implement`; the repair brief shows the findings of both, each with its
  reviewer, and then both review again.
- When one of them ends without a result, the step ends without one, unless the other found
  something blocking. It then runs again with both, or the build stops, by the same rules as
  with one reviewer. A usage limit of either one stops the build (`limit: usage`), again
  unless the other found something blocking.
- Each reviewer may report four blocking findings instead of eight. Findings are not merged:
  what both report is listed twice, and the counts are sums.
- The cost is two sessions per review round, also in every round after a repair. The round
  takes as long as the slower one. In the lane's session limit it counts as one session.
- Both work in the build's one worktree. A reviewer that leaves a file there blocks the
  result of the other until the file is gone.
- `show-build` and the handoff list each reviewer with its session and result. Its files are
  in its own folder in the step folder (`steps/05-review-a1/codex/`).
- One entry is the same as `[classes.reviewer]` with its keys, but only an entry may name an
  `agent` ("Agent files" below). A lane that never calls
  `review` (`direct`, `skeleton`) runs as without the key, and `start-build` warns.

To have the same reviewers in every repository on a machine, put the entries, with the same
keys and rules except `agent`, in the machine config:
`$XDG_CONFIG_HOME/lanefactory/config.toml`, else `~/.config/lanefactory/config.toml`:

    [[reviewers]]
    name = "claude"
    model = "opus"
    effort = "xhigh"

    [[reviewers]]
    name = "codex"
    runtime = "codex"
    model = "gpt-6.3-astra"
    effort = "medium"

- The repository wins as a whole: they apply only when the profile has neither
  `[[reviewers]]` nor `[classes.reviewer]`. Nothing is merged. A repository opts out by
  setting either one.
- They apply to every lane that calls `review`. The others (`direct`, `skeleton`) ignore them:
  no warning, and no need for a runtime that only they use.
- `start-build` writes them at the end of the build's own copy of the profile
  (`profile.toml` in the build folder), under a comment that names the machine config. A
  later change of the machine config does not change a build that has started.
- `start-build` refuses a mistake in them, in any lane, and names the machine config file.
  `resume-build` refuses it too, until the file is corrected.

### Agent files

A repository that has a Claude Code agent file can use it as a reviewer or as the worker. One
line in the profile names it by its path in the repository:

    [classes.worker]
    agent = ".claude/agents/coder.md"
    model = "opus"                       # wins over the file's model

    [[reviewers]]
    name = "general"

    [[reviewers]]
    name = "api"
    agent = "services/api/.claude/agents/reviewer.md"

- The file's text goes into the brief of that session, as `# Agent`. A reviewer's file serves
  `review`, the worker's file `change`, repairs included. The session still gets the goal and the
  rest of the brief and ends with a typed result; a report format the text asks for does not count.
- The file is read at the base commit, and the build keeps its own copy. A build that edits its
  reviewer's file is reviewed by the old text; the edit counts from the next build after the
  merge. A file that is not committed is refused.
- `start-build` prints a line for each entry with an agent: the model, effort and tools in force,
  what of the file was left out, and what the profile replaces. `show-build` lists the files and
  the sessions that got one.

Which fields of the file count:

| Field | In a build |
|:-|:-|
| `name`, `description` | must be there, as Claude Code asks; otherwise unused |
| `model`, `effort` | used, unless the profile's entry sets its own; without either the class's default |
| `tools`, `disallowedTools` | used, within Bash, Read, Write, Edit, Glob and Grep; other tools are left out. `Bash(git log:*)` stands for all of Bash |
| `hooks`, `skills`, `mcpServers`, `initialPrompt` | refused when not empty: use a copy of the file without them |
| any other, for example `permissionMode`, `memory`, `maxTurns` | left out and named by `start-build`, also a misspelt one; only `color` is ignored without a word |

- **A reviewer needs Bash** and Read: it reads the rest of a long diff with git. A file that lists
  only `Read, Grep, Glob` is refused until Bash is added. A worker needs Bash, Read, and Edit or
  Write. No file gives a session more than it has without one.
- **A folder's reviewer** is the agent file in that folder, as `services/api` above. It runs in
  every review and is given the whole change, but its text looks at its own folder. Pair it with
  a general reviewer, an entry without `agent`, so that the rest is looked at too.
- **The file says what to look at, not what blocks.** A breach of its rules is a finding; whether
  that blocks follows from the review rules or from your `--review-brief`, not from words like
  "must fix" in the file.
- The text may have 16,000 bytes. `agent` works with the runtime `claude-code` only, not in the
  machine config and not for `author` or `scout`; agents of the home folder are not looked up.
- A build that uses `agent` cannot be read by an older `lanefactory`: finish or cancel it before
  going back to one.

### A quick test command

If your repository has a tool that picks the tests a change affects, name a command for it in
the profile, above the first `[[tests]]`:

    quick_check = ["python3", ".lanefactory/select-tests.py"]

- The brief of every change step, repairs included, then gives the command. The worker runs it
  from the worktree root after an edit. After a `fail` it repairs, or says in its summary why the
  failure is not from its change. When the command gives no answer, or no test is affected, the
  worker runs the tests that cover the change and names them in its summary.
- The answer is advice for the worker only. lanefactory does not run the command, does not
  record its answer and takes it as evidence for nothing.
- **The order.** With the key the lane `feature`, and `accepted(lane)` in a lane of your own, have a
  change reviewed before the full `[[tests]]` run: change, review, tests on the commit the review
  accepted. That holds for the first change and for every repair, whatever the command answered.
  Without the key it is change, tests, review. Reviews reject far more changes than tests do, so
  this saves the test runs on commits that are rejected anyway.
- A pass needs the same as before: the full tests passed and all reviewers accepted, both on the
  final commit. When the tests reject an accepted commit, the repair is reviewed and tested again;
  that does not count as one of the three rejected reviews.
- A build that ends because the reviews kept rejecting may have no full test run on its last
  commit. The final line, `show-build` and the handoff then say `tests: none` (section 5).
- The order is fixed when the build starts, like `merge`.
- An empty list, an empty program name or another type is refused when the profile loads.
- **Install first, then change the profile.** A lanefactory older than this key refuses a
  profile that has it. A build in progress keeps the profile it started with.
- Codex sessions have no network, so a tool reached that way may be unavailable there.

The command is usually an adapter: a small script, committed in the repository, that calls the
tool and prints one report. The rules of the report are in `selecting-gate.md`, section 1. This
example is for a made-up `your-tool --json` that prints an object like this one:

    {"ran": 214, "failures": [{"test": "FooTests.Bar", "message": "expected 3, found 4", "at": "tests/FooTests.cs:41"}],
     "untested": ["src/Baz.cs"]}

A `partial` report names every file without a test; only when it would be longer than 256 KiB
are names left out, and the summary then says how many. A `fail` report lists at most 20
failures. Keep the script's timeout below `wait_window_s` (200 s by default), the longest a
worker's shell call may take, so that the report comes before the call is cut off.

```py
import json
import os
import subprocess
import sys

LIMIT = 256 * 1024 - 1                    # bytes of the report, without the newline of print


def report(verdict, tests, summary, findings=()):
    return {"gate_schema": 1, "verdict": verdict, "tests": tests, "summary": summary, "findings": list(findings)}


def size_of(value):
    return len(json.dumps(value))         # characters are bytes: json.dumps writes ASCII only


def that_fit(items, room, extra=0):
    """The items that fit in `room` bytes, each with `extra` bytes around it."""
    kept = []
    for item in items:
        size = size_of(item) + extra
        if size <= room:
            kept.append(item)
            room -= size
    return kept


def partial(ran, untested):
    head = f"files without a test ({len(untested)}): "
    whole = report("partial", ran, head + ", ".join(untested))
    if size_of(whole) <= LIMIT:
        return whole
    rest = report("partial", ran, head + f"and {len(untested)} more not listed")
    # In the summary a name has a comma and a space in place of its two quotes: no extra bytes.
    names = that_fit(untested, LIMIT - size_of(rest))
    names.append(f"and {len(untested) - len(names)} more not listed")
    return report("partial", ran, head + ", ".join(names))


def ask():
    try:
        done = subprocess.run(["your-tool", "--json"], stdout=subprocess.PIPE, timeout=150)
    except FileNotFoundError:
        return report("unavailable", None, "your-tool is not installed")
    except subprocess.TimeoutExpired:
        return report("unavailable", None, "your-tool gave no answer in 150 s")
    answer = json.loads(done.stdout)      # not JSON: a crash, exit code 1 and no report
    ran, failures, untested = answer["ran"], answer["failures"], answer["untested"]
    if failures:
        found = [{"text": f"{f['test']}: {f['message']}"[:500], "where": f["at"]} for f in failures[:20]]
        shown = that_fit(found, LIMIT - 1000, extra=2)
        listed = f" ({len(shown)} listed)" if len(shown) < len(failures) else ""
        return report("fail", ran, f"{len(failures)} of {ran} tests failed{listed}", shown)
    if untested:
        return partial(ran, untested)
    if ran == 0:
        return report("partial", 0, "no test is affected by the change")
    return report("pass", ran, f"{ran} tests passed")


result = ask()
text = json.dumps(result)
if len(text) > LIMIT:
    sys.exit("the report is too long")    # broken: exit code 1 and no report
if os.environ.get("LANEFACTORY_GATE_OUT"):
    with open(os.environ["LANEFACTORY_GATE_OUT"], "w") as out:
        out.write(text)
print(text)
sys.exit(1 if result["verdict"] == "fail" else 0)
```

Print the report once, at the end, and let an error the script does not expect end it with a
traceback: exit code 1 without a report is a broken command, never a failing test.

### Selected tests in the check

The same kind of command can also reject a bad change before the full tests run. Give it an
entry above them:

    [[tests]]
    run = ["python3", ".lanefactory/select-tests.py"]
    evidence = "selected"

    [[tests]]
    run = ["cargo", "test", "--quiet"]

- Its `fail` rejects the check at once and goes to the repair. Everything else goes on to the
  full tests: `pass`, `partial`, `unavailable`, and a command that is broken in any way. Only
  full entries make a pass, so a full entry must follow; `kind` is not for a selected entry.
- The command must write its report to the path in `LANEFACTORY_GATE_OUT`, as the example above
  does, and must leave the worktree as it found it.
- In a check the change is already committed and the worktree is clean. The command must compare
  with the build's base commit, which is in `LANEFACTORY_BASE`; one that looks for uncommitted
  changes finds none. A session that runs the command as `quick_check` may not have the variable.
- A selected entry decides at most one check of a build. After that the build runs the full tests
  only, so a wrong failure takes one repair session. That session may answer without a commit when
  the change did not cause the failure.
- If the command changes tracked files, the check fails, which ends a built-in lane. Continue with
  `lanefactory resume-build <id> --from CALL`, where CALL is the id of the failed check as
  `show-build` shows it (`verify`, or `verify#2` after a repair): the entry then stays out. An
  earlier id would drop the repair made since.
- **Keep the entry only when it saves more time than it costs.** Its time is added to every check it
  does not reject. The `selecting` counts and the times in the handoffs of a few builds show
  whether it does. Where the full tests are quick, `quick_check` alone is enough.
- A lanefactory older than this key refuses a profile that has it.

The exact rules are in `selecting-gate.md`, section 2.

## 2. Write the goal file

Write the goal to a file and pass it with `--goal-file`. Put in it:

- what is wanted, in the words of whoever asked for it; do not narrow or reinterpret it;
- what a fresh session needs to start: the files or modules involved, how to reproduce a
  bug (command, input, expected and actual output), constraints (compatibility, style, what
  must not change), and what "done" means if the request leaves it open.

Each session starts with no memory of your conversation. It gets the goal, the primer and
the repository. Anything the goal leaves open, the design step either decides or asks you
about (section 5). A brief carries at most 8,000 characters of the goal; a longer goal is
cut there, and the session is told where the whole file is.

## 3. Pick the lane

- `feature` (the default): design, change, test, review; up to five changes, and it gives up
  after three rejecting reviews. Use it for anything with behaviour to design or review: new
  features, bug fixes with some reach, refactors.
- `--lane direct`: change and test, up to four times; no design and no review, its pass says
  `review: none`. Use it for a rename, a doc or config change, or a small fix whose correctness
  the tests show.
- `--lane skeleton`: the same with three attempts, the shortest lane there is.

The lane is `--lane` if given, else the profile's `lane`, else `feature`. Both also take the
name of a lane of the repository, which wins over a built-in one of the same name; the start then
says so. The built-in lanes are Python scripts like your own: `lanefactory check-lane NAME`
prints the calls of one, `lanefactory check-lane NAME --print` the script itself.

What is different from an older `lanefactory`, whose built-in lanes were no scripts:

- **Attempts used up:** the build ends `fail` (exit 1) with the lane's reason, no longer `limit: rounds` (exit 4).
- **A test command that cannot run** (does not start, is killed, times out) stops the build, and `resume-build` runs the tests again; it no longer ends it `fail`.
- **`direct` has no review** any more; for one, use `feature` or a lane of your own.
- **The session limit** of every built-in lane is `--max-sessions`, else the profile's `max_sessions`, else 12; it was 6 for `direct` and 4 for `skeleton`.
- **The design note** is `steps/<step>/design.md` in the build folder, as `paths.design` says; it was `design.md` there.
- **An environment file that fails on a resume** stops the build (exit 1), which can be resumed again; before, the resume was refused (exit 2).

A build that an older `lanefactory` ran with one of those lanes can only be looked at:
`show-build` shows it, `resume-build` and `cancel-build` refuse it with exit 2 and change
nothing. Its branch and worktree stay; take over what is there by hand, or start the goal again.
One that is not finished, or that ended `limit: sessions`, still counts when `resume-build` is
given no id: name the build you mean if it says that there are several.
Finish or cancel such builds with the older `lanefactory` before you install this one. A log of
version 1, 2 or 3 (this one writes version 4) is refused by `show-build` too.

### Write your own lane

A lane is a Python file that says what comes next; lanefactory runs each step, records it
and checks it. Commit it as `.lanefactory/lanes/NAME.py`: nothing else is needed. The name
has letters, digits, `_` and `-`. Five lanes ready to use or to copy are in
[`examples/lanes/`](../examples/lanes/README.md). Or start from the lane a build without `--lane` runs:

    mkdir -p .lanefactory/lanes
    lanefactory check-lane feature --print > .lanefactory/lanes/mine.py

or from this shorter one, for example `.lanefactory/lanes/careful.py`:

```python
from lanefactory import accepted


def main(lane):
    note = lane.design()                      # a session writes the design; no code yet
    accepted(lane,                            # change, test, review (or review, then test); repair until both agree
             prompt="Keep the public functions as they are.",
             inputs=[note])
    lane.finish()                             # a pass, if the engine's rules allow it
```

Check it, commit it, run it:

    lanefactory check-lane .lanefactory/lanes/careful.py
    git add .lanefactory/lanes && git commit -m "Add the lane careful"
    lanefactory start-build --goal-file goal.md --lane careful

`lane = "careful"` in the profile makes it the repository's default. A lane runs as it is in
the commit the build starts from, with all files of `.lanefactory/lanes/` beside it (no
symlinks, at most 200 files and 4 MiB), so it can import a module or read a list from there.
A lane named like a built-in runs instead of it, and the start says so on stderr.
`--lane path/to/FILE.py` runs a file that is not committed. Lanes need `python3`, 3.9 or later.

**The one rule for authors.** A resumed build runs the script again from the top, and
finished calls answer at once with their recorded results. So the plain Python between two
calls must do the same every time: no clock, no random numbers, no network, no reading of
the worktree or of files outside the lane's folder. Whatever does work goes through `lane`.
A script that asks for something else than last time stops the build.

**The calls.** The label comes first and may be left out; everything else is by keyword.

| Call | What happens | Result |
|:-|:-|:-|
| `lane.design(label="design", prompt=, inputs=)` | the `author` class writes a design note; no code changes | `note`, its text |
| `lane.author(label, prompt=, inputs=, schema=, by="author")` | any other session that changes nothing: a planner, a judge, a threat note | `data`, what the session returned (a dict; `None` when it gave none) |
| `lane.change(label="implement", prompt=, inputs=, repair=, schema=, by="worker")` | the `worker` class changes the code and commits. `repair` takes the result of a check or review that rejected, or of a `run`: its failures, findings or output go into the brief. A check that passed or a review that accepted stops the build as a script error: write `if not v.ok: lane.change(repair=v)` | `commit`, `files` (changed paths), `unchanged`, `data` (`None` without `schema`) |
| `lane.check(label="verify")` | all `[[tests]]` of the profile. A commit that passed before is not tested again | `ok`, `failures` (`gate`, `index`, `result`) |
| `lane.review(label="review", prompt=, inputs=)` | the profile's reviewers judge everything since the base commit against the whole goal, or, with a `prompt`, what the prompt says; refused when nothing changed | `ok`, `findings` (`severity`, `text`, `where`, `reviewer`) |
| `lane.run(label, ["program", "argument"], commit=, timeout_s=600)` | runs a command of yours in the worktree, no session ("A custom command" below). With `commit="message"` lanefactory commits what it changed | `ok`, `exit`, `timed_out`, `output` (stdout, at most 256 KiB), `errors` (the last 8 KiB of stderr), `path` (the file with the whole stdout), `commit` (the head after it), `files` (changed paths) |
| `accepted(lane, prompt=, inputs=, repair=, tries=5, rounds=3, change_first=True)` | change, check, review, with repairs, until both accept; with `lane.review_first` the review comes before the check. At most `tries` changes and `rounds` rejecting reviews, then `Failed`. `prompt` and `inputs` are for the changes and the reviews. `change_first=False` judges what is there first | the accepting review |
| `lane.finish(report=, review=True, merge=True)` | ends the build as a pass. Tests that did not run at the final commit run now. Refused when nothing changed, when a newest review rejected the final commit, and when none judged it: `review=False` says that this lane wants none. `merge=False` leaves the merge to you. `report` (a dict or list, up to 16,000 bytes) goes into the handoff | none |
| `lane.done("why")` | ends well with nothing changed (exit 0, or 5 when the newest check or a review rejected that state); refused when there is a new commit | none |
| `lane.fail("why")` | ends the build `fail`, exit 1 | none |
| `with lane.scope("part-1"):` | puts `part-1/` before the labels inside it | |

- `lane.goal` is the goal's text; `lane.args` has the arguments of `start-build --arg KEY=VALUE`,
  a dict of texts that cannot be changed (`int(lane.args["n"])`); `lane.base` and `lane.head` are the first and the present
  commit, to compare or for `str()`; `lane.review_first` is true when the profile has `quick_check`: review a
  change before you call `check` for it (`accepted` does). Every result also has `call`, `verdict` and `summary`.
- Labels and scope names have letters, digits, `.`, `_` and `-`. A label used again gets a
  number: `implement`, `implement#2`. The engine's own `setup`, `final-check` and `record` are refused.
- `prompt` is an instruction to the session beside the goal, at most 8,000 characters. **For a
  review it says what the review is to judge.** When it narrows the goal to a part, what the
  goal asks beyond that part is not a finding. A review without `prompt` judges the whole goal,
  so a lane that works in parts ends with one of those, best inside `accepted` (below).
- `schema` says what the `data` of a result must look like: a dict with only the keys `type`,
  `required`, `properties`, `items` and `enum`, whose root has `"type": "object"` (a list is a
  property of it), at most 8,000 bytes as JSON. The session sees it, and a result that does not fit is refused while
  the session can still correct it. A wrong schema stops the build before a session starts.
- `by` names a class of the profile, `author`, `worker`, `scout` or `reviewer`, never a model.
- `inputs` is a list of results, texts and files beside the script, as `Path("style.md")`
  (`from pathlib import Path`). A design gets a section of its own, one per call; anything else is cut at
  6,000 characters and the session is told where the whole is. The whole brief, with goal,
  `prompt` and `inputs`, holds 32,000 characters: over that the diff, the failures and then the
  goal are left out, and at last the build stops. Give a session few long inputs.
- The next review with the same label and scope after a rejection checks that round's
  findings; another label is a fresh look.
- A rejection is a value: look at `ok`. An agent that says it cannot do the work raises
  `Failed` (`from lanefactory import Failed`), which ends the build `fail` unless the lane
  catches it. A question, a limit or a broken environment stops the build without the script.
- `main` must end with `finish`, `done` or `fail`.
- `lane.reset(to)` takes work back: head, the build branch and the worktree go to an earlier commit
  (recipe "two attempts" below).
- A script can be corrected during its build (section 5, "Correct a lane script").

Another common shape, a goal in parts with one look at the whole:

```python
from lanefactory import accepted

def main(lane):
    for part in ["parser", "printer"]:
        with lane.scope(part):
            accepted(lane, prompt=f"Do only the {part} part of the goal.")
    accepted(lane, change_first=False)    # no prompt: judges the whole goal, repairs if needed
    lane.finish(report={"parts": ["parser", "printer"]})
```

Why it ends with `accepted(lane, change_first=False)`: each part was judged alone, so something
must judge the whole. A plain `lane.review("whole")` that rejects is a value nobody looks at:
`finish` is then refused, and the build stops with nothing repaired. `accepted` with
`change_first=False` judges the present head first and has it changed only on a rejection.

**Recipe: a planner that returns a list.** When the parts are not known beforehand, let a
session find them. The build keeps its answer, so a resumed build has the same list and does
not ask again:

```python
from lanefactory import accepted

PARTS = {
    "type": "object",
    "required": ["parts"],
    "properties": {"parts": {"type": "array", "items": {"type": "string"}}},
}

def main(lane):
    most = lane.args.get("most", "4")     # start-build ... --arg most=3
    plan = lane.author("plan", schema=PARTS,
                       prompt=f"Split the goal into at most {most} parts that can be made one after the other.")
    for n, part in enumerate(plan.data["parts"], start=1):
        with lane.scope(f"part-{n}"):
            accepted(lane, prompt=f"Do only this part: {part}", inputs=[plan])
    accepted(lane, change_first=False)    # the whole goal, with repairs
    lane.finish(report=plan.data)
```

Labels come from the number, since a text of an agent is no label. Give each part's session
the whole plan as an input: it then knows what the others do. Set `--max-sessions` to fit the
longest list, at least 2 sessions a part and 2 more.

**Recipe: a custom command.** `lane.run` is for work that needs no agent: a generator, an
upgrade, a search whose output a session gets. This lane updates generated code with a script of
the repository and starts sessions only to judge it, and to repair what is rejected:

```python
from lanefactory import accepted

def main(lane):
    update = lane.run("update", ["scripts/regenerate", "--all"], commit="Regenerate the parser")
    if not update.ok:
        lane.fail(f"the generator failed: {update.errors}")
    if not update.files:
        lane.done("the generated code is up to date")
    accepted(lane, inputs=[update], change_first=False)
    lane.finish()
```

- The command is a list, run without a shell (`["sh", "-c", "a | b"]` for one), in the worktree at
  the present head, with the environment of the profile's tests.
- **A failure is a value.** After an exit code other than 0, a signal or the time limit `ok` is
  false: look at it, or give the result to `lane.change(repair=update)`. `exit` is `None` when a
  signal ended it. A command that cannot be started stops the build; fix it and resume.
- **Only `commit=` keeps changes**, and only after exit 0: changed files and new ones that are not
  ignored. No change is fine: `files` is empty. Otherwise new files, and everything a failed
  command changed, go under a ref, and the worktree is clean again; ignored files stay. Without
  `commit=`, a command that ends well but changed a tracked file stops the build.
- A command never commits, moves the branch or switches it: that stops the build, with everything
  put back and its work kept under a ref.
- A command leaves nothing running: when it ends, or is stopped at its time limit, so is every
  process it started, also in the background. A process is not found, and may go on writing into
  the worktree, when it left the command's process group (`setsid`, a daemon) and either
  - changed or removed `LANEFACTORY_RUN_ID` or `LANEFACTORY_GOAL` in its environment, or
  - has an environment that lanefactory cannot read: a setuid program, or one of another user.

  Keep both variables in every background child (no `env -i`, no `sudo`), and start none of the
  second kind.
- **To act only once** on something outside the repository (a ticket, an upload), use
  `LANEFACTORY_RUN_ID` as the key: a command cut off by a crash or a stop runs again with the same
  id. Ask the other side whether that id was handled, or send it as its idempotency key. `--from`
  and changed arguments give a new id: then the command is meant to act again. The command also has
  `LANEFACTORY_BUILD` and `LANEFACTORY_CALL`. Inside the repository a change is made once.
- A command that succeeds is no test: a pass still needs the `[[tests]]` at the final commit.
- A ref with 1 MiB or more of saved files is named on stderr with its size and how to delete it.

**Recipe: two attempts.** When it is not clear which way is better, make both and let a session
that changes nothing pick one:

```python
from lanefactory import Failed, accepted

WAYS = {
    "small": "Make the smallest change that reaches the goal.",
    "clean": "Restructure first, then make the change.",
}

def main(lane):
    heads, seen = {}, []
    for name, way in WAYS.items():
        lane.reset(lane.base)                 # every attempt starts at the same commit
        with lane.scope(name):                # its own labels
            try:
                seen += [lane.change(prompt=way), lane.check()]
                heads[name] = lane.head
            except Failed:                    # this attempt gave up; the other may not
                pass
    if not heads:
        lane.fail("no attempt made a change")
    choice = {"type": "object", "required": ["best"], "properties": {"best": {"enum": list(heads)}}}
    pick = lane.author("judge", schema=choice, inputs=seen,
                       prompt=f"Compare these commits with git, each with {lane.base}, and name the better one: "
                              + ", ".join(f"{name} is {head}" for name, head in heads.items()))
    lane.reset(heads[pick.data["best"]])      # back to the winner; the other one stays under a ref
    accepted(lane, change_first=False)        # review it, with repairs
    lane.finish(report=pick.data)
```

- **Where `reset` may go:** `lane.base`, or what `lane.head` was at any earlier point of this
  build, also a commit that is not below the present head. Keep `lane.head` in a variable for it;
  the whole commit id as a text works too. Anything else, a short id or a commit found under a
  saved ref, stops the build at that line, and nothing moves.
- **Nothing is lost.** The commits left behind stay under refs `refs/lanefactory/<id>/saved/…`;
  `show-build` names them under the call (`reset: head …, was …; kept as …`). The calls stay in the
  history, and spent sessions stay counted.
- **Tests and reviews belong to a commit.** Back at one that passed, `lane.check()` runs nothing. A
  review that accepted it counts for `finish`; one that rejected it still refuses the pass, until a
  review with the same label and scope accepts that commit.
- **Give each attempt its own scope.** A review with the same label and scope goes on with the
  rounds of the attempt before, and asks whether its findings were settled.
- To drop a part that failed, keep `start = lane.head` before it, catch `Failed`, and
  `lane.reset(start)`.

A script build has a session limit: `max_sessions` in the profile (default 12), or
`--max-sessions N` for one build. Each design, author, change and review is a session, a repeated
one too; a review by two reviewers is one, a `run` or a `check` none. Two parts with a repair or two fit in 12, ten do not.

### Checking a lane

    lanefactory check-lane NAME|FILE.py [--arg KEY=VALUE]...
    lanefactory check-lane NAME --print

- A name is a lane of the repository, read from the commit a build would start from (the
  current branch), else a built-in one; a warning says when the checkout has something else. A
  file is taken as it is.
- `--print` writes the lane file that a build of that name would run to stdout, and checks nothing.
- It exits 2 with `error: FILE.py:LINE: ...` for a syntax error, a missing
  `def main(lane)`, a name after `lane.` that does not exist, an unknown keyword, or
  `lane.base` or `lane.head` written in the `inputs=` list of a call on `lane`, also on paths of
  the script that rarely run.
- Then it runs the script without agents, tests or git, with every result ok, `data` made
  up from its `schema`, an empty goal and the arguments given with `--arg`, and prints one line per call (id, operation, `file:line`) and the
  `ending:`. It repeats the run from its records, to see that the script asks for the same
  calls again.
- A problem in this dry run is a `warning:` line on stdout, and the exit code stays 0: a
  script that depends on a real result can fail on a made-up one. A script that makes no
  call for 30 seconds is stopped with a warning too.
- What the script prints goes to stderr. In a build it goes to `script/output.log` in the
  build folder.

`start-build` does the same before it makes a build: what `check-lane` refuses is
exit 2; a problem in the dry run, there with the real goal
and arguments, is a `start-build: warning:` line on stderr, and the build starts.

## 4. Start the build and wait

From inside the repository:

    lanefactory start-build --goal-file goal.md [--lane NAME|FILE.py] [--arg KEY=VALUE]... [--max-sessions N] [--target BRANCH] [--domain NAME] [--no-merge] [--review-brief TEXT | --review-brief-file F] [--json]

- Run it as a background task and wait for it to exit. It runs in the foreground until the
  build stops: minutes for a small change, longer for a feature. Do not poll. `show-build`
  is for looking at a build afterwards, or while it runs.
- The first stdout line is the build id; the last lines are the final line (with `--json`,
  one JSON object instead). The id line is plain text with `--json` too: parse the last
  line, not the whole output.
- `--target` is the branch to build from and merge into (default: the current branch).
  `--no-merge` turns the automatic merge off for this build, whatever the profile says; the
  choice is recorded when the build is created and every resume keeps it. The build branch is `lanefactory/<id>`, in its own worktree under the state root
  (`$LANEFACTORY_HOME`, else `$XDG_STATE_HOME/lanefactory`, else
  `~/.local/state/lanefactory`). Do not edit that worktree while the build runs.
- `--domain NAME` is the first part of the build id and so of the branch name; without it the profile's
  `domain` counts, else the name of the repository folder (of its parent when it is called
  `src`). It is lowercased, everything but letters and digits becomes `-`, and it is cut to
  20 characters. It changes nothing else.
- `--arg KEY=VALUE`, once per key, gives a lane script an argument (`lane.args`). A key has
  letters, digits, `.`, `_` and `-`; all together have at most 16,000 bytes. They are fixed when
  the build is created, stay the same after every resume and correction, and are kept as plain
  text in its log: no secrets. The built-in lanes read none.
- `--review-brief TEXT` tells the reviewer how strict to be, for example "The goal is fast
  iteration. Accept the change if there is no significant risk to core functionality in
  normal use." It decides what blocks: a problem it does not ask to block on is reported as
  `minor`. Only the review steps see it, in every round; the tests still have to pass. It
  is fixed when the build is created (resume keeps it), is never cut and has no length
  limit; the handoff shows it. `--review-brief-file F` reads it from a file, once, at the start.
  In a lane that never calls `review` it is unused and a warning says so.
- A new version of lanefactory can be installed while builds run. A build goes on with the version
  it started with until its driver exits; `resume-build` and new builds use the newest. Installing,
  going back and removing versions: [`CONTRIBUTING.md`](../CONTRIBUTING.md), "Smoke cases and installing from `main`".
- `lanefactory --version` names the package version and the commit the binary was built from:
  `lanefactory 0.0.1 (be95d5b)`, `lanefactory 0.0.1 (be95d5b, modified)` when its sources had
  uncommitted changes, or `lanefactory 0.0.1 (commit unknown)` when it was not built in a git
  checkout, as from a source archive. The build's log records the same text, and also that of
  another `lanefactory` that resumes the build; `show-build` and the handoff show both (section 5).

## 5. Read the final line and act on the exit code

A human final line looks like this:

    state: stopped outcome: pass verify: full merge: merged review: ok holds: none
    branch: lanefactory/<id> @ 2222222222ab
    merged: main @ 7777777777ab
    design: <state root>/builds/<id>/steps/02-design-a1/design.md
    handoff: <state root>/builds/<id>/handoff.md
    findings: 0 blocking, 1 minor

- `outcome`: `pass`, `fail`, `blocked`, `limit` (then ` limit: sessions|time|usage|no-result`, or `rounds` in a build of an older `lanefactory`),
  `done` (a lane script found that nothing needs to change), `cancelled`, or `none` for a build that stopped without one.
- `verify: full`: the tests passed at the branch commit. `review`: `ok`, `rejected`, or
  `unreviewed` (no review yet); a pass says `ok` or, without a review of its commit
  (`direct`, `skeleton`), `none`. A **verified branch** is `outcome: pass`
  with `verify: full`; a **reviewed** one also has `review: ok`.
- `tests: none (the full tests did not run on <commit>)`, right after `branch:`, appears only when a
  build of a profile with `quick_check` ended `fail` or `limit` and its last commit was never tested,
  as after three rejected reviews. Do not take that commit for a tested one. JSON: `"head_tests": "none"`.
- `usage limit: <runtime>: <message>; resets <time>` (only after `limit: usage`) names the
  runtime whose account has no usage left (`claude-code` or `codex`), with the CLI's own
  message and the reset time when they are known. The handoff has the same line.
- `question:` (blocked builds), `branch: … @ <commit>` (once the branch exists), `design:`,
  `handoff:` and `findings:` appear when they apply. `findings:` counts the findings of the
  newest review of the `branch:` commit, or without one of the newest review, for the commit that review judged, which after a later repair can be older than
  the `branch:` commit; the handoff lists each review round with its commit.
- `selecting: no result in K of N runs (<reasons>)` appears only when a selected `[[tests]]` entry
  (section 1) gave no answer in K of its N runs: `unavailable` (its tool could not answer), or the
  command broke: `spawn` (could not start), `timeout`, `signal` (was killed) or `report` (no report,
  or one that cannot be used). Such a run decided nothing: the check went on to its next entry. The
  handoff has the details.
- `merge`: `none` (no merge was tried: merge off, or the build did not pass), `merged`,
  `merged-rebased`, `not-merged`, or `attempting` (a driver died during the merge, or a
  failed merge could not be undone; see section 6). After a merge a
  `merged: <target> @ <commit>` line names the commit the target got.
  `verify`, `review` and `branch:` always describe the commit the tests passed on. After
  `merged-rebased` (and after a `merged` that needed no merge commit) the branch ref has
  moved on (to the rebased commit or the target tip) and the `branch:` commit is only in
  the build's log.
- `merge-tests:` appears only when the target had moved. `none`: a rebased commit was merged and
  no test ran on it (`merge_tests` is off, the default). `<ok|failed> @ <commit>`: the merge
  tested the rebased commit it names (section 6). After `failed`, the reason is in brackets (`exit`,
  `timeout`, `spawn`, `signal`, `worktree-changed`, or a sentence when no single test decided) and
  `see <path>` is the output of the test that did not pass, or, when no single test decided, of the
  last one that ran: that one passed, and the changed worktree was found after it;
  `target moved <n> times` says how often the target moved again meanwhile.
- `next:` names the command to run next: nothing after a merged pass, the merge by hand
  after a pass that was not merged (nothing after `merge-tests: failed`, section 6), the resume after `merge: attempting`, the answer after
  `blocked`, the resume after a stop or after `limit: time` or `limit: usage`, and after
  `limit: sessions` the resume with `--max-sessions N` (then a second
  line offers the cancel); nothing after `done`. After `fail` and the other limits it offers
  `lanefactory cancel-build <id>`, which is optional clean-up only: it changes the recorded
  outcome to `cancelled` (and drops `limit_kind`), so skip it if you report the outcome.
- With `--json`: the same as keys (`outcome`, `verify`, `review`, `branch`, `commit`,
  `merge`, `merge_commit` (null unless merged), `merge_tests` (`commit`, `verdict` `ok` or
  `failed`, `reason`, `out`, `moved`; null when a rebased commit
  was merged untested; no such key when there is nothing to say), `question`, `limit_kind`,
  `usage_limit` (`runtime`, `message`, `resets`; null unless `limit: usage`), `findings`,
  `selecting` (null when no selected entry ran, else how many `runs`, `pass`, `fail`, `partial`,
  `unavailable`, `error` and `worktree_changed`),
  `paths.design`, `paths.handoff`, `next`, …).
- With `--json`, a refusal or an error that gives no final line is one object on stdout instead of the
  `error:` line on stderr: `{"schema":1,"error":"<one line>","exit":2}`. `exit` is the exit code of
  the process (2 or 1), so a last line with the key `error` is never a build's final line.

| Exit | Meaning | What to do |
|:-|:-|:-|
| 0 | `pass`: the branch is verified (and reviewed, if the lane reviews), whatever the merge result | Read `merge:` (section 6): report it; after `merged-rebased` look at `merge-tests:`: with `none` nothing has tested the combination, which is accepted by default: go on as after `merged`; with `ok` they passed on exactly that; after `not-merged` (the reason is on stderr, a failed test also at `merge-tests:`) or `none` merge by hand, after `merge-tests: failed` (no `next:` line then) only once the combination is fixed and tested. `done`: a lane script changed nothing and says why; the handoff has its summary |
| 1 | `fail` (a session could not do it, or the lane gave up: the handoff has the reason), or an error after the build existed (for example a runtime that could not be started after three retries), or a step that ended twice in a row without a result, or a lane script that stopped (`outcome: none`) | With a final line: after `outcome: fail` read the handoff, then narrow the goal and start again; with `outcome: none` and `next: lanefactory resume-build <id>` (no handoff), fix the cause (login, `PATH`; a lane script: "A lane script that stopped" below; after two endings without a result see below) and run it. With no final line (only `error: …`, or the error object with `--json`): run `lanefactory show-build <id>` (the id is the first stdout line) and act on its `next:` line (below) |
| 2 | refused, nothing written (bad arguments, no profile, a driver already holds the build, …) | Read the `error:` line and fix the cause |
| 3 | `blocked`: a session asked a question (`question:` line) | Decide, or ask the user, then answer it (below) |
| 4 | `limit`: the sessions, the time or the account's usage ran out, or one step ended six times without a result | `limit: time`: `lanefactory resume-build <id>` (below), again if it times out again. `limit: usage`: the same command once the limit in the `usage limit:` line has reset. `limit: sessions`: `lanefactory resume-build <id> --max-sessions N`, N above the sessions used. `limit: no-result`: with `--from CALL` (below). Or read the handoff and its open findings; narrow the goal, fix by hand from the branch, or start a new build |
| 5 | `done`, but the newest check, or the newest review under a label, rejected that same commit | Read the handoff: nothing was changed, and what is there is not accepted |
| 130 | interrupted (SIGINT, SIGTERM, SIGHUP) | `lanefactory resume-build <id>` |

The handoff (`handoff.md`) is what to report from: the outcome, the design path, the
commits and diff stat, the test record, each review round, the findings the newest round
left open (its minor ones, and its blocking ones after a final rejection), and every
question and answer. A later round checks only the earlier round's blocking findings, so
the minor findings of an earlier round, which the repair may leave as they are, appear
only as a count in the round's line; read them in that round's
`<state root>/builds/<id>/steps/<nn>-review-a<k>/result.json`. When a build goes on after its
ending, `handoff.md` is the newest; the earlier ones are in `steps/<nn>-record-a<k>/handoff.md`.

**Answer a question** (exit 3), again in the background:

    lanefactory resume-build <id> --answer "Use three retries with 1 s backoff."
    lanefactory resume-build <id> --answer-file answer.txt

The answer is at most 2,000 characters, and all questions and answers of one build together
at most 6,000; an answer beyond that is refused (then cancel the build and start again with
the decisions in the goal). The step that asked runs again as a new session
whose brief carries every question and answer of the build, so it does not ask again. Each
answer allows that step one more attempt. A build that asks again gives exit 3 again.

**Continue a stopped build** (exit 130, or exit 1 when `next:` offers it):

    lanefactory resume-build <id>

It continues where the build stopped, on the same branch and worktree; a session still
running from the old driver is stopped first, and so is what a `lane.run` that was cut off left running,
also in the background; if that cannot be stopped, the resume is refused. A process that left the
command's process group and cleared its environment is not found, and processes of tests are not
stopped: after a driver that was killed outright (not stopped with SIGINT or SIGTERM), check that none of the
build is still running in its worktree before you resume. A build that stopped during setup runs
its setup again.

**A lane script that stopped** gives exit 1, `outcome: none` and an `error:` line with the
reason, the call and `FILE.py:LINE`; `show-build` repeats it as `stopped:`. After a broken
environment (a test or `run` command that does not start, a missing runtime) fix the cause and resume. For a
mistake in the script itself a plain resume stops at the same place: correct the lane.

**Correct a lane script** during its build. The build runs its own copy, so an edit of the file
does nothing until you give it to the build:

    lanefactory resume-build <id> --script fixed.py
    lanefactory resume-build <id> --from part-2/implement
    lanefactory resume-build <id> --script fixed.py --keep-changed --from part-14/implement

- `--script FILE.py` goes on with the new version. Finished calls asked for as before keep their
  results, no session runs twice. A changed argument, or a call put in or taken out before finished
  work, stops the build before new work; the `error:` line names the call, what differs and the
  commands that go on. The new version stays in force then.
- `--from CALL` drops that call and everything after it and goes on there, with or without
  `--script`. CALL is the id that `show-build` shows (`fix`, `verify#2`, `part-2/implement`).
  Branch and worktree go back to where the call began; dropped commits and uncommitted work stay
  under the refs the correction names.
- `--keep-changed` keeps the results of finished calls whose arguments changed, for example a better
  recipe that every part gets. The build remembers it for this version of the script: a plain
  resume goes on, another edit stops again. A changed order of calls is never let through.

Which one: the script raised an error or ended wrongly after good work, `--script`; the work of a
call is bad or was asked for wrongly, `--from`; only the wording changed and the old results are
still good, `--keep-changed`.

They work with a stopped build and after `limit: time` or `usage`; `--script` and `--from` also after
`fail`; after `limit: no-result` only with `--from`; after `limit: sessions` add `--max-sessions N`.
A blocked build needs its answer, or `--from`, which drops the question with its call. Not after
`pass`, `done` or `cancelled`. They work with a built-in lane too: the new version can start from
`check-lane NAME --print`. Name the build: without BUILD a failed one
is not found. Sessions of dropped calls stay counted. What is refused (exit 2) changes nothing, and after a crash a plain resume
finishes a correction that is in the log. `show-build` and the handoff list the corrections and mark
calls `dropped` and `kept`.

**A step that ends without a result**, because its session stopped without calling `result`,
runs again at once. After the second time in a row the build stops: exit 1, `outcome: none`,
and on stderr `step <step> ended twice in a row without a result; see steps/<folder>`. Read
the `stream.jsonl` in that folder (with two reviewers, in the folder of each) under
`<state root>/builds/<id>/` to see why, then continue with the command above; there is
nothing to answer. The step then has one try and one immediate retry again.

**A git lock file that a killed git command left** in the build worktree's own git folder (`index.lock`,
`HEAD.lock`) would make every later git write there fail. When a driver takes the build over, before
each step, before the lane's ending and after a `lane.run`, it removes such a file and says so on stderr:
`lanefactory: removed the git lock file <path> (no process of the build is left that could hold it)`.
When it cannot be sure, it waits two seconds and then stops (exit 1, `outcome: none`), and no session
is used up: `the git lock file <path> is there (process 1234 may hold it); when no git command runs in
<worktree>, remove it, then run lanefactory resume-build <id>`. End the process it names, often a shell
or an editor open in the build worktree, or let it finish, and resume from a folder outside the build
worktree (your own shell there counts too): the file is then removed for you.
Remove it yourself when the reason is another one, such as `it is a directory`.
A lock in the shared git folder (`config.lock`, `packed-refs.lock`, the one of the build's branch) may
belong to a git command of yours and is never removed. When a step ended twice without a result, or git
failed, while one was there, the message names it in the same way. When the setup failed on it, the
build has ended: remove the file as the reason of the setup step says, then start the build anew.

Each such try, and each one that was interrupted, uses up a session of the build once its session
started, but no attempt of the lane. So a build resumed often enough ends `limit: sessions`, and
the sixth ending without a result or by the time limit at one step ends it `limit: no-result`.

The same command continues a build that ended `limit: time` (exit 4): the step whose session
ran out of time runs again as a new session, unless the build's sessions are used up, and its brief tells it that the earlier attempt was stopped at the time limit and
may have left changes or commits in the worktree, which is kept as it was.

It also continues a build that ended `limit: usage` (exit 4): a session ended because the
account has no usage left, and no other session was started. Wait until the limit has reset
(lanefactory does not wait or resume by itself), then run the command; the step runs again,
with both reviewers in a review step with two. A resume that comes too early ends the same
way. Such a stop uses up a session of the build, but not one of the six tries of its step. A session whose end is not clearly the usage limit counts as one without a
result (above).

**Raise the session limit** of a build that ended `limit: sessions` (exit 4):

    lanefactory resume-build <id> --max-sessions 30

It continues at the call that found no session left. N must be above the sessions used,
which the refusal and `show-build` name, and holds for the rest of the build. The option also goes with an answer or a plain resume.

`pass`, `done` and `cancelled` builds are never reopened; `fail` and `limit: no-result` only as in
"Correct a lane script" above. The branch and worktree stay, so you can also take over what is
there by hand. A build that an older `lanefactory` ran with a lane that was no script is never
continued (section 3).

After `merge: attempting` (the driver died during the merge, or a failed merge could not be
undone), `lanefactory resume-build <id>` only finishes the merge attempt from the log and
Git: `merged` or `merged-rebased` when the target already holds the merge commit, else it
puts the build branch back at the verified commit and records `not-merged` (also when the
target branch or the build worktree has been deleted, as long as the build branch is at the
verified commit or gone). It runs no step and no test, does not try the merge again and needs no
runtime or environment file. When it still cannot put the branch back it exits 1 with
`the merge attempt of build <id> could not be finished: <why>` and the attempt stays open:
fix what `<why>` names (a stale `index.lock` it names, a build worktree that is not on its
branch) and run it again. `cancel-build` reconciles the same way first and then records
`cancelled` whatever the merge gave, also over a merged `pass`: to keep `pass`, reconcile
with `resume-build`.

**What a review leaves behind** in the worktree or on the branch after its result was accepted is no
part of the build: the pass is of the commit it reviewed, and the rest is kept under a ref that
stderr names.

**Cancel** a build no driver holds:

    lanefactory cancel-build <id>

It stops what a killed driver left running of a session or a `lane.run`, records `cancelled` and keeps the branch and worktree; it never undoes a merge. To stop a running build, stop its
`start-build` or `resume-build` process (SIGINT or SIGTERM; it exits 130), then cancel it
or continue it.

**Look at a build** (reads only): `lanefactory show-build [<id>] [--json]` (without an id:
the repository's newest build, which may be another build that is still running; name the
id when several builds ran) starts with `lanefactory: <version> (<commit>)`, the `lanefactory` that
created the build, and `; resumed with <version> (<commit>)` when others resumed it or ended a merge that a killed driver left open. Then it says
`lane NAME.py (script API 1), sessions N of M`, prints `agent: <path>` once for each agent file
of the profile, with ` (left out: ...)` when something in it does not count, and one
`call:` line per step (id, operation, try, how it ended, the reason, seconds, `FILE.py:LINE`, and
`agent <path>` when its session got the text; with two reviewers that is in the `reviewer:` line
below it), the `cache:`
lines (per session its model and effort, the first request's cache read and write (not
for Codex, section 1), totals
and the gap since the previous session; for the build input, cache read, cache write and
output tokens and the share read from the cache), then the final line. An output count
marked `(per message, provisional)` is from a session with no closing result (interrupted)
and undercounts. When the script stopped, a line `stopped:` has the reason, call and line; once
the build ended, `ended:` has the outcome, the `finish`, `done` or `fail` that ended it, its line
and why it failed. With `--json` the object has `tool` and `resumed_with` (a list, empty when no
other `lanefactory` resumed the build), the steps have `call`, `op` and `line`, and there are
`sessions`, `max_sessions`, `stopped` and `ended`. In a build with agent files it also has `agents`
(per file `path`, `sha256` and `left_out`), and the step or reviewer whose session got the text has
`agent`, the path. A build that an older `lanefactory` ran with a lane that was no script has `step:`
lines and none of the keys for calls. The handoff has the `lanefactory:` line
too; it lists the calls, with the line that ended the build, the summary of `done` and the report of `finish`.

## 6. The automatic merge, and merging by hand

After a pass the driver that set it tries once to merge the branch into the target branch,
unless the build was started with `--no-merge`, the profile says `merge = false` or a lane
script ended with `finish(merge=False)`. It is
best effort: it gives up at the first thing that is not clean, tries again only when the target
moved while its tests ran (`merge_tests = true`), and never changes the outcome or the exit code (a pass is exit 0
whatever happens to the merge).

1. It merges only if the build worktree is on its branch at the verified commit, with no
   tracked change and no Git operation in progress; else `not-merged`, nothing touched.
2. If the target moved since the build started, the branch is rebased onto the new target
   tip in the build's own worktree (`git rebase --no-update-refs`). A conflict, or any
   failure, ends `not-merged`; no conflict is resolved. By default the
   rebased commit then goes on to step 3 without a test. With `merge_tests = true` in the profile
   the build started with, all full `[[tests]]` entries run on the rebased commit in that
   worktree, as in a check, with `LANEFACTORY_BLOCK` `merge`; selected entries stay out. Only a pass goes on. A test that fails, passes its time
   limit, cannot start or changes the worktree (also by leaving its
   branch, or with an untracked file that `status.showUntrackedFiles` hides) ends `not-merged`, and
   no test after it runs: stderr and `merge-tests:` name
   its output, which is in `merge/r<n>/gates/` of the build folder. A rebase that gives the very
   files that passed before needs no run. If the target moved again meanwhile, the branch is
   rebased onto its new tip and tested again; after the third such move the merge gives up. So a
   merge into a moved target takes as long as the tests, up to three times. When the target did
   not move, no test runs a second time.
3. A merge commit with two parents (the target tip, the branch tip) is made with Git
   plumbing; commit hooks do not run for it. It is signed when `commit.gpgsign` is true;
   a signing failure is `not-merged`. Other hooks do run: `pre-rebase` and `post-rewrite`
   in the build worktree during the rebase, `post-merge` in your checkout during
   `git merge --ff-only`, each within the 60-second limit of its command.
4. It is published by moving the target ref only if the target is still where it was
   (when no worktree has the target checked out), or by `git merge --ff-only` in the one
   checkout that has the target checked out, and only when that checkout is on the target
   at that tip with no tracked change and no operation in progress. A checkout on another
   branch, a dirty checkout, a checkout in the middle of a rebase or bisect of the target,
   or a moved target is `not-merged`; untracked files are left alone (Git refuses to
   overwrite one). A stop signal (SIGINT, SIGTERM) does not cut this command short. If it
   fails after the target moved (a `post-merge` hook past the limit), the target holds the
   merge commit and the result is `merged`.
5. On any failure the build branch is put back at the verified commit, so it is exactly the
   branch the log names. Once tests ran on a rebased commit (`merge_tests = true`), the build worktree is cleaned too, also
   by the `resume-build` or `cancel-build` after a driver that died: HEAD goes back on the build
   branch, and untracked files that were not there before the tests are removed (ignored ones
   stay,
   unless the tests removed or overrode an untracked ignore rule that covered them). So keep nothing of your own in the build worktree while a merge is `attempting`.
   Nothing is ever reset or aborted in your checkout.

Each Git command has 60 seconds, each test the `timeout_s` of its entry. A stop signal during the
tests stops them and ends `not-merged`. Git activity of your own that overlaps these few commands
(a commit to the target in the same second, say) is outside what the merge guards against.

**What the result means.** `merged`: the target now holds the tested and reviewed tree,
through a merge commit (`merged: <target> @ <commit>`), or, when the target already held
the whole change after the rebase, with no new commit (`merged:` then names the target tip
and the build branch is there too). In that last case the tree is the target's own: nothing in
the build tested that tip, also with `merge_tests = true`. `merged-rebased`: the target had
moved, so the branch was rebased without a conflict and the result was merged. `merge-tests:` and
the section `## Merge` at the end of the handoff say whether that commit was tested. `none`, the
default: the tests passed only on the branch before the rebase, not on what is on the target now.
`ok` (`merge_tests = true`): the full tests passed on exactly the merged tree, and you need not run
them again. The review saw the branch before the rebase in both cases. The build branch then stays at the rebased commit. `not-merged`: nothing reached the target and the branch is at the
verified commit. `none`: no merge was tried.

**No second test run by default.** After `merged-rebased` with `merge-tests: none` go on as after
`merged`: push, and start the next build. The default accepts the risk that two changes which do not
conflict in Git can still break each other (D91); the next build's own tests will usually show it. Say in your
report that the combination was not tested. Run the tests on the target only when the repository's
own rules ask for it, after you resolved a conflict by hand, or after a `merged` with no new commit
because the moved target already held the whole change: then nothing in the build tested that tip. Set `merge_tests = true` in a
repository where that risk is too high, because a merge is live at once, and where the full tests
are short enough to run up to three more times in a merge.

**Merge by hand** after `not-merged` or `none`, from a clean checkout of the target branch:

    git merge lanefactory/<id>

If the target has not moved, `git merge --ff-only lanefactory/<id>` lands exactly the tested
commit. If it has moved and the merge has no conflict, it is the same accepted risk as a
`merged-rebased` without tests. If you resolve a conflict (or rebase the branch by hand through
one), run the tests before anybody uses the result and review it as your own change, or start a new
build from the new target.
After `merge-tests: failed` do not run that command as it is, and no `next:` line offers it: it can succeed and put the very
combination that failed on the target. Read the output it names, then fix and test the combination
on a branch first, or start a new build from the new target. Otherwise `git status` in your checkout tells why an automatic merge was
refused: a tracked change, or a branch other than the target.

**`merge: attempting`** means the driver died during the merge, or a failed merge could not
be undone (the pass and exit 0 stand; one stderr line names the cause). Run `lanefactory
resume-build <id>` (section 5): it finishes the attempt and runs nothing else, or exits 1
naming what still blocks it.

The branch and worktree stay after the build; remove them when done:

    git worktree remove <state root>/worktrees/<id>
    git branch -d lanefactory/<id>

## 7. The primer

`.lanefactory/primer.md`, committed on the target branch, is read by every session as part
of its fixed instructions. The sessions do not load the repository's `CLAUDE.md`, so the
primer is where a session learns how the repository works. Start from
`docs/primer-template.md`. Keep it to:

- how to build and run the fast and the full tests;
- a layout sketch of at most 15 lines;
- the repository's own rules a session must follow;
- traps (things that look right and are not);
- what never to touch.

What every session must know belongs in the primer; what only the reviewer or only the worker
needs belongs in an agent file ("Agent files" in section 1).

No code, dates or status. The limit is 8,000 bytes; a larger or non-UTF-8 primer fails the
build's setup. The primer is part of the cached prompt prefix: every edit makes the next
session of each model write it to the cache again, so change it rarely and on purpose.

## 8. The ignore file

The tests run in the build's worktree and must leave it clean. Ignore every folder and file
your build and tests write (`target/`, `__pycache__/`, `.pytest_cache/`, `node_modules/`,
coverage output, logs) in the committed `.gitignore`. Without that, a test run that leaves
untracked files is sent back to the implement step with the paths, which takes an extra session;
a test run that changes tracked files or moves HEAD ends the build `fail`. In real builds the
session usually runs the tests itself first and commits those files with its change. A
commit that adds a file under `__pycache__/`, `.pytest_cache/`, `.mypy_cache/`,
`.ruff_cache/` or `node_modules/`, a `.DS_Store`, or a `.pyc` or `.pyo` file is refused when
the session reports it, with the fix to make, in the same session (in a real build the
session then took the files out of its commit and added an ignore rule, so the branch
gains a `.gitignore`; check it in the diff stat). Only the commits of sessions are checked so:
`lane.run(..., commit=...)` also commits a cache file that the command leaves and no ignore
rule covers. A repository that keeps
such a file on purpose (a test fixture) lists its path in the profile's
`cache_paths_allowed`: the path itself and anything under it as a folder. Other generated
files (`target/`, `build/`, `dist/`, coverage output) are left to the reviewer, who blocks a
generated file the goal does not ask for; `direct` and `skeleton` have no review. Check the diff
stat in the handoff before you merge. Never commit
`.lanefactory/design.draft.md`: it is the design step's scratch file and the build removes
it from the worktree. Keep the state root outside the repository.

## 9. Safety and known limits

**What it protects against.** Honest mistakes of a session, not a hostile repository or an attacker.

- A Claude Code session has a shell as your user, with your network and no sandbox. Nothing in the
  operating system stops a write outside the worktree. The deny list (credential folders, `sudo`,
  removing the root or home folder, `git push`) is a guard, not a security boundary. Codex sessions
  run in Codex's own sandbox ("Codex" in section 1).
- Code of the repository runs as your user too: its tests, `quick_check`, its lanes and an
  environment script. A build may change any path, the CI configuration and
  `.lanefactory/` included, and a pass merges the change unless you turn the merge off.
- For a repository, or a goal text, that you do not trust use a container or a virtual machine.
- The state root keeps goals, briefs, test output and the sessions' raw streams as plain text.
- `lanefactory` handles no credentials: each CLI uses its own login. Whether your account's terms allow
  this use is for you to check. Only subscription logins have been tried, no API keys.

**Known limits.**

- Real builds have run on Linux only, most with Claude Code 2.1.352 to 2.1.358. The versions of the CLIs are
  not checked, and a new one may change a flag or the stream.
- A program that a session starts in the background, in a process group of its own, is not always
  stopped with the session.
- A git lock file in the build worktree counts as held by any process of yours that works there. A process
  whose data the system does not show, such as one of another user, is not seen (section 5).
- `kind = "generic"` finds failures by keywords, so the digest in a repair brief has no totals and can
  miss or misread the output of an unusual test runner. The whole output is in the build folder.
- A build whose worktree or branch was removed by hand cannot be resumed. A half-finished merge can
  then need your help too; section 6 says what `merge: attempting` means.
