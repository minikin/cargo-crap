//! `--format markdown` — exhaustive GFM table for archived artifacts.
//!
//! No row caps, no `<details>` collapsing. The `pr-comment` format trades
//! completeness for readability; this format is the dual.

use super::links::linkify;
use super::per_crate::write_per_crate_markdown;
use super::types::{
    Grade, cc_display, code_span, delta_display, fenced, format_location_with_prev,
    no_change_message, uncovered_cell_suffix, visible_delta_entries, write_abs_gfm_header,
    write_delta_gfm_header,
};
use super::{RenderOptions, write_pr_comment_marker};
use crate::delta::{DeltaCounts, DeltaEntry, DeltaReport};
use crate::entry::CrapEntry;
use anyhow::Result;
use std::io::Write;

fn write_markdown_absolute_heading(
    crappy: usize,
    threshold: f64,
    out: &mut dyn Write,
) -> Result<()> {
    if crappy == 0 {
        writeln!(out, "## ✅ No CRAP threshold violations")?;
    } else {
        writeln!(
            out,
            "## ⚠️ {crappy} function(s) exceed CRAP threshold {threshold}"
        )?;
    }
    writeln!(out)?;
    Ok(())
}

fn write_markdown_absolute_summary(
    crappy: usize,
    total: usize,
    threshold: f64,
    out: &mut dyn Write,
) -> Result<()> {
    writeln!(out)?;
    if crappy == 0 {
        writeln!(
            out,
            "✓ {total} function(s) analyzed; none exceed CRAP threshold {threshold}."
        )?;
    } else {
        writeln!(
            out,
            "✗ {crappy}/{total} function(s) exceed CRAP threshold {threshold}."
        )?;
    }
    Ok(())
}

fn write_markdown_entries_table(
    entries: &[CrapEntry],
    threshold: f64,
    opts: &RenderOptions,
    uncovered_hints: bool,
    out: &mut dyn Write,
) -> Result<()> {
    write_abs_gfm_header(out, uncovered_hints)?;
    for entry in entries {
        let grade = Grade::of(entry.crap, threshold);
        let cov = match entry.coverage {
            Some(p) => format!("{p:.1}"),
            None => "—".to_string(),
        };
        let func = linkify(code_span(&entry.function), opts, &entry.file, entry.line);
        let loc = linkify(
            code_span(&format!("{}:{}", entry.file.display(), entry.line)),
            opts,
            &entry.file,
            entry.line,
        );
        writeln!(
            out,
            "| {} | {:.1} | {} | {} | {} | {} |{}",
            grade.icon(),
            entry.crap,
            cc_display(entry.cyclomatic),
            cov,
            func,
            loc,
            uncovered_cell_suffix(uncovered_hints, &entry.uncovered),
        )?;
    }
    Ok(())
}

/// Render a GFM markdown table. Coverage bars are replaced by plain
/// percentages so the table renders correctly in any markdown renderer.
pub(crate) fn render_markdown(
    entries: &[CrapEntry],
    opts: &RenderOptions,
    out: &mut dyn Write,
) -> Result<()> {
    write_pr_comment_marker(opts, out)?;
    render_markdown_body(entries, opts, out)
}

pub(crate) fn render_markdown_body(
    entries: &[CrapEntry],
    opts: &RenderOptions,
    out: &mut dyn Write,
) -> Result<()> {
    let RenderOptions {
        threshold,
        uncovered_hints,
        ..
    } = *opts;
    if entries.is_empty() {
        writeln!(out, "_No functions found._")?;
        return Ok(());
    }
    let crappy = super::crappy_count(entries, threshold);
    write_markdown_absolute_heading(crappy, threshold, out)?;
    write_per_crate_markdown(entries, threshold, out)?;
    write_markdown_entries_table(entries, threshold, opts, uncovered_hints, out)?;
    write_markdown_absolute_summary(crappy, entries.len(), threshold, out)
}

/// Write the "Removed since baseline" section for markdown output.
fn write_markdown_removed(
    removed: &[crate::delta::RemovedEntry],
    out: &mut dyn Write,
) -> Result<()> {
    writeln!(out)?;
    writeln!(out, "**Removed since baseline:**")?;
    for r in removed {
        writeln!(
            out,
            "- {} (was {:.1})",
            fenced(&r.function),
            r.baseline_crap
        )?;
    }
    Ok(())
}

fn write_delta_entries_table(
    entries: &[&DeltaEntry],
    threshold: f64,
    opts: &RenderOptions,
    uncovered_hints: bool,
    out: &mut dyn Write,
) -> Result<()> {
    write_delta_gfm_header(out, uncovered_hints)?;
    for de in entries.iter().copied() {
        let e = &de.current;
        let grade = Grade::of(e.crap, threshold);
        let cov = e.coverage.map_or("—".to_string(), |p| format!("{p:.1}"));
        let func = linkify(code_span(&e.function), opts, &e.file, e.line);
        let loc_text = format_location_with_prev(&e.file, e.line, de.previous_file.as_deref());
        let loc = linkify(loc_text, opts, &e.file, e.line);
        writeln!(
            out,
            "| {} | {:.1} | {} | {} | {} | {} | {} |{}",
            grade.icon(),
            e.crap,
            delta_display(de),
            cc_display(e.cyclomatic),
            cov,
            func,
            loc,
            uncovered_cell_suffix(uncovered_hints, &e.uncovered),
        )?;
    }
    Ok(())
}

fn write_markdown_delta_stats(
    counts: &DeltaCounts,
    out: &mut dyn Write,
) -> Result<()> {
    let DeltaCounts {
        regressed,
        improved,
        new,
        moved,
        unchanged,
        removed,
    } = *counts;
    writeln!(out)?;
    writeln!(
        out,
        "↑ {regressed} regressed · ↓ {improved} improved · ★ {new} new · ↔ {moved} moved · · {unchanged} unchanged · — {removed} removed",
    )?;
    Ok(())
}

pub(crate) fn render_delta_markdown_body(
    report: &DeltaReport,
    opts: &RenderOptions,
    counts: &DeltaCounts,
    signal_gates: Option<usize>,
    out: &mut dyn Write,
) -> Result<()> {
    let RenderOptions {
        threshold,
        show_unchanged,
        uncovered_hints,
        ..
    } = *opts;
    if counts.is_empty() {
        writeln!(out, "_No functions found._")?;
        return Ok(());
    }
    super::reasons::write_delta_headline(report, counts.regressed, signal_gates, opts, out)?;
    // Unchanged rows are hidden by default (spec 16); the stats line below
    // still counts every entry.
    let visible = visible_delta_entries(&report.entries, show_unchanged);
    write_markdown_delta_body(
        report,
        &visible,
        threshold,
        opts,
        uncovered_hints,
        counts,
        out,
    )?;
    write_markdown_reasons_and_stats(report, opts, counts, out)
}

/// The "Harder to maintain" section (spec 43), then the stats line.
fn write_markdown_reasons_and_stats(
    report: &DeltaReport,
    opts: &RenderOptions,
    counts: &DeltaCounts,
    out: &mut dyn Write,
) -> Result<()> {
    super::reasons::write_markdown(report, opts, None, std::path::Path::new(""), out)?;
    write_markdown_delta_stats(counts, out)
}

/// Write the table + removed section, or the quiet confirmation when nothing
/// changed (spec 16). Splitting this out keeps `render_delta_markdown` lean.
fn write_markdown_delta_body(
    report: &DeltaReport,
    visible: &[&DeltaEntry],
    threshold: f64,
    opts: &RenderOptions,
    uncovered_hints: bool,
    counts: &DeltaCounts,
    out: &mut dyn Write,
) -> Result<()> {
    if visible.is_empty() && report.removed.is_empty() {
        return writeln!(out, "_{}_", no_change_message(counts)).map_err(Into::into);
    }
    if !visible.is_empty() {
        write_delta_entries_table(visible, threshold, opts, uncovered_hints, out)?;
    }
    if !report.removed.is_empty() {
        write_markdown_removed(&report.removed, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Format, RenderOptions, render};
    use super::*;
    use crate::delta::DeltaStatus;
    use crate::report::SourceLinks;
    use crate::report::test_support::Refuses;
    use std::path::PathBuf;

    fn md_opts(
        links: Option<&SourceLinks>,
        show_unchanged: bool,
        uncovered_hints: bool,
    ) -> RenderOptions<'_> {
        RenderOptions {
            threshold: 30.0,
            format: Format::Markdown,
            links,
            show_unchanged,
            uncovered_hints,
            ..RenderOptions::new(&crate::report::test_support::CARGO_CRAP_FIXTURE)
        }
    }

    fn render_delta_markdown(
        report: &DeltaReport,
        opts: &RenderOptions,
        counts: &DeltaCounts,
        out: &mut dyn Write,
    ) -> Result<()> {
        write_pr_comment_marker(opts, out)?;
        render_delta_markdown_body(report, opts, counts, None, out)
    }

    #[test]
    fn summary_propagates_write_errors_for_both_verdicts() {
        for crappy in [0, 1] {
            let mut sink = Refuses::new("function(s)");
            let error = write_markdown_absolute_summary(crappy, 2, 15.0, &mut sink).unwrap_err();
            assert_eq!(error.to_string(), "disk full");
        }
    }

    #[test]
    fn markdown_format_also_emits_links() {
        let entries = vec![CrapEntry {
            file: PathBuf::from("src/a.rs"),
            function: "foo".into(),
            line: 7,
            cyclomatic: 1.0,
            coverage: Some(50.0),
            crap: 5.0,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        }];
        let links = SourceLinks::new("https://github.com/o/r".into(), "main".into());
        let mut buf = Vec::new();
        let opts = RenderOptions {
            format: Format::Markdown,
            links: Some(&links),
            ..RenderOptions::new(&crate::report::test_support::CARGO_CRAP_FIXTURE)
        };
        render(&entries, &opts, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("[`foo`](https://github.com/o/r/blob/main/src/a.rs#L7)"),
            "markdown format must link Function:\n{s}"
        );
        assert!(
            s.contains("[`src/a.rs:7`](https://github.com/o/r/blob/main/src/a.rs#L7)"),
            "markdown format must link Location:\n{s}"
        );
    }

    #[test]
    fn delta_markdown_stats_counts_moved_correctly() {
        // Kills: replace `e.status == DeltaStatus::Moved` with `!=` in
        // write_markdown_delta_stats. With 1 Moved + 3 non-Moved the
        // correct count (1) differs from the mutated count (3) in the
        // emitted line.
        use crate::delta::{DeltaEntry, DeltaReport, DeltaStatus};
        let mk_entry = |fn_name: &str, status: DeltaStatus| DeltaEntry {
            current: CrapEntry {
                file: PathBuf::from("src/a.rs"),
                function: fn_name.into(),
                line: 1,
                cyclomatic: 1.0,
                coverage: Some(100.0),
                crap: 1.0,
                crate_name: None,
                signals: None,
                fingerprint: None,
                signal_spans: crate::signals::Spans::default(),
                uncovered: Vec::new(),
            },
            baseline_crap: Some(1.0),
            delta: Some(0.0),
            status,
            baseline_signals: None,
            reasons: Vec::new(),
            previous_file: None,
        };
        let report = DeltaReport {
            entries: vec![
                mk_entry("moved_fn", DeltaStatus::Moved),
                mk_entry("u1", DeltaStatus::Unchanged),
                mk_entry("u2", DeltaStatus::Unchanged),
                mk_entry("u3", DeltaStatus::Unchanged),
            ],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, false, false),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("↔ 1 moved"),
            "markdown stats line must report 1 moved, not 3:\n{s}"
        );
        assert!(
            !s.contains("↔ 3 moved"),
            "markdown stats line must NOT count non-moved as moved:\n{s}"
        );
    }

    #[test]
    fn delta_markdown_location_uses_format_location_with_prev_helper() {
        // Kills: replace `format_location_with_prev -> String` with
        // `String::new()` or `"xyzzy".into()`. The helper is the only
        // producer of the Location backtick text in delta-markdown rows;
        // checking for the exact `<file>:<line>` and `<file>:<line> ← <prev>`
        // strings catches both stub mutants.
        use crate::delta::{DeltaEntry, DeltaReport, DeltaStatus};
        let regular = DeltaEntry {
            current: CrapEntry {
                file: PathBuf::from("src/a.rs"),
                function: "fn_a".into(),
                line: 7,
                cyclomatic: 1.0,
                coverage: Some(100.0),
                crap: 1.0,
                crate_name: None,
                signals: None,
                fingerprint: None,
                signal_spans: crate::signals::Spans::default(),
                uncovered: Vec::new(),
            },
            baseline_crap: Some(1.0),
            delta: Some(0.0),
            status: DeltaStatus::Unchanged,
            baseline_signals: None,
            reasons: Vec::new(),
            previous_file: None,
        };
        let moved = DeltaEntry {
            current: CrapEntry {
                file: PathBuf::from("src/new.rs"),
                function: "fn_b".into(),
                line: 42,
                cyclomatic: 1.0,
                coverage: Some(100.0),
                crap: 1.0,
                crate_name: None,
                signals: None,
                fingerprint: None,
                signal_spans: crate::signals::Spans::default(),
                uncovered: Vec::new(),
            },
            baseline_crap: Some(1.0),
            delta: Some(0.0),
            status: DeltaStatus::Moved,
            baseline_signals: None,
            reasons: Vec::new(),
            previous_file: Some(PathBuf::from("src/old.rs")),
        };
        let report = DeltaReport {
            entries: vec![regular, moved],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, true, false),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("`src/a.rs:7`"),
            "non-moved row must show `<file>:<line>` location, got:\n{s}"
        );
        assert!(
            s.contains("`src/new.rs:42` ← `src/old.rs`"),
            "moved row must show `<new>:<line> ← <prev>` location, got:\n{s}"
        );
    }

    fn delta_entry(
        function: &str,
        status: crate::delta::DeltaStatus,
    ) -> DeltaEntry {
        DeltaEntry {
            current: CrapEntry {
                file: PathBuf::from("src/a.rs"),
                function: function.into(),
                line: 1,
                cyclomatic: 1.0,
                coverage: Some(100.0),
                crap: 50.0,
                crate_name: None,
                signals: None,
                fingerprint: None,
                signal_spans: crate::signals::Spans::default(),
                uncovered: Vec::new(),
            },
            baseline_crap: Some(40.0),
            delta: Some(10.0),
            status,
            baseline_signals: None,
            reasons: Vec::new(),
            previous_file: None,
        }
    }

    #[test]
    fn delta_markdown_hides_unchanged_rows_by_default() {
        use crate::delta::DeltaStatus;
        let report = DeltaReport {
            entries: vec![
                delta_entry("reg", DeltaStatus::Regressed),
                delta_entry("u1", DeltaStatus::Unchanged),
                delta_entry("u2", DeltaStatus::Unchanged),
                delta_entry("u3", DeltaStatus::Unchanged),
            ],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, false, false),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains("reg"), "regressed row must appear:\n{s}");
        assert!(!s.contains("u1"), "unchanged rows must be hidden:\n{s}");
        assert!(
            s.contains("· 3 unchanged"),
            "stats line must still count unchanged:\n{s}"
        );
    }

    #[test]
    fn delta_markdown_show_unchanged_restores_full_table() {
        use crate::delta::DeltaStatus;
        let report = DeltaReport {
            entries: vec![
                delta_entry("reg", DeltaStatus::Regressed),
                delta_entry("u1", DeltaStatus::Unchanged),
            ],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, true, false),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("reg") && s.contains("u1"),
            "all rows shown:\n{s}"
        );
    }

    #[test]
    fn delta_markdown_all_unchanged_prints_quiet_confirmation() {
        use crate::delta::DeltaStatus;
        let report = DeltaReport {
            entries: vec![delta_entry("u1", DeltaStatus::Unchanged)],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, false, false),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("_No changes since baseline._"),
            "all-unchanged run must print the quiet confirmation:\n{s}"
        );
        assert!(
            s.contains("· 1 unchanged"),
            "stats line still printed with full counts:\n{s}"
        );
    }

    #[test]
    fn uncovered_hints_extend_header_and_rows() {
        // Kills: dropping the header suffix, dropping the cell suffix.
        let entries = super::super::test_support::sample_with_uncovered();
        let mut buf = Vec::new();
        render_markdown(&entries, &md_opts(None, false, true), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("| | CRAP | CC | Cov % | Function | Location | Uncovered |"),
            "extended header:\n{s}"
        );
        assert!(
            s.contains("|---|---:|---:|---:|---|---|---|"),
            "extended separator:\n{s}"
        );
        assert!(s.contains("| 12–14, 18 |"), "range cell:\n{s}");
    }

    #[test]
    fn uncovered_hints_off_keep_tables_byte_identical() {
        // Pins the spec clause "output is byte-identical to today's": the
        // golden literal is the pre-hint markdown output, so ANY off-state
        // drift fails — not just drift containing the string "Uncovered".
        // Kills: inverting/hardcoding the uncovered_hints gate, stray
        // suffix cells or separator arity in the off state.
        let entries = super::super::test_support::sample_with_uncovered();
        let mut buf = Vec::new();
        render_markdown(&entries, &md_opts(None, false, false), &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert_eq!(
            s,
            "<!-- cargo-crap-report -->\n\
             \n\
             ## ⚠️ 1 function(s) exceed CRAP threshold 30\n\
             \n\
             | | CRAP | CC | Cov % | Function | Location |\n\
             |---|---:|---:|---:|---|---|\n\
             | ✓ | 1.0 | 1 | 100.0 | `clean` | `a.rs:1` |\n\
             | ✗ | 110.0 | 10 | 0.0 | `crappy` | `a.rs:10` |\n\
             \n\
             ✗ 1/2 function(s) exceed CRAP threshold 30.\n"
        );
    }

    #[test]
    fn uncovered_hints_extend_the_delta_table() {
        let mut de = delta_entry("f", DeltaStatus::Regressed);
        de.current.uncovered = vec![crate::coverage::LineRange { start: 7, end: 9 }];
        let report = DeltaReport {
            entries: vec![de],
            removed: vec![],
        };
        let mut buf = Vec::new();
        render_delta_markdown(
            &report,
            &md_opts(None, false, true),
            &report.counts(),
            &mut buf,
        )
        .unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("| | CRAP | Δ | CC | Cov % | Function | Location | Uncovered |"),
            "extended delta header:\n{s}"
        );
        assert!(s.contains("| 7–9 |"), "delta range cell:\n{s}");
    }

    #[test]
    fn fractional_cc_renders_with_one_decimal_integral_cc_as_today() {
        let mut buf = Vec::new();
        let entries = super::super::test_support::fractional_cc_sample();
        let opts = RenderOptions {
            threshold: 30.0,
            format: Format::Markdown,
            ..RenderOptions::new(&crate::report::test_support::CARGO_CRAP_FIXTURE)
        };
        render(&entries, &opts, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(s.contains("| 40.0 | 1.5 | 0.0 |"), "fractional CC:\n{s}");
        assert!(s.contains("| 60.0 | 3 | 0.0 |"), "integral CC:\n{s}");
    }

    #[test]
    fn fractional_cc_renders_with_one_decimal_integral_cc_as_today_in_delta_rows() {
        let mut buf = Vec::new();
        let report = super::super::test_support::fractional_cc_delta();
        let opts = RenderOptions {
            threshold: 30.0,
            format: Format::Markdown,
            ..RenderOptions::new(&crate::report::test_support::CARGO_CRAP_FIXTURE)
        };
        super::super::render_delta(&report, &opts, &mut buf).unwrap();
        let s = String::from_utf8(buf).unwrap();
        assert!(
            s.contains("| 40.0 | +10.0 | 1.5 | 0.0 |"),
            "fractional CC:\n{s}"
        );
        assert!(
            s.contains("| 60.0 | +10.0 | 3 | 0.0 |"),
            "integral CC:\n{s}"
        );
    }

    #[test]
    fn a_delta_row_that_cannot_be_written_is_an_error() {
        let report = DeltaReport {
            entries: vec![DeltaEntry {
                current: CrapEntry {
                    file: PathBuf::from("src/a.rs"),
                    function: "refused_row".into(),
                    line: 1,
                    cyclomatic: 1.0,
                    coverage: Some(100.0),
                    crap: 2.0,
                    crate_name: None,
                    signals: None,
                    fingerprint: None,
                    signal_spans: crate::signals::Spans::default(),
                    uncovered: Vec::new(),
                },
                baseline_crap: Some(1.0),
                delta: Some(1.0),
                status: DeltaStatus::Regressed,
                baseline_signals: None,
                reasons: Vec::new(),
                previous_file: None,
            }],
            removed: vec![],
        };
        let mut sink = Refuses::new("refused_row");
        let result = render_delta_markdown(
            &report,
            &md_opts(None, false, false),
            &report.counts(),
            &mut sink,
        );
        assert!(result.is_err(), "the write failure must surface");
        let written = String::from_utf8(sink.written).unwrap();
        assert!(!written.contains("regressed ·"), "{written}");
    }

    #[test]
    fn delta_row_without_delta_value_renders_and_cells_escape_pipes_and_backticks() {
        let report = DeltaReport {
            entries: vec![DeltaEntry {
                current: CrapEntry {
                    file: PathBuf::from("src/a|b`c.rs"),
                    function: "fn|1`2\n3".into(),
                    line: 7,
                    cyclomatic: 2.0,
                    coverage: Some(50.0),
                    crap: 4.5,
                    ..CrapEntry::default()
                },
                baseline_crap: None,
                delta: None,
                status: DeltaStatus::Regressed,
                baseline_signals: None,
                reasons: Vec::new(),
                previous_file: Some(PathBuf::from("old/x|y`z.rs")),
            }],
            removed: vec![crate::delta::RemovedEntry {
                file: PathBuf::from("src/old|rm.rs"),
                function: "gone`fn".into(),
                baseline_crap: 9.0,
            }],
        };
        let links = super::super::SourceLinks::new(
            "https://github.com/o/r".into(),
            "topic|release#1".into(),
        );
        for format in [Format::Human, Format::Markdown, Format::PrComment] {
            let mut out = Vec::new();
            let mut render_opts = super::super::test_support::opts(30.0, format);
            render_opts.links = Some(&links);
            super::super::render_delta(&report, &render_opts, &mut out).unwrap();
            let text = String::from_utf8(out).unwrap();
            assert!(!text.is_empty(), "{format:?}");
            if matches!(format, Format::Markdown | Format::PrComment) {
                assert!(text.contains(r"`` fn\|1`2 3 ``"), "{format:?}:\n{text}");
                assert!(
                    text.contains(r"`` src/a\|b`c.rs:7 ``"),
                    "{format:?}:\n{text}"
                );
                assert!(text.contains("`` gone`fn ``"), "{format:?}:\n{text}");
                assert!(
                    text.contains("/blob/topic%7Crelease%231/src/a%7Cb%60c.rs#L7"),
                    "{format:?}:\n{text}"
                );
            }
        }
    }
}
