#!/usr/bin/env bash
# Builds the committed branch main and installs the binary for all sessions of this machine.
#
#   scripts/install.sh [--verify] [--to FILE]
#   scripts/install.sh --use VERSION [--to FILE]
#
#   --verify       run scripts/verify.sh on the same build first; install only if it is verified
#   --to FILE      default: bin/lanefactory beside the main checkout
#   --use VERSION  go back (or forward) to an installed version: no build, only the links move
#
# Every version has its own file, which never changes:
#
#   FILE.versions/VERSION/lanefactory   VERSION is <commit>-<start of the checksum>
#   FILE.versions/VERSION/commit        one line: the commit and the checksum
#   FILE, FILE.commit                   links to these two files of the version in use
#
# An install adds a version, then moves the links. It neither waits for nor looks at running
# builds: each keeps the version it started with; a new build or a resume uses the newest.
# Only when FILE is still a plain file does it refuse (exit 3) while a lanefactory runs from it:
# that build starts FILE again for each session. This happens once, as the old binary becomes a
# version and FILE a link.
#
# No version is ever deleted here. To remove one that FILE does not link to, first see that no
# process runs from it (ls -l /proc/[0-9]*/exe), then delete its folder; CONTRIBUTING.md has the commands.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/lib.sh
. "$here/lib.sh"

usage() { echo "usage: scripts/install.sh [--verify | --use VERSION] [--to FILE]" >&2; exit 2; }
verify=
use=
to=$main_checkout/../bin/lanefactory
while [ $# -gt 0 ]; do
    case $1 in
        --verify) verify=1; shift ;;
        --to) to=${2:?--to needs a file}; shift 2 ;;
        --use) use=${2:?--use needs a version}; shift 2 ;;
        *) usage ;;
    esac
done
[ -z "$verify" ] || [ -z "$use" ] || usage

# Another link to the installed name is followed, the link to a version is not.
for _ in {1..40}; do # more is a loop
    [ -L "$to" ] || break
    target=$(readlink "$to")
    case $target in
        "${to##*/}".versions/*) break ;;
        /*) to=$target ;;
        *) to=$(dirname "$to")/$target ;;
    esac
done
mkdir -p "$(dirname "$to")"
to=$(cd -P "$(dirname "$to")" && pwd)/${to##*/}
case $to in *.versions/*/lanefactory) echo "error: $to is the file of one version" >&2; exit 2 ;; esac
versions=$to.versions

# The pids that run FILE. A process of another container can hide its executable from us; one
# that calls itself lanefactory then counts too.
users_of() {
    local p name
    for p in /proc/[0-9]*; do
        if [ "$p/exe" -ef "$1" ]; then
            echo "${p#/proc/}"
        elif ! readlink "$p/exe" >/dev/null 2>&1; then
            name=
            { read -r -d '' name <"$p/cmdline"; } 2>/dev/null || true
            if [ "${name##*/}" = lanefactory ]; then echo "${p#/proc/}"; fi
        fi
    done
}

is_plain() { [ -e "$to" ] && [ ! -L "$to" ]; }

refuse_if_used() {
    local pids
    pids=$(users_of "$to" | xargs)
    [ -z "$pids" ] || {
        echo "error: $to is in use (pid $pids); install when no build runs." >&2
        echo "This happens only once: this install turns the plain file into a link, later ones do not wait." >&2
        exit 3
    }
}

sum() { sha256sum "$1" | cut -d ' ' -f 1; }

# place BINARY COMMIT: makes it a version unless it is one, and sets $version.
place() {
    local sum dir
    sum=$(sum "$1")
    version=$2-${sum:0:12}
    dir=$versions/$version
    mkdir -p "$dir"
    echo "$2 $sum" >"$dir/commit.$new"
    mv -f "$dir/commit.$new" "$dir/commit"
    if [ ! -e "$dir/lanefactory" ]; then
        cp -p "$1" "$dir/lanefactory.$new"
        mv -n "$dir/lanefactory.$new" "$dir/lanefactory" || true # another install was first
    fi
    [ "$(sum "$dir/lanefactory")" = "$sum" ] || { echo "error: $dir/lanefactory has another checksum" >&2; exit 1; }
}

# point LINK TARGET: one rename, so LINK is there at every moment.
point() {
    ln -s "$2" "$1.$new"
    mv -fT "$1.$new" "$1"
}

# Moves both links to $version; one process at a time, so that they name the same one.
use_version() {
    point "$to" "${to##*/}.versions/$version/lanefactory"
    point "$to.commit" "${to##*/}.versions/$version/commit"
}

lock() { exec 9<"$versions" && flock 9; }

new=new.$$.$RANDOM # ends the temporary names of this process
work=
cleanup() {
    rm -f "$to.$new" "$to.commit.$new" "$versions"/*/*."$new"
    [ -z "$work" ] || { rm -rf "$work/src"; rmdir "$work" 2>/dev/null || true; }
}
trap cleanup EXIT

if [ -n "$use" ]; then
    if is_plain || [[ $use == */* || $use == .* || ! -f $versions/$use/lanefactory ]]; then
        echo "error: cannot use $use: not a version of $to, or that is still a plain file; versions:" >&2
        ls "$versions" >&2 2>/dev/null || true
        exit 2
    fi
    version=$use
    lock
    use_version
    echo "$to is now $version"
    exit 0
fi

if is_plain; then refuse_if_used; fi
load_toolchain
work=$(mktemp -d "${TMPDIR:-/tmp}/lanefactory-install.XXXXXX")
clone_main "$work/src"
commit=$(git -C "$work/src" rev-parse --short=7 HEAD)
if [ -n "$verify" ]; then
    "$here/verify.sh" --source "$work/src"
else
    (cd "$work/src" && cargo build --quiet --release --locked --target x86_64-unknown-linux-musl)
fi
"$work/src/$built" --version >/dev/null

mkdir -p "$versions"
lock
if is_plain; then
    { read -r old_commit old_sum <"$to.commit"; } 2>/dev/null || true
    [ "${old_sum:-}" = "$(sum "$to")" ] || old_commit=unknown
    place "$to" "$old_commit"
    echo "kept the old binary as version $version"
fi
place "$work/src/$built" "$commit"
if is_plain; then refuse_if_used; fi # again, as the last thing before the links move
use_version
echo "installed $commit as $to -> $(readlink "$to"), sha256 $(sum "$to" | cut -c1-12)"
