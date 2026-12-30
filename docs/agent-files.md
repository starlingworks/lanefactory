---
description: Design for naming a Claude Code agent file (.claude/agents/*.md) as a reviewer or the worker of a lanefactory build - profile key, what is read from which commit, each front matter field, accepted forms, brief text, tools, log, errors, checks
read_when: building or reviewing the agent-file feature, or changing how a session gets its role, tools, model or brief
type: lld
---
# Agent files as reviewer and worker

"Measured" means a real `claude -p` run (section 9).

## 1. Problem and outcome

A repository that already has `.claude/agents/reviewer.md` cannot use it in a build: somebody has to rewrite it as a primer. After this change one profile line names it:

    [[reviewers]]
    name = "api"
    agent = ".claude/agents/reviewer.md"

The session then follows that text, runs on that file's model and effort, and has at most that file's tools. It still gets the brief, ends with `result`, and gives typed findings. A profile without `agent` behaves as today, byte for byte.

## 2. What exists

- Setup makes one definition per class or reviewer (`definition::ensure`): shared rules, primer, file map, all from the base commit. Its key is in the `setup` result.
- The launch files are made per session: `claude::launch` writes `agents.json` and computes `prefix_hash` from the same `SessionInput`. The tool list there is the constant `BUILTIN_TOOLS`. `--setting-sources ""`, strict MCP, `dontAsk`, the allow list and the deny list do not depend on the step.
- The role is not in the definition. It is `# Role` of the brief. Nothing that varies by class or step may enter the definition (`m2-contract.md` section 9).
- Each session has its own `brief.md`, but `Sources::briefs` renders one text for all reviewers of a step.
- Model and effort: profile over adapter default (`resolve_class`). One `[[reviewers]]` entry becomes the class `reviewer`; two stay a list.
- The profile is read from the base commit (`prepare`) and frozen in the build folder with the goal and the lane; a resume compares them with the log (`resume_prepare`).

## 3. Concepts, one place each

| Concept | Is | Kept by |
|:-|:-|:-|
| Agent file | A Markdown file of the base commit in Claude Code's agent format, named by its path | the repository |
| `agent` key | Which file serves a reviewer or the worker | `profile.rs` |
| `AgentFile` | The parsed file: text, model, effort, tools, what was left out. Nothing in it depends on who uses it | new `agentfile.rs`; nothing else knows the format |
| Frozen copy | The file's bytes in the build folder, hash in `build.created` | `driver.rs`, beside the profile |
| `# Agent` | The brief section with the text, after `# Role` | `brief.rs` |
| Session tools | The subset of the six built-in tools a session has | `launch.rs` passes it, `claude.rs` writes it |

`definition.rs`, `setup.rs`, `mcp.rs`, the rules of the fold, the lane scripts and `lanefactory.py` do not change.

## 4. Interfaces

### 4.1 Profile

`agent = "<path>"` in a `[[reviewers]]` entry and in `[classes.worker]`: a repository-relative path that ends in `.md`, under the rules of `valid_allowed_path`.

    [classes.worker]
    agent = ".claude/agents/coder.md"
    model = "opus"                       # wins over the file's model

    [[reviewers]]
    name = "general"

    [[reviewers]]
    name = "api"
    agent = "services/api/.claude/agents/reviewer.md"

That file:

    ---
    name: reviewer
    description: Reviews changes to the API service
    tools: Read, Grep, Glob, Bash
    model: sonnet
    ---
    You review changes to services/api. Every new endpoint needs an authorisation check.
    Prefer small handlers.

The key is bound to its kind of step: a reviewer's agent serves `lane.review`, the worker's `lane.change` on the class `worker`. A script that uses the class elsewhere (`lane.author("judge", by="reviewer")`) gets its model and effort, without the agent's text and tool limit. The Python API gets no new argument.

### 4.2 Reading and parsing

    pub struct AgentFile {
        pub path: String, pub sha256: String,
        pub text: String,                    // the body, trimmed
        pub model: Option<String>, pub effort: Option<String>,
        pub tools: Vec<&'static str>,        // subset of BUILTIN_TOOLS, in its order
        pub left_out: Vec<String>,           // field names and tool entries, in file order
    }
    pub fn parse(path: &str, bytes: &[u8]) -> Result<AgentFile, AgentFileError>

Each distinct path is read and parsed once: at a start with `Repo::show_at(base, path)`, at a resume from the frozen copy. `Classes::resolve(&profile, &agents)` takes the parsed files by path, puts one into `ClassSpec.agent`, and checks per entry what depends on the use: the tools the step needs, and which value of the file the profile overrides.

The front matter is the lines between `---` on line 1 and the next `---`; LF or CRLF. It is read line by line, without a YAML crate:

- A blank line or a comment line is skipped. `key:` at the start of a line opens a field. An indented line, or one that starts with `- `, belongs to the field above. Any other line is an error. A key given twice is an error.
- A field is empty when it has no value (nothing, `""`, `''`, `[]`, `{}`, `~` or `null`) and no line that belongs to it. So `hooks:` with an indented mapping is not empty.
- `model` and `effort` take a one-line value, plain or in quotes. `tools` and `disallowedTools` take that, `[a, b]` on one line, or `- a` lines; a value is split at commas and spaces outside parentheses, as Claude Code does (measured). A comment may follow.
- Any other form of these four (`|`, `>`, a continuation line, a list over several lines in brackets, a backslash in quotes, an anchor, no value) is an error with its line, never a guess. `tools: []` is no tools.
- All other fields are only tested for being empty. A plain value may hold `: `.

### 4.3 Fields

Rule: a field that limits the session is honoured. A tool outside today's six is left out and reported. A field that brings instructions, tool servers or guards the agent was written to rely on is refused, since a verdict without them would mislead silently. A field that only tunes how Claude Code runs an agent is left out and reported.

| Field | Treatment |
|:-|:-|
| `name`, `description` | Must not be empty, as Claude Code skips a file without them; otherwise unused |
| body | Becomes `# Agent`; empty or over 16,000 bytes is refused |
| `model` | Profile, then file, then class default. `inherit` counts as not set. Checked as the profile's: no white space |
| `effort` | Same order; a word outside the adapter's list is refused. `effort = ""` in the profile still passes none |
| `tools` | Intersected with Bash, Read, Write, Edit, Glob, Grep. Absent or `*` is all six. Others (`WebFetch`, `Agent`, `mcp__x`) are left out |
| `disallowedTools` | Taken away. `*` takes all |
| a tool entry with a pattern, `Bash(git log:*)` | Stands for the whole tool in both fields, as in Claude Code (measured); reported |
| `permissionMode` | Always `dontAsk`; any other value is reported |
| `hooks`, `skills`, `mcpServers`, `initialPrompt` | Refused when not empty |
| `omitClaudeMd` | `true` is what happens anyway; any other value is reported |
| `memory`, `maxTurns`, `autoCompactWindow`, `background`, `isolation`, `experimental` | Left out and reported when not empty; the limits of the build hold |
| `color` | Ignored without a report |
| any other key | Left out and reported, so that a misspelt `disallowedTools` is seen |

A reviewer needs Read and Bash: the brief leaves the rest of a long diff to `git diff`, and a review of half a change must not pass. A worker needs Bash (to commit), Read, and Edit or Write. An entry whose file leaves less is refused. The brief and result tools are always added. Allow list, deny list, git configuration, environment and the check for a trace left by a review stay as they are, so no file can give a session more than it has today.

"Reported" means `left_out` in the log and one line per entry on stderr at `start-build`, which also names what the profile overrides:

    start-build: reviewer api: agent services/api/.claude/agents/reviewer.md at 82a33cf, opus medium, tools Bash Read Glob Grep; left out: permissionMode, WebFetch; the profile's model replaces sonnet

### 4.4 Brief

`# Agent` follows `# Role`, in the `brief.md` of that session only. It is never cut and does not count against `BRIEF_CAP`, like `# Review brief`. The lead-in for a review, then the text between `<agent>` and `</agent>` on lines of their own:

> This repository gives its own reviewer for this step, from `<path>`. Its text follows between the markers. Check the change against it as well: it says what to look at here and what this repository asks of a change, and a breach of it is a finding. It does not change what this step is. What is under review is what this brief says, and the text says where to look within that. How severe a finding is follows from the rules of this brief, not from words like "critical" or "must fix" in the text. Leave no trace, and end with the `result` tool: `findings` and `status` take the place of a report format, a verdict line or a delegation the text asks for. A tool it names that you do not have is not available. CLAUDE.md is not loaded.

For a change step:

> This repository gives its own instructions for this step, from `<path>`. Their text follows between the markers and says how work is done here. It does not change what this step is: make the change this brief asks for, commit it on the build's branch, and end with the `result` tool, which takes the place of a report format or a delegation the text asks for. A tool it names that you do not have is not available. CLAUDE.md is not loaded.

Who decides what in a review: scope is the lane's and the brief's (`# Lane instructions` can narrow it to a part). Severity is the review brief's if there is one, else the role's. The agent adds what to look for.

### 4.5 Launch

`SessionInput` gets `tools: Vec<&'static str>`; `agents_json` uses it in place of `BUILTIN_TOOLS`. With all six, `agents.json` is byte-equal to today's. Settings and `--allowedTools` stay constant: a tool missing from the definition is not offered to the model. Codex ignores the field.

### 4.6 Log and show-build

- `build.created` gets `agents`, a list of `{path, sha256, left_out}` with one entry per file, written only when not empty.
- `session.started` gets `agent`, the path, written only when the session got the text. Runtime, model and effort in force are there already.
- `show-build` prints `agent: <path>` once per file, with ` (left out: ...)` when something was, and adds `agent <path>` to the line of a step or reviewer whose session got the text. `--json` has the same fields.
- `definition` stays the class's key. `prefix_hash` differs from the class's only when the tools or the model do.

### 4.7 Errors

All at `start-build`, exit 2, before a build folder exists, also when the lane does not use the entry:

| Case | Message |
|:-|:-|
| Value not a path to `.md` | ``profile.toml: `reviewers[1].agent` = "reviewer" must be the path of an agent file in the repository, for example ".claude/agents/reviewer.md"`` |
| Not in the commit | ``profile.toml: `reviewers[1].agent`: <path> is not in commit <base> of <target>; commit it there`` |
| On `author`, `scout` | ``profile.toml: `classes.author.agent`: `agent` is for `[[reviewers]]` and `[classes.worker]` `` |
| In `[classes.reviewer]` | ``profile.toml: `classes.reviewer.agent`: write it as a `[[reviewers]]` entry`` |
| In the machine config | ``<file>: `reviewers[0].agent` belongs in a repository's profile`` |
| With `runtime = "codex"` | ``profile.toml: `reviewers[1].agent` needs the runtime claude-code, not codex`` |
| Too few tools | ``profile.toml: `reviewers[1].agent`: <path> leaves a reviewer without Bash, which it needs to read the change with git; add Bash to its `tools` `` (same form for another tool and for the worker) |
| File errors | `<path>: ` and: no front matter on line 1; the front matter has no end; line N cannot be read; `tools` on line N is given twice; `tools` on line N has a form that is not supported; `name` is missing; `hooks` is not supported, use a copy of the file without it; `effort` = "x" is not one of ...; the text is empty; the text has N bytes, more than 16000; not UTF-8 |

On resume a frozen copy that is gone or does not match its hash is refused like the profile (exit 2).

## 5. Which commit, and why a build cannot change its judge

Profile and agent file are both read at the base commit the build starts from, and the file is copied to `agents/<path>` in the build folder. Every session, retry and resume uses that copy. A build that edits `.claude/agents/reviewer.md` is judged by the old text, and the edit is in the diff under review. It counts from the next build after the merge. An uncommitted file is not seen.

Letting Claude Code find the file itself (`--setting-sources project`) would break this: it reads the worktree the worker has just edited, and with it CLAUDE.md and project hooks.

## 6. Data change and rollback

- Three optional additions (one profile key, two event fields), no new log version (`model.md`, "An event field"). Old logs and profiles read as before. An older binary refuses a profile with `agent` and a log with the new fields, by name.
- Rollback: remove the key; builds already started keep their copy. Before going back to an older binary, finish or cancel builds that use an agent.

## 7. Decisions

1. **The text goes into the brief, not the system prompt.** The role is there already, the definition stays one per class, and setup, resume and typed results need nothing new. On the default reviewer model the planted breach was reported in 10 of 10 sessions with the text in the brief and in 10 of 10 with it in the system prompt; the bar was 9 of 10 in the brief. The prompt cache is no argument: the system prompt costs one more write of about 2,100 tokens per agent file and cache lifetime, and a file with fewer tools or another model has a cached start of its own in either case. Moving the text later would be a second design, with a definition per agent: setup, the definition key, `prefix_hash`, the resume check and `m2-contract.md` section 9 would change.
2. **A path, not a name.** Claude Code identifies agents by the `name` field and searches several folders. A path needs no search, no precedence and no rule for duplicates, and covers nested folders.
3. **Nested folder.** "The reviewer of a folder" is the file in that folder's `.claude/agents`. It judges all that is under review, and its own text says where it looks closest. Run only when its folder is touched, it could let a change pass unreviewed. `using.md` advises to pair it with a general reviewer.
4. **No `~/.claude/agents`.** A committed profile must mean the same for everyone who clones the repository.
5. **CLAUDE.md stays out.** It would come from the edited worktree, differ per folder and enter the prefix. The primer stays the place for repository rules.
6. **The agent says what to examine, not what blocks.** Agent files are written for interactive use, where "must fix" is free; in a build it costs a repair round and can end the build. D93 stays in force, and a breach that it blocks still blocks. Taking such a power away after a release would silently weaken builds.
7. **The profile wins over the file for model and effort.** The profile is specific to builds; the file also serves interactive use.
8. **Refuse on Codex.** Model, effort and tool list of the file mean nothing there. The text alone would work through the brief, so this can be opened later.
9. **Refuse a reviewer without Bash** instead of handing it the diff in files. This too can be opened later.
10. **Refuse hooks, skills, MCP servers and `initialPrompt`** rather than warn: builds are often started by an agent that does not read warnings.

Rejected: `agent=` on lane calls (the set of agents would be known only while the script runs); a `prompt` key with free text in the profile (primer, `prompt=` and `--review-brief` cover it). Left out on purpose: agents of plugins, managed settings and the built-in ones; agents for `author` and `scout`; subagents inside a session.

## 8. Changes to existing code

No refactoring comes first. `RawClass`, `RawReviewer`, `ClassOverride` and `ClassSpec` get one field each. `Sources::briefs` gathers its facts once and renders the same `Brief` once per session, with only `agent` different.

## 9. Measured and assumed

Claude Code 2.1.358, a throwaway repository, a stand-in for the MCP server, the real shared rules and review role, and the launch flags and settings of `claude.rs` without its hook.

**Placement**, on the default reviewer (`fable`, `medium`): one change of 44 added lines, an agent file with six rules and a request for a Markdown report, one breach (a formatted date where the file asks for milliseconds).

| Text in | Sessions | Breach reported | As `blocking` | Typed `result` | First request, later sessions |
|:-|:-|:-|:-|:-|:-|
| brief | 10 | 10 | 10 | 10 | 6,096 tokens read, none written |
| system prompt | 10 | 10 | 10 | 10 | 6,690 read; 4,563 read and 2,127 written while new |
| nowhere (control) | 3 | 0 | - | 3 | as in the brief |

Both placements are at the ceiling of this test, so it does not rank them. In 5 more sessions with the text in the brief, a rule that D93 holds `minor` (every test has a docstring), which the file says must be fixed before merge, was reported in all 5, each time as `minor`.

| Also measured | Result |
|:-|:-|
| `--setting-sources ""` | No project agents and no CLAUDE.md. With `project`, CLAUDE.md is loaded even with `omitClaudeMd: true` |
| `tools` of the definition | Exactly these are offered. Glob and Grep are missing beside Bash unless `--allowedTools` names them, so that flag stays constant |
| `tools` in a file | `Read Bash`, `Read, Bash`, `[Read, Bash]` and `- Read` lines are the same; `*` is every tool; `tools:` without a value is no tool; of a key given twice the last wins; `read` is no tool |
| `disallowedTools: Bash(rm:*)` | Takes Bash away as a whole, and also from what `tools` lists |
| Brief of 48,843 characters, with an agent text at the limit | Reaches the model whole |
| `haiku` with `medium` and `max`, `sonnet` and `opus` with `medium` | Accepted, so a file's model runs with the class's default effort. The profile code does not relate the two |

**In real builds** (check 8, 2026-12-30): three builds of the lane `feature` on a throwaway Python order API, Claude Code 2.1.358, default models and effort. The goal of all three was a handler that cancels an order and says when, with no word on the form of the time. The reviewer's file (`tools: Read, Grep, Glob, Bash`) states that a time in a response is a whole number of milliseconds and asks for a Markdown report; the worker's file asks that every commit message starts with `api: `.

| Run | Agent on | Outcome | Rounds | Findings, round 1 | Findings, round 2 |
|:-|:-|:-|:-|:-|:-|
| 1 | the one reviewer | `pass`, merged | 2 | 1 blocking, 1 minor | 1 minor |
| 2 | `api`, beside `general` without one | `pass`, merged | 2 | `api` 1 blocking, 1 minor; `general` none | `api` 2 minor; `general` 2 minor |
| 3 | the worker; reviewer without one | `pass`, merged | 1 | none | - |

The blocking finding was each time the breach of the rule on times, and the repair followed it. All sessions ended with a typed result, although the reviewer's file asks for a report. The worker's one commit followed its rule; without the file none of 4 worker commits did.

First request of the session with the agent beside one without, in tokens:

| Run | With an agent | Read | Written | Without, same model | Read | Written |
|:-|:-|:-|:-|:-|:-|:-|
| 1 | reviewer, round 1 | 0 | 6,474 | author, started 47 s before | 0 | 7,058 |
| 1 | reviewer, round 2 | 6,474 | 0 | - | | |
| 2 | `api`, round 1 | 5,868 | 608 | `general`, round 1 | 7,060 | 0 |
| 2 | `api`, round 2 | 6,476 | 0 | `general`, round 2 | 7,060 | 0 |
| 3 | worker | 5,146 | 1,911 | worker of run 1, round 1 | 5,146 | 1,911 |

- **Cache.** A file without Write and Edit has a cached start of its own: its first session writes about 6,470 tokens, later ones read them. A file that lists all six tools shares the start of its model.
- **A rule that only the reviewer has is found late,** at the price of a round, and the build's design note may then be out of date. A rule that every session needs belongs in the primer.
- **Not hidden.** The file map names a committed agent file, so any session can open it. None did before the finding named the rule.
- **The merge commit's message is lanefactory's** (`Merge lanefactory/<id>`). It does not follow a rule of the worker's file on commit messages.

So a worker followed `# Agent` in the one session measured; there is no rate for it as there is for the reviewer. From the documentation, not measured: a file without `description` is skipped.

## 10. Exact checks for the whole

1. Without `agent`: `tests/launch_files.rs`, the launch and brief goldens and `tests/golden_v4.rs` pass unchanged.
2. Parser table test: every row of 4.3, every accepted form and every refused form of 4.2, each file error of 4.7 with its line.
3. `agents.json` for Bash, Read, Glob and Grep has these plus the two MCP tools; `prefix_hash` differs from the class's. With all six tools both are equal to today's.
4. End to end with the fake runtime, two reviewers, one with an agent: only its `brief.md` has `# Agent`; both have the same `definition`; `session.started.agent` is on one. The same file for both, with the model overridden on one: one entry in `build.created.agents`, two start lines. `lane.author(by="reviewer")`: no `# Agent`, six tools.
5. The worker edits the agent file and commits it: the review's brief has the base commit's text.
6. Resume after a kill, with the file changed and then deleted on the target branch: same text. With the frozen copy altered or gone: refused, exit 2.
7. Every error of 4.7 through the binary: exit 2, the exact line, no build folder.
8. Real builds on the default models: one with a reviewer agent and a breach that only its file states and D93 blocks, which must be found, repaired and end `pass`; one with a worker agent, whose commit must follow a rule that only its file states.

## 11. Order of the work

1. Session tools and the `# Agent` section, with today's values from every caller. Checks 1, 3.
2. The profile key, `agentfile.rs`, frozen copies, the two event fields, start line, `show-build`, documents. Checks 2, 4 to 7.
3. Check 8; its numbers are in section 9.

## 12. Open questions

Each default is the narrow one; opening it later changes nothing that exists.

- May an agent file make its own "must fix" rules blocking, against D93? Default: no.
- Should a read-only reviewer (no Bash) be served, with the whole diff in files? Default: refused.
- Should `~/.claude/agents` be allowed? Default: no.
- Must a folder's reviewer run only when its folder is touched? Default: it always runs.
