#!/usr/bin/env bash
# Verifies the committed branch main: ci/check.sh, then the cases of scripts/smoke.sh with the
# release binary it built. Works in a clone under a temp folder; installs nothing.
#
#   scripts/verify.sh [--source DIR] [--no-check] [CASE...]
#
#   --source DIR   verify this source folder and leave its build there, instead of a clone of main
#   --no-check     build only the release binary, without ci/check.sh
#   CASE...        cases of scripts/smoke.sh (default: all, with real agent sessions)
#
# Exit 0 verified, else 1 or the exit code of scripts/smoke.sh.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/lib.sh
. "$here/lib.sh"

source=
check=1
while [ $# -gt 0 ]; do
    case $1 in
        --source) source=${2:?--source needs a folder}; shift 2 ;;
        --no-check) check=; shift ;;
        -*) echo "usage: scripts/verify.sh [--source DIR] [--no-check] [CASE...]" >&2; exit 2 ;;
        *) break ;;
    esac
done

load_toolchain
work=$(mktemp -d "${TMPDIR:-/tmp}/lanefactory-verify.XXXXXX")
trap 'rm -rf "${work:?}/src"; rmdir "$work" 2>/dev/null || true' EXIT
if [ -z "$source" ]; then
    source=$work/src
    clone_main "$source"
fi
echo "verifying $(git -C "$source" log -1 --format='%h %s')"

if [ -n "$check" ]; then
    step="ci/check.sh"
    (cd "$source" && ci/check.sh) >"$work/build.log" 2>&1 && ok=1 || ok=
else
    step="the release build"
    (cd "$source" && cargo build --release --locked --target x86_64-unknown-linux-musl) >"$work/build.log" 2>&1 && ok=1 || ok=
fi
if [ -z "$ok" ] || [ ! -x "$source/$built" ]; then
    echo "FAIL   $step, see $work/build.log"
    exit 1
fi
echo "pass   $step"
rm "$work/build.log"

"$here/smoke.sh" --binary "$source/$built" "$@"
echo "verified"
