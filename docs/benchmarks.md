# How much time the plan saves

[`--coverage-plan`](guides/changed-gate.md#skipping-coverage-runs) tells whether
coverage can change the verdict on a pull request. When it cannot, CI skips the
coverage run. This page measures how often that happens and what it saves, on
merged pull requests of ten Rust projects.

## How often coverage is skipped

For each project, the plan ran on up to 100 of the latest merged pull requests
that change a Rust file. It ran at two CRAP thresholds: 30, the default, and
15, a strict one.

<!-- bench:rates -->

| Project | Pull requests | Skipped at 30 | Skipped at 15 |
|---|---:|---:|---:|
| ripgrep | 100 | 51 (51%) | 43 (43%) |

<!-- /bench:rates -->

## How long it takes

Up to ten of those pull requests, spread evenly over the list, were then run
twice at threshold 30:

- **Before:** always run the tests under coverage, then the gate.
- **Now:** run the plan first, and measure coverage only when it matters.

Each cell is the average, with the fastest and the slowest run in parentheses.
*Skipped* counts the timed runs where the plan skipped coverage. With ten runs
that share can differ from the one in the table above. *Saved* compares the
totals of all runs.

How much you save depends on where your tests run.

### Tests in a step of their own

CI already runs `cargo test` in another step or job, as the
[GitHub Action guide](guides/github-action.md#gating-only-the-changed-functions)
recommends. A skipped coverage run then costs only the plan. The time of
`cargo test` is the same before and now, so it is not counted.

With the dependencies already built, as a CI cache leaves them:

<!-- bench:own-step-cached -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| ripgrep | 10 | 3 | 11 s (11–12) | 7.9 s (0–12) | 29% |

<!-- /bench:own-step-cached -->

With nothing built:

<!-- bench:own-step-cold -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| ripgrep | 10 | 3 | 19 s (17–21) | 13 s (0–20) | 29% |

<!-- /bench:own-step-cold -->

### Tests in the same step

The coverage run is the only run of the tests, so a plain `cargo test` has to
replace it. It must build the code too, and that is most of the work, so little
is saved.

With the dependencies already built:

<!-- bench:one-step-cached -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| ripgrep | 10 | 3 | 11 s (11–12) | 11 s (9–12) | 5% |

<!-- /bench:one-step-cached -->

With nothing built:

<!-- bench:one-step-cold -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| ripgrep | 10 | 3 | 19 s (17–21) | 18 s (16–20) | 3% |

<!-- /bench:one-step-cold -->

## Method

- Every project ran on a GitHub-hosted `ubuntu-latest` runner with 4 cores. The
  processor model differs between runners, so compare the columns of one row,
  not two projects. Both sides of a row ran on the same machine, and which side
  went first alternated.
- The pull request is compared with the commit it was merged onto.
- Before is `cargo llvm-cov --tests` and `cargo crap --fail-changed`. The plain
  run is `cargo test --tests`. Doc tests are left out on both sides, because
  stable Rust cannot measure their coverage.
- Every project is built with `CARGO_INCREMENTAL=0` and Rust 1.96.0, except
  cargo-crap, which needs a newer one and is built with 1.98.0. The tests
  of older fd and ripgrep commits fail on later versions, where Cargo keeps its
  build files elsewhere.
- *Cached* means that the dependencies are built and every file of the project
  itself is compiled again. *Cold* means an empty build directory. Downloads
  are not counted.
- rayon is measured without `rayon-demo`, a graphical program that did not
  compile on the runner.

## Limits

- These are open-source libraries and command-line tools. A project with slow
  tests, or with larger pull requests, will see other numbers.
- One changed function that needs measuring brings back the whole coverage run.
- A project that measures coverage on every pull request anyway, for a badge
  for example, saves nothing.

## Run it yourself

```bash
just bench fd
```

This needs `just`, `gh`, `cargo-llvm-cov` and Python 3, and takes from minutes
to hours. It runs the code of the project it measures, so use a machine where
that is fine. The raw results behind this page are in
[`scripts/bench/results`](https://github.com/minikin/cargo-crap/tree/main/scripts/bench/results).
