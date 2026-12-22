# Guide for coding agents

Read this once, top to bottom, before you run anything. Since 0.12.0, `cargo crap --agent-guide` prints the copy that matches the installed version, with no network. It covers `cargo-crap` for Rust and `crapts` for TypeScript and JavaScript.

## What it does

cargo-crap gives every function a CRAP score, which is high when a function is complex and its lines are not covered by tests. It reads the source and a coverage file that another tool writes; it does not run tests itself. People use it to find where tests are missing, and in CI to stop a change that adds complex untested code.

Do not use it:

- to find bugs, or to prove that tests are good. Covered means "ran", not "checked".
- for languages other than Rust, TypeScript and JavaScript.
- when the tests do not pass. Fix or report that first.

The score is `CC² × (1 − coverage)³ + CC`. `CC` is the number of paths through the function. The default threshold is 30, and a score above it fails. So:

- CC 5 or less passes even with no tests.
- CC 6 to 30 can pass with enough coverage.
- CC above 30 fails whatever the coverage. Only splitting the function helps.

## Choose your path

| Situation | Do this |
|---|---|
| `cargo crap --version` prints a version | Skip to [Score the project](#2-score-the-project) |
| Existing Rust project | Start at step 1 |
| New Rust project | Create it with `cargo new`, write one function and one test, then start at step 1 |
| TypeScript or JavaScript | Go to [crapts](#typescript-and-javascript) |

Also look for `.cargo-crap.toml` and for `cargo crap` or `minikin/cargo-crap` in the CI files. If they exist, the project has already made its choices. Keep them.

## Steps for Rust

### 1. Install

Two tools are needed: cargo-crap, and cargo-llvm-cov, which measures coverage.

```bash
cargo install cargo-crap --locked
cargo install cargo-llvm-cov --locked
rustup component add llvm-tools-preview
```

Expect a minute or so for each install. Check:

```bash
cargo crap --version
cargo llvm-cov --version
```

Each prints a name and a version. `no such command` means the install failed or `~/.cargo/bin` is not on `PATH`.

Building needs Rust 1.88 or newer. For anything else:

| Platform | Without building |
|---|---|
| Linux x64 | `cargo-crap-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `cargo-crap-aarch64-unknown-linux-gnu.tar.gz` |
| macOS, Apple silicon | `cargo-crap-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `cargo-crap-x86_64-apple-darwin.tar.gz` |
| Windows x64 | `cargo-crap-x86_64-pc-windows-msvc.zip` |

The files are at `https://github.com/minikin/cargo-crap/releases/latest/download/<file>`, with checksums in `SHA256SUMS` beside them. Download both, check, then unpack:

```bash
base=https://github.com/minikin/cargo-crap/releases/latest/download
curl -fLO "$base/cargo-crap-x86_64-unknown-linux-gnu.tar.gz"
curl -fLO "$base/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS
tar xzf cargo-crap-x86_64-unknown-linux-gnu.tar.gz -C ~/.cargo/bin
```

The commands in this guide were run on Linux x64. The macOS, Windows and arm64 files were not run for it.

The check prints `OK`. If it does not, stop. On macOS use `shasum -a 256` in place of `sha256sum`. On Windows unpack `cargo-crap.exe` into a directory on `PATH`.

**No network, or a blocked host:** cargo-crap needs no network to run. Ask the person to copy the archive and `SHA256SUMS` from a machine that has access, then check and unpack as above. Do not look for another download site. With no coverage tool, `cargo crap` still runs without `--lcov`, but it then counts every function as 0% covered. Say so if you report those numbers.

### 2. Score the project

First add `lcov.info` to `.gitignore`: it is generated. Then run, from the project root:

```bash
cargo llvm-cov --lcov --output-path lcov.info
cargo crap --lcov lcov.info
```

In a workspace, add `--workspace` to both commands.

Expect a passing test run, then a table with the worst function first. `✗` is above the threshold. Check two things:

- `lcov.info` is new. If a test fails, cargo-llvm-cov writes no file, and an old one gives old scores.
- The table is not empty and coverage is not `—` everywhere. `No functions found.` still exits 0, so it is not a pass.

### 3. Do the task

**Lower a score.** Read the function. Write tests that call it and assert on results, for the branches that did not run. Test both sides of each limit, and use values that would give a different result if the code were wrong: `x + 0` hides a wrong sign. If CC is above 30, or the function does several jobs, propose a split. To see which lines did not run, read `uncovered` in the JSON:

```bash
cargo crap --lcov lcov.info --format json --output crap.json
```

Run step 2 again after every change to the code or the tests. Both commands, each time.

**Add a gate.** Ask first, see [Decisions](#decisions-that-need-a-person). Then pick one:

| Gate | Fails when | Command |
|---|---|---|
| Threshold | any function is above the threshold | `cargo crap --lcov lcov.info --fail-above` |
| Regression | a score rose since a saved report | `cargo crap --lcov lcov.info --baseline crap-baseline.json --fail-regression` |
| Changed functions, since 0.12.0 | a function edited on this branch is above the threshold | `cargo crap --lcov lcov.info --base main --fail-changed` |

- If functions are above the threshold today, the threshold gate fails at once. Use one of the other two. Do not raise the threshold.
- The regression gate alone does not fail for a new function, however high it scores. It only compares functions that are in the baseline. Record one with `cargo crap --lcov lcov.info --all-rows --format json --output crap-baseline.json`.
- Exit codes: 0 passed, 1 a gate failed, 2 the command could not run. Treat 2 as broken, never as a score.
- One gate can miss what another catches. The threshold gate and the regression gate work well together.

On GitHub, use the Action instead of your own script. It runs the tests, scores the base commit and the pull request, and comments the result:

```yaml
# .github/workflows/crap.yml
name: CRAP
on:
  pull_request:
permissions:
  contents: read
  pull-requests: write
jobs:
  crap:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v6
      - uses: minikin/cargo-crap@v1
        with:
          fail-regression: true       # a score rose
          fail-above: true            # a function is above the threshold
          args: --workspace           # only for a workspace
          coverage-args: --workspace  # only for a workspace
```

Leave out `fail-above` if a function is above the threshold today. You cannot run the Action locally, so tell the person two things: the first pull request is the real check, and a failing check blocks a merge only after they make it required in the branch settings. All inputs: <https://github.com/minikin/cargo-crap/blob/main/docs/guides/github-action.md>.

## A complete example

This was run on Linux with cargo-crap 0.12.0. Create a project:

```bash
cargo new --lib shipping
cd shipping
```

Put this in `src/lib.rs`:

<!-- example: src/lib.rs -->
```rust
/// The price in cents, or `None` when we do not ship there.
pub fn shipping_cost(weight_kg: u32, express: bool, country: &str) -> Option<u32> {
    let base = match country {
        "DE" => 500,
        "FR" | "ES" => 900,
        _ => return None,
    };
    let mut cost = base;
    if weight_kg > 10 {
        cost += 400;
    }
    if express {
        cost *= 2;
    }
    Some(cost)
}
```

Score it:

<!-- example: run -->
```bash
cargo llvm-cov --lcov --output-path lcov.info
cargo crap --lcov lcov.info --fail-above
```

It exits 1:

<!-- example: before -->
```text
┌───┬──────┬────┬───────────────────┬───────────────┬────────────────┐
│   ┆ CRAP ┆ CC ┆ Coverage          ┆ Function      ┆ Location       │
╞═══╪══════╪════╪═══════════════════╪═══════════════╪════════════════╡
│ ✗ ┆ 42.0 ┆  6 ┆ ░░░░░░░░░░   0.0% ┆ shipping_cost ┆ ./src/lib.rs:2 │
└───┴──────┴────┴───────────────────┴───────────────┴────────────────┘
✗ 1/1 function(s) exceed CRAP threshold 30.
```

Add tests at the end of `src/lib.rs`. They assert on each branch and on both sides of the 10 kg limit:

<!-- example: tests -->
```rust
#[cfg(test)]
mod tests {
    use super::shipping_cost;

    #[test]
    fn prices_by_country() {
        assert_eq!(shipping_cost(1, false, "DE"), Some(500));
        assert_eq!(shipping_cost(1, false, "FR"), Some(900));
        assert_eq!(shipping_cost(1, false, "US"), None);
    }

    #[test]
    fn heavy_and_express_cost_more() {
        assert_eq!(shipping_cost(10, false, "DE"), Some(500));
        assert_eq!(shipping_cost(11, false, "DE"), Some(900));
        assert_eq!(shipping_cost(11, true, "DE"), Some(1800));
    }
}
```

Run both commands again. It exits 0:

<!-- example: after -->
```text
┌───┬──────┬────┬───────────────────┬───────────────┬────────────────┐
│   ┆ CRAP ┆ CC ┆ Coverage          ┆ Function      ┆ Location       │
╞═══╪══════╪════╪═══════════════════╪═══════════════╪════════════════╡
│ ✓ ┆  6.0 ┆  6 ┆ ██████████ 100.0% ┆ shipping_cost ┆ ./src/lib.rs:2 │
└───┴──────┴────┴───────────────────┴───────────────┴────────────────┘
✓ 1 function(s) analyzed; none exceed CRAP threshold 30.
```

## TypeScript and JavaScript

`crapts` needs Node.js 18 or newer and an LCOV or Istanbul coverage file.

```bash
npm install -D @minikin_/crapts
npx crapts --version
```

Write coverage with the test runner the project already has:

| Runner | Command | File |
|---|---|---|
| Vitest | `npx vitest run --coverage --coverage.reporter=lcov` | `coverage/lcov.info` |
| Jest | `npx jest --coverage --coverageReporters=json` | `coverage/coverage-final.json` |
| Anything else | `npx c8 --reporter=lcov npm test` | `coverage/lcov.info` |

Vitest also needs `@vitest/coverage-v8` in the same version as `vitest`. Add `coverage/` to `.gitignore`. Then score:

```bash
npx crapts --coverage coverage/lcov.info
```

Everything above about scores, gates, exit codes and approval applies. The flag is `--coverage`, not `--lcov`, and the settings file is `.crapts.toml`. The gates are `--fail-above`, `--baseline <file> --fail-regression` and `--base main --fail-changed`. Here `--fail-changed` fails for a new function above the threshold, or when an edit makes one that is above it more complex.

## When something fails

| What you see | Cause and fix |
|---|---|
| ``no such command: `crap` `` | Not installed, or `~/.cargo/bin` is not on `PATH`. |
| `Proceed? [Y/n]` from cargo-llvm-cov | It wants `llvm-tools-preview`. Run `rustup component add llvm-tools-preview`. |
| `opening LCOV file ... No such file` | The coverage run failed or wrote elsewhere. Read its output. |
| `unrecognized coverage format` from crapts | The coverage file is empty, usually because no test ran. Read the test output. |
| Coverage is `—` for every function | `--lcov` is missing, or the two commands ran on different crates. Use `--workspace` on both, or on neither. |
| Scores did not change after new tests | `lcov.info` is old. Run both commands. |
| A function is missing from the table | It is test code, or in `tests/`, `benches/` or `examples/`. That is intended. The table also hides rows below the worst ten passing ones. |
| `unexpected argument '--base'` | cargo-crap is older than 0.12.0. Ask before upgrading if CI pins a version. |
| `--base: HEAD has no commit`, or no merge base | Commit first. In CI, fetch the full history. |
| CC is higher than you counted | Each `match` arm, `&&`, `\|\|` and `?` counts. |

More: <https://github.com/minikin/cargo-crap/blob/main/docs/troubleshooting.md>

## Decisions that need a person

Stop and ask before you:

1. add a gate to CI or to a hook. It can block other people's work. This is the important one. Say which gate, the threshold, and how many functions fail today.
2. change a threshold, or add an `allow`, `exclude` or `missing` setting.
3. replace a saved baseline.
4. split or rewrite existing code, even when you have just written tests for it. Write the tests first, then ask.
5. turn on duplicate triage. It sends source code to an outside service.

If the person's task already asks for one of these by name, that is approval for that one, and for nothing wider. If you cannot ask, do the rest, leave that step out, and say so.

**Never do these to make a check pass:**

- raise the threshold, or add `allow`, `exclude`, `--missing skip` or `--missing optimistic`
- write a test that runs code but asserts nothing about the result
- delete, skip or weaken a test, or change what the code does to suit a test
- mark code as test-only or turn coverage off for it
- edit `lcov.info` or the baseline by hand, or record a new baseline to hide a rise
- report a pass that you did not see, or that used an old `lcov.info`

If a test you write shows a bug, keep the bug visible: tell the person, and do not assert the wrong result as if it were right.

## What to tell the person at the end

Use plain words, and give numbers from your last run:

- what you changed, file by file
- how many functions were checked, and how many are above the threshold now and before
- the worst function that is left, and whether it needs tests or a split
- anything you could not do or check
- what they must decide or do next
