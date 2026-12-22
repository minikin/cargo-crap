# Spec 64: Coverage plan for changed functions (`--coverage-plan`)

**Status:** Implemented
**Effort:** Small
**Module:** `src/plan.rs` (new), `src/main.rs`, `crates/cargo-crap-core/src/score.rs`, `schemas/coverage-plan-v1.json`
**Needs:** Spec 63 (`--base`, `--fail-changed`).

## Context

An instrumented build and test run takes minutes, while the complexity pass takes a fraction of a second. Often the coverage cannot change the verdict of the changed-function gate. CRAP never rises as coverage rises, so a function with complexity `c` always scores between `c` (full coverage) and `c² + c` (none):

| Worst case `c² + c` | Best case `c` | Meaning at threshold `T` |
|---|---|---|
| `<= T` | any | passes whatever the coverage |
| `> T` | `<= T` | needs coverage |
| `> T` | `> T` | fails whatever the coverage |

`--coverage-plan` applies this to the functions `--base` selects and reports whether a coverage run is needed. The caller decides what to run:

```bash
cargo crap --base main --coverage-plan || {
    cargo llvm-cov --workspace --lcov --output-path lcov.info
    cargo crap --lcov lcov.info --base main --fail-changed
}
```

Decisions:

- **cargo-crap does not run `cargo llvm-cov`.** It stays a reader of LCOV, independent of the coverage tool, test runner and feature flags.
- **Exit 0 means proven, and nothing else does.** "Needs coverage" exits 1 and an error exits 2, so the snippet above falls back to the full run in both cases.
- **No scoped coverage.** Coverage from `cargo llvm-cov -p <crate>` can differ from a workspace run in both directions. Another member may cover the function, or may enable a Cargo feature that compiles more lines into it. In a two-crate test with such a feature, one CC 10 function scored 10.0 under `-p` and 18.2 under `--workspace`, on either side of a threshold of 15. The plan names each function's crate but does not claim that running only that crate is enough.
- **No integer cutoff.** The rule evaluates the existing `crap` function at 0% coverage, so it needs no square root and handles fractional complexity from `try-weight`.
- **No fallback for macros, manifests or build scripts.** Complexity is read from source text, and a run with coverage reads the same text. Neither sees functions that a macro generates.

---

## Acceptance Tests

The repository, `fn name(k)` and commit `B` are those of spec 63. "The plan" is `cargo crap --threshold 15 --base main --coverage-plan`. At this threshold CC 3 (worst case 12) always passes, CC 4 (worst case 20) needs coverage and CC 16 always fails.

### Scenario Outline: The plan classifies each touched function

```
Given a working tree that appends <functions>
When  I run the plan with `--format json`
Then  `decision` is <decision>, the outcomes are <outcomes> and the process exits <code>

Examples:
| functions                 | decision         | outcomes                    | code |
| `fn a(3)`                 | `pass`           | a `pass`                    | 0    |
| `fn a(4)`                 | `needs-coverage` | a `needs-coverage`          | 1    |
| `fn a(15)`                | `needs-coverage` | a `needs-coverage`          | 1    |
| `fn a(16)`                | `fail`           | a `fail`                    | 1    |
| `fn a(3)` and `fn b(4)`   | `needs-coverage` | a `pass`, b `needs-coverage` | 1   |
| `fn a(4)` and `fn b(16)`  | `fail`           | a `needs-coverage`, b `fail` | 1   |
```

### Scenario Outline: The bound is exact at the threshold

```
Given a working tree that appends `fn a(<cc>)`
When  I run `cargo crap --base main --coverage-plan --threshold <threshold>`
Then  the process exits <code>

Examples:
| cc | threshold | code |
| 1  | 2         | 0    |
| 1  | 1.999     | 1    |
| 5  | 30        | 0    |
| 6  | 30        | 1    |
| 6  | 42        | 0    |
```

### Scenario: A diff without a scored function needs no coverage

```
Given a working tree that edits only `README.md`
When  I run the plan
Then  the process exits 0 and stdout says no coverage run is needed
```

### Scenario: Untouched functions do not ask for coverage

```
Given `hot`, whose worst case is 30, and a working tree that edits only `cold`
When  I run the plan
Then  the process exits 0
```

### Scenario: Allowed functions do not ask for coverage

```
Given a working tree that appends `fn a(4)`
When  I run the plan with `--allow a`
Then  the process exits 0
```

### Scenario: A configured try weight changes the bound

```
Given `try-weight = 0.0` in `.cargo-crap.toml` and a working tree that appends a function whose only decision points are six `?`
When  I run the plan
Then  the process exits 0
And   without the config key it exits 1
```

### Scenario: Under `--missing skip` no function fails without coverage

```
Given a working tree that appends `fn a(16)`
When  I run the plan with `--missing skip --format json`
Then  `decision` is `needs-coverage`
```

A function with no coverage data leaves the report under `skip`, so its failure is not certain.

### Scenario: The human plan names what needs coverage

```
Given a working tree that appends `fn a(3)` and `fn b(4)`
When  I run the plan
Then  stdout lists `b` with its location, CC 4 and score range 4.0 to 20.0
And   the last line says 1 of 2 touched functions needs coverage
```

### Scenario: The JSON plan is versioned and names crates

```
Given a workspace whose member `one` gains `fn a(4)`
When  I run the plan with `--workspace --format json`
Then  the document validates against `schemas/coverage-plan-v1.json`
And   the entry for `a` has crate `one`, `best` 4.0 and `worst` 20.0
```

### Scenario Outline: An entry tells a new function from an edited one

```
Given commit `B` with `fn old(20)` in `src/lib.rs`
And   a working tree that <change>
When  I run the plan with `--format json`
Then  the entry for <function> has `change` <kind> and `base_cyclomatic` <base>

Examples:
| change                                                   | function | kind     | base |
| appends `fn a(16)`                                       | `a`      | `new`    | null |
| edits `old` to CC 21                                     | `old`    | `edited` | 20   |
| renames `old` to `renamed`                               | `renamed` | `new`   | null |
| moves `old` to another file                              | `old`    | `new`    | null |
| renames `src/lib.rs`'s module file and edits `old` in it | `old`    | `edited` | 20   |
| edits `old`, of which the base has two                   | `old`    | `new`    | null |
| edits `old` and adds a second `old` to the file          | both     | `new`    | null |
| edits `old`, in a file that does not parse at the base   | `old`    | `new`    | null |
```

A base function is matched only when the file and the full name are the same and the name occurs once on each side. The base complexity uses the run's try weight. `decision`, `outcome` and the exit code do not depend on either field.

### Scenario Outline: Options the plan cannot honour exit 2

```
Given the repository
When  I run `cargo crap --coverage-plan <args>`
Then  the process exits 2 and stderr names <named>

Examples:
| args                                             | named               |
| (none)                                           | `--base`            |
| `--base main --lcov lcov.info`                   | `--lcov`            |
| `--base main --baseline base.json`               | `--baseline`        |
| `--base main --fail-above`                       | `fail-above`        |
| `--base main` with `fail-above = true` configured | `fail-above`       |
| `--base main` with `fail-regression = true` configured | `fail-regression` |
| `--base main --format markdown`                  | `--format`          |
| `--base main --threshold nan`                    | `--threshold`       |
```

The plan speaks only for `--fail-changed`. The other two gates can fail on untouched functions, so exit 0 would promise too much.

### Scenario: A changed file that does not parse exits 2

```
Given a working tree whose `src/lib.rs` ends with an unclosed `fn broken() {`
When  I run the plan
Then  the process exits 2 and stderr names `src/lib.rs`
```

### Scenario: A decided plan always matches the gate

```
Given any generated touched functions, any finite threshold, any missing-coverage policy and any LCOV data
When  the plan and the changed gate judge the same functions with the same settings
Then  a plan of `pass` implies the gate passes
And   a plan of `fail` implies the gate fails
```

---

## Tasks

- [x] **T1 - Classify a function from its score bounds.** Scenarios: _The bound is exact at the threshold_, _Under `--missing skip` no function fails without coverage_, _A decided plan always matches the gate_. Tests: unit + property + acceptance.
- [x] **T2 - Plan the touched functions and exit on the decision.** Scenarios: _The plan classifies each touched function_, _A diff without a scored function needs no coverage_, _Untouched functions do not ask for coverage_, _Allowed functions do not ask for coverage_, _A configured try weight changes the bound_, _Options the plan cannot honour exit 2_, _A changed file that does not parse exits 2_. Tests: acceptance. Needs: T1.
- [x] **T3 - Render the plan.** Scenarios: _The human plan names what needs coverage_, _The JSON plan is versioned and names crates_. Tests: unit + acceptance. Also the docs, changelogs and the timing comparison. Needs: T2.
- [x] **T4 - Name the base side of each JSON entry.** Scenarios: _An entry tells a new function from an edited one_. Tests: unit + acceptance. Needs: T3.

---

## Implementation Notes

- `score.rs` gains a pure classifier over `crap(c, 0.0)`, `crap(c, 100.0)` and the threshold, compared with `Severity::classify`. The `skip` policy maps "fails" to "needs coverage".
- The overall decision is `fail` if any function fails, else `needs-coverage` if any needs it, else `pass`.
- The plan reuses spec 63's selection, so both runs pick the same functions. The promise holds while the sources, `--base`, scope, allow patterns and settings are the same in both runs.
- Only the JSON plan reads the base side, and only the files that hold a touched function, through the same `git cat-file --batch` session as the hunks. A file Git pairs as renamed is the same file.
- The plan never prints the ordinary report. `--output` is honoured. The duplicates pass does not run.
- **Verification.** Time the plan and the full coverage run on this repository for a small diff, and record the commands, hardware and medians in the pull request. A replay of the 41 most recent first-parent commits that touch Rust files found 15 (37%) that need no coverage at threshold 15 and 19 (46%) at threshold 30. In 13 of the 41, no scored function was touched.
- Document the exit codes, the shell snippet and the scoped-coverage caveat. State that a passing plan does not replace running the tests.

### Non-goals

- Running, scoping or choosing a coverage tool.
- Proving `--fail-above` or `--fail-regression`.
- Structural signals.
