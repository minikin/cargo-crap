# Working on this repository

For agents that change cargo-crap or crapts. To **use** the tools in another project, read [docs/agent-guide.md](docs/agent-guide.md) instead.

[CONTRIBUTING.md](CONTRIBUTING.md) is the full version of this page. [CLAUDE.md](CLAUDE.md) adds the architecture. If they disagree with this file, follow them and report it.

## Layout

| Path | What it is |
|---|---|
| `src/` | cargo-crap, the library and the command |
| `crates/cargo-crap-core/` | code shared by both tools: score, coverage, reports, gates |
| `crates/crapts/` | crapts, for TypeScript and JavaScript |
| `tests/`, `crates/*/tests/` | integration tests and fixtures |
| `specs/` | one written spec per feature |
| `docs/`, `schemas/` | user documentation and the published JSON Schemas |
| `Justfile` | every local command |

## Commands

```bash
cargo build --workspace --all-targets           # build
just test                                       # all tests
cargo test --workspace <test_name>              # one test
just lint                                       # format check and clippy
cargo fmt --all                                 # apply formatting
just dev                                        # everything a commit needs
just mutants-diff                               # mutation tests on changed lines
```

[CONTRIBUTING.md](CONTRIBUTING.md#setup) lists the tools to install first. A change that touches only Markdown can skip `just dev`, unless a test reads the file: `README.md`, `AGENTS.md`, `llms.txt`, everything under `docs/`, `specs/44-golden-outputs.md` and the changelogs.

## Rules

- A new feature or changed behaviour starts with a spec in `specs/`, and no code before the maintainer approves it.
- Write the failing test first. When a mutant survives, improve the test, not the code.
- No function may score above CRAP 15. Do not raise that, and do not add `allow` or `exclude` entries to pass.
- Write everything in English.

## Ask a person before you

- edit an approved spec, other than its status line and task boxes
- commit, push, merge, tag or publish
- change a file in `schemas/`, a default, an exit code or a gate
- edit `CHANGELOG.md`; the maintainer writes it
