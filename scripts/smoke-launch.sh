#!/usr/bin/env bash
# Manual smoke check of the M1.2 adapter: launches ONE real Claude Code session (the
# cheapest model, a trivial brief read through the brief tool) in a throwaway repository
# under a temp folder, with the launch spec built by launch::build_spec as for a build,
# and prints the parsed summary. Uses the runtime's own login. Not part of ci/check.sh.
#
#   LANEFACTORY_SMOKE_RUNTIME   runtime executable (default: `claude` on PATH)
#   LANEFACTORY_SMOKE_MODEL     model (default: claude-haiku-5-5)
#   LANEFACTORY_SMOKE_KEEP=1    keep the temp folder (step folder with stream.jsonl)
set -euo pipefail
cd "$(dirname "$0")/.."

runtime=${LANEFACTORY_SMOKE_RUNTIME:-$(command -v claude || true)}
model=${LANEFACTORY_SMOKE_MODEL:-claude-haiku-5-5}
if [ -z "$runtime" ] || [ ! -x "$runtime" ]; then
    echo "error: no runtime found; set LANEFACTORY_SMOKE_RUNTIME" >&2
    exit 2
fi

cargo build --quiet --example smoke_launch --bin lanefactory
# Honour CARGO_TARGET_DIR and any configured target directory.
target_dir=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
if [ -z "$target_dir" ]; then
    echo "error: cannot read the target directory from cargo metadata" >&2
    exit 2
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/lanefactory-smoke.XXXXXX")
if [ "${LANEFACTORY_SMOKE_KEEP:-}" = 1 ]; then
    echo "keeping $work"
else
    trap 'rm -rf "$work"' EXIT
fi

repo=$work/repo
mkdir -p "$repo"
git -C "$repo" init -q -b main
echo "smoke" > "$repo/README.md"
git -C "$repo" add README.md
git -C "$repo" -c user.name=lanefactory-smoke -c user.email=smoke@example.invalid -c commit.gpgsign=false \
    commit -q -m "initial"

"$target_dir/debug/examples/smoke_launch" "$runtime" "$model" "$work" "$target_dir/debug/lanefactory"
