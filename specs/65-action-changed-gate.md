# Spec 65: The changed-function gate in the GitHub Action

**Status:** Implemented
**Effort:** Medium
**Module:** `action.yml`, `scripts/action/{lib,score,test,fixture}.sh`, `scripts/action/plan.sh` (new), `.github/workflows/action.yml`, `docs/guides/{github-action,changed-gate}.md`, `CHANGELOG.md`

## Context

On a pull request the Action runs the project's tests under coverage twice: once on the base commit to record a baseline, once on the pull request. Spec 63 can gate the edited functions with no baseline, and spec 64 can tell when even the remaining coverage run cannot change that verdict. The Action offers neither. Its `args` cannot carry the flags, because a gate that trips in the report run ends the step before the comment is posted.

Once this ships, one input turns both on:

```yaml
- uses: minikin/cargo-crap@v1
  with:
    fail-changed: true
```

| Coverage runs on a pull request | Today | `fail-changed: true` |
|---|---:|---:|
| the plan passes | 2 | 0 |
| the coverage decides, or a function fails whatever it is | 2 | 1 |

Decisions:

- **`fail-changed` takes the place of the regression gate unless both are asked for.** `fail-regression` keeps its meaning and is still on by default without `fail-changed`. Its default becomes empty, so the Action can tell a default from a request. With both on, the base commit is scored as today and nothing is skipped, since the plan does not speak for regressions.
- **A skipped coverage run also skips the tests the Action would have run.** This applies only to the new input, and the guide says to run `cargo test` in a step or job of its own.
- **A function that fails whatever the coverage still gets the coverage run.** The step fails either way, and the full report shows the author where coverage is missing.
- **The Action fetches missing history itself.** `actions/checkout` fetches one commit by default, which has no merge base.

Rejected alternatives:

- **A separate input for skipping.** The plan never disagrees with the gate, so the choice is only whether the Action should run the tests, which `cargo test` does faster.
- **Turning it on by default.** It would change what existing `@v1` users gate on and stop running their tests.

---

## Acceptance Tests

"The Action" runs on a pull request with `fail-changed: true` and the default threshold unless a scenario says otherwise.

### Scenario: A pull request whose verdict needs no coverage runs no tests

```
Given a pull request that edits one function of complexity 2
When  the Action runs
Then  the step passes
And   neither the project's tests nor cargo-llvm-cov's installation ran
And   the output coverage is "skipped" and the output changed is 0
And   the job summary and the comment say that no coverage run is needed
```

### Scenario: A pull request whose verdict depends on coverage runs it once

```
Given a pull request that adds a function of complexity 6 with no test
When  the Action runs
Then  the tests ran under coverage once, on the pull request only
And   the comment is posted and lists the function as failing
And   the output coverage is "ran" and the output changed is 1
And   the step then fails
```

### Scenario: A covered change passes after the coverage run

```
Given a pull request that adds a function of complexity 6 that tests fully cover
When  the Action runs
Then  the step passes
And   the output changed is 0
```

### Scenario: An untouched function above the threshold does not fail the step

```
Given a base commit that holds an untested function of complexity 6
And   a pull request that edits another function of complexity 2
When  the Action runs
Then  the step passes
```

### Scenario: A checkout of one commit is enough

```
Given a checkout made with fetch-depth 1
When  the Action runs
Then  it compares with the merge base of the pull request
And   the branch, the index and the edited files of the checkout are unchanged
```

### Scenario: A merge base that cannot be fetched fails the step

```
Given a base that names no commit on origin
When  the Action runs
Then  the step fails before any coverage run
And   the error names the base
```

### Scenario: Asking for both gates keeps the base-commit run

```
Given fail-regression: true
And   a pull request that raises an untouched function's score and edits a function of complexity 2
When  the Action runs
Then  the base commit was scored
And   the output coverage is "ran", regressed is 1 and changed is 0
And   the step fails
```

### Scenario: Another gate turned on keeps the coverage run

```
Given fail-above is true, as the input or in .cargo-crap.toml
And   a pull request that edits one function of complexity 2
When  the Action runs
Then  the output coverage is "ran"
```

### Scenario: A given LCOV file is used without a baseline

```
Given lcov names an LCOV file and baseline is not given
When  the Action runs
Then  the step scores with that file and gates the changed functions
And   no tests ran
```

### Scenario: A push without a base has nothing to compare with

```
Given a push run
When  the Action runs
Then  a notice says that fail-changed has no effect with nothing to compare with
And   the report is the one of a push without fail-changed
```

### Scenario: A release without the gate is refused

```
Given version names a cargo-crap release without --base
When  the Action runs
Then  the step fails before any coverage run
And   the error names that version and fail-changed
```

### Scenario: The gate's flags are refused in args

```
Given args holds --base main, --fail-changed or --coverage-plan
When  the Action runs
Then  the step fails before any coverage run
And   the error names the flag and the input to use instead
```

### Scenario: Without the input nothing changes

```
Given fail-changed is not given
When  the Action runs on a pull request
Then  the base commit is scored, the regression gate is on
And   the output changed is empty and the output coverage is "ran"
```

---

## Tasks

- [x] **T1 — Inputs and refusals.** `fail-changed`, the empty `fail-regression` default, the owned flags and the release check, shared by both steps. Scenarios: _A release without the gate is refused_, _The gate's flags are refused in args_, _Without the input nothing changes_. Tests: unit + end-to-end.
- [x] **T2 — The plan step.** Needs: T1. Scenarios: _A pull request whose verdict needs no coverage runs no tests_, _A checkout of one commit is enough_, _A merge base that cannot be fetched fails the step_, _Another gate turned on keeps the coverage run_, _An untouched function above the threshold does not fail the step_. Tests: end-to-end + workflow jobs.
- [x] **T3 — The gate in the score step.** Needs: T2. Scenarios: _A pull request whose verdict depends on coverage runs it once_, _A covered change passes after the coverage run_, _Asking for both gates keeps the base-commit run_, _A given LCOV file is used without a baseline_, _A push without a base has nothing to compare with_. Tests: end-to-end + workflow job.

---

## Implementation Notes

**Order of steps.** Install cargo-crap, then a new `Plan` step, then `cargo-llvm-cov` and `llvm-tools` only when the plan did not skip coverage, then `Score`, `Comment` and `Gate` as today. The plan step writes `skip=true` only when `cargo crap --coverage-plan` exits 0. Exit 1 and exit 2 both mean a full run, so a refusal of the plan (a gate in the config) and an error fall back to the run that reports them.

**The plan and the gate share their inputs.** Both get the same `args` that affect the verdict, the same config and the same resolved base commit. `--top`, `--min` and `--summary` are left out of the plan, which they do not affect.

**Skipped report.** `Score` writes the plan's text under one heading as the report. `crappy`, `regressed` and `signal-regressions` are empty, as nothing was scored. The comment keeps its marker, so a later full report replaces it.

**Gate.** `--base` goes to the report, badge and gate runs, `--fail-changed` to the gate run alone, whose status is held until the comment is posted. `changed` is `changed.counts.fail` of its JSON.

**History.** The base is resolved as today. When it and `HEAD` have no merge base in a shallow clone, fetch the missing history from `origin` and try once more. No working-tree file, index entry or branch changes.

**Tests.** `scripts/action/test.sh` covers the input parsing, the owned flags and the end-to-end cases on fixture repositories. `.github/workflows/action.yml` gets one job each for the skipped run, the failing run and the one-commit checkout.

### Non-goals

- The crapts Action, which has `fail-changed` already. It has no coverage plan.
- Skipping the coverage run for the regression gate.
- Running the project's tests without coverage.
- Duplicate candidates in the comment of a skipped run.
