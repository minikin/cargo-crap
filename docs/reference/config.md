# Configuration file

Most flags can be set persistently in `.cargo-crap.toml` at the project root
or any parent directory. The tool walks up until it finds one. CLI flags
always take precedence. The per-run selectors are flags only: `--path`,
`--lcov`, `--format`, `--output`, `--summary`, `--workspace`, `-p`/`--package`,
`--baseline`, `--base`, `--coverage-plan`, `--no-default-excludes`,
`--repo-url`, `--commit-ref` and `--agent-guide`.
`uncovered-hints` and `try-weight` go the other way, config only, no flag.

```toml
# .cargo-crap.toml
threshold = 30.0
fail-above = true
missing = "pessimistic"   # pessimistic | optimistic | skip
# `exclude` appends to the default exclusions. In workspace mode a glob
# also matches below the workspace root: "agent/**" drops that member.
exclude = ["src/generated/**"]
# `default-excludes` replaces the built-in default list
# (tests/**, benches/**, examples/**). Set to [] to disable it;
# list a subset to re-include some directories; extend it freely.
default-excludes = ["benches/**", "examples/**", "fuzz/**"]
# Test code gets no score. `true` (or --include-tests) analyzes it like any
# other source. The built-in default list then leaves `tests/**` in, and a
# `default-excludes` of your own applies as written.
include-tests = false
# `allow` accepts both function-name globs and path globs (any entry
# containing `/` or `**` is a path glob).
allow   = ["generated::*", "src/generated/**"]
epsilon = 0.01            # regression-detector tolerance
jobs    = 4               # cap parallel analysis at 4 threads
sort    = "file"          # entry ordering: crap (default) | file
min     = 5.0             # hide entries scoring below this
top     = 20              # keep only the N worst offenders
fail-regression = true    # exit 1 when a score or gated signal rises against --baseline
fail-changed    = true    # exit 1 when a function edited since --base exceeds the threshold
fail-changed-over = true  # false: an edited function fails only if its complexity rose too
show_unchanged = false    # list Unchanged rows in --baseline mode
# Append an Uncovered column (per-function uncovered line ranges, e.g.
# `142–158, 171, 180–184 +2 more`) to the human, markdown, and pr-comment
# outputs.
# Config-only — there is deliberately no CLI flag. JSON always carries
# the full ranges regardless of this key.
uncovered-hints = false
# Since 0.6.0. What each `?` adds to cyclomatic complexity: 1.0 (the
# default) is classical McCabe, 0.0 makes error propagation free, a
# fraction sits in between. Any value from 0 to 100. Config-only. JSON
# output records a non-default weight, and a --baseline recorded under a
# different weight gets a warning: its deltas measure the weight change,
# not code changes.
try-weight = 1.0
# Since 0.7.0. Reuse each file's analysis while its content is unchanged,
# kept in <target>/cargo-crap/complexity.json. `false` (or --no-cache)
# neither reads nor writes it; triage verdicts stay cached either way.
cache = true
[duplicates]
enabled   = false   # same as passing --duplicates
threshold = 0.82    # similarity at or above which a pair is reported
min-nodes = 20      # skip functions smaller than this; 0 compares everything
# Since 0.6.0. Triage each reported candidate with a model (needs the
# `triage` build feature and the provider's key: see docs/guides/triage.md).
[duplicates.triage]
enabled          = false
provider         = "typesafe"   # or "openai" (TYPESAFE_API_KEY or OPENAI_API_KEY)
model            = "jev-latest" # default: the provider's own
confidence-floor = 0.5   # below this a verdict says "uncertain"; 0.0..=1.0
# Since 0.8.0. Candidates asked per run; cached ones are free; default: no limit.
max-requests     = 100
# Since 0.10.0. Structural maintainability signals per function: nesting,
# lines, bumps, bool-ops, stubs, panics. Off by default; see
# docs/explanation/signals.md.
[signals]
enabled = false
# Signals whose regression against --baseline trips --fail-regression.
# This is the default set; `lines` and `panics` are reported only.
gate = ["nesting", "bumps", "bool-ops", "stubs"]
# Optional ceilings for functions new since the baseline. A new function
# above one always fails --fail-regression, gate set or not. Unset: new
# functions are checked only for stubs and panics.
[signals.limits]
nesting  = 4
lines    = 80
bumps    = 1
bool-ops = 3
```

All keys are optional. Unknown keys are rejected to catch typos.

Every multi-word key above accepts both the kebab-case house spelling and
its snake_case alias (`show-unchanged` / `show_unchanged`), except
`fail-above`, `fail-regression`, `fail-changed` and `try-weight`, which are
kebab-case only. `fail-changed` has no effect on a run without `--base`.
`fail-changed-over`, *since 0.13.0*, is `true` by default and turns no gate on
by itself. See [Sparing old code](../guides/changed-gate.md#sparing-old-code).

| Flag                  | Config key             |
| --------------------- | ---------------------- |
| `--threshold`         | `threshold`            |
| `--fail-above`        | `fail-above`           |
| `--missing`           | `missing`              |
| `--exclude`           | `exclude` (appends)    |
| `--include-tests`     | `include-tests`        |
| `--allow`             | `allow`                |
| `--min`               | `min`                  |
| `--top`               | `top`                  |
| `--sort`              | `sort`                 |
| `--epsilon`           | `epsilon`              |
| `--jobs`              | `jobs`                 |
| `--fail-regression`   | `fail-regression`      |
| `--fail-changed`      | `fail-changed`         |
| `--show-unchanged`    | `show-unchanged`       |
| `--no-cache`          | `cache` (as `false`)   |
| `--duplicates`        | `duplicates.enabled`   |
| `--dup-threshold`     | `duplicates.threshold` |
| *(no flag)*           | `duplicates.min-nodes` |
| *(no flag)*           | `duplicates.triage.*`  |
| *(no flag)*           | `uncovered-hints`      |
| *(no flag)*           | `try-weight`           |
| *(no flag)*           | `signals.*`            |
| *(no key)*            | `--path`, `--lcov`, `--format`, `--output`, `--summary`, `--workspace`, `-p`/`--package`, `--baseline`, `--base`, `--coverage-plan`, `--no-default-excludes`, `--repo-url`, `--commit-ref`, `--agent-guide` |

`default-excludes` has no flag that does the same job, since it *replaces*
the built-in default list where `--no-default-excludes` empties it.

See [The `--missing` policy](cli.md#the---missing-policy) for the three
`missing` values, and [Triaging duplicates](../guides/triage.md)
for `[duplicates.triage]`.
