//! `--format github` workflow-command output — `::warning` annotations
//! that GitHub renders as inline diff comments on the PR.

use super::types::cc_display;
use crate::delta::{DeltaReport, DeltaStatus};
use crate::entry::CrapEntry;
use anyhow::Result;
use std::io::Write;
use std::path::Path;

/// Emit one `::warning` annotation per function that exceeds the threshold.
///
/// Paths are made relative to `cwd`, the working directory, so that GitHub
/// can resolve them to lines in the repository. A path outside it is used as
/// given.
///
/// Special characters (`%`, CR, LF) in the message are percent-encoded per
/// the GitHub Actions workflow-command spec.
pub(crate) fn render_github(
    entries: &[CrapEntry],
    threshold: f64,
    cwd: &Path,
    repo_prefix: Option<&Path>,
    out: &mut dyn Write,
) -> Result<()> {
    for entry in entries.iter().filter(|e| e.crap > threshold) {
        let file = super::types::cwd_relative(&entry.file, cwd);

        let cov_str = match entry.coverage {
            Some(c) => format!("{c:.1}%"),
            None => "—".to_string(),
        };

        let message = format!(
            "{fn_name} has CRAP score {crap:.1} (CC={cc}, cov={cov})",
            fn_name = entry.function,
            crap = entry.crap,
            cc = cc_display(entry.cyclomatic),
            cov = cov_str,
        );

        writeln!(
            out,
            "::warning file={file},line={line},title=CRAP ({crap:.1} > {threshold})::{msg}",
            file = gha_escape_property(
                &super::links::project_path(repo_prefix, file).to_string_lossy()
            ),
            line = entry.line,
            crap = entry.crap,
            threshold = threshold,
            msg = gha_escape(&message),
        )?;
    }
    Ok(())
}

pub(crate) fn render_delta_github(
    report: &DeltaReport,
    threshold: f64,
    cwd: &Path,
    repo_prefix: Option<&Path>,
    out: &mut dyn Write,
) -> Result<()> {
    for de in &report.entries {
        let e = &de.current;
        // Annotate regressions and new functions above threshold.
        let should_warn = match de.status {
            DeltaStatus::Regressed => true,
            DeltaStatus::New => e.crap > threshold,
            _ => false,
        };
        if !should_warn {
            continue;
        }

        let file = super::types::cwd_relative(&e.file, cwd);
        let delta_str = match de.delta {
            Some(d) => format!(" (Δ{d:+.1})"),
            None => " (new)".to_string(),
        };
        let cov_str = e.coverage.map_or("—".into(), |c| format!("{c:.1}%"));
        // For score-changed moves, surface the previous location so the
        // annotation tells reviewers where the regression originated.
        let moved_str = de
            .previous_file
            .as_ref()
            .map(|prev| {
                let prev_disp = super::types::cwd_relative(prev, cwd);
                format!(" (moved from {})", prev_disp.display())
            })
            .unwrap_or_default();
        let message = format!(
            "{fn_name} CRAP={crap:.1}{delta}{moved} CC={cc} cov={cov}",
            fn_name = e.function,
            crap = e.crap,
            delta = delta_str,
            moved = moved_str,
            cc = cc_display(e.cyclomatic),
            cov = cov_str,
        );
        writeln!(
            out,
            "::warning file={file},line={line},title=CRAP ({crap:.1})::{msg}",
            file = gha_escape_property(
                &super::links::project_path(repo_prefix, file).to_string_lossy()
            ),
            line = e.line,
            crap = e.crap,
            msg = gha_escape(&message),
        )?;
    }
    write_reason_annotations(report, cwd, repo_prefix, out)
}

/// One `::warning` per gated signal reason (spec 43), spanning the lines
/// to change. CRAP regressions are already annotated above.
fn write_reason_annotations(
    report: &DeltaReport,
    cwd: &Path,
    repo_prefix: Option<&Path>,
    out: &mut dyn Write,
) -> Result<()> {
    for de in &report.entries {
        let reasons = de
            .reasons
            .iter()
            .filter(|r| r.gating && r.signal != crate::delta::Subject::Crap);
        for reason in reasons {
            let file = super::types::cwd_relative(&de.current.file, cwd);
            let (line, end) = reason
                .spans
                .first()
                .map_or((de.current.line, de.current.line), |s| {
                    (s.start as usize, s.end as usize)
                });
            let title = format!(
                "{} {}",
                reason.signal.name(),
                super::reasons::change(reason)
            );
            let message = format!(
                "{} got harder to maintain: {}",
                de.current.function,
                reason.action.name()
            );
            writeln!(
                out,
                "::warning file={file},line={line},endLine={end},title={title}::{msg}",
                file = gha_escape_property(
                    &super::links::project_path(repo_prefix, file).to_string_lossy()
                ),
                title = gha_escape_property(&title),
                msg = gha_escape(&message),
            )?;
        }
    }
    Ok(())
}

/// Percent-encode characters that are special inside GitHub Actions
/// workflow-command values (`%`, carriage return, newline).
#[must_use]
pub fn gha_escape(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// Percent-encode the additional delimiters that are special inside GitHub
/// Actions workflow-command properties.
#[must_use]
pub fn gha_escape_property(s: &str) -> String {
    gha_escape(s).replace(':', "%3A").replace(',', "%2C")
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{opts, sample};
    use super::super::{Format, render};
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn github_format_emits_warning_for_crappy_function() {
        // Kills: missing the crappy-only guard (`entry.crap > threshold`).
        let mut buf = Vec::new();
        render(&sample(), &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("::warning"),
            "crappy function must produce a ::warning annotation"
        );
        // The annotation must name the function that is crappy.
        assert!(
            s.contains("crappy"),
            "annotation must mention the crappy function"
        );
    }

    #[test]
    fn github_format_clean_function_produces_no_annotation() {
        // Kills: emitting annotations for all functions regardless of threshold.
        let mut buf = Vec::new();
        render(&sample(), &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        // "clean" (crap=1.0) is well below threshold=30 and must be silent.
        assert!(
            !s.lines()
                .any(|l| l.contains("clean") && l.contains("::warning")),
            "clean function must not produce an annotation"
        );
    }

    #[test]
    fn github_format_all_clean_produces_empty_output() {
        // Kills: unconditionally writing output regardless of score.
        let all_clean = vec![CrapEntry {
            file: PathBuf::from("a.rs"),
            function: "clean".into(),
            line: 1,
            cyclomatic: 1.0,
            coverage: Some(100.0),
            crap: 1.0,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        }];
        let mut buf = Vec::new();
        render(&all_clean, &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.is_empty(),
            "no crappy functions must produce no output, got: {s:?}"
        );
    }

    #[test]
    fn github_format_annotation_contains_file_and_line() {
        // Pins: the file= and line= parameters are present and non-empty.
        let entries = vec![CrapEntry {
            file: PathBuf::from("src/lib.rs"),
            function: "bad".into(),
            line: 42,
            cyclomatic: 10.0,
            coverage: Some(0.0),
            crap: 110.0,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        }];
        let mut buf = Vec::new();
        render(&entries, &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("line=42"),
            "annotation must include the line number"
        );
        assert!(
            s.contains("lib.rs"),
            "annotation must include the file name"
        );
    }

    #[test]
    fn gha_escape_encodes_special_characters() {
        // Pins: special chars that would break workflow-command parsing.
        assert_eq!(gha_escape("a%b"), "a%25b");
        assert_eq!(gha_escape("a\rb"), "a%0Db");
        assert_eq!(gha_escape("a\nb"), "a%0Ab");
        assert_eq!(gha_escape("plain"), "plain"); // no-op for clean strings
    }

    #[test]
    fn gha_escape_property_encodes_property_delimiters() {
        assert_eq!(gha_escape_property("a:b,c"), "a%3Ab%2Cc");
        assert_eq!(gha_escape_property("plain/path.rs"), "plain/path.rs");
    }

    #[test]
    fn github_format_escapes_file_command_properties() {
        let entries = vec![CrapEntry {
            file: PathBuf::from("src/a,b:c%\n::error::bad.rs"),
            function: "bad".into(),
            line: 42,
            cyclomatic: 10.0,
            coverage: Some(0.0),
            crap: 110.0,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        }];
        let mut buf = Vec::new();
        render(&entries, &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();

        assert_eq!(s.lines().count(), 1, "path must not inject another command");
        assert!(
            s.contains("file=src/a%2Cb%3Ac%25%0A%3A%3Aerror%3A%3Abad.rs,line=42"),
            "file property must follow workflow-command escaping: {s:?}"
        );
    }

    #[test]
    fn delta_github_annotation_includes_moved_from_when_previous_file_set() {
        // Spec 13: a regressed entry that also moved files surfaces the
        // baseline location in the annotation message. Pins the
        // `previous_file` arm of the `Option::map` in render_delta_github
        // so it's exercised by the dogfood self-score run (otherwise
        // CRAP would tick up via reduced coverage on the new code path).
        use crate::delta::{DeltaEntry, DeltaReport, DeltaStatus};
        let report = DeltaReport {
            entries: vec![DeltaEntry {
                current: CrapEntry {
                    file: PathBuf::from("src/new.rs"),
                    function: "render".into(),
                    line: 7,
                    cyclomatic: 5.0,
                    coverage: Some(50.0),
                    crap: 35.0,
                    crate_name: None,
                    signals: None,
                    fingerprint: None,
                    signal_spans: crate::signals::Spans::default(),
                    uncovered: Vec::new(),
                },
                baseline_crap: Some(20.0),
                delta: Some(15.0),
                status: DeltaStatus::Regressed,
                baseline_signals: None,
                reasons: Vec::new(),
                previous_file: Some(PathBuf::from("src/old.rs")),
            }],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_github(&report, 30.0, Path::new(""), None, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("(moved from src/old.rs)"),
            "annotation must surface the baseline location, got:\n{s}"
        );
        assert!(s.contains("::warning"), "must still emit warning");
    }

    #[test]
    fn delta_github_skips_pure_moves() {
        // Pins: pure-move entries (no score change) are not warnings.
        // The match arm in `should_warn` returns false for `Moved`.
        use crate::delta::{DeltaEntry, DeltaReport, DeltaStatus};
        let report = DeltaReport {
            entries: vec![DeltaEntry {
                current: CrapEntry {
                    file: PathBuf::from("src/new.rs"),
                    function: "render".into(),
                    line: 1,
                    cyclomatic: 5.0,
                    coverage: Some(80.0),
                    crap: 5.0,
                    crate_name: None,
                    signals: None,
                    fingerprint: None,
                    signal_spans: crate::signals::Spans::default(),
                    uncovered: Vec::new(),
                },
                baseline_crap: Some(5.0),
                delta: Some(0.0),
                status: DeltaStatus::Moved,
                baseline_signals: None,
                reasons: Vec::new(),
                previous_file: Some(PathBuf::from("src/old.rs")),
            }],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_github(&report, 30.0, Path::new(""), None, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.is_empty(),
            "pure moves must not emit warnings, got: {s:?}"
        );
    }

    #[test]
    fn fractional_cc_renders_with_one_decimal_integral_cc_as_today() {
        let mut buf = Vec::new();
        let entries = super::super::test_support::fractional_cc_sample();
        render(&entries, &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        // `%` is percent-encoded in workflow-command messages.
        assert!(s.contains("(CC=1.5, cov=0.0%25)"), "fractional CC:\n{s}");
        assert!(s.contains("(CC=3, cov=0.0%25)"), "integral CC:\n{s}");
    }

    #[test]
    fn fractional_cc_renders_with_one_decimal_integral_cc_as_today_in_delta_rows() {
        let mut buf = Vec::new();
        let report = super::super::test_support::fractional_cc_delta();
        super::super::render_delta(&report, &opts(30.0, Format::GitHub), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains(" CC=1.5 cov=0.0%25"), "fractional CC:\n{s}");
        assert!(s.contains(" CC=3 cov=0.0%25"), "integral CC:\n{s}");
    }

    #[test]
    fn annotation_paths_are_relative_to_the_given_working_directory() {
        let entry = CrapEntry {
            file: PathBuf::from("/work/src/a.rs"),
            function: "hot".into(),
            line: 3,
            cyclomatic: 9.0,
            coverage: Some(0.0),
            crap: 90.0,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        };
        let mut buf = Vec::new();
        render_github(&[entry], 30.0, Path::new("/work"), None, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.starts_with("::warning file=src/a.rs,line=3,"), "{s}");
    }

    #[test]
    fn nan_and_equal_threshold_emit_no_github_warnings() {
        let mut buf = Vec::new();
        render(&sample(), &opts(f64::NAN, Format::GitHub), &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "");

        let mut at_boundary = Vec::new();
        render(&sample(), &opts(110.0, Format::GitHub), &mut at_boundary).unwrap();
        assert_eq!(String::from_utf8(at_boundary).unwrap(), "");
    }
}

#[cfg(test)]
mod command_encoding {
    use super::*;

    #[test]
    fn workflow_commands_escape_properties_and_already_encoded_names() {
        assert_eq!(gha_escape("%\r\n:a,b%2F"), "%25%0D%0A:a,b%252F");
        assert_eq!(gha_escape_property("%\r\na:b,c"), "%25%0D%0Aa%3Ab%2Cc");
    }
}
