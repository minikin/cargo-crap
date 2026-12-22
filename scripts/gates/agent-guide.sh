#!/usr/bin/env bash
# Runs the worked example of docs/agent-guide.md as a reader would, and
# compares both reports with the ones the guide shows.
#
#   agent-guide.sh <cargo-crap binary>
#
# Needs cargo-llvm-cov and llvm-tools-preview.
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: agent-guide.sh <cargo-crap binary>" >&2; exit 2; }
bin=$(cd "$(dirname "$1")" && pwd)
guide=$(cd "$(dirname "$0")/../.." && pwd)/docs/agent-guide.md
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The fenced block after `<!-- example: NAME -->`.
block() {
    local text
    text=$(awk -v marker="<!-- example: $1 -->" '
        $0 == marker { found = 1; next }
        found && /^```/ { if (inside) exit; inside = 1; next }
        inside { print }' "$guide")
    [ -n "$text" ] || { echo "agent-guide.sh: no example \"$1\" in the guide" >&2; exit 2; }
    printf '%s\n' "$text"
}

# A caller's coverage or cargo settings must not leak into the example.
unset RUSTFLAGS CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR COLUMNS FORCE_COLOR
export NO_COLOR=1 PATH="$bin:$PATH"

cargo new --quiet --lib --vcs none "$work/shipping"
cd "$work/shipping"
steps=$(block run)

# expect NAME CODE: run the guide's commands, compare the report and the exit.
expect() {
    local code=0
    bash -e -c "$steps" > "$work/out" 2> "$work/err" || code=$?
    if [ "$code" != "$2" ]; then
        echo "agent-guide.sh: \"$1\" exited $code, expected $2" >&2
        cat "$work/err" >&2
        exit 1
    fi
    # The test runner prints to the same stream; the report starts at its table.
    sed -n '/^┌/,$p' "$work/out" > "$work/report"
    diff -u <(block "$1") "$work/report" || {
        echo "agent-guide.sh: the \"$1\" report differs from the guide" >&2
        exit 1
    }
    echo "ok   the guide's example, $1"
}

block src/lib.rs > src/lib.rs
expect before 1
{ echo; block tests; } >> src/lib.rs
expect after 0
