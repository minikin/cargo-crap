use super::settings::DuplicateSettings;
use super::{Choice, Effective, Format, InputError, Result, StdoutSink};
use crate::analyze::{Capture, HeadAnalysis};
use crate::attribute::{Attribution, attribute};
use crate::changed::matching::{ChangedFile, classify};
use crate::changed::section::{ChangedSection, PR_COMMENT_ROWS, Presentation, utf16_len};
use crate::changed::select::{FileEdits, Selection, select};
use crate::changed::verdict::{Edits, Inputs, Threshold, evaluate};
use crate::coverage::{Coverage, CoverageUnit, read_coverage};
use crate::discover::{Worktree, discover_probed};
use crate::duplicates::Scan;
use crate::pool;
use crate::{Discovery, DiscoveryScope, FileAnalysis, GitLines, Mode};
use cargo_crap_core::coverage::CoverageKind;
use cargo_crap_core::delta::{CraptsBaseline, load_crapts_baseline};
use cargo_crap_core::entry::{CrapEntry, MissingCoveragePolicy, ScopeDiagnostics};
use cargo_crap_core::filter::AllowSet;
use cargo_crap_core::gate::GateOutcome;
use cargo_crap_core::policy::{
    EnvelopeKind, NoticeSpacing, PairPolicy, Policy, Population, TieOrder,
};
use cargo_crap_core::report::{self, Schemas, Section, SourceLinks, Tool};
use cargo_crap_core::run::{
    Analysis, BaselineFilter, PreparedBaseline, PreparedReport, RenderExtras, Scope, Settings,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const TOOL: Tool = Tool {
    policy: Policy {
        envelope: EnvelopeKind::CraptsV1,
        pairing: PairPolicy::FileFunction,
        fail_above_counts: Population::All,
        summary_formats: &[Format::Human, Format::Markdown, Format::PrComment],
        signal_detail_hint: Some("use --format json --all-rows for the reasons"),
        signal_slice_hint: Some("use --format json --all-rows for the reasons"),
        tie_order: TieOrder::FileFunctionLine,
        notice_spacing: NoticeSpacing::Adjacent,
    },
    name: "crapts",
    version: env!("CARGO_PKG_VERSION"),
    info_uri: "https://github.com/minikin/cargo-crap/tree/main/crates/crapts",
    schemas: Schemas {
        report: "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/report-v1.json",
        delta: "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/delta-v1.json",
    },
    comment_marker: "<!-- crapts-report -->",
    baseline_hint: "crapts --format json",
};

/// The core predicate cannot fail, so the first lookup error is held here
/// and surfaced after preparation. Returning `false` alone would drop the
/// row before pairing, and it would vanish from the comparison unreported.
struct ScoringScope<'a> {
    scope: &'a DiscoveryScope,
    error: RefCell<Option<InputError>>,
}

impl<'a> ScoringScope<'a> {
    fn new(scope: &'a DiscoveryScope) -> Self {
        Self {
            scope,
            error: RefCell::new(None),
        }
    }

    fn checked(&self) -> Result<()> {
        self.error.take().map_or(Ok(()), Err)
    }
}

impl Scope for ScoringScope<'_> {
    fn historical_path(
        &self,
        prefix: Option<&str>,
        file: &Path,
    ) -> PathBuf {
        self.scope.historical_path(prefix, file)
    }
    fn keeps(
        &self,
        file: &Path,
    ) -> bool {
        if self.error.borrow().is_some() {
            return false;
        }
        self.scope.keeps(file).unwrap_or_else(|error| {
            self.error.replace(Some(error));
            false
        })
    }
}

pub(super) fn warn(
    err: &mut dyn Write,
    message: &str,
) -> Result<()> {
    writeln!(err, "warning: {message}").map_err(|e| InputError::at(Path::new("stderr"), e))
}

fn write_warnings(
    err: &mut dyn Write,
    messages: &[String],
) -> Result<()> {
    messages.iter().try_for_each(|message| warn(err, message))
}

fn read_inputs(
    cwd: &Path,
    settings: &Effective,
    coverage: Option<&Path>,
    discovery: &Discovery,
    err: &mut dyn Write,
) -> Result<(Coverage, Option<CraptsBaseline>)> {
    for rule in &discovery.unused_excludes {
        warn(err, &rule.unused_warning())?;
    }
    let coverage = coverage
        .map(|p| read_coverage(cwd, p))
        .transpose()?
        .unwrap_or_else(Coverage::unmeasured);
    let baseline = settings
        .baseline
        .value
        .as_deref()
        .map(|path| {
            load_crapts_baseline(&cwd.join(path), &TOOL, coverage.unit().into())
                .map_err(|e| InputError::reported(path, format!("{e:#}")))
        })
        .transpose()?;
    Ok((coverage, baseline))
}

fn read_head(
    cwd: &Path,
    file: &Path,
    capture: Capture,
) -> Result<HeadAnalysis> {
    let bytes = fs::read(cwd.join(file)).map_err(|e| InputError::at(file, e))?;
    HeadAnalysis::read(file, bytes, Mode::Ordinary, capture)
}

/// Analyzes each file in `files` on the pool, or takes its strict analysis
/// from `strict`, and returns them in the order of `files`. The warnings of
/// the files read here go to `err` in that order, and the first file that
/// fails ends the run with its error, as a serial loop would.
fn analyze_heads<'f>(
    cwd: &Path,
    files: Vec<&'f PathBuf>,
    strict: &mut HashMap<PathBuf, HeadAnalysis>,
    capture: Capture,
    workers: usize,
    err: &mut dyn Write,
) -> Result<Vec<(&'f PathBuf, HeadAnalysis)>> {
    let pending = files
        .into_iter()
        .map(|file| (file, strict.remove(file)))
        .collect();
    let analyzed = pool::ordered(workers, pending, |(file, taken)| match taken {
        Some(head) => Ok((file, head, false)),
        None => read_head(cwd, file, capture).map(|head| (file, head, true)),
    });
    let mut heads = Vec::new();
    for result in analyzed {
        let (file, head, read) = result?;
        if read {
            write_warnings(err, &head.file.warnings)?;
        }
        heads.push((file, head));
    }
    Ok(heads)
}

struct Measurement {
    files: Vec<FileAnalysis>,
    result: Attribution,
    scan: Option<Scan>,
    sources: HashMap<PathBuf, Vec<u8>>,
}

fn capture(triage: Option<bool>) -> Capture {
    match triage {
        None => Capture::Scores,
        #[cfg(feature = "triage")]
        Some(true) => Capture::Excerpts,
        Some(_) => Capture::Prints,
    }
}

fn capture_for(duplicates: Option<&DuplicateSettings>) -> Capture {
    capture(duplicates.map(|settings| settings.triage.enabled.value))
}

/// The discovered files, less the changed heads that a comparison skipped.
fn scored_files<'f>(
    files: &'f [PathBuf],
    skipped: Option<&std::collections::BTreeSet<PathBuf>>,
) -> Vec<&'f PathBuf> {
    files
        .iter()
        .filter(|file| !skipped.is_some_and(|skipped| skipped.contains(*file)))
        .collect()
}

fn measure(
    cwd: &Path,
    missing: MissingCoveragePolicy,
    duplicates: Option<&DuplicateSettings>,
    coverage: &Coverage,
    discovery: &Discovery,
    selection: Option<&mut Selection>,
    err: &mut dyn Write,
) -> Result<Measurement> {
    let (mut strict, skipped) = match selection {
        Some(selection) => (
            std::mem::take(&mut selection.heads),
            Some(&selection.skipped_heads),
        ),
        None => (HashMap::new(), None),
    };
    let mut files = Vec::with_capacity(discovery.files.len());
    let mut prints = Vec::new();
    let mut sources = HashMap::new();
    let scored = scored_files(&discovery.files, skipped);
    let capture = capture_for(duplicates);
    for (file, head) in analyze_heads(cwd, scored, &mut strict, capture, pool::workers(), err)? {
        if let Some(bytes) = head.source {
            sources.insert(file.clone(), bytes);
        }
        files.push(head.file);
        prints.extend(head.prints);
    }
    let result = attribute(cwd, &files, coverage, missing);
    write_warnings(err, &result.warnings)?;
    let scan = duplicates.map(|duplicates| {
        Scan::collect(
            prints,
            &files,
            duplicates.min_nodes.value,
            duplicates.min_similarity.value,
            discovery.scope.anchored_prefix(),
        )
    });
    Ok(Measurement {
        files,
        result,
        scan,
        sources,
    })
}

/// A head file whose analysis holds no row has no line translation, and no
/// row for the hunks to meet either.
fn file_edits<'a>(
    edits: &'a FileEdits,
    head: Option<&'a FileAnalysis>,
) -> Edits<'a> {
    static LF_ONLY: GitLines = GitLines::LF_ONLY;
    match edits {
        FileEdits::Added => Edits::Added,
        FileEdits::Hunks(hunks) => Edits::Hunks {
            hunks,
            lines: head.map_or(&LF_ONLY, |head| &head.git_lines),
        },
    }
}

fn changed_section(
    selection: &Selection,
    files: &[FileAnalysis],
    scores: &[CrapEntry],
    options: &Effective,
    presentation: Presentation<'_>,
) -> Result<ChangedSection> {
    let threshold = Threshold::new(options.threshold.value)
        .ok_or_else(|| InputError::message("--threshold must be a finite number"))?;
    let by_path: HashMap<&Path, &FileAnalysis> = files
        .iter()
        .filter_map(|file| file.rows.first().map(|row| (row.file.as_path(), file)))
        .collect();
    let heads: Vec<Option<&FileAnalysis>> = selection
        .files
        .iter()
        .map(|file| {
            file.head
                .as_deref()
                .and_then(|path| by_path.get(path))
                .copied()
        })
        .collect();
    let changed: Vec<ChangedFile<'_>> = selection
        .files
        .iter()
        .zip(&heads)
        .map(|(file, head)| ChangedFile {
            base: file.base.as_ref().map_or(&[][..], |base| &base.rows),
            head: head.map_or(&[][..], |head| &head.rows),
        })
        .collect();
    let edits: Vec<Edits<'_>> = selection
        .files
        .iter()
        .zip(&heads)
        .map(|(file, head)| file_edits(&file.edits, *head))
        .collect();
    let matching = classify(&changed);
    let judged = evaluate(&Inputs {
        files: &changed,
        edits: &edits,
        matching: &matching,
        scores,
        allow: &options.allow_set,
        threshold,
    });
    Ok(ChangedSection::presented(
        &selection.comparison,
        &judged,
        &selection.skipped,
        presentation,
    ))
}

fn prepare(
    baseline: Option<CraptsBaseline>,
    scope: &ScoringScope<'_>,
    allow: &AllowSet,
) -> Result<Option<PreparedBaseline>> {
    let Some(baseline) = baseline else {
        return Ok(None);
    };
    let prepared = BaselineFilter::new(scope, allow).prepare_crapts(baseline);
    scope.checked()?;
    Ok(Some(prepared))
}

fn top(options: &Effective) -> Option<usize> {
    options
        .top
        .value
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
}

fn warn_if_unmeasured(
    baseline: Option<&PreparedBaseline>,
    enabled: bool,
    err: &mut dyn Write,
) -> Result<()> {
    if enabled && baseline.is_some_and(|b| !b.as_baseline().entries.is_empty() && !b.has_signals())
    {
        warn(
            err,
            "the baseline has no signals. Run crapts with signals enabled to regenerate it.",
        )?;
    }
    Ok(())
}

fn color_enabled(
    stdout: bool,
    terminal: bool,
    no: Option<&OsStr>,
    force: Option<&OsStr>,
) -> bool {
    let disabled = no.is_some_and(|v| !v.is_empty());
    let forced = force.is_some_and(|v| !v.is_empty() && v != "0");
    stdout && !disabled && (terminal || forced)
}

fn source_links(
    url: Option<&str>,
    reference: Option<&str>,
) -> Option<SourceLinks> {
    let url = url.filter(|s| !s.is_empty())?;
    let reference = reference.filter(|s| !s.is_empty())?;
    Some(SourceLinks::new(url.to_owned(), reference.to_owned()))
}

fn coverage_path(options: &Effective) -> Result<Option<&Path>> {
    let path = options.coverage.value.as_deref();
    if path.is_none()
        && !(options.duplicates.enabled.origin == super::settings::Origin::Flag
            && options.format.value.carries_duplicates())
    {
        return Err(InputError::message("--coverage <file> is required"));
    }
    Ok(path)
}

fn requested_duplicates<'a>(
    options: &'a Effective,
    err: &mut dyn Write,
) -> Result<Option<&'a DuplicateSettings>> {
    if !options.duplicates.enabled.value {
        return Ok(None);
    }
    if options.format.value.carries_duplicates() {
        return Ok(Some(&options.duplicates));
    }
    warn(
        err,
        "--duplicates has no effect with this format; use --format human, json, markdown or pr-comment",
    )?;
    Ok(None)
}

fn coverage_notices(
    unit: CoverageUnit,
    policy: &str,
    err: &mut dyn Write,
) -> Result<Vec<String>> {
    if unit != CoverageUnit::Unmeasured {
        return Ok(Vec::new());
    }
    let notice = format!("No coverage supplied. Scores use the {policy} missing policy.");
    warn(err, &notice)?;
    Ok(vec![notice])
}

fn prepare_history(
    baseline: Option<CraptsBaseline>,
    scope: &ScoringScope<'_>,
    options: &Effective,
    scan: Option<&mut Scan>,
    err: &mut dyn Write,
) -> Result<Option<PreparedBaseline>> {
    let prepared = prepare(baseline, scope, &options.allow_set)?;
    if let (Some(scan), Some(baseline)) = (scan, &prepared) {
        if let Some((groups, families)) = baseline.duplicate_record() {
            scan.comparison = Some(cargo_crap_core::duplicates::novelty::compare_crapts(
                &scan.groups,
                &scan.context.families,
                groups,
                families,
            ));
        } else if !scan.groups.is_empty() {
            warn(
                err,
                "the baseline has no duplicate record, so the new duplicates cannot be told from the old. Record the baseline with --duplicates to tell them apart.",
            )?;
        }
    }
    warn_if_unmeasured(prepared.as_ref(), options.signals.settings.enabled, err)?;
    Ok(prepared)
}

pub(super) fn score(
    cwd: &Path,
    worktree: Worktree,
    options: &Effective,
    sink: StdoutSink,
    stdout: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<ExitCode> {
    let coverage = coverage_path(options)?;
    let discovery = discover_probed(
        &options.paths.value,
        &options.discovery(cwd),
        cwd.to_owned(),
        worktree,
    )?;
    let (coverage, baseline) = read_inputs(cwd, options, coverage, &discovery, err)?;
    let duplicates = requested_duplicates(options, err)?;
    let mut selection = options
        .base
        .value
        .as_deref()
        .map(|rev| select(&discovery.scope, cwd, rev, capture_for(duplicates)))
        .transpose()?;
    let Measurement {
        files,
        result,
        mut scan,
        sources,
    } = measure(
        cwd,
        options.missing.value,
        duplicates,
        &coverage,
        &discovery,
        selection.as_mut(),
        err,
    )?;
    let notices = coverage_notices(result.unit, options.missing.value.label(), err)?;
    let scope = ScoringScope::new(&discovery.scope);
    let prepared = prepare_history(baseline, &scope, options, scan.as_mut(), err)?;
    super::triage::judge(
        scan.as_mut(),
        &options.duplicates.triage,
        &files,
        &sources,
        discovery.scope.cache_boundary(),
        err,
    )?;
    drop(sources);
    let links = source_links(
        options.repo_url.value.as_deref(),
        options.commit_ref.value.as_deref(),
    );
    let presentation = Presentation {
        top: top(options),
        min: options.min.value,
        fail_changed: options.fail_changed.value,
        fail_changed_over: options.fail_changed_over.value,
        summary: options.summary.value,
        links: links.as_ref(),
        repo_prefix: Some(discovery.scope.repo_prefix()),
    };
    let entries: Vec<CrapEntry> = result.rows.into_iter().map(|row| row.entry).collect();
    let section = selection
        .map(|selection| changed_section(&selection, &files, &entries, options, presentation))
        .transpose()?;
    drop(files);
    let output = options.output.value.as_deref();
    let to_stdout = output.is_none();
    let render = Render {
        options,
        cwd,
        links: links.as_ref(),
        repo_prefix: discovery.scope.repo_prefix(),
        width: if to_stdout {
            sink.width
        } else {
            report::output_width(false)
        },
        color: color_enabled(
            to_stdout,
            sink.terminal,
            std::env::var_os("NO_COLOR").as_deref(),
            std::env::var_os("FORCE_COLOR").as_deref(),
        ),
        notices: &notices,
        scan: scan.as_ref(),
        unit: result.unit.into(),
        scope: &scope,
        prepared: prepared.as_ref(),
        destination: output.unwrap_or(Path::new("stdout")),
    };
    render.finish(entries, result.diagnostics, section.as_ref(), stdout, err)
}

/// GitHub posts a comment body of at most this many UTF-16 code units.
const COMMENT_LIMIT: usize = 65_536;

/// One run's report, which can be rendered more than once from the same
/// inputs while a PR comment is fitted to [`COMMENT_LIMIT`].
struct Render<'a> {
    notices: &'a [String],
    scan: Option<&'a Scan>,
    options: &'a Effective,
    cwd: &'a Path,
    links: Option<&'a SourceLinks>,
    repo_prefix: &'a Path,
    width: Option<usize>,
    color: bool,
    unit: CoverageKind,
    scope: &'a dyn Scope,
    prepared: Option<&'a PreparedBaseline>,
    destination: &'a Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Complete,
    CoreSummarized,
    DuplicateRows(usize),
    ChangedRows(usize),
}

impl Render<'_> {
    fn finish(
        &self,
        entries: Vec<CrapEntry>,
        diagnostics: ScopeDiagnostics,
        section: Option<&ChangedSection>,
        stdout: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<ExitCode> {
        let (body, verdict) = self.fitted(entries, diagnostics, section)?;
        write_destination(
            self.cwd,
            self.options.output.value.as_deref(),
            stdout,
            &body,
        )?;
        machine_notice(err, self.options.format.value, self.prepared)?;
        Ok(verdict.exit_code())
    }

    fn analysis(
        &self,
        entries: Vec<CrapEntry>,
        diagnostics: ScopeDiagnostics,
    ) -> Analysis<'_> {
        Analysis {
            entries,
            diagnostics: Some(diagnostics),
            scope: self.scope,
            coverage_kind: Some(self.unit),
            notices: self.notices,
        }
    }

    fn settings(&self) -> Settings<'_> {
        let options = self.options;
        Settings {
            allow: &options.allow_set,
            min: options.min.value,
            top: top(options),
            sort: options.sort.value,
            threshold: options.threshold.value,
            epsilon: options.epsilon.value,
            signals: &options.signals.settings,
            fail_above: options.fail_above.value,
            fail_regression: options.fail_regression.value,
            format: options.format.value,
            summary: options.summary.value,
            show_unchanged: options.show_unchanged.value,
            uncovered_hints: options.uncovered_hints.value,
            width: self.width,
            links: self.links,
            pr_comment_marker: Some(&options.comment_marker.value),
            repo_prefix: Some(self.repo_prefix),
            cwd: self.cwd,
            workspace_root: None,
            fail_sections: options.fail_changed.value,
        }
    }

    fn fitted(
        &self,
        entries: Vec<CrapEntry>,
        diagnostics: ScopeDiagnostics,
        section: Option<&ChangedSection>,
    ) -> Result<(Vec<u8>, GateOutcome)> {
        let summary = self.options.summary.value;
        let comment = self.options.format.value == Format::PrComment;
        let full: Vec<&dyn Section> = section.iter().map(|s| *s as &dyn Section).collect();
        let settings = self.settings();
        let analysis = self.analysis(entries, diagnostics);
        let report = PreparedReport::new(&TOOL, &settings, analysis, self.prepared, &full)
            .map_err(|e| InputError::at(self.destination, format!("{e:#}")))?;
        let extras = self.scan.map_or_else(RenderExtras::default, Scan::extras);
        let once = |core_summary, changed_limit, duplicate_row_limit| {
            let mut body = Vec::new();
            let layout = RenderExtras {
                duplicate_row_limit,
                ..extras
            };
            let verdict = report::with_color(self.color, || {
                report.write(core_summary, changed_limit, &layout, &mut body)
            })
            .map_err(|e| InputError::at(self.destination, format!("{e:#}")))?;
            Ok::<_, InputError>((body, verdict))
        };
        if !comment {
            return once(summary, None, None);
        }
        let changed = section.map_or(0, ChangedSection::shown_rows);
        let duplicates = self.scan.map_or(0, |s| {
            s.comparison
                .as_ref()
                .map_or(s.groups.len(), |c| c.reported().count())
        });
        fit(
            summary,
            duplicates,
            changed,
            |(body, _): &(Vec<u8>, GateOutcome)| fits(body),
            |step| {
                let (mut body, verdict) = match step {
                    Step::Complete => once(summary, None, None),
                    Step::CoreSummarized => once(true, None, None),
                    Step::DuplicateRows(n) => once(true, None, Some(n)),
                    Step::ChangedRows(n) => once(true, Some(n), Some(0)),
                }?;
                if summary && section.is_some() {
                    body = summary_after_marker(body, &self.options.comment_marker.value);
                }
                Ok((body, verdict))
            },
        )?
        .ok_or_else(too_long)
    }
}

/// The core separates the marker from a lead section by a blank line, but
/// the one-line changed summary belongs on the line after the marker.
fn summary_after_marker(
    mut body: Vec<u8>,
    marker: &str,
) -> Vec<u8> {
    if body.starts_with(format!("{marker}\n\n").as_bytes()) {
        body.remove(marker.len());
    }
    body
}

fn too_long() -> InputError {
    InputError::message(format!(
        "the PR comment needs more than {COMMENT_LIMIT} UTF-16 code units, GitHub's limit, \
         even with the smallest summary and no duplicate or changed rows"
    ))
}

fn fit_steps(
    summary: bool,
    duplicates: usize,
    changed: usize,
) -> impl Iterator<Item = Step> {
    let changed = if summary {
        0
    } else {
        changed.min(PR_COMMENT_ROWS)
    };
    std::iter::once(Step::Complete)
        .chain((!summary).then_some(Step::CoreSummarized))
        .chain(
            (0..duplicates.min(PR_COMMENT_ROWS))
                .rev()
                .map(Step::DuplicateRows),
        )
        .chain((0..changed).rev().map(Step::ChangedRows))
}

fn fit<T, E>(
    summary: bool,
    duplicates: usize,
    changed: usize,
    fits: impl Fn(&T) -> bool,
    mut render: impl FnMut(Step) -> Result<T, E>,
) -> Result<Option<T>, E> {
    for step in fit_steps(summary, duplicates, changed) {
        let body = render(step)?;
        if fits(&body) {
            return Ok(Some(body));
        }
    }
    Ok(None)
}

fn fits(body: &[u8]) -> bool {
    utf16_len(&String::from_utf8_lossy(body)) <= COMMENT_LIMIT
}

/// The report is rendered in memory first, so a failure before this point
/// leaves `--output` as it was.
fn write_destination(
    cwd: &Path,
    output: Option<&Path>,
    stdout: &mut dyn Write,
    rendered: &[u8],
) -> Result<()> {
    match output {
        Some(path) => {
            let mut file = BufWriter::new(
                fs::File::create(cwd.join(path)).map_err(|e| InputError::at(path, e))?,
            );
            file.write_all(rendered)
                .and_then(|()| file.flush())
                .map_err(|e| InputError::at(path, e))
        },
        None => stdout
            .write_all(rendered)
            .and_then(|()| stdout.flush())
            .map_err(|e| InputError::at(Path::new("stdout"), e)),
    }
}

/// Text formats render the notice in the report body, so only formats
/// whose stdout must stay machine-readable repeat it on stderr.
fn machine_notice(
    err: &mut dyn Write,
    format: Format,
    prepared: Option<&PreparedBaseline>,
) -> Result<()> {
    let Some(notice) = prepared.and_then(PreparedBaseline::notice) else {
        return Ok(());
    };
    match format {
        Format::Json | Format::GitHub | Format::Shields => {
            writeln!(err, "{notice}").map_err(|e| InputError::at(Path::new("stderr"), e))
        },
        Format::Human | Format::Markdown | Format::PrComment | Format::Sarif => Ok(()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn size(step: Step) -> usize {
        match step {
            Step::Complete => 100,
            Step::CoreSummarized => 60,
            Step::DuplicateRows(_) => unreachable!("no duplicate rows in this fixture"),
            Step::ChangedRows(rows) => 30 + 10 * rows,
        }
    }

    fn fitted_at(
        budget: usize,
        rows: usize,
    ) -> (Option<usize>, Vec<Step>) {
        let mut tried = Vec::new();
        let body = fit(
            false,
            0,
            rows,
            |size: &usize| *size <= budget,
            |step| {
                tried.push(step);
                Ok::<_, ()>(size(step))
            },
        )
        .unwrap();
        (body, tried)
    }

    #[test]
    fn a_comment_is_fitted_by_summarizing_the_core_then_dropping_changed_rows() {
        use Step::{ChangedRows, Complete, CoreSummarized};
        assert_eq!(fitted_at(100, 3), (Some(100), vec![Complete]));
        assert_eq!(fitted_at(99, 3).0, Some(60));
        assert_eq!(
            fitted_at(59, 3),
            (Some(50), vec![Complete, CoreSummarized, ChangedRows(2)])
        );
        assert_eq!(fitted_at(45, 3).0, Some(40));
        assert_eq!(fitted_at(30, 3).0, Some(30));
        assert_eq!(
            fitted_at(29, 3),
            (
                None,
                vec![
                    Complete,
                    CoreSummarized,
                    ChangedRows(2),
                    ChangedRows(1),
                    ChangedRows(0)
                ]
            )
        );
        assert_eq!(fitted_at(29, 0).0, None);
    }

    #[test]
    fn explicit_summary_only_reduces_duplicates_and_both_sections_start_at_the_comment_cap() {
        let attempts = |summary, duplicates, changed| {
            let mut tried = Vec::new();
            let _ = fit(
                summary,
                duplicates,
                changed,
                |()| false,
                |step| {
                    tried.push(step);
                    Ok::<_, ()>(())
                },
            )
            .unwrap();
            tried
        };
        let mut expected = vec![Step::Complete];
        expected.extend((0..25).rev().map(Step::DuplicateRows));
        assert_eq!(attempts(true, 80, 90), expected);
        assert_eq!(attempts(true, 0, 90), vec![Step::Complete]);
        let mut expected = vec![
            Step::Complete,
            Step::CoreSummarized,
            Step::DuplicateRows(1),
            Step::DuplicateRows(0),
        ];
        expected.extend((0..25).rev().map(Step::ChangedRows));
        assert_eq!(attempts(false, 2, 90), expected);
    }

    #[test]
    fn only_a_blank_line_directly_after_the_marker_is_dropped() {
        let marker = "<!-- m -->";
        let fixed = |body: &str| {
            String::from_utf8(summary_after_marker(body.as_bytes().to_vec(), marker)).unwrap()
        };
        assert_eq!(fixed("<!-- m -->\n\nChanged\n"), "<!-- m -->\nChanged\n");
        assert_eq!(fixed("<!-- m -->\nChanged\n"), "<!-- m -->\nChanged\n");
        assert_eq!(fixed("x<!-- m -->\n\n"), "x<!-- m -->\n\n");
    }

    #[test]
    fn the_tool_owns_its_package_version_schemas_and_gate_population() {
        assert_eq!(TOOL.name, "crapts");
        assert_eq!(TOOL.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            TOOL.schemas.report,
            "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/report-v1.json"
        );
        assert_eq!(
            TOOL.schemas.delta,
            "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/delta-v1.json"
        );
        assert_eq!(TOOL.baseline_hint, "crapts --format json");
        assert_eq!(TOOL.comment_marker, "<!-- crapts-report -->");
        assert_eq!(
            TOOL.info_uri,
            "https://github.com/minikin/cargo-crap/tree/main/crates/crapts"
        );
        assert_eq!(TOOL.policy.envelope, EnvelopeKind::CraptsV1);
        assert_eq!(TOOL.policy.pairing, PairPolicy::FileFunction);
        assert_eq!(TOOL.policy.fail_above_counts, Population::All);
        assert_eq!(TOOL.policy.tie_order, TieOrder::FileFunctionLine);
        assert_eq!(
            TOOL.policy.signal_detail_hint,
            Some("use --format json --all-rows for the reasons")
        );
        assert_eq!(
            TOOL.policy.summary_formats,
            &[Format::Human, Format::Markdown, Format::PrComment]
        );
    }

    #[test]
    fn the_core_scope_uses_discovery_for_selected_and_historical_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f.ts"), "").unwrap();
        let found = crate::discover(&[], &crate::DiscoveryOptions::new(d.path())).unwrap();
        for kept in ["f.ts", "removed.ts"] {
            assert!(Scope::keeps(
                &ScoringScope::new(&found.scope),
                Path::new(kept)
            ));
        }
        for rejected in ["dist/now.ts", "readme.md"] {
            assert!(!Scope::keeps(
                &ScoringScope::new(&found.scope),
                Path::new(rejected)
            ));
        }
    }

    #[test]
    fn a_changed_head_uses_the_strict_snapshot_when_the_worktree_moves_on() {
        let temp = tempfile::tempdir().unwrap();
        let file = Path::new("changed.ts");
        let strict = HeadAnalysis::read(
            file,
            b"function f() { debugger }".to_vec(),
            Mode::Strict(crate::Side::Head),
            Capture::Excerpts,
        )
        .unwrap();
        let mut heads = HashMap::from([(file.to_path_buf(), strict)]);
        fs::write(temp.path().join(file), "function replacement() {}").unwrap();
        let file = file.to_path_buf();
        let mut warnings = Vec::new();
        let [(_, cached)] = analyze_heads(
            temp.path(),
            vec![&file],
            &mut heads,
            Capture::Excerpts,
            4,
            &mut warnings,
        )
        .unwrap()
        .try_into()
        .unwrap();
        assert_eq!(cached.prints[0].location.name, "f");
        assert_eq!(cached.file.rows[0].name, "f");
        assert_eq!(cached.file.rows[0].measured.signals.stubs, 1);
        assert_eq!(
            cached.source.as_deref(),
            Some(&b"function f() { debugger }"[..])
        );
        let [(_, ordinary)] = analyze_heads(
            temp.path(),
            vec![&file],
            &mut heads,
            Capture::Scores,
            4,
            &mut warnings,
        )
        .unwrap()
        .try_into()
        .unwrap();
        assert_eq!(ordinary.prints, []);
        assert!(ordinary.source.is_none());
        assert_eq!(ordinary.file.rows[0].name, "replacement");
        assert_eq!(ordinary.file.rows[0].measured.signals.stubs, 0);
        assert_eq!(warnings, b"");
    }

    type Run = (
        std::result::Result<Vec<(PathBuf, Vec<String>)>, String>,
        String,
    );

    fn heads_on(
        cwd: &Path,
        files: &[PathBuf],
        workers: usize,
    ) -> Run {
        let mut err = Vec::new();
        // A strict analysis stands in for f06.ts. Its warning was never
        // written for a strict head, and the disk copy is not read.
        let strict = HeadAnalysis::read(
            Path::new("f06.ts"),
            b"const x; function strict6() { if (x) go() }".to_vec(),
            Mode::Ordinary,
            Capture::Scores,
        )
        .unwrap();
        assert_eq!(strict.file.warnings.len(), 1);
        let mut strict = HashMap::from([(PathBuf::from("f06.ts"), strict)]);
        let heads = analyze_heads(
            cwd,
            files.iter().collect(),
            &mut strict,
            Capture::Scores,
            workers,
            &mut err,
        );
        let heads = heads
            .map(|heads| {
                heads
                    .into_iter()
                    .map(|(file, head)| {
                        let names = head.file.rows.into_iter().map(|row| row.name);
                        (file.clone(), names.collect())
                    })
                    .collect()
            })
            .map_err(|e| e.to_string());
        (heads, String::from_utf8(err).unwrap())
    }

    #[test]
    fn heads_keep_file_order_warnings_and_the_first_error_at_any_worker_count() {
        let temp = tempfile::tempdir().unwrap();
        let recoverable = |i| format!("const x; function kept{i}() {{ if (x) go() }}\n");
        let files: Vec<PathBuf> = (0..24)
            .map(|i| {
                let file = PathBuf::from(format!("f{i:02}.ts"));
                let bytes = match i {
                    3 | 9 | 15 | 21 => recoverable(i).into_bytes(),
                    // The earlier failure is the larger file, so the later
                    // one is usually known first.
                    12 => [&b"let a = 1;\n".repeat(100_000)[..], b"\xff"].concat(),
                    18 => b"\xff".to_vec(),
                    _ => format!("function f{i}() {{ return {i} }}").into_bytes(),
                };
                fs::write(temp.path().join(&file), bytes).unwrap();
                file
            })
            .collect();

        let (heads, warnings) = heads_on(temp.path(), &files, 1);
        assert_eq!(heads.unwrap_err(), "f12.ts: invalid UTF-8 at byte 1100000");
        let lines: Vec<_> = warnings.lines().collect();
        assert_eq!(lines.len(), 2, "{warnings}");
        assert!(lines[0].starts_with("warning: f03.ts: "), "{warnings}");
        assert!(lines[1].starts_with("warning: f09.ts: "), "{warnings}");
        for workers in [2, 4, 8, 32] {
            assert_eq!(
                heads_on(temp.path(), &files, workers),
                heads_on(temp.path(), &files, 1),
                "{workers} workers"
            );
        }

        let clean: Vec<_> = files
            .iter()
            .filter(|file| !["f12.ts", "f18.ts"].contains(&file.to_str().unwrap()))
            .cloned()
            .collect();
        let (heads, warnings) = heads_on(temp.path(), &clean, 1);
        let heads = heads.unwrap();
        assert_eq!(
            heads.iter().map(|(file, _)| file).collect::<Vec<_>>(),
            clean.iter().collect::<Vec<_>>()
        );
        assert_eq!(heads[0].1, ["f0"]);
        assert_eq!(heads[3].1, ["kept3"]);
        assert_eq!(heads[6].1, ["strict6"]);
        let warned: Vec<_> = warnings
            .lines()
            .map(|line| &line["warning: ".len().."warning: f00.ts".len()])
            .collect();
        assert_eq!(warned, ["f03.ts", "f09.ts", "f15.ts", "f21.ts"]);
        for workers in [2, 4, 8, 32] {
            assert_eq!(
                heads_on(temp.path(), &clean, workers),
                (Ok(heads.clone()), warnings.clone()),
                "{workers} workers"
            );
        }
    }

    fn cli_on(
        cwd: &Path,
        workers: usize,
    ) -> (ExitCode, Vec<u8>, Vec<u8>) {
        let args = ["--coverage", "hits.info", "--format", "json"].map(std::ffi::OsString::from);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = pool::with_workers(workers, || {
            super::super::run(cwd, &args, &mut out, &mut err)
        });
        (code, out, err)
    }

    #[test]
    fn a_run_on_many_workers_writes_what_a_run_on_one_writes() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("src")).unwrap();
        let mut lcov = Vec::new();
        for i in 0..30 {
            let file = format!("src/m{i:02}.ts");
            let source = if i % 7 == 3 {
                format!("const x; function kept{i}() {{ if (x) go() }}\n")
            } else {
                format!(
                    "export function f{i}(a: number) {{\n  if (a > {i}) return 1\n  return 0\n}}\n"
                )
            };
            fs::write(temp.path().join(&file), source).unwrap();
            lcov.push(format!(
                "SF:{file}\nDA:1,1\nDA:2,{}\nDA:3,1\nend_of_record\n",
                i % 2
            ));
        }
        fs::write(temp.path().join("hits.info"), lcov.concat()).unwrap();
        let serial = cli_on(temp.path(), 1);
        assert_eq!(serial.0, ExitCode::SUCCESS);
        assert_eq!(
            String::from_utf8_lossy(&serial.2)
                .matches("warning: src/m")
                .count(),
            4
        );
        for workers in [4, 8] {
            assert!(cli_on(temp.path(), workers) == serial, "{workers} workers");
        }

        fs::write(temp.path().join("src/m12.ts"), b"\xff").unwrap();
        fs::write(temp.path().join("src/m20.ts"), b"\xff").unwrap();
        let serial = cli_on(temp.path(), 1);
        assert_eq!(serial.0, ExitCode::from(2));
        assert_eq!(serial.1, b"");
        let err = String::from_utf8(serial.2.clone()).unwrap();
        assert!(
            err.contains("src/m03.ts") && err.contains("src/m10.ts"),
            "{err}"
        );
        assert!(
            err.ends_with("src/m12.ts: invalid UTF-8 at byte 0\n"),
            "{err}"
        );
        assert!(!err.contains("src/m17.ts"), "{err}");
        for workers in [4, 8] {
            assert!(cli_on(temp.path(), workers) == serial, "{workers} workers");
        }
    }

    #[test]
    fn scoring_and_detection_alone_do_not_keep_source_buffers() {
        assert_eq!(capture(None), Capture::Scores);
        assert_eq!(capture(Some(false)), Capture::Prints);
        let expected = if cfg!(feature = "triage") {
            Capture::Excerpts
        } else {
            Capture::Prints
        };
        assert_eq!(capture(Some(true)), expected);
    }

    #[test]
    fn the_measured_unit_is_preserved_even_without_rows() {
        for (unit, kind) in [
            (CoverageUnit::Unmeasured, CoverageKind::Unmeasured),
            (CoverageUnit::Lines, CoverageKind::Lines),
            (CoverageUnit::Statements, CoverageKind::Statements),
        ] {
            assert_eq!(CoverageKind::from(unit), kind);
        }
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;
    #[test]
    fn explicit_colour_uses_the_stdout_sink_and_honours_no_color_first() {
        for (stdout, terminal, no, force, expected) in [
            (true, true, None, None, true),
            (true, false, None, None, false),
            (true, false, None, Some("1"), true),
            (true, false, None, Some("0"), false),
            (true, true, None, Some("0"), true),
            (true, true, Some("1"), Some("1"), false),
            (false, true, None, Some("1"), false),
            (false, false, None, None, false),
            (true, true, Some(""), None, true),
            (true, false, None, Some(""), false),
        ] {
            assert_eq!(
                color_enabled(stdout, terminal, no.map(OsStr::new), force.map(OsStr::new)),
                expected
            );
        }
    }

    #[test]
    fn only_complete_link_pairs_enable_markdown_links() {
        for (url, reference, expected) in [
            (None, None, false),
            (Some("https://example.test/r"), None, false),
            (Some(""), Some("abc"), false),
            (Some("url"), Some(""), false),
            (None, Some("abc"), false),
            (Some("https://example.test/r"), Some("abc"), true),
        ] {
            assert_eq!(source_links(url, reference).is_some(), expected);
        }
    }
    proptest::proptest! {
        #[test]
        fn a_marker_occupies_exactly_one_nonempty_line(value in ".{0,32}", suffix in ".{0,16}") {
            let expected = !value.is_empty() && !value.contains(['\r', '\n']);
            proptest::prop_assert_eq!(super::super::marker(&value).is_ok(), expected);
            for separator in ['\r', '\n'] {
                let invalid = format!("{value}{separator}{suffix}");
                proptest::prop_assert!(super::super::marker(&invalid).is_err());
            }
        }
    }
}

#[cfg(test)]
mod test_support {
    use super::*;
    use serde_json::{Value, json};

    pub(super) fn baseline_doc(
        kind: &str,
        rows: &[(&str, &str)],
    ) -> Value {
        let entries = rows
            .iter()
            .map(|(file, function)| {
                json!({"file": file, "function": function, "line": 1, "cyclomatic": 1, "coverage": 100.0, "crap": 1.0})
            })
            .collect::<Vec<_>>();
        json!({
            "$schema": TOOL.schemas.report,
            "version": TOOL.version,
            "name_scheme": 1,
            "coverage_kind": kind,
            "threshold": 10.0,
            "selection": null,
            "notices": [],
            "summary": {"total": rows.len(), "crappy": 0, "regressed": null, "improved": null, "new": null, "moved": null, "unchanged": null, "removed": null, "changed_failures": null},
            "entries": entries,
            "diagnostics": {"analyzed_files": 1, "coverage_files": 1, "matched_files": 1, "source_only": {"count": 0, "examples": []}, "coverage_only": {"count": 0, "examples": []}},
        })
    }

    pub(super) fn survivors(
        cwd: &Path,
        scope: &DiscoveryScope,
        allow: &AllowSet,
        rows: &[(&str, &str)],
    ) -> Result<Vec<(String, String)>> {
        let path = cwd.join("base.json");
        fs::write(&path, baseline_doc("lines", rows).to_string()).unwrap();
        let raw = load_crapts_baseline(&path, &TOOL, CoverageKind::Lines).unwrap();
        let prepared = prepare(Some(raw), &ScoringScope::new(scope), allow)?.unwrap();
        Ok(prepared
            .as_baseline()
            .entries
            .iter()
            .map(|e| (e.file.display().to_string(), e.function.clone()))
            .collect())
    }
}

#[cfg(test)]
mod baseline_tests {
    use super::test_support::{baseline_doc, survivors};
    use super::*;
    use serde_json::Value;
    use std::ffi::OsString;

    const SOURCE: &str = "export function hot(a: boolean) {\n  if (a) return 1\n  return 0\n}\n";

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/app.ts"), SOURCE).unwrap();
        fs::write(
            dir.path().join("hits.info"),
            "SF:src/app.ts\nDA:1,1\nDA:2,1\nDA:3,0\nDA:4,1\nend_of_record\n",
        )
        .unwrap();
        dir
    }

    fn invoke(
        cwd: &Path,
        args: &[&str],
    ) -> (ExitCode, String, String) {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = super::super::run(cwd, &args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn refused(
        cwd: &Path,
        args: &[&str],
    ) -> String {
        let mut args = args.to_vec();
        args.extend(["--output", "fresh.json"]);
        let (code, out, err) = invoke(cwd, &args);
        assert_eq!(code, ExitCode::from(2), "{err}");
        assert_eq!(out, "");
        assert!(!cwd.join("fresh.json").exists(), "{err}");
        err
    }

    #[test]
    fn an_inadmissible_baseline_is_refused_before_the_output_is_opened() {
        let d = tree();
        fs::write(d.path().join("broken.json"), "{").unwrap();
        fs::write(
            d.path().join("kind.json"),
            baseline_doc("statements", &[("src/app.ts", "hot")]).to_string(),
        )
        .unwrap();
        for (path, details) in [
            ("absent.json", &["absent.json"][..]),
            ("broken.json", &["broken.json", "crapts --format json"][..]),
            (
                "kind.json",
                &["kind.json", "coverage_kind", "statements", "lines"][..],
            ),
        ] {
            let err = refused(d.path(), &["--coverage", "hits.info", "--baseline", path]);
            for detail in details {
                assert!(err.contains(detail), "{path}: {err}");
            }
            assert!(err.starts_with("error: ") && err.ends_with('\n'), "{err}");
            assert_eq!(err.lines().count(), 1, "{err}");
        }
    }

    #[test]
    fn baseline_admission_follows_coverage_and_precedes_source_analysis() {
        let d = tree();
        fs::write(d.path().join("broken.json"), "{").unwrap();
        fs::write(
            d.path().join("src/warn.ts"),
            "const x; let [a]; function kept() { if (x) go() }",
        )
        .unwrap();
        let err = refused(
            d.path(),
            &["--coverage", "bad.info", "--baseline", "broken.json"],
        );
        assert!(
            err.contains("bad.info") && !err.contains("broken.json"),
            "{err}"
        );
        let err = refused(
            d.path(),
            &[
                "src/warn.ts",
                "--coverage",
                "hits.info",
                "--baseline",
                "broken.json",
            ],
        );
        assert!(
            err.contains("broken.json") && !err.contains("warning: "),
            "{err}"
        );
        let (_, _, warned) = invoke(d.path(), &["src/warn.ts", "--coverage", "hits.info"]);
        assert!(warned.contains("warning: "), "{warned}");
    }

    #[test]
    fn an_admitted_baseline_reaches_the_delta_renderer() {
        let d = tree();
        fs::write(
            d.path().join("base.json"),
            baseline_doc("lines", &[("src/app.ts", "hot")]).to_string(),
        )
        .unwrap();
        let (code, out, err) = invoke(
            d.path(),
            &[
                "--coverage",
                "hits.info",
                "--baseline",
                "base.json",
                "--format",
                "json",
                "--fail-regression",
            ],
        );
        assert_eq!((code, err.as_str()), (ExitCode::from(1), ""));
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["entries"][0]["status"], "regressed");
    }

    fn prepared(
        cwd: &Path,
        rows: &[(&str, &str)],
        allow: &[&str],
    ) -> Result<Vec<(String, String)>> {
        let found = crate::discover(&[], &crate::DiscoveryOptions::new(cwd)).unwrap();
        let bases = allow.iter().map(|p| (*p, cwd)).collect::<Vec<_>>();
        let allow = AllowSet::compile_with_bases(cwd, &bases).unwrap();
        survivors(cwd, &found.scope, &allow, rows)
    }

    #[test]
    fn baseline_rows_outside_the_scope_or_allowed_are_dropped_before_pairing() {
        let d = tree();
        let kept = prepared(
            d.path(),
            &[
                ("src/app.ts", "gone"),
                ("src/deleted.ts", "old"),
                ("src/app.test.ts", "case"),
                ("dist/app.ts", "built"),
                ("src/secret.ts", "secret"),
                ("src/hidden.ts", "hidden"),
                ("readme.md", "doc"),
            ],
            &["secret", "src/hidden.ts"],
        )
        .unwrap();
        assert_eq!(
            kept,
            [
                ("src/app.ts".to_owned(), "gone".to_owned()),
                ("src/deleted.ts".to_owned(), "old".to_owned()),
            ]
        );
        let found = crate::discover(&[], &crate::DiscoveryOptions::new(d.path())).unwrap();
        let scope = ScoringScope::new(&found.scope);
        let none = AllowSet::compile_with_bases(d.path(), &[]).unwrap();
        assert!(prepare(None, &scope, &none).unwrap().is_none());
    }

    #[test]
    fn repeated_rows_from_a_failing_path_keep_the_single_row_error() {
        let d = tree();
        let long = format!("src/{}.ts", "a".repeat(300));
        let later = format!("src/{}.ts", "b".repeat(300));
        let error = |rows: &[(&str, &str)]| prepared(d.path(), rows, &[]).unwrap_err().to_string();
        let single = error(&[(&long, "lost"), (&later, "also")]);
        let repeated = error(&[
            (&long, "lost"),
            (&later, "also"),
            (&long, "again"),
            (&later, "too"),
        ]);
        assert_eq!(repeated, single);
    }

    #[test]
    fn a_failed_scope_lookup_is_an_input_error_not_a_removal() {
        let d = tree();
        let long = format!("src/{}.ts", "a".repeat(300));
        let later = format!("src/{}.ts", "b".repeat(300));
        let error = prepared(
            d.path(),
            &[("src/app.ts", "gone"), (&long, "lost"), (&later, "also")],
            &[],
        )
        .unwrap_err()
        .to_string();
        let normalized_error = error.replace('\\', "/");
        assert!(
            normalized_error.contains(&long) && !normalized_error.contains(&later),
            "{error}"
        );
        fs::write(
            d.path().join("base.json"),
            baseline_doc("lines", &[(&long, "lost")]).to_string(),
        )
        .unwrap();
        let err = refused(
            d.path(),
            &["--coverage", "hits.info", "--baseline", "base.json"],
        );
        assert!(err.replace('\\', "/").contains(&long), "{err}");
    }
}

#[cfg(test)]
mod worktree_scope_tests {
    use super::super::{config, parse};
    use super::test_support::survivors;
    use super::*;
    use std::ffi::OsString;

    /// Inherited variables that would send a fixture's `git` elsewhere,
    /// inject config or change how a repository is laid out or read.
    const GIT_ENVIRONMENT_OVERRIDES: [&str; 24] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_REFERENCE_BACKEND",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_ATTR_SOURCE",
        "GIT_DEFAULT_HASH",
        "GIT_DEFAULT_REF_FORMAT",
        "GIT_NAMESPACE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_INDEX_VERSION",
        "GIT_EXTERNAL_DIFF",
        "GIT_CEILING_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
    ];

    const ISOLATED: &str = "CRAPTS_SCOPE_TEST_ISOLATED";

    /// Makes `git` read no user, system, template or inherited config, no
    /// system or user attributes and no user excludes file. `scratch` must
    /// outlive the command and sit outside any scanned directory.
    fn isolate_git<'a>(
        command: &'a mut std::process::Command,
        scratch: &Path,
    ) -> &'a mut std::process::Command {
        let template = scratch.join("template");
        fs::create_dir_all(&template).unwrap();
        // Never created: Git reads a missing file as empty.
        let absent = scratch.join("absent");
        for name in GIT_ENVIRONMENT_OVERRIDES {
            command.env_remove(name);
        }
        command
            .env("GIT_CONFIG_GLOBAL", absent.join("config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TEMPLATE_DIR", template)
            .env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_0", "core.excludesFile")
            .env("GIT_CONFIG_VALUE_0", absent.join("ignore"))
            .env("GIT_CONFIG_KEY_1", "core.attributesFile")
            .env("GIT_CONFIG_VALUE_1", absent.join("attributes"))
            // A host's file-system monitor would add a round trip to every fixture command.
            .env("GIT_CONFIG_KEY_2", "core.fsmonitor")
            .env("GIT_CONFIG_VALUE_2", "false")
    }

    /// Discovery runs in this process and inherits its environment, so the
    /// test runs again in a child whose Git reads no user or system config:
    /// a global ignore of `*.ts` cannot hide a fixture source. True in that
    /// child.
    fn isolated(test: &str) -> bool {
        if std::env::var_os(ISOLATED).is_some() {
            return true;
        }
        let scratch = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        let output = isolate_git(&mut child, scratch.path())
            .args([test, "--exact", "--test-threads=1"])
            .env(ISOLATED, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("running 1 test"), "{test}: {stdout}");
        assert!(
            output.status.success(),
            "{test}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    /// The scratch directory sits outside `path`, so discovery never sees it.
    fn git_init(path: &Path) {
        let scratch = tempfile::tempdir().unwrap();
        let status = isolate_git(&mut std::process::Command::new("git"), scratch.path())
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn surviving(
        cwd: &Path,
        args: &[&str],
        rows: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        let cwd = cwd.canonicalize().unwrap();
        let worktree = Worktree::probe(&cwd).unwrap();
        let loaded = config::load_at(&cwd, worktree.root.as_deref()).unwrap();
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        let options = Effective::resolve(&cwd, loaded, &parse(&args).unwrap()).unwrap();
        let discovery = discover_probed(
            &options.paths.value,
            &options.discovery(&cwd),
            cwd.clone(),
            worktree,
        )
        .unwrap();
        survivors(&cwd, &discovery.scope, &options.allow_set, rows).unwrap()
    }

    #[test]
    fn config_rules_use_the_config_directory_and_flag_rules_the_invocation_directory() {
        fn here() {}
        let test = std::any::type_name_of_val(&here)
            .strip_suffix("::here")
            .and_then(|path| path.split_once("::"))
            .unwrap()
            .1;
        if !isolated(test) {
            return;
        }
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        fs::write(
            repo.path().join(".crapts.toml"),
            "exclude = [\"pkg/src/gen/**\"]\nallow = [\"pkg/src/skip_path.ts\", \"secret\"]\n",
        )
        .unwrap();
        fs::write(repo.path().join(".gitignore"), "pkg/src/ignored.ts\n").unwrap();
        let pkg = repo.path().join("pkg");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(
            pkg.join("src/keep.ts"),
            "export function kept() { return 1 }\n",
        )
        .unwrap();
        let kept = surviving(
            &pkg,
            &[
                "src",
                "--exclude",
                "src/flagged/**",
                "--allow",
                "src/by_flag.ts",
            ],
            &[
                ("src/keep.ts", "gone"),
                ("other/outside.ts", "gone"),
                ("src/gen/old.ts", "oldGen"),
                ("src/skip_name.ts", "secret"),
                ("src/skip_path.ts", "hidden"),
                ("src/flagged/x.ts", "flagged"),
                ("src/by_flag.ts", "allowed"),
                ("src/ignored.ts", "ignored"),
                ("src/app.test.ts", "case"),
            ],
        );
        assert_eq!(kept, [("src/keep.ts".to_owned(), "gone".to_owned())]);
    }
}
