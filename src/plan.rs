//! Whether a coverage run can change the verdict of the changed-function
//! gate (spec 64). Complexity alone bounds a score from both sides, so many
//! diffs are decided before any test runs.

use crate::changed::section::{
    Presentation, WireBase, WireHead, WireOrigin, against, counted, plural, skipped_note,
    write_columns,
};
use crate::changed::{ChangedFiles, Touched};
use crate::filter::AllowSet;
use crate::merge::MissingCoveragePolicy;
use crate::report::cc_display;
use crate::score::{Bound, crap};
use anyhow::Result;
use serde::Serialize;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const SCHEMA: &str =
    "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/coverage-plan-v1.json";

/// What the gate says without coverage. In ascending order, the greatest
/// outcome of the touched functions is the decision for the diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Passes whatever the coverage.
    Pass,
    /// The coverage decides.
    NeedsCoverage,
    /// Fails whatever the coverage.
    Fail,
}

impl Outcome {
    /// Under [`MissingCoveragePolicy::Skip`] a function without coverage
    /// data leaves the report, so no failure is certain.
    #[must_use]
    pub fn of(
        complexity: f64,
        threshold: f64,
        missing: MissingCoveragePolicy,
    ) -> Self {
        match (Bound::classify(complexity, threshold), missing) {
            (Bound::AlwaysClean, _) => Self::Pass,
            (Bound::Open, _) | (Bound::AlwaysCrappy, MissingCoveragePolicy::Skip) => {
                Self::NeedsCoverage
            },
            (Bound::AlwaysCrappy, _) => Self::Fail,
        }
    }
}

/// The settings a plan shares with the gate run it speaks for.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    pub threshold: f64,
    pub missing: MissingCoveragePolicy,
    pub allow: &'a AllowSet,
    /// `fail-changed-over`: whether an edited function fails above the
    /// threshold without having become more complex.
    pub fail_changed_over: bool,
}

impl Rules<'_> {
    /// A spared function cannot fail, whatever its score.
    fn outcome(
        &self,
        touched: &Touched,
        bases: &HashMap<usize, f64>,
    ) -> Outcome {
        if !self.fail_changed_over && touched.is_spared(bases) {
            return Outcome::Pass;
        }
        Outcome::of(touched.function.cyclomatic, self.threshold, self.missing)
    }
}

/// One touched function.
#[derive(Clone, Debug)]
pub struct Entry {
    pub file: PathBuf,
    pub function: String,
    pub line: usize,
    pub cyclomatic: f64,
    /// The score at 100% coverage.
    pub best: f64,
    /// The score at 0% coverage.
    pub worst: f64,
    pub crate_name: Option<String>,
    pub outcome: Outcome,
    /// Its complexity at the merge base, or `None` for a function with no
    /// certain match there.
    pub base_cyclomatic: Option<f64>,
}

/// The outcome of every touched function.
#[derive(Clone, Debug)]
pub struct Plan {
    /// In file, line and function order.
    entries: Vec<Entry>,
    allowed: usize,
    threshold: f64,
    fail_changed_over: bool,
}

impl Plan {
    /// `bases` holds what [`changed::base_complexities`] found, and
    /// `crate_of` names the workspace member a file belongs to.
    ///
    /// [`changed::base_complexities`]: crate::changed::base_complexities
    #[must_use]
    pub fn new(
        touched: &[Touched],
        rules: Rules<'_>,
        bases: &HashMap<usize, f64>,
        crate_of: impl Fn(&Path) -> Option<String>,
    ) -> Self {
        let mut entries: Vec<Entry> = touched
            .iter()
            .filter(|touched| !touched.is_allowed(rules.allow))
            .map(|touched| {
                let function = &touched.function;
                Entry {
                    file: function.file.clone(),
                    function: function.name.clone(),
                    line: function.start_line,
                    cyclomatic: function.cyclomatic,
                    best: crap(function.cyclomatic, 100.0),
                    worst: crap(function.cyclomatic, 0.0),
                    crate_name: crate_of(&function.file),
                    outcome: rules.outcome(touched, bases),
                    base_cyclomatic: bases.get(&touched.position).copied(),
                }
            })
            .collect();
        entries.sort_by(|a, b| (&a.file, a.line, &a.function).cmp(&(&b.file, b.line, &b.function)));
        Self {
            allowed: touched.len() - entries.len(),
            entries,
            threshold: rules.threshold,
            fail_changed_over: rules.fail_changed_over,
        }
    }

    /// What `--fail-changed` would say, as far as it is known.
    #[must_use]
    pub fn decision(&self) -> Outcome {
        self.entries
            .iter()
            .map(|entry| entry.outcome)
            .max()
            .unwrap_or(Outcome::Pass)
    }

    fn count(
        &self,
        outcome: Outcome,
    ) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.outcome == outcome)
            .count()
    }

    fn touched(&self) -> usize {
        self.entries.len() + self.allowed
    }

    /// The plan as text: what is not decided in favour of the diff, then the
    /// decision on the last line.
    ///
    /// # Errors
    ///
    /// When `out` refuses a write.
    pub fn write_human(
        &self,
        files: &ChangedFiles,
        presentation: &Presentation<'_>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        writeln!(out, "Coverage plan {}", against(&files.comparison))?;
        let mut undecided: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| entry.outcome != Outcome::Pass)
            .collect();
        undecided.sort_by_key(|entry| std::cmp::Reverse(entry.outcome));
        if !undecided.is_empty() {
            let header = ["Outcome", "Function", "Location", "CC", "CRAP range"].map(str::to_owned);
            let rows = undecided.iter().map(|entry| {
                [
                    outcome_words(entry.outcome).to_owned(),
                    entry.function.clone(),
                    presentation.location(&entry.file, entry.line),
                    cc_display(entry.cyclomatic),
                    format!("{:.1} to {:.1}", entry.best, entry.worst),
                ]
            });
            let lines: Vec<_> = std::iter::once(header).chain(rows).collect();
            write_columns(&lines, out)?;
        }
        if self.allowed > 0 {
            writeln!(out, "Not judged: {} allowed.", self.allowed)?;
        }
        if let Some(note) = skipped_note(&files.skipped) {
            writeln!(out, "{note}")?;
        }
        writeln!(out, "{}", self.decision_line())
    }

    fn pass_line(&self) -> String {
        let reason = if self.touched() == 0 {
            "no scored function was touched".to_owned()
        } else if self.fail_changed_over {
            format!("no touched function can score above {}", self.threshold)
        } else {
            "no touched function can fail the gate".to_owned()
        };
        format!("No coverage run is needed: {reason}.")
    }

    fn decision_line(&self) -> String {
        let decision = self.decision();
        let count = self.count(decision);
        let of = format!(
            "{count} of {}",
            counted(self.touched(), "touched function", "touched functions")
        );
        match decision {
            Outcome::Pass => self.pass_line(),
            Outcome::NeedsCoverage => format!("{of} {} coverage.", plural(count, "needs", "need")),
            Outcome::Fail => format!(
                "{of} {} whatever the coverage.",
                plural(count, "fails", "fail")
            ),
        }
    }

    /// The plan as `schemas/coverage-plan-v1.json` describes it.
    ///
    /// # Errors
    ///
    /// When `out` refuses a write.
    pub fn write_json(
        &self,
        files: &ChangedFiles,
        presentation: &Presentation<'_>,
        out: &mut dyn Write,
    ) -> Result<()> {
        let wire = Wire {
            schema: SCHEMA,
            version: env!("CARGO_PKG_VERSION"),
            base: (&files.comparison).into(),
            head: (&files.comparison).into(),
            threshold: self.threshold,
            fail_changed_over: (!self.fail_changed_over).then_some(false),
            decision: self.decision(),
            entries: self
                .entries
                .iter()
                .map(|entry| WireEntry {
                    file: presentation.shown(&entry.file),
                    function: &entry.function,
                    line: entry.line,
                    cyclomatic: entry.cyclomatic,
                    best: entry.best,
                    worst: entry.worst,
                    crate_name: entry.crate_name.as_deref(),
                    outcome: entry.outcome,
                    origin: entry.base_cyclomatic.into(),
                })
                .collect(),
            skipped: &files.skipped,
            counts: WireCounts {
                touched: self.touched(),
                pass: self.count(Outcome::Pass),
                needs_coverage: self.count(Outcome::NeedsCoverage),
                fail: self.count(Outcome::Fail),
                allowed: self.allowed,
            },
        };
        serde_json::to_writer_pretty(&mut *out, &wire)?;
        writeln!(out)?;
        Ok(())
    }
}

fn outcome_words(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pass => "pass",
        Outcome::NeedsCoverage => "needs coverage",
        Outcome::Fail => "fail",
    }
}

#[derive(Serialize)]
struct Wire<'a> {
    #[serde(rename = "$schema")]
    schema: &'static str,
    version: &'static str,
    base: WireBase<'a>,
    head: WireHead<'a>,
    threshold: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    fail_changed_over: Option<bool>,
    decision: Outcome,
    entries: Vec<WireEntry<'a>>,
    skipped: &'a [String],
    counts: WireCounts,
}

#[derive(Serialize)]
struct WireEntry<'a> {
    file: &'a Path,
    function: &'a str,
    line: usize,
    cyclomatic: f64,
    best: f64,
    worst: f64,
    #[serde(rename = "crate", skip_serializing_if = "Option::is_none")]
    crate_name: Option<&'a str>,
    outcome: Outcome,
    #[serde(flatten)]
    origin: WireOrigin,
}

#[derive(Serialize)]
struct WireCounts {
    touched: usize,
    pass: usize,
    needs_coverage: usize,
    fail: usize,
    allowed: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changed::judge;
    use crate::complexity::FunctionComplexity;
    use crate::coverage::FileCoverage;
    use crate::merge::score_functions;
    use proptest::prelude::*;

    fn touched(
        position: usize,
        name: &str,
        cyclomatic: f64,
    ) -> Touched {
        // Ten lines each, one after the other.
        let start_line = position * 10 + 1;
        Touched {
            position,
            function: FunctionComplexity {
                file: "/p/src/a.rs".into(),
                name: name.into(),
                start_line,
                end_line: start_line + 9,
                cyclomatic,
                signals: crate::signals::Signals::default(),
                spans: crate::signals::Spans::default(),
            },
        }
    }

    fn allow() -> AllowSet {
        AllowSet::compile(&["allowed".to_owned()]).expect("a glob")
    }

    fn decision_line(functions: &[(&str, f64)]) -> String {
        let touched: Vec<_> = functions
            .iter()
            .enumerate()
            .map(|(position, &(name, cc))| touched(position, name, cc))
            .collect();
        let rules = Rules {
            threshold: 15.0,
            missing: MissingCoveragePolicy::Pessimistic,
            allow: &allow(),
            fail_changed_over: true,
        };
        Plan::new(&touched, rules, &HashMap::new(), |_| None).decision_line()
    }

    #[test]
    fn the_last_line_states_the_decision() {
        for (functions, line) in [
            (
                &[][..],
                "No coverage run is needed: no scored function was touched.",
            ),
            (
                &[("a", 3.0)],
                "No coverage run is needed: no touched function can score above 15.",
            ),
            (
                &[("allowed", 16.0)],
                "No coverage run is needed: no touched function can score above 15.",
            ),
            (&[("a", 4.0)], "1 of 1 touched function needs coverage."),
            (
                &[("a", 4.0), ("b", 5.0), ("allowed", 4.0)],
                "2 of 3 touched functions need coverage.",
            ),
            (
                &[("a", 16.0), ("b", 17.0)],
                "2 of 2 touched functions fail whatever the coverage.",
            ),
        ] {
            assert_eq!(decision_line(functions), line);
        }
    }

    fn policy() -> impl Strategy<Value = MissingCoveragePolicy> {
        prop_oneof![
            Just(MissingCoveragePolicy::Pessimistic),
            Just(MissingCoveragePolicy::Optimistic),
            Just(MissingCoveragePolicy::Skip),
        ]
    }

    proptest! {
        /// Specs 64 and 67: a decided plan always matches the gate, with
        /// `fail-changed-over` and without.
        #[test]
        fn a_decided_plan_always_matches_the_gate(
            head in prop::collection::vec((1.0..30.0_f64, any::<bool>(), prop::option::of(1.0..30.0_f64)), 0..5),
            threshold in prop_oneof![0.0..900.0_f64, 0.0..30.0_f64],
            missing in policy(),
            fail_changed_over in any::<bool>(),
            lines in prop::collection::btree_map(1..60_u32, 0..2_u64, 0..60),
        ) {
            let touched: Vec<_> = head
                .iter()
                .enumerate()
                .map(|(position, &(cc, allowed, _))| {
                    touched(position, if allowed { "allowed" } else { "judged" }, cc)
                })
                .collect();
            let allow = allow();
            let bases: HashMap<usize, f64> = head
                .iter()
                .enumerate()
                .filter_map(|(position, &(.., base))| Some((position, base?)))
                .collect();
            let rules = Rules { threshold, missing, allow: &allow, fail_changed_over };
            let plan = Plan::new(&touched, rules, &bases, |_| None);

            let functions = touched.iter().map(|t| t.function.clone()).collect();
            let coverage = HashMap::from([(
                PathBuf::from("/p/src/a.rs"),
                FileCoverage { lines },
            )]);
            let rows = score_functions(functions, coverage, missing).rows;
            let failures = judge(&touched, &rows, &allow, threshold, (!fail_changed_over).then_some(&bases)).counts.fail;
            match plan.decision() {
                Outcome::Pass => prop_assert_eq!(failures, 0),
                Outcome::Fail => prop_assert!(failures > 0),
                Outcome::NeedsCoverage => {},
            }
        }
    }
}
