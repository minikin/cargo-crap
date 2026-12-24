# Command line

## Flags

| Flag                                                             | Default       | Purpose                                                              |
| ---------------------------------------------------------------- | ------------- | -------------------------------------------------------------------- |
| `--lcov <FILE>`                                                  | none          | LCOV file from `cargo llvm-cov` or `cargo tarpaulin`.                |
| `--path <DIR>`                                                   | `.`           | Root to walk for `.rs` files (respects `.gitignore`).                |
| `--threshold <N>`                                                | `30`          | Score above which a function is flagged.                             |
| `--min <SCORE>`                                                  | none          | Hide entries below this score.                                       |
| `--top <N>`                                                      | none          | Show only the N worst offenders.                                     |
| `--all-rows`                                                     | off           | Clear `--top` and `--min`, from the flags and from `.cargo-crap.toml`. |
| `--print-signal-regressions` | off | With `--baseline` and `--output`, write the full gated signal count to stdout as JSON. An unavailable comparison yields `null`. |
| `--sort {crap,file}`                                             | `crap`        | Final ordering of entries.                                           |
| `--missing {pessimistic,optimistic,skip}`                        | `pessimistic` | How to score a function with no coverage data.                       |
| `--exclude <GLOB>`                                               | none          | Skip files matching this pattern (repeatable).                       |
| `--no-default-excludes`                                          | off           | Analyze `tests/**`, `benches/**` and `examples/**` as well.          |
| `--include-tests`                                                | off           | Analyze test code as well: `#[test]`, `#[cfg(test)]` and `tests/**`. |
| `--allow <GLOB>`                                                 | none          | Hide matching functions from the report (repeatable).                |
| `--duplicates`                                                   | off           | Also report candidate duplicate functions.                           |
| `--dup-threshold <SCORE>`                                        | `0.82`        | Similarity at or above which a duplicate pair is reported.           |
| `--format {human,json,github,markdown,pr-comment,sarif,shields}` | `human`       | Output format.                                                       |
| `--summary`                                                      | off           | Print aggregate stats instead of the per-function table.             |
| `--workspace`                                                    | off           | Analyze every Cargo workspace member.                                |
| `-p, --package <NAME>`                                           | none          | Analyze only the named workspace member(s), repeatable.              |
| `--fail-above`                                                   | off           | Exit 1 if a shown function exceeds `--threshold`.                    |
| `--baseline <FILE>`                                              | none          | JSON from a previous `--format json` run; turns on delta mode.       |
| `--fail-regression`                                              | off           | Exit 1 if a score or a gated signal regressed since `--baseline`.    |
| `--base <REV>`                                                   | none          | Compare with the merge base of REV and HEAD; report edited functions. |
| `--fail-changed`                                                 | off           | Exit 1 if a function edited since `--base` exceeds `--threshold`.    |
| `--coverage-plan`                                                | off           | Report whether a coverage run can change the `--fail-changed` verdict. |
| `--show-unchanged`                                               | off           | Also list `Unchanged` rows in `--baseline` mode.                     |
| `--epsilon <VALUE>`                                              | `0.01`        | Tolerance of the regression detector.                                |
| `--jobs <N>`                                                     | host CPUs     | Cap parallel source-file analysis at N threads.                      |
| `--no-cache`                                                     | off           | Parse every file afresh; neither read nor write the analysis cache.  |
| `--output <FILE>`                                                | none          | Write output to FILE instead of stdout.                              |
| `--repo-url <URL>`                                               | none          | Repo base URL for clickable source links.                            |
| `--commit-ref <REF>`                                             | none          | Commit SHA or branch those links point at.                           |
| `--agent-guide`                                                  | off           | Print the [guide for coding agents](../agent-guide.md) and exit.     |

### Notes on flags

See [Output formats](output-formats.md) for the seven `--format` renderers.

`--exclude` and `--allow` hide code at different stages. `--exclude` skips
files at walk time, so they are never parsed, and `**` crosses directory
boundaries. Its globs are relative to `--path`. In `--workspace` and `-p`
mode they match a file's path below its member's directory and its path below
the workspace root, so both `src/generated/**` (in every member) and
`agent/**` (one whole member) work. An `--exclude` glob that excludes no file
gets a warning on stderr; the exit code does not change. `--allow` analyzes
the file and drops matching functions from the report. An `--allow` entry containing `/` or `**` is a path glob matched
against the file a function lives in (`src/generated/**`); anything else
matches the function name, where `*` crosses `::` (`Foo::*`). Both flags are
repeatable, and `--exclude` appends to the default exclusions instead of
replacing them.

`--sort crap` sorts by score descending, which reads best top-down. `--sort
file` sorts by `(file, function, line)` ascending, which is stable across
score changes, so a committed JSON baseline produces minimal diffs. `--top`
always selects the N highest-CRAP functions first, and `--sort` then reorders
what survived. The ordering applies to every format.

The `human` table shows every function above the threshold and only the 10
highest-scoring below it. `--top` or `--min` turns that cap off, and so does
`--show-unchanged` with `--baseline`. See
[The human table's cap](output-formats.md#the-human-tables-cap).

`--all-rows` is for a `--format json` baseline, which has to hold every
function: one missing from it reads as new, so a rise in its score is never
compared. The human table keeps its cap below the threshold.

With `--baseline`, `--top` and `--min` choose only the rows shown: the
comparison, the Removed list, the summary line and `--fail-regression`
still cover every function. See
[Regression gate](../guides/regression-gate.md). `--fail-above` is the
exception: it counts only the rows `--top` and `--min` leave. With
`[signals]` on, a gated signal that rose fails `--fail-regression` even
where no score moved. See [Structural signals](../explanation/signals.md).

`--base` compares the working tree, uncommitted and untracked edits
included, with the merge base of the revision and `HEAD`, and puts the
functions whose own lines changed ahead of the report. `--fail-changed`
fails the run when one of them scores above `--threshold`. With
`fail-changed-over = false` in the config, an edited function fails only if
its complexity rose too. `--top` and `--min` do not narrow that section, `sarif` refuses `--base`, and
`--fail-changed` needs it. See
[Changed-function gate](../guides/changed-gate.md).

`--coverage-plan` replaces the report with the answer to one question: can a
coverage run change what `--fail-changed` says? It needs `--base`, writes
`human` or `json`, and refuses `--lcov`, `--baseline`, `fail-above` and
`fail-regression`. Options that shape the report, such as `--top`,
`--summary` and `--duplicates`, have no effect on it. See
[Skipping coverage runs](../guides/changed-gate.md#skipping-coverage-runs).

`--summary` replaces the per-function table with the total, the crappy count
and the worst offender. Under `--workspace` or `-p`/`--package` it prints
the per-crate summary above that aggregate line. `json` and `github` stay machine-readable and are
unaffected.

See [Workspaces and changed-package CI](../guides/workspaces.md) for `--workspace` and `-p`/`--package`.

`--jobs` caps the source-file analysis pool, which matters in
memory-constrained CI and Docker environments. Without it, rayon sizes the
pool from the host. A `--jobs` of zero, a negative `--epsilon` and a
`--dup-threshold` outside `0.0..=1.0` are all rejected before analysis starts,
with exit code 2.

Inside GitHub Actions `--repo-url` defaults from `GITHUB_SERVER_URL` and
`GITHUB_REPOSITORY`, and `--commit-ref` from `GITHUB_SHA`. See
[PR comment bot](../guides/pr-comment.md).

Colour in the `human` and `--summary` formats is automatic: by default it
is enabled only when writing to a terminal, never into an `--output` file or
a pipe. Set `NO_COLOR=1` to disable colour unconditionally, or
`FORCE_COLOR=1` to force it on, into a pipe or an `--output` file too (e.g.
for `| less -R`). `NO_COLOR` wins when both are set.

## The `--missing` policy

Functions have missing coverage when their file has no matching LCOV `SF`
record or their span contains no `DA` records. This happens when `#[cfg]`
compiles a function out on the coverage target, when a function is marked
`#[coverage(off)]`, or when the coverage run measures only part of the
workspace. Choose one of three policies:

- **pessimistic** (default): treat as 0% covered. Surfaces unmapped code as
  a red flag. Correct for CI gates.
- **optimistic**: treat as 100% covered. Useful during local development
  when you're iterating on a specific module.
- **skip**: drop the row entirely.
