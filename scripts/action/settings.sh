#!/usr/bin/env bash
# The Action's inputs, checked, and the scratch directory `work`. Sourced by
# plan.sh and score.sh, so the plan and the gate cannot read them apart.
# shellcheck disable=SC2034 # the scripts that source this read what it sets

# shellcheck source-path=SCRIPTDIR source=lib.sh disable=SC2154 # set by those scripts
source "$here/lib.sh"

fail_above="$(boolean fail-above "$CRAP_FAIL_ABOVE")"
fail_changed="$(boolean fail-changed "$CRAP_FAIL_CHANGED")"
comment="$(boolean comment "$CRAP_COMMENT")"
if [ "$comment" = true ]; then
    problem="$(marker_problem "$CRAP_COMMENT_MARKER")"
    if [ -n "$problem" ]; then
        echo "::error::$problem"
        exit 1
    fi
fi
base="${CRAP_BASE:-}"
# Whether this run gates the changed functions. With no base there are none.
gate_changed=false
if [ "$fail_changed" = true ] && [ -n "$base" ]; then
    gate_changed=true
fi
# Empty is the default: on, unless the changed-function gate takes its place.
if [ -n "$CRAP_FAIL_REGRESSION" ]; then
    fail_regression="$(boolean fail-regression "$CRAP_FAIL_REGRESSION")"
elif [ "$gate_changed" = true ]; then
    fail_regression=false
else
    fail_regression=true
fi
given_lcov="${CRAP_LCOV:-}"
given_baseline="${CRAP_BASELINE:-}"
file_input lcov "$given_lcov"
file_input baseline "$given_baseline"
# Each step its own directory, so two steps in one job keep their reports.
work="$(mktemp -d "$RUNNER_TEMP/cargo-crap.XXXXXX")"
# Split before anything runs, through files so an empty word survives, as
# plain commands so input that cannot be split stops the step here.
words_of args "$CRAP_ARGS" > "$work/args.words"
words_of coverage-args "$CRAP_COVERAGE_ARGS" > "$work/coverage-args.words"
args=()
coverage_args=()
while IFS= read -r word; do args+=("$word"); done < "$work/args.words"
while IFS= read -r word; do coverage_args+=("$word"); done < "$work/coverage-args.words"
partition_args ${args[@]+"${args[@]}"}
if [ "$fold_fail_above" = true ]; then
    echo "::notice::args: --fail-above works as fail-above: true"
    fail_above=true
fi
if [ "$fold_fail_regression" = true ]; then
    echo "::notice::args: --fail-regression works as fail-regression: true"
    fail_regression=true
fi

# The comment is posted only on a pull request, and then it is the
# pr-comment report, which fits a comment.
posting=false
if [ "$comment" = true ] && [ -n "${CRAP_PR_NUMBER:-}" ]; then
    posting=true
fi
in_git=false
if keyless git rev-parse --is-inside-work-tree > /dev/null 2>&1; then
    in_git=true
fi
head_dir="$(pwd)"

# Which of the flags the Action adds this cargo-crap knows: a `version`
# pinned to an older release has neither.
keyless cargo-crap --help > "$work/help.txt"
probed=()
supports_all_rows=false
if grep -q -- '--all-rows' "$work/help.txt"; then
    supports_all_rows=true
    probed+=(--all-rows)
fi
if [ "$has_no_cache" = false ] && grep -q -- '--no-cache' "$work/help.txt"; then
    probed+=(--no-cache)
fi
if [ "$fail_changed" = true ] && ! grep -q -- '--coverage-plan' "$work/help.txt"; then
    echo "::error::$(keyless cargo-crap --version) has no changed-function gate: fail-changed needs cargo-crap 0.12.0 or later"
    exit 1
fi

# `base` as a commit: resolved here, or fetched from origin. Any failure ends
# the run, since comparing with anything else would pass a regression.
resolve_base() {
    local resolved
    case "$base" in
        -*)
            echo "::error::base must name a commit, not start with -: $base"
            exit 1
            ;;
    esac
    if resolved="$(keyless git rev-parse --verify --quiet --end-of-options "$base^{commit}")"; then
        base="$resolved"
        return
    fi
    # `origin/main` is the branch `main` on origin.
    if ! keyless git fetch -q --no-tags --depth=1 origin --end-of-options "${base#origin/}" ||
        ! resolved="$(keyless git rev-parse --verify "FETCH_HEAD^{commit}")"; then
        echo "::error::base: $base names no commit here or on origin"
        exit 1
    fi
    base="$resolved"
}
