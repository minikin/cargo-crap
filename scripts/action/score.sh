#!/usr/bin/env bash
# Score the crate in the working directory. On a pull request (BASE set),
# score the base commit first, in a worktree of its own and under the pull
# request's config, and compare. With fail-changed, gate the functions the
# pull request edits instead, or as well. Then the report in the job summary, the
# outputs, and the gate.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source-path=SCRIPTDIR source=settings.sh
source "$here/settings.sh"

cover() {
    cargo llvm-cov --lcov --output-path "$1" ${coverage_args[@]+"${coverage_args[@]}"}
}

# cargo-crap searches physical ancestors through the filesystem root.
nearest_config() {
    local dir parent
    dir="$(pwd -P)"
    while :; do
        if [ -e "$dir/.cargo-crap.toml" ]; then
            echo "$dir/.cargo-crap.toml"
            return 0
        fi
        parent="$(dirname "$dir")"
        [ "$parent" != "$dir" ] || return 0
        dir="$parent"
    done
}

# The target directory Cargo builds the crate here into, or nothing when it
# cannot be read. Parsed as JSON, never matched as text: a Windows path is
# escaped there.
target_dir() {
    local json
    json="$(keyless cargo metadata --no-deps --format-version 1 2> /dev/null)" || return 0
    if command -v node > /dev/null; then
        printf '%s' "$json" | keyless node -e '
            let s = "";
            process.stdin.on("data", d => s += d).on("end", () => {
                try {
                    const t = JSON.parse(s).target_directory;
                    if (typeof t === "string") process.stdout.write(t);
                } catch {}
            });' 2> /dev/null || true
    elif command -v python3 > /dev/null; then
        printf '%s' "$json" | keyless python3 -I -c '
import json, sys
try:
    t = json.load(sys.stdin).get("target_directory")
except ValueError:
    t = None
if isinstance(t, str):
    sys.stdout.write(t)' 2> /dev/null || true
    fi
}

# Whether the working directory exists at the base commit.
base_has_workdir() {
    local prefix
    prefix="$(keyless git rev-parse --show-prefix)"
    [ -z "$prefix" ] || keyless git cat-file -e "$base:${prefix%/}" 2> /dev/null
}

# Refuse an absolute path in `args` or `coverage-args` that names the
# checkout: the base-commit run scores another tree, where it would still
# name the pull request's files.
refuse_checkout_paths() {
    local top word
    top="$(cd "$(keyless git rev-parse --show-toplevel)" && pwd -P)"
    for word in ${common[@]+"${common[@]}"} ${operands[@]+"${operands[@]}"}; do
        if names_checkout "$word" "$top"; then
            echo "::error::args: $word names the pull request's checkout, which the base-commit run does not score: use a path relative to working-directory"
            exit 1
        fi
    done
    for word in ${coverage_args[@]+"${coverage_args[@]}"}; do
        if names_checkout "$word" "$top"; then
            echo "::error::coverage-args: $word names the pull request's checkout, which the base-commit run does not score: use a path relative to working-directory"
            exit 1
        fi
    done
}

base_tree=""
# Remove the worktree this run added, and nothing else.
remove_tree() {
    cd "$head_dir"
    if [ -n "$base_tree" ] && ! keyless git worktree remove --force "$base_tree" 2> /dev/null; then
        rm -rf "$base_tree"
        echo "::warning::git could not remove the base-commit worktree $base_tree: its record stays under .git/worktrees"
    fi
    base_tree=""
}

# Score `base` into `$work/base.json`: in a worktree of its own outside the
# checkout, which stays as the job left it, under the pull request's config,
# keyless so it never pays for triage. Called as a plain command, never as
# a condition, so any failure stops the run instead of comparing with the
# wrong tree.
score_base() {
    local head_top prefix pr_config tree dir ancestor config destination target limited
    head_top="$(cd "$(keyless git rev-parse --show-toplevel)" && pwd -P)"
    prefix="$(keyless git rev-parse --show-prefix)"
    pr_config="$(nearest_config)"
    if [ -n "$pr_config" ] && ! inside_dir "$pr_config" "$head_top"; then
        echo "::error::the head inherits $pr_config above its Git root: give baseline to compare with that config"
        exit 1
    fi
    if [ -n "$pr_config" ] && [ ! -f "$pr_config" ]; then
        echo "::error::$pr_config is not a regular file: give baseline"
        exit 1
    fi
    if [ "$supports_all_rows" = false ]; then
        limited=false
        if [ -n "$pr_config" ]; then
            limited="$(keyless config_limits "$pr_config")"
        fi
        if [ "$limited" = true ]; then
            echo "::error::$(keyless cargo-crap --version) has no --all-rows, and $pr_config sets top or min, so the base-commit run would leave functions out and a rise in their scores would pass: use cargo-crap 0.10.0 or later, or give baseline"
            exit 1
        fi
        if [ "${#limits[@]}" -gt 0 ]; then
            echo "::notice::$(keyless cargo-crap --version) has no --all-rows: the base-commit run leaves --top and --min out"
        fi
    fi
    if [ -n "$pr_config" ]; then
        cp "$pr_config" "$work/pr-config.toml"
    fi
    # The checkout's own target directory, so the base run reuses what is
    # already built there, as it did checked out in place.
    target="$(target_dir)"
    tree="$(mktemp -d "$RUNNER_TEMP/cargo-crap-base.XXXXXX")"
    base_tree="$tree"
    trap remove_tree EXIT
    keyless git worktree add -q --detach "$tree" "$base"
    tree="$(cd "$tree" && pwd -P)"
    if [ -f "$tree/.gitmodules" ] && ! keyless git -C "$tree" submodule update -q --init --recursive; then
        echo "::error::could not check out the base commit's submodules: see the error above, or give baseline"
        exit 1
    fi
    # The base commit decides what its path is, and a symlink there could
    # lead out of the worktree: nothing is removed or run until it is
    # known to stay inside.
    dir="$tree/${prefix%/}"
    if ! dir="$(cd "$dir" 2> /dev/null && pwd -P)" || ! inside_dir "$dir" "$tree"; then
        echo "::error::${prefix%/} at the base commit is not a directory inside its worktree"
        exit 1
    fi
    cd "$dir"
    ancestor="$dir"
    while :; do
        config="$ancestor/.cargo-crap.toml"
        if [ -L "$config" ] || [ -f "$config" ]; then
            rm -- "$config"
        elif [ -e "$config" ]; then
            echo "::error::$config in the base worktree is not a config file: give baseline"
            exit 1
        fi
        [ "$ancestor" != "$tree" ] || break
        ancestor="$(dirname "$ancestor")"
    done
    if [ -n "$pr_config" ]; then
        destination="$tree/${pr_config#"$head_top"/}"
        if ! inside_dir "$(cd "$(dirname "$destination")" && pwd -P)" "$tree" ||
            [ -L "$destination" ] || [ -e "$destination" ]; then
            echo "::error::cannot copy the pull request's config to $destination inside the base worktree: give baseline"
            exit 1
        fi
        cp "$work/pr-config.toml" "$destination"
    elif [ -n "$(nearest_config)" ]; then
        echo "::error::the base worktree inherits a config above its Git root: give baseline"
        exit 1
    fi
    if [ -n "$target" ]; then
        CARGO_TARGET_DIR="$target" keyless cover "$work/base.lcov"
    else
        keyless cover "$work/base.lcov"
    fi
    report_run keyless cargo-crap --lcov "$work/base.lcov" \
        ${common[@]+"${common[@]}"} ${probed[@]+"${probed[@]}"} \
        --format json --output "$work/base.json" ${operands[@]+"${operands[@]}"}
    if [ ! -s "$work/base.json" ]; then
        echo "::error::the base-commit run wrote no report"
        exit 1
    fi
    trap - EXIT
    remove_tree
}

# Write what every run ends with: the gate's status, and whether to comment.
finish() {
    {
        echo "status=$1"
        echo "comment=$posting"
    } >> "$GITHUB_OUTPUT"
}

# The Plan step found that no coverage can fail the changed functions, and
# they are the only gate: its report is this run's.
if [ -n "${CRAP_PLAN:-}" ]; then
    cat "$CRAP_PLAN" >> "$GITHUB_STEP_SUMMARY"
    {
        echo "coverage=skipped"
        echo "changed=0"
        echo "report=$CRAP_PLAN"
    } >> "$GITHUB_OUTPUT"
    finish 0
    exit 0
fi

if [ "$fail_changed" = true ] && [ "$gate_changed" = false ]; then
    echo "::notice::fail-changed has no effect with nothing to compare with"
fi
changed=()
if [ "$gate_changed" = true ]; then
    if [ "$in_git" = false ]; then
        echo "::error::working-directory is not in a Git work tree, so its changed functions are unknown: set fail-changed to false"
        exit 1
    fi
    resolve_base
    changed=(--base "$base")
fi

compared=()
if [ -n "$given_baseline" ]; then
    if [ -n "$base" ] && [ "$gate_changed" = false ]; then
        echo "::notice::comparing with $given_baseline, not with a run of the base commit"
    fi
    compared=(--baseline "$given_baseline")
elif [ -n "$base" ] && [ -n "$given_lcov" ]; then
    if [ "$fail_regression" = true ]; then
        echo "::error::with lcov given, the base commit has no coverage to score: give baseline as well, or set fail-regression to false"
        exit 1
    fi
    if [ "$gate_changed" = false ]; then
        echo "::warning::with lcov given and no baseline, there is nothing to compare with"
    fi
elif [ -n "$base" ] && { [ "$gate_changed" = false ] || [ "$fail_regression" = true ]; }; then
    if [ "$in_git" = false ]; then
        echo "::error::working-directory is not in a Git work tree, so the base commit cannot be scored: set base to '' or give baseline"
        exit 1
    fi
    refuse_checkout_paths
    resolve_base
    if base_has_workdir; then
        score_base
        compared=(--baseline "$work/base.json")
    else
        echo "::warning::$(keyless git rev-parse --show-prefix) does not exist at the base commit, so there is nothing to compare with"
    fi
fi
if [ "${#compared[@]}" -eq 0 ]; then
    if [ "${#compared_only[@]}" -gt 0 ]; then
        echo "::notice::args: --show-unchanged has no effect with nothing to compare with"
    fi
    if [ "$fold_fail_regression" = true ]; then
        echo "::notice::args: --fail-regression has no effect with nothing to compare with"
    fi
fi

if [ -n "$given_lcov" ]; then
    if [ "${#coverage_args[@]}" -gt 0 ]; then
        echo "::warning::coverage-args has no effect with lcov given"
    fi
    lcov="$given_lcov"
    coverage=given
else
    lcov="$work/lcov.info"
    keyless cover "$lcov"
    coverage=ran
fi

crap() {
    cargo-crap --lcov "$lcov" ${common[@]+"${common[@]}"} ${limits[@]+"${limits[@]}"} \
        ${compared[@]+"${compared[@]}"} ${changed[@]+"${changed[@]}"} "$@" ${operands[@]+"${operands[@]}"}
}

# Links at the pull request's own head, not the merge commit GITHUB_SHA
# names on a pull_request event: GitHub deletes the merge ref when the pull
# request closes and keeps the head ref, so the links outlive it.
# cargo-crap writes paths relative to the working directory, so a crate in a
# subdirectory carries it in the ref, percent-encoded as cargo-crap encodes
# the path after it: `blob/<sha>/crates/my%20shop/src/lib.rs`.
links=()
ref="${CRAP_HEAD_SHA:-${GITHUB_SHA:-}}"
if [ -n "$ref" ]; then
    prefix=""
    if [ "$in_git" = true ]; then
        prefix="$(keyless git rev-parse --show-prefix)"
    fi
    links=(--commit-ref "$ref${prefix:+/$(url_path_encode "${prefix%/}")}")
fi
# The only run that may spend the triage budget.
report="$work/report.md"
shown=()
if [ "${#compared[@]}" -gt 0 ]; then
    shown=(${compared_only[@]+"${compared_only[@]}"})
fi
if [ "${#compared[@]}" -gt 0 ] || [ "$gate_changed" = true ] || [ "$posting" = true ]; then
    format=pr-comment
else
    format=markdown
fi
report_run crap ${report_only[@]+"${report_only[@]}"} ${shown[@]+"${shown[@]}"} \
    --format "$format" ${links[@]+"${links[@]}"} --output "$report"
# The runner drops a job summary over 1 MiB whole, so a report that large is
# left to the `report` output.
if [ "$(wc -c < "$report")" -lt 1000000 ]; then
    cat "$report" >> "$GITHUB_STEP_SUMMARY"
else
    echo "The cargo-crap report is too large for the job summary. It is at the step's \`report\` output." >> "$GITHUB_STEP_SUMMARY"
fi
cp "$GITHUB_STEP_SUMMARY" "$work/summary.md"

# Its stderr kept aside: with duplicates on in config, every badge run says
# they do not apply to it, and only a failure should show.
if ! badge="$(report_run keyless crap --format shields 2> "$work/badge.err")"; then
    cat "$work/badge.err" >&2
    echo "::error::cargo-crap could not count the functions above the threshold"
    exit 1
fi
crappy="$(crappy_from_badge "$badge")"
if ! is_count "$crappy"; then
    echo "::error::could not count the functions above the threshold from: $badge"
    exit 1
fi
{
    echo "coverage=$coverage"
    echo "crappy=$crappy"
    echo "report=$report"
} >> "$GITHUB_OUTPUT"

# One JSON run is both the gate and, on a pull request, the regression
# count. Its status goes to the `status` output, which the Action's last
# step exits with, so the comment is posted before the step fails. A gate
# set in config applies here too. It runs keyless: the report run has spent
# the triage budget, and score regressions need no verdict. Its triage
# warnings are about that missing key, not the job's, so they are left out.
gate=()
if [ "$fail_above" = true ]; then
    gate+=(--fail-above)
fi
if [ "${#compared[@]}" -gt 0 ] && [ "$fail_regression" = true ]; then
    gate+=(--fail-regression)
fi
if [ "$gate_changed" = true ]; then
    gate+=(--fail-changed)
fi
count_signals=false
if [ "${#compared[@]}" -gt 0 ] && grep -q -- '--print-signal-regressions' "$work/help.txt"; then
    count_signals=true
    gate+=(--print-signal-regressions)
fi
status=0
signal_regressions="$(keyless crap ${gate[@]+"${gate[@]}"} --format json --output "$work/result.json" 2> "$work/gate.err")" || status=$?
grep -v -e '^warning: duplicate triage skipped' -e '^warning: the triage budget' "$work/gate.err" >&2 || true
# 2 is cargo-crap failing to run, not a gate: nothing to count.
if [ "$status" -ge 2 ]; then
    exit "$status"
fi
if [ "${#compared[@]}" -gt 0 ]; then
    regressed="$(grep -c '"status": "regressed"' "$work/result.json" || true)"
    if ! is_count "$regressed"; then
        echo "::error::could not count the regressions in $work/result.json"
        exit 1
    fi
    if [ "$count_signals" = false ] || [ "$signal_regressions" = null ]; then
        signal_regressions=""
    elif ! is_count "$signal_regressions"; then
        echo "::error::cargo-crap returned an invalid gated signal count"
        exit 1
    fi
    {
        echo "regressed=$regressed"
        echo "signal-regressions=$signal_regressions"
        echo "compared=true"
    } >> "$GITHUB_OUTPUT"
fi
if [ "$gate_changed" = true ]; then
    failures="$(changed_failures "$work/result.json")"
    if ! is_count "$failures"; then
        echo "::error::could not count the changed functions that fail in $work/result.json"
        exit 1
    fi
    echo "changed=$failures" >> "$GITHUB_OUTPUT"
fi
finish "$status"
