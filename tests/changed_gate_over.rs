//! Acceptance tests of `fail-changed-over = false` (spec 67), one per
//! scenario.

#[path = "support/repo.rs"]
mod repo;
#[path = "support/schemas.rs"]
mod schemas;

use repo::{Ran, Repo, function, ran};
use serde_json::{Value, json};

const LIB: &str = "src/lib.rs";
const CONFIG: &str = ".cargo-crap.toml";
const KEY: &str = "fail-changed-over = false\n";

type Edit<'a> = &'a dyn Fn(&Repo);
/// The files of a base commit.
type Files<'a> = &'a [(&'a str, &'a str)];
/// A function with its `change` and its `verdict`.
type Row<'a> = (&'a str, &'a str, &'a str);

/// The spec 63 repository with the key set.
fn keyed() -> Repo {
    let repo = Repo::new();
    repo.write(CONFIG, KEY);
    repo
}

fn run(
    repo: &Repo,
    args: &[&str],
) -> Ran {
    ran(repo
        .crap()
        .args(["--threshold", "15", "--base", "main"])
        .args(args))
}

/// "The gate": `cargo crap --threshold 15 --base main --fail-changed`.
fn gate(
    repo: &Repo,
    args: &[&str],
) -> Ran {
    run(repo, &[&["--fail-changed"], args].concat())
}

/// "The plan": `cargo crap --threshold 15 --base main --coverage-plan`.
fn plan(
    repo: &Repo,
    args: &[&str],
) -> Ran {
    run(repo, &[&["--coverage-plan"], args].concat())
}

/// The `changed` object and the exit code of a JSON gate run.
fn changed(repo: &Repo) -> (Value, i32) {
    let run = gate(repo, &["--format", "json"]);
    (run.json()["changed"].clone(), run.code)
}

/// `key` of each entry, after its function name.
fn column(
    section: &Value,
    key: &str,
) -> Vec<(String, Value)> {
    section["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let name = entry["function"].as_str().expect("a name").to_owned();
            (name, entry[key].clone())
        })
        .collect()
}

fn edit_literal(
    repo: &Repo,
    path: &str,
    name: &str,
    cc: usize,
) {
    let source = function(name, cc);
    repo.edit(path, &source, &source.replace("return 1;", "return 9;"));
}

fn edit_hot(repo: &Repo) {
    edit_literal(repo, LIB, "hot", 5);
}

fn resize(
    repo: &Repo,
    name: &str,
    from: usize,
    to: usize,
) {
    repo.edit(LIB, &function(name, from), &function(name, to));
}

fn assert_valid(
    schema: &str,
    document: &Value,
) {
    let schema = schemas::compile(schema);
    let errors: Vec<String> = schema
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{document:#}");
}

#[test]
fn an_edited_function_above_the_threshold_fails_only_when_its_complexity_rose() {
    let cases: [(&str, Edit<'_>, &str, i32); 6] = [
        ("hot literal", &edit_hot, "over", 0),
        ("hot shrinks", &|repo| resize(repo, "hot", 5, 4), "over", 0),
        ("hot grows", &|repo| resize(repo, "hot", 5, 6), "fail", 1),
        ("edge grows", &Repo::grow_edge, "fail", 1),
        (
            "edge literal",
            &|repo| edit_literal(repo, LIB, "edge", 3),
            "pass",
            0,
        ),
        (
            "fresh",
            &|repo| repo.append(LIB, &function("fresh", 4)),
            "fail",
            1,
        ),
    ];
    for (name, edit, verdict, expected) in cases {
        let repo = keyed();
        edit(&repo);

        let (changed, code) = changed(&repo);

        assert_eq!(changed["entries"].as_array().map(Vec::len), Some(1));
        assert_eq!(changed["entries"][0]["verdict"], verdict, "{name}");
        assert_eq!(code, expected, "{name}");
    }
}

#[test]
fn without_the_key_every_touched_function_above_the_threshold_fails() {
    for config in ["", "fail-changed-over = true\n"] {
        let repo = Repo::new();
        repo.write(CONFIG, config);
        edit_hot(&repo);

        assert_eq!(gate(&repo, &[]).code, 1, "{config:?}");
        let plan = plan(&repo, &[]);
        assert_eq!(plan.code, 1, "{config:?}");
        assert_eq!(
            plan.stdout.lines().last(),
            Some("1 of 1 touched function needs coverage."),
            "{config:?}"
        );
    }
}

#[test]
fn a_function_without_a_certain_match_at_the_merge_base_counts_as_new() {
    let hot = function("hot", 5);
    let cases: [(&str, Edit<'_>, &[Row<'_>]); 4] = [
        (
            "renamed",
            &|repo| repo.edit(LIB, "fn hot(", "fn renamed("),
            &[("renamed", "new", "fail")],
        ),
        (
            "moved",
            &|repo| {
                repo.edit(LIB, &hot, "");
                repo.write("src/other.rs", &hot);
            },
            &[("hot", "new", "fail")],
        ),
        (
            "file renamed",
            &|repo| {
                repo.git(&["mv", LIB, "src/main.rs"]);
                edit_literal(repo, "src/main.rs", "hot", 5);
            },
            &[("hot", "edited", "over")],
        ),
        (
            "two of the name",
            &|repo| {
                edit_hot(repo);
                repo.append(LIB, &format!("mod inner {{\n{hot}}}\n"));
            },
            &[("hot", "new", "fail"), ("hot", "new", "fail")],
        ),
    ];
    for (name, edit, expected) in cases {
        let repo = keyed();
        edit(&repo);

        let (changed, _) = changed(&repo);

        let kinds = column(&changed, "change");
        let verdicts = column(&changed, "verdict");
        let found: Vec<_> = kinds
            .iter()
            .zip(&verdicts)
            .map(|((function, kind), (_, verdict))| {
                (
                    function.as_str(),
                    kind.as_str().expect("a kind"),
                    verdict.as_str().expect("a verdict"),
                )
            })
            .collect();
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn a_base_file_that_does_not_parse_makes_its_functions_new() {
    let broken = "fn broken() {\n";
    let repo = Repo::with(&[(LIB, &format!("{}\n{broken}", function("hot", 5)))]);
    repo.write(CONFIG, KEY);
    repo.edit(LIB, broken, "");
    edit_hot(&repo);

    let run = gate(&repo, &[]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stdout.contains("fail     hot"), "{}", run.stdout);
}

/// Implementation Notes, "Test code": what the run would not have scored at
/// the merge base has no match there.
#[test]
fn code_that_only_tests_compiled_at_the_merge_base_counts_as_new() {
    let hot = function("hot", 5);
    let gated = "#[cfg(test)]\nmod helper;\n";
    let ungate: Edit<'_> = &|repo| repo.edit(LIB, "#[cfg(test)]\n", "");
    let cases: [(&str, Files<'_>, &str, &str, Edit<'_>); 6] = [
        (
            "ungated",
            &[(LIB, gated), ("src/helper.rs", &hot)],
            "src/helper.rs",
            "fail",
            ungate,
        ),
        (
            "below an ungated module",
            &[
                (LIB, gated),
                ("src/helper.rs", "mod deep;\n"),
                ("src/helper/deep.rs", &hot),
            ],
            "src/helper/deep.rs",
            "fail",
            ungate,
        ),
        (
            "renamed and ungated",
            &[(LIB, gated), ("src/helper.rs", &hot)],
            "src/real.rs",
            "fail",
            &|repo| {
                repo.git(&["mv", "src/helper.rs", "src/real.rs"]);
                repo.write(LIB, "mod real;\n");
            },
        ),
        (
            "moved out of tests/",
            &[(LIB, "\n"), ("tests/util.rs", &hot)],
            "src/util.rs",
            "fail",
            &|repo| {
                repo.git(&["mv", "tests/util.rs", "src/util.rs"]);
                repo.write(LIB, "mod util;\n");
            },
        ),
        (
            "gated beside a plain declaration",
            &[
                (LIB, &format!("{gated}#[cfg(not(test))]\nmod helper;\n")),
                ("src/helper.rs", &hot),
            ],
            "src/helper.rs",
            "over",
            &|repo| repo.write(LIB, "mod helper;\n"),
        ),
        (
            "gated beside a changed text file that shows a declaration",
            &[
                (LIB, gated),
                ("src/helper.rs", &hot),
                ("src/notes.md", "mod helper;\n"),
            ],
            "src/helper.rs",
            "fail",
            &|repo| {
                ungate(repo);
                repo.write("src/notes.md", "None.\n");
            },
        ),
    ];
    for (name, base, file, verdict, edit) in cases {
        let repo = Repo::with(base);
        repo.write(CONFIG, KEY);
        edit(&repo);
        edit_literal(&repo, file, "hot", 5);

        let (changed, code) = changed(&repo);
        assert_eq!(changed["entries"][0]["verdict"], verdict, "{name}");
        assert_eq!(code, i32::from(verdict == "fail"), "{name}");
        assert_eq!(plan(&repo, &[]).code, code, "{name}, plan");

        repo.write(CONFIG, &format!("{KEY}include-tests = true\n"));
        let (with_tests, _) = self::changed(&repo);
        assert_eq!(with_tests["entries"][0]["verdict"], "over", "{name}");
    }
}

#[test]
fn complexity_is_compared_with_the_runs_try_weight() {
    let source = |tries: &str| {
        let branches = "    if x() { return None; }\n".repeat(4);
        format!("pub fn hot() -> Option<i32> {{\n{branches}{tries}    None\n}}\n")
    };
    for (weight, verdict, code) in [("try-weight = 0.0\n", "over", 0), ("", "fail", 1)] {
        let repo = Repo::with(&[(LIB, &source(""))]);
        repo.write(CONFIG, &format!("{KEY}{weight}"));
        repo.write(LIB, &source("    y()?;\n"));

        let (changed, found) = changed(&repo);

        assert_eq!(changed["entries"][0]["verdict"], verdict, "{weight:?}");
        assert_eq!(found, code, "{weight:?}");
    }
}

#[test]
fn the_key_alone_turns_no_gate_on() {
    let repo = keyed();
    repo.append(LIB, &function("fresh", 4));

    let without_base = ran(repo.crap().args(["--threshold", "15"]));
    let with_base = run(&repo, &[]);

    assert_eq!((without_base.code, with_base.code), (0, 0));
    assert!(!without_base.stdout.contains("Changed functions"));
    assert!(with_base.stdout.contains("Changed functions"));
}

#[test]
fn the_plan_asks_for_coverage_only_where_the_gate_could_fail() {
    let cases: [(&str, Edit<'_>, &str, i32); 7] = [
        ("hot literal", &edit_hot, "pass", 0),
        ("hot shrinks", &|repo| resize(repo, "hot", 5, 4), "pass", 0),
        (
            "hot grows",
            &|repo| resize(repo, "hot", 5, 6),
            "needs-coverage",
            1,
        ),
        ("hot to 16", &|repo| resize(repo, "hot", 5, 16), "fail", 1),
        (
            "a(4)",
            &|repo| repo.append(LIB, &function("a", 4)),
            "needs-coverage",
            1,
        ),
        (
            "a(16)",
            &|repo| repo.append(LIB, &function("a", 16)),
            "fail",
            1,
        ),
        (
            "hot literal and a(4)",
            &|repo| {
                edit_hot(repo);
                repo.append(LIB, &function("a", 4));
            },
            "needs-coverage",
            1,
        ),
    ];
    for (name, edit, decision, code) in cases {
        let repo = keyed();
        edit(&repo);

        let json = plan(&repo, &["--format", "json"]);

        assert_eq!(json.json()["decision"], decision, "{name}");
        assert_eq!(json.code, code, "{name}");
        assert_eq!(plan(&repo, &[]).code, code, "{name}, human");
    }
}

#[test]
fn an_old_function_that_always_scores_above_the_threshold_needs_no_coverage() {
    let repo = Repo::with(&[(LIB, &function("old", 20))]);
    repo.write(CONFIG, KEY);
    edit_literal(&repo, LIB, "old", 20);

    for args in [&[][..], &["--missing", "skip"]] {
        let run = plan(&repo, args);
        assert_eq!(run.code, 0, "{args:?}: {}", run.stdout);
    }
}

#[test]
fn the_human_plan_claims_no_more_than_the_gate_checks() {
    let repo = keyed();
    edit_hot(&repo);

    let run = plan(&repo, &[]);

    assert_eq!(
        run.stdout.lines().last(),
        Some("No coverage run is needed: no touched function can fail the gate."),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains("can score above"), "{}", run.stdout);
}

/// `hot`, which was above the threshold already, and the new `fresh`.
fn hot_and_fresh() -> Repo {
    let repo = keyed();
    edit_hot(&repo);
    repo.append(LIB, &function("fresh", 4));
    repo
}

#[test]
fn the_json_report_explains_each_verdict() {
    let repo = hot_and_fresh();
    let run = gate(&repo, &["--format", "json"]);
    let document = run.json();
    let changed = &document["changed"];

    assert_eq!(changed["fail_changed_over"], false);
    assert_eq!(
        changed["counts"],
        json!({"touched": 2, "fail": 1, "over": 1, "allowed": 0, "missing_skipped": 0})
    );
    let named = |hot: Value, fresh: Value| vec![("hot".into(), hot), ("fresh".into(), fresh)];
    assert_eq!(
        column(changed, "change"),
        named(json!("edited"), json!("new"))
    );
    assert_eq!(
        column(changed, "base_cyclomatic"),
        named(json!(5.0), json!(null))
    );
    assert_valid("schemas/report-v1.json", &document);

    repo.write("base.json", &run.stdout);
    let delta = gate(&repo, &["--format", "json", "--baseline", "base.json"]).json();
    assert_eq!(delta["changed"]["counts"]["over"], 1);
    assert_valid("schemas/delta-v2.json", &delta);
}

#[test]
fn the_json_plan_names_the_rule_it_used() {
    let repo = keyed();
    edit_hot(&repo);

    let document = plan(&repo, &["--format", "json"]).json();

    assert_eq!(document["fail_changed_over"], false);
    let hot = &document["entries"][0];
    assert_eq!(hot["outcome"], "pass");
    assert_eq!(hot["worst"], 30.0);
    assert_valid("schemas/coverage-plan-v1.json", &document);
}

#[test]
fn text_formats_keep_over_apart_from_fail() {
    let repo = hot_and_fresh();
    let verdict_line = "1 of 2 touched functions fails the gate at threshold 15. \
                        1 over: above the threshold, but no more complex than before.";
    for (format, fresh, hot) in [
        ("human", "fail     fresh", "over     hot"),
        ("markdown", "| fail | `fresh`", "| over | `hot`"),
        ("pr-comment", "| fail | `fresh`", "| over | `hot`"),
    ] {
        let run = gate(&repo, &["--format", format]);
        let at = |text: &str| {
            run.stdout
                .find(text)
                .unwrap_or_else(|| panic!("{format} lacks {text:?}: {}", run.stdout))
        };
        assert!(at(fresh) < at(hot), "{format}: {}", run.stdout);
        at(verdict_line);
        assert_eq!(run.code, 1, "{format}");
    }

    let summary = gate(&repo, &["--summary"]).stdout;
    assert!(
        summary.contains("Changed functions: 2 touched, 1 failing, 1 over at threshold 15."),
        "{summary}"
    );

    let github = gate(&repo, &["--format", "github"]).stdout;
    let failed: Vec<&str> = github
        .lines()
        .filter(|line| line.contains("failed the changed gate"))
        .collect();
    assert_eq!(failed.len(), 1, "{github}");
    assert!(failed[0].contains("::fresh failed"), "{github}");
}

#[test]
fn the_verdict_line_leaves_over_out_when_nothing_is_over() {
    let repo = keyed();
    repo.append(LIB, &function("fresh", 4));

    let run = gate(&repo, &[]);

    assert!(
        run.stdout
            .contains("1 of 1 touched function fails the gate at threshold 15.\n"),
        "{}",
        run.stdout
    );
    assert!(!run.stdout.contains("over:"), "{}", run.stdout);
}

/// Spec 44's goldens cover the runs without `--base`.
#[test]
fn a_run_without_the_key_is_unchanged() {
    let unkeyed = |config: &str| {
        let repo = Repo::new();
        repo.write(CONFIG, config);
        edit_hot(&repo);
        repo.append(LIB, &function("fresh", 3));
        repo
    };
    let repo = unkeyed("");
    let against = format!("against main (merge base {})", &repo.base[..12]);

    let human = gate(&repo, &[]).stdout.replace('\\', "/");
    assert!(
        human.starts_with(&format!(
            "Changed functions {against}\n\
             Verdict  Function  Location         CC  Coverage  CRAP\n\
             fail     hot       ./src/lib.rs:1   5   —         30.0\n\
             pass     fresh     ./src/lib.rs:19  3   —         12.0\n\
             1 of 2 touched functions scores above 15.\n"
        )),
        "{human}"
    );
    let summary = gate(&repo, &["--summary"]).stdout;
    assert!(
        summary.contains("Changed functions: 2 touched, 1 above 15."),
        "{summary}"
    );
    let plan_text = plan(&repo, &[]).stdout.replace('\\', "/");
    assert_eq!(
        plan_text,
        format!(
            "Coverage plan {against}\n\
             Outcome         Function  Location        CC  CRAP range\n\
             needs coverage  hot       ./src/lib.rs:1  5   5.0 to 30.0\n\
             1 of 2 touched functions needs coverage.\n"
        )
    );

    let (changed, _) = changed(&repo);
    let keys = |value: &Value| -> Vec<String> {
        let mut keys: Vec<String> = value
            .as_object()
            .expect("an object")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(
        keys(&changed),
        ["base", "counts", "entries", "head", "skipped", "threshold"]
    );
    assert_eq!(
        keys(&changed["counts"]),
        ["allowed", "fail", "missing_skipped", "touched"]
    );
    assert_eq!(
        keys(&changed["entries"][0]),
        [
            "coverage",
            "crap",
            "cyclomatic",
            "end_line",
            "file",
            "function",
            "line",
            "verdict"
        ]
    );
    let document = plan(&repo, &["--format", "json"]).json();
    assert!(document.get("fail_changed_over").is_none(), "{document:#}");

    let explicit = unkeyed("fail-changed-over = true\n");
    assert_eq!(
        plan(&explicit, &["--format", "json"]).json()["entries"],
        document["entries"]
    );
}
