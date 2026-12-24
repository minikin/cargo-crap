//! Optional persistent configuration via `.cargo-crap.toml`.
//!
//! The file is searched for by walking up from the current working directory.
//! CLI flags always take precedence over values in the config file — the
//! config only fills in values the user did not explicitly provide.
//!
//! ## Example `.cargo-crap.toml`
//!
//! ```toml
//! threshold = 30.0
//! fail-above = true
//! missing = "pessimistic"
//! # Appends to the default exclusions (tests/**, benches/**, examples/**).
//! exclude = ["src/generated/**"]
//! # Replaces the default-exclude list. `[]` disables it entirely.
//! default-excludes = ["benches/**", "examples/**"]
//! # `allow` accepts both function-name globs and path globs (any entry
//! # containing `/` or `**` is treated as a path glob).
//! allow = ["generated::*", "src/generated/**"]
//! # Final entry ordering: "crap" (default) or "file" (stable for baselines).
//! sort = "file"
//! # Show Unchanged rows in --baseline mode (human / markdown).
//! show_unchanged = true
//! # Hide entries scoring below this; keep only the N worst offenders.
//! min = 5.0
//! top = 20
//! # Exit 1 when any score rises against --baseline.
//! fail-regression = true
//! # Exit 1 when a function changed since --base scores above the threshold.
//! fail-changed = true
//! # With false, an edited function fails only if its complexity rose too.
//! fail-changed-over = true
//! # Regression-detector tolerance, and a cap on analysis threads.
//! epsilon = 0.01
//! jobs = 4
//! # Append an Uncovered column (uncovered line ranges) to the human,
//! # markdown, and pr-comment outputs.
//! uncovered-hints = true
//! # What each `?` operator adds to cyclomatic complexity. 1.0 (default) is
//! # classical McCabe; 0.0 makes error propagation free. Any value 0..=100.
//! try-weight = 0.5
//! # Structural duplicate detection (--duplicates).
//! [duplicates]
//! enabled = false
//! threshold = 0.82
//! min-nodes = 20
//! # Advisory triage of each reported pair by a TypeSafe model. Sends the
//! # two function bodies to the API; the key comes from TYPESAFE_API_KEY.
//! [duplicates.triage]
//! enabled = false
//! model = "jev-latest"
//! confidence-floor = 0.5
//! # Structural maintainability signals (spec 43).
//! [signals]
//! enabled = true
//! # Signals whose regression trips --fail-regression (this is the default).
//! gate = ["nesting", "bumps", "bool-ops", "stubs"]
//! # Optional ceilings for functions new since the baseline.
//! [signals.limits]
//! nesting = 4
//! ```

use crate::merge::{MissingCoveragePolicy, SortOrder};
pub use crate::score::DEFAULT_TRY_WEIGHT;
pub use crate::signals::config::{SignalLimitsConfig, SignalsConfig};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Persistent settings loaded from `.cargo-crap.toml`.
///
/// All fields are optional — only the keys present in the config file override
/// the built-in defaults. CLI flags take precedence over every field here.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    /// CRAP score above which a function is considered "crappy".
    pub threshold: Option<f64>,

    /// Exit non-zero if any function's CRAP score exceeds `threshold`.
    pub fail_above: Option<bool>,

    /// How to handle functions with no coverage data.
    /// One of `"pessimistic"` (default), `"optimistic"`, or `"skip"`.
    pub missing: Option<MissingCoveragePolicy>,

    /// Glob patterns for source files to skip (relative to `--path`).
    #[serde(default)]
    pub exclude: Vec<String>,

    /// Replaces the built-in default-exclude list (`tests/**`, `benches/**`,
    /// `examples/**`) wholesale. `[]` disables default exclusions; a subset
    /// re-includes some directories; a superset extends the defaults.
    /// Accepted as `default-excludes` (house style) or `default_excludes`.
    /// Unlike `exclude`, which appends, this key replaces.
    #[serde(alias = "default_excludes")]
    pub default_excludes: Option<Vec<String>>,

    /// Analyze test code like any other source: `#[test]` functions,
    /// everything under `#[cfg(test)]`, and `tests/**` unless
    /// `default-excludes` is set. Defaults to false.
    /// Accepted as `include-tests` (house style) or `include_tests`.
    #[serde(alias = "include_tests")]
    pub include_tests: Option<bool>,

    /// Only show the top N crappiest functions.
    pub top: Option<usize>,

    /// Only show functions with a CRAP score at or above this value.
    pub min: Option<f64>,

    /// Glob patterns for function names to suppress from the report.
    /// Supports `*` (matches any chars including `::`) and `?`.
    /// Example: `"Foo::*"` suppresses all methods on `Foo`.
    #[serde(default)]
    pub allow: Vec<String>,

    /// Exit non-zero if any function regressed since `--baseline`.
    pub fail_regression: Option<bool>,

    /// Exit non-zero if a function changed since `--base` scores above
    /// `threshold`. Has no effect without `--base`.
    pub fail_changed: Option<bool>,

    /// Whether the changed-function gate also fails an edited function that
    /// is above `threshold` without having become more complex. `true` when
    /// unset. Turns no gate on by itself.
    pub fail_changed_over: Option<bool>,

    /// Maximum number of threads used by `analyze_tree` for parallel file
    /// analysis. `None` lets rayon size the pool to the host. Must be
    /// non-zero when set.
    pub jobs: Option<usize>,

    /// Tolerance for the regression detector. Score deltas with absolute
    /// value at or below this are reported as `Unchanged`. Must be
    /// non-negative when set.
    pub epsilon: Option<f64>,

    /// Final ordering of report entries. One of `"crap"` (default, CRAP score
    /// descending) or `"file"` (`(file, function, line)` ascending).
    pub sort: Option<SortOrder>,

    /// In `--baseline` mode, show `Unchanged` rows in the human and markdown
    /// tables. Defaults to false: only changed functions are listed.
    /// Accepted as `show-unchanged` (house style) or `show_unchanged`.
    #[serde(alias = "show_unchanged")]
    pub show_unchanged: Option<bool>,

    /// Append an `Uncovered` column (uncovered line ranges per function) to
    /// the human, markdown, and pr-comment outputs. Defaults to false.
    /// Config-only — there is deliberately no CLI flag. Accepted as
    /// `uncovered-hints` (house style) or `uncovered_hints`.
    #[serde(alias = "uncovered_hints")]
    pub uncovered_hints: Option<bool>,

    /// What each `?` operator adds to a function's cyclomatic complexity.
    /// Defaults to [`DEFAULT_TRY_WEIGHT`], the classical cyclomatic count; every
    /// other decision point keeps its fixed cost. Must lie in
    /// `0.0..=`[`MAX_TRY_WEIGHT`] when set. Config-only: there is deliberately
    /// no CLI flag, so a weight cannot change between runs unnoticed.
    pub try_weight: Option<f64>,

    /// Keep each file's analysis in `<target>/cargo-crap/complexity.json`
    /// and reuse it while the file's content is unchanged (spec 10).
    /// Defaults to true. `false` neither reads nor writes that cache; the
    /// duplicate-triage verdicts stay cached either way.
    pub cache: Option<bool>,

    /// Settings for structural duplicate detection. Its own table so the
    /// similarity threshold cannot be confused with the CRAP `threshold`.
    #[serde(default)]
    pub duplicates: DuplicatesConfig,

    /// Structural maintainability signals (spec 43). Its own table, off
    /// unless `enabled = true`.
    #[serde(default)]
    pub signals: SignalsConfig,
}

/// The `[duplicates]` table.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct DuplicatesConfig {
    /// Run duplicate detection without being asked on the command line.
    pub enabled: Option<bool>,

    /// Similarity at or above which a pair is reported. Defaults to 0.82.
    pub threshold: Option<f64>,

    /// Functions with fewer normalized nodes than this are not compared.
    /// Defaults to 20. `0` compares everything, which is what the algorithm
    /// does unguarded — and which reports every pair of trivial accessors.
    /// Accepted as `min-nodes` (house style) or `min_nodes`.
    #[serde(alias = "min_nodes")]
    pub min_nodes: Option<usize>,

    /// Advisory triage of the reported pairs by a `TypeSafe` model.
    #[serde(default)]
    pub triage: TriageConfig,
}

/// The `[duplicates.triage]` table. Turning triage on sends each reported
/// pair's two function bodies to a third-party API, so it is off unless
/// switched on here. There is deliberately no flag. The API key is read from
/// the chosen provider's environment variable (`TYPESAFE_API_KEY` or
/// `OPENAI_API_KEY`) and never from this file. An `api-key` entry is an
/// unknown key, rejected like any other.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct TriageConfig {
    /// Ask the model about each pair. Defaults to `false`.
    pub enabled: Option<bool>,

    /// Which API to ask, by its id (`typesafe` or `openai`). Defaults to
    /// `typesafe`. Validated against the registered providers after the
    /// merge.
    pub provider: Option<String>,

    /// The model to ask. Defaults to the provider's own default model.
    pub model: Option<String>,

    /// Below this confidence a verdict names no kind and reports
    /// `uncertain`. Defaults to [`DEFAULT_TRIAGE_CONFIDENCE_FLOOR`]; must lie
    /// in `0.0..=1.0`. Accepted as `confidence-floor` (house style) or
    /// `confidence_floor`.
    #[serde(alias = "confidence_floor")]
    pub confidence_floor: Option<f64>,

    /// The most duplicate groups one run asks about, one request each.
    /// Cached verdicts are free and never count, the groups past the budget
    /// stay untriaged, and a request that fails transiently is retried as
    /// usual. Unlimited when absent. Accepted as `max-requests` (house
    /// style) or `max_requests`.
    #[serde(alias = "max_requests")]
    pub max_requests: Option<u32>,
}

/// The triage confidence floor, absent any configuration.
pub const DEFAULT_TRIAGE_CONFIDENCE_FLOOR: f64 = 0.5;

/// Similarity at or above which a pair is reported, absent any configuration.
pub const DEFAULT_DUP_THRESHOLD: f64 = 0.82;

/// Smallest normalized function that is worth comparing, absent any
/// configuration.
pub const DEFAULT_DUP_MIN_NODES: usize = 20;

/// The heaviest `?` weight accepted. Far above any sensible audit weight,
/// and low enough that CC and CRAP stay finite for any real function. An
/// overflowed score serializes as `null` and compares false against the
/// threshold, so it would pass the gate.
pub const MAX_TRY_WEIGHT: f64 = 100.0;

/// Walk up from `start` until `.cargo-crap.toml` is found.
///
/// Returns [`Config::default`] when no config file exists anywhere in the
/// directory hierarchy — this means the tool works without any config file.
pub fn load(start: &Path) -> Result<Config> {
    let Some(candidate) = find(start) else {
        return Ok(Config::default());
    };
    let raw = fs::read_to_string(&candidate)
        .with_context(|| format!("reading {}", candidate.display()))?;
    toml::from_str(&raw).with_context(|| format!("parsing {}", candidate.display()))
}

/// The `.cargo-crap.toml` that [`load`] would read: the first one found
/// walking up from `start`, or `None` when there is none. Its directory is
/// the project the configuration describes.
#[must_use]
pub fn find(start: &Path) -> Option<PathBuf> {
    let mut dir = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };
    loop {
        let candidate = dir.join(".cargo-crap.toml");
        if candidate.exists() {
            return Some(candidate);
        }
        dir = dir.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signals::{Limits, Signal, SignalSettings};
    use std::io::Write;

    fn settings(toml_text: &str) -> anyhow::Result<SignalSettings> {
        let config: Config = toml::from_str(toml_text).expect("valid TOML");
        SignalSettings::resolve(&config.signals)
    }

    #[test]
    fn signals_are_off_with_the_default_gate_unless_configured() {
        let s = settings("").expect("valid");
        assert!(!s.enabled);
        assert_eq!(s.gate, Signal::DEFAULT_GATE);
        assert_eq!(s.limits, Limits::default());
        assert!(
            settings("[signals]\nenabled = true\n")
                .expect("valid")
                .enabled
        );
    }

    #[test]
    fn the_gate_accepts_either_spelling_and_drops_duplicates() {
        let s =
            settings("[signals]\ngate = [\"bool-ops\", \"lines\", \"bool_ops\"]\n").expect("valid");
        assert_eq!(s.gate, [Signal::Lines, Signal::BoolOps]);
        let none = settings("[signals]\ngate = []\n").expect("valid");
        assert_eq!(none.gate, Vec::<Signal>::new());
    }

    #[test]
    fn an_unknown_signal_in_the_gate_list_is_a_tool_error() {
        let err = settings("[signals]\ngate = [\"nestng\"]\n").expect_err("rejected");
        let message = err.to_string();
        assert!(message.contains("\"nestng\""), "{message}");
        for name in ["nesting", "lines", "bumps", "bool-ops", "stubs", "panics"] {
            assert!(message.contains(name), "{name}: {message}");
        }
    }

    #[test]
    fn a_negative_limit_is_a_tool_error() {
        let err = settings("[signals.limits]\nnesting = -1\n").expect_err("rejected");
        assert!(err.to_string().contains("signals.limits.nesting"), "{err}");
        let err = settings("[signals.limits]\nbool-ops = 5000000000\n").expect_err("rejected");
        assert!(err.to_string().contains("signals.limits.bool-ops"), "{err}");
    }

    #[test]
    fn limits_resolve_per_signal() {
        let s = settings("[signals.limits]\nnesting = 4\nlines = 80\nbumps = 0\nbool_ops = 3\n")
            .expect("valid");
        assert_eq!(s.limits.get(Signal::Nesting), Some(4));
        assert_eq!(s.limits.get(Signal::Lines), Some(80));
        assert_eq!(s.limits.get(Signal::Bumps), Some(0));
        assert_eq!(s.limits.get(Signal::BoolOps), Some(3));
        assert_eq!(s.limits.get(Signal::Stubs), None);
    }

    #[test]
    fn the_signals_table_is_absent_by_default() {
        let config: Config = toml::from_str("").expect("valid");
        assert_eq!(config.signals, SignalsConfig::default());
    }

    #[test]
    fn the_signals_table_reads_enabled_gate_and_limits() {
        let config: Config = toml::from_str(
            "[signals]\nenabled = true\ngate = [\"lines\", \"bool_ops\"]\n\
             [signals.limits]\nnesting = 4\nbool-ops = 3\n",
        )
        .expect("valid");
        assert_eq!(config.signals.enabled, Some(true));
        assert_eq!(
            config.signals.gate,
            Some(vec!["lines".to_owned(), "bool_ops".to_owned()])
        );
        assert_eq!(config.signals.limits.nesting, Some(4));
        assert_eq!(config.signals.limits.bool_ops, Some(3));
        let snake: Config =
            toml::from_str("[signals.limits]\nbool_ops = 2\n").expect("alias accepted");
        assert_eq!(snake.signals.limits.bool_ops, Some(2));
    }

    #[test]
    fn an_unknown_signals_key_is_rejected() {
        assert!(toml::from_str::<Config>("[signals]\nenable = true\n").is_err());
        assert!(toml::from_str::<Config>("[signals.limits]\nstubs = 1\n").is_err());
    }

    fn write_config(
        dir: &Path,
        content: &str,
    ) {
        let mut f = fs::File::create(dir.join(".cargo-crap.toml")).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    #[test]
    fn missing_config_returns_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = load(dir.path()).unwrap();
        assert!(cfg.threshold.is_none());
        assert!(cfg.fail_above.is_none());
        assert!(cfg.missing.is_none());
        assert_eq!(cfg.exclude, Vec::<String>::new());
        assert_eq!(cfg.allow, Vec::<String>::new());
    }

    #[test]
    fn config_file_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            r#"
threshold = 20.0
fail-above = true
missing = "optimistic"
exclude = ["tests/**"]
allow = ["Foo::*"]
"#,
        );
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.threshold, Some(20.0));
        assert_eq!(cfg.fail_above, Some(true));
        assert_eq!(cfg.missing, Some(MissingCoveragePolicy::Optimistic));
        assert_eq!(cfg.exclude, ["tests/**"]);
        assert_eq!(cfg.allow, ["Foo::*"]);
    }

    #[test]
    fn default_excludes_absent_means_none() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "threshold = 20.0\n");
        let cfg = load(dir.path()).unwrap();
        assert!(cfg.default_excludes.is_none());
    }

    #[test]
    fn default_excludes_kebab_case_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            "default-excludes = [\"benches/**\", \"examples/**\"]\n",
        );
        let cfg = load(dir.path()).unwrap();
        assert_eq!(
            cfg.default_excludes.as_deref(),
            Some(&["benches/**".to_string(), "examples/**".to_string()][..])
        );
    }

    #[test]
    fn default_excludes_snake_case_alias_is_parsed() {
        // Spec 14 scenarios write the key as `default_excludes`; both
        // spellings must work despite `deny_unknown_fields`.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "default_excludes = [\"tests/**\"]\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(
            cfg.default_excludes.as_deref(),
            Some(&["tests/**".to_string()][..])
        );
    }

    #[test]
    fn include_tests_is_parsed_in_both_spellings() {
        for (text, expected) in [
            ("", None),
            ("include-tests = true\n", Some(true)),
            ("include_tests = false\n", Some(false)),
        ] {
            let cfg: Config = toml::from_str(text).expect("valid config");
            assert_eq!(cfg.include_tests, expected, "{text}");
        }
    }

    #[test]
    fn default_excludes_empty_list_is_some_empty() {
        // `[]` must be distinguishable from "key absent": it disables the
        // built-in defaults rather than falling back to them.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "default-excludes = []\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.default_excludes.as_deref(), Some(&[][..]));
    }

    #[test]
    fn config_is_found_by_walking_up() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "threshold = 15.0\n");
        let subdir = dir.path().join("src");
        fs::create_dir(&subdir).unwrap();
        // Start from a subdirectory — should walk up and find the config.
        let cfg = load(&subdir).unwrap();
        assert_eq!(cfg.threshold, Some(15.0));
    }

    #[test]
    fn sort_and_show_unchanged_are_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "sort = \"file\"\nshow_unchanged = true\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.sort, Some(SortOrder::File));
        assert_eq!(cfg.show_unchanged, Some(true));
    }

    #[test]
    fn sort_and_show_unchanged_absent_means_none() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "threshold = 20.0\n");
        let cfg = load(dir.path()).unwrap();
        assert!(cfg.sort.is_none());
        assert!(cfg.show_unchanged.is_none());
        assert!(cfg.uncovered_hints.is_none());
    }

    #[test]
    fn uncovered_hints_kebab_case_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "uncovered-hints = true\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.uncovered_hints, Some(true));
    }

    #[test]
    fn uncovered_hints_snake_case_alias_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "uncovered_hints = false\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.uncovered_hints, Some(false));
    }

    #[test]
    fn cache_false_is_parsed_and_absent_means_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap().cache, None);
        write_config(dir.path(), "cache = false\n");
        assert_eq!(load(dir.path()).unwrap().cache, Some(false));
        write_config(dir.path(), "cache = true\n");
        assert_eq!(load(dir.path()).unwrap().cache, Some(true));
    }

    #[test]
    fn try_weight_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "try-weight = 0.5\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.try_weight, Some(0.5));
    }

    #[test]
    fn try_weight_accepts_an_integer() {
        // `try-weight = 0` is the natural spelling of the zero weight; a
        // TOML integer must load as the same float, not as a type error.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "try-weight = 0\n");
        assert_eq!(load(dir.path()).unwrap().try_weight, Some(0.0));
    }

    #[test]
    fn try_weight_absent_means_none() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "threshold = 20.0\n");
        let cfg = load(dir.path()).unwrap();
        assert!(cfg.try_weight.is_none());
    }

    #[test]
    fn try_weight_accepts_any_toml_float_leaving_range_to_the_caller() {
        // TOML can spell `nan` and `inf`, and the loader does not judge
        // them: the merged-value check is what rejects them, so a value
        // that parses here must still be validated before it is used.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "try-weight = nan\n");
        assert!(load(dir.path()).unwrap().try_weight.unwrap().is_nan());
        write_config(dir.path(), "try-weight = -inf\n");
        assert_eq!(
            load(dir.path()).unwrap().try_weight,
            Some(f64::NEG_INFINITY)
        );
    }

    #[test]
    fn find_reports_where_the_config_file_is() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        fs::create_dir_all(&nested).unwrap();
        assert_eq!(find(&nested), None, "no config anywhere above");
        write_config(dir.path(), "threshold = 20.0\n");
        assert_eq!(find(&nested), Some(dir.path().join(".cargo-crap.toml")));
    }

    #[test]
    fn unknown_key_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "unknown-key = true\n");
        let err = load(dir.path()).unwrap_err();
        assert!(
            err.to_string().contains("parsing"),
            "expected parse error, got: {err}"
        );
    }

    #[test]
    fn triage_is_absent_unless_configured() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates]\nenabled = true\n");
        let cfg = load(dir.path()).unwrap();
        assert_eq!(cfg.duplicates.triage, TriageConfig::default());
        assert!(cfg.duplicates.triage.enabled.is_none());
        assert!(cfg.duplicates.triage.model.is_none());
        assert!(cfg.duplicates.triage.confidence_floor.is_none());
        assert!(cfg.duplicates.triage.max_requests.is_none());
        // What an unset key resolves to.
        assert!((DEFAULT_TRIAGE_CONFIDENCE_FLOOR - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn triage_table_is_parsed() {
        let dir = tempfile::tempdir().unwrap();
        write_config(
            dir.path(),
            "[duplicates.triage]\nenabled = true\nprovider = \"openai\"\nmodel = \"jev-1.13.0\"\n\
             confidence-floor = 0.7\n",
        );
        let triage = load(dir.path()).unwrap().duplicates.triage;
        assert_eq!(triage.enabled, Some(true));
        assert_eq!(triage.provider.as_deref(), Some("openai"));
        assert_eq!(triage.model.as_deref(), Some("jev-1.13.0"));
        assert_eq!(triage.confidence_floor, Some(0.7));
    }

    #[test]
    fn triage_floor_accepts_its_snake_case_alias() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates.triage]\nconfidence_floor = 0.25\n");
        assert_eq!(
            load(dir.path()).unwrap().duplicates.triage.confidence_floor,
            Some(0.25)
        );
    }

    #[test]
    fn a_triage_budget_is_parsed_under_either_spelling() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates.triage]\nmax-requests = 25\n");
        assert_eq!(
            load(dir.path()).unwrap().duplicates.triage.max_requests,
            Some(25)
        );
        write_config(dir.path(), "[duplicates.triage]\nmax_requests = 0\n");
        assert_eq!(
            load(dir.path()).unwrap().duplicates.triage.max_requests,
            Some(0)
        );
    }

    #[test]
    fn a_negative_triage_budget_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates.triage]\nmax-requests = -1\n");
        // Rejected as a value, not as an unknown key: both quote the line.
        let err = format!("{:#}", load(dir.path()).unwrap_err());
        assert!(err.contains("expected u32"), "{err}");
        assert!(!err.contains("unknown field"), "{err}");
    }

    #[test]
    fn an_unknown_triage_key_is_rejected() {
        // The API key above all: it is read from the environment only, and
        // a config that carries one is a typo or a leak, never honoured.
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates.triage]\napi-key = \"secret\"\n");
        let err = load(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("api-key"), "{err:#}");
    }

    #[test]
    fn triage_floor_accepts_any_toml_float_leaving_range_to_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        write_config(dir.path(), "[duplicates.triage]\nconfidence-floor = nan\n");
        let floor = load(dir.path()).unwrap().duplicates.triage.confidence_floor;
        assert!(floor.is_some_and(f64::is_nan));
    }
}
