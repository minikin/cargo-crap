#!/usr/bin/env bash
# Give a fixture an LCOV file and a baseline of its base commit scored with
# it, so a scenario job about anything but coverage runs the Action in
# seconds and still compares like with like.
# Usage: prepared.sh <dir> <cargo-crap>
set -euo pipefail
# shellcheck source-path=SCRIPTDIR source=isolated-git.sh
source "$(dirname "${BASH_SOURCE[0]}")/isolated-git.sh"
FIXTURE_GIT_SCRATCH="$(mktemp -d)"
trap 'rm -rf "$FIXTURE_GIT_SCRATCH"' EXIT
cd "$1"
chmod +x "$2"
{
    echo "SF:src/lib.rs"
    for line in $(seq 2 20); do echo "DA:$line,1"; done
    echo end_of_record
} > lcov.info
fixture_git checkout -q HEAD~1
"$2" --path . --lcov lcov.info --format json --output base.json
fixture_git checkout -q -
