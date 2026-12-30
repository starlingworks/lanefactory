---
description: Decision register of lanefactory - each design decision with its position, reasons, tradeoffs, rejected options and what would change it
read_when: checking why lanefactory works as it does, or about to reopen a decision
skip_when: you need how it works now (docs/model.md) or how to use it (docs/using.md)
lifecycle: living
---
# Decisions

The reasons behind the design, in the order they were taken. Numbers are cited from other documents and from the code, so they never change; a decision that no longer holds says which one replaced it.

- **How to read an entry.** The heading says who decided and when: *maintainer*, or *default*, a choice made while building that stands until somebody has a reason to reopen it (*details default*: the maintainer asked for it, the details were chosen while building). "Changes if" says what would move the position. Older entries describe the tool of their day: where two entries differ the later one wins, and what the code does now is in [`model.md`](model.md).
- **Measurements** are single runs unless an entry says otherwise, on one Linux machine, with Claude Code 2.1.352 and codex-cli 0.175.0 under subscription logins. They were made with throwaway repositories; the raw output is not published.
- **The first plan** was a longer lane, `full`, with steps this tool does not have: a triage, a contract written from the design and checked against the goal, a grade, holds, a merge command. Entries about them are marked "not built". They are kept because their reasons apply again to anyone who adds such a step to a lane script.
- **Milestones:** M1 is the core with one built-in lane, M2 the lane `feature` and `resume-build`, M2.1 the automatic merge and the resume after a time limit. The rules of each are in `m1-contract.md` and `m2-contract.md`. "Slices" are the parts in which lane scripts were built (`lane-scripts.md`).

### D1 Stack for the core binary: Rust (maintainer, 2026-12-19)
- Position: Rust, as static Linux binaries for x86_64 and aarch64 (musl) built from one Linux host. macOS binaries would need a macOS host. Windows only through WSL. The MCP server is hand-written.
- Reasons: distribution (both Linux targets link from one host); the core is mostly process plumbing, and Rust needed little unsafe code for it; agents wrote it with no more effort; it is a common language for tools of this kind, so contributors can be found.
- Rejected: .NET with Native AOT. The same small core (event log with lock, fold, result validation, stdio MCP server, process spawn with a time limit) was built in both and passed the same 41 black-box tests, one agent run each:

| | Rust | .NET Native AOT |
|:-|:-|:-|
| Lines | 492 | 638 |
| Dependencies | 2 direct crates, 10 in the tree | none |
| Binary | 0.92 MB, 1.03 MB static | 2.26 MB |
| Time per command | about 2.6 ms | about 7.5 ms |
| Native code for processes and locks | 6 unsafe lines | about 90 lines of interop |
| Linux arm64 from an x86_64 host | links with `rust-lld` | failed to link |

- Tradeoffs: dependencies stay few and mainstream. Agent effort on a large, borrow-heavy design was untested, so the core stays a synchronous loop over the append-only log on purpose, with no async runtime. Spawning processes on native Windows is not built.
- Changes if: agent effort turns out clearly worse at real size, or changes written by agents cannot be reviewed well enough in Rust.

### D2 How a session talks to the core: MCP (default, 2026-12-19)
- Position: MCP is the only interface of a step: the tools `brief` and `result` of a stdio server with a fixed name. Identity and attempt token are in the server's environment, outside the request. The CLI is for people and drivers. On Claude Code one hook stops the session after an accepted result. (A third tool, `run`, was planned and is not built.)
- Reasons, measured: a silent MCP call of 200 s completes and the cache is still read after it; identity passed by environment, arguments or file gives an identical request, so the cached start is shared; the hook saves one request of three. On Codex, MCP works unattended once the approval mode is set, and validating in the server lets the session correct a refused result, while the runtime's own output schema mangled results.
- Rejected: a CLI for steps first.
- Tradeoffs: a server process per session, and a handshake before the first request; no path for a runtime without MCP.
- Changes if: a wanted runtime cannot use MCP tools unattended (then a CLI is added behind the same validator).

### D3 No Agent SDK (default, 2026-12-19)
- Position: the runtime CLIs run as subprocesses behind adapters, with every flag explicit. Claude Code's `--bare` is not used.
- Reasons: the SDK exists for TypeScript and Python only and runs the same CLI; its documentation restricts subscription logins in third-party products and names the CLI as the way for other languages. `--bare` refused a subscription login.
- Tradeoffs: no in-process tools and permission callbacks; flags and the stream format may drift between CLI versions, for which no stability is promised.
- Changes if: a needed control exists only in the SDK, or `--bare` becomes the default of `claude -p`.

### D4 Runtime portability and the adapter boundary (default, 2026-12-19; which runtime may do what is replaced by D73)
- Position: neutral to the runtime: event log, state machine, briefs, result schema, MCP tools, profile, tests, merge. Per adapter: launch and isolation flags, definition format, how the cache is used, how a session stops, how usage is read. The interface is internal, with no promise of stability.
- Reasons, measured on Codex: brief and result over MCP and an edit-test-commit step work; there is no early stop; separate sessions read a fixed 8,192 cached tokens in 11 of 13 cases, a resumed one nearly everything.
- Tradeoffs: a Codex session costs one more request per step and shares less of its start with others; its tool set cannot be narrowed.
- Changes if: a third runtime does not fit the boundary.

### D5 State is one event log per build (default, 2026-12-19)
- Position: one append-only, ordered, versioned `events.jsonl` per build; state is a fold over it; one writer at a time under a `flock`; one build id for life. A binary refuses a log newer than it knows and keeps reading published older versions (D72). A build belongs to a repository by the canonical path of its git common directory.
- Reasons: a crash leaves at most half a line, which the next writer cuts; every state can be explained from the file.
- Tradeoffs: no queries across builds without a scan; every change of the format needs a reader for the old one.
- Changes if: builds must span machines, or scanning becomes slow.

### D6 Build evidence lives outside the repository (default, 2026-12-19)
- Position: the build folder is under the state root, not in the target repository.
- Reasons: an earlier version put its evidence on the target branch, where it was in the way.
- Tradeoffs: a clean repository, against an audit trail inside it. Changes if: users want the evidence in the history; then it becomes a profile option.

### D7 Profile format and place (default, 2026-12-19)
- Position: `.lanefactory/profile.toml` and `.lanefactory/primer.md`, committed in the target repository. (`lanefactory init`, to draft both, is not built.)
- Reasons: TOML reads well and allows comments. JSON with comments would need a parser of its own beside `serde_json`.
- Tradeoffs: one more crate. Changes if: early users object.

### D8 A reviewer of its own (2026-12-19; replaced by D73 and D75)
- The first plan had the Codex CLI as the only reviewer, called outside any session, and no review without it. A review is now a step like any other, on the runtime the profile names. What stays is the reason: a reviewer of another model family found real defects that the author's family had missed.

### D9 Permissions of unattended sessions (maintainer, 2026-12-19; the push rule amended by D87)
- Position: one mode, named `auto`: everything is allowed except a narrow deny list. The list: reading credential stores (`~/.ssh`, `~/.aws`, the agent CLI's own credential file), `sudo`, removing the root or home folder, `git push`. With it: no user settings, hooks, agents, memory or project instruction files in a session; an allow-listed environment plus the environment file (D34); no web tools; work in the build's own worktree (D33). `auto` is this tool's word, never the runtime's own mode of that name.
- On Claude Code: `--permission-mode dontAsk` with an allow list and the deny rules in the settings file. The exact settings are in `m1-contract.md` section 7. Refusals are read from `result.permission_denials[]`, never from what the model says: one run skipped the denied steps and reported otherwise.
- Memory needs its own switch, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`. Measured 2026-12-30 (CLI 2.1.358, Haiku 5.5, one run each, a memory index of 959 bytes): without it the first request held the index and 12,917 tokens, with it no index and 12,363.
- **The deny list is a guard against honest mistakes, not a security boundary.** The shell runs as the user, with no OS sandbox; nothing in the operating system stops a write outside the worktree, or network access. The rules on home paths were not tested. Use a container or a virtual machine for a repository you do not trust.
- Reasons, measured: deny rules under `dontAsk` held at no cost in the cached start. The runtime's sandbox held too, but added about 3,800 tokens to the first request and left placeholder files in the worktree. A `Read` deny rule also blocks reading that path in the shell. The bypass mode held the same rules at the same cost, but allows any tool the definition exposes, so it is not used.
- Tradeoffs: the refusal text of the runtime invites the model to work around a missing tool with other tools.
- Changes if: more modes are wanted; sessions get around refusals in practice; a new CLI version treats the rules differently.

### D10 No budget in money (default, 2026-12-19)
- Position: nothing in the tool counts or limits money. What bounds a build: the tries a lane script allows, the session limit (`limit` `sessions`) and the time limit of a step (`limit` `time`, D48). `usage` events carry token counts, so a budget could be added without a change of the log.
- Rejected for now: a cap in USD per build, checked against the live usage of a session. A subscription has no such price, Codex reports none, and the check could overshoot by one response.
- Changes if: users need a limit in money, or one in tokens.

### D11 Cache lifetime: five minutes (default, 2026-12-19)
- Position: five minutes for every session, set explicitly with `FORCE_PROMPT_CACHING_5M=1`, since headless sessions write for one hour without it. No setting per role. No tool call waits longer than 200 s (`wait_window_s`), so a session never loses its own cache while it waits.
- Reasons, measured: the longer lifetime cost more for every write and bought nothing, since the steps of a build follow each other at once; in a replayed small change five minutes took off about a third of the cost.
- Tradeoffs: a session after a long test run or review writes its start again. Changes if: the counts in `show-build` show sessions rewriting their own context in most builds.

### D12 Design note and contract stay separate (2026-12-19; the contract is not built)
- Position: two documents: a short design note that is reviewed, and a contract that carries the final design and the checks. Built: the note only.
- Reasons: a note short enough to review cannot hold everything an implementer needs. Changes if: a review of the note turns out to need that detail.

### D13 The author's session is resumed for its next document (2026-12-19; not built)
- Position: when one author writes two documents in a row, its session is resumed, warm or cold, and a fresh session is used only when the resume fails.
- Measured: resumed after 60 s a session read 3,614 tokens from the cache and wrote 151; after 400 s it wrote all 3,765 again. A session that the hook had stopped resumes the same way.
- Tradeoffs: a cold resume costs more than a fresh start and buys the author's understanding. Changes if: a resume of a long session fails.

### D14 Scouts (2026-12-19; not built)
- Position: cheap sessions that look things up would be subagents of the author's session, with an explicit read-only tool list. Without such a list a subagent saw and called the step's own tools.
- Tradeoffs: the core cannot bound how long an author waits for them. Changes if: that wait regularly costs the author its cache.

### D15 One tool set for all roles (default, 2026-12-19; an agent file may narrow it, D94)
- Position: every session has Bash, Read, Write, Edit, Glob and Grep, and the two MCP tools.
- Rejected for now: a read-only set for roles that only judge. It would keep them from editing and save about 2,000 tokens per request, but needs a cached start of its own and has an unknown effect on how a reviewer works. Measured sizes: Bash about 1,390 tokens, Edit and Write about 630 together, Glob and Grep 1,618.
- Changes if: a trial on the same commits gives the same verdicts in no more turns.

### D16 Hold on a rebutted finding (2026-12-19; not built)
- Position: when the author rejects an important finding of the design review, the build goes on and its merge waits for a person. Tradeoff: the work is lost when that person sides with the reviewer. Changes if: most holds end that way.

### D17 Merge mode (2026-12-19; replaced by D53)
- The first plan left a verified branch and merged on request. What stays: only the merge operation writes the target branch, and lanefactory never pushes and opens no pull request.

### D18 Name: Lanefactory (maintainer, 2026-12-30)
- Position: one name for the project, the crate and the command, written `lanefactory` in code. Derived names follow it: `.lanefactory/`, `LANEFACTORY_`, `lanefactory/<id>`. The MCP server is named `lane` (`mcp__lane__brief`, `mcp__lane__result`): that name is part of every session's cached start and does not follow a rename.
- Constraints: no name of a vendor or a model in it. Package registries were not checked for collisions. Changes if: a collision matters.

### D19 Licence (maintainer, 2026-12-30)
- Position: PolyForm Noncommercial 1.0.0, unchanged, in `LICENSE.md`; in addition companies of up to 3 people may use the software commercially (`LICENSE-SMALL-COMPANIES.md`; 45 days once a company grows past that; companies under common control count as one). Copyright: Anton Shpak. This is source-available, not open source.
- Considered and not taken: MIT and Apache-2.0.

### D20 A repository of its own, with a clean history (maintainer, 2026-12-19)
- Position: lanefactory is a new program, not a continuation of an earlier version. Its public history starts with one commit of the finished tree.

### D21 Logins of the wrapped CLIs (maintainer, 2026-12-19; the question of terms is open)
- Position: lanefactory handles no credentials and offers no login. It starts the user's own CLI under that CLI's login.
- Open: whether a vendor's terms allow a subscription login under a tool like this. The documentation that was read restricts products built on the Agent SDK and says nothing about programs that start the CLI; Codex's terms were not looked at. Read the terms of your own account. The API-key path was never tested (D36).
- Changes with the answer: the documents only.

### D22 Prove the design phase early (2026-12-19; not done)
- Position: before the longer lane is built, compare its result with changes that were made by hand, on quality first. It was never built, and no measurement says what the design step of `feature` adds to a build. The rule that nothing of lanefactory's own counts money comes from here (D10, D44).
- Tradeoffs: a comparison of three changes decides only large differences.

### D23 Public interface (maintainer, 2026-12-19)
- Position: the unit of work is a build. Commands are verbs with the thing they act on (`start-build`, `resume-build`, `show-build`, `cancel-build`), each with `--json`. A command without an id picks a build of the current repository. `state` (running, stopped, closed) is separate from `outcome`. The final line always names the next command to run.
- Exit codes: 0 nothing needs the caller; 1 `fail` or an error; 2 usage error or refused; 3 needs a decision; 4 `limit`; 130 interrupted (5 was added by D81). `lanefactory mcp-server` and `lanefactory hook-result` are internal.
- Not built of the first list: `next-step`, `list-builds`, `wait-for-build`, `merge-build`, `clean-builds`, `init`, `doctor`, `test-changes`; `validate` became `check-lane`.
- Changes if: a caller needs a command or field that is missing.

### D24 Lanes as data (2026-12-19; replaced by D77 and D86)
- A lane was a TOML list of typed blocks with one repair target each, run by a generic reducer. It was built and removed again (D96): every new kind of lane wanted another key. What stays: the rules about a pass, the review and the limits are in the core, where no lane can drop them. Rejected then and now: a graph language with authored edges.

### D25 A build's own changes to `.lanefactory/` (maintainer, 2026-12-19)
- Position: a build runs under the rules of its base commit: profile, lanes and role files are read there and frozen. It may change files under `.lanefactory/` like any others; such changes take effect after the merge, for later builds. The environment script is the exception (D66).
- Tradeoffs: a build cannot test the profile it changes; a repository's rules can change through any merged build, guarded by the review only.
- Changes if: changed profiles merged by builds do harm.

### D26 Test selection stays outside (maintainer, 2026-12-19; how it plugs in is replaced by D88)
- Position: a tool that picks the tests a change affects is external to lanefactory and plugs in through a command of the repository.
- Reasons: such a tool is right most of the time and saves most of the test time; the rest is why a selected run must never count as a full one. Changes if: selected runs prove as good as full ones.

### D27 Event kinds say "build" (maintainer, 2026-12-19)
- Position: `build.created`, not `run.created`. Decided before a log was published, since every later binary must read the names. Changes if: never within a log version.

### D28 0.x: the contract is unstable (maintainer, 2026-12-19)
- Position: command names, exit codes and fields of the final line may change until real callers exist. JSON output carries a `schema` number.
- Tradeoffs: early callers must check `schema` and may break; in return the surface can still be corrected. Changes if: somebody's program depends on it; then it is declared stable, under semantic versioning.

### D29 Build ids (maintainer, 2026-12-19; details default)
- Position: readable, and unlikely to collide across machines: `<domain>-<goal-slug>-<YYYYMMDD>`, for example `api-add-retry-20261219`, with `-2`, `-3` when the id exists. The domain comes from `--domain`, else the profile's `domain`, else the repository's folder name (a folder named `src` gives its parent's name). The exact rule is in `m1-contract.md` section 8.
- Rejected: a counter per machine, which collides across machines and ends up in branch names.
- Tradeoffs: longer ids; two machines that start the same goal on one day can get the same id. Changes if: that happens in practice (then a short random part).

### D30 What M1 had (default, 2026-12-19)
- Position: M1 built what "goal to a branch that passed its tests" needs and no more: `start-build`, `show-build` and `cancel-build` in the foreground, one built-in lane, a small set of profile keys, two MCP tools. Everything else came later, each on its own reasons.
- Tradeoffs: a build that crashed was lost until `resume-build` came with M2.

### D31 Order of record, outcome and merge (default, 2026-12-19)
- Position: one order for every lane: the ending is fixed, the record step writes the handoff for it and cannot change it, `outcome.set` follows, and only then a merge is tried. A driver that takes over after a crash finishes the same order.
- Tradeoffs: the handoff is written before the outcome is in the log. Changes if: the record step must report on the merge. (Since D53 the handoff gets a section on the merge afterwards.)

### D32 The contracts win (default, 2026-12-19)
- Position: `m1-contract.md` and `m2-contract.md` hold the exact rules, and the code follows them; a change of behaviour changes the text with it. Among the choices of M1 that still hold: an append reads, checks and syncs under one lock; an incomplete last line is dropped and a broken complete line refused; one driver holds `driver.lock` for its life; an ordinary non-zero exit of a test command is a rejection, while a failed spawn, a signal, a time limit or a changed worktree is a failure of the infrastructure.
- Tradeoffs: a list of tracked files that changes gives a new definition and with it a new cached start; `sh -c` turns "command not found" into a rejection; every append reads the whole log. Changes if: `flock` proves unreliable on the file system of the state root.

### D33 Sessions start in the build's worktree (maintainer, 2026-12-19)
- Position: a session's working folder is the build's worktree. Its path and the build's details go into the brief; the first message is the same for every build.
- Measured: parallel worktrees share about 86% of the first request (3,776 of 4,410 tokens); about 630 tokens, the block that names the folder, are written again.
- Rejected: a neutral folder with `--add-dir` (no better); mounting every worktree at one fixed path with `bwrap`, which restored full sharing but hides the worktree from the CLI and makes a resume depend on the same mount.
- Tradeoffs: about 630 tokens written for each new worktree. Changes if: real builds show a larger loss.

### D34 Environment file (maintainer, 2026-12-19; `PATH` settled by D39; Claude's login variables amended by D98)
- Position: `env_file`, in the machine's `$XDG_CONFIG_HOME/lanefactory/config.toml` or else in the profile, names a file that `setup` sources once with `sh` in the worktree; what it sets reaches every session and test. A missing or failing file fails `setup`.
- Tradeoffs: without it a build depends on the shell that started it; with it anything can come in, credentials included, by the user's choice. Changes if: builds from different shells behave differently in practice.

### D35 Work goes on between milestones (maintainer, 2026-12-19)
- Position: design choices made on the way are recorded here as defaults and stay open to the maintainer's ruling. It is why many entries are marked "default".

### D36 Real sessions only outside the test suite (maintainer, 2026-12-19)
- Position: tests never start a real `claude` or `codex`; real sessions are run by hand, in throwaway repositories (`scripts/smoke.sh`, `scripts/smoke-launch.sh`). All of them so far used subscription logins; builds with an API key are untested.
- Changes if: vendor terms (D21) rule it out.

### D37 Model and effort by class (maintainer, 2026-12-19)
- Position: the profile's `[classes.<name>]` names runtime, model and effort for `author`, `worker` and `reviewer`; a lane names a class, never a model. Changes if: a runtime needs a key of its own.

### D38 A session that does not start (maintainer, 2026-12-19)
- Position: up to 3 retries with growing waits; then the step closes `spawn-failed` and the build is left so that it can be continued. The waits are in D47.
- Tradeoffs: a short outage costs seconds instead of a stopped build. Changes if: such failures are mostly lasting (fewer retries) or mostly passing (more).

### D39 `PATH` comes from the environment file (maintainer, 2026-12-19)
- Position: the file's `PATH` replaces the inherited one for sessions and tests; without a file the inherited one is used.

### D40 One cached start for all sessions of a model (maintainer, 2026-12-19)
- Position: taken over from an earlier version, where it worked well: one definition for all roles, with shared rules, primer and file map; the role and everything that varies come with the brief. Rules: `m2-contract.md` section 9.
- Reasons: a session starts with tokens the last one already wrote. But that start is only about a tenth of what a small change costs. What counts more is a lean brief, few turns, and no wait that outlasts the cache, so the architecture is not bent to save cached starts.
- Changes if: a feature needs something that varies in the definition (then it is measured first).

### D41 Time limit for the environment file (default, 2026-12-19)
- Position: sourcing runs in a process group of its own with a limit of 60 s and the driver's stop flag; past it `setup` fails.
- Reasons: a file that waits for input, or a background process that holds the pipe, hung `setup`. Changes if: real files need longer (then a config key).

### D42 Primer size limit (default, 2026-12-19)
- Position: a `.lanefactory/primer.md` over 8,000 bytes, or not UTF-8, fails `setup` by name; it is never cut silently. An empty one counts as absent.
- Reasons: it is part of every session's cached start. Changes if: real primers need more room.

### D43 Driver variables win over the environment file (default, 2026-12-19)
- Position: `BASH_DEFAULT_TIMEOUT_MS`, `BASH_MAX_TIMEOUT_MS`, `FORCE_PROMPT_CACHING_5M`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY`, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT` and every `LANEFACTORY_*` are dropped from the file's set. `HOME`, `USER`, `PATH`, `LANG` and `TERM` stay overridable. A test command never gets a file variable whose name starts `LANEFACTORY_`.
- Reasons: a value in the file could otherwise lift the cap on shell calls while the log records the profile's value. Changes if: a real file needs to set one of them.

### D44 The raw runtime stream is kept as it is (default, 2026-12-19)
- Position: `stream.jsonl` in the build folder is the runtime's verbatim output, for diagnosis. It may hold the runtime's own cost fields; lanefactory never reads them. The rule "no cost or USD fields" binds lanefactory's own events, reports, outputs, schemas and test fixtures (`ci/check.sh` looks).
- Changes if: the rule is read as covering raw output too (then the stream is filtered when written).

### D45 SIGHUP and the parent-death signal (default, 2026-12-20)
- Position: SIGHUP stops a build like SIGINT and SIGTERM (exit 130). On Linux a session's process gets SIGTERM when the driver dies (`PR_SET_PDEATHSIG`), so a driver killed outright takes it along; the rest of its group is left to the runtime's own handling. Elsewhere there is no such guarantee. (M2 gave test commands the same signal.)
- Reasons: a closed terminal or a killed driver left the session running with no time limit. SIGHUP from a real terminal was tested with the fake runtime only.
- Changes if: a CLI does not shut down cleanly on that signal, or another platform needs the same.

### D46 Shell-output cap (default, 2026-12-20)
- Position: `bashOutputMaxChars` is 40,000, above the runtime's default of 30,000. Longer output goes to a file and the model gets a preview of 2 KB. The value is not part of the cached start.
- Measured once, with one large output. Changes if: a lower value is shown to save tokens without more commands being run again.

### D47 Waits before a retry (default, 2026-12-19)
- Position: under D38 one first try and one retry after each of 1 s, 4 s and 16 s, every spawn error alike; the waits look at the stop flag. All tries are in one step and count as no session. After the fourth failure the driver exits 1; `resume-build` goes on.
- Changes if: such failures last longer than 21 s in practice.

### D48 A build at the time limit can be continued; the limit is 90 minutes (maintainer, 2026-12-20)
- Position: `step_timeout_m` defaults to 90 (1 to 1440). A session past it ends the build `limit` `time`, exit 4, with a handoff; a plain `resume-build` runs that step again in the worktree as the session left it, and tells the new session so. The build keeps its frozen profile, so the same limit.
- Reasons: with 20 minutes and no resume, a timed-out session lost its work. No other limit depends on this one.
- Tradeoffs: a session that hangs is noticed late; a resumed build cannot get a longer limit. Changes if: real builds hang often, or need a longer limit on resume.

### D49 The direct lane has a review (2026-12-20; replaced by D86)
- `direct` was reviewed by the worker's class for a while; it has no review now. `skeleton` stays a lane of its own.

### D50 Cache files are refused in a commit (default, 2026-12-20)
- Position: a change whose commit adds a path under `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache` or `node_modules`, a `.DS_Store`, or a `.pyc` or `.pyo` file is refused in the same session with the fix to make, in every lane. The profile key `cache_paths_allowed` exempts paths. Ambiguous names (`target/`, `build/`, `dist/`) are left to the reviewer, who blocks a generated file the goal does not ask for.
- Reasons: in a real build without a review four `.pyc` files were committed and passed. A rename into such a folder counts as adding; a file kept there on purpose needs a way in.
- Tradeoffs: a fixed list in the binary. Changes if: real builds commit other kinds often.

### D51 The direct lane's review runs on the worker's model (2026-12-20; replaced by D86)
- See D49.

### D52 90 minutes, and a plain resume after them (maintainer, 2026-12-20)
- The ruling behind D48, which holds the details.

### D53 Best-effort automatic merge after a pass, on by default (maintainer, 2026-12-20; amended by D90 and D91)
- Position: the driver that set `pass` tries once to merge the build branch into its target: a rebase in the build's worktree when the target moved, with no conflict resolution; a merge commit made with plumbing; publication by a compare-and-swap of the ref, or by `merge --ff-only` in the one clean checkout of the target. Any failure puts the branch back at the verified commit and records `not-merged`. `resume-build` and `cancel-build` finish an attempt that a dead driver left. Off with `--no-merge` or `merge = false`. A pass stays exit 0 whatever the merge gives. Nothing is reset or aborted outside the build's own worktree. The mechanics are in `m2-contract.md` section 12.
- Tradeoffs: after a rebase the merged tree was not tested or reviewed (`merged-rebased` says so). Hooks do not run for the merge commit, and its message is lanefactory's. Who wants to look first must turn the merge off.
- Changes if: `merged-rebased` results break targets in practice; repositories need merge-commit hooks; a workflow needs pull requests or a push (then another kind of publication).

### D54 Tests are not skipped (maintainer, 2026-12-20; amended by D80, D91 and D92)
- Position: every commit that passes went through the full tests, also after a repair that only answered the review. The merge adds no test run by default.
- Rejected at the time: skipping the tests when a repair changed nothing. Since D80 a check of a commit that passed before runs nothing, so a repair without a commit starts no second run of the same tests. Changes if: a test-selection tool decides what runs again.

### D55 Documents describe what is built (default, 2026-12-23)
- Position: for anything built, the contracts, the later decisions and the code win over a plan. The plan of the first days was a document of its own; it was removed before the first release, since most of it was never built. What it alone held is in this register.

### D56 Checks written by a model (maintainer, 2026-12-23; not built)
- Position: a contract's check commands, written by a session, might be run by the core with loose rules: no throwaway checkout and no deny list. It would be the one exception to "no argument of a test command comes from a model".
- Tradeoffs: a check runs as the user; repository content that steers the author can steer a check. Changes if: such a check does harm.

### D57 A lane that only reviews a branch (maintainer, 2026-12-23; not built)
- Position: it would run the tests on the branch's code as the user by default, and say so; a flag would run none of it.
- Tradeoffs: the default is unsafe for a branch one would not run by hand; without tests a pass has no test evidence. Changes if: it is used mostly on untrusted branches.

### D58 The reviewed branch is pinned (default, 2026-12-23; the part on environment scripts replaced by D66)
- Position, for the lane of D57 (not built): the branch is resolved to one commit when the build is created, and all evidence is bound to that commit.

### D59 Questions do not use up attempts (maintainer, 2026-12-23; built differently)
- Position: an attempt that ends in a question, or without a result, should not count as one that was rejected. As built since D79, D81 and D86: a lane script counts its own tries, a question is asked again with the answer, endings without a result have a limit of six per call, and every session counts against the build's session limit.
- Changes if: real builds ask so many questions that they need a limit of their own.

### D60 Review rounds keep their protocol (maintainer, 2026-12-23)
- Position: a repair may answer a blocking finding instead of changing the code, with an unchanged commit; the next reviewer sees the finding and the answer. A reviewer that keeps rejecting ends the build. No further protocol and no hold.
- Tradeoffs: a wrong finding that a reviewer insists on ends the build, with the work on its branch. Changes if: that happens in real builds.

### D61 Passed builds that were merged by hand (maintainer, 2026-12-23; not built)
- Position: a pass whose commit is in the target's history should count as closed, and a command would record a squash or rebase merge. Built: `resume-build` without an id leaves passes out; `cancel-build` does not.
- Tradeoffs: an ancestry check for each listed build. Changes if: that check is slow on large repositories.

### D62 Steps that change nothing leave nothing (default, 2026-12-23)
- Position: a design, author or review step is accepted only with HEAD, branch and worktree as they were, apart from its own document. A check starts from a clean worktree at its commit; a test command that changes a tracked file ends in an error, and one that leaves new files sends the build to a repair.
- Tradeoffs: going back removes untracked files that a person left in a build's worktree (since D80 they are kept under refs first). Changes if: reviewers get a checkout of their own.

### D63 Holds computed by the core (2026-12-23; not built; protected paths replaced by D66)
- Position: a check that the model which served a session is the one that was asked for would belong in the core, where no lane can drop it.

### D64 `--skip` (2026-12-23; replaced by D77)
- The flag is not built: a lane script decides what it calls.

### D65 One list of tools (default, 2026-12-23)
- Position: the tool set of a session is stated once, in `m1-contract.md` section 7: Bash, Read, Write, Edit, Glob, Grep and the MCP server `lane`.

### D66 No protected paths; changed environment scripts run (maintainer, 2026-12-24)
- Position: lanefactory does not assume an adversarial environment. A passing build merges whatever paths it changed, CI configuration and `.lanefactory/` included. An environment script in the repository is read from the worktree, so a build's own edit of it runs when the build is resumed.
- Tradeoffs: a mistaken change to CI or to the environment script is caught only by the tests and the review. Changes if: such a change does harm in practice, or the tool is used on repositories its user does not trust.

### D67 A brief for the reviewer, `--review-brief` (maintainer, 2026-12-24; details default)
- Position: `start-build --review-brief TEXT` (or `--review-brief-file F`, read once at the start) passes free text to the review steps only, in a `# Review brief` section after `# Goal`, with a fixed lead-in: the brief decides what is `blocking`, over the role and the ending; a real problem below its bar is `minor`, not dropped. The text is frozen in `build.created.review_brief` (written only when given; no log version change), so every resume uses it, and the handoff shows it. Without the flag every brief is unchanged. Blank text or the flag given twice is refused. A lane with no review step gets a warning on stderr and runs; the section is never cut and does not count toward `BRIEF_CAP`, and it has no length limit, because it is an explicit instruction of the user.
- Reasons: how thorough a review must be depends on the work: a proof of concept should be stopped only by decisions that are hard to reverse, very poor ones and significant risks.
- Tradeoffs: a lower bar lets more minor problems through, visible in the handoff. A very long brief makes the review brief longer than the cap, which costs tokens on every review session.
- Changes if: named briefs (a profile table of name to text filling the same field), or more review blocks with their own roles.

### D68 Blocks dispatched by explicit `op` and `role`; `record` is an op; log version 3 (maintainer, 2026-12-24; details default)
- Position: what a block does follows from its `type`, `op` and `role` through one table, never from its inputs or its position. The record block is `type = "op", op = "record"`, still written by the driver with no session; `op` accepts exactly `setup` and `record`, an `author` needs a `role` and only `design` is built, and a combination without an implementation is refused when the lane is loaded. Every `step.result` names its detail kind in `detail`, and the fold refuses one that does not fit the lane's block. The log version is 3; versions 1 and 2 were never published and are refused as older, with no reader and no migration.
- Evidence: the shape tests (`inputs = ["terminal"]`, any `op` is setup, the `stub` key) would have sent a new role or op to the wrong code with no error.
- Tradeoffs: builds started by an older binary cannot be shown, resumed or cancelled.
- Changes if: a record session is built (then a new role with its own row), or a format is published (then older versions need a reader).

### D69 Artifacts in the step result, one map in the fold, declared outputs enforced (maintainer, 2026-12-24; details default)
- Position: every `step.result` lists `artifacts`, entries `{kind, path, sha256, commit}` in a file form (path and hash) or a commit form; the verdict of an entry is its step's. The fold keeps one map from kind to the newest entry with its producing block, attempt and verdict, and the design note, gate record, review state and handoff are read only through it; the per-kind fold fields and the path, hash and commit fields in the details are gone. The fold and the closing guards refuse a kind the block does not declare in `outputs` and an `ok` step that lacks one it declares. A gate record is recorded on every verdict and review findings on `ok` and `rejected`, so a newer failure replaces an older pass; everything else on `ok` only.
- What a later kind needs: a file kind only its name in `ARTIFACT_KINDS` (most planned ones are there) and a producer; a kind tied to a commit also a line in `artifact_form`, and one recorded on other verdicts than `ok` a line in `recorded_on` (both `src/event.rs`). No fold field and no event field; a fold unit test records `contract` this way.
- Evidence: the declared `outputs` did nothing at run time, and each product had its own fold field, detail fields and readers.
- Tradeoffs: two of the four entry fields are always null. An entry has no verdict of its own, so a step cannot record two artifacts with different verdicts.
- Changes if: a step must produce artifacts with different verdicts, or a kind is neither a file nor tied to a commit.

### D70 A change set of repositories and snapshots in the log, one repository accepted (maintainer, 2026-12-24; details default)
- Position: `build.created` lists `repos` (name, repository path, root commit, target, base, build branch, profile hash), and every commit recorded as the state of the work is a snapshot, a map from repository name to commit with exactly the build's names. Every gate entry and merge event names its repository, and setup records its worktrees by name. A pass needs every gate entry passed at exactly the head snapshot. Exactly one repository, named `main`, is accepted; Git work reaches it through `BuildCreated::only_repo` and the snapshot's `only_commit` and `of_only_repo`. Commands, briefs, the final line and `--json` are unchanged.
- Left for real multi-repository builds: setup of the worktrees side by side; briefs and commit checks per repository; tests per profile; an ordered merge with a partly merged state.
- Reasons: one change may have to span several repositories later; changing the shape before the format was published avoided a second break.
- Tradeoffs: a map and a list that hold one entry today. The merge state is still one attempt, so an ordered merge changes the fold, not the event fields.
- Changes if: multi-repository builds are built (the uses of the three accessors are the places to change), or they are dropped.

### D71 One internal runtime interface, a runtime per class, sessions named in the log (maintainer, 2026-12-24; details default)
- Position: the core reaches a coding-agent runtime only through `src/runtime.rs`: a closed list of ids with one module each, no plug-ins, no stability promise (D4). It covers the adapter data, the launch, the stream parse, whether a session stops on its accepted result, the preflight and the driver-owned variables; everything else stays in the core. Each class resolves against the adapter its `runtime` names. `session.started` records `runtime`, `model` and `effort`, and `show-build` reads them there instead of from `argv.json`. Claude Code is the only implementation and its launch is unchanged byte for byte.
- Evidence: launch, stream parse, executable lookup and `show-build` each named Claude Code directly; a second runtime would have touched all of them, and the log did not say which runtime a session ran on.
- Tradeoffs: an interface with one implementation, shaped by trials with Codex and not yet by code (D73 is the second).
- Changes if: the second runtime needs something the six points do not carry.

### D72 The log and the frozen lane can be extended without breaking older builds (maintainer, 2026-12-24; details default)
- Position: `lane_hash` is the SHA-256 of the stored `lane.json` bytes, never of a re-serialised lane. Log lines and the frozen lane are decoded by version (the lane by that of its `build.created` line), over an explicit readable range, version 3 only today. An optional field with a default may be added within a version; any other change of shape raises the version and keeps the old decoder. The rule applies from the first release, and a golden test guards it with a complete build (now `tests/golden_v4.rs`).
- Evidence: one new field in `Block` changed the hash of every frozen lane, and the reader had no place for a second version although D5 promises one.
- Tradeoffs: a binary older than an added field refuses the log, because unknown fields stay refused. Old decoders are kept for good.
- Changes if: a published version is given up (then its range and decoders go, and its builds are refused as older).

### D73 Codex CLI as a second runtime, for any class (maintainer, 2026-12-24; details default)
- Position: `[classes.<name>] runtime = "codex"` runs that class's sessions on `codex exec` (`src/codex.rs`); the default stays Claude Code. A Codex session is a step session with the same MCP result port, briefs and accept checks. A `review` block gets the read-only sandbox; every other session block gets workspace-write plus the git common directory and the worktree's git directory; network off, approvals never. The core stops a session that still runs 120 s after its accepted result. Supersedes in D4 "Codex for the reviewer" and the conditions before Codex runs step roles, and in D8 the reviewer adapter with its findings schema, its one blocking call and the review skipped without a second runtime.
- Evidence: real sessions of codex-cli 0.175.0 on 2026-12-24, linked worktree included: `git commit` failed with the common directory alone and worked with both; every MCP call failed without the approval mode; without server instructions the model guessed a wrong tool name; a hook's `continue: false` was ignored; `codex login status` exits 1 with an empty `CODEX_HOME`.
- Tradeoffs: no allow or deny list (credential files can be read, and only the missing network stops a push); usage per turn only; no resume, shell-call cap or version check; the step token is visible in the argument list. The full list is in `using.md` section 1, "Codex".
- Changes if: Codex drops `-c`, its only per-run configuration path (deprecated in the 0.175.0 help), or gains an in-process stop or a tool list.

### D74 The built model has its own document; no `judge` block type (maintainer, 2026-12-24; details default)
- Position: `docs/model.md` describes only what the code does and is the source for the built model; the reasons are in this register. `review` is the one block type that assesses work and returns a verdict. A step that judges something else than a commit would be a `review` with a role of its own, not a type `judge`. Replaces `judge` in D24.
- Evidence: `judge` and `review` were both fresh sessions that change nothing and return a verdict on named artifacts; since D68 the `role` tells such blocks apart, and since D51 and D73 the class picks the model and runtime.
- Tradeoffs: `review` gains options that only some roles use, and the built rule that a review follows a check must be limited to reviews of a commit when the first other role is built. 
- Changes if: a planned review needs a session policy, a tool set or a verdict that would weaken the rules of the code review.

### D75 Two reviewers at the same time inside one review step (maintainer, 2026-12-24; details default)
- Position: a profile may name two reviewers (`[[reviewers]]`), for example one on Claude Code and one on Codex. They are two sessions of one review step, on one commit with one brief, and the driver joins their reviews into the step's one result: `ok` needs both, one rejection rejects. Narrows D24: sessions may run in parallel inside a review step; there are still no parallel blocks, and the lane, its cursor and its caps do not change. Rules: `m2-contract.md` section 8.
- Reasons: two model families find different defects, and a second review after the first would double the wait of every round. The step stays the unit of attempts, limits, resume and routing, so the reducer needs no notion of parallel work; the core stays synchronous (D1), with one plain thread per session.
- Rejected: parallel blocks in the lane (join rules, partial resume and two cursors for one use); merging equal findings (needs judgement; a repair can answer both at once); a worktree per reviewer (setup time, and reviewers change nothing); stopping the second session after a rejection (its findings save a round).
- Tradeoffs: two sessions per round; a round is as slow as the slower reviewer; both share one worktree, so a stray file of one holds up the other; a session without a result makes both run again; half the blocking findings for each.
- Changes if: the second reviewer rarely finds a blocking defect the first missed, or a third reviewer or another parallel step is wanted (then parallel blocks are weighed again).

### D76 Default reviewers in the machine config (maintainer, 2026-12-24; details default)
- Position: the machine config may hold `[[reviewers]]` with the keys and rules of the profile's. They apply to the `feature` lane when the profile has neither `[[reviewers]]` nor `[classes.reviewer]`; the repository wins as a whole. `start-build` adds them to the build's frozen `profile.toml`. Rules: `m2-contract.md` section 8.
- Reasons: one place for all repositories of a machine. With the frozen profile as the one source, resume and the MCP server need no change, and the log needs no field.
- Rejected: merging entries or keys (which reviewer runs would depend on two files); a new event field or a second frozen file (more to read and check on resume).
- Tradeoffs: the frozen `profile.toml` can differ from the committed one; a comment in it says why. Two machines can review the same repository differently unless its profile names the reviewers.
- Changes if: another profile key is wanted as a machine default.

### D77 Lanes are Python scripts driven by the engine, resumed by replay (maintainer, 2026-12-25; details default)
- Position: a lane is a Python file with `def main(lane)`. `lanefactory` starts it as a child process and answers its calls one at a time over JSON lines; each call (`design`, `author`, `change`, `check`, `review`, `run`, `ask`, `reset`, `finish`, `done`, `fail`) is recorded in the log under an id made of scope, label and count. State is the log; a resumed build starts the script again from the top, recorded calls get their recorded results, and any difference stops the build before new work. The engine keeps every rule about a pass, the branch, the merge and spending, whatever the script says. Each lane decides about review: `finish()` without a review of the final commit is refused with the fix, a lane without review writes `finish(review=False)` and the outcome shows `review: none`; a rejection of the final commit always refuses; no profile or machine key. `feature` keeps its review, `direct` has none. A repository adds lanes as `.lanefactory/lanes/<name>.py` at the base commit, chosen with `--lane <name>`, winning over a built-in of the same name. `python3` becomes a requirement, also for the built-in lanes. Tests are not run again after the merge rebases onto a moved target (D53; since D91 an option). The design, with the API, the replay rules, the guarantees and what each slice built: `docs/lane-scripts.md`.
- Evidence: modelled lanes for ten task types (feature, direct, upgrade, migration over a found list, bug with a test proven on the old code, milestones, performance, competing attempts, security with an approval, review-only); three authors writing the same lanes separately each found the replayed script easier to read than `next(state)` and made mistakes with hand-made call names in the latter; a prototype on a fake engine with a real log ran all ten lanes in 40 scenarios, killed at every point and resumed, 1,085 runs, all ending the same, each of the 244 kills between effect and record repeating only the open call; reviews by two model families.
- Replaces D24 (lanes as data, the cursor and the repair target, the caps per block, `--skip`); with slice 6 the review of `direct` in D49 and D51 goes. Touches D72 (the rule applies to log version 4 and the frozen script), D75 and D76 (two reviewers, and the machine's default reviewers, serve every lane that calls `review`, not only `feature`).
- Rejected: `next(state)` with saved state (more literal as a state machine, easier to edit mid-build, but loops become phase names and indexes; no later switch planned); a script that calls the CLI (nothing restarts it after a crash); an embedded language (a crate, fewer readers); more lane keys or a routing hook (each need becomes a key, the warning in D24); a model choosing each step (tokens, not repeatable); a review switch in the profile.
- Tradeoffs: no proof of a route before the start; no fixed picture of the future in `show-build`; authors must keep plain code repeatable; a Python requirement for a tool that ships as one static binary; an unreviewed pass is one keyword away and visible only in the script and the outcome; a repository lane can shadow a built-in; `fail` can be reopened; a rebased merge is untested.
- Changes if: the real-build trial on `feature` and `migrate` before the TOML goes shows replay to be hard to work with (then the edit rules are revised before slice 6); passes with `review: none` break targets (then a repository or machine setting may forbid them); `merged-rebased` results break targets (D53).

### D78 State from the log alone, what comes next from a chooser; log version 4 (maintainer, 2026-12-25; details default)
- Position: slice 3a of D77. The fold records what happened and reads only the log. A `Chooser` is given the ordered history of calls and answers with a call, an ending or a stop; the engine admits or refuses the answer. The TOML lanes run through one list chooser, and what they do is unchanged. Log version 4: `step.opened` names `op`, `use`, `try` and the hash of the arguments kept in `call.json`; `step.result` the hash of each result file; the record step's `step.opened` the admitted ending, so it is durable before the handoff is written. Version 3 is refused as older. Only going on with a build reads `lane.json`.
- Reasons: a script (slice 4) has no list of blocks a fold could walk, so it can only replace something that is asked. `show-build` and a session's result no longer depend on the lane file. An ending in the log is finished after a crash without asking again, which a script could answer differently. The arguments and hashes let a replay notice a change; adding them now avoids another version for slice 4.
- Rejected: keeping the cursor in the fold beside the chooser (two ways to decide, which can disagree); an event kind of its own for the ending (one more state between the ending and the record step); a decoder for version 3 (nothing is published, D72, and running builds can be finished first).
- Tradeoffs: every turn reads and hashes the files of all steps; a changed or lost result file stops the build, where before it went unnoticed; the list chooser works out the route from the start each time.
- Changes if: the script chooser of slice 4 needs something the history does not hold; reading the whole history each turn is slow in builds of hundreds of calls.

### D79 The engine's own rules for passes and for endings without a result (maintainer, 2026-12-25; details default)
- Position: slice 3b of D77. Between a chooser's answer and its admission the engine applies rules no chooser can change. A pass needs a change, a passed check of the profile's tests at exactly the final commit (the engine makes one, `final-check`, when there is none, and ends the build `fail` when it rejects), and no label whose newest review of that commit rejected; without any review of it the chooser must waive the review, and the build then says `review: none`. A step that ends without a result is retried once at once, then the build stops until a plain resume; the sixth such ending or timeout of one call ends it `limit` `no-result`. A resume credits nothing, except after a usage limit; an answer credits as before. The TOML caps and session limit come first. Rules: `m2-contract.md` section 3.
- Reasons: a script (slice 4) is written by anyone, and what `pass` means must not depend on it. The old ending `blocked` after two silent sessions made the caller invent an answer to a question nobody asked. With a credit for each resume nothing bounded what a session that never answers may spend.
- Replaces the credits a resume gave for retries in M2, except for the usage limit, and the fixed question after two endings. `skeleton` passes now say `none` instead of `unreviewed`.
- Rejected: a refused pass as the outcome `fail` (the build has not failed, and a corrected chooser can go on); showing the engine's check in the history (a replayed script never asked for it); checking the retry rules in the fold too (logs written before would no longer load).
- Tradeoffs: until `--from` and `--max-sessions` exist (slice 4), a build at its session limit or with six endings at one call cannot be continued; a driver stopped often uses up the attempts of its step.
- Changes if: builds end at a cap mostly because their driver was stopped; a runtime's usage limit is not recognised and uses up sessions as endings without a result.

### D80 A Python lane file drives a real build (maintainer, 2026-12-25; details default)
- Position: slice 4a of D77. `start-build --lane FILE.py` runs a script with `change`, `check`, `review`, `scope`, `finish` and `fail`; everything else is refused before the start, by name and line. The script is a chooser and writes nothing: its records are a pure projection of the history, so a finished call has one record, its `step.result`. The build runs its own copy of the lane's folder and the helper, named by `lane_hash`. Branch and worktree go back to the logged head only once the script has asked for something else than the unfinished session call, with the leftovers saved under refs of the build first. A stop of the script is no outcome: exit 1, and a plain resume goes on. A check of a commit that passed runs nothing and names the check that ran. Rules: `m2-contract.md` section 14; differences to the TOML lane: `lane-scripts.md` section 17.
- Reasons: two records of one call can disagree after a crash. A lane that changes under a running build breaks replay. A retry must find the work the lost session left, and a replaced call must not lose it. Tests are the slowest part of a loop, and a replayed or repeated check at the same commit has nothing to find.
- Rejected: a records file of the host beside the log (a second truth); putting the branch back at every resume (the work of a killed session would leave its retry); a script error as the outcome `fail` (paid work would end with it); an event of its own for a repeated check (a finished call has one kind of record).
- Tradeoffs: a script build has no session limit until 4b; a script with a mistake can be continued but not corrected until 4c; a flaky test that passed once at a commit is not run again there.
- Changes if: starting the script again from the top is slow in builds of hundreds of calls; lanes need more than 200 files beside them; tests turn out to depend on more than the commit.

### D81 Repositories define their own lanes; the everyday calls and a session limit (maintainer, 2026-12-25; details default)
- Position: slice 4b of D77. `.lanefactory/lanes/NAME.py` at the base commit is a lane, chosen by `--lane NAME` or the profile's `lane`, and wins over a built-in of that name; the start says which one runs. Built calls: `design`, `change`, `check`, `review`, `scope`, `finish(report, review, merge)`, `done`, `fail` and the helper `accepted`; the rest is refused by name and line before the start. `prompt` and `inputs` go into the brief alone. A static problem refuses a start, a problem in the dry run only warns. A script build ends `limit` `sessions` at `max_sessions` (profile, default 12) and continues with `resume-build --max-sessions N`. `done` ends a build that changed nothing: exit 0, or 5 when its commit was rejected. Rules: `m2-contract.md` section 14.
- Reasons: a lane is part of the repository and must be the one of the commit that is built. The cached start of a session is shared by all lanes only when nothing of a lane enters it. Made-up results can break a good lane, a wrong name cannot be right. A lane may loop over a list found at run time, so only a limit for the build bounds it, and work that is paid for must not end with it.
- Rejected: reading the lane from the checkout (a build would depend on uncommitted files); a list of lanes in the profile (a second place to keep right); a refusal on dry-run problems; leaving out sessions that ended with a question or a usage limit, as TOML lanes do (the number shown would not be the number used).
- Tradeoffs: a new lane must be committed before it can be chosen by name; every start of a script runs it twice without agents, up to 30 seconds when it hangs; setup writes definitions that a lane may not use.
- Changes if: repositories want lanes shared between them; 12 sessions prove too few for ordinary lanes; dry-run warnings are ignored where they were right.

### D82 A lane script is corrected during its build (maintainer, 2026-12-25; details default)
- Position: slice 4c of D77. `resume-build` takes `--script FILE.py`, `--from CALL` and `--keep-changed` for script builds. A correction is one event, `corrected`; a result kept with other arguments is `call.kept`. What a rewind drops stays in the log and under refs, and decides and informs nothing. The build remembers a kept result for the exact arguments and version of the script. Rules: `m2-contract.md` section 14.
- Reasons: with one event as the point of no return a crash leaves either the old build or a correction that any later resume finishes. An append-only log needs a mark, not a deletion. A waiver that had to be given again at every resume would soon be given always, and would then hide a real mistake.
- Rejected: finding out by itself which calls an edit touches (the script is a program); deleting dropped steps; a separate event for the rewind, which could be there without its new script.
- Tradeoffs: a call put in before finished work costs that work; sessions of dropped calls stay counted; saved refs and old versions stay until someone removes them.
- Changes if: slice 5's `reset`, which moves head without dropping calls, does not fit beside `corrected`; users give `--keep-changed` out of habit.

### D83 Reviews know their part; author steps return data; lanes take arguments (maintainer, 2026-12-25; details default)
- Position: slice 5a of D77. A review's `prompt` says what it is to judge, and `accepted` gives its prompt to its reviews; without one a review judges the whole goal. `lane.author` is a session that changes nothing and returns `data`. `schema=` on `author` and `change` describes `data` with five keys of JSON Schema; the engine refuses what does not fit while the session can correct it. `by=` names a class of the profile. `start-build --arg` gives a lane arguments that are frozen with the build. After a correction the engine's final check is made again, and refs written after `corrected` are in the log (`refs.saved`). Rules: `m2-contract.md` section 14.
- Reasons: reviews of a part blocked what other parts were still to do, and paid for repairs nobody wanted. A lane that loops over a found list needs that list from the log, not from a session asked again. The schema goes into the brief and the tool stays as it is, so sessions of all lanes keep sharing the cached start.
- Rejected: changing the review role text (it is in every build's cached start); a schema in the tool list per call (the same); full JSON Schema (a dependency, or a part of it that surprises); a result of a session that left a trace counting as failed (the work is good and paid for).
- Tradeoffs: a review narrowed by mistake misses what lies outside, so a lane in parts must end with a review of the whole, which only the guide says. Arguments are plain text in the log and no place for secrets.
- Changes if: narrowed reviews let through what the last review then finds too late; lanes need schema keys beyond the five; sessions often use up their turns on data that does not fit.

### D84 Lane scripts run commands of their own, and a crash never doubles a change (maintainer, 2026-12-26; details default)
- Position: slice 5b of D77. `lane.run(label, argv, commit=, timeout_s=600)` runs a command without a session, always from the clean recorded head. Only the engine commits what it changed and moves the branch; anything else it changed goes under refs. A receipt, stored before the branch moves, is the point from which the command does not run again. All tries share a run id, which the command gets as the key for effects outside. A non-zero exit, a signal and the time limit are values. A successful command is no evidence for a pass. Slice 5 is three builds: 5a, 5b `run`, 5c `reset`. Rules: `m2-contract.md` section 14.
- Reasons: upgrades, generators and searches need no agent. "At least once" alone would have applied an edit twice after a crash. Effects outside the repository cannot be made exactly once from here, but a stable key lets the other side do it.
- Rejected: commits made by the command (nobody could tell them from a crash's leftovers); leaving new files in the worktree (the tests would see what the commit lacks); taking the exit code of a command as a check (a lane could then pass without the profile's tests); a run id per try (useless as a key).
- Tradeoffs: a command that was cut off runs again from the start; saved refs and `runs/` folders stay until someone removes them, so large refs are named with their size.
- Changes if: lanes need long commands that can go on where they stopped; saved refs or outputs fill disks.

### D85 A lane script goes back with `reset`: head moves, the history does not (maintainer, 2026-12-26; details default)
- Position: slice 5c of D77; slice 5 is complete. `lane.reset(to)` moves the logged head, the branch and the worktree to the base or to any head of the kept history, also one that is not an ancestor. No call is dropped. The head it leaves gets a ref, then `head.set` is logged, then the branch moves. Checks and reviews count per commit, those that rejected too. `--from` still goes to the head recorded before its call, and what dropped calls found does not count when their commit is reached again. A reset cut off after `head.set` is completed or undone, never passed over. Rules: `m2-contract.md` section 14.
- Reasons: a part that failed must not keep the others from landing, and two attempts need the same start and a way back to the better one. Evidence of a commit is as true after a reset as before it, so nothing has to be paid for twice.
- Rejected: dropping the calls after the target, as `--from` does (the script would be told another history on the next run); any commit of the repository or a saved ref as a target (nobody recorded how it came about); resolving short ids and ref names; a reset as an optional field of the next step (a crash between the two would leave the head unclear).
- Tradeoffs: saved refs grow by one for each reset. A review label used in two attempts goes on with the same rounds; only the guide says to give each attempt a scope.
- Changes if: lanes often need work back that only a saved ref has; attempts are to run side by side (then each needs a branch of its own).

### D86 The built-in lanes are scripts, and `direct` has no review (maintainer, 2026-12-26; details default)
- Position: slice 6a of D77. `feature`, `direct` and `skeleton` are Python files in the binary, started like a lane of the repository; every new build is a script build and needs `python3`. A lane decides about review by calling it: `direct` and `skeleton` do not. Used-up attempts end `fail` with the lane's reason, a test command that cannot run stops the build, and the one session limit is `--max-sessions`, else the profile's `max_sessions`, else 12. TOML lanes only continue builds that were started with one; 6b removes them. Replaces D24, D49 and D51. D72 (what is frozen is hashed as stored, and old logs stay readable) holds for the copy of a script; D75 and D76 (two reviewers, the machine's reviewers) hold for every lane that calls `review`. Rules: `m2-contract.md` sections 8 and 14.
- Reasons: one way to run a lane instead of two with small differences; the lane a user copies is the one the tool runs; the profile checks no longer guess from blocks what a script will call.
- Rejected: a switch back to the TOML lanes (two paths to keep equal); a review in `direct` by the worker's class (a script asks for the reviewers of the profile, and `feature` is there for who wants a review); making only the definitions a lane uses (nobody knows them before the script has run).
- Tradeoffs: `python3` on every machine; every runtime the profile names must be there, also when the lane does not use it; small changes on `direct` go in unreviewed.
- Changes if: changes from `direct` often turn out to need a review (then the script gets one again, not a flag).

### D87 Git refuses a session's push, not a pattern on the word (maintainer, 2026-12-27; details default)
- Position: amends the push part of D9's Claude Code mapping; its promise ("`git push` and other writes to remotes") stays. A command that only holds the word push goes through, commits included. The deny list has one push rule, `Bash(git push*)`, for a push typed as a command. What it misses (`git -C dir push`, `git -c k=v push`, `send-pack`, a script) git refuses itself: two files in the step folder, named to it by `GIT_CONFIG_COUNT/KEY/VALUE` in the session's environment, turn every transport off inside the target repository, and elsewhere send pushes to network addresses to a scheme that does not exist and turn ssh off. Only Claude Code sessions get the variables; gates, the environment file's own run, the driver's git calls and Codex sessions do not. Rules: `m1-contract.md` section 7.
- Reasons: `Bash(git *push*)` also matched the text of a heredoc or a commit message; in the logs of six builds it refused seven such commands and not one push. The literal rule would have hit none of the 4,710 logged shell calls.
- Rejected: a `pre-push` hook (`core.hooksPath` replaces the repository's own hooks, `--no-verify` skips it, `send-pack` does not run it); the same for Codex (its sandbox has no network, and a count without its keys, should Codex filter those names, would fail every git command).
- Evidence: `tests/push_rule.rs` runs real git with the session's variables, each refused push also without them, where it arrives. Real sessions of 2026-12-28 (CLI 2.1.358, Haiku, only a local bare repository): a commit whose message says "calls push; no git push here" and a heredoc with `a.push(1)` passed; `git push` and `cd . && git push` were refused by the rule, `git -C . push` and `git -C <main checkout> push` by git (`transport 'file' not allowed`).
- Tradeoffs: inside the target repository `fetch`, `ls-remote` and `git submodule update --init` fail too, and ssh fails in the whole session; what needs them belongs in the environment file. A push git refuses is a failed command in the stream, not an entry in `permission_denials[]`. A heredoc with a line that starts with `git push` may still be refused, and so is a `git push` typed for a temporary repository (`git -C`, or a script, works there).
- Still a guard against honest mistakes. Known ways through: overriding it (`-c protocol.<name>.allow=always`, `GIT_ALLOW_PROTOCOL`, `GIT_CONFIG_PARAMETERS`, clearing the variables or setting a `GIT_CONFIG_COUNT` of one's own); from another clone, by script or `git -C`, a remote with an https `pushurl`, a longer https `pushInsteadOf` of the user's, an `insteadOf` alias of the user's that ends at https, or a local path; tools that do not use git's transports (`gh api`, `git lfs push`, libgit2, `curl`); git before 2.31, which ignores the variables (not tested).
- It fails open: git ignores an included file that is missing, without a word, so a session whose `git-repo.conf` or `git-all.conf` is gone has only the deny rule. A path that is not UTF-8 would miss its file or repository in the same way; the driver refuses to start a session with one (`SessionInput::validate`).
- Changes if: a push gets through by mistake, or builds often need a fetch in the target repository.

### D88 Selected tests are entries of `[[tests]]` and never make a pass; a quick test command for the worker (maintainer, 2026-12-28; details default)
- Position: a tool that picks the tests a change affects stays external (D26) and plugs in through a command that prints one report (`selecting-gate.md`). Built: the profile key `quick_check`, which the brief of a change step names; its answer is advice, and lanefactory neither runs it nor records it. Built with D89: `evidence = "selected"` on a `[[tests]]` entry, whose `fail` rejects the check at once, at most once in a build, and whose every other answer goes on to the full entries. This replaces what D26 had planned: a table of named gates, a fallback from a selected to the full run, a pass on selected evidence, and a command `test-changes`.
- Reasons: `[[tests]]` is the only gate list that exists, and its order matters because an earlier entry may prepare the worktree; a full run after a selected failure, as `fallback` had it, would take away the time the early answer saves; the merge runs no tests of its own (D54), so the full tests belong in the check.
- Rejected: a pass on selected evidence; selected and full tests side by side; a rerun at the base commit to tell a wrong failure from a real one.
- Tradeoffs: a selected pass saves no time in the check, since the full tests still run; a wrong selected failure takes one repair, one round and one session.
- Changes if: selected failures often turn out wrong, or the full tests of a repository are hardly slower than the selected ones (then only `quick_check` pays).

### D89 The log says what a selected entry answered; version 4 stays (default, 2026-12-28)
- Position: `[[tests]]` entries with `evidence = "selected"` are built as D88 planned them (`selecting-gate.md`, section 2). The log keeps version 4 and gains words: evidence `selected` of a gate entry (a gate record stays `full`), its result `no-answer` (`partial` or `unavailable`), its reason `report` (the command ended and its report cannot be used), and one optional field `selected` with `verdict`, `tests`, `summary` and `problem`. The log refuses an accepted record that rests on selected evidence. That selected entries have decided their one check is read from the closed checks, dropped ones included; no event says it.
- Reasons: a log without a selected entry is byte for byte as before and old logs still read, so a new version would only shut out older binaries from logs they understand; those refuse a log with the new words, as they refuse any word they do not know. A `partial` answer must be neither a pass nor an error to whoever reads the log.
- Rejected: version 5; a separate event for the answer; an event for "selected entries stay out", which could contradict the checks.
- Changes if: a change of the log needs a new version for another reason.

### D90 The merge tests a rebased commit before the target moves (default, 2026-12-28; only with `merge_tests = true` since D91)
- Position: replaces the second sentence of D54 and the accepted risk in D53. When the automatic merge rebased the branch, the profile's full `[[tests]]` run on the rebased commit in the build's worktree, and only a pass moves the target; anything else is `not-merged` with the branch and the build worktree back at the verified commit, without what the tests left there, and the outcome stays `pass`. A target that moves during the tests is rebased onto and tested again, at most three rounds. A rebase that gives a tree that already passed runs nothing, and neither does a merge without a rebase. The evidence is an event of its own, `merge.tested`, tied to the rebased commit, with `merge.moved` for a moved target; the log keeps version 4 (as in D89). `merged-rebased` keeps its name; `verify`, `review` and `branch:` stay about the verified commit. The review is not repeated.
- Reasons: in repositories where a merge is live at once, a combination that fails would be in use before anybody runs the tests. Selected entries stay out because they never make a pass (D88).
- Rejected: a second `verify.recorded` for the merge, which would change what `verify` is about; tests on the published merge commit, which is too late; trying the merge again on `resume-build`, which would need the environment and could run for as long as the tests; no limit on the rounds.
- Tradeoffs: a merge into a moved target takes as long as the tests, up to three times. A driver killed during the tests ends `not-merged` although the tests might have passed. The review has not seen the combination.
- Changes if: targets move so often that three rounds are not enough (then merges need a queue), or the tests take so long that a selected run has to do.

### D91 The tests on a rebased commit are an option, off by default (maintainer, 2026-12-28)
- Position: amends D90. The optional boolean `merge_tests` of `.lanefactory/profile.toml` turns the tests on a rebased commit on; absent or `false` is off. Off: D54 holds again, with the accepted risk of D53: a rebase without conflicts is merged at once, as `merged-rebased`, with no test run, and the final line (`merge-tests: none`), `show-build` and the handoff say that the merged tree was not tested. On: D90 as it stands. The value is frozen in `build.created` (written only when true), so a resume does not read the profile again and older logs read as off. The log's rule that a rebased merge needs its test record holds exactly for builds with the option on, now also when a log is read.
- Reasons: whether a second run of the full tests is worth its time depends on the repository: it is where a merge is live at once, and mostly is not where the caller tests the target anyway.
- Rejected: on by default; a flag for one build (nobody asked for one).
- Tradeoffs: with the option off a combination that fails can reach the target, and be pushed: the caller is not expected to run the full tests again after a rebase without conflicts, only after resolving a conflict.
- Changes if: untested `merged-rebased` results break targets in practice (as D53).

### D92 A change is reviewed before the full tests, where the worker has a quick test command (maintainer, 2026-12-29)
- Amends D54, which had every repair go through the tests first: a review may come before the full tests as long as the worker runs a quick check.
- Position, when: the new order holds for a build whose profile has `quick_check`: change, review, and the full tests on the commit the review accepted. Without `quick_check` it stays change, full tests, review. No new profile key. It holds for the first change and for every repair, in the built-in lane `feature` and in the helper `accepted(lane)`.
- Position, what a pass needs does not change: the full tests passed and all reviewers accepted, both on the final commit. If the tests reject an accepted commit, the repair makes a new commit, which needs an accepting review and the full tests again. The engine enforces this for either order, not only the lane script (`m2-contract.md`, section 3).
- Position, the quick check stays the worker's own: lanefactory neither runs it nor takes its answer as evidence. `pass` and `partial`: go on to the review. `fail`: the worker repairs, or says in its summary why the failure is not from its change. No answer (`unavailable`, broken, timed out, nothing affected): the worker runs the tests that cover its change and names them in its summary. The order of the lane does not depend on the answer.
- Reasons: in 82 builds the tests rejected 6% of the commits and the reviews 58%; 92 full test runs were spent on commits that were then rejected.

### D93 A defect blocks a review only when real use can reach it (maintainer, 2026-12-29)
- In short: unlikely cases that fail fast, and wording that is not critical, do not block.
- Position, what blocks: a wrong result, lost work or lost data in normal use; the same in a rare case that real use can reach, however rare, when it stays silent or cannot be undone. A blocking finding on a defect says how real use reaches the case: who does what, or which events happen in which order. This replaces "a defect with a concrete failing input" in the review role.
- Position, what is `minor`, and still reported: a case real use cannot reach; an unlikely case that fails at once with a clear error; a wish for another test, proof or document although the behaviour is right; wording that misleads nobody; what the goal or the design settled.
- Position, where: both review roles have the same wording. With `--review-brief` the brief still decides where the two differ (D67).
- Unchanged: these block as before: an unmet requirement or Acceptance item in a case the goal is about; something let through that must be refused; tests deleted, skipped or weakened; behaviour changed outside the goal; committed build output; wording that leads to a wrong or harmful action. The limit of blocking findings, the format of a finding and leaving no trace stay too.
- Tradeoffs: more findings arrive as `minor` and are not repaired in the build; the handoff shows them.
- Changes if: a defect held `minor` under this rule breaks real use.

### D94 A profile can name a Claude Code agent file as a reviewer or the worker (maintainer, 2026-12-29; details default)
- lanefactory can work with Claude Code's own agent definitions, for example a `reviewer` agent of a folder; primers and roles stay as they are. The design is `docs/agent-files.md`.
- Position: `agent = "<path>"` in a `[[reviewers]]` entry or `[classes.worker]`. The file is read at the base commit and frozen, so a build cannot change its own judge. Its text goes into the brief, its model and effort stand under the profile's, and its tools can only narrow those of the session. What it asks for that a build cannot give is refused or reported, never dropped in silence.
- Position, severity: an agent file says what to examine; what blocks stays with D93, or with `--review-brief`. Letting a file decide this would widen D93. It can be opened later without breaking a profile; the reverse cannot.
- Position, first release: a reviewer whose file leaves out Bash is refused; files of the user's home folder are not read; a folder's reviewer always runs and judges the whole change. These three, and severity, are defaults.
- Reasons for the brief: the role is there already, and one definition per class stays. In 10 runs each on the default reviewer model the agent's rule was applied 10 times from the brief and 10 times from the system prompt.
- Rejected: Claude Code finding the file itself, since it would read the worktree the worker has just edited, with its `CLAUDE.md` and hooks.
- Changes if: read-only reviewer files turn out to be the usual case.

### D95 Lane calls that were never built are gone from the API (maintainer, 2026-12-30)
- Position: `lane.ask`, `at=` of `check` and `run`, and a snapshot as an entry of `inputs=` no longer exist. A lane that writes them is refused before a build like any other unknown call or argument.
- Reasons: nothing used them, and taking a public call away after the first release breaks the lanes of others. Changes if: a real lane needs one; then it is added as a new call.

### D96 The TOML lanes are gone (maintainer, 2026-12-30)
- Position: slice 6b of D77. A lane is a Python script and nothing else. The lane format, the list chooser and every branch for a build without a script are removed; `profile.toml` and `config.toml` are settings and stay.
- Position, old builds: `show-build` still shows a build that ran a TOML lane. `resume-build` and `cancel-build` refuse it with exit 2, write nothing and stop no process. The text keeps the words "written by an older lanefactory", which programs outside this repository look for. One set of rules reads every log of version 4; versions 1 to 3 are refused as before.
- Reasons: one way to describe a lane; about 2,400 fewer lines, tests included; no build needed the old path any more.
- Rejected: a separate reader for old logs, or a stored copy of their results: 14 finished TOML builds were read by the rules of script builds with the same outcome and merge status.
- Tradeoffs: an unfinished TOML build can be neither continued nor cancelled, and one would stand in the way of `resume-build` and `cancel-build` without an id. None existed.
- Changes if: nothing planned; a lane without Python would be a new design.

### D97 Builds run at nice 19, and each step on at most 8 CPUs (maintainer, 2026-12-30; details default)
- In short: lower priority and a cap on CPUs for each build; no limit or queue across builds.
- Position, priority: the driver of `start-build` and `resume-build` sets itself to nice 19; all children inherit it. No key.
- Position, cap: each test command, `run` command, session and run of the environment file gets the `max_cpus` (default 8) least busy CPUs by affinity when it starts. It bounds CPUs, not a count of processes, and not memory.
- Position, shared servers: `MSBUILDDISABLENODEREUSE`, `UseSharedCompilation=false`, the Gradle daemon off, unless the environment file says otherwise. No factor on time limits; a project raises its own.
- Reasons, measured on one shared CPU: against a normal process nice 10 still takes 8.6 %, nice 19 1.7 %. Affinity takes cargo, dotnet, Gradle and `node --test` from 24 to 8 or fewer at once and also bounds nested parallelism, which variables such as `DOTNET_PROCESSOR_COUNT` do not. Without the variable a nice 19 build had 3 of 6 projects compiled by old servers at nice 0 with 24 CPUs.
- Rejected: a fixed set of CPUs (builds would sit on the same ones, and nice 19 beside a busy CPU starves); a cgroup or systemd scope made by the tool (not portable). Measured on a desktop: started from a scope that also has normal work, a build leaves an app in another scope 0.92 of a shared CPU; in a slice of its own with a low weight (30 against 100) only 0.64, because nice cancels out when all processes of a scope have the same. A scope with `CPUWeight=1` per build gives 0.96: not worth its new ways to fail, but the first thing to try if a desktop still lags.
- Tradeoffs: a test can take up to three times as long on a machine of 24 threads; builds pay the start of compiler servers each time.
- Changes if: tests reach their time limits for lack of CPU, or a build still disturbs the desktop.

### D98 Claude's login variables reach Claude Code sessions only (maintainer, 2026-12-30; details default)
- In short: a login that the environment file sets for Claude, such as `CLAUDE_CODE_OAUTH_TOKEN`, no longer goes to Codex sessions, tests and other commands.
- Position, who: every Claude Code session gets them, also after a resume. A Codex session, `codex login status`, a test command, a merge test, a `lane.run` command and the tool's own git calls do not. All other variables go where they went.
- Position, which: one list, `LOGIN_VARS` in `src/claude.rs`, read off the program text of Claude Code 2.1.358. Other modules ask the runtime. Folders, addresses and the cloud providers' own logins (`AWS_*`, Google) are not in it: tests may need them. Token names that only a program hosting Claude Code sets are left out too.
- Position, whichever file: the names are withheld also when the repository's own file sets them. A repository whose tests call the Anthropic API passes the key under a name of its own and sets `ANTHROPIC_API_KEY` in the test command (`using.md`, "The environment file").
- Reasons: 55 of 367 recorded Codex launches listed `CLAUDE_CODE_OAUTH_TOKEN`, and every command the driver started got it too.
- Rejected: telling the repository's variables from the machine's. One file is in force, and when it sources the other a shell does not say whose line set a variable; sourcing both files apart would be new machinery and a change of what `env_file` means.
- Rejected for now: `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB`, a switch of Claude Code that keeps logins from the commands of a session. Its effect on a build is not measured.
- Tradeoffs: a Claude Code worker's own shell calls, the quick check among them, still have the login. A repository that relied on `ANTHROPIC_API_KEY` in its file has to change its profile.
- Noted, not changed: the other direction holds as before. A Codex or OpenAI login variable in the environment file reaches Claude Code sessions and all commands.
- Changes if: the scrub switch is measured to work in a build, or the list differs in a newer Claude Code.

### D99 A git lock file left in the build worktree is removed when nothing can hold it (maintainer, 2026-12-30; details default)
- In short: `index.lock` and `HEAD.lock` of the build worktree's own git folder no longer stop a build after a killed git command. Every other lock is only named.
- Position, what: a regular file of the same user, in the git folder of the linked worktree, whose `gitdir` file leads back to that worktree (a command may have put another checkout's `.git` there), with no living process that works there, has the build's goal in its environment or has the file open. Leftover sessions and commands are stopped first. In doubt the file stays, and the build stops with a message that names it and the process.
- Position, when: as a driver takes over, before every step, before an ending the lane asks for (its way back to the head writes the index), after a `lane.run`. Before every step and not only after an abnormal ending, because a test ended at its time limit closes its step with a normal result.
- Position, the ref lock of the build's branch: not removed. Only the build writes that branch, but the file lies in the shared folder, where the user's `git gc`, `git pack-refs` or a fetch may lock it too, and nothing marks those processes. Git holds a ref lock for an instant, so one left behind is rare; the stop names it.
- Reasons: a crash test once ended `ended twice in a row without a result` at a resume. A planted `index.lock` gives the same end at the same steps, before this change, and the message did not name the cause. The lock of that one run was not caught: that cause is likely, not proven.
- Rejected: removing the ref lock, `packed-refs.lock` or `config.lock` (above); removing by age, since a slow git command in a large repository is no dead one; a message alone, since an unattended build would still stop for a file nobody holds.
- Tradeoffs: a shell or an editor left open in the build worktree makes a lock count as held, and the build stops where it could go on. A process whose `/proc` entries cannot be read is not seen.
- Changes if: a lock is removed under a living git command, or ref locks turn out to be left behind in practice.
