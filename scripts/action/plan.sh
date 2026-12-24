#!/usr/bin/env bash
# Before anything is installed for coverage: resolve the base of the
# changed-function gate, fetch the history its merge base needs, and ask
# whether coverage can change the verdict. Writes `base`, the resolved
# commit, and, when no coverage run is needed, `report`, the plan's report.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source-path=SCRIPTDIR source=settings.sh
source "$here/settings.sh"

# The Score step says what a run without a base or a work tree means.
if [ "$gate_changed" = false ] || [ "$in_git" = false ]; then
    exit 0
fi

has_merge_base() {
    keyless git merge-base "$base" HEAD > /dev/null
}

# actions/checkout fetches one commit, which has no history to compare.
# Only commits are fetched: no branch, index entry or file changes. HEAD or
# the base may exist only here, and then the other's history has to do.
fetch_history() {
    local head
    head="$(keyless git rev-parse HEAD)"
    keyless git fetch -q --no-tags --unshallow origin "$head" "$base" ||
        keyless git fetch -q --no-tags --unshallow origin "$base" ||
        keyless git fetch -q --no-tags --unshallow origin "$head"
}

given_base="$base"
resolve_base
if ! has_merge_base && [ "$(keyless git rev-parse --is-shallow-repository)" = true ]; then
    echo "The checkout lacks the merge base with $given_base: fetching the history"
    fetch_history || true
fi
if ! has_merge_base; then
    echo "::error::base: HEAD has no merge base with $given_base, here or on origin: check out with fetch-depth: 0"
    exit 1
fi
echo "base=$base" >> "$GITHUB_OUTPUT"

# A plan speaks for the changed-function gate alone, and saves nothing when
# coverage is given.
if [ -n "$given_lcov" ] || [ "$fail_above" = true ] || [ "$fail_regression" = true ]; then
    exit 0
fi
status=0
keyless cargo-crap --coverage-plan --base "$base" ${common[@]+"${common[@]}"} \
    ${operands[@]+"${operands[@]}"} > "$work/plan.txt" || status=$?
cat "$work/plan.txt"
if [ "$status" -ne 0 ]; then
    # 1 is a verdict that needs the run. Anything else is no plan, and the
    # full run reports the error if it is one.
    if [ "$status" -ne 1 ]; then
        echo "::notice::there is no coverage plan for this run, see above: running coverage"
    fi
    exit 0
fi
{
    echo "## ✅ No coverage run needed"
    echo
    echo '```text'
    cat "$work/plan.txt"
    echo '```'
} > "$work/plan.md"
echo "report=$work/plan.md" >> "$GITHUB_OUTPUT"
