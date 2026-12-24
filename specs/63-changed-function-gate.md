# Spec 63: Changed-function gate (`--base`, `--fail-changed`)

**Status:** Implemented
**Effort:** Medium
**Module:** `src/changed.rs` (new), `src/main.rs`, `src/config.rs`, `src/tool.rs`, `crates/cargo-crap-core/src/{run,report}.rs`, `schemas/{changed-v1,report-v1,delta-v2}.json`

## Context

[Issue #205](https://github.com/minikin/cargo-crap/issues/205): cargo-crap cannot limit its gate to the functions a branch edits. `--fail-above` scores the whole tree, so legacy code fails it. `--baseline --fail-regression` needs a stored report and misses two cases: a new function, and an edited function that improves but stays above the threshold, such as 40 to 35 at `--threshold 15`.

`--base <rev>` compares the working tree with the merge base of `<rev>` and `HEAD`, and selects every scored function whose own lines the diff touches. `--fail-changed` exits 1 when a selected function scores above the threshold. Staged, unstaged and untracked edits count.

Decisions:

- **Head side only.** The rule asks whether a touched function is above the threshold, not whether it got worse. That needs no base-side parse, row pairing or fingerprint, which make up most of the crapts gate (spec 55).
- **Stricter than crapts by default.** In crapts, `--fail-changed` passes an edited function that was already above the threshold unless `fail-changed-over = true`. Here every touched function above the threshold fails, as the issue asks. The guide states the difference.
- **An unparsable changed file is an error.** An ordinary run warns and skips it, which would let a gate pass on code it never read.
- **Display limits never narrow the changed section.** `--top` and `--min` shape the main table only.

---

## Acceptance Tests

`fn name(k)` is a function whose body is `k - 1` lines `if x == i { return i; }` and a final `0`, so its CC is `k`. Without LCOV its CRAP is `k² + k`: 12 for CC 3, 20 for CC 4, 30 for CC 5. The repository has a commit `B` on `main` holding `src/lib.rs` with `fn hot(5)`, `fn edge(3)` and `fn cold(1)`, separated by blank lines. Branch `feat` starts at `B` and is checked out. Edits are uncommitted unless a scenario says otherwise. "The command" is `cargo crap --threshold 15 --base main`.

### Selection

### Scenario: Only functions the branch edits are selected

```
Given a commit on `main` after `B` that edits `cold`
And   a working tree that adds a branch to `edge`
When  I run the command with `--format json`
Then  `changed.entries` holds exactly `edge`, with cyclomatic 4 and crap 20
And   `changed.base.merge_base` is `B`
```

### Scenario Outline: Committed, staged, unstaged and untracked edits all count

```
Given `fn fresh(4)` in a new file `src/fresh.rs` that is <state>
When  I run the command with `--fail-changed`
Then  the process exits 1 and the changed section names `fresh`

Examples:
| state             |
| committed on feat |
| staged            |
| untracked         |
```

### Scenario Outline: An edit touches a function only inside its own lines

```
Given a working tree where <edit>
When  I run the command with `--format json`
Then  `changed.entries` names <functions>

Examples:
| edit                                                    | functions  |
| one line in the body of `hot` is replaced               | `hot`      |
| one `if` line of `hot` is deleted                       | `hot`      |
| the signature line of `hot` gains a parameter           | `hot`      |
| the blank line between `hot` and `edge` is deleted      | no function |
| a doc comment is added above `edge`                     | no function |
| one hunk replaces the last line of `hot` through the first line of `edge` | `hot` and `edge` |
```

### Scenario: A renamed file selects only its edited functions

```
Given `git mv src/lib.rs src/main.rs` and one edited line in `edge`
When  I run the command with `--format json`
Then  `changed.entries` holds exactly `edge`, in `src/main.rs`
```

### Scenario Outline: A diff without a scored function selects nothing and passes

```
Given a working tree where <edit>
When  I run the command with `--fail-changed`
Then  the process exits 0 and the changed section says no scored function was touched

Examples:
| edit                                           |
| nothing differs from `B`                       |
| only `README.md` is edited                     |
| only a function in a `#[cfg(test)]` module is edited |
| `src/lib.rs` is deleted and `src/other.rs`, unchanged, remains |
```

### Scenario: Changed Rust files outside the analyzed scope are listed

```
Given edits to `tests/api.rs` and to `src/lib.rs::cold`
When  I run the command with `--format json`
Then  `changed.entries` holds exactly `cold`
And   `changed.skipped` is `["tests/api.rs"]`
```

### Scenario: Workspace members are selected by the same diff

```
Given a workspace with members `one` and `two`, each with an edited `fn work(4)`
When  I run the command with `-p one --format json`
Then  `changed.entries` holds only `work` of crate `one`
And   `changed.skipped` lists the edited file of `two`
```

### Gate

### Scenario Outline: The gate fails exactly the touched functions above the threshold

```
Given a working tree that <edit>
When  I run the command with <flags>
Then  `changed.counts.fail` is <fail> and the process exits <code>

Examples:
| edit                                        | flags            | fail | code |
| adds a branch to `edge` (12 to 20)          | `--fail-changed` | 1    | 1    |
| adds a branch to `edge` (12 to 20)          | (none)           | 1    | 0    |
| removes a branch from `hot` (30 to 20)      | `--fail-changed` | 1    | 1    |
| edits a literal in `edge` (12)              | `--fail-changed` | 0    | 0    |
| edits a literal in `edge` (12)              | `--fail-changed --threshold 12` | 0 | 0 |
| edits a literal in `cold`                   | `--fail-changed` | 0    | 0    |
```

`hot` scores 30 in the last row and is untouched, so it does not fail the run.

### Scenario: Coverage counts toward a touched function's score

```
Given a working tree that adds a branch to `edge`
And   an LCOV file that covers every line of `edge`
When  I run the command with `--lcov lcov.info --fail-changed`
Then  `edge` has crap 4 and the process exits 0
```

### Scenario: Allowed functions are counted and never fail

```
Given a working tree that adds a branch to `edge`
When  I run the command with `--allow edge --fail-changed --format json`
Then  `changed.entries` is empty, `changed.counts.allowed` is 1 and the process exits 0
```

### Scenario: Functions dropped by `--missing skip` are counted

```
Given a working tree that adds a branch to `edge`, and an LCOV file without a record for `src/lib.rs`
When  I run the command with `--lcov lcov.info --missing skip --fail-changed --format json`
Then  `changed.entries` is empty, `changed.counts.missing_skipped` is 1 and the process exits 0
```

### Scenario: Display limits change neither the changed section nor the verdict

```
Given a working tree that adds a branch to `edge` and edits a literal in `cold`
When  I run the command with `--top 1 --min 25 --fail-changed --format json`
Then  `changed.entries` holds `edge` and `cold` and the process exits 1
```

### Scenario: The changed gate and the baseline gate trip independently

```
Given a baseline recorded at `B` and a working tree that appends `fn fresh(4)`
When  I run the command with `--baseline base.json --fail-regression` and again with `--baseline base.json --fail-changed`
Then  the first run exits 0 and the second exits 1
And   both reports carry the delta and the changed section
```

### Scenario: `fail-changed` in the config waits for `--base`

```
Given `fail-changed = true` in `.cargo-crap.toml` and a working tree that appends `fn fresh(4)`
When  I run `cargo crap --threshold 15` and then the command
Then  the first run exits 0 without a changed section and the second exits 1
```

### Errors

### Scenario Outline: A comparison that cannot be made exits 2 and leaves the output file alone

```
Given <setup> and an existing `out.json` holding `keep`
When  I run `cargo crap <args> --output out.json`
Then  the process exits 2, `out.json` still holds `keep` and stderr contains <detail>

Examples:
| setup                                  | args                         | detail                      |
| the repository                         | `--fail-changed`             | `--fail-changed requires --base` |
| the repository                         | `--base nope`                | `nope`                      |
| a directory outside any Git worktree   | `--base main`                | `--base needs a Git worktree` |
| a depth-1 clone without the merge base | `--base origin/main`         | `fetch-depth: 0`            |
| a conflicted, unstaged `src/lib.rs`    | `--base main`                | `src/lib.rs`                |
| the repository                         | `--base main --format sarif` | `SARIF does not support --base` |
```

### Scenario: A changed file that does not parse exits 2

```
Given a working tree whose `src/lib.rs` ends with an unclosed `fn broken() {`
When  I run the command
Then  the process exits 2 and stderr names `src/lib.rs`
```

### Scenario: An unchanged file that does not parse stays a warning

```
Given `src/old.rs` at `B` with an unclosed `fn broken() {`, and a working tree that edits `cold`
When  I run the command with `--fail-changed`
Then  the process exits 0 and stderr has one warning naming `src/old.rs`
```

### Output

### Scenario: The JSON report carries the changed object

```
Given a working tree that adds a branch to `edge`
When  I run the command with `--format json`
Then  `changed` has `base` (`rev`, `commit`, `merge_base`), `head` (`commit`, `dirty`), `threshold`, `entries`, `skipped` and `counts` (`touched`, `fail`, `allowed`, `missing_skipped`)
And   its entry has `file`, `function`, `line`, `end_line`, `cyclomatic`, `coverage`, `crap` and `verdict` `"fail"`
And   the report validates against `report-v1.json`, and a run with `--baseline` against `delta-v2.json`
```

### Scenario Outline: Text formats lead with the changed functions

```
Given a working tree that adds a branch to `edge`
When  I run the command with `--format <format>`
Then  <outcome>

Examples:
| format       | outcome |
| `human`      | a "Changed functions" table with `edge` precedes the usual table |
| `markdown`   | the same section precedes the usual table |
| `pr-comment` | the section follows the comment marker and lists at most 25 rows, failures first |
| `github`     | one `::warning` annotation says `edge` failed the changed gate |
| `shields`    | the badge equals the one from a run without `--base` |
```

### Scenario: A run without `--base` is unchanged

```
Given the spec 44 golden cases
When  they run with this feature built in
Then  every recorded output is byte-identical
```

### Scenario: The gate equals the threshold over touched rows

```
Given any generated head functions, any hunks and any finite threshold
When  the changed gate judges them
Then  it fails exactly when some touched function that is neither allowed nor skipped has a CRAP score above the threshold
And   touched equals the entries plus the allowed and skipped counts
```

---

## Tasks

- [x] **T1 - Report the walked and unparsable files, and select touched functions from the diff.** Scenarios: _Only functions the branch edits are selected_, _Committed, staged, unstaged and untracked edits all count_, _An edit touches a function only inside its own lines_, _A renamed file selects only its edited functions_, _A diff without a scored function selects nothing and passes_, _Changed Rust files outside the analyzed scope are listed_, _Workspace members are selected by the same diff_. Tests: unit + property (touch rule against a line-by-line model) + acceptance.
- [x] **T2 - Judge touched functions and trip the gate.** Scenarios: _The gate fails exactly the touched functions above the threshold_, _Coverage counts toward a touched function's score_, _Allowed functions are counted and never fail_, _Functions dropped by `--missing skip` are counted_, _Display limits change neither the changed section nor the verdict_, _The changed gate and the baseline gate trip independently_, _`fail-changed` in the config waits for `--base`_, _The gate equals the threshold over touched rows_. Tests: unit + property + acceptance. Needs: T1.
- [x] **T3 - Refuse a comparison that cannot be made.** Scenarios: _A comparison that cannot be made exits 2 and leaves the output file alone_, _A changed file that does not parse exits 2_, _An unchanged file that does not parse stays a warning_. Tests: acceptance. Needs: T1.
- [x] **T4 - Render the changed section.** Scenarios: _The JSON report carries the changed object_, _Text formats lead with the changed functions_, _A run without `--base` is unchanged_. Tests: unit + acceptance + the spec 44 goldens. Also the docs and changelogs. Needs: T2.

---

## Implementation Notes

- **Git.** Reuse `cargo_crap_core::git::Repo` (`open`, `resolve_commit`, `head`, `merge_base`, `unmerged`, `is_dirty`, `changes`, `blobs().hunks`). A head side with no regular base side counts as all lines added.
- **Touch rule.** A function owns lines `start_line..=end_line`, from its `fn` token to its closing brace. A hunk with added lines touches it when the ranges overlap. A deletion point after line `n` touches it when `start_line <= n < end_line`.
- **Selection precedes `merge`.** `CrapEntry` has no end line and `--missing skip` drops rows, so touched functions are taken from the `FunctionComplexity` list and matched to their scores by position, not by name. Two functions can share a name.
- **Analysis cache.** A file that fails to parse is only a warning today. The changed-file check needs the failed paths returned from the walk, whether or not the cache was used.
- **Report.** `src/changed.rs` implements `report::Section` with `Placement::Lead`. `EnvelopeKind::CargoCrapV1` refuses sections in JSON today. It gains an optional `changed` slot. `report-v1` and `delta-v2` describe it as an optional property, as specs 30, 36 and 43 did for theirs. Validators holding an older copy of those schemas reject the new property, but only on runs with `--base`.
- **Input order.** Flag errors precede any Git call, and every comparison error precedes opening `--output`.
- Update `docs/reference/{cli,config,exit-codes,output-formats}.md`, a changed-gate guide, the README comparison table and both changelogs.

### Non-goals

- Classifying a function as new, modified or worse, and any base-side analysis.
- Gating structural signals on changed functions. They keep their baseline gate.
- `--base` in the GitHub Action, which already runs the base commit.
- Running coverage. cargo-crap reads LCOV and never produces it.
- Deleting functions, or edits to attributes and doc comments outside a function's lines.
