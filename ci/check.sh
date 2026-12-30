#!/usr/bin/env bash
# Local check: toolchain pin, fmt, clippy (warnings denied), tests, static musl release builds.
# There is no hosted CI. Steps whose tool or target is missing are
# skipped with a SKIP line; any other failure stops the script with a non-zero exit.
#
# Usage: ci/check.sh [--rest]
#   --rest   leave out clippy and `cargo test --locked`: for the build's gate, whose earlier
#            entries (.lanefactory/profile.toml) ran exactly these two. Not a full check.
set -euo pipefail

rest=
case "$#:${1-}" in
    0:) ;;
    1:--rest) rest=1 ;;
    *) echo "FAIL: unknown arguments: $* (usage: ci/check.sh [--rest])" >&2; exit 2 ;;
esac
cd "$(dirname "$0")/.."

step() { printf '\n== %s\n' "$*"; }
skip() { printf 'SKIP: %s\n' "$*"; skipped+=("$1"); }
skipped=()

step "toolchain"
want=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
have=$(rustc --version | awk '{print $2}')
echo "rustc $have (pinned $want)"
if [ "$have" != "$want" ]; then
    echo "FAIL: rustc $have does not match the pin $want in rust-toolchain.toml" >&2
    exit 1
fi
sysroot=$(rustc --print sysroot)

step "fmt"
if cargo fmt --version >/dev/null 2>&1; then
    cargo fmt --all -- --check
else
    skip "fmt" "rustfmt is not installed in this toolchain"
fi

step "no cost fields in fixtures"
# Project rule: no cost or USD fields anywhere, raw runtime fixtures included.
if find tests/fixtures -type f -exec grep -Iil -e cost -e _usd {} +; then
    echo "FAIL: the files above hold a cost or USD field" >&2
    exit 1
fi

if [ -n "$rest" ]; then
    step "clippy and test: NOT RUN (--rest)"
else
    step "clippy"
    cargo clippy --all-targets --locked -- -D warnings

    step "test"
    # .cargo/config.toml runs each test binary through ci/isolate.sh, in its own PID namespace.
    cargo test --locked
fi

have_target() { [ -d "$sysroot/lib/rustlib/$1/lib" ]; }

step "release x86_64-unknown-linux-musl"
if have_target x86_64-unknown-linux-musl; then
    cargo build --release --locked --target x86_64-unknown-linux-musl
    file target/x86_64-unknown-linux-musl/release/lanefactory 2>/dev/null || true
    target/x86_64-unknown-linux-musl/release/lanefactory --version
else
    skip "musl-x86_64" "target x86_64-unknown-linux-musl not installed"
fi

step "release aarch64-unknown-linux-musl"
if have_target aarch64-unknown-linux-musl; then
    # The default cc cannot link aarch64; rust-lld from the toolchain can.
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
    cargo build --release --locked --target aarch64-unknown-linux-musl
    file target/aarch64-unknown-linux-musl/release/lanefactory 2>/dev/null || true
    if command -v qemu-aarch64 >/dev/null 2>&1; then
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUNNER="ci/isolate.sh qemu-aarch64" \
            cargo test --release --locked --target aarch64-unknown-linux-musl
    else
        skip "aarch64-tests" "qemu-aarch64 not found; aarch64 binary built but not run"
    fi
else
    skip "musl-aarch64" "target aarch64-unknown-linux-musl not installed"
fi

step "done"
ok=OK
if [ -n "$rest" ]; then
    ok="NOT A FULL CHECK (clippy and \`cargo test --locked\` left out by --rest); the other steps: OK"
fi
if [ ${#skipped[@]} -gt 0 ]; then
    echo "$ok with skipped steps: ${skipped[*]}"
else
    echo "$ok"
fi
