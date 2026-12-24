# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]


## [0.13.0] - 2026-12-24

Test code no longer gets a score, wherever it lives. A test helper in a file of
its own used to be scored like production code. This changes the report of a
project that has such code, and `--include-tests` scores all of it. The
changed-function gate can also spare old code: with `fail-changed-over = false`
an edited function fails only when its complexity rose. The GitHub Action
installs this version by default, so workflows on `minikin/cargo-crap@v1` get
the change with the release. The release uses `cargo-crap-core` 0.4.1, which
behaves as 0.4.0 does.

### Added

- `--include-tests`, or `include-tests = true` in `.cargo-crap.toml`, scores
  test code like any other source, the files under `tests/**` included. Such a
  run does not use the analysis cache
  ([#224](https://github.com/minikin/cargo-crap/pull/224)).
- `fail-changed-over = false` in `.cargo-crap.toml` makes `--fail-changed` fail
  an edited function above the threshold only when its complexity rose. An
  edited function whose complexity did not rise is listed with the new verdict
  `over` and does not fail the run. New functions follow the same rule as
  before, and `--coverage-plan` applies the setting too. The default is `true`,
  which keeps the gate as it was, and there is no flag. See
  [Sparing old code](docs/guides/changed-gate.md#sparing-old-code)
  ([#228](https://github.com/minikin/cargo-crap/pull/228)).
- With that key set to `false`, the `changed` object and the coverage plan in
  JSON have `fail_changed_over`, and `changed` also has `counts.over` and each
  entry's `change` and `base_cyclomatic`. `schemas/changed-v1.json` and
  `schemas/coverage-plan-v1.json` describe them as optional.
- `complexity::TestCode`, `complexity::analyze_source_with` and
  `ExcludeMatcher::with_test_code` give library callers the choice of scoring
  test code.

### Changed

- **Breaking.** Code that only tests compile gets no score by default, and
  `--duplicates` does not compare it. Functions that 0.12.0 scored leave the
  report:
  - every function in a file that only `#[cfg(test)] mod name;` declarations
    lead to, and in the modules below it. Only the declarations under the
    analyzed root are read,
  - a single function, method, `impl`, trait, constant or static under
    `#[cfg(test)]`,
  - a function with an attribute whose path ends in `test`, such as
    `#[tokio::test]`.

  A file that production code can also reach keeps its scores. See
  [What gets a score](docs/reference/complexity.md)
  ([#224](https://github.com/minikin/cargo-crap/pull/224)).

  To upgrade, record a new `--baseline`. Against a 0.12.0 baseline the
  functions that left are listed as removed, which does not fail
  `--fail-regression`. To keep scoring test code, pass `--include-tests`. That
  takes in more than 0.12.0 did: `#[test]` functions, inline `#[cfg(test)]`
  modules and `tests/**` as well.
- **Breaking library API.** `complexity::analyze_source`, the tree walks and
  `duplicates::extract` leave the same code out. `config::Config` has two new
  fields, `include_tests` and `fail_changed_over`.
- **Breaking library API.** `changed::judge` and `changed::base_complexities`
  take one more argument each: the base complexities, if the caller compares
  them, and a new `changed::BaseScope`.
  `changed::Verdict` has a new variant, `Over`, and `plan::Rules`,
  `changed::Counts` and `changed::Entry` have new fields.
- The JSON coverage plan lists a function that was test code or excluded at the
  merge base as `new`, not `edited`. The decision and the exit code stay the
  same ([#228](https://github.com/minikin/cargo-crap/pull/228)).

## [0.12.0] - 2026-12-22

A pull request can now be gated on the functions it edits, with `--base` and
`--fail-changed`, and no stored baseline. `--coverage-plan` tells beforehand
whether a coverage run can change that verdict. In the GitHub Action,
`fail-changed: true` does both, and skips the tests under coverage when they
cannot matter. The release uses `cargo-crap-core` 0.4.0.

### Added

- `--base <REV>` compares the working tree with the merge base of `REV` and
  `HEAD` and reports the functions whose own lines changed. `--fail-changed`,
  or `fail-changed = true` in the config, exits 1 when one of them scores
  above `--threshold`. No stored baseline is needed. The JSON envelopes gain
  an optional `changed` object, described by `schemas/changed-v1.json`. See
  the [changed-function gate](docs/guides/changed-gate.md)
  ([#205](https://github.com/minikin/cargo-crap/issues/205)).
- `--coverage-plan` with `--base` reports whether a coverage run can change
  the verdict of `--fail-changed`, from complexity alone. It exits 0 only when
  every touched function passes whatever its coverage, so a script can skip
  the instrumented test run. `--format json` follows
  `schemas/coverage-plan-v1.json`. Its entries also say whether a function is
  `new` or `edited` and give its complexity at the merge base.
- The GitHub Action takes `fail-changed: true`, which gates the functions a
  pull request edits. It runs the tests at most once, and not at all when
  coverage cannot change a passing verdict. It takes the place of the
  regression gate unless `fail-regression: true` is set too. New outputs:
  `changed` and `coverage`. See
  [the guide](docs/guides/github-action.md#gating-only-the-changed-functions).
- `--agent-guide` prints the
  [guide for coding agents](docs/agent-guide.md) that matches the installed
  version. The README has a prompt that points an agent at it.
- `complexity::walk_tree` returns the walked and unparsable files with the
  functions, and `merge::score_functions` returns one scored slot per input
  function, in input order.

### Fixed

- The GitHub Action installs on Windows runner images without `unzip`. It
  fell back to Git Bash's GNU `tar`, which cannot read a zip, and now uses
  the `tar` Windows ships.

### Security

- `serde_json` is 1.0.157, which fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650
  and RUSTSEC-2026-0659.

## [0.11.0] - 2026-12-05

Functions whose spans contain no LCOV `DA` records, such as `#[cfg]`-disabled
code or `#[coverage(off)]` functions, now follow `--missing` instead of
reporting `100.0%` coverage. `FileCoverage::coverage_in_span` returns
`Option<f64>` in `cargo-crap-core` 0.3.0, and LCOV parsing saturates repeated
hit counts at `u64::MAX`. CLI and effective config validation now reject
non-finite numeric settings, the Markdown and PR-comment renderers escape pipes,
backticks, and newlines, and `SourceLinks` percent-encodes reserved commit-ref
characters.

### Added

- `duplicates::triage::run_with` takes a prebuilt `SharedLines` index, and
  `duplicates::extract::function_spans` returns each function's lines and
  columns. `triage::run` keeps its two-argument form and builds the index
  from the files the pairs reference.

### Changed

- **Breaking library API.** `FileCoverage::coverage_in_span` now returns
  `Option<f64>` (`None` when no `DA` records fall inside the span, or when
  `start > end` or `start > u32::MAX`). Both `coverage_in_span` and
  `uncovered_ranges_in_span` clamp oversized `end` bounds to `u32::MAX`. Bumped
  `cargo-crap-core` to `0.3.0`.
- Reports written to stdout are buffered, as `--output` already was, so a
  pretty JSON report no longer costs one write per line. A 533 KB report
  redirected to a file went from 77.5 ms to 11.4 ms.
  `--print-signal-regressions` now ends its count with a newline and flushes
  it, so a closed stdout exits 2 instead of losing the count.
- `--duplicates` skips a pair whose size ratio is below `--dup-threshold`
  before intersecting the two fingerprint sets, since the similarity cannot
  exceed that ratio. The pairs reported are unchanged.

### Fixed

- Functions with no LCOV `DA` records in their span (`#[cfg]`-disabled targets
  or features, `#[coverage(off)]`, or spans skipped by the coverage tool) now
  have missing coverage and follow `--missing`, even when their file matches an
  LCOV `SF` record. Previously they reported `100.0%` coverage (spec 62,
  [#173](https://github.com/minikin/cargo-crap/issues/173)). Under the default
  `--missing pessimistic` policy, complex uninstrumented functions now score
  `CC² + CC` and can trip `--fail-above` unless omitted with `--missing skip`
  or covered by a merged multi-target LCOV report. Against a baseline recorded
  before this fix, such functions report `Regressed` when the rise exceeds
  `--epsilon`, or appear in `removed` under `--missing skip`, until the
  baseline is refreshed.
- `parse_lcov` and `parse_lcov_with` now saturate repeated `DA` hit counts at
  `u64::MAX` instead of panicking in debug builds or wrapping a covered line to
  zero in release builds, matching `FileCoverage::merge_from`.
- Reject non-finite (`NaN`, `inf`, `-inf`) CLI flags (`--threshold`, `--min`,
  `--epsilon`, `--dup-threshold`) and effective config values (`threshold`,
  `min`, `epsilon`) instead of letting `NaN` or `inf` disable `--fail-above`
  and `--fail-regression` gates. Direct callers of the `github` renderer also
  skip annotations when given a `NaN` threshold.
- Escape pipes, backticks, and newlines in Markdown and PR-comment table cells,
  percent-encode reserved characters in `SourceLinks` commit refs, and avoid
  panicking on caller-built `DeltaEntry` rows with `delta: None`.
- The complexity pass and duplicate detection now skip an inline module gated
  by a `test` term inside `all(...)`, nested to any depth, as in
  `#[cfg(all(test, feature = "integration"))]`, and a file whose inner
  attribute requires `test` the same way, such as
  `#![cfg(all(test, feature = "integration"))]`. The gate may use a trailing
  comma or raw identifiers (`r#test`). Previously such code was scored as
  production code, and its functions read as uncovered when coverage ran
  without the extra condition enabled. `#[cfg(test)]` on a single function or
  `impl` is still scored, and so is the file behind an out-of-line
  `#[cfg(test)] mod name;` declaration.
- `--duplicates` triage no longer reuses one cached verdict for different
  pairs whose functions share lines with other functions. A function's
  source is sent as whole lines, so pairs `(a, b)` and `(x, y)` defined on
  the same lines of two files sent identical excerpts and got one cache key,
  though the requests named different functions. When either side shares a
  line with another function in its file, the key now also covers both
  names and the columns where each function starts and ends in its excerpt.
  Pairs that still match in all of these send the model the same code and
  share a verdict. Every other key is unchanged, so existing cached verdicts
  stay valid (spec 30,
  [#180](https://github.com/minikin/cargo-crap/issues/180)).

## [0.10.0] - 2026-11-25

With structural signals enabled, `cargo crap --baseline` reports where
nesting or other gated signals increased, even when the CRAP score stayed
the same. Use `--all-rows` to save a baseline that includes every function
regardless of display limits. The GitHub Action scores the base commit in
a separate worktree and reports the number of signal regressions.
`cargo-crap-core` 0.2.0 now provides the scoring and reporting code that
cargo-crap shares with the JavaScript and TypeScript analyzer, `crapts`.

### Added

- `crapts --duplicates` finds matching JavaScript and TypeScript functions
  without a coverage file. A saved JSON baseline identifies new and grown
  groups. Release binaries and the npm launcher include TypeSafe and OpenAI
  triage with cached verdicts and a per-run request budget.
- Enable structural signals in `.crapts.toml` to compare JS and TS functions
  against a saved baseline.
- `cargo_crap_core::run::PreparedReport` lets a front end render several
  layouts with the same selection, comparison and gate verdict. Sections can
  implement `Section::write_pr_comment` to fit a row limit.
- Added `crapts::coverage::Coverage::unit(&self) -> CoverageUnit` (additive,
  non-breaking) so callers can inspect the measured coverage unit before
  source parsing and attribution. `--baseline` is now active in the `crapts`
  CLI.
- Added original-string path matching, UTF-16-ordered stray-file examples and
  strict LCOV reading to cargo-crap-core and its cargo-crap re-exports. The
  crapts library now reads Istanbul and LCOV reports and returns scored rows,
  observation counts and diagnostics. The new required `crapts::Row::is_arrow`
  field identifies arrow functions. Set it in row literals and add it or `..` to
  exhaustive patterns.
- The language-neutral modules live in the new `cargo-crap-core` 0.2.0
  library, with their existing public items: `score`, `entry`, `paths`,
  `coverage`, `signals::{model, config}`,
  `duplicates::{model, compare, group, novelty, verdict}`, `delta`,
  `report`, `filter`, `gate`, `run` and `policy`. A front end that already
  has scored rows can render a report and get a gate verdict without
  linking `syn` (spec 49). cargo-crap re-exports `score`, `entry`, `paths`,
  `coverage`, `delta`, `report`, `filter`, `gate`, `run` and `policy` from
  its crate root, `signals::{model, config}` and the core's signal names
  (`Limits`, `Measured`, `Signal`, `SignalSettings`, `Signals`, `Spans`)
  beside `signals::compute`, and the five duplicate modules beside `duplicates::{extract, fingerprint,
  normalize, scan, triage}`. Every existing `cargo_crap::` path still
  resolves to the same type, so a row, tool or policy value passes between
  the two crates' APIs without conversion. No item's visibility was
  widened. The release workflow publishes `cargo-crap-core` before
  cargo-crap, which depends on that exact version.
- Library callers can use `run::run` to write and flush a report and
  receive its `gate::GateOutcome`. The `filter` module selects report
  rows, and `policy` lets each tool choose its summary formats and
  which rows count toward the threshold gate. Use `Population::All` to
  count every eligible row, including rows hidden by the display limits.
  Cargo-crap uses `Population::Shown` to count the displayed rows.
- Structural maintainability signals (spec 43), opt-in with
  `[signals] enabled = true`. Each function gets `nesting`, `lines`,
  `bumps`, `bool_ops`, `stubs` and `panics`, measured in the same pass
  as cyclomatic complexity; CRAP scores do not change. With
  `--baseline`, a rise in a gated signal (`nesting`, `bumps`,
  `bool_ops`, `stubs` by default; `[signals] gate` changes the set)
  fails `--fail-regression`, a new function fails on any gated stub or
  panic site and on any `[signals.limits]` ceiling it exceeds, and each
  finding carries a reason: old and new value, line spans and a
  suggested action. Reasons appear in the JSON delta (`reasons`,
  `baseline_signals`), a "Harder to maintain" section in the human,
  markdown and PR-comment output, and GitHub annotations. A baseline
  recorded without signals warns and compares none. The repository's
  own gate now runs with signals on. The complexity cache moves to
  format 2, so the first run after upgrading re-analyses every file.
- `--all-rows` clears `--top` and `--min`, from the flags and from
  `.cargo-crap.toml`, for a JSON baseline that has to hold every function.
- The GitHub Action's `signal-regressions` output counts the gated
  structural signals that rose over every function. It is empty when
  either side was measured without `[signals]`.

### Changed

- **Breaking library API.** Construct `QuestionSet` with `QuestionSet::new`.
  Its fields are private. Providers can read the questions through `kind()`,
  `worth()` and `divergence()`.
- **Breaking library API.** `CoverageKind` is now `#[non_exhaustive]` and
  includes `Unmeasured`. Add a wildcard arm to downstream matches.
- **Breaking library API.** Set `RenderExtras::duplicate_context`,
  `RenderExtras::duplicate_row_limit` and `RenderOptions::duplicate_row_limit`
  to `None` in full literals to keep the default rendering.
- **Breaking crapts library API.** Supply `crapts::Row::excerpt_regions` in
  row literals and `duplicates` in `crapts::config::Config` literals.
  Printed settings now include `settings.duplicates`. The `crapts::duplicates`
  module exposes the structural scan.
- **Breaking (crapts library):** `crapts::Row` gains `fingerprint: crapts::fingerprint::Fingerprint`.
  Set it in row literals or use `..` in exhaustive patterns. crapts JSON rows
  now carry `fingerprint`, and `crapts --base <rev>` with `--fail-changed`
  gates the functions a change adds or edits. `cargo-crap-core` adds the
  `git` module. cargo-crap output is unchanged.
- crapts PR comments now fit GitHub's limit of 65,536 UTF-16 code units. A
  longer body is written with the core report in its summary form, then with
  fewer duplicate rows and then fewer changed rows. If the smallest body
  exceeds the limit, the command exits 2 before opening the output.
- `crapts::Row::measured` holds the six signal counts and their source ranges.
  Set it in row literals and add it or `..` to exhaustive patterns.
- Set `Policy::signal_slice_hint` to the text shown when display limits hide
  a gated signal, or to `None` to omit the hint.
- **Breaking library API.** Core `Policy` literals gain `notice_spacing`.
  Set it to `NoticeSpacing::Separated` to keep the blank line between a
  Markdown or pr-comment marker and the notices after it. crapts uses
  `NoticeSpacing::Adjacent`, which puts the first notice on line 2.
- **Breaking library API.** Core `Policy` literals gain `signal_detail_hint`.
  Set it to `Some("run without --summary for the reasons")` to keep the
  cargo-crap hint, or `None` to omit it. In full `Settings` and `RenderOptions`
  literals set `pr_comment_marker: None` and `repo_prefix: None` for the
  previous behavior. `RenderOptions::new` already supplies these defaults.
  Core adds `config::find_upwards` and `AllowSet::compile_with_bases`.
  Existing `AllowSet::compile` calls continue to work. In the crapts library,
  supply each discovery exclusion's pattern, origin and base directory.
  Cargo-crap CLI behavior is unchanged.

- **BREAKING (library API):** `run::run` takes a sections slice between the
  prepared baseline and extras. Cargo-crap callers pass `&[]`. Add
  `coverage_kind: None` and `notices: &[]` to existing `Analysis` literals
  and `fail_sections: false` to `Settings`. `GateOutcome.section_failures`
  reports the supplied sections' failure count, including when gating is off.
  The cargo-crap baseline loaders now reject a top-level `name_scheme`. To
  load a crapts report with its measured coverage unit, use
  `delta::load_crapts_baseline` followed by `BaselineFilter::prepare_crapts`.

- **BREAKING (library API):** A `report::Tool` literal must supply its
  report and gate policy. Add `policy: cargo_crap::tool::CARGO_CRAP_POLICY`
  to retain cargo-crap's behavior (spec 47).

- **BREAKING (library API):** reports take their branding from a
  `report::Tool` value: its name, version, URLs, PR-comment marker and
  baseline hint (spec 46). cargo-crap's own value is
  `cargo_crap::tool::CARGO_CRAP`. `RenderOptions` gains `tool` and has no
  `Default`: build it with `RenderOptions::new(&CARGO_CRAP)`.
  `delta::load_baseline` and `delta::load_baseline_with_weight` take the
  `Tool` as a second argument. `report::SCHEMA_VERSION`,
  `report::REPORT_SCHEMA_URL` and `report::DELTA_SCHEMA_URL` are gone: read
  `CARGO_CRAP.version` and `CARGO_CRAP.schemas`. The CLI and its output do
  not change.
  `merge::CrapEntry` gains an optional `fingerprint` and implements
  `Default`. Add `fingerprint: None` to exhaustive literals or end them
  with `..Default::default()`. Name the field in exhaustive patterns or
  end them with `..`. `coverage::FileCoverage` implements `PartialEq` and
  `Eq` so callers can compare per-file hit maps.

### Fixed

- The cargo-crap and crapts Markdown and PR-comment headlines count gated
  structural regressions across all eligible functions. When `--top` or
  `--min` hides a reason, the report gives the command to see it.
- A crapts delta whose magnitude is too large to round to six decimals keeps
  its value instead of serializing as `null`, so the report still matches
  `delta-v1.json` and reloads as a baseline.
- A delta run with `--duplicates` pairs a function with its baseline
  record when the two runs see the file under different roots: an
  absolute baseline from another checkout, `./src/a.rs` against
  `/app/src/a.rs`, or another `--path` spelling. Same-named functions,
  such as two copies of `dup`, used to be reported as new duplicates;
  now a function pairs with the same-named one whose file shares the
  longest path suffix, as the CRAP delta already did (spec 21). This
  narrows the 0.9.0 migration note: an absolute baseline from another
  checkout no longer needs re-recording for the duplicate comparison,
  only for the baseline exclude filter and `-p` scoping, which still
  expect one root (spec 42).
- The GitHub Action records every function on the base commit, so a `top`
  or `min` in `.cargo-crap.toml` or `args` can no longer turn a regression
  into a new function and pass the gate. A `version` without `--all-rows`
  fails the step when the config sets either (checked with Python 3.11+
  `tomllib`), and an inherited config above the Git root fails with a
  prompt to pass `baseline`.
- The GitHub Action scores the base commit in a worktree of its own and
  never changes the checkout: the branch, the index and untracked files
  stay as the job left them.
- A gate set in `.cargo-crap.toml` or in `args` no longer stops the GitHub
  Action before the summary, the outputs and the comment. `--fail-above`
  in `args` beside `fail-above: true` no longer fails as a repeated flag.
- The GitHub Action refuses the flags it sets itself in `args`, keeps
  `--summary` and `--show-unchanged` to the report, so `crappy` is counted
  with `--summary`, and refuses a multi-line `comment-marker` or one with
  surrounding spaces.
- The GitHub Action updates only a comment the token's own account wrote,
  fails delivery on HTTP 401 (matching `crapts`), fits the comment to
  GitHub's limit, and warns on a 422. A custom marker replaces the default
  one instead of adding a second marker line.
- `cargo-crap` adds hidden `--print-signal-regressions` so the Rust GitHub
  Action exports the post-filter signal regression count across all
  eligible rows without altering JSON report snapshots.
- The GitHub Action unsets provider keys for coverage runs, the project's
  build scripts and tests, and every cargo-crap run but the report.
- The GitHub Action copies `binary` under the name `cargo-crap`, so a
  renamed binary runs and a sibling named `cargo-crap` does not, and
  percent-encodes the working directory in source links.
- A cargo-crap release candidate is a GitHub prerelease and never becomes
  the latest release. The tag check also compares `action.yml`'s default
  version with the tag.


## [0.9.0] - 2026-10-17

In a Cargo workspace, `exclude` globs now also match paths relative to the
workspace root, so `exclude = ["agent/**"]` in a root `.cargo-crap.toml`
drops a whole member, and a command-line `--exclude` that matches no file
says so instead of silently doing nothing. Reports in `--workspace` and
`-p` mode write paths relative to the workspace root in every format
rather than the runner's absolute checkout path. JSON and SARIF paths
change form, so consumers that parse them, and library consumers of
`RenderOptions` and `complexity::analyze_tree_cached`, need to read
Changed and the migration note below.

### Added

- An `--exclude` glob that excludes no file prints a warning naming the
  base globs are matched against. Config `exclude` globs and the default
  exclusions never warn, and the exit code does not change (spec 40).

### Changed

- In `--workspace` and `-p` mode, `exclude` and `--exclude` globs also
  match a file's path below the workspace root, so `exclude = ["agent/**"]`
  in a root `.cargo-crap.toml` drops that member. Member-relative globs
  such as `src/generated/**` work as before, and the default exclusions
  still match below each member only. The duplicate scan and the baseline
  filter follow the same rule (spec 40).
- In `--workspace` and `-p` mode, reports write paths relative to the
  workspace root instead of absolute: the human table, markdown, the PR
  comment, both duplicate sections, JSON (`file`, `previous_file`,
  `duplicates[].first_file` / `second_file`, duplicate group members and
  the analyzed-file examples under `diagnostics`) and SARIF `uri`. A
  member outside the workspace root keeps its absolute path, single-path
  mode is unchanged, and link URLs and GitHub annotations are as before.
  A workspace-mode `--baseline` reads relative paths against the
  workspace root, so a baseline compares cleanly across checkouts, and an
  absolute baseline from an earlier version still compares cleanly in the
  checkout that recorded it (spec 41).
- **BREAKING (library API):** `RenderOptions` gains `workspace_root`, and
  `SourceLinks::with_workspace_root` is new (spec 41).
- **BREAKING (library API):** `complexity::analyze_tree_cached` takes a
  `complexity::ExcludeMatcher` and returns `CachedAnalysis` directly.
  `ExcludeMatcher`, `Exclusion`, `complexity::rust_files_matching`,
  `complexity::analyze_tree_matching` and `duplicates::scan::scan_matching`
  are new; the `&[S]` entry points are unchanged (spec 40).

### Migrating from 0.8.x

- An absolute baseline recorded by 0.8.x still compares cleanly only in
  the checkout that recorded it. To compare across checkouts (CI against a
  developer machine, or two worktrees), re-record the baseline with 0.9.0:
  its paths are relative to the workspace root and resolve anywhere.
- Absolute paths in `exclude` / `--exclude` globs are not supported. Write
  them relative to the workspace root (`agent/**`) or to each member
  (`src/generated/**`); a command-line glob that matches nothing now warns.
- Tools that read `file` (or `uri`) from workspace-mode JSON or SARIF as an
  absolute path must join it to the workspace root first. Single-path runs
  are unchanged.

### Internal

- A colour test switched the process-wide colour flag while the human
  width property ran beside it under `cargo test`, failing it at random.
  Tests now switch colour on their own thread only.


## [0.8.0] - 2026-10-14

`--duplicates` reports functions that all resemble each other as one
group instead of every pair between them, and triage asks one request per
group: thirty copies of one function are one candidate and one paid
request, not 435. On a delta run the PR comment lists only the duplicates
the change made, and `max-requests` caps the paid requests one run may
send. A GitHub Action, `uses: minikin/cargo-crap@v1`, scores a crate,
compares a pull request with its base, comments and gates in one step. The
PR comment keeps the file name in a location when every row is in one
file. Library consumers of `RenderOptions`, `duplicates::triage::run` and
`report::json::Envelope` need changes (see Changed).

### Added

- A GitHub Action, `uses: minikin/cargo-crap@v1`: it installs a released
  cargo-crap, runs the tests under `cargo llvm-cov` and scores the crate.
  On a pull request it scores the base commit in the same job, posts or
  updates the sticky comment and fails on a regression. A fork's pull
  request gets the report in the job summary instead. Each downloaded
  archive is checked against the release's `SHA256SUMS`, which every
  release now carries. Linux, macOS and Windows runners. See
  [GitHub Action](docs/guides/github-action.md)
  (spec 39).
- `[duplicates.triage] max-requests` caps the candidates one run asks the
  model about. Cached verdicts are free, the budget goes to the most
  similar candidates first, and the rest print untriaged, with one
  warning, a line under the human, markdown and pr-comment output, and an
  `untriaged_groups` count in JSON. `max-requests = 0`
  asks nothing and needs no API key. Without `max-requests` there is no
  limit. See
  [Capping the requests](docs/guides/triage.md#capping-the-requests)
  (spec 38).
- A delta run with `--duplicates`, against a baseline recorded with
  `--duplicates`, shows only the duplicate candidates the change made in
  markdown and the PR comment: new ones, and groups that gained members,
  each saying what it grew from. A line counts the unchanged candidates
  and the resolved ones when there are any, and a PR comment with nothing
  new and nothing resolved has no duplicate section. Delta JSON keeps every group and labels it with
  `status` (`new`, `grown`, `unchanged`) and `grown_from`. A baseline
  recorded without `--duplicates` shows every candidate, as before, with
  one warning. See
  [On a delta run](docs/reference/output-formats.md#on-a-delta-run)
  (spec 37).
- `--format json` carries `duplicate_groups` beside `duplicates` on
  `--duplicates` runs: one entry per candidate, groups of two included,
  each with its members, its weakest score and, with triage on, its
  verdict. The duplicate definitions both schemas share moved to
  `schemas/duplicates-v1.json`. To validate offline, register it under
  its published URL. See [JSON output schema](docs/reference/json.md)
  (spec 36).

### Changed

- `--duplicates` reports functions that all resemble each other as one
  group instead of every pair between them: thirty copies of one function
  print one candidate, not 435. The human section prints
  `DUPLICATE GROUP of N, score=S` and the members, and markdown and the PR
  comment give a group one row naming its first five members. The
  heading, the summary line and the PR comment's 25-row cap count
  candidates. A group of two prints exactly as a pair did, so a project
  with only pairs sees no change outside JSON. See
  [Finding duplicates](docs/guides/duplicates.md) (spec 36).
- Triage asks one request per group, about its most similar pair, and the
  verdict prints once under the group. In JSON each of the group's pairs
  carries that verdict (spec 36).
- **BREAKING (library API):** `RenderOptions` gains `groups`, and
  `RenderOptions::triage` holds one assessment per group when it is set.
  `duplicates::group` (`DuplicateGroup`, `group_pairs`, `pair_groups`),
  `RenderOptions::duplicate_groups`, `RenderOptions::pair_triage` and
  `report::duplicates::render_grouped` are new.
- On a delta run against a baseline recorded with `--duplicates`, triage
  asks only about the new and grown candidates, so an unchanged candidate
  is not paid for on every pull request (spec 37).
- A triaged markdown or pr-comment table gives a candidate without a
  verdict empty verdict cells instead of dropping every verdict (spec 37).
- `delta-v2.json` accepts `status` and `grown_from` on a duplicate group,
  through the new `DeltaDuplicateGroup` definition in
  `duplicates-v1.json`. A validator holding an older copy of the schema
  rejects them.
- **BREAKING (library API):** `RenderOptions::triage` holds one
  `Option<Assessment>` per group, `None` for a group triage was not asked
  about, `duplicates::render_grouped` takes the same, and
  `RenderOptions::pair_triage` returns one per pair. `RenderOptions`
  gains `novelty` and `delta::Baseline` gains `duplicate_groups`.
  `duplicates::novelty` (`compare`, `Comparison`, `Novelty`) is new.
- **BREAKING (library API):** `duplicates::triage::run` returns `Triaged`,
  one optional verdict per pair and the number the budget skipped.
  `config::TriageConfig` and `triage::Settings` gain `max_requests`,
  `RenderOptions` gains `untriaged`, `report::json::Envelope` gains
  `untriaged_groups`, and `duplicates::triage::budget` (`plan`, `Plan`,
  `warning`) is new (spec 38).
- `report-v1.json` and `delta-v2.json` accept `untriaged_groups`. A
  validator holding an older copy of either schema rejects it.

### Fixed

- `--format pr-comment` showed a location as `` `:68` ``, without the file
  name, when every row of a table was in the same file. The common prefix
  stripped from locations now stops at the files' directory.


## [0.7.0] - 2026-10-12

Duplicate triage can ask OpenAI as well as TypeSafe (spec 32), and its
pairs and verdicts now reach pull requests: `--format markdown` and
`--format pr-comment` carry them with `--duplicates` (spec 35). An analysis
cache, on by default, re-parses only the files that changed (spec 10). The
human tables fit the terminal and list only the top 10 functions below the
threshold. Trait default methods are now scored and compared for
duplicates, so existing crates can see new rows. Library consumers of
`RenderOptions`, `report::render_summary` or `duplicates::triage` need
changes (see Changed).

### Added

- `--duplicates` works with `--format markdown` and `--format pr-comment`.
  Both end with a table of the duplicate pairs: both names, their
  locations relative to the working directory, and the similarity, with
  the names linked to their source under `--repo-url` and `--commit-ref`.
  When triage answered for every pair, a summary line counts the pairs per
  level, each row gains a marker (🔴 should-be-one, 🟡 worthwhile, 🔵
  optional, ⚪ leave-it), the verdict, a confidence bar and the divergence
  risk (⚠️ from 0.5 up), and a line under the table names the provider
  and model. The PR comment lists at most 25 pairs. `github`, `sarif` and `shields` still warn that
  `--duplicates` has no effect. See
  [Duplicates in markdown and pr-comment](docs/reference/output-formats.md#duplicates-in-markdown-and-pr-comment)
  (spec 35).
- Duplicate triage can ask the OpenAI Decisions API as well as TypeSafe.
  `provider = "openai"` in `[duplicates.triage]` reads `OPENAI_API_KEY`
  and `OPENAI_BASE_URL` (which includes `/v1`, as for OpenAI's SDKs) and
  defaults the model to `gpt-6-luna`. TypeSafe stays the default, and its
  requests, warnings and cached verdicts are unchanged. An unknown provider
  is a configuration error before any analysis, a question the model
  declines fails the run's triage like any other API failure, and verdicts
  are cached per provider, so switching never reuses the other's. See
  [Triaging duplicates](docs/guides/triage.md#choosing-a-provider).
- `just triage-live` takes a provider: `typesafe` (the default), `openai`
  or `all`.
- An analysis cache: each file's functions are kept in
  `cargo-crap/complexity.json` under the target directory and reused while
  the file's content is unchanged, so a repeat run parses only what
  changed. The report is the same with or without it. A rebuilt binary or
  a different `try-weight` starts over, and a `-p` or `--path` run replaces
  only what it walked. `--no-cache` or `cache = false` turns it off. See
  [The analysis cache](docs/explanation/how-it-works.md#the-analysis-cache)
  (spec 10).

### Changed

- **BREAKING (library API):** `RenderOptions` gains `cwd` and
  `triaged_by`. Code that builds it with an exhaustive struct literal must
  add them or spread `..Default::default()`. `report::TriagedBy`,
  `report::duplicates::render_table(opts, cap, out)`,
  `SourceLinks::with_root` and `WorthExtracting::level` are new. The
  `github` and `pr-comment` renderers now shorten paths against
  `RenderOptions::cwd` instead of reading the working directory
  themselves, so a caller that leaves it at its default (empty) gets paths
  as given. The CLI sets it.
- Duplicate-triage verdicts are cached under the same target directory as
  the analysis cache: with `--workspace` or `-p`, where cargo builds,
  and otherwise `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, then the analysed
  project's workspace root, then beside `.cargo-crap.toml`. Verdicts move,
  and each pair is asked once more, in three cases: a `.cargo-crap.toml` in
  a member crate under a `[workspace]` root, a configuration at a monorepo
  root above standalone crates, and a `--path` into another Cargo project.
- **BREAKING (library API):** `duplicates::triage::Settings::from_env` and
  `from_lookup` take the resolved target directory (`Option<&Path>`)
  instead of a project root, and no longer read `CARGO_TARGET_DIR`.
  `duplicates::triage::client::TARGET_DIR_VAR` is gone. The resolver is
  `cache::target::target_dir`.
- The `human` tables fit the terminal's width, or `$COLUMNS` when it is
  set: the coverage bar shrinks and then goes, CC goes below 60 columns,
  and long locations and names are cut with `…`, keeping each location's
  file and line. Output that is not a terminal and has no `$COLUMNS` keeps
  its full width. See
  [Fitting the width](docs/reference/output-formats.md#fitting-the-width).
- `--format human` lists every function above the threshold but only the
  10 highest-scoring below it, then one line counting the rest. `--top` or
  `--min` (on the command line or in config) shows exactly that slice
  instead. With `--baseline`, regressed functions are always listed and
  `--show-unchanged` turns the cap off. The summary line, the exit code and
  every other format still count every function. See
  [The human table's cap](docs/reference/output-formats.md#the-human-tables-cap).
- With `--baseline`, `--top` and `--min` (or `top` / `min` in config) choose
  only which rows are shown. The comparison covers every function, so the
  summary line and `--fail-regression` count changes outside the rows
  shown, and a run can now fail on a regression that `--top` leaves out.
- **BREAKING (library API):** `RenderOptions` gained `sliced: bool`, set
  when the user asked for `top` or `min`, `delta_counts:
  Option<DeltaCounts>`, the whole comparison's counts when the rows were
  sliced, and `width: Option<usize>`, the width the human tables fit (see
  `report::output_width`). Code that builds `RenderOptions` with an
  exhaustive struct literal must add the fields or spread
  `..Default::default()`. `report::render_summary` takes the width as a new
  third argument. `DeltaReport` gained `counts` and `restrict_to`, and
  `report::render_delta_counts` prints a `DeltaCounts`.
- **BREAKING (library API):** duplicate triage asks its model through a
  `duplicates::triage::provider::Provider`, implemented by `TypeSafe` and
  `OpenAi`.
  `config::DEFAULT_TRIAGE_MODEL` is gone (ask
  `provider::default_provider().default_model()`), `Verdict::decode` is
  replaced by a provider's `decode` followed by `Verdict::from_answers`,
  and `request::body` and `request::build` take the provider first.
  `triage::Settings` gained `provider`, and `Settings::from_env` and
  `from_lookup` take it first. `TriageError::MissingKey` names the
  variable (`MissingKey { var }`), `Status` and `Transport` gained `api`,
  and `Decode` became `Decode { api, error }`. `Client::new` returns an
  `Option`. `client::API_KEY_VAR`, `BASE_URL_VAR` and `DEFAULT_BASE_URL`
  are gone: each provider names its own. The requests TypeSafe receives,
  and the warnings it causes, are unchanged.

### Fixed

- A trait's default methods were never scored: only free functions and
  `impl` methods were. They now get a row named `Trait::method`, so a crate
  with logic in default methods can see new rows, and `--fail-above` can trip
  on them. Required methods, which have no body, still get none (spec 33).
- `--duplicates` never compared a trait's default methods either: two
  traits carrying the same default logic were never reported. Default
  methods are now duplicate candidates like any other function. Required
  methods still are not (spec 34).
- With `--baseline`, `--top` and `--min` cut the run before comparing it,
  so every function they left out was listed under "Removed since
  baseline" although it still existed. Removed now lists only functions
  that are gone.
- On Windows, a duplicate-triage cache read that landed while another run
  was replacing the same entry was denied access and counted as a miss, so
  the pair was sent to the model again. A read denied access is now retried
  up to five times, 2 ms apart (#102).


### Documentation

- The README opens with a hero image of cargo-crap's output on a demo
  crate, rebuilt from real runs by `docs/assets/hero/render.sh`, and its
  badges are pills for the version, CI, coverage, CRAP score and license,
  drawn by `scripts/badges/render.py`.

### Internal

- CI runs its Rust jobs only when Rust changed, and a pull request's
  mutation tests cover only the `src/` lines it changed. The full mutation
  run on main is unchanged.

## [0.6.1] - 2026-09-29

A documentation fix for the README as crates.io shows it.

### Fixed

- The README's link buttons for the blog posts and the talk showed as
  broken images on crates.io for readers whose system is in dark mode.
  crates.io points a README's `<img src>` at GitHub but leaves
  `<source srcset>` alone, so the dark versions pointed at crates.io
  itself. They now use full GitHub URLs.


## [0.6.0] - 2026-09-29

Two opt-in additions: a configurable weight for the `?` operator (spec 27)
and model triage of duplicate pairs (spec 30). Library consumers who build
`RenderOptions` with an exhaustive struct literal, or call
`report::duplicates::render`, need a small change (see Changed).

### Added

- **Configurable `?` weight** (spec 27). The `try-weight` key in
  `.cargo-crap.toml` sets what each `?` adds to cyclomatic complexity.
  `1.0`, the default, keeps classical McCabe, `0.0` makes error propagation
  free, and a fraction discounts it. Values from 0 to 100 are accepted and
  anything else exits 2. A fractional CC is shown to one decimal. JSON
  output records a non-default weight as `try_weight`, and a `--baseline`
  recorded under a different weight prints a warning, since its deltas
  then measure the weight change rather than code changes. There is no
  flag for it.
- **Duplicate-pair triage** (spec 30). With `[duplicates.triage] enabled =
  true` and `TYPESAFE_API_KEY` in the environment, each pair that
  `--duplicates` reports goes to a TypeSafe model. It answers what kind of
  duplication the pair is, whether it is worth extracting, and whether a
  fix to one side would be missed in the other. The answer prints under
  the pair, coloured on a terminal by the merge verdict (bold red for
  should-be-one, yellow for worthwhile, dim for leave-it and uncertain),
  and JSON carries it as a `triage` object. A verdict below
  `confidence-floor` (default 0.5) prints as uncertain. Triage never
  filters, reorders or rescores a pair and never changes the exit code:
  any failure prints one warning and the untriaged report. Verdicts are
  cached under the target directory, so an unchanged pair is not asked
  about again. The HTTP client sits behind a new `triage` Cargo feature,
  off by default for source installs (`cargo install cargo-crap --features
  triage`). The release binaries are built with it, and it does nothing
  until the config and the key turn it on.

### Changed

- **BREAKING (library API):** `RenderOptions` gained `try_weight: f64` and
  `triage: Option<&[Assessment]>`, and `report::duplicates::render` takes
  the triage assessments as a new second argument. Code that builds
  `RenderOptions` with an exhaustive struct literal must add the fields or
  spread `..Default::default()`.
- `complexity` gained `analyze_file_weighted` and `analyze_tree_weighted`.
  `analyze_file` and `analyze_tree` keep their signatures and count `?` at
  weight 1.0.
- `Config` gained `try_weight`, and `DuplicatesConfig` gained a `triage`
  table (`TriageConfig`).
- The published JSON schemas gained the optional `try_weight` and
  duplicate `triage` fields (`report-v1.json`, `delta-v2.json`). Existing
  documents stay valid. Validators pinned to a cached copy must refresh
  it, since both schemas set `additionalProperties: false`.
- The `--help` text is reworded in places. No flag, default or behaviour
  changed.
- The crate package no longer ships `tests/`, and the new `docs/` folder
  stays out of it too. The integration tests need fixture workspaces and
  doc pages that Cargo does not package, so they failed when run from the
  published crate. They stay in the repository and CI, and the unit and
  doc tests still ship. The package also leaves out the specs, review
  records, CI workflows and editor and agent settings, none of which the
  build needs.

### Documentation

- The README keeps what a first-time reader needs: what the tool finds,
  install, a quick start with real output, how to read the report, one
  complete CI workflow, and triage. The reference moved into `docs/`,
  grouped as guides, reference and explanation, with a `SUMMARY.md` that
  mdBook can build.
- A new guide, *Triaging duplicates with TypeSafe*, and a demo project in
  `examples/triage-demo` with three pairs and a real triaged run.
- Claims that disagreed with the code are fixed: the example table's status
  symbol, what `-p` adds, the triage cache location and environment, and
  `default-excludes`.
- CONTRIBUTING is rewritten as a guide for a first pull request, and issue
  forms replace GitHub's default templates.

### Internal

- `just dev`, CI and the mutation gate build and test with the `triage`
  feature both off and on.
- `tests/docs.rs` fails when the flags table, the configuration reference
  or a marked sample output drifts from the code.


## [0.5.0] - 2026-09-05

Two new analyses land in this release: per-function uncovered line ranges
(spec 28) and structural duplicate detection (spec 29). Both are additive
and off by default. Library consumers who build `RenderOptions` or
`CrapEntry` with an exhaustive struct literal need a one-line change; see
Changed.

### Added

- **Structural duplicate detection** (spec 29). `--duplicates` runs a
  second pass over the AST `cargo-crap` already walks: every function is
  normalized into a structural tree, each subtree is fingerprinted, and
  pairs are compared by Jaccard similarity over their fingerprint sets.
  Pairs at or above `--dup-threshold` (default `0.82`) are reported as
  candidates — the tool names them and stops there, because two functions
  with the same shape may be a copy-paste bug or two unrelated trait
  impls, and only a human can tell. Normalization erases identifiers,
  literal values, field and path names, so renaming and retyping do not
  change a score; operators, loop kinds, nesting and statement order are
  structural and do. Off by default because the comparison is quadratic;
  it needs no `--lcov`. `#[test]` functions and `#[cfg(test)]` modules are
  excluded through the complexity pass's own filter, so the two analyses
  cannot drift apart about what counts as source, and functions below
  `duplicates.min-nodes` (default 20 normalized nodes) are dropped before
  comparison — every pair of trivial accessors is a genuine structural
  match, and reporting them buries the pairs worth reading. Configurable
  as `duplicates.{enabled,threshold,min-nodes}` in `.cargo-crap.toml`.
  Human output grows a `Duplicate candidates` section after the table and
  both JSON envelopes grow a `duplicates` array; `markdown`, `pr-comment`,
  `sarif`, `shields` and `github` warn that `--duplicates` has no effect
  and skip the sweep rather than pay for a result they discard. The flag
  is deliberately named apart from `--threshold`, which has meant the CRAP
  score since v0.1.
- **Uncovered-span hints** (spec 28). Every entry now carries the maximal
  runs of instrumented-but-never-hit lines inside its span, so a crappy
  function points at the lines to test rather than only at itself. JSON
  always carries the full ranges in an additive `uncovered` array (omitted
  when empty, or when the file had no coverage data at all). The human,
  markdown and pr-comment tables show them in an optional `Uncovered`
  column — `142–158, 171, 180–184 +2 more` — enabled by the
  `uncovered-hints` key in `.cargo-crap.toml`. That key is config-only:
  there is deliberately no CLI flag.

### Changed

- **BREAKING (library API):** `RenderOptions` gained `uncovered_hints:
  bool` and `duplicates: Option<&[DuplicatePair]>`, and `CrapEntry` gained
  `uncovered: Vec<LineRange>`. `render` / `render_delta` signatures are
  unchanged. Code that builds either type with an exhaustive struct
  literal must add the fields or spread `..Default::default()`; code that
  only reads them is unaffected.
- `Config` gained `uncovered_hints` and a `duplicates` table
  (`DuplicatesConfig`). Both are optional, and `#[serde(deny_unknown_fields)]`
  still rejects typos.
- The published JSON schemas gained `duplicates` and `uncovered`
  (`report-v1.json`, `delta-v2.json`). Both are optional additive fields,
  so existing documents stay valid and neither envelope version was
  bumped — but validators pinned to a *cached pre-0.5.0 copy* will reject
  new documents, since the schemas declare `additionalProperties: false`.
  Refresh them from the repo; the published URLs are unchanged.

### Fixed

- **The published schemas rejected `--duplicates` JSON.** Both envelopes
  emitted a top-level `duplicates` array that neither schema declared,
  and both schemas set `additionalProperties: false` — so the documented
  validation step failed on the tool's own output. The schemas now
  declare the array, and the CLI test suite validates a `--duplicates`
  run of both envelopes against them.
- **A real delta is never displayed as `±0.0`.** A `Regressed` /
  `Improved` entry has beaten the epsilon by definition, but the
  one-decimal Δ format rounded sub-0.05 changes to `-0.0`, which read as
  "no change" beside a status that said otherwise. The formatter now
  widens precision (up to three decimals) until the value is visible.

### Internal

- CI pins the self-score baseline to the pull request's merge base (spec
  22) instead of the newest successful `main` run, and notes in the PR
  comment when it had to fall back past a failed or unfinished run.
- The repository adopted the Keeler spec-first workflow (0.4.0, graph
  mode). Development-only: none of it ships in the crate.

## [0.4.3] - 2026-08-06

### Fixed

- **GitHub annotations escape file-path properties** (#73, thanks
  @alectimison-maker). The `github` format escaped annotation messages
  but interpolated file paths verbatim into the workflow-command
  property list, so a path containing `%`, CR, LF, `:`, or `,` could
  corrupt the `::warning` annotation — or, with an embedded newline,
  inject an additional command-shaped line into the CI log. File
  properties now follow GitHub's command-property encoding (the
  `escapeProperty` rules from actions/toolkit); ordinary paths are
  byte-for-byte unchanged.

## [0.4.2] - 2026-08-04

### Fixed

- **Source links percent-encode repository paths** (#71, thanks
  @alectimison-maker). `markdown` / `pr-comment` source links
  interpolated the file path verbatim, so a path containing a space,
  `#`, `?`, `%`, or parentheses truncated the GitHub URL or broke the
  Markdown link destination. Paths are now percent-encoded byte-wise
  after separator normalization; RFC 3986 unreserved characters and
  `/` pass through untouched, so ordinary source links are
  byte-identical to previous releases.

## [0.4.1] - 2026-08-02

### Added

- `FileCoverage::merge_from` (library): fold another file's line data
  into this one — union of lines, per-line saturating sum of hit
  counts. This is the same aggregation `lcov -a` performs.

### Fixed

- **Deterministic path resolution for ambiguous LCOV inputs** (spec 26,
  #62). The index joining complexity and coverage data resolved
  ambiguity nondeterministically: when several relative LCOV keys
  suffix-matched one file (`src/lib.rs` vs `vendor/dep/src/lib.rs`),
  the winner was hash-order random per process, and two absolute keys
  spelling the same real file (symlinked roots, `lcov -a`-merged legs)
  collided last-write-wins — so byte-identical inputs could produce
  different scores across runs. Now the longest (most specific) suffix
  wins, and different spellings of one file merge their line data
  instead of racing. Degenerate `SF` records (`SF:.`, empty `SF:`) no
  longer risk wildcard-binding unmapped files; they surface as
  `lcov_only` strays in the scope diagnostics.

  Note: scores can change for genuinely ambiguous or aliased inputs —
  those scores were coin-flips before, so any change there is the fix
  landing. Standard single-run `cargo llvm-cov` output cannot trigger
  either case and is unaffected.

## [0.4.0] - 2026-07-31

This release implements specs 23–25 — the three feature requests filed
against 0.3.1 (issues #53, #54, #55). It contains **breaking changes**
for library consumers and a behavioural change for CI wrappers that
matched on specific non-zero exit codes; see Changed.

### Added

- **Exit-code contract** (spec 23, #54). The exit code now distinguishes
  a finished CRAP verdict from a broken run: `0` — analysis completed
  and no requested gate tripped; `1` — analysis completed, the report
  fully written, and `--fail-above` / `--fail-regression` tripped;
  `2` — the run did not complete (usage, input, analysis, or output
  error; clap's usage exit was already 2 and is now part of the
  documented contract). The report flush still precedes the verdict, so
  an unwritable `--output` or `ENOSPC` is exit 2 — never a gate verdict
  over a truncated report.
- **Source/LCOV scope-mismatch diagnostics** (spec 24, #53). When the
  analyzed tree and the LCOV file describe different scopes — the
  classic cause of a delta full of unrelated 0%-coverage entries — a
  tiered stderr warning now precedes the report: analyzed/LCOV/matched
  file counts plus stray files in *both* directions (analyzed-only and
  LCOV-only), with examples capped at 10 and an explicit
  different-scopes verdict below 50% overlap. Both JSON envelopes carry
  the same numbers in an optional additive `diagnostics` object, so CI
  wrappers can apply their own policy; the published schemas were
  extended in place (optional field — existing documents stay valid, no
  version bump). Absolute `SF` paths that alias the same real file
  (symlinked checkout roots, `/tmp` vs `/private/tmp`, `lcov -a`-merged
  runs) are recognized and not reported as strays.
- **Repeatable `-p` / `--package`** (spec 25, #55). Changed-file CI that
  already knows which packages a PR touches can analyze exactly those
  workspace members in one invocation — one LCOV parse, one combined
  report, one gate decision: `cargo crap -p core -p api --lcov
  lcov.info`. Unknown names fail before analysis (exit 2) listing the
  available members; duplicates are deduplicated; `--path` is ignored;
  conflicts with `--workspace`. A member's walk never descends into
  another member's nested root, and baseline entries owned by
  unselected members are dropped before the delta (attributed by
  deepest directory prefix, with a component-suffix fallback for
  cross-root baselines per spec 21), so a subset run does not flood
  `removed`.

### Changed

- **BREAKING: runtime errors exit 2 instead of 1** (spec 23). Callers
  that only test zero vs non-zero are unaffected; wrappers that treated
  exit 1 as "any failure" now see gate trips only.
- **BREAKING (library API):** `MergeResult.unmapped_files` is replaced
  by `MergeResult.diagnostics: Option<ScopeDiagnostics>`, and
  `report::render` / `report::render_delta` now take a single
  `&RenderOptions` (new public struct bundling `threshold`, `format`,
  `links`, `diagnostics`, `show_unchanged`, with a `Default` matching
  the CLI defaults) instead of positional parameters — future knobs
  stop being signature breaks. The JSON `Envelope` struct gained an
  optional `diagnostics` field (additive — baselines from older
  releases still load).
- The unmatched-files stderr warning is bounded: 10 example paths per
  side plus a `... and N more` tail, replacing the previous unbounded
  one-directional file list.

### Fixed

- **`--workspace` no longer double-analyzes nested members.** In a
  layout where one member's directory contains another member's root
  (e.g. a root crate with child members, or nested member dirs), the
  parent's walk also collected the nested member's files, scoring every
  nested function twice. Each file is now analyzed exactly once and
  attributed to the deepest member that owns it.
- **Items nested inside function bodies no longer inflate the enclosing
  function's CC** (#63). A local `fn` / `impl` / `mod` defined inside a
  function body is its own scope, exactly like a closure — but the CC
  counter recursed into it, so a helper's branches silently counted
  toward the enclosing function (which could push a simple function
  over `--threshold`). Scores can *decrease* for functions using the
  local-helper pattern; see the migration note below.
- **Config-sourced values are validated like their CLI twins** (#64).
  `.cargo-crap.toml` could smuggle in values the equivalent flag
  rejects: a negative `epsilon` made the regression detector classify
  every unchanged (and even improved) function as `Regressed` —
  tripping `--fail-regression` on a no-op run — and `jobs = 0`
  silently fell back to auto-sizing where `--jobs 0` errors. The
  merged CLI-over-config values are now validated; invalid ones exit 2.
- **`--summary` no longer replaces `json` and `github` output**
  (#65, thanks @ShiroKSH). The `--summary` flag was documented as not
  affecting the machine-readable formats, but it swapped both for the
  plain-text summary — breaking JSON consumers and dropping GitHub
  annotations. Both formats now emit their full output with
  `--summary`, matching the long-documented contract.

### Migrating from 0.3.x

**CI scripts checking exit codes.** `if cargo crap ...` /
`cargo crap ... || exit 1` need no change (zero vs non-zero is
preserved). Wrappers that switch on the exact code should treat `1` as
"gate verdict: the code got crappier" and `2` as "broken run — fix the
invocation or environment"; before 0.4.0 both cases exited 1, so any
`== 1` branch that assumed "could be either" can drop its file-size or
log-parsing heuristics.

**Library consumers.**

```rust
// 0.3.x
let result = merge(fns, cov, policy);
for file in &result.unmapped_files { /* ... */ }
render(&entries, threshold, format, links, &mut out)?;
render_delta(&report, threshold, format, links, show_unchanged, &mut out)?;

// 0.4.0
let result = merge(fns, cov, policy);
if let Some(d) = &result.diagnostics {
    // d.source_only supersedes unmapped_files: an exact `count` plus
    // up to 10 sorted `examples`; d.lcov_only is the new mirror side,
    // and analyzed/lcov/matched file counts come along.
}
let opts = RenderOptions {
    threshold,
    format,
    links,
    diagnostics: result.diagnostics.as_ref(), // None = no block in JSON
    show_unchanged,
};
// Or start from the CLI defaults (threshold 30, human format):
// RenderOptions { format: Format::Json, ..Default::default() }
render(&entries, &opts, &mut out)?;
render_delta(&report, &opts, &mut out)?;
```

**JSON consumers.** Both envelopes may now carry an optional top-level
`diagnostics` object. Parsers that ignore unknown fields need nothing.
Validators pinned to a *cached pre-0.4.0 copy* of the schemas will
reject new documents (the schemas declare `additionalProperties:
false`) — refresh `report-v1.json` / `delta-v2.json` from the repo; the
published URLs are unchanged.

**Nested-workspace baselines.** If your `--workspace` layout was
affected by the double-analysis fix, a 0.3.x baseline contains
duplicate entries that no longer exist; the first 0.4.0 run may report
them as `removed` once. Regenerate the baseline with 0.4.0 and the
noise disappears. `--fail-regression` is unaffected (removals never
trip it).

**CC scores can drop for functions with local helpers.** The
nested-item fix (#63) means a function containing a local `fn` /
`impl` / `mod` no longer absorbs the helper's decision points. Against
a 0.3.x baseline such functions show as one-time `Improved` entries —
never regressions, so gates are unaffected. Regenerate committed
baselines once to absorb the shift.

**`--summary` + `json`/`github` scripts.** Anything that relied on the
old (buggy) behavior of getting the *text summary* under
`--format json --summary` now receives full JSON — drop `--format
json` if the text summary is what you wanted.

**stderr parsers.** The unmatched-files warning changed shape (counts,
two directions, capped examples). Parse the JSON `diagnostics` object
instead — stderr wording is not a stable interface.

## [0.3.1] - 2026-07-19

A bug-fix release: three defects around `--output` files and `--baseline`
matching, all reported against 0.3.0 (issues #46, #47). No breaking changes.

### Fixed

- **`--format json --output` no longer writes a 0-byte report when a fail
  gate trips** (#47). `std::process::exit(1)` skips destructors, so the
  buffered `--output` writer was never flushed when `--fail-above` /
  `--fail-regression` fired — CI gates saw exit code 1 plus an empty (or,
  for reports over 8 KB, truncated) file. The writer is now flushed before
  the exit-code decision, and flush errors (e.g. `ENOSPC`) surface as real
  errors instead of being silently swallowed, so a truncated report can no
  longer masquerade as a successful run.
- **ANSI escape codes are no longer written into `--output` files or
  pipes.** The `human` and `--summary` renderers coloured text
  unconditionally, and the table styling keyed off stdout's TTY-ness even
  when `--output` pointed at a file. Colour is now decided per sink: on
  only when writing to stdout and stdout is a terminal. The standard
  `NO_COLOR` (force off, wins over everything) and `FORCE_COLOR` (force
  on, e.g. for `| less -R`) environment variables are respected. Library
  consumers can drive this via the new `report::set_color_enabled`
  (default: off).
- **Cross-root baselines match deterministically** (#46, spec 21). A
  baseline recorded under a different checkout root (CI at `/app/…`,
  laptop elsewhere) or with absolute paths against a relative `--path` run
  matched nothing exactly, collapsing onto the name-only move fallback:
  duplicate function names were misreported as `New` + `removed`
  (spuriously failing `--fail-regression`), unique names as `Moved`, and
  same-name functions in different files could cross-pair and hide a real
  regression. A new matching pass pairs same-name entries by the longest
  common path suffix of their files (unambiguous pairings only) and treats
  them as the same logical file. Note the one visible trade-off: a file
  move that keeps the filename (`old_dir/render.rs` → `new_dir/render.rs`)
  is now reported as a plain match rather than `Moved`;
  filename-changing moves keep full spec-13 `Moved` reporting.

## [0.3.0] - 2026-06-15

This release bundles specs 14–18. It contains **breaking changes** — see
the Changed section before upgrading.

### Added

- **Shields.io endpoint badge** (`--format shields`, spec 15). Emits a single
  `{schemaVersion, label, message, color}` JSON object counting functions
  above `--threshold`, with the threshold embedded in the label. Serve it at a
  stable URL and embed via `https://img.shields.io/endpoint?url=…`. `--baseline`
  is ignored — the badge always reflects absolute current scores. CI now
  publishes cargo-crap's own badge.
- **`--sort {crap,file}`** (spec 17) and the `sort` config key. `crap` (default)
  keeps the score-descending order; `file` sorts by `(file, function, line)`
  ascending, so a committed JSON baseline produces minimal diffs across runs.
  `--top` still selects the N highest-CRAP functions first; `--sort` only
  reorders the survivors. Applies to every format.
- **`--show-unchanged`** (spec 16) and the `show_unchanged` config key. Restores
  the exhaustive delta table in `--baseline` mode (see Changed below).
- **Default-exclusion controls** (spec 14): `--no-default-excludes` to disable
  the built-in exclusions, and the `default-excludes` config key to replace the
  list wholesale. `exclude` / `--exclude` continue to append.

### Changed

- **BREAKING: `tests/**`, `benches/**`, and `examples/**` are now excluded by
  default** (spec 14), matched relative to each analyzed root. Integration tests
  exist to cover production code, and benches/examples are not exercised during
  a coverage run, so they only added 0%-coverage noise. Pass
  `--no-default-excludes` (or set `default-excludes = []`) to restore the
  previous behavior. This changes the set of functions reported and any derived
  counts/scores for projects with those directories.
- **BREAKING: delta output is changed-only by default** (spec 16). In
  `--baseline` mode the `human` and `markdown` tables now list only changed
  functions (`Regressed` / `Improved` / `New` / `Moved`); when nothing changed
  they print `No changes since baseline.`. The summary line still counts every
  entry. Pass `--show-unchanged` for the old exhaustive table. `json` stays
  exhaustive and `pr-comment` keeps its own row policy — both are unaffected.
- **BREAKING (library API):** `report::render_delta` gained a `show_unchanged`
  parameter, and the public `report::Format` enum gained a `Shields` variant.
  Downstream code using the library must update call sites / `match` arms.

### Fixed

- **Baseline entries are filtered through the current run's exclusions before
  delta computation** (spec 18). Changing the `--exclude` / `--allow` /
  default-exclusion set between the baseline run and the current run no longer
  floods `removed` with phantom deletions or produces spurious name-matched
  "moves".

## [0.2.2] - 2026-05-25

### Fixed

- **Delta baseline no longer produces phantom regressions** (PR #31).
  `EntryKey` now includes `start_line` in addition to `(file, function)`.
  Previously, two overloads or identically-named functions in the same
  file could be matched to the wrong baseline entry, causing spurious
  `Regressed` / `Improved` status changes across runs where nothing
  actually changed.

## [0.2.1] - 2026-05-21

### Fixed

- **LCOV parsing no longer crashes on unknown record types** (issue #21).
  `cargo llvm-cov` on macOS (ARM64) and future LCOV versions may emit
  record types the `lcov` crate does not recognise. These records are now
  silently skipped instead of aborting with a parse error. `SF`, `DA`,
  and `end_of_record` are the only records cargo-crap consumes, so
  skipping unknowns is always safe.

## [0.2.0] - 2026-05-10

### Added

- **SARIF 2.1.0 output** (`--format sarif`, spec 07). Each function
  exceeding the threshold becomes a SARIF `result` with file location,
  warning level, and a message carrying the CRAP score. The output is
  uploadable to GitHub code scanning via
  `gh code-scanning upload-results`, so crappy functions surface in the
  repository's Security → Code scanning tab. `--fail-above` still gates
  the exit code; the SARIF document is written regardless.
- **File-pattern suppressions in `--allow`** (spec 06). `--allow` now
  accepts globs (`src/generated/**`, `tests/**`) in addition to
  function-name patterns. Matching files are still walked and analyzed
  but their functions are hidden from the report and excluded from the
  `--fail-above` count. Distinct from `--exclude`, which skips files at
  walk time. Patterns also work in `.cargo-crap.toml`'s `allow` list.

### Changed

- `dev-mutants-diff` (Justfile) now includes `src/` subdirectories in
  its diff pathspec so renamed/moved files in nested modules are picked
  up by mutation testing.


## [0.1.1] - 2026-05-08

### Changed

- Enabled `clippy::pedantic` at warn level with a curated set of
  globally-allowed lints (each documented inline in `Cargo.toml`).
  Per-site exceptions use `#[expect(...)]` with `reason = "..."` so the
  rationale lives next to the attribute. No behavior changes.
- Tuned crates.io keywords (`code-quality` swapped in for `crap`) for
  better discoverability.
- Author metadata corrected in `Cargo.toml`.


## [0.1.0] - 2026-05-07

First release with stable PR-comment workflow, versioned JSON output, and
move-aware delta detection. Anchor for early-adopter use.

### Added

- **Automatic PR comments** (`--format pr-comment`, spec 11). Opinionated
  GitHub comment that hides Unchanged rows, caps each section at 25 rows,
  and tucks Improved / Hot-spots / Removed into collapsed `<details>`
  blocks. CI updates a single sticky comment via a hidden HTML marker.
- **Clickable source links** in pr-comment / markdown output (spec 12).
  When `--repo-url` and `--commit-ref` are provided (or
  `GITHUB_SERVER_URL` + `GITHUB_REPOSITORY` + `GITHUB_SHA` env vars on
  GitHub Actions), Function and Location cells become markdown links to
  the file at that commit. URLs use forward slashes on every host OS.
- **Move-aware delta detection** (spec 13). `compute_delta` runs a
  two-pass match: exact `(file, function)` first, then unique-name
  fallback for unpaired entries on both sides. Unambiguous moves with
  no score change report as a new `DeltaStatus::Moved`; score-changed
  moves keep `Regressed` / `Improved` and carry `previous_file` so
  renderers can show "moved from X". Refactor PRs no longer report
  noisy "N new + N removed" diffs.
- **Per-crate rollup** for `--workspace` runs (spec 05). Human and
  markdown formats lead with a per-crate summary table; JSON entries
  carry a `crate` field.
- **`--jobs <N>`** flag (spec 04) — caps parallel source-file analysis,
  useful in memory-constrained CI / Docker environments.
- **`--epsilon <VALUE>`** flag (spec 08) — tunable tolerance for the
  regression detector. Defaults to `0.01`; set to `0.0` to flag every
  increase, or higher to ignore noisy coverage drift.
- **Versioned JSON envelope** (spec 02). Output is `{ $schema, version,
  entries }` with the schema URL pointing at the published JSON Schema.
  Bare-array baselines from older runs must be regenerated.
- **Published JSON Schemas** (spec 03) — `report-v1.json` for absolute
  output, `delta-v2.json` for delta output. Both stable HTTPS URLs.
- **Unmatched-LCOV warning** — emit a stderr warning listing source
  files with no matching LCOV entry, so `--lcov` typos fail loudly
  instead of producing silently-wrong scores.

### Changed

- **`src/report.rs` split** into `src/report/<submodule>.rs` (one file
  per renderer + shared helpers). Public API unchanged.
- **JSON delta schema bumped** to `delta-v2.json` (additive — `moved`
  status value + optional `previous_file` field). v1 consumers see a
  new optional field they can ignore.
- **MSRV** bumped to Rust **1.88**.
- **`thiserror`** dependency removed (was unused).

### Fixed

- pr-comment Location cell falls back to CWD-stripping when no
  longest-common-prefix exists across rendered paths (so single-entry
  CI runs read `src/foo.rs:N` instead of `/home/runner/...:N`).
- Windows delta paths are normalized so backslashes don't leak into
  GitHub source-link URLs (which require forward slashes).

### Schema migration

Consumers reading `--format json --baseline ...` should switch to
`schemas/delta-v2.json`. The v1 schema URL still resolves but new
output points at v2.


## [0.0.1] - 2026-04-27

### Added

- Initial release

<!-- Version links -->

[Unreleased]: https://github.com/minikin/cargo-crap/compare/v0.13.0...HEAD
[0.13.0]: https://github.com/minikin/cargo-crap/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/minikin/cargo-crap/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/minikin/cargo-crap/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/minikin/cargo-crap/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/minikin/cargo-crap/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/minikin/cargo-crap/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/minikin/cargo-crap/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/minikin/cargo-crap/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/minikin/cargo-crap/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/minikin/cargo-crap/compare/v0.4.3...v0.5.0
[0.4.3]: https://github.com/minikin/cargo-crap/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/minikin/cargo-crap/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/minikin/cargo-crap/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/minikin/cargo-crap/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/minikin/cargo-crap/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/minikin/cargo-crap/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/minikin/cargo-crap/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/minikin/cargo-crap/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/minikin/cargo-crap/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/minikin/cargo-crap/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/minikin/cargo-crap/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/minikin/cargo-crap/releases/tag/v0.0.1
