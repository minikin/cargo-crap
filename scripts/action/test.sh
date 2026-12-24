#!/usr/bin/env bash
# Tests for scripts/action/lib.sh. Run: bash scripts/action/test.sh
set -u
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source-path=SCRIPTDIR source=lib.sh
source "$here/lib.sh"
# shellcheck source-path=SCRIPTDIR source=isolated-git.sh
source "$here/isolated-git.sh"

failures=0
check() {
    local name="$1" expected="$2" actual="$3"
    if [ "$expected" = "$actual" ]; then
        echo "ok   $name"
    else
        echo "FAIL $name: expected '$expected', got '$actual'"
        failures=$((failures + 1))
    fi
}

# The runner's OS and architecture pick the release archive's target.
check "linux x64" "x86_64-unknown-linux-gnu" "$(target_for Linux X64)"
check "linux arm64" "aarch64-unknown-linux-gnu" "$(target_for Linux ARM64)"
check "macos x64" "x86_64-apple-darwin" "$(target_for macOS X64)"
check "macos arm64" "aarch64-apple-darwin" "$(target_for macOS ARM64)"
check "windows x64" "x86_64-pc-windows-msvc" "$(target_for Windows X64)"
check "an unknown runner has no target" "" "$(target_for Windows ARM64 2>/dev/null)"
target_for Windows ARM64 >/dev/null 2>&1
check "an unknown runner fails" "1" "$?"

# The archive each target is released as.
check "a unix archive" "cargo-crap-x86_64-unknown-linux-gnu.tar.gz" \
    "$(archive_for x86_64-unknown-linux-gnu)"
check "a windows archive" "cargo-crap-x86_64-pc-windows-msvc.zip" \
    "$(archive_for x86_64-pc-windows-msvc)"

# Where a version is downloaded from.
check "a pinned version" \
    "https://github.com/minikin/cargo-crap/releases/download/v0.8.0/cargo-crap-aarch64-apple-darwin.tar.gz" \
    "$(download_url 0.8.0 cargo-crap-aarch64-apple-darwin.tar.gz)"
check "the latest version" \
    "https://github.com/minikin/cargo-crap/releases/latest/download/cargo-crap-aarch64-apple-darwin.tar.gz" \
    "$(download_url latest cargo-crap-aarch64-apple-darwin.tar.gz)"

# The checksums file sits beside the archives of the same release.
check "a pinned version's sums" \
    "https://github.com/minikin/cargo-crap/releases/download/v0.8.0/SHA256SUMS" \
    "$(download_url 0.8.0 SHA256SUMS)"

# A Windows runner without `unzip` unpacks with the tar Windows ships, not
# with the GNU tar that Git Bash finds on PATH.
with_path() { local PATH="$1"; shift; "$@"; }
zip_dir="$(mktemp -d)"
mkdir "$zip_dir/bin" "$zip_dir/system32"
# shellcheck disable=SC2016 # the stubs expand their own arguments
{
    printf '#!/bin/sh\n[ "$1" = -S ] && echo "%s"\n' "$zip_dir/system32" > "$zip_dir/bin/cygpath"
    printf '#!/bin/sh\necho gnu tar\n' > "$zip_dir/bin/tar"
    printf '#!/bin/sh\necho "windows tar $*"\n' > "$zip_dir/system32/tar.exe"
    printf '#!/bin/sh\necho "unzip $*"\n' > "$zip_dir/unzip"
}
chmod +x "$zip_dir/unzip" "$zip_dir/bin/cygpath" "$zip_dir/bin/tar" "$zip_dir/system32/tar.exe"
check "a zip without unzip" "windows tar -xf a.zip -C out" "$(with_path "$zip_dir/bin" unpack_zip a.zip out)"
mv "$zip_dir/unzip" "$zip_dir/bin/unzip"
check "a zip with unzip" "unzip -q -o a.zip -d out" "$(with_path "$zip_dir/bin" unpack_zip a.zip out)"
rm -rf "$zip_dir"

# An archive is installed only when its digest is the one the release lists.
sums_dir="$(mktemp -d)"
printf 'a release archive' > "$sums_dir/cargo-crap-x86_64-unknown-linux-gnu.tar.gz"
printf 'another archive' > "$sums_dir/cargo-crap-aarch64-apple-darwin.tar.gz"
(cd "$sums_dir" && digest_of cargo-crap-x86_64-unknown-linux-gnu.tar.gz) > "$sums_dir/digest"
check "a digest is sha256" "fd6e6ba7ed5cb5c7f77871e3d91e5ad51d7936c45e9c5a460d8a975601f70ea1" "$(cat "$sums_dir/digest")"
{
    echo "$(cat "$sums_dir/digest")  cargo-crap-x86_64-unknown-linux-gnu.tar.gz"
    echo "0000000000000000000000000000000000000000000000000000000000000000  cargo-crap-aarch64-apple-darwin.tar.gz"
} > "$sums_dir/SHA256SUMS"
verify_archive "$sums_dir/cargo-crap-x86_64-unknown-linux-gnu.tar.gz" "$sums_dir/SHA256SUMS"
check "a listed digest passes" "0" "$?"
sed 's/$/\r/' "$sums_dir/SHA256SUMS" > "$sums_dir/crlf"
verify_archive "$sums_dir/cargo-crap-x86_64-unknown-linux-gnu.tar.gz" "$sums_dir/crlf"
check "a sums file with CRLF line ends passes" "0" "$?"
{ cat "$sums_dir/SHA256SUMS"; cat "$sums_dir/SHA256SUMS"; } > "$sums_dir/twice"
verify_archive "$sums_dir/cargo-crap-x86_64-unknown-linux-gnu.tar.gz" "$sums_dir/twice"
check "a name listed twice passes" "0" "$?"
check "an archive that does not match the release's sums is refused" \
    "::error::cargo-crap-aarch64-apple-darwin.tar.gz does not match the digest in the release's SHA256SUMS" \
    "$(verify_archive "$sums_dir/cargo-crap-aarch64-apple-darwin.tar.gz" "$sums_dir/SHA256SUMS" 2>&1)"
verify_archive "$sums_dir/cargo-crap-aarch64-apple-darwin.tar.gz" "$sums_dir/SHA256SUMS" >/dev/null 2>&1
check "a mismatch fails" "1" "$?"
printf 'unlisted' > "$sums_dir/cargo-crap-x86_64-apple-darwin.tar.gz"
check "an unlisted archive names itself" \
    "::error::the release's SHA256SUMS lists no cargo-crap-x86_64-apple-darwin.tar.gz" \
    "$(verify_archive "$sums_dir/cargo-crap-x86_64-apple-darwin.tar.gz" "$sums_dir/SHA256SUMS" 2>&1)"
verify_archive "$sums_dir/cargo-crap-x86_64-apple-darwin.tar.gz" "$sums_dir/SHA256SUMS" >/dev/null 2>&1
check "an unlisted archive fails" "1" "$?"

# The shields badge's message counts the functions above the threshold.
check "none above" "0" "$(crappy_from_badge '{"message": "passing"}')"
check "some above" "12" "$(crappy_from_badge '{"label": "CRAP > 15", "message": "12 crappy"}')"

# Shell words from an input: quotes honoured, nothing executed.
words() {
    local out=() w
    while IFS= read -r w; do out+=("[$w]"); done < <(split_words "$1")
    echo "${out[*]-}"
}
check "plain words" "[--workspace] [--exclude] [benches/**]" "$(words "--workspace --exclude benches/**")"
check "quoted words" "[--exclude] [a b/**]" "$(words "--exclude 'a b/**'")"
check "double quotes" "[--exclude] [a b]" "$(words '--exclude "a b"')"
check "no words" "" "$(words "")"
check "only spaces" "" "$(words "   ")"
marker="$(mktemp -d)/ran"
# shellcheck disable=SC2016 # the literal `$(` is the point: it must survive unrun
check "nothing is executed" '[$(touch] ['"$marker"')]' "$(words "\$(touch $marker)")"
check "the command did not run" "absent" "$( [ -e "$marker" ] && echo present || echo absent)"
check "a backslash in quotes is kept" "[--exclude] [src\**]" "$(words "--exclude 'src\**'")"

# An input's words, or an error naming the input when they cannot be split.
check "an input's words" "--exclude
a b" "$(words_of args "--exclude 'a b'")"
check "no words of an empty input" "" "$(words_of args "")"
check "a stray quote prints no words" "" "$(words_of args "--threshold 20'" 2>/dev/null)"
check "a stray quote names its input" \
    "::error::args cannot be split into words: check its quotes" \
    "$(words_of args "--threshold 20'" 2>&1 >/dev/null)"
words_of args "--threshold 20'" >/dev/null 2>&1
check "a stray quote fails" "1" "$?"
words_file="$(mktemp)"
words_of args "--exclude ''" > "$words_file"
check "a trailing empty word survives" "2" "$(wc -l < "$words_file" | tr -d ' ')"
check "and it is empty" "" "$(sed -n 2p "$words_file")"

# A true/false input, and nothing else.
check "true" "true" "$(boolean fail-above true)"
check "false" "false" "$(boolean fail-above false)"
check "another spelling is refused" "" "$(boolean fail-above yes 2>/dev/null)"
boolean fail-above yes >/dev/null 2>&1
check "another spelling fails" "1" "$?"

# A count, and nothing else.
is_count 12
check "a count" "0" "$?"
is_count twelve
check "a word is not a count" "1" "$?"
is_count ""
check "nothing is not a count" "1" "$?"

# The changed-function failures in a JSON report.
report_json="$(mktemp)"
printf '{\n  "entries": [],\n  "changed": {"entries":[{"file":"a\\"counts\\":{"}],"counts":{"touched":14,"fail":12,"allowed":1,"missing_skipped":0}},\n  "x": 1\n}\n' > "$report_json"
check "counts the failing changed functions" "12" "$(changed_failures "$report_json")"
printf '{\n  "entries": []\n}\n' > "$report_json"
check "a report without the section has no count" "" "$(changed_failures "$report_json")"
rm "$report_json"

# A path input names an existing file, or nothing.
present="$(mktemp)"
check "an existing file" "" "$(file_input lcov "$present" 2>&1)"
file_input lcov "$present"
check "an existing file passes" "0" "$?"
check "no value passes" "" "$(file_input lcov "" 2>&1)"
check "a missing file names its input" \
    "::error::lcov: no-such.info is not a file (paths are relative to the working directory)" \
    "$(file_input lcov no-such.info 2>&1)"
file_input lcov no-such.info >/dev/null 2>&1
check "a missing file fails" "1" "$?"

# A provider key reaches neither a program nor a shell function run keyless.
mixed_key_probe() { echo "${Typesafe_Api_Key+set}/${openai_api_KEY+set}"; }
check "keyless strips mixed-case names" "/" "$(Typesafe_Api_Key=a openai_api_KEY=b keyless mixed_key_probe)"
key_probe() { echo "${TYPESAFE_API_KEY-unset}/${OPENAI_API_KEY-unset}"; }
check "keyless unsets every key for a function" "unset/unset" \
    "$(TYPESAFE_API_KEY=a OPENAI_API_KEY=b keyless key_probe)"
# shellcheck disable=SC2016 # expanded by the inner shell, after keyless ran
check "keyless unsets every key for a program" "unset/unset" \
    "$(TYPESAFE_API_KEY=a OPENAI_API_KEY=b keyless bash -c 'echo "${TYPESAFE_API_KEY-unset}/${OPENAI_API_KEY-unset}"')"
# shellcheck disable=SC2016 # expanded by the inner shell
check "and leaves the caller's keys alone" "a" \
    "$(TYPESAFE_API_KEY=a bash -c 'source "$1"; keyless true; echo "$TYPESAFE_API_KEY"' _ "$here/lib.sh")"

# A report that tripped a gate is a report. Only a failure to run fails.
report_run true
check "a clean report passes" "0" "$?"
report_run bash -c 'exit 1'
check "a tripped gate passes" "0" "$?"
report_run bash -c 'exit 2'
check "a failed run fails with its status" "2" "$?"
report_run bash -c 'exit 101'
check "a crash fails with its status" "101" "$?"

# A comment marker is one line, without surrounding blanks.
check "the default marker is fine" "" "$(marker_problem '<!-- cargo-crap-report -->')"
check "an empty marker" "comment-marker is empty: it would match every comment on the pull request" \
    "$(marker_problem '')"
check "a marker with a newline" "comment-marker must be one line: it is matched as the comment's first line" \
    "$(marker_problem $'<!-- a -->\n<!-- b -->')"
check "a marker with a carriage return" "comment-marker must be one line: it is matched as the comment's first line" \
    "$(marker_problem $'<!-- a -->\r')"
check "a marker with a trailing space" "comment-marker must not start or end with a space" \
    "$(marker_problem '<!-- a --> ')"
check "a marker with a leading tab" "comment-marker must not start or end with a space" \
    "$(marker_problem $'\t<!-- a -->')"

# A path prefix in a link.
check "a plain prefix" "crates/shop" "$(url_path_encode crates/shop)"
check "a space" "crates/my%20shop" "$(url_path_encode 'crates/my shop')"
check "a hash and a percent" "a%23b%25c" "$(url_path_encode 'a#b%c')"
check "a multi-byte letter" "caf%C3%A9" "$(url_path_encode 'café')"

# The name a given binary is copied to.
check "on windows" "cargo-crap.exe" "$(binary_name Windows)"
check "elsewhere" "cargo-crap" "$(binary_name Linux)"

# Whether a config sets a display limit at its top level.
config_dir="$(mktemp -d)"
printf 'threshold = 20\n"min" = 5\n' > "$config_dir/min.toml"
printf '  "top"=3\n' > "$config_dir/top.toml"
printf 'threshold = 20\n[signals]\nmin = 5\n' > "$config_dir/table.toml"
printf '# min = 5\nminimum = 1\n' > "$config_dir/none.toml"
check "quoted min" "true" "$(config_limits "$config_dir/min.toml")"
check "quoted top" "true" "$(config_limits "$config_dir/top.toml")"
check "a key in a table is not a limit" "false" "$(config_limits "$config_dir/table.toml")"
check "a comment and a longer key are not limits" "false" "$(config_limits "$config_dir/none.toml")"
printf 'min == 3\n' > "$config_dir/invalid.toml"
for file in invalid.toml missing.toml; do
    config_limits "$config_dir/$file" >/dev/null 2>&1
    check "cannot inspect $file" "1" "$?"
done

# The flags of args the Action sets itself.
for flag in --lcov --format --output --baseline --commit-ref --all-rows --print-signal-regressions \
    --base --fail-changed --coverage-plan --help --version; do
    check "$flag is owned" "$flag" "$(owned_flag "$flag")"
done
check "the = form is owned" "--format" "$(owned_flag --format=json)"
check "-h" "-h" "$(owned_flag -h)"
check "a cluster with V" "-V" "$(owned_flag -qV)"
check "a package named after h" "" "$(owned_flag -phV)"
check "a longer flag is not owned" "" "$(owned_flag --formatted)"
check "a value is not owned" "" "$(owned_flag src/**)"
check "a plain flag" "" "$(owned_flag --threshold)"

# Each run gets its own words of args.
partition_args --threshold 20 --fail-above --top 5 --min=2 --summary --show-unchanged --no-cache --exclude 'a b'
check "every run" "--threshold 20 --no-cache --exclude a b" "${common[*]}"
check "limits" "--top 5 --min=2" "${limits[*]}"
check "report only" "--summary" "${report_only[*]}"
check "compared only" "--show-unchanged" "${compared_only[*]}"
check "fail-above folds" "true" "$fold_fail_above"
check "fail-regression does not" "false" "$fold_fail_regression"
check "no-cache is seen" "true" "$has_no_cache"
partition_args --fail-regression --exclude ''
check "an empty word survives" "2" "${#common[@]}"
check "fail-regression folds" "true" "$fold_fail_regression"
check "no-cache is not seen" "false" "$has_no_cache"
check "an owned flag names itself" "::error::args: --output is set by the Action" \
    "$(partition_args --threshold 2 --output x 2>&1)"
check "--base names the input" "::error::args: --base is set by the Action: use the base input" \
    "$(partition_args --base main 2>&1)"
check "--base= names the input" "::error::args: --base is set by the Action: use the base input" \
    "$(partition_args --base=main 2>&1)"
check "--fail-changed names the input" "::error::args: --fail-changed is set by the Action: use the fail-changed input" \
    "$(partition_args --fail-changed 2>&1)"
check "--coverage-plan names the input" "::error::args: --coverage-plan is set by the Action: use the fail-changed input" \
    "$(partition_args --coverage-plan 2>&1)"
partition_args --output x 2>/dev/null
check "an owned flag fails" "1" "$?"

partition_args --threshold 2 -- --format --fail-above ''
check "options end at the delimiter" "--threshold 2/false" "${common[*]}/$fold_fail_above"
check "trailing operands retain order and empty words" "4/-- --format --fail-above " "${#operands[@]}/${operands[*]-}"

# Absolute paths into the checkout, and nothing else.
checkout="$(mktemp -d)"
mkdir -p "$checkout/src"
touch "$checkout/src/lib.rs"
checkout="$(cd "$checkout" && pwd -P)"
names_checkout "$checkout/src" "$checkout"
check "a directory inside" "0" "$?"
names_checkout "--manifest-path=$checkout/src/lib.rs" "$checkout"
check "a file after =" "0" "$?"
names_checkout . "$checkout"
check "a relative path" "1" "$?"
names_checkout /vendor/ "$checkout"
check "a regex that is no path" "1" "$?"
names_checkout "$(dirname "$checkout")" "$checkout"
check "a directory outside" "1" "$?"
mkdir -p "${checkout}-sibling"
names_checkout "${checkout}-sibling" "$checkout"
check "a sibling with the same prefix" "1" "$?"
inside_dir /a/b /a
check "below" "0" "$?"
inside_dir /a /a
check "itself" "0" "$?"
inside_dir /ab /a
check "a prefix of the name is not below" "1" "$?"

# The Comment step's script, run from action.yml under node against a mock
# of the GitHub client.
if command -v node > /dev/null; then
    comment_test="$(mktemp -d)/comment.cjs"
    cat > "$comment_test" <<'JS'
const fs = require("fs");
const os = require("os");
const path = require("path");
const lines = fs.readFileSync(process.argv[2], "utf8").split("\n");
const start = lines.findIndex(l => l.trim() === "script: |") + 1;
const script = [];
for (const line of lines.slice(start)) {
  if (line.trim() && !line.startsWith("          ")) break;
  script.push(line.slice(10));
}
const run = new (Object.getPrototypeOf(async () => {}).constructor)(
  "github", "context", "core", "require", "process", script.join("\n"));
const failures = [];
const check = (name, expected, actual) => {
  const [e, a] = [JSON.stringify(expected), JSON.stringify(actual)];
  console.log(e === a ? `ok   ${name}` : `FAIL ${name}: expected ${e}, got ${a}`);
  if (e !== a) failures.push(name);
};
const refuse = status => Object.assign(new Error(`HTTP ${status}`), { status });
const DEFAULT = "<!-- cargo-crap-report -->";
async function comment({ report = `${DEFAULT}\n\nrows\n`, marker = DEFAULT, defaultToken = "false",
                         comments = [], user = { login: "fixture-bot", type: "Bot" }, viewer, create, update } = {}) {
  const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), "comment-")), "report.md");
  fs.writeFileSync(file, report);
  const calls = [];
  const said = { notice: [], warning: [] };
  const github = {
    rest: {
      users: { getAuthenticated: async () => { if (typeof user === "number") throw refuse(user); return { data: user }; } },
      issues: {
        listComments: () => {},
        updateComment: async args => { calls.push(["PATCH", args.comment_id, args.body]); if (update) throw refuse(update); },
        createComment: async args => { calls.push(["POST", args.issue_number, args.body]); if (create) throw refuse(create); },
      },
    },
    graphql: async () => { if (viewer === undefined || typeof viewer === "number") throw refuse(viewer ?? 403); return { viewer }; },
    paginate: async () => comments,
  };
  const core = { notice: m => said.notice.push(m), warning: m => said.warning.push(m) };
  const context = { repo: { owner: "o", repo: "r" }, serverUrl: "https://github.com", runId: 9 };
  const env = { REPORT: file, MARKER: marker, PR_NUMBER: "42", DEFAULT_TOKEN: defaultToken };
  let thrown = null;
  try { await run(github, context, core, require, { env }); } catch (error) { thrown = error.status; }
  return { calls, said, thrown };
}
const own = (id, body, login = "fixture-bot") => ({ id, body, user: { login, type: "Bot" } });
(async () => {
  let r = await comment({ defaultToken: "true", comments: [own(6, `${DEFAULT}\nold`, "other-bot[bot]"), own(7, `${DEFAULT}\nold`, "github-actions[bot]")] });
  check("the workflow token updates its own comment past another bot's", [["PATCH", 7]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ defaultToken: "true", comments: [own(6, `${DEFAULT}\nold`, "other-bot[bot]")] });
  check("another bot's comment with the marker is never updated", [["POST", 42]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ comments: [own(6, `${DEFAULT}\nold`, "other-bot[bot]"), own(7, `${DEFAULT}\r\nold`)] });
  check("another token finds its account through /user, and a CRLF first line matches", [["PATCH", 7]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ user: 403, viewer: { login: "fixture[bot]", __typename: "User" }, comments: [own(7, DEFAULT, "fixture[bot]")] });
  check("then through the GraphQL viewer (User __typename with [bot] login)", [["PATCH", 7]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ user: 403, viewer: { login: "fixture", databaseId: 42, __typename: "User" }, comments: [{ id: 7, body: DEFAULT, user: { id: 42, login: "fixture[bot]", type: "Bot" } }] });
  check("and through GraphQL viewer databaseId", [["PATCH", 7]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ user: 403, viewer: 403, comments: [own(6, `${DEFAULT}\nold`, "other-bot[bot]"), own(7, `${DEFAULT}\nold`)] });
  check("an account that cannot be told writes a new comment", [["POST", 42]], r.calls.map(c => c.slice(0, 2)));
  check("and says so", 1, r.said.notice.length);
  r = await comment({ user: { login: "octo", type: "User" }, comments: [own(1, DEFAULT, "octo[bot]")] });
  check("a user cannot update the bot with the same name", [["POST", 42]], r.calls.map(c => c.slice(0, 2)));
  r = await comment({ user: 401 });
  check("invalid credentials fail at lookup", [[], 401], [r.calls, r.thrown]);
  r = await comment({ create: 401 });
  check("invalid credentials fail at write", 401, r.thrown);
  r = await comment({ marker: "<!-- demo -->" });
  check("a custom marker takes the default marker's line", "<!-- demo -->\n\nrows\n", r.calls[0][2]);
  r = await comment({ report: "rows\n" });
  check("a report without a marker gets one", `${DEFAULT}\nrows\n`, r.calls[0][2]);
  const room = 65536 - DEFAULT.length - 1;
  r = await comment({ report: `${DEFAULT}\n${"x".repeat(room)}` });
  check("a body of 65,536 code units is posted whole", 65536, r.calls[0][2].length);
  r = await comment({ report: `${DEFAULT}\n${"x".repeat(room - 1)}\u{1F600}` });
  check("one surrogate pair over is replaced by a pointer", true, r.calls[0][2].startsWith(`${DEFAULT}\nThe cargo-crap report is too large`) && r.calls[0][2].includes("https://github.com/o/r/actions/runs/9"));
  check("and warns", 1, r.said.warning.length);
  r = await comment({ marker: "m".repeat(65536), report: "rows" });
  check("a marker with no room left writes nothing", [0, 1], [r.calls.length, r.said.warning.length]);
  r = await comment({ create: 422 });
  check("a 422 warns rather than fails", [1, null], [r.said.warning.length, r.thrown]);
  r = await comment({ create: 500 });
  check("a server error fails", 500, r.thrown);
  process.exit(failures.length ? 1 : 0);
})();
JS
    node "$comment_test" "$here/../../action.yml" || failures=$((failures + 1))
fi

# Exports every route by which a caller's environment reaches git, each aimed
# at something a fixture must not see: a marker key in every config source,
# a failing signer, a `*.rs` ignore, a `hostile` attribute, repository and
# attribute-source overrides that do not exist, namespace, pathspec,
# replace-object, index-version, external-diff, ceiling, shallow and graft settings, and
# sha256 and reftable defaults for new repositories.
hostile_git_env() {
    local h="$1" source
    mkdir -p "$h/xdg/git" "$h/template"
    for source in global system config template/config; do
        printf '[fixture]\n\thostile = %s\n[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = false\n' \
            "$source" > "$h/$source"
    done
    echo '*.rs' > "$h/xdg/git/ignore"
    echo '* hostile' > "$h/xdg/git/attributes"
    export GIT_CONFIG_GLOBAL="$h/global" GIT_CONFIG_SYSTEM="$h/system" GIT_CONFIG="$h/config" \
        XDG_CONFIG_HOME="$h/xdg" GIT_TEMPLATE_DIR="$h/template" \
        GIT_DIR="$h/elsewhere.git" GIT_WORK_TREE="$h" GIT_INDEX_FILE="$h/index" GIT_COMMON_DIR="$h/common" \
        GIT_OBJECT_DIRECTORY="$h/objects" GIT_ALTERNATE_OBJECT_DIRECTORIES="$h/alternates" \
        GIT_REFERENCE_BACKEND=no-such-backend GIT_ATTR_SOURCE=no-such-tree \
        GIT_DEFAULT_HASH=sha256 GIT_DEFAULT_REF_FORMAT=reftable \
        GIT_NAMESPACE=hostile GIT_LITERAL_PATHSPECS=1 GIT_GLOB_PATHSPECS=1 GIT_NOGLOB_PATHSPECS=1 \
        GIT_ICASE_PATHSPECS=1 GIT_NO_REPLACE_OBJECTS=1 GIT_INDEX_VERSION=4 GIT_EXTERNAL_DIFF=false \
        GIT_CEILING_DIRECTORIES="$h/ceiling" GIT_SHALLOW_FILE="$h/shallow" GIT_GRAFT_FILE="$h/graft" \
        GIT_CONFIG_NOSYSTEM=0 \
        GIT_CONFIG_PARAMETERS="'fixture.hostile'='parameters' 'commit.gpgsign'='true' 'gpg.program'='false'"
}
# What git, run as "$2...", sees in a new repository at $1.
git_probe() {
    local dir="$1"
    shift
    "$@" init -q "$dir" 2>&1 || return
    : > "$dir/x.rs"
    echo "config=$("$@" -C "$dir" config --get-all fixture.hostile 2>&1)"
    echo "hash=$("$@" -C "$dir" rev-parse --show-object-format 2>&1)"
    echo "reftable=$(exists "$dir/.git/reftable")"
    echo "gitdir=$(cd "$dir" && "$@" rev-parse --absolute-git-dir 2>&1)"
    # Git before 2.42 refuses `git var GIT_ATTR_SYSTEM` and lists no such line,
    # so there this row checks nothing.
    echo "system-attributes=$("$@" var -l 2>&1 | sed -n '/^GIT_ATTR_SYSTEM=/p')"
    echo "exported=$("$@" -C "$dir" -c 'alias.env=!env' env 2>&1 |
        sed -nE '/^(GIT_NAMESPACE|GIT_[A-Z]*_PATHSPECS|GIT_NO_REPLACE_OBJECTS|GIT_INDEX_VERSION|GIT_EXTERNAL_DIFF|GIT_CEILING_DIRECTORIES|GIT_SHALLOW_FILE|GIT_GRAFT_FILE)=/p')"
    echo "fsmonitor=$("$@" -C "$dir" config core.fsmonitor 2>&1)"
    echo "ignored=$("$@" -C "$dir" check-ignore x.rs 2>&1)"
    echo "attribute=$("$@" -C "$dir" check-attr hostile -- x.rs 2>&1)"
    "$@" -C "$dir" -c user.name=f -c user.email=f@e commit -q --allow-empty -m probe 2>&1 && echo committed
}
exists() { if [ -e "$1" ]; then echo yes; else echo no; fi; }
isolation="$(mktemp -d)"
isolation="$(cd "$isolation" && pwd -P)"
FIXTURE_GIT_SCRATCH="$isolation/scratch"
mkdir "$FIXTURE_GIT_SCRATCH"
check "fixture_git sees nothing the caller's environment sets" \
    "config=
hash=sha1
reftable=no
gitdir=$isolation/probe/.git
system-attributes=
exported=
fsmonitor=false
ignored=
attribute=x.rs: hostile: unspecified
committed" \
    "$( (hostile_git_env "$isolation/hostile" && git_probe "$isolation/probe" fixture_git) )"
check "the caller's shell keeps its own Git environment" "$isolation/hostile/elsewhere.git" \
    "$( (hostile_git_env "$isolation/hostile" && fixture_git --version > /dev/null && echo "$GIT_DIR") )"
# The submodule fixture writes a SHA-1 gitlink, which a sha256 default rejects.
check "fixture.sh builds a fixture under a hostile caller environment" "sha1 2" \
    "$( (hostile_git_env "$isolation/hostile" && bash "$here/fixture.sh" "$isolation/sub" submodule) 2>&1;
        echo "$(fixture_git -C "$isolation/sub" rev-parse --show-object-format) $(fixture_git -C "$isolation/sub" rev-list --count HEAD)")"
printf '#!/bin/sh\ncksum < src/lib.rs > base.json\n' > "$isolation/score"
bash "$here/fixture.sh" "$isolation/prepared" regress
head="$(fixture_git -C "$isolation/prepared" rev-parse HEAD)"
check "prepared.sh scores the base commit under a hostile caller environment" \
    "$(fixture_git -C "$isolation/prepared" show HEAD~1:src/lib.rs | cksum)/$head" \
    "$( (hostile_git_env "$isolation/hostile" && bash "$here/prepared.sh" "$isolation/prepared" "$isolation/score") 2>&1;
        echo "$(cat "$isolation/prepared/base.json")/$(fixture_git -C "$isolation/prepared" rev-parse HEAD)")"
# The calls above cannot reach the workflow's own steps, so every git there,
# in prepared.sh and in the end-to-end cases below goes through fixture_git.
# fixture.sh isolates its whole shell, since it runs nothing under test.
bare_git='(^|[^[:alnum:]_./$-])git( |$)'
check "fixture git calls go through fixture_git" "" "$(
    { grep -nE "$bare_git" "$here/prepared.sh" | sed 's/^/prepared.sh:/'
      sed -n '/^# The score step end to end/,$p' "$here/test.sh" | grep -nE "$bare_git" | sed 's/^/test.sh e2e:/'
      grep -nE "$bare_git" "$here/../../.github/workflows/action.yml" | sed 's/^/action.yml:/'
    } | grep -vE '^[^:]+( e2e)?:[0-9]+:[[:space:]]*#')"
rm -rf "$isolation"

# The score step end to end, on fixture repositories, when CARGO_CRAP_TEST_BIN
# names a cargo-crap to run it with. It runs the real `cargo llvm-cov`, so
# `just dev` leaves it out. CARGO_CRAP_OLD_BIN names a release without
# --all-rows for the fallback cases.
if [ -n "${CARGO_CRAP_TEST_BIN:-}" ]; then
    e2e_root="$(mktemp -d)"
    e2e_root="$(cd "$e2e_root" && pwd -P)"
    FIXTURE_GIT_SCRATCH="$e2e_root"
    count=0
    # Run the install and score steps as the Action does, from directory
    # `$1` with binary `$2` and the CRAP_* variables in the environment.
    # Sets `outputs` (the step's outputs file), `log` and `step` (the score exit).
    step_in() {
        local dir="$1" bin="$2" temp
        count=$((count + 1))
        temp="$e2e_root/runner-$count"
        mkdir -p "$temp"
        outputs="$temp/outputs"
        log="$temp/log"
        : > "$outputs"
        : > "$temp/path"
        : > "$temp/summary"
        step=0
        (
            cd "$dir" || exit 2
            export RUNNER_TEMP="$temp" RUNNER_OS=macOS RUNNER_ARCH=ARM64 GITHUB_OUTPUT="$outputs" \
                GITHUB_PATH="$temp/path" GITHUB_STEP_SUMMARY="$temp/summary" BINARY="$bin" VERSION=unused
            "$here/install.sh" > "$log" 2>&1 || exit 2
            path="$(cat "$temp/path"):$PATH" base="$CRAP_BASE" plan=""
            # As action.yml wires the Plan step's outputs into Score.
            if [ "$CRAP_FAIL_CHANGED" != false ]; then
                PATH="$path" GITHUB_OUTPUT="$temp/plan" "$here/plan.sh" || exit
                planned="$(sed -n 's/^base=//p' "$temp/plan")"
                base="${planned:-$base}"
                plan="$(sed -n 's/^report=//p' "$temp/plan")"
            fi
            PATH="$path" CRAP_BASE="$base" CRAP_PLAN="$plan" "$here/score.sh"
        ) >> "$log" 2>&1 || step=$?
    }
    output() { grep "^$1=" "$outputs" | tail -1 | cut -d= -f2-; }
    pr() { fixture_git -C "$1" rev-parse HEAD~1; }
    fixture() { bash "$here/fixture.sh" "$@"; }
    unset_inputs() {
        export CRAP_ARGS="" CRAP_COVERAGE_ARGS="" CRAP_FAIL_ABOVE=false CRAP_FAIL_REGRESSION=true \
            CRAP_BASE="" CRAP_LCOV="" CRAP_BASELINE="" CRAP_HEAD_SHA="" CRAP_COMMENT=false \
            CRAP_COMMENT_MARKER="<!-- cargo-crap-report -->" CRAP_PR_NUMBER="" \
            CRAP_FAIL_CHANGED=false
    }
    bin="$CARGO_CRAP_TEST_BIN"

    # A rise across a `min` in config is a regression, not a new function.
    unset_inputs
    fixture "$e2e_root/cross" regress
    printf '"min" = 5\n' > "$e2e_root/cross/.cargo-crap.toml"
    CRAP_BASE="$(pr "$e2e_root/cross")" step_in "$e2e_root/cross" "$bin"
    check "e2e: a rise across min ran" "0" "$step"
    check "e2e: a rise across min is a regression" "1/1" "$(output status)/$(output regressed)"
    check "e2e: the base run recorded the function" "1" "$(grep -c '"shipping"' "$(dirname "$(output report)")/base.json")"
    CRAP_BASE="$(pr "$e2e_root/cross")" CRAP_ARGS="--min 5 --" step_in "$e2e_root/cross" "$bin"
    check "e2e: and across a min in args" "1/1" "$(output status)/$(output regressed)"
    if [ -n "${CARGO_CRAP_OLD_BIN:-}" ]; then
        CRAP_BASE="$(pr "$e2e_root/cross")" step_in "$e2e_root/cross" "$CARGO_CRAP_OLD_BIN"
        check "e2e: a release without --all-rows and a min in config fails" "1" "$step"
        check "e2e: and says why" "1" "$(grep -c 'has no --all-rows, and .* sets top or min' "$log")"
        printf 'min == 5\n' > "$e2e_root/cross/.cargo-crap.toml"
        CRAP_BASE="$(pr "$e2e_root/cross")" step_in "$e2e_root/cross" "$CARGO_CRAP_OLD_BIN"
        check "e2e: an unreadable TOML config stops the old binary before coverage" "1/1" \
            "$step/$(grep -c 'cannot inspect .* for top or min' "$log")"
        rm "$e2e_root/cross/.cargo-crap.toml"
        CRAP_BASE="$(pr "$e2e_root/cross")" CRAP_ARGS="--min 5" step_in "$e2e_root/cross" "$CARGO_CRAP_OLD_BIN"
        check "e2e: a release without --all-rows still catches a min in args" "0/1/1" \
            "$step/$(output status)/$(output regressed)"
        check "e2e: and leaves the signal count unknown" "" "$(output signal-regressions)"
    fi

    # A gate in config, or in args, gates after the report is delivered.
    unset_inputs
    fixture "$e2e_root/gates" steady
    printf 'fail-above = true\nthreshold = 2\n' > "$e2e_root/gates/.cargo-crap.toml"
    CRAP_BASE="$(pr "$e2e_root/gates")" CRAP_COMMENT=true CRAP_PR_NUMBER=42 step_in "$e2e_root/gates" "$bin"
    check "e2e: a config gate lets the step finish" "0" "$step"
    check "e2e: and gates" "1/1/true" "$(output status)/$(output crappy)/$(output comment)"
    # shellcheck disable=SC2016 # the backticks are the report's
    check "e2e: the report is in the summary" "1" "$(grep -c '`shipping`' "$(dirname "$(output report)")/summary.md")"
    rm "$e2e_root/gates/.cargo-crap.toml"
    CRAP_ARGS="--threshold 2 --fail-above" CRAP_FAIL_ABOVE=true CRAP_COMMENT=true CRAP_PR_NUMBER=42 \
        step_in "$e2e_root/gates" "$bin"
    check "e2e: --fail-above in args and the input gate once" "0/1" "$step/$(output status)"
    check "e2e: a posted comment is the pr-comment report" "<!-- cargo-crap-report -->" "$(head -1 "$(output report)")"
    CRAP_ARGS="--fail-regression" step_in "$e2e_root/gates" "$bin"
    check "e2e: --fail-regression without a comparison is dormant" "0/0" "$step/$(output status)"
    check "e2e: and says so" "1" "$(grep -c 'fail-regression has no effect' "$log")"
    check "e2e: a push report is markdown" "1" "$(grep -c 'none exceed CRAP threshold' "$(output report)")"

    # Flags the Action owns, and presentation flags kept to the report.
    CRAP_ARGS="--format json" step_in "$e2e_root/gates" "$bin"
    check "e2e: an owned flag fails the step" "1" "$step"
    check "e2e: and names it" "1" "$(grep -c 'args: --format is set by the Action' "$log")"
    CRAP_BASE="$(pr "$e2e_root/gates")" CRAP_ARGS="--path . --summary --show-unchanged --no-cache" \
        step_in "$e2e_root/gates" "$bin"
    check "e2e: --summary, --show-unchanged and --no-cache pass" "0/0" "$step/$(output status)"
    check "e2e: and crappy is still counted" "0" "$(output crappy)"
    CRAP_BASE="$(pr "$e2e_root/gates")" CRAP_ARGS="--path $e2e_root/gates" step_in "$e2e_root/gates" "$bin"
    check "e2e: an absolute path into the checkout fails a base run" "1" "$step"

    # Signals: the full count, and none when a side was not measured.
    unset_inputs
    fixture "$e2e_root/signals" signal
    printf '[signals]\nenabled = true\n' > "$e2e_root/signals/.cargo-crap.toml"
    CRAP_BASE="$(pr "$e2e_root/signals")" CRAP_ARGS="--top 1" step_in "$e2e_root/signals" "$bin"
    check "e2e: a signal-only regression gates" "0/1/0/2" \
        "$step/$(output status)/$(output regressed)/$(output signal-regressions)"
    CRAP_BASE="$(pr "$e2e_root/signals")" CRAP_ARGS="--min 100" step_in "$e2e_root/signals" "$bin"
    check "e2e: a hidden signal regression is still counted" "1/0/2" \
        "$(output status)/$(output regressed)/$(output signal-regressions)"
    base_json="$(dirname "$(output report)")/base.json"
    sed 's/"signals": {/"signals":\
{/' "$base_json" > "$e2e_root/signals/measured.json"
    CRAP_BASELINE=measured.json step_in "$e2e_root/signals" "$bin"
    check "e2e: multiline baseline signal objects are measured" "0/2" "$step/$(output signal-regressions)"
    CRAP_BASELINE=measured.json CRAP_ARGS="--allow '*'" step_in "$e2e_root/signals" "$bin"
    check "e2e: filtering every measured baseline row leaves no comparison" "0/" "$step/$(output signal-regressions)"
    # Recorded without the config, so without signals.
    (
        cd "$e2e_root/signals" && mv .cargo-crap.toml "$e2e_root/signals.toml" && fixture_git checkout -q HEAD~1 &&
            "$bin" --path . --format json --output plain.json 2> /dev/null &&
            fixture_git checkout -q - && mv "$e2e_root/signals.toml" .cargo-crap.toml
    )
    CRAP_BASELINE=plain.json step_in "$e2e_root/signals" "$bin"
    check "e2e: a baseline without signals counts none" "0//0" \
        "$(output status)/$(output signal-regressions)/$(output regressed)"
    printf '' > "$e2e_root/signals/.cargo-crap.toml"
    CRAP_BASE="$(pr "$e2e_root/signals")" step_in "$e2e_root/signals" "$bin"
    check "e2e: signals off counts none" "0/" "$(output status)/$(output signal-regressions)"

    unset_inputs
    mkdir "$e2e_root/config-directory"
    CONFIG_LINK_DIR="$e2e_root/config-directory" fixture "$e2e_root/config-link" config-link
    CRAP_BASE="$(pr "$e2e_root/config-link")" step_in "$e2e_root/config-link" "$bin"
    check "e2e: replaces the base config directory link with the head file" "0/0" "$step/$(output status)"
    check "e2e: the config link target stays empty" "" "$(ls -A "$e2e_root/config-directory")"
    fixture "$e2e_root/nested/shop" steady
    echo 'threshold = 10' > "$e2e_root/nested/.cargo-crap.toml"
    CRAP_BASE="$(pr "$e2e_root/nested/shop")" step_in "$e2e_root/nested/shop" "$bin"
    check "e2e: an inherited head config requires a supplied baseline" "1/1" \
        "$step/$(grep -c 'above its Git root: give baseline' "$log")"

    # The caller's checkout survives the base run untouched.
    unset_inputs
    fixture "$e2e_root/state" base-only
    (
        cd "$e2e_root/state" || exit 1
        fixture_git switch -q -c feature
        echo "// staged" >> src/lib.rs
        fixture_git add src/lib.rs
        echo "// unstaged" >> src/lib.rs
        echo "local" > src/old.rs
        fixture_git worktree add -q --detach "$e2e_root/sibling" HEAD
    )
    CRAP_BASE="$(pr "$e2e_root/state")" step_in "$e2e_root/state" "$bin"
    check "e2e: the comparison ran" "0/0" "$step/$(output status)"
    check "e2e: the branch is kept" "feature" "$(fixture_git -C "$e2e_root/state" symbolic-ref --short HEAD)"
    check "e2e: the staged edit is kept" "1" "$(fixture_git -C "$e2e_root/state" diff --cached | grep -c '^+// staged')"
    check "e2e: the unstaged edit is kept" "// unstaged" "$(tail -n 1 "$e2e_root/state/src/lib.rs")"
    check "e2e: an untracked file the base tracks is kept" "local" "$(cat "$e2e_root/state/src/old.rs")"
    check "e2e: the sibling worktree is kept, and no other" "2" "$(fixture_git -C "$e2e_root/state" worktree list | wc -l | tr -d ' ')"
    check "e2e: the sibling's files are kept" "yes" "$(exists "$e2e_root/sibling/src/lib.rs")"

    unset_inputs
    fixture "$e2e_root/broken" broken-base
    ( cd "$e2e_root/broken" && fixture_git switch -q -c feature && echo "// staged" >> src/lib.rs && fixture_git add src/lib.rs )
    CRAP_BASE="$(pr "$e2e_root/broken")" step_in "$e2e_root/broken" "$bin"
    check "e2e: a broken base fails the step" "1" "$([ "$step" -ne 0 ] && echo 1)"
    check "e2e: and keeps the branch and the index" "feature/1" \
        "$(fixture_git -C "$e2e_root/broken" symbolic-ref --short HEAD)/$(fixture_git -C "$e2e_root/broken" diff --cached | grep -c '^+// staged')"
    check "e2e: and removes its worktree" "1" "$(fixture_git -C "$e2e_root/broken" worktree list | wc -l | tr -d ' ')"

    unset_inputs
    fixture "$e2e_root/sub" submodule
    CRAP_BASE="$(pr "$e2e_root/sub")" step_in "$e2e_root/sub" "$bin"
    check "e2e: a submodule that cannot be fetched fails the step" "1" "$step"
    check "e2e: and says so" "1" "$(grep -c "base commit's submodules" "$log")"
    check "e2e: and removes its worktree" "1" "$(fixture_git -C "$e2e_root/sub" worktree list | wc -l | tr -d ' ')"

    # A base commit whose crate directory leads out of the worktree.
    unset_inputs
    mkdir -p "$e2e_root/outside"
    echo 'threshold = 1' > "$e2e_root/outside/.cargo-crap.toml"
    fixture "$e2e_root/escape" steady crates/shop
    (
        cd "$e2e_root/escape" || exit 1
        fixture_git checkout -q HEAD~1
        fixture_git rm -q -r crates/shop
        mkdir -p crates
        ln -s "$e2e_root/outside" crates/shop
        fixture_git add crates/shop
        fixture_git -c user.name=f -c user.email=f@e commit -q -m escape
        fixture_git rev-parse HEAD > "$e2e_root/escape.sha"
        fixture_git checkout -q -
    )
    CRAP_BASE="$(cat "$e2e_root/escape.sha")" step_in "$e2e_root/escape/crates/shop" "$bin"
    check "e2e: a symlinked base directory that leaves the worktree fails" "1" "$step"
    check "e2e: and nothing outside is removed" "threshold = 1" "$(cat "$e2e_root/outside/.cargo-crap.toml")"

    # A working directory reached through a symlink, and a target directory
    # of the caller's.
    unset_inputs
    fixture "$e2e_root/real" target-dir
    mkdir "$e2e_root/real/.cargo"
    printf '[build]\ntarget-dir = "../tgt"\n' > "$e2e_root/real/.cargo/config.toml"
    ln -s "$e2e_root/real" "$e2e_root/link"
    BASE_TARGET_LOG="$e2e_root/base-target" CRAP_BASE="$(pr "$e2e_root/real")" step_in "$e2e_root/link" "$bin"
    check "e2e: discovers the head target-dir through a symlink" "0/0/0" "$step/$(output status)/$(output regressed)"
    check "e2e: both runs built in that target directory" "yes/no" \
        "$(exists "$e2e_root/tgt/llvm-cov-target")/$(exists "$e2e_root/real/target/llvm-cov-target")"

    base_target="$(cat "$e2e_root/base-target")"
    check "e2e: the base build script ran in the head target directory" "0" \
        "$(inside_dir "$(cd "$base_target" && pwd -P)" "$e2e_root/tgt"; echo $?)"

    # Provider keys reach no build script and no test.
    unset_inputs
    fixture "$e2e_root/keys" key-probe
    mkdir "$e2e_root/probes"
    cat > "$e2e_root/probes/git" <<'SH'
#!/usr/bin/env bash
if [[ $1 == worktree && $2 == add ]]; then
    echo "worktree:${TypeSafe_Api_Key+set}${OpenAI_API_KEY+set}" >> "$KEY_PROBE"
fi
exec "$REAL_GIT" "$@"
SH
    cat > "$e2e_root/probes/score" <<'SH'
#!/usr/bin/env bash
case $1 in
    --help | --version) echo "$1:${TypeSafe_Api_Key+set}${OpenAI_API_KEY+set}" >> "$KEY_PROBE" ;;
esac
exec "$CARGO_CRAP_TEST_BIN" "$@"
SH
    chmod +x "$e2e_root/probes/git" "$e2e_root/probes/score"
    REAL_GIT="$(command -v git)" PATH="$e2e_root/probes:$PATH" KEY_PROBE="$e2e_root/keys.seen" \
        TypeSafe_Api_Key=not-a-key OpenAI_API_KEY=not-a-key CRAP_BASE="$(pr "$e2e_root/keys")" \
        step_in "$e2e_root/keys" "$e2e_root/probes/score"
    for probe in --help --version worktree; do
        check "e2e: $probe sees neither key" "1" "$(grep -c -- "^${probe}:$" "$e2e_root/keys.seen")"
    done
    check "e2e: the key probe ran" "0" "$step"
    check "e2e: the project never saw a key" "0" "$(grep -c '^set$' "$e2e_root/keys.seen")"
    check "e2e: on both commits" "1" "$([ "$(grep -c '^unset$' "$e2e_root/keys.seen")" -ge 4 ] && echo 1)"

    # Links reach a crate whose directory has a space.
    unset_inputs
    fixture "$e2e_root/space" steady "crates/my shop"
    GITHUB_SERVER_URL=https://github.com GITHUB_REPOSITORY=o/r CRAP_HEAD_SHA=abc \
        step_in "$e2e_root/space/crates/my shop" "$bin"
    check "e2e: a link with a space" "1" "$([ "$(grep -c '/blob/abc/crates/my%20shop/' "$(output report)")" -ge 1 ] && echo 1)"

    # A given binary is copied under its own name.
    cp "$bin" "$e2e_root/crap-under-test"
    printf '#!/bin/sh\nexit 3\n' > "$e2e_root/cargo-crap"
    chmod +x "$e2e_root/cargo-crap"
    step_in "$e2e_root/real" "$e2e_root/crap-under-test"
    check "e2e: a renamed binary is used, not its sibling" "0/0" "$step/$(output status)"
    # The changed-function gate (spec 65). A `cargo` in front of the real one
    # counts the coverage runs.
    mkdir "$e2e_root/counting"
    cat > "$e2e_root/counting/cargo" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = llvm-cov ]; then echo run >> "$COVERAGE_RUNS"; fi
PATH="${PATH#*/counting:}" exec cargo "$@"
SH
    chmod +x "$e2e_root/counting/cargo"
    # step_in with fail-changed on, on a pull request. Sets `runs` too.
    changed_step() {
        : > "$e2e_root/runs"
        COVERAGE_RUNS="$e2e_root/runs" PATH="$e2e_root/counting:$PATH" CRAP_FAIL_CHANGED=true \
            CRAP_COMMENT=true CRAP_PR_NUMBER=42 step_in "$1" "${2:-$bin}"
        runs="$(wc -l < "$e2e_root/runs" | tr -d ' ')"
    }
    summary() { cat "$(dirname "$log")/summary"; }
    unset_inputs
    export CRAP_FAIL_REGRESSION=""

    fixture "$e2e_root/small" small-edit
    small="$(pr "$e2e_root/small")"
    CRAP_BASE="$small" changed_step "$e2e_root/small"
    check "e2e changed: a verdict that needs no coverage runs no tests, though legacy scores above the threshold" \
        "0/0/0/skipped/0/true" "$step/$(output status)/$runs/$(output coverage)/$(output changed)/$(output comment)"
    check "e2e changed: and the report and the summary say so" "1/1" \
        "$(grep -c 'No coverage run is needed' "$(output report)")/$(summary | grep -c 'No coverage run is needed')"
    check "e2e changed: and nothing else is counted" "//" "$(output crappy)/$(output regressed)/$(output signal-regressions)"

    fixture "$e2e_root/untested" add-untested
    CRAP_BASE="$(pr "$e2e_root/untested")" changed_step "$e2e_root/untested"
    check "e2e changed: a verdict that depends on coverage runs it once and fails after the report" \
        "0/1/1/ran/1/true" "$step/$(output status)/$runs/$(output coverage)/$(output changed)/$(output comment)"
    # shellcheck disable=SC2016 # the backticks are the report's
    check "e2e changed: and lists the function as failing" "1" "$(grep -c '^| fail | `legacy`' "$(output report)")"

    fixture "$e2e_root/tested" add-tested
    CRAP_BASE="$(pr "$e2e_root/tested")" changed_step "$e2e_root/tested"
    check "e2e changed: a covered change passes after the coverage run" "0/0/1/ran/0" \
        "$step/$(output status)/$runs/$(output coverage)/$(output changed)"

    # A certain failure gets the full report.
    CRAP_BASE="$(pr "$e2e_root/tested")" CRAP_ARGS="--threshold 5" changed_step "$e2e_root/tested"
    check "e2e changed: a function that fails whatever its coverage still gets the coverage run" "0/1/1/ran/1" \
        "$step/$(output status)/$runs/$(output coverage)/$(output changed)"

    # Spec 67: an edit of `legacy` that adds no branch.
    fixture "$e2e_root/legacy" legacy-edit
    legacy="$(pr "$e2e_root/legacy")"
    CRAP_BASE="$legacy" changed_step "$e2e_root/legacy"
    check "e2e changed: an edit of a function above the threshold runs coverage and fails" "0/1/1/ran/1" \
        "$step/$(output status)/$runs/$(output coverage)/$(output changed)"
    echo 'fail-changed-over = false' > "$e2e_root/legacy/.cargo-crap.toml"
    CRAP_BASE="$legacy" changed_step "$e2e_root/legacy"
    check "e2e changed: with fail-changed-over = false an edit that adds no complexity runs no tests and passes" \
        "0/0/0/skipped/0" "$step/$(output status)/$runs/$(output coverage)/$(output changed)"
    (cd "$e2e_root/legacy" && cargo llvm-cov --lcov --output-path given.info > /dev/null 2>&1)
    CRAP_BASE="$legacy" CRAP_LCOV=given.info changed_step "$e2e_root/legacy"
    # shellcheck disable=SC2016 # the backticks are the report's
    check "e2e changed: and with coverage given the function is over, which does not count" "0/0/given/0/1" \
        "$step/$(output status)/$(output coverage)/$(output changed)/$(grep -c '^| over | `legacy`' "$(output report)")"

    # A checkout of one commit, as actions/checkout makes it. The base has
    # moved on from the merge base, so both sides need their history.
    fixture "$e2e_root/origin" small-edit
    (
        cd "$e2e_root/origin" || exit 1
        fixture_git branch feature
        fixture_git checkout -q -b target HEAD~1
        fixture_git -c user.name=f -c user.email=f@e commit -q --allow-empty -m "target moves on"
        fixture_git clone -q --depth 1 --branch feature "file://$e2e_root/origin" "$e2e_root/shallow"
        cd "$e2e_root/shallow" || exit 1
        echo "// staged" >> src/lib.rs
        fixture_git add src/lib.rs
        echo "// unstaged" >> src/lib.rs
    )
    CRAP_BASE="$(fixture_git -C "$e2e_root/origin" rev-parse target)" changed_step "$e2e_root/shallow"
    check "e2e changed: a checkout of one commit is enough" "0/0/0/skipped" \
        "$step/$(output status)/$runs/$(output coverage)"
    check "e2e changed: and compares with the merge base" "1" \
        "$(grep -c "merge base $(fixture_git -C "$e2e_root/origin" rev-parse feature~1 | cut -c1-12)" "$(output report)")"
    check "e2e changed: and keeps the branch, the index and the edits" "feature/1/// unstaged" \
        "$(fixture_git -C "$e2e_root/shallow" symbolic-ref --short HEAD)/$(fixture_git -C "$e2e_root/shallow" diff --cached | grep -c '^+// staged')/$(tail -n 1 "$e2e_root/shallow/src/lib.rs")"
    fixture_git clone -q --depth 1 --branch feature "file://$e2e_root/origin" "$e2e_root/shallow-branch"
    CRAP_BASE=target changed_step "$e2e_root/shallow-branch"
    check "e2e changed: and so is a base given as a branch of origin" "0/skipped" "$step/$(output coverage)"

    CRAP_BASE=no-such-branch changed_step "$e2e_root/shallow"
    check "e2e changed: a base that cannot be found fails before any coverage run, naming it" "1/0/1" \
        "$step/$runs/$(grep -c '::error::.*no-such-branch' "$log")"
    orphan="$(fixture_git -C "$e2e_root/small" -c user.name=f -c user.email=f@e commit-tree -m orphan "$small^{tree}")"
    CRAP_BASE="$orphan" changed_step "$e2e_root/small"
    check "e2e changed: and so does one without a merge base" "1/0/1" \
        "$step/$runs/$(grep -c "::error::.*$orphan" "$log")"

    fixture "$e2e_root/uncover" uncover
    CRAP_BASE="$(pr "$e2e_root/uncover")" CRAP_FAIL_REGRESSION=true changed_step "$e2e_root/uncover"
    check "e2e changed: asking for both gates scores the base commit, and the untouched legacy fails only the regression gate" "0/1/2/ran/1/0" \
        "$step/$(output status)/$runs/$(output coverage)/$(output regressed)/$(output changed)"
    CRAP_BASE="$(pr "$e2e_root/uncover")" CRAP_ARGS="--fail-regression" changed_step "$e2e_root/uncover"
    check "e2e changed: and so does --fail-regression in args" "1/2" "$(output status)/$runs"

    CRAP_BASE="$small" CRAP_FAIL_ABOVE=true changed_step "$e2e_root/small"
    check "e2e changed: fail-above keeps the coverage run" "0/1/1/ran" "$step/$(output status)/$runs/$(output coverage)"
    echo 'fail-above = true' > "$e2e_root/small/.cargo-crap.toml"
    CRAP_BASE="$small" changed_step "$e2e_root/small"
    check "e2e changed: and so does fail-above in the config" "0/1/1/ran" "$step/$(output status)/$runs/$(output coverage)"
    rm "$e2e_root/small/.cargo-crap.toml"

    (cd "$e2e_root/untested" && fixture_git status --short > /dev/null && cargo llvm-cov --lcov --output-path given.info > /dev/null 2>&1)
    CRAP_BASE="$(pr "$e2e_root/untested")" CRAP_LCOV=given.info changed_step "$e2e_root/untested"
    check "e2e changed: a given LCOV file gates without a baseline and runs no tests" "0/1/0/given/1" \
        "$step/$(output status)/$runs/$(output coverage)/$(output changed)"

    CRAP_BASE="" changed_step "$e2e_root/untested"
    check "e2e changed: a push without a base has nothing to compare with" "0/0/1/ran//1" \
        "$step/$(output status)/$runs/$(output coverage)/$(output changed)/$(grep -c '::notice::fail-changed has no effect' "$log")"

    cat > "$e2e_root/old-release" <<'SH'
#!/usr/bin/env bash
case $1 in
    --help) echo "--all-rows --no-cache" ;;
    --version) echo "cargo-crap 0.11.0" ;;
    *) exit 3 ;;
esac
SH
    CRAP_BASE="$small" changed_step "$e2e_root/small" "$e2e_root/old-release"
    check "e2e changed: a release without the gate is refused before any coverage run" "1/0/1" \
        "$step/$runs/$(grep -c '::error::cargo-crap 0.11.0 .*fail-changed' "$log")"

    for word in "--base main" --fail-changed --coverage-plan; do
        CRAP_BASE="$small" CRAP_ARGS="$word" changed_step "$e2e_root/small"
        check "e2e changed: ${word%% *} in args is refused before any coverage run" "1/0/1" \
            "$step/$runs/$(grep -c "args: ${word%% *} is set by the Action: use the" "$log")"
    done

    CRAP_BASE="$small" step_in "$e2e_root/small" "$bin"
    check "e2e changed: without the input nothing changes" "0/0/ran/0/" \
        "$step/$(output status)/$(output coverage)/$(output regressed)/$(output changed)"
    CRAP_BASE="$(pr "$e2e_root/uncover")" step_in "$e2e_root/uncover" "$bin"
    check "e2e changed: and the regression gate is on by default" "0/1" "$step/$(output status)"
fi

if [ "$failures" -gt 0 ]; then
    echo "$failures failed"
    exit 1
fi
echo "all passed"
