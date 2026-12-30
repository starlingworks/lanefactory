# shellcheck shell=bash
# Shared by verify.sh and install.sh; sourced, not run.

# The main checkout of this repository, also from a linked worktree.
main_checkout=$(dirname "$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --path-format=absolute --git-common-dir)")

# Where a release build leaves the binary, below its source folder.
# shellcheck disable=SC2034 # used by the scripts that source this
built=target/x86_64-unknown-linux-musl/release/lanefactory

# A contained toolchain is found through toolchain.rc, one level above the main checkout.
load_toolchain() {
    # shellcheck source=/dev/null
    if [ -f "$main_checkout/../toolchain.rc" ]; then . "$main_checkout/../toolchain.rc"; fi
    command -v cargo >/dev/null || { echo "error: cargo not found" >&2; return 1; }
}

# clone_main FOLDER: the committed branch main, whatever the checkouts look like.
clone_main() {
    git clone -q --single-branch --branch main "$main_checkout" "$1" && git -C "$1" remote remove origin
}
