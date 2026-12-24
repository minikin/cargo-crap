# Exit codes

The exit code distinguishes a finished CRAP verdict from a broken run, so a
wrapper needs no file-size or log-parsing heuristics:

| Code | Meaning                                                                                        |
|------|------------------------------------------------------------------------------------------------|
| 0    | Analysis completed; no requested gate tripped.                                                 |
| 1    | Analysis completed and the report was fully written; `--fail-above`, `--fail-regression` or `--fail-changed` tripped. |
| 2    | The run did not complete: usage, input, analysis, or output error.                             |

With `--coverage-plan`, 0 means that every touched function passes whatever
its coverage, and 1 that a coverage run is needed or that the gate is
certain to fail.
