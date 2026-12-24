# Troubleshooting

**The report shows missing coverage or 0%.** A dash in the coverage column
means the function's file matched no LCOV `SF` record or its span contained
no `DA` records. For example, a `#[cfg(windows)]` function has no line data
in a Linux coverage run. Use `--missing skip` to omit functions with missing
coverage, or merge LCOV reports across targets to include their line data.
Measured 0% means the span contains `DA` records and none of those lines ran.

If every function has missing coverage, check that you passed `--lcov` and
that coverage and analysis use the same scope. By default, missing coverage
is scored as 0%, giving `CC² + CC`. When the file sets diverge, such as a
single-crate coverage run analyzed as a workspace, `cargo-crap` prints
analyzed, LCOV and matched file counts to stderr with examples of files
present on only one side.

See [The path-matching problem](explanation/path-matching.md) for how coverage paths are matched to source files.

**My test helpers are not listed.** They are skipped on purpose. See
[What gets a score](reference/complexity.md).

**CC is higher than another tool reports.** Every `match` arm and every
`?` counts, and the same section explains why.

**`--baseline` reports functions as `removed` that clearly still exist.**
Baseline entries are filtered through the current run's exclusions and `-p`
selection before comparison, so neither causes it. A renamed function shows
as removed beside a `new` row, and so does a moved function whose match is
ambiguous, such as one of several same-named functions. A run with a
narrower `--path` than the baseline's leaves every function outside it
removed. Record the baseline with the run's own `--path`, or regenerate it
once. A baseline from 0.12.0 or older can also hold
[test code](reference/complexity.md) that 0.13.0 no longer scores. Regenerate
it once as well.
