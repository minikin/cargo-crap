# Changelog

This project follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- `fail-changed-over = true` in `.crapts.toml` counts an `over` verdict as a
  changed failure, so `--fail-changed` fails on every edited function above
  the threshold. Verdicts, counts and the `changed` object stay the same, and
  the text and GitHub formats mark the extra failures. With the key set,
  `summary.changed_failures` and the Action's `changed` output can exceed
  `changed.counts.fail`
  ([#204](https://github.com/minikin/cargo-crap/issues/204)).

### Changed

- **Breaking (crapts library):** `crapts::config::Config` gains
  `fail_changed_over` and `crapts::changed::section::Presentation` gains
  `fail_changed_over`. Struct literals must set the field or use
  `..Default::default()`, and exhaustive patterns must use `..`.
- Source files are read and analyzed on up to eight threads, capped at the
  host's parallelism, instead of one after another. Reports, warnings and the
  first input error are the same as before and arrive in discovery order. On
  a 12,831-file npm tree the analysis phase ran about six times faster.
- `--base` reads base blobs and their binary probes through `git cat-file
  --batch` instead of one Git process per blob. With 20 modified files a
  comparison now starts 35 Git processes instead of 73. Paths outside plain
  ASCII, a file taken out of the index and a `git` wrapper that holds its
  output until exit still use one process per blob.

### Fixed

- `--base` now numbers the edited lines of a file under a clean filter or a
  line-ending conversion on the bytes on disk. A filter that turns one line
  into two no longer moves the hunk past a function appended at the end of the
  file, which used to leave a new function above the threshold out of
  `--fail-changed`
  ([#186](https://github.com/minikin/cargo-crap/issues/186)). An edit that the
  clean filter removes is no change, as `git diff` shows it. A file whose
  converted lines differ from the lines on disk, or one taken out of the index
  with `git rm --cached`, now needs a writable temporary directory.

## [0.1.1] - 2026-12-02

### Fixed

- `--base` now passes `-l0` on Git rename diffs so a user `diff.renameLimit`
  setting cannot split renames into separate add and delete records, and passes
  `-c core.fsmonitor=false` so scanning a repository never executes a
  configured `fsmonitor` hook.
- Markdown, PR-comment, and signal-reason tables now escape pipes, backticks,
  and newlines in function names and file paths, and `SourceLinks`
  percent-encodes reserved characters in `--commit-ref`.

## [0.1.0] - 2026-11-26

### Added

- Native JavaScript and TypeScript complexity and LCOV coverage analysis, with
  `--base` regression gating and saved baselines.
- Structural duplicate detection with `--duplicates`, with or without coverage,
  plus report comparison and budgeted TypeSafe or OpenAI triage.
- Prebuilt release archives, `@minikin_/crapts` npm packages, and the
  `minikin/cargo-crap/actions/crapts` GitHub Action.

[Unreleased]: https://github.com/minikin/cargo-crap/compare/crapts-v0.1.1...HEAD
[0.1.1]: https://github.com/minikin/cargo-crap/compare/crapts-v0.1.0...crapts-v0.1.1
[0.1.0]: https://github.com/minikin/cargo-crap/releases/tag/crapts-v0.1.0
