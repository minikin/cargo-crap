# CLAUDE.md

Guidance for Claude Code (claude.ai/code) when working in this repository. `AGENTS.md` is the short version for any coding agent. Keep the two in agreement.

## Specs (THE LAW)

All feature specs live in `specs/`. They are written in Gherkin style (Given/When/Then).

- **Never modify a spec file without explicit permission from the user.**
- When implementing a feature, treat its spec as the acceptance criteria.
- When a spec needs to change (scope change, new edge case), propose the change and wait for approval before editing the file.

## Before committing

1. Run `just dev`: fmt, clippy, tests, and `just crap` (score the tool against its own source).
2. On Linux, if `just dev` passes, run `just dev-mutants-diff`. It mutation-tests the changed lines of every workspace member (`src/` and `crates/*/src/`) and re-runs `just dev` first. Skip `just dev-mutants-diff` on macOS (Linux CI runs `mutants-diff`), or when the diff touches no files other than `.md` and `.yml`.

Required gates must be clean before any commit. Never commit with a failing CRAP gate or surviving mutants.

Exception: a diff that touches only `.md` files (docs, specs) needs no pre-commit check: `just dev` and `just dev-mutants-diff` can be skipped.
The exception does not cover a Markdown file that a test reads, and an edit there needs `just dev`. `tests/docs.rs` and `crates/crapts/tests/docs.rs` read `README.md` and everything under `docs/`, `tests/agent_guide.rs` reads those, `AGENTS.md` and `llms.txt`, `tests/golden.rs` checks the Cases table of `specs/44-golden-outputs.md`, and `scripts/release/test.sh` reads the changelogs.

## Commands

```bash
# Build
cargo build --workspace --all-targets

# Run tests (all)
cargo test --workspace --all-targets

# Run a single test by name
cargo test --workspace <test_name>

# Run doc tests
cargo test --doc --workspace

# Format check (CI enforces this)
cargo fmt --all -- --check

# Apply formatting
cargo fmt --all

# Lint (warnings are errors in CI: RUSTFLAGS="-D warnings")
cargo clippy --workspace --all-targets -- -D warnings

# Run the tool against this repo (dogfood) — prefer the recipe, which is
# the single definition of this gate; spelling it out here lets the two drift.
just crap
```

## Architecture

The modules below feed into a pipeline. The language-neutral ones live in the `cargo-crap-core` package, written `core/` below for `crates/cargo-crap-core/src/`. cargo-crap re-exports each at its old `cargo_crap::` path, so both crate names refer to the same types.

```
syn (Rust AST)                          LCOV file (cargo llvm-cov / tarpaulin)
         │                                        │
         ▼                                        ▼
  src/complexity.rs                      core/coverage/lcov.rs
  FunctionComplexity {                   HashMap<PathBuf, FileCoverage>
    file, name, start_line,              FileCoverage { lines: BTreeMap<u32, u64> }
    end_line, cyclomatic }
         │                                      │
         └──────────────┬───────────────────────┘
                        ▼
                  src/merge.rs           ← produces rows defined in core/entry.rs
                  Vec<CrapEntry>
                        │
                        ├──────────────▶ core/delta.rs  (optional --baseline)
                        │               DeltaReport { entries, removed }
                        ▼
                  core/report/            dispatcher in core/report.rs
                  ├── types.rs            Grade, coverage_bar, delta_display
                  ├── links.rs            SourceLinks, linkify
                  ├── per_crate.rs        crate rollup
                  ├── human.rs            comfy-table
                  ├── json.rs             versioned envelope
                  ├── github.rs           ::warning annotations
                  ├── markdown.rs         exhaustive GFM
                  ├── pr_comment.rs       opinionated PR comment
                  ├── sarif.rs            SARIF 2.1.0
                  ├── shields.rs          Shields.io endpoint badge
                  ├── duplicates.rs       Duplicate candidates section
                  ├── summary.rs          --summary aggregate
                  ├── tool.rs             Tool: the branding a front end passes in
                  └── test_support.rs     shared fixtures (cfg(test))

syn (Rust AST)  ──▶  src/duplicates/       second pass, only on --duplicates
                     ├── model.rs          Location, FunctionPrint, Fingerprint (core)
                     ├── verdict.rs        decoded answers and confidence floor (core)
                     ├── extract.rs        one FunctionPrint per non-test fn
                     ├── normalize.rs      AST ──▶ NormNode (names/literals erased)
                     ├── fingerprint.rs    NormNode ──▶ BTreeSet<Fingerprint>
                     ├── compare.rs        pairwise Jaccard ──▶ Vec<DuplicatePair> (core)
                     ├── scan.rs           walk a tree and compare extracted functions
                     └── triage/           opt-in advisory verdicts (spec 30)
                         ├── request.rs    Rust source excerpts and question text
                         ├── cache.rs      content-keyed verdicts (core)
                         ├── budget.rs     the per-run request cap (core)
                         ├── provider/     TypeSafe and OpenAI wire formats (core)
                         └── client.rs     ureq client and retries (core `triage` feature)
```

**`core/score.rs`** holds the pure formula `CRAP(m) = comp(m)² × (1 − cov(m)/100)³ + comp(m)`. No I/O, no dependencies on other modules.

**`src/complexity.rs`** walks the Rust AST with `syn` and extracts `FunctionComplexity` tuples. It handles `ItemFn` (free functions), `ImplItemFn` (methods) and a `TraitItemFn` with a default body (named `Trait::method`) via the `Visit` trait. Closures and items nested inside function bodies (local `fn`, `impl`, `mod` and the rest) are not recursed into, since their decision points belong to their own scope. `analyze_tree` uses the `ignore` crate to respect `.gitignore`. The `proc-macro2` dependency must have the `span-locations` feature enabled to call `Span::start()`/`Span::end()` at runtime. `TestCode` says whether a walk leaves test code out (the default) or takes it in (`--include-tests`).

**`src/test_files.rs`** finds the files that only tests compile, by following `mod name;` declarations from the crate roots. `rust_files_matching` drops them unless test code is included. A file that any declaration without a gate leads to, or that no declaration names, stays in scope.

**`core/signals/`** keeps signal values and settings in `model.rs` and their configuration in `config.rs`. The Rust syntax walker stays in cargo-crap as `src/signals/compute.rs`.

**`core/entry.rs`** defines report rows, sorting and scope diagnostics. **`core/paths.rs`** assigns coverage paths to source files and supplies shared path normalization.

**`core/git.rs`** is the mechanical Git reader behind `crapts --base`: `Repo::open`, `head`, `resolve_commit`, `merge_base` (with count and shallow flag), `is_dirty`, `unmerged`, `changes` (raw diff plus untracked files, a deletion and an untracked file at one path reconciled into one `Modified`), zero-context `hunks`, `blob`, and `blobs`, which reads many blobs through one `git cat-file --batch` and falls back to `blob` for a path the batch cannot carry or spells differently, a missing object, a reply out of step or a reply that stalls. `changes` probes base sides through such a reader too, and `Blobs::hunks` reads the stored base that `hunks` rebuilds from through one. It runs the `git` executable from `PATH` with literal pathspecs and pinned diff flags, so diff settings in user Git configuration cannot change its changed paths or hunks. Hunks of a tracked file pair come from Git's own `git diff <base>`, and the base blob plus that patch rebuild the head Git compared. When that head differs from the bytes on disk in more than a CR before a line feed, both are hashed into a temporary object directory and their alignment diff maps the head numbers onto the lines on disk. A reconciled pair diffs the base blob against its working tree converted by `hash-object --path` and maps the same way. Untracked files come from `ls-files --others --exclude-standard`, which honors the user's exclude files. It depends on no parser or Git library (`scripts/gates/parser-guard.sh`). Later diff-coverage, suppression and test-integrity gates are meant to reuse it.

**`core/coverage/lcov.rs`** parses LCOV files using the `lcov` crate. It consumes only `SF` (source file), `DA` (line data), and `end_of_record` records. Path normalization is deliberately absent here. The join delegates matching to `paths::assign`.

**`src/merge.rs`** is the critical join layer. It calls `paths::assign` once per batch of distinct source files. Coverage matching follows these rules:
- **Fast path**: canonicalized absolute paths → direct hash lookup.
- **Slow path**: component-wise suffix matching for relative LCOV paths (e.g., `src/foo.rs` matches `/home/alice/project/src/foo.rs`).
- **Critical invariant**: relative paths are never canonicalized against CWD (the regression test is `core/paths.rs::tests::relative_coverage_paths_are_not_resolved_against_cwd`).

**`src/changed.rs`** is the changed-function gate (spec 63). `compare` diffs the working tree against the merge base of `--base` through `core/git.rs`, maps each changed file to the path the walk gave it, and refuses a changed file that did not parse. `touched` selects functions by their own lines before scoring, and `judge` matches them to rows by position in `merge::score_functions`' output, since two functions can share a file, name and line. With `fail-changed-over = false` (spec 67), `judge` gives an edited function whose complexity did not rise the verdict `Over`, which does not fail. `changed/section.rs` renders the `changed` section. **`src/plan.rs`** (spec 64) classifies the same selection with `score::Bound`, for `--coverage-plan`.

**`core/delta.rs`** loads baselines and compares a run against one. `load_baseline` and `load_baseline_with_weight` decode cargo-crap JSON envelopes and reject any top-level `name_scheme` key with a tool-named diagnostic while preserving original parse errors on malformed or non-object input. `load_crapts_baseline` validates complete crapts v1 absolute or delta reports against the caller's `CoverageKind` and SemVer policy, recording a skip notice when major or minor versions differ. `compute_delta` preserves cargo-crap's default matching, while `compare` applies the caller's `PairPolicy`: `FileFunctionLine` matches by `(file, function, line)` before suffix and unique-name fallback, and `FileFunction` withholds changed-size `(file, stem)` groups, pairs by normalized file and full name before mutual unique longest path suffix and unique-name fallback, and classifies deltas rounded to six decimals. The `DeltaStatus` set is `Regressed / Improved / New / Unchanged / Moved`, and unpaired baseline functions land in `removed`.

**`src/cache/`** is what is kept on disk between runs (spec 10). `target.rs` resolves the one target directory both caches use (`cargo metadata`'s `target_directory` in workspace mode; else `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, the analysed path's workspace root, the config's directory). `complexity.rs` is the per-file complexity cache (`complexity.json`): keyed by canonical path plus content length and FNV-1a hash, invalidated wholesale by the executable's identity and the try weight, and saved once per run replacing only the walked roots. `file.rs` re-exports the atomic write and Windows read retry from `core/cache_file.rs`. `complexity::analyze_tree_cached` is the cache-aware walk; its output must equal `analyze_tree_weighted`'s (the property test `a_cached_analysis_equals_an_uncached_one` pins it). `--no-cache` / `cache = false` turn the analysis cache off and leave triage verdicts cached.

**`src/config.rs`** loads the optional `.cargo-crap.toml`. It walks up from CWD until the file is found and returns `Config::default()` if absent. `#[serde(deny_unknown_fields)]` catches typos. CLI flags always override config values.

**`core/report/`** renders `Vec<CrapEntry>` or `DeltaReport` in seven formats: human (colored Unicode table), JSON (versioned envelope), GitHub Actions (`::warning` annotations), Markdown (exhaustive GFM table), pr-comment (opinionated PR-comment with capped sections + `<details>` blocks), SARIF 2.1.0, and Shields.io endpoint-badge JSON. The entry file `core/report.rs` is a thin dispatcher (`Format` enum, `render` / `render_delta` / `render_summary` / `render_delta_summary`); each format lives in a sibling submodule. Cross-cutting helpers (`Grade`, `coverage_bar`, `delta_display`) live in `report/types.rs`; optional GitHub source-link wrapping (`SourceLinks`, `linkify`) lives in `report/links.rs`; per-crate rollup tables (workspace mode) live in `report/per_crate.rs`. Each submodule owns its `#[cfg(test)] mod tests` block; shared fixtures (e.g. `sample()`) live in `report/test_support.rs`.

**`src/tool.rs`** holds `CARGO_CRAP`, cargo-crap's `report::Tool`: the name, version, URLs, PR-comment marker and baseline hint its reports carry. It stays in cargo-crap so `env!("CARGO_PKG_VERSION")` expands to cargo-crap's version, not the core's.

**`src/duplicates/`** is a second, opt-in pass over the same AST (`--duplicates`). Its `model`, `verdict`, `compare`, `group` and `novelty` submodules live in `core/duplicates/` and are re-exported here. `extract` collects one `FunctionPrint` per non-test function, `normalize` erases identifiers, literal values and field/path names while keeping control flow, operators, receiver shape and statement order, `fingerprint` hashes every normalized subtree into a `BTreeSet<Fingerprint>` with the stable FNV-1a implementation in `core/duplicates/fnv.rs`, and `compare` scores every pair by Jaccard similarity. The pass is quadratic in the number of functions, which is why it is off by default; functions below `duplicates.min-nodes` (default 20) are dropped before comparison. It reuses the complexity pass's test filter, so the two analyses cannot disagree about what counts as test code. Unlike the complexity pass, `extract` recurses into nested items, so a local `fn` is a duplicate candidate with no CRAP row. Its `triage/` submodule (spec 30) asks the configured provider (TypeSafe by default, or OpenAI, registered in `core/duplicates/triage/provider/`) three typed questions about each reported group, through its most similar pair, and annotates the human, markdown, pr-comment and JSON output. `docs/guides/triage.md` is the user guide. Triage is opt-in twice: the HTTP client is behind the `triage` Cargo feature (off by default), and the run needs `[duplicates.triage] enabled = true` plus the provider's key, `TYPESAFE_API_KEY` or `OPENAI_API_KEY`. Any failure degrades to the untriaged report. `just dev` and CI test both builds.

**`src/main.rs`** builds the CLI with `clap`. It handles the `cargo crap` subcommand invocation by stripping the leading `crap` argument when detected. It resolves settings, runs analysis and coverage, prepares the baseline with the Cargo file scope, opens the destination and gathers duplicate data. It passes those inputs to `run::run` and returns the resulting gate exit code.

**`core/run.rs`** owns `PreparedReport`, the `run::run` wrapper used by cargo-crap, and `BaselineFilter` (`prepare` for cargo-crap baselines, `prepare_crapts` for admitted crapts baselines with version metadata, a skip notice and scoped duplicate history). `PreparedReport::new` selects rows according to `Tool.policy` and evaluates the gates. `PreparedReport::write` renders notices, `Placement::Lead` sections, the report body (`CargoCrapV1` or `CraptsV1` JSON, summary, or text and machine formats), duplicates, and `Placement::Trail` sections, then flushes before returning `GateOutcome`. In JSON mode, `CraptsV1` embeds a single validated `changed` section object and records `summary.changed_failures`, while `CargoCrapV1` embeds a `changed` section and refuses any other key before writing. **`core/report/section.rs`** defines `Section` and `Placement`. **`core/filter.rs`** compiles allow patterns and selects shown rows under `TieOrder::Stable` or `TieOrder::FileFunctionLine`. **`core/gate.rs`** maps threshold counts, full-delta counts (skipping the regression verdict across crapts minor versions), and section failures (`fail_sections`) to an exit code. **`core/policy.rs`** defines `EnvelopeKind`, `PairPolicy`, `TieOrder`, `Population`, `NoticeSpacing`, and `Policy`. cargo-crap supplies its values in `src/tool.rs`.

### The crapts CLI

`crapts [paths...] --coverage <file>` scores JavaScript and TypeScript. Its
command and settings live in `crates/crapts/src/cli.rs` and `cli/settings.rs`.
Help and version run before config lookup. `--print-config` validates the
effective settings and prints their origins without opening scoring inputs.

The command shares one worktree probe between config lookup and source
discovery. Core `config::find_upwards` selects the nearest `.crapts.toml`
from the working directory through the worktree root, or through the filesystem
root outside Git. When Git is unavailable, discovery walks the filesystem
and recognizes an ancestor's `.git` directory or gitfile as the boundary.
Flags override config values, and config values override built-in defaults.
Each exclude or allow keeps its origin and base directory. Config patterns use
the config directory. Flag patterns use the invocation directory. Discovery
matches whole paths for exclusions. Core `AllowSet::compile_with_bases` matches
file allows by component suffix and name allows against the full emitted name.

`crates/crapts/src/duplicates/` builds normalized function prints from the
scoring parse and groups matching functions across all files in scope. An
explicit `--duplicates` admits a coverage-free scan for text, JSON, Markdown
and PR comments. Scores then follow the missing-coverage policy.
`cli/triage/` prepares JS and TS excerpts, provider settings and cache keys
for the shared triage runner.

Discovery emits unused exclusions before `coverage::read_coverage` reads the
LCOV or Istanbul input. The command then analyzes each source in ordinary mode
and emits one parse warning per affected file. `crates/crapts/src/nesting.rs` runs
each file's parse and walks on a thread whose stack grows with the file, up to
1 GiB, and skips a file nested deeper than 1,000 levels with one warning, or
refuses it in strict mode. `attribute::attribute` assigns coverage
to the functions and supplies the scored rows, measured unit, scope diagnostics
and remaining warnings. `crates/crapts/src/signals.rs` measures structural signals
and records their source ranges during analysis. `cli/scoring.rs` calls
`run::PreparedReport::new` with those results and the crapts policy. Each
PR-comment fitting step calls `PreparedReport::write` on the same report. The absolute JSON counts and
`--fail-above` use every row that survives the allow patterns. The minimum,
top limit and sort control the displayed rows. Input errors precede opening the
destination. A successful flush returns the gate's status, 0 or 1. A command,
input or output error returns 2.

`Policy::signal_detail_hint` controls the optional signal guidance in a
summary. `Policy::signal_slice_hint` supplies the guidance when display limits
hide gated reasons. `Settings` carries the invocation's `pr_comment_marker` and
`repo_prefix` to `RenderOptions`. The prefix projects cwd-relative paths
into repository paths for source links, GitHub annotations and SARIF locations.
JSON rows and visible path labels stay relative to the invocation.

`--baseline <file>` is read after the coverage input and before any source is
parsed. Core `delta::load_crapts_baseline` admits it against the measured
coverage unit, and `BaselineFilter::prepare_crapts` drops rows outside
`Discovery.scope` or matching an allow pattern. It maps historical duplicate
members into the current directory and applies file scope and exclusions.
Only groups with at least two members in scope remain. A failed scope lookup is an
input error, so a row that cannot be checked never vanishes unreported.
`PreparedReport` evaluates `--fail-regression` before slicing the delta for display. A
cross-minor baseline's notice appears in the text, markdown and pr-comment
body. For json, github and shields it is written to stderr after the report
flushes.

`--base <rev>` compares the working tree with the merge base of `<rev>` and
`HEAD`. `--base`, `--baseline` and `--format` are flags only, so the SARIF,
companion and leading-dash refusals run before the worktree probe. After
baseline admission, `changed::select` resolves `HEAD` then the revision,
refuses unmerged index entries, lists changes, places each side against the
scored file set (the head side by discovery, the base side by its spelling
alone), reads hunks and base blobs, and analyzes every eligible side with
`Mode::Strict`, base before head, in discovery's display order. The ordinary
pass reuses those strict head analyses and never decodes a skipped head
side. `changed::matching` pairs base and head rows in four stages,
`changed::verdict` applies the touch rule and the verdict table, and
`changed::section::ChangedSection` is the `changed` section: JSON in
changed-v1 order, and text for human, markdown, pr-comment and github.
`Settings.fail_sections` is the effective `fail-changed`, which stays dormant
without `--base`. Rows carry `fingerprint`, which `CraptsV1` writes and
`CargoCrapV1` drops. The report is rendered in memory before `--output`
opens, and a pr-comment body is fitted to GitHub's 65,536 UTF-16 code units:
complete report, score summary, fewer duplicate rows, then fewer changed rows.
An explicit `--summary` reduces only duplicate rows. If the smallest body
still exceeds the limit, the command exits 2.

## Key design decisions

- Coverage is computed by intersecting AST-derived line spans (from complexity pass) with `DA` records in the LCOV file. Function-level LCOV records (`FN`/`FNDA`) are intentionally ignored because they only give the start line, not the end.
- `--missing pessimistic` (default) treats functions with no coverage data as 0% covered. That is the right default for CI gates: unmatched files are a red flag, not a silent pass.
- Files that fail to parse during `analyze_tree` emit a warning to stderr and are skipped, to avoid aborting a CI run over a single corrupt file.
- `tests/**`, `benches/**`, and `examples/**` are excluded by default (spec 14). The defaults are ordinary exclude globs prepended during effective-exclude assembly in `main.rs`. `analyze_tree` knows nothing about them. `--no-default-excludes` empties the list; the `default-excludes` config key replaces it wholesale; `exclude`/`--exclude` always append.
- Baseline entries are filtered through the current run's exclude/allow filters before `compute_delta` (spec 18, `BaselineFilter` in `core/run.rs`) so changing the exclusion set between runs doesn't flood `removed` or produce phantom pass-2 moves.

## Tests

- Unit tests live in each module (`#[cfg(test)]` blocks in `src/*.rs` and `core/*.rs`).
- `crates/cargo-crap-core/tests/acceptance.rs` calls the core as an external crate. Root tests cannot reach the core's `#[cfg(test)]` helpers. The core's property seeds live under `crates/cargo-crap-core/proptest-regressions/`, and `tests/workspace.rs` lists every seed file of all three packages. An integration test's seeds sit where proptest writes them, beside it as `tests/<name>.proptest-regressions` or, for a directory target `tests/<name>/main.rs`, under `tests/proptest-regressions/`, and are listed too.
- CLI integration tests live in `tests/cli.rs` and exercise the binary end-to-end via `assert_cmd`.
- The integration test in `tests/integration.rs` exercises the full pipeline against `tests/fixtures/sample_project/` and is the end-to-end check for path matching across the complexity/coverage boundary. `tests/cli.rs::ambiguous_lcov_suffixes_bind_deterministically` pins the longest-suffix rule.
- The fixture includes a deliberate relative-path LCOV file to exercise suffix matching.
- crapts tests live in `crates/crapts/tests/` by topic, with the documentation checks in `crates/crapts/tests/docs.rs`.

## Keeler workflow

This project follows the Keeler spec-first, test-driven workflow:

@.claude/keeler.md

Installed version: **0.4.0** (the marker lives at the top of
`.claude/keeler.md`). Graph mode is installed and works here: `just
keeler-graph / keeler-fan-out / keeler-spawn / keeler-status / keeler-resume /
keeler-branch / keeler-land`, plus `scripts/keeler-graph.sh` and
`/keeler:graph`.

Local deviations from a stock Keeler install, all because this repo *is* the
CRAP tool:

- The `crap*` recipes run `cargo run --release --`, not the installed `cargo
  crap`, because gating on a released binary would score code that isn't the code
  under review.
- Keeler's `keeler.yml` workflow is not installed; `.github/workflows/ci.yml`
  already runs every Keeler gate plus an OS matrix, MSRV, `cargo audit`, and
  the Self-score baseline/badge/PR-comment pipeline. Its two graph-mode-only
  jobs, `branch-baseline` and `review-record`, gate `keeler/*` pull requests
  and have no equivalent there, so they are ported into `ci.yml` at the
  end of the file; re-port them when they change upstream. `just
  keeler-upgrade` will re-drop `keeler.yml`; delete it again.
- The gate table in `.claude/keeler.md` passes `--workspace` to clippy,
  nextest and the doc tests, because a bare cargo command at the root of
  this workspace skips `crates/cargo-crap-core`. `just keeler-upgrade`
  reinstalls that file: put the flag back afterwards.
- Some stock statements in `.claude/keeler.md` and `KEELER.md` do not hold
  here. They are corrected in this list, not in those files, because
  `just keeler-upgrade` reinstalls both:
  - Review leaves a record, `reviews/<spec-slug>/<task-id>.md`. The
    `review-record` job in `ci.yml` checks it on `keeler/*` pull requests,
    and `just keeler-land` refuses to clean up a ticked task without it.
    On the linear road nothing checks it.
  - `just keeler-land` refuses a recorded nonzero verdict, but a task with
    no `.keeler/runs/<slug>/<task>.exit` passes that check. Its worktree is
    still removed only when clean and merged, so check that a zero was
    recorded before relying on the cleanup.
  - No `crap-baseline.json` is committed. `just keeler-branch` skips the
    delta without it, and `just crap-delta-main` downloads CI's artifact
    for main instead.
  - `just cov` enforces 90% workspace line coverage, `just mutants-diff`
    mutates changed lines under `src/` and `crates/*/src/`, and the test
    and lint recipes also run with `--all-features`.
  - On a `keeler/*` or `feat/*` branch /keeler:mutants ticks the box only,
    and `just keeler-land` on main sets `Status: Implemented`.
- The justfile is tracked as `Justfile` (capital J) here, so anything reading
  it by path in CI must spell it that way. A case-insensitive filesystem
  hides the difference locally and git does not.
- The local `justfile` keeps its own `cov` / `crap*` / `dev*` recipes; only
  the `keeler-*` block and the `_main-ref` / `_spawn-preflight` helpers come
  from upstream. `set export` near the top is required by the graph recipes
  (parameters reach them as `$SPEC`, never spliced as `{{SPEC}}`). Do not
  drop it.
