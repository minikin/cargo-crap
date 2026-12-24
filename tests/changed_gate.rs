//! Acceptance tests of the changed-function gate (spec 63), one per scenario.

#[path = "support/repo.rs"]
mod repo;
#[path = "support/schemas.rs"]
mod schemas;

use repo::{Ran, Repo, crap_in, function, library, ran, slashed, slashed_entries, workspace};
use serde_json::{Value, json};

type Edit<'a> = &'a dyn Fn(&Repo);

/// "The command": `cargo crap --threshold 15 --base main`, plus `args`.
fn run(
    repo: &Repo,
    args: &[&str],
) -> Ran {
    ran(repo
        .crap()
        .args(["--threshold", "15", "--base", "main"])
        .args(args))
}

fn changed(
    repo: &Repo,
    args: &[&str],
) -> (Value, i32) {
    let run = run(repo, &[&["--format", "json"], args].concat());
    (run.json()["changed"].clone(), run.code)
}

fn names(changed: &Value) -> Vec<&str> {
    changed["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["function"].as_str().expect("a name"))
        .collect()
}

#[test]
fn only_functions_the_branch_edits_are_selected() {
    let repo = Repo::new();
    repo.git(&["checkout", "-q", "main"]);
    repo.edit_cold();
    repo.commit("main moves on");
    repo.git(&["checkout", "-q", "feat"]);
    repo.grow_edge();

    let (changed, _) = changed(&repo, &[]);

    assert_eq!(names(&changed), ["edge"]);
    assert_eq!(changed["entries"][0]["cyclomatic"], 4.0);
    assert_eq!(changed["entries"][0]["crap"], 20.0);
    assert_eq!(changed["base"]["merge_base"], json!(repo.base));
}

#[test]
fn committed_staged_unstaged_and_untracked_edits_all_count() {
    for state in ["committed on feat", "staged", "untracked"] {
        let repo = Repo::new();
        repo.write("src/fresh.rs", &function("fresh", 4));
        match state {
            "committed on feat" => repo.commit("fresh"),
            "staged" => drop(repo.git(&["add", "src/fresh.rs"])),
            _ => {},
        }

        let run = run(&repo, &["--fail-changed"]);

        assert_eq!(run.code, 1, "{state}: {}", run.stderr);
        let section = run.stdout.split("CRAP ┆").next().expect("a section");
        assert!(section.contains("fresh"), "{state}: {}", run.stdout);
    }
}

#[test]
fn an_edit_touches_a_function_only_inside_its_own_lines() {
    let last_of_hot_to_first_of_edge = "    0\n}\n\npub fn edge(x: i32) -> i32 {\n";
    let cases: [(&str, &str, &str, &[&str]); 6] = [
        (
            "one line in the body of `hot` is replaced",
            "    if x == 4 { return 4; }\n",
            "    if x == 9 { return 4; }\n",
            &["hot"],
        ),
        (
            "one `if` line of `hot` is deleted",
            "    if x == 4 { return 4; }\n",
            "",
            &["hot"],
        ),
        (
            "the signature line of `hot` gains a parameter",
            "hot(x: i32)",
            "hot(x: i32, _y: i32)",
            &["hot"],
        ),
        (
            "the blank line between `hot` and `edge` is deleted",
            "}\n\npub fn edge",
            "}\npub fn edge",
            &[],
        ),
        (
            "a doc comment is added above `edge`",
            "pub fn edge",
            "/// Documented.\npub fn edge",
            &[],
        ),
        (
            "one hunk replaces the last line of `hot` through the first line of `edge`",
            last_of_hot_to_first_of_edge,
            "    0 }\n// between\npub fn edge(x: i32, _y: i32) -> i32 {\n",
            &["hot", "edge"],
        ),
    ];
    for (edit, old, new, expected) in cases {
        let repo = Repo::new();
        repo.edit("src/lib.rs", old, new);

        let (changed, _) = changed(&repo, &[]);

        assert_eq!(names(&changed), expected, "{edit}");
    }
}

#[test]
fn a_renamed_file_selects_only_its_edited_functions() {
    let repo = Repo::new();
    repo.git(&["mv", "src/lib.rs", "src/main.rs"]);
    let edge = function("edge", 3);
    repo.edit("src/main.rs", &edge, &edge.replace("return 2", "return 9"));

    let (changed, _) = changed(&repo, &[]);

    assert_eq!(names(&changed), ["edge"]);
    let file = changed["entries"][0]["file"].as_str().unwrap();
    assert!(file.ends_with("main.rs"), "{file}");
}

#[cfg(unix)]
#[test]
fn a_file_that_replaces_a_symbolic_link_is_new() {
    let repo = Repo::with(&[("shared.txt", &function("work", 4)), ("src/lib.rs", "")]);
    let link = repo.path().join("src/linked.rs");
    std::os::unix::fs::symlink("../shared.txt", &link).unwrap();
    repo.commit("link");
    std::fs::remove_file(&link).unwrap();
    repo.write("src/linked.rs", &function("work", 4));

    let run = ran(repo
        .crap()
        .args(["--base", "HEAD", "--format", "json", "--threshold", "15"]));

    assert_eq!(names(&run.json()["changed"]), ["work"], "{}", run.stderr);
}

#[test]
fn a_diff_without_a_scored_function_selects_nothing_and_passes() {
    let tested = format!(
        "{}\n#[cfg(test)]\nmod tests {{\n    fn helper() -> i32 {{\n        1\n    }}\n}}\n",
        library()
    );
    let base = [
        ("src/lib.rs", tested.as_str()),
        ("src/other.rs", "pub fn other() {}\n"),
        ("README.md", "readme\n"),
    ];
    let edits: [(&str, Edit<'_>); 4] = [
        ("nothing differs", &|_| {}),
        ("only the README", &|repo| repo.write("README.md", "new\n")),
        ("only a test function", &|repo| {
            repo.edit("src/lib.rs", "        1\n", "        2\n");
        }),
        ("src/lib.rs is deleted", &|repo| {
            std::fs::remove_file(repo.path().join("src/lib.rs")).unwrap();
        }),
    ];
    for (edit, apply) in edits {
        let repo = Repo::with(&base);
        apply(&repo);

        let run = run(&repo, &["--fail-changed"]);

        assert_eq!(run.code, 0, "{edit}: {}", run.stderr);
        assert!(
            run.stdout.contains("No scored function was touched"),
            "{edit}: {}",
            run.stdout
        );
    }
}

#[test]
fn changed_rust_files_outside_the_analyzed_scope_are_listed() {
    let repo = Repo::with(&[
        ("src/lib.rs", &library()),
        ("tests/api.rs", "fn api() {}\n"),
    ]);
    repo.write("tests/api.rs", "fn api() { }\n");
    repo.write("notes.txt", "not Rust\n");
    repo.edit_cold();

    let (section, _) = changed(&repo, &[]);

    assert_eq!(names(&section), ["cold"]);
    assert_eq!(section["skipped"], json!(["tests/api.rs"]));
    let text = run(&repo, &[]).stdout;
    assert!(
        text.contains("Skipped: 1 changed Rust file outside the analyzed scope."),
        "{text}"
    );
}

#[test]
fn a_path_run_compares_the_repository_that_holds_the_path() {
    let repo = Repo::new();
    repo.grow_edge();
    let elsewhere = tempfile::tempdir().unwrap();
    for path in ["", "src", "src/lib.rs"] {
        let run = ran(crap_in(elsewhere.path())
            .args(["--threshold", "15", "--base", "main", "--fail-changed"])
            .args(["--format", "json", "--path"])
            .arg(repo.path().join(path)));
        assert_eq!(names(&run.json()["changed"]), ["edge"], "{path:?}");
        assert_eq!(run.code, 1, "{path:?}");
    }
    let run = ran(crap_in(&repo.path().join("src"))
        .args(["--base", "main", "--format", "json"])
        .args(["--path", "lib.rs"]));
    assert_eq!(names(&run.json()["changed"]), ["edge"], "{}", run.stderr);
}

#[test]
fn workspace_members_are_selected_by_the_same_diff() {
    let repo = workspace();
    repo.write("one/src/lib.rs", &function("work", 4));
    repo.write("two/src/lib.rs", &function("work", 4));

    let (one, _) = changed(&repo, &["-p", "one"]);

    assert_eq!(names(&one), ["work"]);
    assert_eq!(one["entries"][0]["crate"], "one");
    assert_eq!(slashed_entries(&one)[0]["file"], "one/src/lib.rs");
    assert_eq!(one["skipped"], json!(["two/src/lib.rs"]));
    let (all, _) = changed(&repo, &["--workspace"]);
    assert_eq!(names(&all), ["work", "work"]);
    assert_eq!(all["skipped"], json!([]));
}

#[test]
fn the_gate_fails_exactly_the_touched_functions_above_the_threshold() {
    let literal = |repo: &Repo| {
        let edge = function("edge", 3);
        repo.edit("src/lib.rs", &edge, &edge.replace("return 2", "return 9"));
    };
    let shrink = |repo: &Repo| {
        repo.edit("src/lib.rs", &function("hot", 5), &function("hot", 4));
    };
    let cases: [(&str, Edit<'_>, &[&str], u64, i32); 6] = [
        ("edge grows", &Repo::grow_edge, &["--fail-changed"], 1, 1),
        ("edge grows, no gate", &Repo::grow_edge, &[], 1, 0),
        ("hot shrinks", &shrink, &["--fail-changed"], 1, 1),
        ("edge literal", &literal, &["--fail-changed"], 0, 0),
        (
            "edge literal at its score",
            &literal,
            &["--fail-changed", "--threshold=12"],
            0,
            0,
        ),
        ("cold literal", &Repo::edit_cold, &["--fail-changed"], 0, 0),
    ];
    for (edit, apply, flags, fail, code) in cases {
        let repo = Repo::new();
        apply(&repo);
        let threshold: &[&str] = if flags.iter().any(|f| f.starts_with("--threshold")) {
            &[]
        } else {
            &["--threshold", "15"]
        };

        let run = ran(repo
            .crap()
            .args(["--base", "main", "--format", "json"])
            .args(threshold)
            .args(flags));

        let changed = &run.json()["changed"];
        assert_eq!(changed["counts"]["fail"], fail, "{edit}");
        assert_eq!(changed["counts"]["touched"], 1, "{edit}");
        assert_eq!(run.code, code, "{edit}");
    }
}

#[test]
fn coverage_counts_toward_a_touched_functions_score() {
    let repo = Repo::new();
    repo.grow_edge();
    let lines = ["DA:9,1\n", "DA:10,1\n", "DA:13,1\n"].concat();
    repo.write(
        "lcov.info",
        &format!("SF:src/lib.rs\n{lines}end_of_record\n"),
    );

    let (changed, code) = changed(&repo, &["--lcov", "lcov.info", "--fail-changed"]);

    assert_eq!(changed["entries"][0]["crap"], 4.0);
    assert_eq!(changed["entries"][0]["coverage"], 100.0);
    assert_eq!(changed["entries"][0]["verdict"], "pass");
    assert_eq!(code, 0);
}

#[test]
fn allowed_functions_are_counted_and_never_fail() {
    let repo = Repo::new();
    repo.grow_edge();

    let (changed, code) = changed(&repo, &["--allow", "edge", "--fail-changed"]);

    assert_eq!(changed["entries"], json!([]));
    assert_eq!(changed["counts"]["allowed"], 1);
    assert_eq!(code, 0);
}

#[test]
fn functions_dropped_by_missing_skip_are_counted() {
    let repo = Repo::new();
    repo.grow_edge();
    repo.write("lcov.info", "SF:src/gone.rs\nDA:1,1\nend_of_record\n");

    let (changed, code) = changed(
        &repo,
        &["--lcov", "lcov.info", "--missing", "skip", "--fail-changed"],
    );

    assert_eq!(changed["entries"], json!([]));
    assert_eq!(changed["counts"]["missing_skipped"], 1);
    assert_eq!(code, 0);
}

#[test]
fn display_limits_change_neither_the_changed_section_nor_the_verdict() {
    let repo = Repo::new();
    repo.grow_edge();
    repo.edit_cold();

    let (changed, code) = changed(&repo, &["--top", "1", "--min", "25", "--fail-changed"]);

    assert_eq!(names(&changed), ["edge", "cold"]);
    assert_eq!(code, 1);
}

#[test]
fn the_changed_gate_and_the_baseline_gate_trip_independently() {
    let repo = Repo::new();
    let baseline = tempfile::tempdir().unwrap();
    let base = baseline.path().join("base.json");
    repo.crap()
        .args(["--format", "json", "--output"])
        .arg(&base)
        .assert()
        .success();
    repo.append("src/lib.rs", &function("fresh", 4));
    for (gate, code) in [("--fail-regression", 0), ("--fail-changed", 1)] {
        let run = run(
            &repo,
            &["--format=json", gate, "--baseline", base.to_str().unwrap()],
        );
        let report = run.json();
        assert_eq!(run.code, code, "{gate}");
        assert!(report["removed"].is_array(), "{gate}");
        assert_eq!(names(&report["changed"]), ["fresh"], "{gate}");
        assert!(
            schemas::compile("schemas/delta-v2.json").is_valid(&report),
            "{gate}"
        );
    }
}

#[test]
fn fail_changed_in_the_config_waits_for_base() {
    let repo = Repo::new();
    repo.write(".cargo-crap.toml", "fail-changed = true\n");
    repo.append("src/lib.rs", &function("fresh", 4));

    let without = ran(repo.crap().args(["--threshold", "15"]));
    assert_eq!(without.code, 0, "{}", without.stderr);
    assert!(!without.stdout.contains("Changed functions"));
    assert_eq!(run(&repo, &[]).code, 1);
}

/// Runs `cargo crap <args>` where `out.json` holds `keep`: it must exit 2
/// with `detail` on stderr and leave the file alone.
fn refused(
    dir: &std::path::Path,
    args: &[&str],
    detail: &str,
) {
    let output = dir.join("out.json");
    std::fs::write(&output, "keep").unwrap();
    let run = ran(crap_in(dir).args(args).args(["--output", "out.json"]));
    assert_eq!(run.code, 2, "{args:?}: {}", run.stderr);
    assert!(run.stderr.contains(detail), "{args:?}: {}", run.stderr);
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "keep",
        "{args:?}"
    );
}

#[test]
fn a_comparison_that_cannot_be_made_exits_2_and_leaves_the_output_file_alone() {
    let repo = Repo::new();
    refused(
        repo.path(),
        &["--fail-changed"],
        "--fail-changed requires --base",
    );
    refused(repo.path(), &["--base", "nope"], "nope");
    refused(
        repo.path(),
        &["--base", "main", "--format", "sarif"],
        "SARIF does not support --base",
    );

    let outside = tempfile::tempdir().unwrap();
    refused(
        outside.path(),
        &["--base", "main"],
        "--base needs a Git worktree",
    );
}

#[test]
fn a_shallow_clone_without_the_merge_base_exits_2() {
    let origin = Repo::new();
    origin.edit_cold();
    origin.commit("feat");
    origin.git(&["checkout", "-q", "main"]);
    origin.write("README.md", "moved on\n");
    origin.commit("main moves on");
    let url = format!("file://{}", origin.path().display());
    origin.git(&[
        "clone",
        "-q",
        "--depth",
        "1",
        "--no-single-branch",
        &url,
        "clone",
    ]);
    refused(
        &origin.path().join("clone"),
        &["--base", "origin/feat"],
        "fetch-depth: 0",
    );
}

#[test]
fn an_unresolved_merge_exits_2() {
    let repo = Repo::new();
    repo.edit("src/lib.rs", "cold(x: i32)", "cold(y: i32)");
    repo.commit("feat");
    repo.git(&["checkout", "-q", "main"]);
    repo.edit("src/lib.rs", "cold(x: i32)", "cold(z: i32)");
    repo.commit("main");
    repo.git(&["checkout", "-q", "feat"]);
    let (merged, _) = repo.try_git(&["merge", "main"]);
    assert!(!merged, "the merge must conflict");
    refused(
        repo.path(),
        &["--base", "main"],
        "unresolved merge in src/lib.rs",
    );
}

#[test]
fn a_changed_file_that_does_not_parse_exits_2() {
    for flags in [&[][..], &["--no-cache"]] {
        let repo = Repo::new();
        repo.append("src/lib.rs", "fn broken() {\n");
        let args = [&["--base", "main"], flags].concat();
        refused(repo.path(), &args, "--base: could not analyze src/lib.rs");
    }
}

#[test]
fn an_unchanged_file_that_does_not_parse_stays_a_warning() {
    let repo = Repo::with(&[
        ("src/lib.rs", &library()),
        ("src/old.rs", "fn broken() {\n"),
    ]);
    repo.edit_cold();

    let run = run(&repo, &["--fail-changed"]);

    assert_eq!(run.code, 0, "{}", run.stderr);
    let warnings: Vec<&str> = run.stderr.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("old.rs"), "{warnings:?}");
}

#[test]
fn the_json_report_carries_the_changed_object() {
    let repo = Repo::new();
    repo.grow_edge();

    let report = run(&repo, &["--format", "json"]).json();

    let mut changed = report["changed"].clone();
    changed["entries"] = slashed_entries(&changed);
    assert_eq!(
        changed,
        json!({
            "base": { "rev": "main", "commit": repo.base, "merge_base": repo.base },
            "head": { "commit": repo.base, "dirty": true },
            "threshold": 15.0,
            "entries": [{
                "file": "./src/lib.rs",
                "function": "edge",
                "line": 9,
                "end_line": 14,
                "cyclomatic": 4.0,
                "coverage": null,
                "crap": 20.0,
                "verdict": "fail",
            }],
            "skipped": [],
            "counts": { "touched": 1, "fail": 1, "allowed": 0, "missing_skipped": 0 },
        })
    );
    let schema = schemas::compile("schemas/report-v1.json");
    assert!(schema.is_valid(&report));
    let mut unknown = report;
    unknown["changed"]["extra"] = json!(1);
    assert!(!schema.is_valid(&unknown));
}

#[test]
fn text_formats_lead_with_the_changed_functions() {
    let repo = Repo::new();
    repo.grow_edge();
    let text = |format: &str| run(&repo, &["--format", format]).stdout;

    let human = text("human");
    let section = human.find("Changed functions against main").unwrap();
    let edge = human.find("edge").unwrap();
    let table = human.find('┌').unwrap();
    assert!(section < edge && edge < table, "{human}");

    let markdown = text("markdown");
    let section = markdown.find("## Changed functions").unwrap();
    let row = markdown.find("| fail | `edge` |").unwrap();
    assert!(section < row, "{markdown}");
    assert!(markdown[row..].contains("| CRAP |"), "{markdown}");

    let comment = text("pr-comment");
    let marker = comment.find("<!-- cargo-crap-report -->").unwrap();
    assert_eq!(marker, 0, "{comment}");
    assert_eq!(comment.matches("cargo-crap-report").count(), 1);
    assert!(comment.contains("| fail | `edge` |"), "{comment}");

    let github = slashed(&text("github"));
    let gate: Vec<&str> = github
        .lines()
        .filter(|line| line.contains("title=Changed function"))
        .collect();
    assert_eq!(
        gate,
        ["::warning file=src/lib.rs,line=9,title=Changed function::\
          edge failed the changed gate: CRAP 20.0 is above 15 (CC=4, cov=—)"],
        "{github}"
    );

    let plain = ran(repo
        .crap()
        .args(["--threshold", "15", "--format", "shields"]));
    assert_eq!(text("shields"), plain.stdout);
}

/// The changed section of a text report, up to the report's own heading or
/// table.
fn section(
    repo: &Repo,
    args: &[&str],
    end: &str,
) -> String {
    let text = slashed(&run(repo, args).stdout);
    let end = text.find(end).unwrap_or_else(|| panic!("no {end}: {text}"));
    let start = text.find("Changed functions").expect("a section");
    text[start..end].replace(&repo.base[..12], "<base>")
}

#[test]
fn the_human_section_aligns_its_columns_and_names_what_it_left_out() {
    let repo = Repo::new();
    repo.grow_edge();
    repo.edit_cold();
    let all = section(&repo, &[], "\u{250c}");
    assert_eq!(
        all.trim_end(),
        "Changed functions against main (merge base <base>)\n\
         Verdict  Function  Location         CC  Coverage  CRAP\n\
         fail     edge      ./src/lib.rs:9   4   \u{2014}         20.0\n\
         pass     cold      ./src/lib.rs:16  1   \u{2014}         2.0\n\
         1 of 2 touched functions scores above 15."
    );
    let none = section(&repo, &["--allow", "edge", "--allow", "cold"], "\u{250c}");
    assert_eq!(
        none.trim_end().lines().skip(1).collect::<Vec<_>>(),
        [
            "0 of 2 touched functions score above 15.",
            "Not judged: 2 allowed."
        ]
    );
}

#[test]
fn the_markdown_section_has_a_table_only_for_rows() {
    let repo = Repo::new();
    repo.grow_edge();
    let all = section(&repo, &["--format", "markdown"], "\n## \u{26a0}");
    assert_eq!(
        all.trim_end(),
        "Changed functions\n\n\
         1 of 1 touched function scores above 15.\n\n\
         | Verdict | Function | Location | CC | Coverage | CRAP |\n\
         |---|---|---|---:|---:|---:|\n\
         | fail | `edge` | `./src/lib.rs:9` | 4 | \u{2014} | 20.0 |"
    );
    let none = section(
        &repo,
        &["--format", "markdown", "--allow", "edge"],
        "\n## \u{26a0}",
    );
    assert_eq!(
        none.trim_end(),
        "Changed functions\n\n\
         0 of 1 touched function score above 15.\n\n\
         Not judged: 1 allowed."
    );
}

#[test]
fn a_pr_comment_lists_25_changed_rows_failures_first() {
    let repo = Repo::new();
    let added: Vec<String> = (0..30)
        .map(|i| function(&format!("new_{i:02}"), if i == 29 { 4 } else { 1 }))
        .collect();
    repo.append("src/lib.rs", &added.join("\n"));

    let comment = run(&repo, &["--format", "pr-comment"]).stdout;

    let rows: Vec<&str> = comment
        .lines()
        .filter(|line| line.starts_with("| fail |") || line.starts_with("| pass |"))
        .collect();
    assert_eq!(rows.len(), 25);
    assert!(rows[0].contains("new_29"), "{}", rows[0]);
    assert!(
        comment.contains("and 5 more changed functions"),
        "{comment}"
    );
    let all = run(&repo, &["--format", "markdown"]).stdout;
    assert_eq!(all.matches("| pass |").count(), 29);
}

#[test]
fn a_summary_reports_the_changed_counts_without_rows() {
    let repo = Repo::new();
    repo.grow_edge();
    for format in ["human", "markdown", "pr-comment"] {
        let text = run(&repo, &["--summary", "--format", format]).stdout;
        assert!(
            text.contains("Changed functions: 1 touched, 1 above 15."),
            "{text}"
        );
        assert!(!text.contains("| fail |"), "{text}");
    }
}

#[test]
fn workspace_links_and_annotations_point_into_the_repository() {
    let repo = workspace();
    repo.write("one/src/lib.rs", &function("work", 4));
    let markdown = run(
        &repo,
        &[
            "--workspace",
            "--format=markdown",
            "--repo-url=https://example.test/o/r",
            "--commit-ref=abc",
        ],
    )
    .stdout;
    let row = markdown
        .lines()
        .find(|line| line.starts_with("| fail |"))
        .unwrap();
    assert!(
        row.contains("(https://example.test/o/r/blob/abc/one/src/lib.rs#L1)"),
        "{row}"
    );
    assert!(slashed(row).contains("`one/src/lib.rs:1`"), "{row}");
    let github = slashed(&run(&repo, &["--workspace", "--format=github"]).stdout);
    assert!(
        github.contains("file=one/src/lib.rs,line=1,title=Changed function"),
        "{github}"
    );
}
