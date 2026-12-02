# Spec 62: Functions with no instrumented lines have missing coverage

**Status:** Implemented
**Effort:** Small
**Module:** `crates/cargo-crap-core/src/coverage/lcov.rs`, `src/merge.rs`

## Context

When `rustc -C instrument-coverage` compiles a file, functions excluded by `#[cfg]` (such as `#[cfg(windows)]` on Linux or a disabled Cargo feature) produce no `DA` records, while compiled functions in the same file produce an `SF` record and their own `DA` lines. Empty bodies, declarative bodies, `const fn` items, unmonomorphized generics, and unused trait default methods all emit `DA` records when compiled.

`merge` currently applies `--missing` only when the file itself has no matching `SF` record. Inside a matched file, `FileCoverage::coverage_in_span` returns `100.0` for a span with zero `DA` records. A `#[cfg(windows)]` function in `src/windows.rs` gets `coverage: null` and obeys `--missing`, while the same function in `src/lib.rs` reports `100.0%` coverage (`CRAP = CC`) under `pessimistic`, `optimistic`, and `skip`.

Treating a span with zero `DA` records as missing coverage (`None`) makes function scoring independent of whether neighboring functions in the same file were compiled. Cross-platform projects running single-OS coverage can either merge LCOV across targets or pass `--missing skip` to omit uncompiled functions everywhere.

Rejected: scoring an empty span in a matched file as `Some(0.0)` (as `crapts` does for JavaScript and TypeScript, which have no conditional compilation). `Some(0.0)` claims the function was instrumented and missed, and prevents `--missing skip` and `--missing optimistic` from handling `#[cfg]`-disabled code.

---

## Acceptance Tests

### Scenario: An uninstrumented function in a matched file follows the pessimistic default

```
Given `src/lib.rs` with `covered` (lines 1-7, CC 2, 4 of 5 DA lines hit) and `windows_only` (lines 10-17, CC 5, zero DA lines)
When  I run `cargo crap --lcov lcov.info`
Then  `windows_only` has coverage `null`, CRAP 30.0, and no uncovered ranges
And   `covered` has coverage 80.0% and CRAP 2.0
And   scope diagnostics report 1 analyzed file, 1 matched file, and 0 source-only files
```

### Scenario: `--missing optimistic` scores an uninstrumented function in a matched file at 100% while keeping coverage null

```
Given `src/lib.rs` with `covered` (lines 1-7, CC 2, 4 of 5 DA lines hit) and `windows_only` (lines 10-17, CC 5, zero DA lines)
When  I run `cargo crap --lcov lcov.info --missing optimistic --format json`
Then  `windows_only` has `"coverage": null`, `"crap": 5.0`, and no `"uncovered"` key
```

### Scenario: `--missing skip` drops only the uninstrumented function from a matched file

```
Given `src/lib.rs` with `covered` (lines 1-7, CC 2, 4 of 5 DA lines hit) and `windows_only` (lines 10-17, CC 5, zero DA lines)
When  I run `cargo crap --lcov lcov.info --missing skip --format json`
Then  `entries` contains only `covered`
And   `diagnostics.matched_files` is 1 and `diagnostics.source_only.count` is 0
```

### Scenario: Coverage outside a function's span never changes that function's row

```
Given any function spanning `[start..=end]`, any `MissingCoveragePolicy`, and any LCOV `DA` records strictly outside `[start..=end]`
When  `merge` scores the function against a matched file holding those outside `DA` records
Then  its presence, `coverage`, `crap`, and `uncovered` equal scoring the same function with no matching LCOV file
```

---

## Tasks

- [x] **T1 - Return `None` for uninstrumented spans and wire through `merge`.** Scenarios: _An uninstrumented function in a matched file follows the pessimistic default_, _`--missing optimistic` scores an uninstrumented function in a matched file at 100% while keeping coverage null_, _`--missing skip` drops only the uninstrumented function from a matched file_, _Coverage outside a function's span never changes that function's row_. Tests: unit + property + acceptance.

---

## Implementation Notes

- **Breaking library API (`cargo-crap-core` `0.3.0`).** Change `FileCoverage::coverage_in_span(&self, start: usize, end: usize) -> Option<f64>` to return `None` when `self.lines.range(start..=end)` yields no entries, and `Some(pct)` otherwise without allocating an intermediate `Vec`.
- In `src/merge.rs`, compute `let cov = hit.and_then(|data| data.coverage_in_span(fc.start_line, fc.end_line));`. `uncovered` stays empty via `uncovered_ranges_in_span`.
- Property invariant: for any function and policy, `merge` with a matched `FileCoverage` containing zero `DA` entries in `start_line..=end_line` yields the same row (or absence under `Skip`) as `merge` with an empty coverage map.
- Re-record `tests/snapshots/golden__p_lcov_no_da_in_span.snap` (`trivial` has no `DA` in `p_no_da_in_span.info`, so its coverage cell becomes the missing-coverage dash and its CRAP becomes `2.0`). Update `docs/troubleshooting.md`, `docs/reference/cli.md`, `CHANGELOG.md`, and `crates/cargo-crap-core/CHANGELOG.md`.

### Non-goals

- `#[cfg]` blocks inside an otherwise compiled function: the enclosing function's span still holds `DA` records from the active arm, and `syn` does not evaluate `cfg` predicates.
- `crapts`: JavaScript and TypeScript have no conditional compilation, and Spec 52 keeps its own matched-file attribution rule.
