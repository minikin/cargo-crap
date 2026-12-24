# Spec 67: Changed-function gate that spares old code (`fail-changed-over`)

**Status:** Implemented
**Effort:** Small
**Module:** `src/{changed,changed/section,plan,config,main}.rs`, `schemas/{changed-v1,coverage-plan-v1}.json`, `scripts/action/test.sh`, `action.yml` (one description)
**Needs:** Spec 63 (`--base`, `--fail-changed`), spec 64 (`--coverage-plan`).

## Context

`--fail-changed` fails every touched function above the threshold (spec 63). A one-line fix in an old function that was already above it therefore fails the pull request, or at least asks for a coverage run, even when the fix adds no complexity. Spec 64 already reports whether a function is `new` or `edited` and its complexity at the merge base, but neither changes the decision.

This spec adds an optional mode, set in `.cargo-crap.toml`:

```toml
fail-changed = true
fail-changed-over = false
```

| Touched function above the threshold | Default | `fail-changed-over = false` |
|---|---|---|
| new | fails | fails |
| edited, complexity rose | fails | fails |
| edited, complexity equal or lower | fails | reported as `over`, does not fail |

A function at or below the threshold passes in both. The plan follows the same rule, so an edited function whose complexity did not rise never needs coverage.

Decisions:

- **One rule for the gate and the plan.** Otherwise a plan of `pass` could be followed by a gate that fails.
- **The name and the `over` verdict come from crapts.** `fail-changed-over = false` is the crapts default (spec 55). In cargo-crap the default is `true`, which keeps today's behavior.
- **Config only, no flag**, as in crapts. The plan and the gate are two runs, and both read the same file. With a flag, one of them could miss it.
- **Complexity, not score.** The base score is unknown without base coverage. An edited function whose coverage fell passes as long as its complexity did not rise. `--baseline --fail-regression` catches that case.
- **An uncertain match counts as new.** The match is the one of spec 64: same file, same full name, once on each side. A function that was renamed or moved to another file fails above the threshold.
- **Specs 63 and 64 stay as written.** Spec 64 says that the decision ignores `change` and `base_cyclomatic`. That still holds for the default. This spec replaces it for `fail-changed-over = false`.

Rejected alternative: a separate, higher threshold for edited functions. It needs a second number, and an old function above that number would still fail on any edit.

**What it saves.** The plan of `main` at `8c878e5` was replayed on the 39 most recent first-parent commits that touch Rust files and have a parent in the clone, each against its parent. The new rule was applied to the JSON output:

| Threshold | No coverage run today | With this mode |
|---:|---:|---:|
| 15 | 14 of 39 | 21 of 39 |
| 30 | 18 of 39 | 26 of 39 |

---

## Acceptance Tests

The repository, `fn name(k)` and commit `B` are those of spec 63: `src/lib.rs` holds `hot` (CC 5), `edge` (CC 3) and `cold` (CC 1). Without LCOV a function of CC `k` scores `k² + k`. "The key" is `fail-changed-over = false` in `.cargo-crap.toml`, and it is set unless a scenario says otherwise. "The gate" is `cargo crap --threshold 15 --base main --fail-changed`. "The plan" is `cargo crap --threshold 15 --base main --coverage-plan`.

### Gate

### Scenario Outline: An edited function above the threshold fails only when its complexity rose

```
Given a working tree that <edit>
When  I run the gate with `--format json`
Then  the entry has verdict <verdict> and the process exits <code>

Examples:
| edit                                       | verdict | code |
| edits a literal in `hot` (30)              | `over`  | 0    |
| removes a branch from `hot` (30 to 20)     | `over`  | 0    |
| adds a branch to `hot` (30 to 42)          | `fail`  | 1    |
| adds a branch to `edge` (12 to 20)         | `fail`  | 1    |
| edits a literal in `edge` (12)             | `pass`  | 0    |
| appends `fn fresh(4)` (20)                 | `fail`  | 1    |
```

### Scenario Outline: Without the key every touched function above the threshold fails

```
Given <config> and a working tree that edits a literal in `hot`
When  I run the gate and then the plan
Then  the gate exits 1 and the plan says `hot` needs coverage and exits 1

Examples:
| config                                      |
| no `fail-changed-over` in the config        |
| `fail-changed-over = true` in the config    |
```

### Scenario Outline: A function without a certain match at the merge base counts as new

```
Given a working tree that <change>
When  I run the gate with `--format json`
Then  the entry for <function> has `change` <kind> and verdict <verdict>

Examples:
| change                                                      | function  | kind     | verdict |
| renames `hot` to `renamed`                                  | `renamed` | `new`    | `fail`  |
| moves `hot` to `src/other.rs`                               | `hot`     | `new`    | `fail`  |
| renames the file of `hot` with Git and edits a literal in it | `hot`    | `edited` | `over`  |
| edits a literal in `hot` and adds a second `hot` to the file | both     | `new`    | `fail`  |
```

### Scenario: A base file that does not parse makes its functions new

```
Given a merge base whose `src/lib.rs` ends with an unclosed `fn broken() {`
And   a working tree that removes `broken` and edits a literal in `hot`
When  I run the gate
Then  the process exits 1 and the changed section names `hot` as failing
```

### Scenario: Complexity is compared with the run's try weight

```
Given `try-weight = 0.0` in the config and a working tree that adds a `?` to a function of CC 5
When  I run the gate with `--format json`
Then  the entry has verdict `over` and the process exits 0
And   without `try-weight` in the config the verdict is `fail` and the process exits 1
```

### Scenario: The key alone turns no gate on

```
Given a working tree that appends `fn fresh(4)`
When  I run `cargo crap --threshold 15` and then `cargo crap --threshold 15 --base main`
Then  both runs exit 0, and only the second has a changed section
```

### Plan

### Scenario Outline: The plan asks for coverage only where the gate could fail

```
Given a working tree that <edit>
When  I run the plan with `--format json`
Then  `decision` is <decision> and the process exits <code>

Examples:
| edit                                                  | decision         | code |
| edits a literal in `hot`                              | `pass`           | 0    |
| removes a branch from `hot`                           | `pass`           | 0    |
| adds a branch to `hot`                                | `needs-coverage` | 1    |
| edits `hot` to CC 16                                  | `fail`           | 1    |
| appends `fn a(4)`                                     | `needs-coverage` | 1    |
| appends `fn a(16)`                                    | `fail`           | 1    |
| edits a literal in `hot` and appends `fn a(4)`        | `needs-coverage` | 1    |
```

### Scenario: An old function that always scores above the threshold needs no coverage

```
Given a merge base with `fn old(20)` and a working tree that edits a literal in `old`
When  I run the plan, and again with `--missing skip`
Then  both runs exit 0
```

### Scenario: The human plan claims no more than the gate checks

```
Given a working tree that edits a literal in `hot`
When  I run the plan
Then  the last line says that no coverage run is needed because no touched function can fail the gate
And   stdout does not say that no touched function can score above 15
```

### Scenario: A decided plan matches the gate with the key set

```
Given any generated touched functions with or without a base complexity, any finite threshold, any missing-coverage policy, any LCOV data and either value of the key
When  the plan and the gate judge the same functions with the same settings
Then  a plan of `pass` implies the gate passes
And   a plan of `fail` implies the gate fails
```

### Scenario: The key never makes the gate stricter

```
Given any generated touched functions, scores and finite threshold
When  the gate judges them with and without the key
Then  every function that fails with the key also fails without it
And   the functions that fail only without it are exactly those with verdict `over`
```

### Output

### Scenario: The JSON report explains each verdict

```
Given a working tree that edits a literal in `hot` and appends `fn fresh(4)`
When  I run the gate with `--format json`
Then  `changed.fail_changed_over` is false, `changed.counts.over` is 1 and `changed.counts.fail` is 1
And   `hot` has `change` `edited` and `base_cyclomatic` 5, and `fresh` has `change` `new` and `base_cyclomatic` null
And   the report validates against `report-v1.json`, and a run with `--baseline` against `delta-v2.json`
```

### Scenario: The JSON plan names the rule it used

```
Given a working tree that edits a literal in `hot`
When  I run the plan with `--format json`
Then  `fail_changed_over` is false and the entry for `hot` has `outcome` `pass` and `worst` 30.0
And   the document validates against `schemas/coverage-plan-v1.json`
```

### Scenario Outline: Text formats keep `over` apart from `fail`

```
Given a working tree that edits a literal in `hot` and appends `fn fresh(4)`
When  I run the gate with `--format <format>`
Then  <outcome>

Examples:
| format       | outcome |
| `human`      | the rows are `fresh` with `fail` and then `hot` with `over`, and the verdict line counts 1 of 2 failing and 1 over |
| `markdown`   | the same rows and counts |
| `pr-comment` | the same rows and counts |
| `github`     | one `::warning` annotation names `fresh` and none says that `hot` failed the changed gate |
```

### Scenario: A run without the key is unchanged

```
Given the spec 44 golden cases, and `--base` and `--coverage-plan` runs in human and JSON format
When  they run without the key, before and after this feature
Then  every output is byte-identical
```

### Action

### Scenario: The Action skips coverage for an edit that adds no complexity

```
Given the key in `.cargo-crap.toml` and the Action with `fail-changed: true`
And   a pull request that edits a literal in an untested function of complexity 6
When  the Action runs
Then  the step passes, the output coverage is "skipped" and the output changed is 0
And   without the key the output coverage is "ran", the output changed is 1 and the step fails
```

---

## Tasks

- [x] **T1 - Judge an edited function by whether its complexity rose.** Scenarios: _An edited function above the threshold fails only when its complexity rose_, _Without the key every touched function above the threshold fails_ (gate half), _A function without a certain match at the merge base counts as new_, _A base file that does not parse makes its functions new_, _Complexity is compared with the run's try weight_, _The key alone turns no gate on_, _The key never makes the gate stricter_. Tests: unit + property + acceptance.
- [x] **T2 - Plan with the same rule.** Scenarios: _The plan asks for coverage only where the gate could fail_, _Without the key every touched function above the threshold fails_ (plan half), _An old function that always scores above the threshold needs no coverage_, _The human plan claims no more than the gate checks_, _A decided plan matches the gate with the key set_. Tests: unit + property + acceptance. Needs: T1.
- [x] **T3 - Report the rule and the `over` verdict.** Scenarios: _The JSON report explains each verdict_, _The JSON plan names the rule it used_, _Text formats keep `over` apart from `fail`_, _A run without the key is unchanged_, _The Action skips coverage for an edit that adds no complexity_. Tests: unit + acceptance + the Action's shell tests. Also the docs and the changelog. Needs: T2.

---

## Implementation Notes

- **Shared rule.** One pure function decides whether a touched function is spared: it has a base complexity and its head complexity is not above it. `Verdict` gains `Over` for a spared function above the threshold. `Plan::new` maps a spared function to `Outcome::Pass` before it looks at the score bounds or `--missing`.
- **Exact comparison.** Complexity is `1 + decisions + weight × tries` on both sides, so equal counts give equal numbers and no tolerance is needed.
- **Base side.** `changed::base_complexities` already returns what the rule needs. With the key set, the gate and the human plan read it too. A base file Git cannot read exits 2, as in the JSON plan today. Without the key nothing more is read than now.
- **Test code.** The base side is analyzed with the run's own `include-tests` setting. A function that was test code at the merge base and is scored now has no match, so it counts as new.
- **Schemas.** `changed-v1` gains the optional `fail_changed_over`, `counts.over`, `change` and `base_cyclomatic`, and `over` in the `verdict` enum. `coverage-plan-v1` gains the optional `fail_changed_over`. All are written only with the key set. A validator that holds an older copy rejects them, as with the optional parts added by spec 63.
- **Action.** cargo-crap reads the key from the config by itself, so no script or input changes. The description of the `changed` output says "score above the threshold" and has to say "fail the changed-function gate".
- **Docs.** The rule and the comparison with crapts in `docs/guides/changed-gate.md`, the threshold math in `docs/explanation/skipping-coverage.md`, `docs/reference/{config,cli,exit-codes,json}.md`, the changelog and the config example in `src/config.rs`.
- **Verification.** Repeat the replay above with the finished binary and compare the counts.

### Non-goals

- Changing the default.
- A command-line flag or an Action input for the mode.
- Following a function through a rename or a move, as the fingerprints of crapts do.
- Failing an edited function because its coverage fell.
- Any change to crapts, `--fail-above`, `--fail-regression` or structural signals.
