# Changelog

This project follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `git::Repo::blobs` returns a `git::Blobs` reader that serves many blob reads
  through one `git cat-file --batch` process. A path with a line break, a NUL
  or a non-ASCII byte, a missing object, an unexpected reply or a reply that
  takes longer than 3 seconds falls back to `Repo::blob`, so bytes and errors
  match it. A batch that cannot start or stalls is not tried again by the same
  `Repo`. `Repo::changes` probes base sides for NUL bytes through one such
  reader.
- `git::Blobs::hunks` returns the hunks of `Repo::hunks` and reads the stored
  base it rebuilds a head from through the same batch reader.
- `CacheKey::with_identity` builds a triage cache key that also covers
  front-end identity fields, such as function names and positions, for
  excerpts that do not identify the functions they were taken from. An empty
  identity gives the `CacheKey::new` key, and `CacheKey::new` keys are
  unchanged ([#180](https://github.com/minikin/cargo-crap/issues/180)).

### Changed

- `paths::assign` and `paths::assign_by_key` index sources by their trailing
  path components instead of comparing every coverage key with every source.
  The index holds only the suffix lengths the keys need and is not built when
  every key resolves to a real file. In a release build, `assign_by_key` on
  8,000 relative paths now takes about 7 ms instead of 300 ms or more (best of
  7 runs). Bindings, tie groups and their order are unchanged.

### Fixed

- `git::Repo::hunks` numbers the head side of a change with a regular new side
  on the lines on disk. A tracked change keeps Git's own diff of the base with
  the working tree and aligns the working tree with the head that diff
  compared, rebuilt from the base blob and the patch. A reconciled pair
  compares the stored base blob with its working-tree bytes converted at the
  new path. Any hashing goes to a temporary object directory, so the
  repository's object store is unchanged, no smudge command runs and a failing
  required filter is an error. A reconciled file that vanished before its hunks
  are read is now `GitError::Io` naming the file, not `GitError::Failed`. The
  signature is unchanged
  ([#186](https://github.com/minikin/cargo-crap/issues/186)).
- On Windows, a cache read that is denied access while another writer
  replaces the entry is retried with a doubling pause for 62 ms in all, up
  from 8 ms, so a busy machine no longer reads a cached triage verdict as a
  miss.

## [0.3.0] - 2026-12-02

### Changed

- **Breaking library API.** `FileCoverage::coverage_in_span` now returns
  `Option<f64>`. It returns `None` when no LCOV `DA` records fall in the span,
  or when `start > end` or `start > u32::MAX`. Both `coverage_in_span` and
  `uncovered_ranges_in_span` clamp oversized `end` bounds to `u32::MAX` instead
  of wrapping or panicking.

### Fixed

- `parse_lcov` and `parse_lcov_with` now saturate repeated `DA` hit counts at
  `u64::MAX` instead of panicking in debug builds or wrapping a covered line to
  zero in release builds, matching `FileCoverage::merge_from`.
- `git::Repo` now passes `-l0` on rename diffs so a user `diff.renameLimit`
  setting cannot split renames into separate add and delete records, and passes
  `-c core.fsmonitor=false` so scanning a repository never runs a configured
  `fsmonitor` hook.
- Markdown, PR-comment, and signal-reason tables now escape pipes, backticks,
  and newlines in function names and file paths, and `SourceLinks`
  percent-encodes reserved characters in `commit_ref`. Delta renderers no
  longer panic when a caller-built `DeltaEntry` omits `delta`, and `--format
  github` no longer warns on every row when given a `NaN` threshold.

## [0.2.1] - 2026-11-25

### Fixed

- Exclude Windows reserved DOS device names (`con`, `prn`, `aux`, `nul`) from
  the `filter::based_tests` path-segment property test generator.

## [0.2.0] - 2026-11-25

### Added

- The optional `triage` feature enables the blocking HTTP client for TypeSafe
  and OpenAI. Both providers share verdict decoding and request budgets.
  `run_with_cache` accepts a front end's cache and warning handler.
- `cache::Retention` sets age and entry limits. Apply them with
  `Cache::with_retention` and run cleanup with `Cache::prune`.
- `delta::DuplicateHistory` and `CraptsBaseline::duplicate_history` expose
  saved groups and family fingerprints. `model::DuplicateContext` and
  `model::Family` record the producer's coordinates and numbered siblings.
  `novelty::compare_crapts` uses them to identify new, grown and resolved groups.
- `Scope::historical_path` maps saved paths into the current scope.
  `PreparedBaseline::duplicate_record` exposes the scoped history.
  `report::normalize_crapts_path` normalizes paths for crapts reports.
  `Format::carries_duplicates` identifies formats that show groups.
- `cache_file` exposes atomic replacement and read retries.
  `duplicates::fnv` supplies stable 64-bit FNV-1a hashes.
- `gate::GateOutcome.signal_regressions` reports the post-filter gated
  structural signal regression count (`Option<usize>`) when signals and a
  measured baseline are both present.
- Shared coverage, complexity scoring, and report rendering.

### Changed

- **Breaking library API.** `QuestionSet` fields are private. Construct one
  with `QuestionSet::new` and read it through `kind()`, `worth()` and
  `divergence()`. Providers can inspect question IDs, options and score levels.
- **Breaking library API.** Core 0.2.0 adds `CoverageKind::Unmeasured` and
  marks the enum `#[non_exhaustive]`. Downstream matches need a wildcard arm.
- **Breaking library API.** `RenderExtras::duplicate_context` carries the
  producer's duplicate history metadata. `RenderExtras::duplicate_row_limit`
  and `RenderOptions::duplicate_row_limit` cap PR comment rows while keeping
  full group and budget counts. Set these fields to `None` in existing literals.
- `Excerpts.locations` accepts explicit source locations for both sides.
  Set `locations: None` in existing literals to use the members' line ranges.

[Unreleased]: https://github.com/minikin/cargo-crap/compare/cargo-crap-core-v0.3.0...HEAD
[0.3.0]: https://github.com/minikin/cargo-crap/compare/cargo-crap-core-v0.2.1...cargo-crap-core-v0.3.0
[0.2.1]: https://github.com/minikin/cargo-crap/compare/cargo-crap-core-v0.2.0...cargo-crap-core-v0.2.1
[0.2.0]: https://github.com/minikin/cargo-crap/releases/tag/cargo-crap-core-v0.2.0
