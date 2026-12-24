# Changed-function gate

*Since 0.12.0.* `--base` reports the functions a branch edits, and
`--fail-changed` fails the run when one of them scores above `--threshold`.
It needs the Git history and no stored baseline.

```bash
cargo llvm-cov --lcov --output-path lcov.info
cargo crap --lcov lcov.info --base main --fail-changed
```

```text
Changed functions against main (merge base 00208bdbf1de)
Verdict  Function  Location        CC  Coverage  CRAP
fail     parse     ./src/lib.rs:1  4   0.0%      20.0
pass     render    ./src/lib.rs:8  1   100.0%    1.0
1 of 2 touched functions score above 15.
Skipped: 1 changed Rust file outside the analyzed scope.
```

The usual report follows. `--fail-above` scores the whole tree, so old code
above the threshold fails it. `--fail-changed` leaves that code alone until
someone edits it.

## What counts as changed

The working tree is compared with the merge base of the revision and `HEAD`,
so commits that landed on `main` after the branch started do not count.
Staged, unstaged and untracked edits do.

A function is touched when an added or replaced line lies between its `fn`
line and its closing brace, or when a line was deleted from inside it. An
edit to a doc comment or an attribute above the `fn` line does not touch it.
Every function of a new file is touched, and a renamed file touches only the
functions edited in it.

Test functions have no score and are never listed. A changed `.rs` file that
the run does not analyze, because it is excluded, ignored or belongs to
another package, is counted under Skipped and named in the JSON report.

Only the repository that holds the workspace root, or `--path`, is compared.
Edits inside a Git submodule, or in a workspace member that lives in another
repository, are neither gated nor listed.

## The rule

A touched function fails when its score is above `--threshold`. It does not
matter whether the edit made it worse: taking a function from 40 to 35 at
threshold 30 still fails. This is stricter than `--fail-changed` in
[crapts](../crapts/guides/changed-gate.md), which passes an edited function
that did not become more complex unless `fail-changed-over` is set.
[Sparing old code](#sparing-old-code) gives cargo-crap the same rule.

Functions matched by `--allow`, or dropped by `--missing skip`, are counted
as not judged. `--top` and `--min` do not narrow the section.

To use the gate on every run with a base, set it in the config. It has no
effect without `--base`:

```toml
# .cargo-crap.toml
fail-changed = true
```

`--fail-changed` combines with `--baseline --fail-regression`. Each gate
trips on its own.

## Sparing old code

*Since 0.13.0.* A small fix in an old function that is above the threshold
fails the gate, even when the fix adds no complexity. To gate only what a
branch makes worse, set `fail-changed-over` to `false`:

```toml
# .cargo-crap.toml
fail-changed = true
fail-changed-over = false
```

| Touched function above the threshold | Default | `fail-changed-over = false` |
|---|---|---|
| new | `fail` | `fail` |
| edited, complexity rose | `fail` | `fail` |
| edited, complexity equal or lower | `fail` | `over` |

An `over` function is listed and does not fail the run:

```text
Changed functions against main (merge base 9a078b98afe7)
Verdict  Function  Location         CC  Coverage  CRAP
fail     fresh     ./src/lib.rs:19  4   0.0%      20.0
over     hot       ./src/lib.rs:1   5   0.0%      30.0
1 of 2 touched functions fails the gate at threshold 15. 1 over: above the threshold, but no more complex than before.
```

- A function counts as edited when the same file held exactly one function of
  the same name at the merge base, and still does. A renamed function, or one
  moved to another file, counts as new.
- Only complexity is compared. An edit that lowers a function's coverage
  passes. Add `--baseline --fail-regression` to catch that.
- `--coverage-plan` follows the same rule, so such an edit needs no coverage
  run.
- There is no flag for it. The plan and the gate are two runs, and this way
  both read the same setting.

## Skipping coverage runs

A coverage run takes minutes, and often cannot change the verdict. The score
of a function with complexity `c` lies between `c`, at full coverage, and
`c² + c`, at none. At threshold 30, a function of complexity 5 always passes
and one of complexity 31 always fails.
[Why coverage can be skipped](../explanation/skipping-coverage.md) has the math.

`--coverage-plan` applies this to the touched functions and exits 0 only when
all of them pass whatever their coverage:

```bash
cargo crap --base main --coverage-plan || {
    cargo llvm-cov --workspace --lcov --output-path lcov.info
    cargo crap --lcov lcov.info --base main --fail-changed
}
```

```text
Coverage plan against main (merge base 00208bdbf1de)
Outcome         Function  Location         CC  CRAP range
needs coverage  parse     ./src/lib.rs:25  6   6.0 to 42.0
1 of 2 touched functions needs coverage.
```

| Decision | Exit | Meaning |
|---|---|---|
| `pass` | 0 | `--fail-changed` passes whatever the coverage |
| `needs-coverage` | 1 | the coverage decides |
| `fail` | 1 | `--fail-changed` fails whatever the coverage |

An error exits 2, so the snippet above falls back to the full run then too.

`--format json` gives the decision as `decision` and each touched function in
`entries`. Two fields there compare the function with the merge base:

- `change` is `edited` when the same file held exactly one function of the same
  name, and still does. A file Git reports as renamed is the same file.
  Everything else is `new`, so a function that was only renamed, or moved to
  another file, is `new` too.
- `base_cyclomatic` is the complexity of an `edited` function at the merge
  base, and `null` for a `new` one.

They change the decision only with
[`fail-changed-over = false`](#sparing-old-code). An `edited` function whose
complexity did not rise then has the outcome `pass`, whatever its score.

- The answer holds for a gate run on the same sources with the same `--base`,
  `--threshold`, `--missing`, `fail-changed-over`, scope and allow patterns.
- It speaks for `--fail-changed` alone. `fail-above` and `fail-regression` can
  fail on functions the diff does not touch, so the plan refuses them.
- A passing plan does not replace the tests. Run `cargo test` as usual.
- Measure the whole workspace when coverage is needed. Coverage from
  `cargo llvm-cov -p <crate>` can score a function higher or lower: tests of
  another member may cover it, or another member may enable a feature that
  compiles more lines into it.
- Code for another platform, such as a `#[cfg(windows)]` module on a Linux
  runner, has no coverage data on any run and scores as uncovered.
  `--missing skip` leaves it out of the gate, with every other function that
  has no coverage data. Pass it to the plan too.
- cargo-crap never runs the coverage tool itself.

## In CI

The [GitHub Action](github-action.md#gating-only-the-changed-functions) runs
the plan and the gate with `fail-changed: true`. In a workflow of your own,
the merge base has to be in the clone, so fetch the full history:

```yaml
- uses: actions/checkout@v6
  with:
    fetch-depth: 0
- run: cargo crap --lcov lcov.info --base "origin/$GITHUB_BASE_REF" --fail-changed
```

`--format github` adds one annotation per failing function, and
`--format pr-comment` lists up to 25 touched functions, failures first.
`shields` output does not change, and `sarif` refuses `--base`.

## Errors

A comparison that cannot be made exits 2 and leaves an existing `--output`
file alone: an unknown revision, no Git worktree, a shallow clone without the
merge base, an unresolved merge, or a changed file that does not parse. An
unchanged file that does not parse is still only a warning.
