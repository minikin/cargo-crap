# Changelog

This project follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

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
