# Why coverage can be skipped

[`--coverage-plan`](../guides/changed-gate.md#skipping-coverage-runs) says that
a pull request passes before any test has run. This page shows why that answer
is certain and not a guess.

## The score has a lowest and a highest value

The [CRAP score](crap-metric.md) depends on two numbers: the complexity `c` of
a function and the share `u` of its lines that no test runs. `u` is 0 at 100%
coverage and 1 at 0% coverage.

```text
score = c² × u³ + c
```

Complexity comes from the source, so it is known at once. Only `u` needs a
coverage run, and `u` is always between 0 and 1. `c²` is never negative and `u³`
grows with `u`, so the score can only grow as `u` grows. That puts it between
its values at the two ends:

```text
u = 0, everything tested:  c² × 0 + c = c
u = 1, nothing tested:     c² × 1 + c = c² + c

c  ≤  score  ≤  c² + c
```

## Three cases

A function passes when its score is at or below the threshold `T`. Compare `T`
with the two ends:

| Case | Meaning |
|---|---|
| `c² + c ≤ T` | Even the highest score passes. **Coverage cannot change it.** |
| `c ≤ T < c² + c` | The threshold lies inside the range. **Coverage decides.** |
| `c > T` | Even the lowest score fails. **Coverage cannot change it.** |

The diagram shows the range for each complexity at the default threshold of 30.
A bar starts at the score with 100% coverage and ends at the score with none:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://github.com/minikin/cargo-crap/raw/HEAD/docs/assets/score-range-dark.svg?sanitize=true">
  <img src="../assets/score-range.svg" alt="Score range by complexity at threshold 30. The bars for complexity 1 to 5 stay at or below 30, the bars for 6 to 30 cross it, and the bars from 31 on lie above it.">
</picture>

- Complexity 5 scores at most 5² + 5 = 30, so it always passes.
- Complexity 6 scores at most 6² + 6 = 42, so coverage decides.
- Complexity 31 scores at least 31, so it always fails.

The limits move with the threshold:

| Threshold | Always passes | Coverage decides | Always fails |
|---:|---:|---:|---:|
| 15 | 1 to 3 | 4 to 15 | 16 or more |
| 30 | 1 to 5 | 6 to 30 | 31 or more |
| 50 | 1 to 6 | 7 to 50 | 51 or more |
| 100 | 1 to 9 | 10 to 100 | 101 or more |

Solving `c² + c = T` gives the largest complexity that always passes:

```text
c = (√(1 + 4T) − 1) / 2        for T = 30: (√121 − 1) / 2 = 5
```

## How much coverage the middle case needs

When coverage decides, the same formula gives the least coverage that passes.
Solve `c² × u³ + c = T` for `u`:

```text
u = ∛((T − c) / c²)
coverage needed = 100% × (1 − u)
```

At threshold 30, rounded up:

| Complexity | Coverage needed |
|---:|---:|
| 6 | 12.7% |
| 10 | 41.6% |
| 15 | 59.5% |
| 20 | 70.8% |
| 25 | 80.0% |
| 30 | 100% |

## From one function to a pull request

The [changed-function gate](../guides/changed-gate.md) judges each function the
pull request adds or edits on its own, and passes when none of them fails. So:

- **All of them always pass:** the gate passes, whatever the coverage. The plan
  exits 0 and CI can skip the coverage run.
- **At least one always fails:** the gate fails, whatever the coverage.
- **Otherwise:** the coverage is needed.

One function in the middle case is enough to bring back the whole coverage run.

With [`fail-changed-over = false`](../guides/changed-gate.md#sparing-old-code)
an edited function fails only if its complexity rose too. Complexity comes from
the source on both sides, so a function whose complexity did not rise passes for
certain, and the three cases apply only to the others.

## A function without coverage data

A coverage file can miss a function. `--missing` says what happens then, and
every choice keeps a "pass" certain:

- `pessimistic`, the default, counts it as 0% covered, and `optimistic` as
  100%. Both are ends of the range above.
- `skip` leaves the function out, so it cannot fail the gate. It can also hide
  one that always fails, so under `skip` the plan asks for coverage there.

## What it does not say

- It covers the CRAP score alone. The tests can still fail, so run `cargo test`
  as usual.
- It covers the functions the pull request adds or edits, not the rest of the
  project.
- "Always passes" means that the score stays at or below the threshold. It does
  not mean that the function needs no tests.

[How much time the plan saves](../benchmarks.md) measures it on ten projects.
There, 100 pull requests were run with and without the skip, and both ways gave
the same verdict every time.
