#!/usr/bin/env bash
set -euo pipefail

die() {
    echo "corpus checkout: $1" >&2
    exit "${2:-1}"
}

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    die "usage: checkout.sh <target-dir>" 2
fi

dir="$1"
if [ -e "$dir" ]; then
    die "target directory already exists: $dir" 2
fi

script_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
pin_file="$repo_root/crates/crapts/tests/fixtures/corpus/excalidraw/pin.txt"

[ -f "$pin_file" ] || die "missing pin file: $pin_file"

line_count="$(wc -l < "$pin_file" | tr -d '[:space:]')"
if [ "$line_count" -gt 1 ]; then
    die "pin file must contain a single commit SHA: $pin_file"
fi

IFS= read -r raw_sha < "$pin_file" || true
sha="${raw_sha%$'\r'}"
if [[ ! "$sha" =~ ^[0-9a-f]{40}$ ]]; then
    die "invalid commit SHA in $pin_file: '$sha'"
fi

repo_url="${CRAPTS_CORPUS_REPO_URL:-https://github.com/excalidraw/excalidraw}"

# A pinned, anonymous fetch needs nothing from the caller's Git: an inherited
# repository location would send it elsewhere, and user, system or template
# config, attributes or hooks could change what lands in the checkout.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY \
    GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_REFERENCE_BACKEND GIT_CONFIG GIT_CONFIG_PARAMETERS \
    GIT_ATTR_SOURCE GIT_DEFAULT_HASH GIT_DEFAULT_REF_FORMAT GIT_NAMESPACE GIT_LITERAL_PATHSPECS \
    GIT_GLOB_PATHSPECS GIT_NOGLOB_PATHSPECS GIT_ICASE_PATHSPECS GIT_NO_REPLACE_OBJECTS \
    GIT_INDEX_VERSION GIT_EXTERNAL_DIFF GIT_CEILING_DIRECTORIES GIT_SHALLOW_FILE GIT_GRAFT_FILE
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
# Never created: git reads a missing file as empty.
export GIT_CONFIG_GLOBAL="$scratch/absent/config" GIT_CONFIG_NOSYSTEM=1 GIT_ATTR_NOSYSTEM=1 \
    GIT_TEMPLATE_DIR="$scratch" GIT_CONFIG_COUNT=3 \
    GIT_CONFIG_KEY_0=core.excludesFile GIT_CONFIG_VALUE_0="$scratch/absent/ignore" \
    GIT_CONFIG_KEY_1=core.attributesFile GIT_CONFIG_VALUE_1="$scratch/absent/attributes" \
    GIT_CONFIG_KEY_2=core.fsmonitor GIT_CONFIG_VALUE_2=false

git init "$dir"
git -C "$dir" remote add origin "$repo_url"
git -C "$dir" fetch --depth 1 origin "$sha"
git -C "$dir" checkout --detach FETCH_HEAD

actual="$(git -C "$dir" rev-parse HEAD)"
if [ "$actual" != "$sha" ]; then
    die "checked out HEAD $actual does not match pinned SHA $sha"
fi
