# JSON output schema

`--format json` produces a versioned envelope with a `$schema` URL pointing
at the published JSON Schema, so consumers can validate output offline or
generate types from the schema.

| Variant                    | Schema                                                                                                       |
| -------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Absolute (no `--baseline`) | [`schemas/report-v1.json`](https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/report-v1.json) |
| Delta (with `--baseline`)  | [`schemas/delta-v2.json`](https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/delta-v2.json)   |

Both reference the `changed` object of a `--base` run in
[`schemas/changed-v1.json`](https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/changed-v1.json),
and the definitions they share, the duplicate pairs, groups and
triage verdicts, in
[`schemas/duplicates-v1.json`](https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/duplicates-v1.json).
A validator that follows references fetches both on its own. The references
are relative, so they resolve against the envelope schema's `$id`, its
published URL. To validate offline, give the validator each file under its
published URL, such as `duplicates-v1.json` under
`https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/duplicates-v1.json`,
not as a file beside the envelope schema. With Python's `jsonschema`, that
is a `referencing.Registry` holding both under those URLs. With `ajv` 8, add
the `uri` format from `ajv-formats` (or pass `strict: false`), then
`ajv.addSchema(duplicates)` and `ajv.addSchema(changed)` before compiling
the envelope.

```jsonc
// cargo crap --format json
{
  "$schema": "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/report-v1.json",
  "version": "0.12.0",     // the cargo-crap version that produced the report
  "entries": [
    {
      "file": "src/lib.rs",
      "function": "do_thing",
      "line": 12,
      "cyclomatic": 4.0,
      "coverage": 75.0,        // null when no coverage data was found
      "crap": 4.25,
      "crate": "my-crate",     // present only with --workspace or -p
      "uncovered": [           // uncovered line ranges; omitted when empty
        { "start": 15, "end": 16 }
      ],
      "signals": {             // present only with [signals] enabled = true
        "nesting": 2, "lines": 18, "bumps": 1,
        "bool_ops": 1, "stubs": 0, "panics": 1
      }
    }
  ],
  "try_weight": 0.5       // present only when try-weight is not the default 1.0
}

// cargo crap --format json --baseline baseline.json
{
  "$schema": "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/delta-v2.json",
  "version": "0.12.0",     // the cargo-crap version that produced the report
  "entries": [ /* DeltaEntry — current + baseline_crap + delta + status (+ optional previous_file when moved) */ ],
  "removed": [ /* RemovedEntry — function, file, baseline_crap */ ]
}

// With [signals] enabled, a delta entry also carries:
{
  "baseline_signals": { "nesting": 1, /* … */ },  // the paired baseline function's
  "reasons": [                                      // omitted when empty
    {
      "signal": "nesting",       // a signal name, or "crap"
      "value": 3,                // the current value
      "baseline": 1,             // 0 for a new function's stub or panic site
      "gating": true,            // trips --fail-regression
      "action": "flatten-nesting",
      "spans": [ { "start": 151, "end": 188 } ]
    }
  ]
}
```

With `--base`, either envelope also carries the functions the branch edited:

```jsonc
// cargo crap --format json --base main
{
  "changed": {
    "base": { "rev": "main", "commit": "…", "merge_base": "…" },
    "head": { "commit": "…", "dirty": true },  // dirty: uncommitted edits
    "threshold": 30.0,
    "entries": [
      {
        "file": "src/lib.rs", "function": "do_thing", "line": 12, "end_line": 29,
        "cyclomatic": 4.0, "coverage": 75.0, "crap": 4.25,
        "verdict": "pass"          // or "fail", above the threshold
      }
    ],
    "skipped": ["tests/api.rs"],   // changed .rs files outside the analysis
    "counts": { "touched": 1, "fail": 0, "allowed": 0, "missing_skipped": 0 }
  }
}
```

With `fail-changed-over = false` in the config, *since 0.13.0*, the `changed`
object also has `"fail_changed_over": false` and `counts.over`. Each entry has
`change` (`new` or `edited`) and `base_cyclomatic`, and a `verdict` can be
`over`. The coverage plan has the same `fail_changed_over`.

`skipped` paths are relative to the repository root. `--top` and `--min` do
not narrow `changed.entries`. See
[Changed-function gate](../guides/changed-gate.md).

`--coverage-plan --format json` writes a document of its own, described by
[`schemas/coverage-plan-v1.json`](https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/coverage-plan-v1.json).

A new function over a `[signals.limits]` ceiling has a reason with no
`baseline` and with `limit`, the ceiling it passed.

A reason's `action` is one of `flatten-nesting`, `split-function`,
`extract-condition`, `remove-stub`, `handle-error` or `add-tests`. See
[Structural signals](../explanation/signals.md) for what each signal counts
and when a reason gates.

`--baseline` only reads files in this envelope shape. Bare-array baselines
from older runs must be regenerated.

Paths (`file`, `previous_file`, `duplicates[].first_file` /
`second_file`, each duplicate group member's `file`, and the analyzed-file
examples under `diagnostics`) are written as `--path` gave them in
single-path mode (`./src/lib.rs` under the default `--path .`). In
`--workspace` and `-p` mode they are relative to the workspace root
(`crates/core/src/lib.rs`), except for a member outside the workspace root,
which keeps its absolute path. A workspace-mode `--baseline` reads a
relative path against the workspace root, so a baseline recorded in one
checkout compares cleanly in another, and an absolute baseline from an
older version still compares cleanly in the checkout that recorded it.

Both envelopes also carry an optional `diagnostics` object whenever the
`--lcov` file names at least one source file: analyzed/LCOV/matched file
counts plus bounded example lists of files present only on one side. When
the analyzed tree and the coverage run describe different scopes (the
classic cause of a delta full of unrelated 0%-coverage entries), a warning
with the same numbers is printed to stderr before the report, and CI
wrappers can gate on the JSON counts.

On `--duplicates` runs both envelopes grow a `duplicates` array, one object
per candidate pair, strongest first:

```jsonc
"duplicates": [
  {
    "first_file": "src/report/markdown.rs",
    "first_function": "write_markdown_absolute_heading",
    "first_start_line": 18,
    "first_end_line": 33,
    "second_file": "src/report/pr_comment.rs",
    "second_function": "write_pr_comment_delta_headline",
    "second_start_line": 276,
    "second_end_line": 287,
    "score": 0.92          // Jaccard similarity, in [0, 1]
  }
]
```

Since 0.8.0 they also carry `duplicate_groups`, one object per candidate,
in the same order as the human section: every group of functions that all
resemble each other, groups of two included, so each pair in `duplicates`
lies inside exactly one group.

```jsonc
"duplicate_groups": [
  {
    "members": [
      { "file": "src/odd.rs", "function": "bump_odd_a", "start_line": 1, "end_line": 9 },
      { "file": "src/odd.rs", "function": "bump_odd_b", "start_line": 10, "end_line": 18 },
      { "file": "src/odd.rs", "function": "bump_odd_c", "start_line": 19, "end_line": 27 }
    ],
    "score": 1.0,          // the weakest pair's similarity
    "triage": { /* present when triage ran */ }
  }
]
```

Both keys are absent, not empty, when detection was not requested, so "not
asked" stays distinguishable from "asked, found nothing".

With [triage](../guides/triage.md) on, a group's verdict is its `triage`
object, and each of its pairs in `duplicates` carries the same one. When
the [triage budget](../guides/triage.md#capping-the-requests) left groups
unasked, the envelope counts them in `untriaged_groups`, so a group
without `triage` can be told from triage being off. It is written only
with `duplicate_groups`, and only when the count is not zero: absent, every
group triage was asked about got a request, or triage did not run.

```jsonc
"untriaged_groups": 3
```

In a delta report whose baseline was recorded with `--duplicates`, each
group in `duplicate_groups` also carries `status`: `new`, `unchanged`, or
`grown` with `grown_from`, the most of its members one baseline group
held. Only the new and grown groups are triaged, so an unchanged group and
its pairs have no `triage`, and `untriaged_groups` counts only new and
grown groups. `delta-v2.json` validates the labels through
the `DeltaDuplicateGroup` definition in `duplicates-v1.json`.

```jsonc
{ "members": [ /* four members */ ], "score": 1.0, "status": "grown", "grown_from": 3 }
```
