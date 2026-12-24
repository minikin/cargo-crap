# Changelog

This project follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Changed

- crapts parses with oxc 0.164 instead of 0.159. The newer parser rejects more
  invalid syntax, such as a Unicode escape in a JSX name (`<a\u200Db />`) or
  `@(decorator)(args)`. A file that uses it gets a parse warning, and is an
  input error under `--base` when it changed. The wording of some parse
  warnings changed too.

## [0.2.0] - 2026-12-05

### Added

- `fail-changed-over = true` in `.crapts.toml` counts an `over` verdict as a
  changed failure, so `--fail-changed` fails on every edited function above
  the threshold. Verdicts, counts and the `changed` object stay the same, and
  the text and GitHub formats mark the extra failures. With the key set,
  `summary.changed_failures` and the Action's `changed` output can exceed
  `changed.counts.fail`
  ([#204](https://github.com/minikin/cargo-crap/issues/204)).

### Changed

- **Breaking library API.** `FileAnalysis` gains a public `git_lines: GitLines`
  field, and `Edits::Hunks` becomes `Hunks { hunks, lines }`. Both types are now
  `#[non_exhaustive]`. `GitLines` is exported from the crate root.
- crapts now parses and walks each file on its own thread, with a stack sized
  from the file's length between 64 MiB and 1 GiB. A file nested deeper than
  1,000 levels is skipped with the warning
  `<file>: nested deeper than 1,000 levels`, and a file that also fails to
  parse gets one warning naming both. Under `--base` the same file is an
  input error and the run exits 2. Long chains count as one level.
- `--duplicates` skips a pair whose size ratio is below `--dup-threshold`
  before comparing fingerprints. On a 15,782-function tree the comparison went
  from 7.9 s to 1.8 s of CPU time. The groups reported are unchanged.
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

- `--base --fail-changed` now intersects Git hunks with each function's lines
  in Git's numbering. A lone CR, U+2028 or U+2029 above a changed function no
  longer shifts it past its hunk and lets the gate pass
  ([#177](https://github.com/minikin/cargo-crap/issues/177)).
- Long left-nested binary chains, such as a 50,000-operand `+` chain, no longer
  overflow the stack in analysis or `--duplicates`
  ([#178](https://github.com/minikin/cargo-crap/issues/178)).
- `--baseline` now loads a delta report written with a negative `--threshold`.
  `schemas/crapts/delta-v1.json` drops its `threshold` minimum to match the
  absolute schema. NaN and infinities are still refused
  ([#179](https://github.com/minikin/cargo-crap/issues/179)).
- Long runs of `!`, `as`, `satisfies` and instantiation wrappers outside a
  binary chain no longer overflow the stack
  ([#189](https://github.com/minikin/cargo-crap/issues/189)).
- Long member, call, index, optional and tagged-template chains, such as
  `x.a.a.a` or `x()()()` with 200,000 links, no longer overflow the stack
  ([#193](https://github.com/minikin/cargo-crap/issues/193)).
- `--base` now passes `-l0` on Git rename diffs so a user `diff.renameLimit`
  setting cannot split renames into separate add and delete records, and passes
  `-c core.fsmonitor=false` so scanning a repository never executes a
  configured `fsmonitor` hook.
- Markdown, PR-comment, and signal-reason tables now escape pipes, backticks,
  and newlines in function names and file paths, and `SourceLinks`
  percent-encodes reserved characters in `--commit-ref`.
- crapts now clears inherited Git settings before running Git. Previously
  `GIT_GLOB_PATHSPECS` or `GIT_ICASE_PATHSPECS` made it exit 2, an invalid
  `GIT_REFERENCE_BACKEND` made discovery silently ignore `.gitignore`, and
  `GIT_SHALLOW_FILE` or `GIT_GRAFT_FILE` changed what `--base` compared
  against.
- A worktree probe that fails for any reason other than "not a Git
  repository" is now an input error. Previously discovery fell back to a plain
  filesystem walk without honoring `.gitignore`.
- `--base` now numbers the edited lines of a file under a clean filter or a
  line-ending conversion on the bytes on disk. A filter that turns one line
  into two no longer moves the hunk past a function appended at the end of the
  file, which used to leave a new function above the threshold out of
  `--fail-changed`
  ([#186](https://github.com/minikin/cargo-crap/issues/186)). An edit that the
  clean filter removes is no change, as `git diff` shows it. A file whose
  converted lines differ from the lines on disk, or one taken out of the index
  with `git rm --cached`, now needs a writable temporary directory.

## [0.1.0] - 2026-11-26

### Added

- Native JavaScript and TypeScript complexity and LCOV coverage analysis, with
  `--base` regression gating and saved baselines.
- Structural duplicate detection with `--duplicates`, with or without coverage,
  plus report comparison and budgeted TypeSafe or OpenAI triage.
- Prebuilt release archives, `@minikin_/crapts` npm packages, and the
  `minikin/cargo-crap/actions/crapts` GitHub Action.

[Unreleased]: https://github.com/minikin/cargo-crap/compare/crapts-v0.2.0...HEAD
[0.2.0]: https://github.com/minikin/cargo-crap/compare/crapts-v0.1.0...crapts-v0.2.0
[0.1.0]: https://github.com/minikin/cargo-crap/releases/tag/crapts-v0.1.0
