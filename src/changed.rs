//! The functions a branch touches (spec 63): the working tree is compared
//! with the merge base of a revision and `HEAD`, and every analyzed function
//! whose own lines the diff touches is selected and judged.
//!
//! The gate reads only the head side. Its rule asks whether a touched
//! function scores above the threshold, not whether it got worse. The JSON
//! coverage plan (spec 64) also reads the base side, for its readers.

pub(crate) mod section;

pub use section::{ChangedSection, PR_COMMENT_ROWS, Presentation};

use crate::complexity::{FunctionComplexity, TestCode, analyze_source_with};
use crate::entry::CrapEntry;
use crate::filter::AllowSet;
use crate::score::Severity;
use anyhow::{Context, Result, bail};
use cargo_crap_core::git::{Change, CommitId, GitError, Hunk, Repo, Side};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The commits a run compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// The `--base` revision as supplied.
    pub rev: String,
    /// The commit `rev` names.
    pub commit: CommitId,
    /// The merge base of `commit` and `head`: what the working tree is
    /// compared with.
    pub merge_base: CommitId,
    /// The commit `HEAD` names.
    pub head: CommitId,
    /// Whether the working tree differs from `head`.
    pub dirty: bool,
}

/// Whether an edit falls inside lines `start..=end`, 1-indexed. A deletion
/// leaves no line behind, so it has to fall between two lines of the span.
fn touches(
    hunks: &[Hunk],
    start: usize,
    end: usize,
) -> bool {
    hunks.iter().any(|hunk| hunk_touches(hunk, start, end))
}

fn hunk_touches(
    hunk: &Hunk,
    start: usize,
    end: usize,
) -> bool {
    let first = hunk.head_start as usize;
    let count = hunk.head_count as usize;
    if count == 0 {
        // Git numbers a deletion by the head line before it.
        start <= first && first < end
    } else {
        first <= end && start < first + count
    }
}

/// The analyzed files the diff changed, and the Rust files it changed
/// outside the analysis.
#[derive(Clone, Debug)]
pub struct ChangedFiles {
    /// The commits compared.
    pub comparison: Comparison,
    /// The zero-context hunks of each file, keyed by the path the walk gave
    /// it. One hunk covers the whole of a new file.
    edits: HashMap<PathBuf, Vec<Hunk>>,
    /// Where each of those files was at the merge base, relative to the
    /// repository root. A new file has no entry.
    base_paths: HashMap<PathBuf, PathBuf>,
    /// Changed `.rs` files the walk did not cover, relative to the
    /// repository root with forward slashes, sorted.
    pub skipped: Vec<String>,
    /// Whether the head side holds test code. The base side follows it.
    test_code: TestCode,
}

/// A function the diff touches.
#[derive(Clone, Debug)]
pub struct Touched {
    /// Its position among the analyzed functions. Two functions can share a
    /// file, a name and a line, so nothing else identifies one.
    pub position: usize,
    pub function: FunctionComplexity,
}

impl Touched {
    /// Whether an allow pattern matches it.
    #[must_use]
    pub fn is_allowed(
        &self,
        allow: &AllowSet,
    ) -> bool {
        allow.is_match(&self.function.file, &self.function.name)
    }
}

impl ChangedFiles {
    /// The same files, for an analysis that left test code out or in.
    #[must_use]
    pub fn with_test_code(
        self,
        test_code: TestCode,
    ) -> Self {
        Self { test_code, ..self }
    }

    /// The functions the diff touches. Taken before scoring, which consumes
    /// the functions and keeps no end line.
    #[must_use]
    pub fn touched(
        &self,
        functions: &[FunctionComplexity],
    ) -> Vec<Touched> {
        functions
            .iter()
            .enumerate()
            .filter(|(_, function)| {
                self.edits
                    .get(&function.file)
                    .is_some_and(|hunks| touches(hunks, function.start_line, function.end_line))
            })
            .map(|(position, function)| Touched {
                position,
                function: function.clone(),
            })
            .collect()
    }
}

/// Compare the working tree that holds `dir` with the merge base of `rev`
/// and `HEAD`. `files` are the files the analysis walked and `failed` those
/// among them that did not parse.
///
/// # Errors
///
/// When Git cannot make the comparison, a merge is unresolved, or a changed
/// file is in `failed`: a gate must not pass on code it never read.
pub fn compare(
    dir: &Path,
    rev: &str,
    files: &[PathBuf],
    failed: &[PathBuf],
) -> Result<ChangedFiles> {
    let repo = Repo::open(dir).map_err(base_error)?;
    let comparison = resolve(&repo, rev)?;
    let changes = repo.changes(&comparison.merge_base).map_err(base_error)?;
    // Git spells a path below the repository root, the walk below its own.
    let walked: HashMap<PathBuf, &PathBuf> = files
        .iter()
        .filter_map(|file| Some((file.canonicalize().ok()?, file)))
        .collect();
    let mut blobs = repo.blobs();
    let mut edits = HashMap::new();
    let mut base_paths = HashMap::new();
    let mut skipped = Vec::new();
    for change in &changes {
        let Some(head) = rust_side(change) else {
            continue;
        };
        let Some(&file) = walked_file(&walked, &repo, head) else {
            skipped.push(slashed(&head.path));
            continue;
        };
        if failed.contains(file) {
            bail!(
                "--base: could not analyze {}, which the diff changes",
                slashed(&head.path)
            );
        }
        let hunks = blobs
            .hunks(&comparison.merge_base, change)
            .map_err(base_error)?;
        edits.insert(file.clone(), hunks);
        if let Some(old) = change.old.as_ref().filter(|side| side.mode.is_regular()) {
            base_paths.insert(file.clone(), old.path.clone());
        }
    }
    skipped.sort();
    Ok(ChangedFiles {
        comparison,
        edits,
        base_paths,
        skipped,
        test_code: TestCode::Skip,
    })
}

/// The complexity each touched function had at the merge base, by position.
/// A function is there only when its file and full name are unchanged and the
/// name occurs once on each side, so a match is never a guess. A base file
/// that does not parse matches nothing. `functions` are all the analyzed
/// functions of the head side.
///
/// # Errors
///
/// When Git cannot read a base file.
pub fn base_complexities(
    dir: &Path,
    files: &ChangedFiles,
    functions: &[FunctionComplexity],
    touched: &[Touched],
    try_weight: f64,
) -> Result<HashMap<usize, f64>> {
    let repo = Repo::open(dir).map_err(base_error)?;
    let mut blobs = repo.blobs();
    let mut by_file: HashMap<&Path, Vec<&Touched>> = HashMap::new();
    for one in touched {
        by_file.entry(&one.function.file).or_default().push(one);
    }
    let mut found = HashMap::new();
    for (file, touched) in by_file {
        let Some(old) = files.base_paths.get(file) else {
            continue;
        };
        let source = blobs
            .read(&files.comparison.merge_base, old)
            .map_err(base_error)?;
        let base = base_functions(file, source, try_weight, files.test_code);
        let base = only_by_name(&base);
        let head = only_by_name(functions.iter().filter(|function| function.file == file));
        found.extend(touched.iter().filter_map(|one| {
            let name = one.function.name.as_str();
            head.get(name)?.as_ref()?;
            Some((one.position, base.get(name)?.as_ref()?.cyclomatic))
        }));
    }
    Ok(found)
}

fn base_functions(
    file: &Path,
    source: Vec<u8>,
    try_weight: f64,
    test_code: TestCode,
) -> Vec<FunctionComplexity> {
    String::from_utf8(source)
        .ok()
        .and_then(|source| analyze_source_with(file, &source, try_weight, test_code).ok())
        .unwrap_or_default()
}

/// Each name's function, or `None` where several share the name.
fn only_by_name<'f>(
    functions: impl IntoIterator<Item = &'f FunctionComplexity>
) -> HashMap<&'f str, Option<&'f FunctionComplexity>> {
    let mut by_name = HashMap::new();
    for function in functions {
        by_name
            .entry(function.name.as_str())
            .and_modify(|only| *only = None)
            .or_insert(Some(function));
    }
    by_name
}

fn resolve(
    repo: &Repo,
    rev: &str,
) -> Result<Comparison> {
    let head = repo.head().map_err(base_error)?;
    let commit = repo.resolve_commit(rev).map_err(base_error)?;
    let merge_base = repo.merge_base(&commit, &head).map_err(base_error)?;
    let unmerged = repo.unmerged().map_err(base_error)?;
    if !unmerged.is_empty() {
        let names: Vec<String> = unmerged.iter().map(|path| slashed(path)).collect();
        bail!(
            "--base: unresolved merge in {}: resolve and stage the conflicts first",
            names.join(", ")
        );
    }
    Ok(Comparison {
        rev: rev.to_owned(),
        commit,
        merge_base: merge_base.commit,
        head,
        dirty: repo.is_dirty().map_err(base_error)?,
    })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "a `map_err` argument, which receives the error by value"
)]
fn base_error(error: GitError) -> anyhow::Error {
    match error {
        GitError::NotAWorktree { .. } => {
            anyhow::anyhow!("--base needs a Git worktree: {error}")
        },
        _ => anyhow::anyhow!("--base: {error}"),
    }
}

/// The head side of a change to a `.rs` path that still exists.
fn rust_side(change: &Change) -> Option<&Side> {
    change
        .new
        .as_ref()
        .filter(|side| side.path.extension().is_some_and(|ext| ext == "rs"))
}

/// The walked file `head` names. The walk follows no symbolic link, so only
/// a regular file can be one.
fn walked_file<'w, 'f>(
    walked: &'w HashMap<PathBuf, &'f PathBuf>,
    repo: &Repo,
    head: &Side,
) -> Option<&'w &'f PathBuf> {
    if !head.mode.is_regular() {
        return None;
    }
    walked.get(&repo.root().join(&head.path).canonicalize().ok()?)
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Whether a touched function scores above the threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    fn of(
        crap: f64,
        threshold: f64,
    ) -> Self {
        match Severity::classify(crap, threshold) {
            Severity::Clean => Self::Pass,
            Severity::Crappy => Self::Fail,
        }
    }
}

/// How many functions the diff touched and what became of them. Every
/// touched function is an entry, allowed or skipped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub touched: usize,
    /// Entries above the threshold.
    pub fail: usize,
    /// Left out by an allow pattern.
    pub allowed: usize,
    /// Left out by `--missing skip`.
    pub missing_skipped: usize,
}

/// A touched function with its score.
#[derive(Clone, Debug)]
pub struct Entry {
    pub row: CrapEntry,
    pub end_line: usize,
    pub verdict: Verdict,
}

/// The verdict on every touched function.
#[derive(Clone, Debug)]
pub struct Judged {
    /// In file, line and function order.
    pub entries: Vec<Entry>,
    pub counts: Counts,
    pub threshold: f64,
}

/// Judge each touched function by the row at its position: `rows` holds one
/// slot per analyzed function, empty where `--missing skip` dropped it.
#[must_use]
pub fn judge(
    touched: &[Touched],
    rows: &[Option<CrapEntry>],
    allow: &AllowSet,
    threshold: f64,
) -> Judged {
    let mut counts = Counts {
        touched: touched.len(),
        ..Counts::default()
    };
    let mut entries = Vec::new();
    for touched in touched {
        if touched.is_allowed(allow) {
            counts.allowed += 1;
            continue;
        }
        let Some(row) = &rows[touched.position] else {
            counts.missing_skipped += 1;
            continue;
        };
        let verdict = Verdict::of(row.crap, threshold);
        counts.fail += usize::from(verdict == Verdict::Fail);
        entries.push(Entry {
            row: row.clone(),
            end_line: touched.function.end_line,
            verdict,
        });
    }
    entries.sort_by(|a, b| {
        let key = |entry: &Entry| (entry.row.file.clone(), entry.row.line);
        key(a)
            .cmp(&key(b))
            .then_with(|| a.row.function.cmp(&b.row.function))
    });
    Judged {
        entries,
        counts,
        threshold,
    }
}

/// The directory whose repository a run compares: the workspace root, or
/// the analyzed path, or its directory when it is a file.
///
/// # Errors
///
/// When the path has no directory.
pub fn repository_dir(
    workspace_root: Option<&Path>,
    path: &Path,
) -> Result<PathBuf> {
    if let Some(root) = workspace_root {
        return Ok(root.to_path_buf());
    }
    if !path.is_file() {
        return Ok(path.to_path_buf());
    }
    let file = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    file.parent()
        .map(Path::to_path_buf)
        .with_context(|| format!("{} has no directory", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn hunk(
        head_start: u32,
        head_count: u32,
    ) -> Hunk {
        Hunk {
            base_start: 1,
            base_count: 1,
            head_start,
            head_count,
        }
    }

    fn function(
        file: &str,
        name: &str,
        lines: (usize, usize),
    ) -> FunctionComplexity {
        FunctionComplexity {
            file: file.into(),
            name: name.into(),
            start_line: lines.0,
            end_line: lines.1,
            cyclomatic: 1.0,
            signals: crate::signals::Signals::default(),
            spans: crate::signals::Spans::default(),
        }
    }

    fn row(
        function: &FunctionComplexity,
        crap: f64,
    ) -> CrapEntry {
        CrapEntry {
            file: function.file.clone(),
            function: function.name.clone(),
            line: function.start_line,
            cyclomatic: function.cyclomatic,
            coverage: None,
            crap,
            crate_name: None,
            signals: None,
            fingerprint: None,
            signal_spans: crate::signals::Spans::default(),
            uncovered: Vec::new(),
        }
    }

    #[test]
    fn a_hunk_touches_a_span_at_its_edges_and_not_beside_them() {
        // Lines 5 to 8.
        for (hunk, touches) in [
            (hunk(4, 1), false),
            (hunk(4, 2), true),
            (hunk(5, 1), true),
            (hunk(8, 1), true),
            (hunk(9, 1), false),
            (hunk(4, 0), false),
            (hunk(5, 0), true),
            (hunk(7, 0), true),
            (hunk(8, 0), false),
        ] {
            assert_eq!(hunk_touches(&hunk, 5, 8), touches, "{hunk:?}");
        }
    }

    #[test]
    fn functions_that_share_a_name_and_a_line_are_judged_by_position() {
        let functions = [
            function("a.rs", "same", (1, 1)),
            function("a.rs", "same", (1, 1)),
        ];
        let rows = [
            Some(row(&functions[0], 2.0)),
            Some(row(&functions[1], 40.0)),
        ];
        let allow = AllowSet::compile(&[]).expect("no globs");
        let fails = |position: usize| {
            let touched = Touched {
                position,
                function: functions[position].clone(),
            };
            judge(&[touched], &rows, &allow, 30.0).counts.fail
        };
        assert_eq!((fails(0), fails(1)), (0, 1));
    }

    #[test]
    fn entries_are_in_file_line_and_function_order() {
        let functions = [
            function("b.rs", "x", (1, 1)),
            function("a.rs", "z", (9, 9)),
            function("a.rs", "y", (9, 9)),
            function("a.rs", "w", (10, 10)),
        ];
        let rows: Vec<_> = functions.iter().map(|f| Some(row(f, 1.0))).collect();
        let all: Vec<_> = functions
            .into_iter()
            .enumerate()
            .map(|(position, function)| Touched { position, function })
            .collect();
        let judged = judge(
            &all,
            &rows,
            &AllowSet::compile(&[]).expect("no globs"),
            30.0,
        );
        let names: Vec<&str> = judged
            .entries
            .iter()
            .map(|entry| entry.row.function.as_str())
            .collect();
        assert_eq!(names, ["y", "z", "w", "x"]);
    }

    /// The touch rule, line by line: an added line lies in the span, or the
    /// lines on both sides of a deletion do.
    fn touches_by_lines(
        hunks: &[Hunk],
        start: usize,
        end: usize,
    ) -> bool {
        let owned = |line: u32| (start..=end).contains(&(line as usize));
        hunks.iter().any(|h| {
            if h.head_count == 0 {
                owned(h.head_start) && owned(h.head_start + 1)
            } else {
                (h.head_start..h.head_start + h.head_count).any(owned)
            }
        })
    }

    #[derive(Clone, Debug)]
    struct Generated {
        function: FunctionComplexity,
        crap: f64,
        allowed: bool,
        skipped: bool,
    }

    fn generated() -> impl Strategy<Value = Generated> {
        (1..30_usize, 0..8_usize, 1.0..60.0_f64, any::<[bool; 2]>()).prop_map(
            |(start, len, crap, [allowed, skipped])| Generated {
                function: function(
                    "a.rs",
                    if allowed { "allowed" } else { "judged" },
                    (start, start + len),
                ),
                crap,
                allowed,
                skipped,
            },
        )
    }

    proptest! {
        /// Spec 63: the gate equals the threshold over touched rows.
        #[test]
        fn the_gate_equals_the_threshold_over_touched_rows(
            head in prop::collection::vec(generated(), 0..8),
            hunks in prop::collection::vec((1..40_u32, 0..5_u32), 0..4),
            threshold in prop_oneof![0.0..70.0_f64, Just(f64::MAX), Just(f64::MIN)],
        ) {
            let hunks: Vec<Hunk> = hunks.into_iter().map(|(at, count)| hunk(at, count)).collect();
            let functions: Vec<_> = head.iter().map(|g| g.function.clone()).collect();
            let rows: Vec<_> = head
                .iter()
                .map(|g| (!g.skipped).then(|| row(&g.function, g.crap)))
                .collect();
            let id = CommitId::parse(&"a".repeat(40)).expect("a commit id");
            let files = ChangedFiles {
                test_code: TestCode::Skip,
                comparison: Comparison {
                    rev: "main".to_owned(),
                    commit: id.clone(),
                    merge_base: id.clone(),
                    head: id,
                    dirty: false,
                },
                base_paths: HashMap::new(),
                edits: HashMap::from([("a.rs".into(), hunks.clone())]),
                skipped: Vec::new(),
            };
            let allow = AllowSet::compile(&["allowed".to_owned()]).expect("a glob");
            let judged = judge(&files.touched(&functions), &rows, &allow, threshold);

            let touched: Vec<_> = head
                .iter()
                .filter(|g| touches_by_lines(&hunks, g.function.start_line, g.function.end_line))
                .collect();
            let failing = touched
                .iter()
                .filter(|g| !g.allowed && !g.skipped && g.crap > threshold)
                .count();
            prop_assert_eq!(judged.counts.touched, touched.len());
            prop_assert_eq!(judged.counts.fail, failing);
            prop_assert_eq!(
                judged.counts.touched,
                judged.entries.len() + judged.counts.allowed + judged.counts.missing_skipped
            );
        }
    }
}
