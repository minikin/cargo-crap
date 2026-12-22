# Spec 66: Print the agent guide

**Status:** Implemented
**Effort:** Small
**Module:** `src/main.rs`, `docs/agent-guide.md`, `docs/reference/{cli,config}.md`, `Cargo.toml`

## Context

`docs/agent-guide.md` tells a coding agent how to install, run and gate with cargo-crap. The README links to the copy on `main`, which describes the newest release. An agent with an older cargo-crap, or with no network, reads about flags its binary does not have or cannot read the guide at all.

Once this ships, the installed binary prints the guide it was built with:

```bash
cargo crap --agent-guide
```

Decisions:

- **A flag, not a subcommand.** cargo-crap has no subcommands, and `--help` and `--version` are flags too.
- **It prints and exits before anything else runs.** It reads no config file, no coverage and no source, so a broken `.cargo-crap.toml` cannot stop it.
- **The guide is one file.** The binary embeds `docs/agent-guide.md`, so the crate has to package it: `docs/` is excluded today.

Rejected alternatives:

- **Installing the guide as a separate file.** `cargo install` puts only binaries in place.
- **A shorter text in `--help`.** `--help` lists flags. The guide is about order, checks and approval.

---

## Acceptance Tests

### Scenario: The guide is printed

```
Given any directory
When  cargo crap --agent-guide runs
Then  stdout is exactly docs/agent-guide.md
And   stderr is empty and it exits 0
```

### Scenario: A broken config does not stop it

```
Given a directory whose .cargo-crap.toml holds an unknown key
When  cargo crap --agent-guide runs
Then  it prints the guide and exits 0
```

### Scenario: Another flag with it is refused

```
Given any directory
When  cargo crap --agent-guide --lcov lcov.info runs
Then  it exits 2 and names both flags
And   nothing is printed to stdout
```

### Scenario: The published crate holds the guide

```
Given the file list of cargo package
Then  it contains docs/agent-guide.md
And   no other file under docs/
```

---

## Tasks

- [x] **T1 - Print the guide.** All scenarios. Tests: acceptance.
- [x] **T2 - Name it in the pages.** The guide's path table, `--help`, the flags table and the README. Needs: T1. Tests: the existing documentation tests.

---

## Implementation Notes

The flag is `exclusive` in clap, and `execute` returns before `load_args`. `include_str!` embeds the file. The exclude list in `Cargo.toml` becomes one that keeps this one page.

### Non-goals

- The same flag in crapts. It has its own release line, and nothing is due there now.
- Printing other pages, or a search over the documentation.
