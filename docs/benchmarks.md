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
| itertools | 100 | 87 (87%) | 74 (74%) |
| tokio | 100 | 82 (82%) | 72 (72%) |
| rayon | 100 | 77 (77%) | 67 (67%) |
| axum | 100 | 67 (67%) | 55 (55%) |
| fd | 100 | 62 (62%) | 53 (53%) |
| clap | 100 | 52 (52%) | 48 (48%) |
| ripgrep | 100 | 51 (51%) | 43 (43%) |
| hyper | 100 | 40 (40%) | 31 (31%) |
| bat | 100 | 40 (40%) | 31 (31%) |
| cargo-crap | 100 | 37 (37%) | 29 (29%) |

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
| itertools | 10 | 7 | 22 s (21–24) | 6.7 s (0–24) | 70% |
| tokio | 10 | 5 | 117 s (113–120) | 58 s (0–117) | 50% |
| rayon | 10 | 8 | 205 s (189–226) | 40 s (0–201) | 81% |
| axum | 10 | 8 | 26 s (23–29) | 5.6 s (0–28) | 79% |
| fd | 10 | 7 | 3.1 s (3–5) | 1.1 s (0–4) | 65% |
| clap | 10 | 3 | 52 s (24–56) | 36 s (0–57) | 31% |
| ripgrep | 10 | 3 | 11 s (11–12) | 7.9 s (0–12) | 29% |
| hyper | 10 | 4 | 32 s (30–34) | 19 s (0–34) | 40% |
| bat | 10 | 4 | 19 s (14–22) | 11 s (0–21) | 39% |
| cargo-crap | 10 | 1 | 92 s (5–224) | 90 s (0–224) | 2% |

<!-- /bench:own-step-cached -->

With nothing built:

<!-- bench:own-step-cold -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| itertools | 10 | 7 | 37 s (34–39) | 11 s (0–38) | 70% |
| tokio | 10 | 5 | 138 s (134–143) | 69 s (0–140) | 50% |
| rayon | 10 | 8 | 205 s (190–225) | 40 s (0–204) | 81% |
| axum | 10 | 8 | 64 s (60–67) | 13 s (0–68) | 79% |
| fd | 10 | 7 | 52 s (43–65) | 16 s (0–61) | 70% |
| clap | 10 | 3 | 106 s (57–115) | 73 s (0–115) | 31% |
| ripgrep | 10 | 3 | 19 s (17–21) | 13 s (0–20) | 29% |
| hyper | 10 | 4 | 47 s (44–49) | 28 s (0–49) | 40% |
| bat | 10 | 4 | 58 s (52–62) | 34 s (0–62) | 40% |
| cargo-crap | 10 | 1 | 141 s (37–274) | 134 s (0–276) | 5% |

<!-- /bench:own-step-cold -->

### Tests in the same step

The coverage run is the only run of the tests, so a plain `cargo test` has to
replace it. It must build the code too. In most of these projects the build is
most of the work, so little is saved. rayon is the exception: its tests take
about four times as long under coverage as without it.

With the dependencies already built:

<!-- bench:one-step-cached -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| itertools | 10 | 7 | 22 s (21–24) | 19 s (17–24) | 14% |
| tokio | 10 | 5 | 117 s (113–120) | 104 s (90–117) | 11% |
| rayon | 10 | 8 | 205 s (189–226) | 81 s (45–201) | 61% |
| axum | 10 | 8 | 26 s (23–29) | 24 s (21–28) | 6% |
| fd | 10 | 7 | 3.1 s (3–5) | 2.8 s (2–4) | 8% |
| clap | 10 | 3 | 52 s (24–56) | 51 s (24–57) | 3% |
| ripgrep | 10 | 3 | 11 s (11–12) | 11 s (9–12) | 5% |
| hyper | 10 | 4 | 32 s (30–34) | 32 s (29–34) | 2% |
| bat | 10 | 4 | 19 s (14–22) | 17 s (12–21) | 7% |
| cargo-crap | 10 | 1 | 92 s (5–224) | 93 s (5–224) | -1% |

<!-- /bench:one-step-cached -->

With nothing built:

<!-- bench:one-step-cold -->

| Project | Runs | Skipped | Before | Now | Saved |
|---|---:|---:|---:|---:|---:|
| itertools | 10 | 7 | 37 s (34–39) | 35 s (33–38) | 4% |
| tokio | 10 | 5 | 138 s (134–143) | 124 s (108–140) | 10% |
| rayon | 10 | 8 | 205 s (190–225) | 82 s (47–204) | 60% |
| axum | 10 | 8 | 64 s (60–67) | 63 s (60–68) | 1% |
| fd | 10 | 7 | 52 s (43–65) | 52 s (44–62) | 1% |
| clap | 10 | 3 | 106 s (57–115) | 107 s (58–115) | -0% |
| ripgrep | 10 | 3 | 19 s (17–21) | 18 s (16–20) | 3% |
| hyper | 10 | 4 | 47 s (44–49) | 47 s (43–50) | 1% |
| bat | 10 | 4 | 58 s (52–62) | 56 s (49–62) | 3% |
| cargo-crap | 10 | 1 | 141 s (37–274) | 141 s (37–276) | -0% |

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
- In every timed run, skipping coverage gave the same verdict as measuring it.
- One tokio test fails on the runner in every timed run, and one older hyper pull
  request has two failing tests, with coverage and without it alike.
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
