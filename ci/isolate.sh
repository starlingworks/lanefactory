#!/usr/bin/env bash
# Runs a command in its own PID namespace: it cannot see or signal a process outside, and what
# it leaves behind ends with it. cargo starts every test binary through this script
# (.cargo/config.toml), because the tests kill processes: one that hits the wrong process must
# not reach the login session. Needs unshare(1) and user namespaces; without them it fails.
#
#   ci/isolate.sh COMMAND [ARG...]
#
# Exits with the exit code of COMMAND.
set -euo pipefail

# `cargo run` comes here too. These are no tests: a real driver records its PID for others.
case ${1:?usage: ci/isolate.sh COMMAND [ARG...]} in
    */lanefactory | */examples/smoke_launch) exec "$@" ;;
esac

isolated=(unshare --user --map-current-user --pid --fork --kill-child --mount-proc)
if ! "${isolated[@]}" true; then
    echo "FAIL: no PID namespace (unshare, above); the tests kill processes and do not run without one" >&2
    exit 1
fi
# The shell stays as PID 1 and reaps orphans; a test binary would leave them as zombies.
exec "${isolated[@]}" bash -c '"$@"; exit $?' isolate "$@"
