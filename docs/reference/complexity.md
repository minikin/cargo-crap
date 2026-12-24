# What gets a score, and what counts as complexity

**Test code is not scored by default.** The complexity pass skips:

- every function carrying `#[test]`, or an attribute whose path ends in
  `test`, such as `#[tokio::test]`,
- every function, `impl`, trait, constant, static and inline module whose `cfg` requires
  `test`: either `#[cfg(test)]` or a `test` term inside `all(...)`, nested to
  any depth, as in `#[cfg(all(test, feature = "integration"))]`,
- every item in a file whose own inner attribute requires `test` the same
  way, such as `#![cfg(all(test, feature = "integration"))]` at its top,
- every file that only gated `mod` declarations lead to. With
  `#[cfg(test)] mod fixtures;`, that is `fixtures.rs` and the modules it
  declares.

`#[cfg(not(test))]`, `#[cfg(any(test, ...))]` and `cfg_attr` are left alone.

A file stays scored when any declaration without a gate leads to it, or when
no declaration of it is found. Only files under the analyzed root are read, so
`--path src/api` does not see a gate in `src/lib.rs`. An inner attribute in
the file itself works from any root.

*Since 0.13.0.* Pass `--include-tests`, or set `include-tests = true`, to score test code like
any other source: everything above, and the files under `tests/**`. Benches and
examples stay out. A `default-excludes` of your own still applies as written.
Such a run parses every file, since the analysis cache holds no test code.
Scores for tests need coverage data that covers them.

On top of that, `tests/**`, `benches/**` and `examples/**` are excluded at
walk time, matched relative to each analyzed root (each member's directory in
workspace mode, never the workspace root, so `tests/**` is a crate's own
`tests/`). Integration tests exist to cover production code, and benches and
examples are not executed during a coverage run, so all three would only add
0%-coverage noise. Pass `--no-default-excludes` to analyze them like any other
source. Missing test helpers are that filter working, not a path-matching
failure.

**Every function item with a body is scored**, unless it is nested in
another function's body: free functions, methods in `impl` blocks (named
`Type::method`) and a trait's default methods (named `Trait::method`). A
required trait method has no body and gets no row.

**Cyclomatic complexity starts at 1 and adds one for each of:** `if`
(including every `else if`), `for`, `while`, `loop`, **every** `match`
arm, each `&&` and `||`, and each `?`.

- A three-arm `match` adds 3, giving CC 4. Textbook McCabe counts N−1
  branch points and would say 3. Scores are internally consistent and
  comparable across runs of this tool, not against another tool's numbers.
- `?` counts as a decision point, so an idiomatic `Result` chain scores
  higher than its branching suggests. Since 0.6.0, `try-weight` in
  `.cargo-crap.toml` changes that: `0.0` makes `?` free, a fraction
  discounts it, and a fractional CC is shown to one decimal.

Closures and items nested inside a function body (a local `fn`, `impl` or
`mod`) are *not* folded into the enclosing function. Each is its own
scope, and none gets a row of its own: a local `fn` and a closure's
branches are not scored at all.
