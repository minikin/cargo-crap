//! Acceptance tests of the coverage plan (spec 64), one per scenario.

#[path = "support/repo.rs"]
mod repo;
#[path = "support/schemas.rs"]
mod schemas;

use repo::{Ran, Repo, function, ran, slashed, slashed_entries, workspace};
use serde_json::{Value, json};

const LIB: &str = "src/lib.rs";

/// "The plan": `cargo crap --threshold 15 --base main --coverage-plan`,
/// plus `args`.
fn plan(
    repo: &Repo,
    args: &[&str],
) -> Ran {
    ran(repo
        .crap()
        .args(["--threshold", "15", "--base", "main", "--coverage-plan"])
        .args(args))
}

/// The spec 63 repository with `functions` appended to `src/lib.rs`.
fn appended(functions: &[(&str, usize)]) -> Repo {
    let repo = Repo::new();
    for &(name, cc) in functions {
        repo.append(LIB, &function(name, cc));
    }
    repo
}

fn outcomes(plan: &Value) -> Vec<(&str, &str)> {
    plan["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let text = |key: &str| entry[key].as_str().expect("a string");
            (text("function"), text("outcome"))
        })
        .collect()
}

#[test]
fn the_plan_classifies_each_touched_function() {
    let (pass, needs, fail) = ("pass", "needs-coverage", "fail");
    for (functions, decision, expected, code) in [
        (&[("a", 3)][..], pass, &[("a", pass)][..], 0),
        (&[("a", 4)], needs, &[("a", needs)], 1),
        (&[("a", 15)], needs, &[("a", needs)], 1),
        (&[("a", 16)], fail, &[("a", fail)], 1),
        (
            &[("a", 3), ("b", 4)],
            needs,
            &[("a", pass), ("b", needs)],
            1,
        ),
        (
            &[("a", 4), ("b", 16)],
            fail,
            &[("a", needs), ("b", fail)],
            1,
        ),
    ] {
        let run = plan(&appended(functions), &["--format", "json"]);
        let document = run.json();
        assert_eq!(document["decision"], decision, "{functions:?}");
        assert_eq!(outcomes(&document), expected, "{functions:?}");
        assert_eq!(run.code, code, "{functions:?}");
    }
}

#[test]
fn the_bound_is_exact_at_the_threshold() {
    for (cc, threshold, code) in [
        (1, "2", 0),
        (1, "1.999", 1),
        (5, "30", 0),
        (6, "30", 1),
        (6, "42", 0),
    ] {
        let repo = appended(&[("a", cc)]);
        let run = ran(repo.crap().args([
            "--base",
            "main",
            "--coverage-plan",
            "--threshold",
            threshold,
        ]));
        assert_eq!(run.code, code, "CC {cc} at {threshold}: {}", run.stderr);
    }
}

#[test]
fn a_diff_without_a_scored_function_needs_no_coverage() {
    let repo = Repo::new();
    repo.write("README.md", "edited\n");
    let run = plan(&repo, &[]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(
        run.stdout.contains("No coverage run is needed"),
        "{}",
        run.stdout
    );
}

#[test]
fn untouched_functions_do_not_ask_for_coverage() {
    let repo = Repo::new();
    repo.edit_cold();
    let run = plan(&repo, &[]);
    assert_eq!(run.code, 0, "{}", run.stdout);
}

#[test]
fn allowed_functions_do_not_ask_for_coverage() {
    let repo = appended(&[("a", 4)]);
    let run = plan(&repo, &["--allow", "a", "--format", "json"]);
    assert_eq!(run.code, 0, "{}", run.stdout);
    let document = run.json();
    assert_eq!(document["entries"], json!([]));
    assert_eq!(document["counts"]["allowed"], 1);
}

#[test]
fn a_configured_try_weight_changes_the_bound() {
    let repo = Repo::new();
    repo.append(
        LIB,
        "pub fn a(x: Option<i32>) -> Option<i32> {\n    x?;\n    x?;\n    x?;\n    x?;\n    x?;\n    x?;\n    x\n}\n",
    );
    assert_eq!(plan(&repo, &[]).code, 1);
    repo.write(".cargo-crap.toml", "try-weight = 0.0\n");
    assert_eq!(plan(&repo, &[]).code, 0);
}

#[test]
fn under_missing_skip_no_function_fails_without_coverage() {
    let repo = appended(&[("a", 16)]);
    let run = plan(&repo, &["--missing", "skip", "--format", "json"]);
    assert_eq!(run.json()["decision"], "needs-coverage");
    assert_eq!(run.code, 1);
}

#[test]
fn the_human_plan_names_what_needs_coverage() {
    let repo = appended(&[("a", 3), ("b", 4)]);
    let run = plan(&repo, &[]);
    let row = run
        .stdout
        .lines()
        .find(|line| line.starts_with("needs coverage"))
        .unwrap_or_else(|| panic!("no row: {}", run.stdout));
    let row = slashed(row);
    let cells: Vec<&str> = row
        .split("  ")
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    assert_eq!(
        cells,
        ["needs coverage", "b", "./src/lib.rs:25", "4", "4.0 to 20.0"]
    );
    assert_eq!(
        run.stdout.lines().last(),
        Some("1 of 2 touched functions needs coverage."),
        "{}",
        run.stdout
    );
}

#[test]
fn the_human_plan_counts_allowed_functions_when_there_are_any() {
    let repo = appended(&[("a", 4)]);
    assert!(!plan(&repo, &[]).stdout.contains("Not judged"));
    let text = plan(&repo, &["--allow", "a"]).stdout;
    assert!(text.contains("Not judged: 1 allowed.\n"), "{text}");
}

#[test]
fn the_human_plan_says_what_fails_whatever_the_coverage() {
    let run = plan(&appended(&[("a", 4), ("b", 16)]), &[]);
    assert_eq!(
        run.stdout.lines().last(),
        Some("1 of 2 touched functions fails whatever the coverage."),
        "{}",
        run.stdout
    );
}

#[test]
fn the_json_plan_is_versioned_and_names_crates() {
    let repo = workspace();
    repo.append("one/src/lib.rs", &function("a", 4));
    let run = plan(&repo, &["--workspace", "--format", "json"]);
    let document = run.json();
    let schema = schemas::compile("schemas/coverage-plan-v1.json");
    let errors: Vec<String> = schema
        .iter_errors(&document)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{document:#}");
    assert_eq!(document["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(document["base"]["merge_base"], repo.base.as_str());
    assert_eq!(
        slashed_entries(&document),
        json!([{
            "file": "one/src/lib.rs",
            "function": "a",
            "line": 7,
            "cyclomatic": 4.0,
            "best": 4.0,
            "worst": 20.0,
            "crate": "one",
            "outcome": "needs-coverage",
            "change": "new",
            "base_cyclomatic": null,
        }])
    );
    assert_eq!(
        document["counts"],
        json!({"touched": 1, "pass": 0, "needs_coverage": 1, "fail": 0, "allowed": 0})
    );
}

/// `change` and `base_cyclomatic` of each entry, by function name.
fn base_sides(repo: &Repo) -> Vec<(String, String, Option<f64>)> {
    let document = plan(repo, &["--format", "json"]).json();
    let schema = schemas::compile("schemas/coverage-plan-v1.json");
    assert!(schema.is_valid(&document), "{document:#}");
    document["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let text = |key: &str| entry[key].as_str().expect("a string").to_owned();
            (
                text("function"),
                text("change"),
                entry["base_cyclomatic"].as_f64(),
            )
        })
        .collect()
}

/// A repository whose base holds `source` in `src/old.rs`.
fn based_on(source: &str) -> Repo {
    Repo::with(&[(LIB, "mod old;\n"), ("src/old.rs", source)])
}

#[test]
fn an_entry_tells_a_new_function_from_an_edited_one() {
    const OLD: &str = "src/old.rs";
    let old = function("old", 20);
    let grown = function("old", 21);
    let in_module = |name: &str, source: &str| format!("mod {name} {{\n{source}}}\n");
    let new = |name: &str| (name.to_owned(), "new".to_owned(), None);
    let edited = ("old".to_owned(), "edited".to_owned(), Some(20.0));

    let repo = based_on(&old);
    repo.append(OLD, &function("a", 16));
    assert_eq!(base_sides(&repo), [new("a")], "appended");

    let repo = based_on(&old);
    repo.write(OLD, &grown);
    assert_eq!(base_sides(&repo), std::slice::from_ref(&edited), "edited");

    let repo = based_on(&old);
    repo.write(OLD, &function("renamed", 20));
    assert_eq!(base_sides(&repo), [new("renamed")], "renamed");

    let repo = based_on(&format!("{old}{}", function("stays", 1)));
    repo.write(OLD, &function("stays", 1));
    repo.write("src/other.rs", &old);
    assert_eq!(base_sides(&repo), [new("old")], "moved to another file");

    let repo = based_on(&old);
    repo.write(LIB, "mod moved;\n");
    repo.git(&["mv", OLD, "src/moved.rs"]);
    repo.write("src/moved.rs", &grown);
    assert_eq!(base_sides(&repo), [edited], "file renamed");

    let repo = based_on(&format!("{}{}", in_module("a", &old), in_module("b", &old)));
    repo.write(OLD, &grown);
    assert_eq!(base_sides(&repo), [new("old")], "two at the base");

    let repo = based_on(&old);
    repo.write(OLD, &format!("{grown}{}", in_module("a", &old)));
    assert_eq!(base_sides(&repo), [new("old"), new("old")], "two now");

    let repo = based_on("fn broken() {");
    repo.write(OLD, &old);
    assert_eq!(base_sides(&repo), [new("old")], "unparsable base");
}

#[test]
fn the_base_complexity_uses_the_configured_try_weight() {
    let source = "pub fn old() -> Option<i32> {\n    f()?;\n    f()?;\n    f()\n}\n";
    let repo = Repo::with(&[(LIB, source), (".cargo-crap.toml", "try-weight = 0.5\n")]);
    repo.write(LIB, &source.replacen("f()?", "f()?;\n    f()?", 1));
    assert_eq!(
        base_sides(&repo),
        [("old".to_owned(), "edited".to_owned(), Some(2.0))]
    );
}

#[test]
fn an_included_test_function_is_compared_with_its_base() {
    let source = "#[test]\nfn old() {\n    f();\n}\n";
    let edited = source.replace("f();", "if true { f(); }");
    let repo = Repo::with(&[(LIB, source), (".cargo-crap.toml", "")]);
    repo.write(LIB, &edited);
    assert_eq!(base_sides(&repo), []);
    let repo = Repo::with(&[
        (LIB, source),
        (".cargo-crap.toml", "include-tests = true\n"),
    ]);
    repo.write(LIB, &edited);
    assert_eq!(
        base_sides(&repo),
        [("old".to_owned(), "edited".to_owned(), Some(1.0))]
    );
}

#[test]
fn the_plan_is_written_to_the_output_file() {
    let repo = appended(&[("a", 3)]);
    let run = plan(&repo, &["--format", "json", "--output", "plan.json"]);
    assert_eq!((run.code, run.stdout.as_str()), (0, ""), "{}", run.stderr);
    let document: Value = serde_json::from_str(&repo.read("plan.json")).expect("JSON");
    assert_eq!(document["decision"], "pass");
}

#[test]
fn options_the_plan_cannot_honour_exit_2() {
    let base = ["--base", "main"];
    for (args, config, named) in [
        (&[][..], "", "requires --base"),
        (&["--lcov", "lcov.info"], "", "--lcov"),
        (&["--baseline", "base.json"], "", "--baseline"),
        (&["--fail-above"], "", "fail-above"),
        (&["--threshold", "15"], "fail-above = true\n", "fail-above"),
        (
            &["--threshold", "15"],
            "fail-regression = true\n",
            "fail-regression",
        ),
        (&["--format", "markdown"], "", "--format"),
        (&["--threshold", "nan"], "", "--threshold"),
    ] {
        let repo = Repo::new();
        repo.write(".cargo-crap.toml", config);
        repo.write("out", "keep");
        let mut command = repo.crap();
        command.args(["--coverage-plan", "--output", "out"]);
        if !args.is_empty() {
            command.args(base).args(args);
        }
        let run = ran(&mut command);
        assert_eq!(run.code, 2, "{args:?} {config:?}: {}", run.stderr);
        assert!(run.stderr.contains(named), "{args:?}: {}", run.stderr);
        assert_eq!(repo.read("out"), "keep", "{args:?}");
    }
}

#[test]
fn a_changed_file_that_does_not_parse_exits_2() {
    let repo = Repo::new();
    repo.append(LIB, "fn broken() {");
    let run = plan(&repo, &[]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.stderr.contains(LIB), "{}", run.stderr);
}
