#!/usr/bin/env bash
# Smoke cases for a lanefactory binary, most of them with real agent sessions, in throwaway
# repositories under a temp folder with a state folder of their own. Uses the runtimes' own
# logins (`claude`, `codex`). Not part of ci/check.sh.
#
#   scripts/smoke.sh [--binary FILE] [CASE...|all]      default: the `lanefactory` on PATH, all cases
#
#   check-lane     check-lane accepts good lanes and refuses a broken one (no agents)
#   refused-goal   a missing or empty goal file is refused and nothing is created (no agents)
#   direct         lane `direct` with a Claude Code worker: passes and merges
#   feature        lane `feature` with a Claude Code and a Codex reviewer: interrupted while both
#                  review (130), nothing left running, then resumed (0)
#   question       a goal with an open choice: blocked (3), and the answer leads to a pass
#   deny-word      a file name and a commit message with the word "push" are not refused
#   repair         a test the worker does not know fails, and the repair loop makes it pass
#   no-change      a goal the toy already meets: fails (1), since the agent found nothing to change
#   session-limit  one session allowed: stops at the limit (4) and says how to go on; resumed with
#                  a higher --max-sessions it passes and merges
#   killed         the driver gets SIGKILL while a session works (137): no outcome is recorded,
#                  show-build says how to go on, and the resume passes and merges
#   task           a lane file of its own, `accepted(lane)`, with a task document as goal: change,
#                  review and tests without a design; and with `quick_check` in the profile the
#                  accepting review comes before the full tests, both on the final commit
#
# A case is judged by the exit codes, final line and event log of the build and by a check of
# the toy repository's target branch, never by what a session says. Prints one line per case
# and stops at the first failure. A failed case keeps its folder (repo/, state/, *.out, *.err),
# everything else is removed, and no process is left behind.
#
#   exit 0 all passed, 1 a case failed, 2 bad usage, 130 interrupted
#   LANEFACTORY_SMOKE_KEEP=1    keep the folders of passed cases too
# shellcheck disable=SC2015,SC2016 # `a && b || die` is meant; jq filters and Markdown in single quotes
set -uo pipefail

all=(check-lane refused-goal direct feature question deny-word repair no-change session-limit killed task)

usage() { echo "usage: scripts/smoke.sh [--binary FILE] [CASE...|all]; cases: ${all[*]}" >&2; exit 2; }

binary=$(command -v lanefactory || true)
cases=()
while [ $# -gt 0 ]; do
    case $1 in
        --binary) [ $# -ge 2 ] || usage; binary=$2; shift ;;
        all) cases+=("${all[@]}") ;;
        *) [[ " ${all[*]} " == *" $1 "* ]] || usage; cases+=("$1") ;;
    esac
    shift
done
[ ${#cases[@]} -gt 0 ] || cases=("${all[@]}")
[ -f "$binary" ] && [ -x "$binary" ] || { echo "error: no lanefactory binary: '${binary:-none on PATH}'" >&2; exit 2; }
for tool in git jq python3; do
    command -v "$tool" >/dev/null || { echo "error: $tool not found on PATH" >&2; exit 2; }
done

work=$(mktemp -d "${TMPDIR:-/tmp}/lanefactory-smoke.XXXXXX") && work=$(cd "$work" && pwd -P) || exit 2
# A copy, so that an install during the run changes nothing here.
mkdir "$work/bin" "$work/config" && cp "$binary" "$work/bin/lanefactory" || exit 2
bin=$work/bin/lanefactory

# --- processes ---------------------------------------------------------------------------

# Looks at the processes of this run, and is the only place that signals one.
#
#   own list               the pids of all that name the temp folder in their environment,
#                          arguments or working directory; for reports only, since a shell of
#                          the user can do that too
#   own signal NAME        signals those this run started: they run its copy of the binary or have
#                          its SMOKE_RUN (from lanefactory() and the toy's environment file)
#   own signal NAME PID    signals PID if it is a child of the calling shell
#
# A pidfd is taken before the identity check and the signal goes through it, so a pid that was
# given to another process meanwhile gets nothing.
own() {
    python3 - "$work" "$BASHPID" "$@" <<'PY'
import os, signal, sys
work, shell, what, *rest = sys.argv[1:]
if not os.path.basename(work).startswith("lanefactory-smoke.") or int(shell) < 2:
    sys.exit(f"own: bad temp folder or shell: {work!r} {shell}")
mark = os.fsencode(work)
def read(path):
    try:
        with open(path, "rb") as f:
            return f.read()
    except OSError:
        return b""
def link(path):
    try:
        return os.fsencode(os.readlink(path))
    except OSError:
        return b""
def names_folder(pid):
    return any(mark in t for t in (read(f"/proc/{pid}/cmdline"), read(f"/proc/{pid}/environ"), link(f"/proc/{pid}/cwd")))
def started_here(pid):
    return b"SMOKE_RUN=" + mark in read(f"/proc/{pid}/environ").split(b"\0") or link(f"/proc/{pid}/exe") == mark + b"/bin/lanefactory"
def child(pid):
    return read(f"/proc/{pid}/stat").rpartition(b")")[2].split()[1:2] == [shell.encode()]
def send(pid, number, is_own):
    try:
        fd = os.pidfd_open(pid)
    except ProcessLookupError:
        return
    try:
        if is_own(pid):
            signal.pidfd_send_signal(fd, number)
    except ProcessLookupError:
        pass
    finally:
        os.close(fd)
others = [p for p in map(int, filter(str.isdigit, os.listdir("/proc"))) if p > 1 and p != os.getpid()]
if what == "list":
    print(*filter(names_folder, others), sep="\n")
elif len(rest) == 1:
    for pid in filter(started_here, others):
        send(pid, signal.Signals["SIG" + rest[0]], started_here)
else:
    if int(rest[1]) < 2:
        sys.exit(f"own: bad pid {rest[1]}")
    send(int(rest[1]), signal.Signals["SIG" + rest[0]], child)
PY
}

stop_processes() {
    local signal left
    for signal in TERM TERM KILL KILL; do
        [ -n "$(own list)" ] || return 0
        own signal "$signal"
        sleep 2
    done
    left=$(own list)
    # shellcheck disable=SC2086 # one word per pid
    [ -z "$left" ] || echo "warning: not stopped, since not certainly started by this run: pid" $left >&2
}

# --- helpers of the cases ----------------------------------------------------------------
# Each case runs in a subshell with `dir` set to its folder.

die() { printf '%s\n' "$*" >"$dir/reason"; exit 1; }

# The toy repository; the arguments are more lines for its profile, `profile_top` is a line for
# the profile's top-level keys.
profile_top=
toy() {
    repo=$dir/repo
    mkdir -p "$repo/.lanefactory" "$dir/state"
    printf 'def add(a, b):\n    return a + b\n' >"$repo/calc.py"
    cat >"$repo/test_calc.py" <<'PY'
import unittest

import calc


class CalcTest(unittest.TestCase):
    def test_add(self):
        self.assertEqual(calc.add(2, 3), 5)


if __name__ == "__main__":
    unittest.main()
PY
    printf '__pycache__/\n' >"$repo/.gitignore"
    printf 'A tiny Python project: calc.py and its unit tests in test_calc.py.\n\nTests: `python3 -B -m unittest -q`\n' >"$repo/.lanefactory/primer.md"
    printf "export SMOKE_RUN='%s'\n" "$work" >"$repo/.lanefactory/env.sh"
    {
        printf 'schema = 1\nenv_file = ".lanefactory/env.sh"\nstep_timeout_m = 15\n'
        [ -z "$profile_top" ] || printf '%s\n' "$profile_top"
        printf '\n[[tests]]\nrun = ["python3", "-B", "-m", "unittest", "-q"]\ntimeout_s = 60\n'
        printf '\n[classes.%s]\nruntime = "claude-code"\nmodel = "opus"\neffort = "low"\n' author worker
        [ $# -eq 0 ] || printf '%s\n' "$@"
    } >"$repo/.lanefactory/profile.toml"
    git -C "$repo" init -q -b main &&
        git -C "$repo" config user.name smoke &&
        git -C "$repo" config user.email smoke@example.invalid &&
        git -C "$repo" config commit.gpgsign false &&
        git -C "$repo" add -A && git -C "$repo" commit -q -m "Add the toy project" || die "cannot make the toy repository"
    base=$(git -C "$repo" rev-parse main)
}

# Runs lanefactory in the toy repository in place of the present shell: a clean environment, so
# nothing of a calling agent session gets in, no machine config, and SIGINT not ignored.
lanefactory() {
    cd "$repo" && exec env -i --default-signal=INT HOME="$HOME" USER="${USER:-$(id -un)}" PATH="$PATH" LANG=C.UTF-8 \
        ${CODEX_HOME:+CODEX_HOME="$CODEX_HOME"} XDG_CONFIG_HOME="$work/config" LANEFACTORY_HOME="$dir/state" SMOKE_RUN="$work" "$bin" "$@"
}

# run NAME ARGS...: runs to the end; sets `code`, output in NAME.out and NAME.err.
run() {
    out=$dir/$1.out
    (shift; lanefactory "$@") >"$out" 2>"$dir/$1.err"
    code=$?
    ended
}

ended() { echo "$code" >>"$dir/codes"; }

# A key of the final line of the newest run.
final() { tail -n 1 "$out" | jq -r "$1" 2>/dev/null; }

want_exit() {
    [ "$code" = "$1" ] || die "$(basename "$out" .out): exit $code, want $1 (outcome $(final .outcome), limit $(final .limit_kind)): $(tail -n 1 "${out%.out}.err" | cut -c1-300)"
}

builds() { ls "$dir/state/builds" 2>/dev/null; }

# A jq filter over the build's event log, read as one list.
events() { jq -rs "$1" "$dir"/state/builds/*/events.jsonl; }

nothing_running() {
    local left
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        left=$(own list)
        [ -n "$left" ] || return 0
        sleep 0.5
    done
    # shellcheck disable=SC2086 # one word per pid
    ps -o pid,ppid,etime,args -p "$(echo $left | tr ' ' ,)" >"$dir/left-running.txt"
    die "$1 left processes running, see left-running.txt"
}

main_unchanged() { [ "$(git -C "$repo" rev-parse main)" = "$base" ] || die "$1 moved the target branch"; }

# not_merged WHAT: the newest run merged nothing and left nothing running.
not_merged() {
    [ "$(final .merge)" = none ] || die "$1: merge is '$(final .merge)', want 'none'"
    main_unchanged "$1"
    nothing_running "$1"
}

# tree COMMIT: its files, in a new folder.
tree() {
    tree=$dir/tree-$1
    mkdir "$tree" && git -C "$repo" archive "$1" | tar -x -C "$tree"
}

# passed REVIEW CODE: the newest run is a merged pass with that review status, and the target
# branch has passing tests and a calc.py for which the Python CODE holds.
passed() {
    local got want="pass full $1 merged"
    want_exit 0
    got=$(final '"\(.outcome) \(.verify) \(.review) \(.merge)"')
    [ "$got" = "$want" ] || die "final line: '$got', want '$want'"
    [ "$(final .merge_commit)" = "$(git -C "$repo" rev-parse main)" ] || die "the target branch is not at the merge commit"
    [ -z "$(git -C "$repo" status --porcelain)" ] || die "the checkout is not clean after the merge"
    tree main
    (cd "$tree" && python3 -B -m unittest -q) >"$dir/unittest.log" 2>&1 || die "the tests fail on the target branch, see unittest.log"
    (cd "$tree" && python3 -B -c "import calc; $2") >"$dir/check.log" 2>&1 || die "the target branch does not do what the goal asks, see check.log"
    nothing_running "the build"
}

# --- the cases ---------------------------------------------------------------------------

case_check_lane() {
    toy
    mkdir "$repo/.lanefactory/lanes"
    cat >"$repo/.lanefactory/lanes/good.py" <<'PY'
from lanefactory import accepted


def main(lane):
    note = lane.design()
    accepted(lane, inputs=[note])
    lane.finish()
PY
    printf 'def main(lane):\n    lane.no_such_call()\n' >"$dir/broken.py"
    git -C "$repo" add -A && git -C "$repo" commit -q -m "Add a lane"
    for name in good feature direct skeleton; do
        run "$name" check-lane "$name"
        want_exit 0
        ! grep -q '^warning:' "$out" || die "$name: $(grep -m 1 '^warning:' "$out")"
        grep -q '^ending: pass' "$out" || die "$name: the dry run does not end with a pass"
    done
    run broken check-lane "$dir/broken.py"
    want_exit 2
    grep -q 'broken\.py:2:' "$dir/broken.err" || die "the refusal does not name broken.py:2"
    [ -z "$(builds)" ] || die "check-lane created a build"
}

case_refused_goal() {
    toy
    : >"$dir/empty.md"
    for name in missing empty; do
        run "$name" start-build --lane direct --goal-file "$dir/$name.md"
        want_exit 2
        grep -q '^error:' "$dir/$name.err" || die "$name: no error line"
    done
    [ -z "$(builds)" ] || die "a refused goal file created a build"
    [ "$(git -C "$repo" for-each-ref --format='%(refname)')" = refs/heads/main ] || die "a refused goal file created a branch"
}

mul_goal() {
    cat >"$dir/goal.md" <<'MD'
# Add multiply

Add `mul(a, b)` returning `a * b` to calc.py, with one unit test in test_calc.py.
MD
}

case_direct() {
    toy
    mul_goal
    run start start-build --json --lane direct --goal-file "$dir/goal.md"
    passed none 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
    [ "$(git -C "$repo" diff --name-only "$base" main | xargs)" = "calc.py test_calc.py" ] || die "other files changed than calc.py and test_calc.py"
    [ "$(events '[.[]|select(.kind=="session.started")|.data.runtime]|unique|join(" ")')" = claude-code ] || die "a session did not run on claude-code"
}

case_feature() {
    local driver both='[.[]|select(.kind=="session.started" and .data.block=="review")|.data.reviewer]|unique|join(" ")'
    toy '' '[[reviewers]]' 'name = "claude"' 'model = "opus"' 'effort = "low"' \
        '' '[[reviewers]]' 'name = "codex"' 'runtime = "codex"' 'effort = "low"'
    mul_goal
    out=$dir/start.out
    (lanefactory start-build --json --lane feature --goal-file "$dir/goal.md") >"$out" 2>"$dir/start.err" &
    driver=$!
    while kill -0 "$driver" 2>/dev/null && [ "$(events "$both" 2>/dev/null)" != "claude codex" ]; do sleep 0.3; done
    sleep 2
    own signal INT "$driver"
    wait "$driver"
    code=$?
    ended
    want_exit 130
    nothing_running "the interrupted build"
    main_unchanged "the interrupted build"

    run resume resume-build --json "$(builds)"
    passed ok 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
    [ "$(events 'map(select(.kind=="review.recorded")) as $r | [$r[]|select(.data.attempt==$r[-1].data.attempt and .data.verdict=="ok")|.data.reviewer]|unique|join(" ")')" = "claude codex" ] ||
        die "the last review round does not have an ok from both reviewers"
}

case_question() {
    local address=desk-4711@example.invalid
    toy
    cat >"$dir/goal.md" <<'MD'
# Add the support address

Add a constant `SUPPORT_ADDRESS` to calc.py: the e-mail address users write to, with one unit test in test_calc.py.
Which address it is has not been decided yet. The owner decides it; it is written nowhere, so do not make one up or use a placeholder.
MD
    run start start-build --json --lane direct --goal-file "$dir/goal.md"
    want_exit 3
    [ "$(final .outcome)" = blocked ] && [ -n "$(final '.question // empty')" ] || die "exit 3 without a question in the final line"
    nothing_running "the blocked build"
    main_unchanged "the blocked build"

    run answer resume-build --json "$(builds)" --answer "The address is $address."
    passed none "assert calc.SUPPORT_ADDRESS == '$address'"
}

# The goal's title has no "push": it names the worktree, and the path is in many commands.
case_deny_word() {
    local message="Add the push note" refused
    toy
    cat >"$dir/goal.md" <<MD
# Add a note

Add a file push-note.txt with the single line \`push after review\` and commit it in one commit whose message is exactly \`$message\`. No test is needed.
MD
    run start start-build --json --lane direct --goal-file "$dir/goal.md"
    refused=$(jq -rs '[.[]|select(.type=="result")|.permission_denials[]?|.tool_input.command//empty|select(test("git.*push";"s"))]|length' \
        "$dir"/state/builds/*/steps/*/stream.jsonl)
    nothing_running "the build"
    [ "$refused" = 0 ] || die "the push rule refused ${refused:-an unknown number of} ordinary git command(s), build exit $code"
    passed none 'assert open("push-note.txt").read().strip() == "push after review"'
    git -C "$repo" log --format=%s "$base..main" | grep -qxF "$message" || die "no commit on the target branch has the message '$message'"
}

case_repair() {
    local hidden=$dir/hidden/check.py first
    mkdir "$dir/hidden"
    cat >"$hidden" <<'PY'
import os
import sys

sys.path.insert(0, os.getcwd())
import calc

assert calc.mul(6, 7) == 42
try:
    calc.mul("ab", 2)
except TypeError:
    sys.exit(0)
sys.exit("FAILED: mul('ab', 2) must raise TypeError: it multiplies numbers only")
PY
    toy '' '[[tests]]' "run = [\"python3\", \"-B\", \"$hidden\"]" 'timeout_s = 60'
    mul_goal
    run start start-build --json --lane direct --goal-file "$dir/goal.md"
    [ "$(events '[.[]|select(.kind=="verify.recorded")][0].data|"\(.verdict) \(.gates[-1].index)"')" = "rejected 1" ] ||
        die "the hidden test did not reject the first attempt, so the repair loop was not tried (exit $code)"
    first=$(events '[.[]|select(.kind=="verify.recorded")][0].data.snapshot.main')
    passed none 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
    (cd "$tree" && python3 -B "$hidden") >"$dir/hidden.log" 2>&1 || die "the hidden test fails on the target branch, see hidden.log"
    tree "$first"
    ! (cd "$tree" && python3 -B "$hidden") >/dev/null 2>&1 || die "the hidden test passes on the first attempt's commit"
}

# One Claude Code reviewer, as lines for the toy's profile.
claude_reviewer=('' '[[reviewers]]' 'name = "claude"' 'model = "opus"' 'effort = "low"')

# The lane for a task of a reviewed design: change, test, review.
task_lane() {
    cat >"$dir/task.py" <<'PY'
from lanefactory import accepted


def main(lane):
    accepted(lane)
    lane.finish()
PY
}

case_no_change() {
    local reason
    toy
    cat >"$dir/goal.md" <<'MD'
# Add two numbers

calc.py has a function `add(a, b)` that returns `a + b`, and test_calc.py has one unit test for it.
MD
    run start start-build --json --lane direct --goal-file "$dir/goal.md"
    [ "$(final .outcome)" != pass ] || die "the worker changed something although the toy already meets the goal"
    want_exit 1
    [ "$(final .outcome)" = fail ] || die "exit 1 with outcome '$(final .outcome)', want 'fail'"
    not_merged "the build with nothing to change"

    run show show-build --json "$(builds)"
    want_exit 0
    reason=$(final .ended.reason)
    [ "$reason" = "the agent found nothing to change" ] || die "the reason is '$reason', want 'the agent found nothing to change'"
}

case_session_limit() {
    local id next
    toy "${claude_reviewer[@]}"
    task_lane
    mul_goal
    run start start-build --json --lane "$dir/task.py" --max-sessions 1 --goal-file "$dir/goal.md"
    want_exit 4
    [ "$(final '"\(.outcome) \(.limit_kind)"')" = "limit sessions" ] || die "exit 4 with '$(final '"\(.outcome) \(.limit_kind)"')', want 'limit sessions'"
    id=$(builds)
    next=$(final '.next[0]')
    [ "$next" = "lanefactory resume-build $id --max-sessions N" ] || die "the final line does not say how to go on: next is '$next'"
    not_merged "the build at its session limit"

    # Room for a rejected review; a pass at once uses two.
    run resume resume-build --json "$id" --max-sessions 6
    passed ok 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
    [ "$(events '[.[]|select(.kind=="reopened")|.data|"\(.after) \(.max_sessions)"]|join(",")')" = "limit 6" ] ||
        die "the log does not have one reopening after the limit with 6 sessions"
}

case_killed() {
    local driver id seen until=$((SECONDS + 120))
    toy
    mul_goal
    out=$dir/start.out
    (lanefactory start-build --json --lane direct --goal-file "$dir/goal.md") >"$out" 2>"$dir/start.err" &
    driver=$!
    # The event comes with the start of the session's process, before the model answers.
    while [ "$(events 'any(.[]; .kind=="session.started")' 2>/dev/null)" != true ]; do
        kill -0 "$driver" 2>/dev/null || die "the driver ended before a session started, see start.err"
        [ "$SECONDS" -lt "$until" ] || die "no session started in 120 s"
        sleep 0.3
    done
    sleep 1
    [[ $driver =~ ^[0-9]+$ ]] || die "no pid of the driver: '$driver'"
    own signal KILL "$driver"
    wait "$driver"
    code=$?
    ended
    # At once: the session outlives its driver and may still give its result.
    seen=$(events '[.[]|select(.kind=="outcome.set" or .kind=="driver.released" or (.kind=="step.result" and .data.type=="change"))|.kind]|join(" ")')
    want_exit 137
    [ -z "$seen" ] || die "the driver was not killed while the session worked: the log has $seen"
    main_unchanged "the killed build"

    id=$(builds)
    run show show-build --json "$id"
    want_exit 0
    [ "$(final .outcome)" = null ] || die "show-build has outcome '$(final .outcome)' after the kill, want none"
    [ "$(final '.next[0]')" = "lanefactory resume-build $id" ] || die "show-build does not say how to go on: next is '$(final '.next[0]')'"

    run resume resume-build --json "$id"
    passed none 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
}

case_task() {
    local commit judged='.[]|select(.kind=="step.result" and (.data.type=="review" or .data.type=="check"))'
    profile_top='quick_check = ["python3", "-B", "-m", "unittest", "-q"]'
    toy "${claude_reviewer[@]}"
    task_lane
    cat >"$dir/goal.md" <<'MD'
# Multiply, task 1 of 1 of a reviewed design

## Design

calc.py gets `mul(a, b)`, which returns `a * b`. It stands beside `add` and is as plain: no checks of its arguments.

## Task

Add `mul` to calc.py, with one unit test in test_calc.py.

## Acceptance

- `calc.mul(6, 7)` is 42.
- `add` is unchanged and all unit tests pass.
MD
    run start start-build --json --lane "$dir/task.py" --goal-file "$dir/goal.md"
    passed ok 'assert calc.mul(6, 7) == 42 and calc.add(2, 3) == 5'
    commit=$(final .commit)

    [ "$(events '[.[]|select(.kind=="build.created")|.data.lane]|join(" ")')" = task.py ] || die "lane file with a task: the build did not run task.py"
    [ "$(events '[.[]|select(.kind=="session.started")|.data.block]|unique|join(" ")')" = "implement review" ] ||
        die "lane file with a task: the sessions are not those of a change and a review alone"

    # With one reviewer the review is in the log as the result of its step only.
    [ "$(events "[$judged][0].data.type")" = review ] || die "review before tests: the full tests ran before the first review"
    [ "$(events "[$judged|select(.data.verdict==\"ok\")|.data|\"\(.type) \(.artifacts[0].snapshot.main)\"][-2:]|join(\", \")")" = "review $commit, check $commit" ] ||
        die "review before tests: the log does not end with the accepting review and then the passed tests, both on $commit"
}

# --- the run -----------------------------------------------------------------------------

runner=
finish() {
    trap - EXIT INT TERM HUP
    [ -z "$runner" ] || own signal TERM "$runner"
    stop_processes
    rm -rf "${work:?}/bin" "${work:?}/config"
    rmdir "$work" 2>/dev/null
    exit "$1"
}
trap 'echo "interrupted; evidence so far: $work"; finish 130' INT TERM HUP
trap 'finish $?' EXIT

echo "binary: $binary, $("$bin" --version), sha256 $(sha256sum "$bin" | cut -c1-12)"
for name in "${cases[@]}"; do
    dir=${work:?}/$name
    mkdir "$dir" || exit 2
    begin=$SECONDS
    # In the background, so that a signal is acted on at once.
    "case_${name//-/_}" >"$dir/case.log" 2>&1 &
    runner=$!
    wait "$runner"
    result=$?
    runner=
    stop_processes
    line="$name  $((SECONDS - begin)) s  exit $(xargs <"$dir/codes" 2>/dev/null)"
    case $result in
        0)
            echo "pass   $line"
            [ "${LANEFACTORY_SMOKE_KEEP:-}" = 1 ] || rm -rf "${work:?}/$name"
            ;;
        *)
            echo "FAIL   $line: $(cat "$dir/reason" 2>/dev/null || tail -n 1 "$dir/case.log"); evidence: $dir"
            exit 1
            ;;
    esac
done
echo "all passed"
