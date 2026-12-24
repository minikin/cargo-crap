//! The changed functions as a report section: the `changed` object of the
//! JSON envelopes, and a block of its own ahead of the usual report in the
//! text formats.

use super::{ChangedFiles, Comparison, Counts, Entry, Judged, Verdict};
use crate::report::{
    Format, Placement, Section, SourceLinks, WriteResult, cc_display, code_span, display_width,
    gha_escape, gha_escape_property,
};
use serde::Serialize;
use serde_json::value::RawValue;
use std::io::{self, Write};
use std::path::Path;

/// The most changed functions a PR comment lists.
pub const PR_COMMENT_ROWS: usize = 25;

const NO_COVERAGE: &str = "—";

/// How a run shows the section. The verdicts never depend on it.
#[derive(Clone, Copy, Debug)]
pub struct Presentation<'a> {
    /// Write the counts and no rows.
    pub summary: bool,
    pub links: Option<&'a SourceLinks>,
    /// The working directory, which GitHub annotations are relative to.
    pub cwd: &'a Path,
    /// The workspace root in workspace mode, below which paths are written.
    pub workspace_root: Option<&'a Path>,
}

impl Presentation<'_> {
    /// `file` as the report's own rows write it (spec 41).
    pub(crate) fn shown<'f>(
        &self,
        file: &'f Path,
    ) -> &'f Path {
        self.workspace_root
            .and_then(|root| file.strip_prefix(root).ok())
            .unwrap_or(file)
    }

    pub(crate) fn location(
        &self,
        file: &Path,
        line: usize,
    ) -> String {
        format!("{}:{line}", self.shown(file).display())
    }
}

/// The section of a `--base` run.
#[derive(Debug)]
pub struct ChangedSection<'a> {
    files: &'a ChangedFiles,
    judged: &'a Judged,
    presentation: Presentation<'a>,
    json: Box<RawValue>,
}

impl<'a> ChangedSection<'a> {
    /// # Errors
    ///
    /// When the JSON object cannot be written.
    pub fn new(
        files: &'a ChangedFiles,
        judged: &'a Judged,
        presentation: Presentation<'a>,
    ) -> serde_json::Result<Self> {
        let json = serde_json::value::to_raw_value(&wire(files, judged, &presentation))?;
        Ok(Self {
            files,
            judged,
            presentation,
            json,
        })
    }

    /// Failures first, then what is over the threshold, each part in file,
    /// line and function order.
    fn ranked(&self) -> Vec<&'a Entry> {
        let mut rows: Vec<&Entry> = self.judged.entries.iter().collect();
        rows.sort_by_key(|entry| std::cmp::Reverse(entry.verdict));
        rows
    }

    /// `Changed functions: …` for `--summary`.
    fn summary_line(&self) -> String {
        let Counts {
            touched,
            fail,
            over,
            ..
        } = self.judged.counts;
        let threshold = self.judged.threshold;
        let verdicts = summary_verdicts(fail, over);
        format!("Changed functions: {touched} touched, {verdicts} {threshold}.")
    }

    fn verdict_line(&self) -> String {
        let Counts {
            touched,
            fail,
            over,
            ..
        } = self.judged.counts;
        if touched == 0 {
            return format!(
                "No scored function was touched against {}.",
                self.files.comparison.rev
            );
        }
        let threshold = self.judged.threshold;
        let verdicts = over.map_or_else(
            || format!("{} above {threshold}.", plural(fail, "scores", "score")),
            |over| spared_verdicts(fail, over, threshold),
        );
        format!(
            "{fail} of {} {verdicts}",
            counted(touched, "touched function", "touched functions"),
        )
    }

    /// What the rows leave out, one line each.
    fn notes(&self) -> Vec<String> {
        let counts = self.judged.counts;
        let mut notes = Vec::new();
        let dropped: Vec<String> = [
            (counts.allowed, "allowed"),
            (counts.missing_skipped, "skipped for missing coverage"),
        ]
        .into_iter()
        .filter(|&(count, _)| count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        if !dropped.is_empty() {
            notes.push(format!("Not judged: {}.", dropped.join(", ")));
        }
        notes.extend(skipped_note(&self.files.skipped));
        notes
    }

    fn human(
        &self,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        writeln!(out, "Changed functions {}", against(&self.files.comparison))?;
        let rows = self.ranked();
        if !rows.is_empty() {
            self.table(&rows, out)?;
        }
        writeln!(out, "{}", self.verdict_line())?;
        for note in self.notes() {
            writeln!(out, "{note}")?;
        }
        Ok(())
    }

    fn table(
        &self,
        rows: &[&Entry],
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let header =
            ["Verdict", "Function", "Location", "CC", "Coverage", "CRAP"].map(str::to_owned);
        let mut lines = vec![header];
        lines.extend(rows.iter().map(|entry| {
            [
                entry.verdict.word().to_owned(),
                entry.row.function.clone(),
                self.location(entry),
                cc_display(entry.row.cyclomatic),
                coverage(entry),
                format!("{:.1}", entry.row.crap),
            ]
        }));
        write_columns(&lines, out)
    }

    fn markdown(
        &self,
        limit: usize,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        writeln!(out, "## Changed functions\n\n{}", self.verdict_line())?;
        let rows = self.ranked();
        let shown = rows.len().min(limit);
        if shown > 0 {
            writeln!(
                out,
                "\n| Verdict | Function | Location | CC | Coverage | CRAP |\n\
                 |---|---|---|---:|---:|---:|"
            )?;
        }
        for entry in &rows[..shown] {
            writeln!(
                out,
                "| {} | {} | {} | {} | {} | {:.1} |",
                entry.verdict.word(),
                self.linked(&entry.row.function, entry),
                self.linked(&self.location(entry), entry),
                cc_display(entry.row.cyclomatic),
                coverage(entry),
                entry.row.crap,
            )?;
        }
        let omitted = rows.len() - shown;
        if omitted > 0 {
            writeln!(
                out,
                "\nand {} more changed {}",
                omitted,
                plural(omitted, "function", "functions")
            )?;
        }
        for note in self.notes() {
            writeln!(out, "\n{note}")?;
        }
        Ok(())
    }

    fn github(
        &self,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        for entry in &self.judged.entries {
            if entry.verdict != Verdict::Fail {
                continue;
            }
            let row = &entry.row;
            let file = row
                .file
                .strip_prefix(self.presentation.cwd)
                .unwrap_or(&row.file);
            let file = file.strip_prefix(".").unwrap_or(file);
            let message = format!(
                "{} failed the changed gate: CRAP {:.1} is above {} (CC={}, cov={})",
                row.function,
                row.crap,
                self.judged.threshold,
                cc_display(row.cyclomatic),
                coverage(entry),
            );
            writeln!(
                out,
                "::warning file={},line={},title=Changed function::{}",
                gha_escape_property(&file.to_string_lossy()),
                row.line,
                gha_escape(&message),
            )?;
        }
        Ok(())
    }

    fn location(
        &self,
        entry: &Entry,
    ) -> String {
        self.presentation.location(&entry.row.file, entry.row.line)
    }

    fn linked(
        &self,
        text: &str,
        entry: &Entry,
    ) -> String {
        let span = code_span(text);
        match self.presentation.links {
            Some(links) => links.wrap(span, &entry.row.file, entry.row.line),
            None => span,
        }
    }

    fn write_rows(
        &self,
        format: Format,
        max_rows: usize,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let text = matches!(format, Format::Human | Format::Markdown | Format::PrComment);
        if text && self.presentation.summary {
            return writeln!(out, "{}", self.summary_line());
        }
        match format {
            Format::Human => self.human(out),
            Format::Markdown => self.markdown(usize::MAX, out),
            Format::PrComment => self.markdown(max_rows, out),
            Format::GitHub => self.github(out),
            Format::Json | Format::Sarif | Format::Shields => Ok(()),
        }
    }
}

impl Section for ChangedSection<'_> {
    fn json_key(&self) -> &'static str {
        "changed"
    }

    fn json(&self) -> Box<RawValue> {
        self.json.clone()
    }

    fn write(
        &self,
        format: Format,
        out: &mut dyn Write,
    ) -> WriteResult {
        Ok(self.write_rows(format, PR_COMMENT_ROWS, out)?)
    }

    fn placement(&self) -> Placement {
        Placement::Lead
    }

    fn failures(&self) -> Option<usize> {
        Some(self.judged.counts.fail)
    }
}

/// The verdicts of the summary line, up to the threshold.
fn summary_verdicts(
    fail: usize,
    over: Option<usize>,
) -> String {
    over.map_or_else(
        || format!("{fail} above"),
        |over| format!("{fail} failing, {over} over at threshold"),
    )
}

/// The end of the verdict line where `over` functions do not fail.
fn spared_verdicts(
    fail: usize,
    over: usize,
    threshold: f64,
) -> String {
    let verb = plural(fail, "fails", "fail");
    let mut line = format!("{verb} the gate at threshold {threshold}.");
    if over > 0 {
        let note = format!(" {over} over: above the threshold, but no more complex than before.");
        line.push_str(&note);
    }
    line
}

fn coverage(entry: &Entry) -> String {
    entry
        .row
        .coverage
        .map_or_else(|| NO_COVERAGE.to_owned(), |pct| format!("{pct:.1}%"))
}

pub(crate) fn plural<'w>(
    count: usize,
    one: &'w str,
    many: &'w str,
) -> &'w str {
    if count == 1 { one } else { many }
}

pub(crate) fn counted(
    count: usize,
    one: &str,
    many: &str,
) -> String {
    format!("{count} {}", plural(count, one, many))
}

/// `against main (merge base 0123456789ab)`.
pub(crate) fn against(comparison: &Comparison) -> String {
    let merge_base: String = comparison.merge_base.as_str().chars().take(12).collect();
    format!("against {} (merge base {merge_base})", comparison.rev)
}

/// How many changed Rust files the run did not analyze.
pub(crate) fn skipped_note(skipped: &[String]) -> Option<String> {
    (!skipped.is_empty()).then(|| {
        format!(
            "Skipped: {} outside the analyzed scope.",
            counted(skipped.len(), "changed Rust file", "changed Rust files")
        )
    })
}

/// `lines` as left-aligned columns, two spaces apart.
pub(crate) fn write_columns<const N: usize>(
    lines: &[[String; N]],
    out: &mut dyn Write,
) -> io::Result<()> {
    let mut widths = [0; N];
    for line in lines {
        for (width, cell) in widths.iter_mut().zip(line) {
            *width = (*width).max(display_width(cell));
        }
    }
    for line in lines {
        let mut padded = String::new();
        for (cell, width) in line.iter().zip(widths) {
            padded.push_str(cell);
            padded.extend(std::iter::repeat_n(' ', width - display_width(cell) + 2));
        }
        writeln!(out, "{}", padded.trim_end())?;
    }
    Ok(())
}

/// The `changed` object, as `schemas/changed-v1.json` describes it.
#[derive(Serialize)]
struct Wire<'a> {
    base: WireBase<'a>,
    head: WireHead<'a>,
    threshold: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    fail_changed_over: Option<bool>,
    entries: Vec<WireEntry<'a>>,
    skipped: &'a [String],
    counts: Counts,
}

/// The `base` object, shared with the coverage plan.
#[derive(Serialize)]
pub(crate) struct WireBase<'a> {
    rev: &'a str,
    commit: &'a str,
    merge_base: &'a str,
}

/// The `head` object, shared with the coverage plan.
#[derive(Serialize)]
pub(crate) struct WireHead<'a> {
    commit: &'a str,
    dirty: bool,
}

impl<'a> From<&'a Comparison> for WireBase<'a> {
    fn from(comparison: &'a Comparison) -> Self {
        Self {
            rev: &comparison.rev,
            commit: comparison.commit.as_str(),
            merge_base: comparison.merge_base.as_str(),
        }
    }
}

impl<'a> From<&'a Comparison> for WireHead<'a> {
    fn from(comparison: &'a Comparison) -> Self {
        Self {
            commit: comparison.head.as_str(),
            dirty: comparison.dirty,
        }
    }
}

#[derive(Serialize)]
struct WireEntry<'a> {
    file: &'a Path,
    function: &'a str,
    line: usize,
    end_line: usize,
    cyclomatic: f64,
    coverage: Option<f64>,
    crap: f64,
    #[serde(rename = "crate", skip_serializing_if = "Option::is_none")]
    crate_name: Option<&'a str>,
    verdict: Verdict,
    #[serde(flatten)]
    origin: Option<WireOrigin>,
}

/// Where a function comes from, shared with the coverage plan.
#[derive(Serialize)]
pub(crate) struct WireOrigin {
    change: &'static str,
    base_cyclomatic: Option<f64>,
}

impl From<Option<f64>> for WireOrigin {
    fn from(base_cyclomatic: Option<f64>) -> Self {
        let change = match base_cyclomatic {
            Some(_) => "edited",
            None => "new",
        };
        Self {
            change,
            base_cyclomatic,
        }
    }
}

fn wire_entry<'a>(
    entry: &'a Entry,
    spares: bool,
    presentation: &Presentation<'_>,
) -> WireEntry<'a> {
    WireEntry {
        file: presentation.shown(&entry.row.file),
        function: &entry.row.function,
        line: entry.row.line,
        end_line: entry.end_line,
        cyclomatic: entry.row.cyclomatic,
        coverage: entry.row.coverage,
        crap: entry.row.crap,
        crate_name: entry.row.crate_name.as_deref(),
        verdict: entry.verdict,
        origin: spares.then(|| entry.base_cyclomatic.into()),
    }
}

fn wire<'a>(
    files: &'a ChangedFiles,
    judged: &'a Judged,
    presentation: &Presentation<'_>,
) -> Wire<'a> {
    let spares = judged.counts.over.is_some();
    Wire {
        base: (&files.comparison).into(),
        head: (&files.comparison).into(),
        threshold: judged.threshold,
        fail_changed_over: spares.then_some(false),
        entries: judged
            .entries
            .iter()
            .map(|entry| wire_entry(entry, spares, presentation))
            .collect(),
        skipped: &files.skipped,
        counts: judged.counts,
    }
}
