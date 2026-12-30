# Sourced by lanefactory (profile key env_file) with sh, in the build's worktree.
# Makes cargo available when the contained toolchain is used: an rc file named
# toolchain.rc one level above the main checkout (CONTRIBUTING.md, "Build and check"). The build's
# worktree lives under the state root, so the file is found through the git common
# directory, not through "../". Without the file, cargo must be on the driver's PATH.
lf_common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || lf_common=
if [ -n "$lf_common" ] && [ -f "$lf_common/../../toolchain.rc" ]; then
    . "$lf_common/../../toolchain.rc"
fi
unset lf_common
