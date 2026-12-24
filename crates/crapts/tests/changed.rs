mod common;
mod support;

use std::fmt::Write as _;
use std::path::Path;

use cargo_crap_core::coverage::CoverageKind;
use cargo_crap_core::delta::{DEFAULT_EPSILON, load_crapts_baseline};
use cargo_crap_core::entry::SortOrder;
use cargo_crap_core::entry::{CrapEntry, ScopeDiagnostics, StrayFiles};
use cargo_crap_core::filter::AllowSet;
use cargo_crap_core::git::{CommitId, Hunk, MergeBase};
use cargo_crap_core::policy::{
    EnvelopeKind, NoticeSpacing, PairPolicy, Policy, Population, TieOrder,
};
use cargo_crap_core::report::{Format, Placement, Schemas, Section, Tool};
use cargo_crap_core::run::{
    self, Analysis, BaselineFilter, PreparedBaseline, RenderExtras, Scope, Settings,
};
use cargo_crap_core::score::crap;
use cargo_crap_core::signals::SignalSettings;
use crapts::changed::matching::{Ancestry, ChangedFile, Matching, RowId, Stage, classify};
use crapts::changed::section::{ChangedSection, Comparison, Presentation, SkipReason, Skipped};
use crapts::changed::verdict::{
    Change, Counts, Edits, Inputs, Judged, Threshold, Verdict, evaluate,
};
use crapts::{GitLines, Mode, Row, Side, analyze};
use proptest::prelude::*;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Value, json};

fn func(
    name: &str,
    k: usize,
) -> String {
    let mut text = format!("export function {name}(x: number) {{\n");
    for i in 1..k {
        writeln!(text, "  if (x === {i}) return {i}").unwrap();
    }
    text.push_str("  return 0\n}\n");
    text
}

fn callback(
    k: usize,
    tag: &str,
) -> String {
    let mut text = String::from("useEffect(() => {\n");
    for i in 1..k {
        writeln!(text, "  if (x === {i}) {tag}({i})").unwrap();
    }
    writeln!(text, "  {tag}(0)\n}})").unwrap();
    text
}

fn analyzed(
    path: &str,
    source: &str,
    side: Side,
) -> Vec<Row> {
    analyze(Path::new(path), source.as_bytes(), Mode::Strict(side))
        .unwrap_or_else(|e| panic!("{e}"))
        .rows
}

struct Pair {
    base: Vec<Row>,
    head: Vec<Row>,
    hunks: Vec<Hunk>,
}

impl Pair {
    fn new(
        path: &str,
        base: &str,
        head: &str,
    ) -> Self {
        Self {
            base: analyzed(path, base, Side::Base),
            head: analyzed(path, head, Side::Head),
            hunks: hunks(base, head),
        }
    }

    fn judged(
        &self,
        scores: &[CrapEntry],
        allow: &[&str],
    ) -> Judged<'_> {
        let files = [(
            self.base.as_slice(),
            self.head.as_slice(),
            Edits::Hunks {
                hunks: &self.hunks,
                lines: &GitLines::LF_ONLY,
            },
        )];
        judge_files(&files, scores, allow)
    }

    fn uncovered(&self) -> Vec<CrapEntry> {
        self.head
            .iter()
            .map(|row| score(row, Some(0.0), 0.0))
            .collect()
    }

    fn classify(&self) -> Matching {
        classify(&[ChangedFile {
            base: &self.base,
            head: &self.head,
        }])
    }

    fn ancestry<'m>(
        &self,
        matching: &'m Matching,
        name: &str,
    ) -> &'m Ancestry {
        let row = self
            .head
            .iter()
            .position(|row| row.name == name)
            .unwrap_or_else(|| panic!("no head row {name}"));
        matching.ancestry(RowId { file: 0, row })
    }

    fn partner(
        &self,
        matching: &Matching,
        name: &str,
    ) -> (&str, Stage) {
        match self.ancestry(matching, name) {
            Ancestry::Paired { base, stage } => (self.base[base.row].name.as_str(), *stage),
            other => panic!("{name} is {other:?}"),
        }
    }

    fn base_names(
        &self,
        ids: &[RowId],
    ) -> Vec<&str> {
        ids.iter()
            .map(|id| self.base[id.row].name.as_str())
            .collect()
    }

    fn candidates(
        &self,
        matching: &Matching,
        name: &str,
    ) -> Vec<(&str, u32, u32)> {
        let Ancestry::Ambiguous { candidates } = self.ancestry(matching, name) else {
            panic!("{name} is not ambiguous")
        };
        candidates
            .iter()
            .map(|id| {
                let row = &self.base[id.row];
                (row.name.as_str(), row.span.start.line, row.cyclomatic)
            })
            .collect()
    }
}

fn repository() -> String {
    [func("hot", 6), func("edge", 2), func("cold", 1)].join("\n")
}

/// Zero-context hunks of a line diff, as `git diff -U0` writes them.
fn hunks(
    base: &str,
    head: &str,
) -> Vec<Hunk> {
    let a: Vec<&str> = base.lines().collect();
    let b: Vec<&str> = head.lines().collect();
    let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let same = |i: usize, j: usize| i < a.len() && j < b.len() && a[i] == b[j];
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() || j < b.len() {
        if same(i, j) {
            i += 1;
            j += 1;
            continue;
        }
        let (from_i, from_j) = (i, j);
        while (i < a.len() || j < b.len()) && !same(i, j) {
            if j < b.len() && (i == a.len() || lcs[i][j + 1] >= lcs[i + 1][j]) {
                j += 1;
            } else {
                i += 1;
            }
        }
        let line = |n: usize| u32::try_from(n).unwrap();
        let (base_count, head_count) = (line(i - from_i), line(j - from_j));
        out.push(Hunk {
            base_start: line(from_i) + u32::from(base_count > 0),
            base_count,
            head_start: line(from_j) + u32::from(head_count > 0),
            head_count,
        });
    }
    out
}

fn score(
    row: &Row,
    coverage: Option<f64>,
    percent: f64,
) -> CrapEntry {
    let cyclomatic = f64::from(row.cyclomatic);
    CrapEntry {
        file: row.file.clone(),
        function: row.name.clone(),
        line: row.span.start.line as usize,
        cyclomatic,
        coverage,
        crap: crap(cyclomatic, percent),
        ..CrapEntry::default()
    }
}

fn judge_files<'r>(
    files: &[(&'r [Row], &'r [Row], Edits<'_>)],
    scores: &[CrapEntry],
    allow: &[&str],
) -> Judged<'r> {
    judge_at(files, scores, allow, 30.0)
}

fn judge_at<'r>(
    files: &[(&'r [Row], &'r [Row], Edits<'_>)],
    scores: &[CrapEntry],
    allow: &[&str],
    threshold: f64,
) -> Judged<'r> {
    let changed: Vec<_> = files
        .iter()
        .map(|&(base, head, _)| ChangedFile { base, head })
        .collect();
    let matching = classify(&changed);
    let edits: Vec<_> = files.iter().map(|&(_, _, edits)| edits).collect();
    let patterns: Vec<String> = allow.iter().map(|&p| p.to_owned()).collect();
    evaluate(&Inputs {
        files: &changed,
        edits: &edits,
        matching: &matching,
        scores,
        allow: &AllowSet::compile(&patterns).unwrap(),
        threshold: Threshold::new(threshold).unwrap(),
    })
}

/// An entry as `(function, change, base CC, CC, coverage, CRAP, verdict, reason)`.
type Seen = (
    String,
    &'static str,
    Option<u32>,
    u32,
    Option<f64>,
    f64,
    Verdict,
    String,
);

fn seen(judged: &Judged<'_>) -> Vec<Seen> {
    judged
        .entries
        .iter()
        .map(|entry| {
            let (change, base) = match &entry.change {
                Change::New => ("new", None),
                Change::Ambiguous(_) => ("ambiguous", None),
                Change::Modified(base) => ("modified", Some(base.cyclomatic)),
            };
            (
                entry.head.name.clone(),
                change,
                base,
                entry.head.cyclomatic,
                entry.coverage,
                entry.crap,
                entry.judgement.verdict,
                entry.judgement.reason.clone(),
            )
        })
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "one argument per column of an entry"
)]
fn expect(
    name: &str,
    change: &'static str,
    base: Option<u32>,
    cc: u32,
    coverage: Option<f64>,
    crap: f64,
    verdict: Verdict,
    reason: &str,
) -> Seen {
    (
        name.to_owned(),
        change,
        base,
        cc,
        coverage,
        crap,
        verdict,
        reason.to_owned(),
    )
}

fn counts(touched: [usize; 10]) -> Counts {
    let [
        touched,
        new,
        ambiguous,
        modified,
        worse,
        fail,
        over,
        allowed,
        missing_skipped,
        coverage_null,
    ] = touched;
    Counts {
        touched,
        new,
        ambiguous,
        modified,
        worse,
        fail,
        over,
        allowed,
        missing_skipped,
        coverage_null,
    }
}

#[test]
fn a_staged_removal_with_a_working_tree_replacement_keeps_its_ancestry() {
    let original = repository();
    let edited =
        original
            .replacen("return 1\n", "return 11\n", 1)
            .replacen("return 2\n", "return 12\n", 1);
    assert_ne!(edited, original);
    for head in [original.clone(), edited] {
        // Given the old side and the untracked new side at one path form one file pair
        let pair = Pair::new("src/app.ts", &original, &head);
        // When
        let matching = pair.classify();
        // Then
        assert_eq!(pair.partner(&matching, "hot").0, "hot");
        for name in ["edge", "cold"] {
            assert_eq!(pair.partner(&matching, name).0, name);
        }
        assert_eq!(matching.removed, []);
    }
}

#[test]
fn inserting_a_sibling_callback_shifts_ordinals_without_touching_the_old_ones() {
    // Given
    let base = "useEffect(() => { if (a) load() })\nuseEffect(() => { if (b) save() })\n";
    let head = format!("useEffect(() => {{ track() }})\n{base}");
    let pair = Pair::new("src/hooks.ts", base, &head);
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(pair.ancestry(&matching, "useEffect()"), &Ancestry::New);
    assert_eq!(
        pair.partner(&matching, "useEffect()#2"),
        ("useEffect()", Stage::Body)
    );
    assert_eq!(
        pair.partner(&matching, "useEffect()#3"),
        ("useEffect()#2", Stage::Body)
    );
    assert_eq!(matching.removed, []);
}

#[test]
fn deleting_the_first_of_two_callbacks_and_appending_another_leaves_the_new_one_ambiguous() {
    // Given
    let base = format!("{}{}", callback(5, "first"), callback(30, "second"));
    let head = format!("{}{}", callback(30, "second"), callback(2, "third"));
    let pair = Pair::new("src/hooks.ts", &base, &head);
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(
        pair.candidates(&matching, "useEffect()#2"),
        [("useEffect()", 1, 5)]
    );
    assert_eq!(
        pair.partner(&matching, "useEffect()"),
        ("useEffect()#2", Stage::Body)
    );
    assert_eq!(pair.base_names(&matching.removed), ["useEffect()"]);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let reason = "CRAP 6.0 at or below 30";
    let only = expect(
        "useEffect()#2",
        "ambiguous",
        None,
        2,
        Some(0.0),
        6.0,
        Verdict::Pass,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    let Change::Ambiguous(candidates) = &judged.entries[0].change else {
        unreachable!()
    };
    assert_eq!(
        candidates.iter().map(|r| r.cyclomatic).collect::<Vec<_>>(),
        [5]
    );
    assert_eq!(
        judged
            .removed
            .iter()
            .map(|r| r.cyclomatic)
            .collect::<Vec<_>>(),
        [5]
    );
}

#[test]
fn an_edited_function_with_two_same_stem_base_candidates_fails_as_ambiguous() {
    // Given
    let base = format!("{}{}", callback(5, "first"), callback(15, "second"));
    let head = callback(12, "third");
    let pair = Pair::new("src/hooks.ts", &base, &head);
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(
        pair.candidates(&matching, "useEffect()"),
        [("useEffect()", 1, 5), ("useEffect()#2", 8, 15)]
    );
    assert_eq!(
        pair.base_names(&matching.removed),
        ["useEffect()", "useEffect()#2"]
    );
    let judged = pair.judged(&pair.uncovered(), &[]);
    let reason = "no unique base match among 2 candidates, CRAP 156.0 above 30";
    let only = expect(
        "useEffect()",
        "ambiguous",
        None,
        12,
        Some(0.0),
        156.0,
        Verdict::Fail,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    assert_eq!(judged.counts, counts([1, 0, 1, 0, 0, 1, 0, 0, 0, 0]));
    assert_eq!(judged.removed.len(), 2);
}

#[test]
fn a_copy_is_new_and_the_original_keeps_its_partner() {
    // Given
    let base = repository();
    let head = format!("{base}\n{}", func("edgeCopy", 2));
    let pair = Pair::new("src/app.ts", &base, &head);
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(pair.ancestry(&matching, "edgeCopy"), &Ancestry::New);
    assert_eq!(pair.partner(&matching, "edge"), ("edge", Stage::Name));
    assert_eq!(matching.removed, []);
}

#[test]
fn a_rename_with_an_edit_is_new_and_its_base_row_is_removed() {
    // Given
    let base = repository();
    let head = base.replace(&func("edge", 2), &func("edgeCase", 3));
    let pair = Pair::new("src/app.ts", &base, &head);
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(pair.ancestry(&matching, "edgeCase"), &Ancestry::New);
    assert_eq!(pair.base_names(&matching.removed), ["edge"]);
}

#[test]
fn identical_trivial_functions_renamed_together_are_new() {
    // Given
    let base = format!("{}\n{}", func("one", 1), func("uno", 1));
    let head = format!("{}\n{}", func("first", 1), func("primero", 1));
    let pair = Pair::new("src/t.ts", &base, &head);
    assert_eq!(pair.base[0].fingerprint, pair.base[1].fingerprint);
    // When
    let matching = pair.classify();
    // Then
    for name in ["first", "primero"] {
        assert_eq!(pair.ancestry(&matching, name), &Ancestry::New);
    }
    assert_eq!(pair.base_names(&matching.removed), ["one", "uno"]);
}

#[test]
fn a_split_keeps_the_surviving_name_and_judges_the_extracted_function_on_its_own() {
    // Given
    let base = func("big", 12);
    let mut head = String::from("export function big(x: number) {\n  if (part(x)) return 1\n");
    for i in 7..12 {
        writeln!(head, "  if (x === {i}) return {i}").unwrap();
    }
    head.push_str("  return 0\n}\n\n");
    head.push_str(&func("part", 6));
    let pair = Pair::new("src/s.ts", &base, &head);
    assert_eq!(
        pair.head.iter().map(|r| r.cyclomatic).collect::<Vec<_>>(),
        [7, 6]
    );
    // When
    let matching = pair.classify();
    // Then
    assert_eq!(pair.partner(&matching, "big"), ("big", Stage::Name));
    assert_eq!(pair.ancestry(&matching, "part"), &Ancestry::New);
    assert_eq!(matching.removed, []);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let over = "complexity did not rise (12 to 7), CRAP 56.0 above 30";
    let fail = "new function, CRAP 42.0 above 30";
    assert_eq!(
        seen(&judged),
        [
            expect(
                "big",
                "modified",
                Some(12),
                7,
                Some(0.0),
                56.0,
                Verdict::Over,
                over
            ),
            expect("part", "new", None, 6, Some(0.0), 42.0, Verdict::Fail, fail),
        ]
    );
    assert_eq!(judged.counts.fail, 1);
}

#[test]
fn a_deletion_only_hunk_inside_a_function_touches_it() {
    // Given
    let base = func("legacy", 12);
    let head = base.replace("  if (x === 5) return 5\n", "");
    let pair = Pair::new("src/l.ts", &base, &head);
    assert_eq!(
        pair.hunks,
        [Hunk {
            base_start: 6,
            base_count: 1,
            head_start: 5,
            head_count: 0
        }]
    );
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    let reason = "complexity did not rise (12 to 11), CRAP 132.0 above 30";
    let only = expect(
        "legacy",
        "modified",
        Some(12),
        11,
        Some(0.0),
        132.0,
        Verdict::Over,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    assert_eq!(judged.counts, counts([1, 0, 0, 1, 0, 0, 1, 0, 0, 0]));
}

#[test]
fn an_edit_inside_a_nested_row_touches_only_the_nested_row() {
    // Given
    let base = "function outer() {\n  function inner() {\n    if (x) return 1\n    return 0\n  }\n  return inner()\n}\n";
    let head = base.replace("    return 0\n", "    if (y) return 2\n    return 0\n");
    let pair = Pair::new("src/n.ts", base, &head);
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    let reason = "CRAP 12.0 at or below 30";
    let only = expect(
        "outer::inner",
        "modified",
        Some(2),
        3,
        Some(0.0),
        12.0,
        Verdict::Pass,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
}

#[test]
fn a_new_field_initializer_touches_the_implied_constructor() {
    // Given
    let base = "class Cart {\n  items = []\n  add(x: number) { this.items.push(x) }\n}\n";
    let head = base.replace("  items = []\n", "  items = []\n  mode = a ? 1 : 2\n");
    let pair = Pair::new("src/c.ts", base, &head);
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    let reason = "CRAP 6.0 at or below 30";
    let only = expect(
        "Cart::constructor",
        "modified",
        Some(1),
        2,
        Some(0.0),
        6.0,
        Verdict::Pass,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
}

fn outer_with_member(member: &str) -> String {
    func("outer", 5).replace(
        "  return 0\n",
        &format!("  class K {{\n{member}\n  }}\n  return 0\n"),
    )
}

#[test]
fn a_decision_added_in_a_nested_methods_decorator_or_key_touches_the_enclosing_function() {
    let outer_reason = "complexity rose from 5 to 6, CRAP 42.0 above 30";
    let outer = expect(
        "outer",
        "modified",
        Some(5),
        6,
        Some(0.0),
        42.0,
        Verdict::Fail,
        outer_reason,
    );
    // Given
    let pair = Pair::new(
        "src/d.ts",
        &outer_with_member("    @dec(x) m() {}"),
        &outer_with_member("    @dec(x ? 1 : 2) m() {}"),
    );
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    let method = expect(
        "outer::K::m",
        "modified",
        Some(1),
        1,
        Some(0.0),
        2.0,
        Verdict::Pass,
        "CRAP 2.0 at or below 30",
    );
    assert_eq!(seen(&judged), [outer.clone(), method]);
    assert_eq!(pair.base[0].fingerprint, pair.head[0].fingerprint);
    assert_eq!(judged.counts, counts([2, 0, 0, 2, 1, 1, 0, 0, 0, 0]));

    // Given
    let pair = Pair::new(
        "src/d.ts",
        &outer_with_member("    [x]() {}"),
        &outer_with_member("    [x ? 1 : 2]() {}"),
    );
    let matching = pair.classify();
    // Then
    assert!(matches!(
        matching.ancestry(RowId { file: 0, row: 1 }),
        Ancestry::Paired {
            stage: Stage::Renamed,
            ..
        }
    ));
    let judged = pair.judged(&pair.uncovered(), &[]);
    assert_eq!(seen(&judged), [outer]);
    assert_eq!(judged.counts.fail, 1);
}

#[test]
fn renaming_a_class_leaves_its_unchanged_methods_out_of_the_gate() {
    // Given
    let base = "class A {\n  m() { return 1 }\n  n() { return 1 }\n}\n";
    let head = base.replace("class A {", "class B {");
    let pair = Pair::new("src/k.ts", base, &head);
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    assert_eq!(seen(&judged), []);
    assert_eq!(judged.counts, Counts::default());
    let removed: Vec<_> = judged.removed.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(removed, ["A::m", "A::n"]);
}

#[test]
fn a_branch_neutral_edit_to_a_function_above_the_threshold_is_over_and_passes_the_gate() {
    // Given
    let base = func("legacy", 12);
    let head = base
        .replace("return 3\n", "return 33\n")
        .replace("return 4\n", "return 44\n");
    let pair = Pair::new("src/l.ts", &base, &head);
    // When
    let judged = pair.judged(&pair.uncovered(), &[]);
    // Then
    let reason = "complexity did not rise (12 to 12), CRAP 156.0 above 30";
    let only = expect(
        "legacy",
        "modified",
        Some(12),
        12,
        Some(0.0),
        156.0,
        Verdict::Over,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    assert_eq!((judged.counts.over, judged.counts.fail), (1, 0));
}

#[test]
fn a_complexity_increase_fails_even_when_historical_crap_may_have_fallen() {
    // Given
    let base = func("legacy", 10);
    let head = func("legacy", 12);
    let pair = Pair::new("src/q.ts", &base, &head);
    let scores = [score(&pair.head[0], Some(25.0), 25.0)];
    // When
    let judged = pair.judged(&scores, &[]);
    // Then
    let reason = "complexity rose from 10 to 12, CRAP 72.8 above 30";
    let only = expect(
        "legacy",
        "modified",
        Some(10),
        12,
        Some(25.0),
        72.75,
        Verdict::Fail,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    assert_eq!(judged.counts.fail, 1);
}

fn legacy_and_fresh() -> Pair {
    let base = func("legacy", 10);
    let head = format!("{}\n{}", func("legacy", 11), func("fresh", 6));
    Pair::new("src/m.ts", &base, &head)
}

#[test]
fn missing_head_coverage_follows_the_selected_policy() {
    // Given
    let pair = legacy_and_fresh();
    let (pessimistic, optimistic): (Vec<_>, Vec<_>) = pair
        .head
        .iter()
        .map(|row| (score(row, None, 0.0), score(row, None, 100.0)))
        .unzip();
    // When
    let judged = pair.judged(&pessimistic, &[]);
    // Then
    let rose = "complexity rose from 10 to 11, CRAP 132.0 above 30";
    let fresh = "new function, CRAP 42.0 above 30";
    assert_eq!(
        seen(&judged),
        [
            expect(
                "legacy",
                "modified",
                Some(10),
                11,
                None,
                132.0,
                Verdict::Fail,
                rose
            ),
            expect("fresh", "new", None, 6, None, 42.0, Verdict::Fail, fresh),
        ]
    );
    assert_eq!(judged.counts, counts([2, 1, 0, 1, 1, 2, 0, 0, 0, 2]));
    assert_eq!(judged.removed.len(), 0);
    // When
    let judged = pair.judged(&optimistic, &[]);
    // Then
    assert_eq!(
        seen(&judged),
        [
            expect(
                "legacy",
                "modified",
                Some(10),
                11,
                None,
                11.0,
                Verdict::Pass,
                "CRAP 11.0 at or below 30"
            ),
            expect(
                "fresh",
                "new",
                None,
                6,
                None,
                6.0,
                Verdict::Pass,
                "CRAP 6.0 at or below 30"
            ),
        ]
    );
    assert_eq!(judged.counts, counts([2, 1, 0, 1, 1, 0, 0, 0, 0, 2]));
    // When
    let judged = pair.judged(&[], &[]);
    // Then
    assert_eq!(seen(&judged), []);
    assert_eq!(judged.counts, counts([0, 0, 0, 0, 0, 0, 0, 0, 2, 0]));
    assert_eq!(judged.removed.len(), 0);
}

#[test]
fn a_matched_empty_coverage_record_is_measured_zero_and_the_null_count_ignores_slicing() {
    // Given
    let heavy = analyzed("src/e.ts", &func("heavy", 6), Side::Head);
    let light = analyzed("src/n.ts", &func("light", 2), Side::Head);
    let files = [
        (&[][..], heavy.as_slice(), Edits::Added),
        (&[][..], light.as_slice(), Edits::Added),
    ];
    let measured = score(&heavy[0], Some(0.0), 0.0);
    let scores = [measured.clone(), score(&light[0], None, 0.0)];
    // When
    let judged = judge_files(&files, &scores, &[]);
    // Then
    let reason = "new function, CRAP 42.0 above 30";
    let heavy_entry = expect(
        "heavy",
        "new",
        None,
        6,
        Some(0.0),
        42.0,
        Verdict::Fail,
        reason,
    );
    let light_entry = expect(
        "light",
        "new",
        None,
        2,
        None,
        6.0,
        Verdict::Pass,
        "CRAP 6.0 at or below 30",
    );
    assert_eq!(seen(&judged), [heavy_entry.clone(), light_entry]);
    assert_eq!(judged.counts, counts([2, 2, 0, 0, 0, 1, 0, 0, 0, 1]));
    // When
    let judged = judge_files(&files, &[measured], &[]);
    // Then
    assert_eq!(seen(&judged), [heavy_entry]);
    assert_eq!(judged.counts, counts([1, 1, 0, 0, 0, 1, 0, 0, 1, 0]));
}

#[test]
fn allowed_touched_rows_are_counted_and_never_fail() {
    // Given
    let pair = legacy_and_fresh();
    // When
    let judged = pair.judged(&pair.uncovered(), &["legacy"]);
    // Then
    let reason = "new function, CRAP 42.0 above 30";
    let only = expect(
        "fresh",
        "new",
        None,
        6,
        Some(0.0),
        42.0,
        Verdict::Fail,
        reason,
    );
    assert_eq!(seen(&judged), [only]);
    assert_eq!(judged.counts, counts([1, 1, 0, 0, 0, 1, 0, 1, 0, 0]));
    assert_eq!(judged.removed.len(), 0);
    // When
    let judged = pair.judged(&pair.uncovered(), &["legacy", "fresh"]);
    // Then
    assert_eq!(seen(&judged), []);
    assert_eq!(judged.counts, counts([0, 0, 0, 0, 0, 0, 0, 2, 0, 0]));
    // When an allowed row also lacks a score
    let judged = pair.judged(&[], &["legacy"]);
    // Then the allow wins and only the other row is skipped
    assert_eq!(seen(&judged), []);
    assert_eq!(judged.counts, counts([0, 0, 0, 0, 0, 0, 0, 1, 1, 0]));
    assert_eq!(judged.removed.len(), 0);
}

#[test]
fn a_file_pair_without_hunks_touches_nothing() {
    let pair = legacy_and_fresh();
    let files = [(
        pair.base.as_slice(),
        pair.head.as_slice(),
        Edits::Hunks {
            hunks: &[],
            lines: &GitLines::LF_ONLY,
        },
    )];
    let judged = judge_files(&files, &pair.uncovered(), &[]);
    assert_eq!(seen(&judged), []);
    assert_eq!(judged.counts, Counts::default());
    assert_eq!(judged.removed.len(), 0);
}

/// A generated source with `G` slots, where any trivia keeps the parse, and
/// `S` slots, where a line terminator would change it.
fn template(callbacks: &[usize]) -> String {
    let mut text = String::new();
    for (i, &count) in callbacks.iter().enumerate() {
        write!(text, "function f{i}(a)G{{G").unwrap();
        for c in 0..count {
            write!(
                text,
                "useEffect((v)S=>G{{GifS(SvS)G{{Grun(S'k{c}'S,SaS)S;G}}G}})S;G"
            )
            .unwrap();
        }
        text.push_str("returnSaS;G}G");
    }
    text
}

fn fill(
    template: &str,
    picks: &[usize],
) -> String {
    const ANY: [&str; 6] = [" ", "\n", "\r\n", "/* c */", "\t", " // c\n"];
    const SAME_LINE: [&str; 3] = [" ", "/* c */", "\t"];
    let mut slot = 0;
    let mut out = String::new();
    for ch in template.chars() {
        let pool: &[&str] = match ch {
            'G' => &ANY,
            'S' => &SAME_LINE,
            _ => {
                out.push(ch);
                continue;
            },
        };
        out.push_str(pool[picks.get(slot).copied().unwrap_or(0) % pool.len()]);
        slot += 1;
    }
    out
}

proptest! {
    #![proptest_config(support::proptest_config())]

    #[test]
    fn trivia_only_edits_touch_nothing(
        callbacks in prop::collection::vec(1usize..4, 1..4),
        picks in prop::collection::vec(0usize..6, 0..200),
    ) {
        let shape = template(&callbacks);
        let base = shape.replace(['G', 'S'], " ");
        let head = fill(&shape, &picks);
        let pair = Pair::new("src/t.ts", &base, &head);
        let names = |rows: &[Row]| rows.iter().map(|r| (r.name.clone(), r.fingerprint)).collect::<Vec<_>>();
        prop_assert_eq!(names(&pair.head), names(&pair.base));
        let judged = pair.judged(&pair.uncovered(), &[]);
        prop_assert_eq!(judged.counts, Counts::default());
        prop_assert_eq!(judged.entries.len(), 0);
    }

    #[test]
    fn an_edit_confined_to_a_child_leaves_its_parent_untouched(
        parent in 0usize..3, child in 0usize..3, value in 0u8..100, edited in 100u8..200,
    ) {
        let inner = |v: &str, quote: char, comma: &str| {
            let body = format!("if (b) return {v}; return run({quote}s{quote}, b{comma})");
            match child {
                0 => format!("function child(b) {{ {body} }}"),
                1 => format!("const child = (b) => {{ {body} }}"),
                _ => format!("const box = {{ child(b) {{ {body} }} }}"),
            }
        };
        let outer = |code: String| match parent {
            0 => format!("function parent(a) {{\n  if (a) go()\n  {code}\n  return a\n}}\n"),
            1 => format!("const parent = (a) => {{\n  if (a) go()\n  {code}\n  return a\n}}\n"),
            _ => format!("class P {{\n  parent(a) {{\n    if (a) go()\n    {code}\n    return a\n  }}\n}}\n"),
        };
        let base = outer(inner(&value.to_string(), '\'', ""));
        let head = outer(inner(&edited.to_string(), '\'', ""));
        let pair = Pair::new("src/p.ts", &base, &head);
        let judged = pair.judged(&pair.uncovered(), &[]);
        let parent_row = |rows: &[Row]| {
            let row = rows.iter().find(|r| r.name.ends_with("parent")).unwrap();
            (row.name.clone(), row.fingerprint, row.cyclomatic)
        };
        prop_assert_eq!(parent_row(&pair.head), parent_row(&pair.base));
        let entries: Vec<_> = judged.entries.iter().map(|e| e.head.name.as_str()).collect();
        prop_assert_eq!(entries.len(), 1);
        prop_assert!(entries[0].ends_with("child"), "{:?}", entries);
        prop_assert!(matches!(judged.entries[0].change, Change::Modified(_)));
        let respelled = outer(inner(&value.to_string(), '"', ","));
        let pair = Pair::new("src/p.ts", &base, &respelled);
        let judged = pair.judged(&pair.uncovered(), &[]);
        prop_assert_eq!(judged.counts, Counts::default());
    }
}

/// One generated row: a stem from a small set, so names repeat, and a body
/// from a small set, so fingerprints repeat across names and files.
fn item() -> impl Strategy<Value = String> {
    let name = prop::sample::select(vec!["a", "b", "c"]);
    let body = prop::sample::select(vec!["return 1", "return x", "if (x) return 2; return 3"]);
    prop_oneof![
        (name.clone(), body.clone()).prop_map(|(n, b)| format!("function {n}(x) {{ {b} }}")),
        body.clone()
            .prop_map(|b| format!("useEffect(() => {{ {b} }})")),
        (name, body.clone(), body).prop_map(|(n, outer, inner)| format!(
            "function {n}(x) {{ function inner() {{ {inner} }} {outer} }}"
        )),
    ]
}

fn side() -> impl Strategy<Value = String> {
    prop::collection::vec(item(), 0..5).prop_map(|items| items.join("\n"))
}

fn tree() -> impl Strategy<Value = Vec<(String, String)>> {
    prop::collection::vec((side(), side()), 1..=4)
}

struct Classified {
    files: Vec<(Vec<Row>, Vec<Row>)>,
}

impl Classified {
    fn new(sources: &[(String, String)]) -> Self {
        let files = sources
            .iter()
            .enumerate()
            .map(|(i, (base, head))| {
                let path = format!("src/f{i}.ts");
                (
                    analyzed(&path, base, Side::Base),
                    analyzed(&path, head, Side::Head),
                )
            })
            .collect();
        Self { files }
    }

    fn classify(
        &self,
        order: &[usize],
    ) -> Matching {
        let files: Vec<_> = order
            .iter()
            .map(|&i| ChangedFile {
                base: &self.files[i].0,
                head: &self.files[i].1,
            })
            .collect();
        classify(&files)
    }
}

proptest! {
    #![proptest_config(support::proptest_config())]

    #[test]
    fn matching_pairs_each_row_at_most_once_and_accounts_for_every_row(sources in tree()) {
        let classified = Classified::new(&sources);
        let order: Vec<usize> = (0..sources.len()).collect();
        let matching = classified.classify(&order);
        let mut used = std::collections::HashSet::new();
        let mut pairs = 0;
        let (mut heads, mut bases) = (0, 0);
        for (file, (base, head)) in classified.files.iter().enumerate() {
            heads += head.len();
            bases += base.len();
            prop_assert_eq!(matching.heads[file].len(), head.len());
            for (row, ancestry) in matching.heads[file].iter().enumerate() {
                let head_row = &head[row];
                match ancestry {
                    Ancestry::Paired { base: id, stage } => {
                        pairs += 1;
                        prop_assert!(used.insert(*id), "{:?} paired twice", id);
                        let base_row = &classified.files[id.file].0[id.row];
                        if *stage == Stage::Name {
                            prop_assert_eq!(&base_row.name, &head_row.name);
                        } else {
                            prop_assert_eq!(base_row.fingerprint, head_row.fingerprint);
                        }
                        if *stage != Stage::Moved {
                            prop_assert_eq!(id.file, file);
                        }
                    },
                    Ancestry::Ambiguous { candidates } => {
                        prop_assert!(!candidates.is_empty());
                        for id in candidates {
                            prop_assert_eq!(id.file, file);
                            prop_assert!(matching.removed.contains(id));
                        }
                    },
                    Ancestry::New => {},
                }
            }
        }
        prop_assert!(pairs <= heads);
        prop_assert_eq!(pairs + matching.removed.len(), bases);
        for id in &matching.removed {
            prop_assert!(used.insert(*id), "{:?} both paired or removed twice", id);
        }
        let every_base: std::collections::HashSet<RowId> = classified
            .files
            .iter()
            .enumerate()
            .flat_map(|(file, (base, _))| (0..base.len()).map(move |row| RowId { file, row }))
            .collect();
        prop_assert_eq!(used, every_base);
        prop_assert_eq!(&classified.classify(&order), &matching);
        let reversed: Vec<usize> = order.iter().rev().copied().collect();
        let back = classified.classify(&reversed);
        let flip = |id: RowId| RowId { file: order.len() - 1 - id.file, row: id.row };
        for (file, ancestries) in matching.heads.iter().enumerate() {
            for (row, ancestry) in ancestries.iter().enumerate() {
                let expected = match ancestry {
                    Ancestry::Paired { base, stage } => Ancestry::Paired { base: flip(*base), stage: *stage },
                    Ancestry::New => Ancestry::New,
                    Ancestry::Ambiguous { candidates } => Ancestry::Ambiguous {
                        candidates: candidates.iter().copied().map(flip).collect(),
                    },
                };
                prop_assert_eq!(&back.heads[order.len() - 1 - file][row], &expected);
            }
        }
        let mut removed: Vec<RowId> = back.removed.iter().copied().map(flip).collect();
        removed.sort();
        let mut original = matching.removed.clone();
        original.sort();
        prop_assert_eq!(removed, original);
    }
}

fn commit(digit: char) -> CommitId {
    CommitId::parse(&digit.to_string().repeat(40)).unwrap()
}

fn comparison() -> Comparison {
    Comparison {
        rev: "main".to_owned(),
        commit: commit('b'),
        merge_base: MergeBase {
            commit: commit('a'),
            count: 1,
            shallow: false,
        },
        head: commit('c'),
        dirty: true,
    }
}

/// The changed object of "The changed object records the comparison and every touched row".
fn recorded_raw() -> String {
    let base = format!("{}\n{}", func("legacy", 10), func("gone", 3));
    let head = format!("{}\n{}", func("legacy", 11), func("fresh", 2));
    let pair = Pair::new("src/app.ts", &base, &head);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let skipped = [Skipped {
        path: "src/dist/x.ts".to_owned(),
        reason: SkipReason::Excluded,
    }];
    let section = ChangedSection::new(&comparison(), &judged, &skipped);
    section.json().get().to_owned()
}

fn recorded() -> Value {
    serde_json::from_str(&recorded_raw()).unwrap()
}

/// An object's members in written order: `Value` sorts its keys.
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Members {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> Visitor<'de> for Visit {
            type Value = Members;

            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Members, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Visit)
    }
}

fn keys(raw: &str) -> Vec<String> {
    let Members(members) = serde_json::from_str(raw).unwrap();
    members.into_iter().map(|(key, _)| key).collect()
}

fn member(
    raw: &str,
    key: &str,
) -> String {
    let Members(members) = serde_json::from_str(raw).unwrap();
    let (_, value) = members.into_iter().find(|(k, _)| k == key).unwrap();
    value.get().to_owned()
}

fn element(
    raw: &str,
    index: usize,
) -> String {
    let items: Vec<Box<RawValue>> = serde_json::from_str(raw).unwrap();
    items[index].get().to_owned()
}

#[test]
fn changed_v1_rejects_a_malformed_changed_object() {
    let schema = common::compile("schemas/crapts/changed-v1.json");
    // Given a valid object, so each error below comes from the one mutation
    let valid = recorded();
    assert!(schema.is_valid(&valid), "{valid:#}");
    let line = |text: String| Some(json!(format!("{text}\n")));
    let cases: [(&str, Option<Value>, &str); 15] = [
        ("/version", line("1.2.3".to_owned()), "/version"),
        ("/base/commit", line("b".repeat(40)), "/base/commit"),
        ("/base/merge_base", line("a".repeat(40)), "/base/merge_base"),
        ("/head/commit", line("c".repeat(64)), "/head/commit"),
        ("/entries/0/base_cyclomatic", None, "/entries/0"),
        (
            "/entries/1/candidates",
            Some(json!([{"function": "f", "line": 1, "cyclomatic": 1}])),
            "/entries/1",
        ),
        ("/entries/1/change", Some(json!("ambiguous")), "/entries/1"),
        (
            "/entries/0/change",
            Some(json!("renamed")),
            "/entries/0/change",
        ),
        (
            "/entries/1/verdict",
            Some(json!("warn")),
            "/entries/1/verdict",
        ),
        (
            "/skipped/0/reason",
            Some(json!("generated")),
            "/skipped/0/reason",
        ),
        (
            "/base/merge_base",
            Some(json!("a".repeat(39))),
            "/base/merge_base",
        ),
        ("/counts/extra", Some(json!(0)), "/counts"),
        ("/counts/coverage_null", None, "/counts"),
        ("/name_scheme", Some(json!(2)), "/name_scheme"),
        (
            "/base/merge_base_count",
            Some(json!(0)),
            "/base/merge_base_count",
        ),
    ];
    for (pointer, value, location) in cases {
        let mut changed = valid.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let object = changed
            .pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap();
        match value {
            Some(value) => drop(object.insert(key.to_owned(), value)),
            None => drop(object.remove(key)),
        }
        // Then the error is reported at the member or at the object that constrains it
        let paths: Vec<String> = schema
            .iter_errors(&changed)
            .map(|error| error.instance_path().as_str().to_owned())
            .collect();
        assert!(
            paths.iter().any(|path| path == location),
            "{location}: {paths:?}"
        );
    }
}

#[test]
fn the_changed_object_is_written_in_schema_order() {
    let raw = recorded_raw();
    let changed = recorded();
    assert_eq!(
        keys(&raw),
        [
            "$schema",
            "version",
            "name_scheme",
            "threshold",
            "base",
            "head",
            "entries",
            "removed",
            "skipped",
            "counts"
        ]
    );
    assert_eq!(
        changed["$schema"],
        "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/changed-v1.json"
    );
    assert_eq!(changed["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(changed["name_scheme"], 1);
    assert_eq!(changed["threshold"].as_f64(), Some(30.0));
    let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    assert_eq!(
        changed["base"],
        json!({"rev": "main", "commit": b, "merge_base": a, "merge_base_count": 1, "shallow": false})
    );
    assert_eq!(
        keys(&member(&raw, "base")),
        ["rev", "commit", "merge_base", "merge_base_count", "shallow"]
    );
    assert_eq!(changed["head"], json!({"commit": c, "dirty": true}));
}

#[test]
fn the_changed_object_records_each_entry_in_schema_order() {
    let raw = recorded_raw();
    let changed = recorded();
    let entries = member(&raw, "entries");
    let legacy = &changed["entries"][0];
    assert_eq!(
        keys(&element(&entries, 0)),
        [
            "file",
            "function",
            "line",
            "end_line",
            "cyclomatic",
            "coverage",
            "crap",
            "change",
            "base_line",
            "base_cyclomatic",
            "cyclomatic_delta",
            "verdict",
            "reason"
        ]
    );
    assert_eq!(
        (
            &legacy["file"],
            &legacy["function"],
            &legacy["line"],
            &legacy["end_line"]
        ),
        (
            &json!("src/app.ts"),
            &json!("legacy"),
            &json!(1),
            &json!(13)
        )
    );
    assert_eq!(
        (
            &legacy["cyclomatic"],
            &legacy["base_cyclomatic"],
            &legacy["cyclomatic_delta"]
        ),
        (&json!(11), &json!(10), &json!(1))
    );
    assert_eq!(
        (&legacy["change"], &legacy["verdict"]),
        (&json!("modified"), &json!("fail"))
    );
    assert_eq!(
        legacy["reason"],
        "complexity rose from 10 to 11, CRAP 132.0 above 30"
    );
    assert_eq!(legacy["coverage"].as_f64(), Some(0.0));
    assert_eq!(legacy["crap"].as_f64(), Some(132.0));
}

#[test]
fn the_changed_object_records_new_entries_removals_skips_and_counts() {
    let raw = recorded_raw();
    let changed = recorded();
    let entries = member(&raw, "entries");
    let fresh = &changed["entries"][1];
    assert_eq!(
        keys(&element(&entries, 1)),
        [
            "file",
            "function",
            "line",
            "end_line",
            "cyclomatic",
            "coverage",
            "crap",
            "change",
            "verdict",
            "reason"
        ]
    );
    assert_eq!(
        (&fresh["function"], &fresh["change"]),
        (&json!("fresh"), &json!("new"))
    );
    assert_eq!(
        (&fresh["verdict"], &fresh["reason"]),
        (&json!("pass"), &json!("CRAP 6.0 at or below 30"))
    );
    assert_eq!(
        changed["removed"],
        json!([{"file": "src/app.ts", "function": "gone", "base_line": 14, "base_cyclomatic": 3}])
    );
    assert_eq!(
        changed["skipped"],
        json!([{"path": "src/dist/x.ts", "reason": "excluded"}])
    );
    assert_eq!(
        changed["counts"],
        json!({"touched": 2, "new": 1, "ambiguous": 0, "modified": 1, "worse": 1, "fail": 1, "over": 0,
               "allowed": 0, "missing_skipped": 0, "coverage_null": 0})
    );
    assert_eq!(
        keys(&member(&raw, "counts")),
        [
            "touched",
            "new",
            "ambiguous",
            "modified",
            "worse",
            "fail",
            "over",
            "allowed",
            "missing_skipped",
            "coverage_null"
        ]
    );
}

#[test]
fn a_moved_or_ambiguous_entry_names_its_base_file_or_candidates() {
    let schema = common::compile("schemas/crapts/changed-v1.json");
    let outer = |argument: &str| {
        format!(
            "function outer(x) {{\n  class K {{\n    @dec({argument}) m() {{}}\n  }}\n  return 0\n}}\n"
        )
    };
    let base = analyzed("src/old.ts", &outer("x"), Side::Base);
    let head = analyzed("src/new.ts", &outer("x ? 1 : 2"), Side::Head);
    let hooks_base = analyzed(
        "src/h.ts",
        &format!("{}{}", callback(5, "a"), callback(15, "b")),
        Side::Base,
    );
    let hooks_head = analyzed("src/h.ts", &callback(12, "c"), Side::Head);
    let files = [
        (
            base.as_slice(),
            &[][..],
            Edits::Hunks {
                hunks: &[],
                lines: &GitLines::LF_ONLY,
            },
        ),
        (&[][..], head.as_slice(), Edits::Added),
        (hooks_base.as_slice(), hooks_head.as_slice(), Edits::Added),
    ];
    let scores: Vec<_> = head
        .iter()
        .chain(&hooks_head)
        .map(|row| score(row, Some(0.0), 0.0))
        .collect();
    let judged = judge_files(&files, &scores, &[]);
    let skipped = [
        Skipped {
            path: "src/z.ts".to_owned(),
            reason: SkipReason::Symlink,
        },
        Skipped {
            path: "src/a.ts".to_owned(),
            reason: SkipReason::OutsidePath,
        },
    ];
    let section = ChangedSection::new(&comparison(), &judged, &skipped);
    let changed: Value = serde_json::from_str(section.json().get()).unwrap();
    assert!(schema.is_valid(&changed), "{changed:#}");
    let hook = &changed["entries"][0];
    assert_eq!(hook["change"], "ambiguous");
    assert_eq!(
        hook["candidates"],
        json!([{"function": "useEffect()", "line": 1, "cyclomatic": 5},
               {"function": "useEffect()#2", "line": 8, "cyclomatic": 15}])
    );
    let moved = &changed["entries"][1];
    assert_eq!(moved["function"], "outer");
    assert_eq!(
        (&moved["file"], &moved["base_file"]),
        (&json!("src/new.ts"), &json!("src/old.ts"))
    );
    assert_eq!(moved["base_line"], 1);
    assert_eq!(
        (
            &moved["base_cyclomatic"],
            &moved["cyclomatic"],
            &moved["cyclomatic_delta"]
        ),
        (&json!(1), &json!(2), &json!(1))
    );
    assert_eq!(
        changed["skipped"][0],
        json!({"path": "src/a.ts", "reason": "outside-path"})
    );
    assert_eq!(changed["skipped"][1]["reason"], "symlink");
    assert_eq!(section.failures(), Some(1));
    assert_eq!(section.json_key(), "changed");
    assert_eq!(section.placement(), Placement::Lead);
}

const CRAPTS: Tool = Tool {
    policy: Policy {
        envelope: EnvelopeKind::CraptsV1,
        pairing: PairPolicy::FileFunction,
        fail_above_counts: Population::All,
        summary_formats: &[Format::Human, Format::Markdown, Format::PrComment],
        signal_detail_hint: None,
        signal_slice_hint: None,
        tie_order: TieOrder::FileFunctionLine,
        notice_spacing: NoticeSpacing::Adjacent,
    },
    name: "crapts",
    version: env!("CARGO_PKG_VERSION"),
    info_uri: "https://example.test/crapts",
    schemas: Schemas {
        report: "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/report-v1.json",
        delta: "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/delta-v1.json",
    },
    comment_marker: "<!-- crapts-report -->",
    baseline_hint: "crapts --format json",
};

struct Everything;

impl Scope for Everything {
    fn keeps(
        &self,
        _: &Path,
    ) -> bool {
        true
    }
}

fn report(
    baseline: Option<&PreparedBaseline>,
    sections: &[&dyn Section],
) -> Value {
    let allow = AllowSet::compile(&[]).unwrap();
    let signals = SignalSettings::default();
    let settings = Settings {
        allow: &allow,
        min: None,
        top: None,
        sort: SortOrder::Crap,
        threshold: 30.0,
        epsilon: DEFAULT_EPSILON,
        signals: &signals,
        fail_above: false,
        fail_regression: false,
        format: Format::Json,
        summary: false,
        show_unchanged: false,
        uncovered_hints: false,
        width: None,
        links: None,
        pr_comment_marker: None,
        repo_prefix: None,
        cwd: Path::new(""),
        workspace_root: None,
        fail_sections: false,
    };
    let row = CrapEntry {
        file: "src/app.ts".into(),
        function: "legacy".to_owned(),
        line: 1,
        cyclomatic: 11.0,
        coverage: Some(0.0),
        crap: 132.0,
        ..CrapEntry::default()
    };
    let mut out = Vec::new();
    run::run(
        &CRAPTS,
        &settings,
        Analysis {
            entries: vec![row],
            diagnostics: Some(ScopeDiagnostics {
                analyzed_files: 0,
                lcov_files: 0,
                matched_files: 0,
                source_only: StrayFiles::from_raw_spellings(&[]),
                lcov_only: StrayFiles::from_raw_spellings(&[]),
            }),
            scope: &Everything,
            coverage_kind: Some(CoverageKind::Lines),
            notices: &[],
        },
        baseline,
        sections,
        &RenderExtras::default(),
        &mut out,
    )
    .unwrap();
    serde_json::from_slice(&out).unwrap()
}

#[test]
fn both_outer_schemas_bind_the_changed_slot_to_changed_v1_offline() {
    let report_schema = common::compile("schemas/crapts/report-v1.json");
    let delta_schema = common::compile("schemas/crapts/delta-v1.json");
    let base = format!("{}\n{}", func("legacy", 10), func("gone", 3));
    let head = format!("{}\n{}", func("legacy", 11), func("fresh", 2));
    let pair = Pair::new("src/app.ts", &base, &head);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let section = ChangedSection::new(&comparison(), &judged, &[]);
    let dir = tempfile::tempdir().unwrap();
    let saved = dir.path().join("base.json");
    std::fs::write(&saved, report(None, &[]).to_string()).unwrap();
    let loaded = load_crapts_baseline(&saved, &CRAPTS, CoverageKind::Lines).unwrap();
    let allow = AllowSet::compile(&[]).unwrap();
    let prepared = BaselineFilter::new(&Everything, &allow).prepare_crapts(loaded);
    for (baseline, schema) in [(None, &report_schema), (Some(&prepared), &delta_schema)] {
        let mut with = report(baseline, &[&section]);
        let without = report(baseline, &[]);
        // Then both validate, since a run without --base writes no changed member
        assert!(schema.is_valid(&with), "{with:#}");
        assert!(schema.is_valid(&without), "{without:#}");
        assert!(without.get("changed").is_none());
        with["changed"].as_object_mut().unwrap().remove("counts");
        assert!(!schema.is_valid(&with));
    }
}

#[test]
fn the_section_reports_the_fail_count_as_its_failures() {
    let head = analyzed(
        "src/n.ts",
        &format!("{}\n{}", func("one", 6), func("two", 6)),
        Side::Head,
    );
    let scores: Vec<_> = head.iter().map(|row| score(row, Some(0.0), 0.0)).collect();
    for (rows, fail) in [(&head[..0], 0), (&head[..], 2)] {
        let files = [(&[][..], rows, Edits::Added)];
        let judged = judge_at(&files, &scores, &[], 30.0);
        assert_eq!(judged.counts.fail, fail);
        let section = ChangedSection::new(&comparison(), &judged, &[]);
        assert_eq!(section.failures(), Some(fail));
    }
}

#[test]
fn the_section_counts_over_rows_as_failures_only_under_fail_changed_over() {
    let edited = |name: &str, cc| func(name, cc).replace("return 3\n", "return 33\n");
    let base = [func("a", 8), func("b", 7), func("c", 7)].join("\n");
    let head = [func("a", 9), edited("b", 7), edited("c", 7)].join("\n");
    let pair = Pair::new("src/o.ts", &base, &head);
    let judged = pair.judged(&pair.uncovered(), &[]);
    assert_eq!((judged.counts.fail, judged.counts.over), (1, 2));
    let section = |fail_changed_over| {
        let presentation = Presentation {
            fail_changed_over,
            ..Presentation::default()
        };
        ChangedSection::presented(&comparison(), &judged, &[], presentation)
    };
    let (lenient, strict) = (section(false), section(true));
    assert_eq!(lenient.failures(), Some(1));
    assert_eq!(strict.failures(), Some(3));
    assert_eq!(lenient.json().get(), strict.json().get());
}

#[test]
fn min_and_top_select_shown_entries_as_they_select_report_rows() {
    let head = format!("{}\n{}\n{}", func("a", 2), func("b", 6), func("c", 6));
    let pair = Pair::new("src/p.ts", "", &head);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let shown = |top, min| {
        let section = ChangedSection::presented(
            &comparison(),
            &judged,
            &[],
            Presentation {
                top,
                min,
                ..Presentation::default()
            },
        );
        let changed: Value = serde_json::from_str(section.json().get()).unwrap();
        assert_eq!(changed["counts"]["touched"], 3);
        changed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["function"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(shown(None, None), ["a", "b", "c"]);
    assert_eq!(shown(None, Some(6.0)), ["a", "b", "c"]);
    assert_eq!(shown(None, Some(6.5)), ["b", "c"]);
    assert_eq!(shown(Some(1), None), ["b"]);
    assert_eq!(shown(Some(3), None), ["a", "b", "c"]);
    assert_eq!(shown(Some(1), Some(6.5)), ["b"]);
}

#[test]
fn top_breaks_score_ties_by_file_function_and_line_as_the_core_does() {
    let head = format!("{}\n{}", func("zed", 2), func("abe", 2));
    let pair = Pair::new("src/p.ts", "", &head);
    let judged = pair.judged(&pair.uncovered(), &[]);
    let presentation = Presentation {
        top: Some(1),
        ..Presentation::default()
    };
    let section = ChangedSection::presented(&comparison(), &judged, &[], presentation);
    let changed: Value = serde_json::from_str(section.json().get()).unwrap();
    assert_eq!(changed["entries"][0]["function"], "abe");
}

#[test]
fn a_row_limit_never_lifts_the_pr_comment_cap() {
    let head: Vec<String> = (1..=30).map(|i| func(&format!("f{i:02}"), 6)).collect();
    let pair = Pair::new("src/many.ts", "", &head.join("\n"));
    let judged = pair.judged(&pair.uncovered(), &[]);
    let section = ChangedSection::new(&comparison(), &judged, &[]);
    let rows = |section: &dyn Section, format| {
        let mut out = Vec::new();
        section.write(format, &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("| fail"))
            .count()
    };
    assert_eq!(section.shown_rows(), 30);
    assert_eq!(rows(&section, Format::PrComment), 25);
    assert_eq!(rows(&section.with_row_limit(30), Format::PrComment), 25);
    let cut = section.with_row_limit(7);
    assert_eq!(rows(&cut, Format::PrComment), 7);
    assert_eq!(rows(&cut, Format::Markdown), 30);
    for (limit, expected) in [(2, 2), (10, 7)] {
        let mut out = Vec::new();
        cut.write_pr_comment(limit, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap().matches("| fail |").count(),
            expected
        );
    }
    assert_eq!(cut.json().get(), section.json().get());
    assert_eq!(cut.json_key(), "changed");
    assert_eq!(section.failures(), Some(30));
    assert_eq!(cut.failures(), Some(30));
    assert_eq!(cut.placement(), Placement::Lead);
}

#[test]
fn the_published_threshold_is_the_one_the_verdicts_used() {
    let head = analyzed("src/n.ts", &func("fresh", 6), Side::Head);
    let files = [(&[][..], head.as_slice(), Edits::Added)];
    let scores = [score(&head[0], Some(0.0), 0.0)];
    for (threshold, verdict) in [(42.0, "pass"), (41.5, "fail")] {
        let judged = judge_at(&files, &scores, &[], threshold);
        let section = ChangedSection::new(&comparison(), &judged, &[]);
        let changed: Value = serde_json::from_str(section.json().get()).unwrap();
        assert_eq!(changed["threshold"].as_f64(), Some(threshold));
        assert_eq!(changed["entries"][0]["verdict"], verdict);
    }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(Threshold::new(value), None);
    }
}

mod cli {
    use std::fmt::Write as _;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{callback, common, element, func, keys, member};

    #[test]
    fn s42_unmeasured_changed_gate_uses_the_selected_missing_policy() {
        let repo = Repo::init();
        repo.commit("baseline");
        repo.write(
            "added.ts",
            "function added(x){if(x)a();if(x)b();if(x)c();if(x)d();if(x)e();return x}",
        );
        for (policy, score, code) in [("pessimistic", 42.0, 1), ("optimistic", 6.0, 0)] {
            let out = repo.run_in(
                &repo.root(),
                &[
                    "--duplicates",
                    "--base",
                    "main",
                    "--fail-changed",
                    "--format",
                    "json",
                    "--missing",
                    policy,
                ],
            );
            common::check(&out, code);
            let doc = common::validated_report(&out.stdout);
            assert_eq!(doc["duplicate_context"]["repo_prefix"], "");
            assert_eq!(doc["entries"][0]["crap"], score);
            let notice = format!("No coverage supplied. Scores use the {policy} missing policy.");
            assert_eq!(doc["notices"], json!([notice]));
            assert_eq!(
                String::from_utf8(out.stderr).unwrap(),
                format!("warning: {notice}\n")
            );
        }
    }

    #[test]
    fn a_line_terminator_git_does_not_split_on_keeps_the_hunk_over_the_new_function() {
        const ADDED: &str =
            "function added(x){if(x)a();if(x)b();if(x)c();if(x)d();if(x)e();return x}\n";
        for separator in ["\n", "\r\n", "\r", "\u{2028}", "\u{2029}"] {
            let base = format!("const s = 1{separator}export function keep(x) {{ return x }}\n");
            let repo = Repo::with(&[(".gitattributes", "*.ts -text\n"), ("src/app.ts", &base)]);
            repo.write("src/app.ts", format!("{base}{ADDED}"));
            let out = repo.run_in(
                &repo.root(),
                &[
                    "--duplicates",
                    "--base",
                    "main",
                    "--fail-changed",
                    "--format",
                    "json",
                    "--missing",
                    "pessimistic",
                ],
            );
            common::check(&out, 1);
            let changed = &report_of(&out.stdout)["changed"];
            assert_eq!(
                names(&changed["entries"]),
                ["src/app.ts::added"],
                "{separator:?}"
            );
            let added = &changed["entries"][0];
            assert_eq!(
                (&added["change"], &added["verdict"], &added["line"]),
                (&json!("new"), &json!("fail"), &json!(3)),
                "{separator:?}"
            );
        }
    }

    #[cfg(unix)]
    const CR_TO_LF: &str = "tr '\\015' '\\012'";

    /// The standard repository with `attributes` at B and `filter.<driver>.clean`
    /// set to `clean`.
    #[cfg(unix)]
    fn filtered(
        attributes: &str,
        driver: &str,
        clean: &str,
    ) -> Repo {
        let repo = Repo::with(&[
            (".gitattributes", attributes),
            ("src/app.ts", &app(6, 2, 1)),
        ]);
        repo.git(&["config", &format!("filter.{driver}.clean"), clean]);
        repo
    }

    // Filter commands run through the shell, which Windows runners lack.
    #[cfg(unix)]
    #[test]
    fn a_clean_filter_that_splits_a_line_keeps_the_hunk_over_the_new_function() {
        const FRESH: &str = "export function fresh(x: number) { if (x === 1) return 1; \
            if (x === 2) return 2; if (x === 3) return 3; if (x === 4) return 4; \
            if (x === 5) return 5; return 0 }\n";
        let states: [(_, fn(&Repo)); 3] = [
            ("unstaged", |_| {}),
            ("committed on feat", |r| r.commit("H")),
            ("left untracked", |r| {
                r.git(&["rm", "-q", "--cached", "src/app.ts"]);
            }),
        ];
        for (state, reach) in states {
            let repo = filtered("*.ts -text filter=cr\n", "cr", CR_TO_LF);
            // The filter turns this CR back into the LF the base has, so Git
            // counts one more line before `fresh` than the file holds.
            let head = format!("{}{FRESH}", app(6, 2, 1).replacen('\n', "\r", 1));
            repo.write("src/app.ts", head);
            reach(&repo);
            let report = repo.report(&["--fail-changed"], 1);
            let changed = &report["changed"];
            assert_eq!(names(&changed["entries"]), ["src/app.ts::fresh"], "{state}");
            let fresh = &changed["entries"][0];
            assert_eq!(
                (
                    &fresh["change"],
                    &fresh["line"],
                    &fresh["verdict"],
                    &fresh["reason"]
                ),
                (
                    &json!("new"),
                    &json!(19),
                    &json!("fail"),
                    &json!("new function, CRAP 42.0 above 30")
                ),
                "{state}"
            );
        }
    }

    fn renamed_class_under(
        repo: &Repo,
        working: &str,
    ) {
        repo.write("src/k.ts", working);
        let report = repo.report(&["--fail-changed"], 0);
        let changed = &report["changed"];
        assert_eq!(changed["entries"], json!([]), "{working:?}");
        assert_eq!(changed["counts"]["touched"], 0, "{working:?}");
        assert_eq!(
            names(&changed["removed"]),
            ["src/k.ts::A::m", "src/k.ts::A::n"],
            "{working:?}"
        );
    }

    #[test]
    fn a_class_rename_under_a_line_ending_or_content_conversion_leaves_unchanged_methods_out_of_the_gate()
     {
        let lf = "class A {\n  m() { return 1 }\n  n() { return 1 }\n}\n";
        let crlf = lf.replace('\n', "\r\n");
        // The index holds CR, so autocrlf keeps the endings it would
        // otherwise convert.
        let repo = Repo::with(&[("src/k.ts", &crlf)]);
        repo.git(&["config", "core.autocrlf", "true"]);
        renamed_class_under(&repo, &crlf.replacen("class A", "class B", 1));

        // Filter commands run through the shell, which Windows runners lack.
        #[cfg(unix)]
        {
            let repo = Repo::with(&[
                (".gitattributes", "*.ts -text filter=tab\n"),
                ("src/k.ts", lf),
            ]);
            repo.git(&["config", "filter.tab.clean", "tr '\\011' ' '"]);
            renamed_class_under(
                &repo,
                "class B {\n\t\tm() { return 1 }\n\t\tn() { return 1 }\n}\n",
            );

            // The filter splits the declaration at the vertical tab and
            // `text` drops every CR, so only the CR differs on the
            // other lines.
            let repo = Repo::with(&[
                (".gitattributes", "*.ts text filter=vt\n"),
                ("src/k.ts", lf),
            ]);
            repo.git(&["config", "filter.vt.clean", "tr '\\013' '\\012'"]);
            renamed_class_under(&repo, &crlf.replacen("class A ", "class B\u{b}", 1));
        }
    }

    #[test]
    fn line_endings_that_differ_only_in_cr_keep_the_hunk_over_the_new_function() {
        const FRESH: &str = "export function fresh(x: number) { if (x === 1) return 1; \
            if (x === 2) return 2; if (x === 3) return 3; if (x === 4) return 4; \
            if (x === 5) return 5; return 0 }";
        const KEEP: &str = "export function keep(x: number) { return x }";
        let repo = Repo::with(&[
            (".gitattributes", "*.ts text\n"),
            ("src/app.ts", &format!("// c\n// c\n// c\n{KEEP}\n")),
        ]);
        repo.write(
            "src/app.ts",
            format!("// c\r\n{FRESH}\r\n// c\n// c\r\n{KEEP}\n"),
        );
        let report = repo.report(&["--fail-changed"], 1);
        let changed = &report["changed"];
        assert_eq!(names(&changed["entries"]), ["src/app.ts::fresh"]);
        let fresh = &changed["entries"][0];
        assert_eq!(
            (
                &fresh["change"],
                &fresh["line"],
                &fresh["verdict"],
                &fresh["reason"]
            ),
            (
                &json!("new"),
                &json!(2),
                &json!("fail"),
                &json!("new function, CRAP 42.0 above 30")
            )
        );
    }

    /// `std::env::temp_dir` takes `TMPDIR` as given, and Git runs from the
    /// worktree root, not from the command's directory.
    #[cfg(unix)]
    #[test]
    fn a_relative_tmpdir_works_from_a_subdirectory() {
        const FRESH: &str = "export function fresh(x: number) { if (x === 1) return 1; \
            if (x === 2) return 2; if (x === 3) return 3; if (x === 4) return 4; \
            if (x === 5) return 5; return 0 }\n";
        let repo = filtered("*.ts -text filter=cr\n", "cr", CR_TO_LF);
        repo.write(
            "src/app.ts",
            format!("{}{FRESH}", app(6, 2, 1).replacen('\n', "\r", 1)),
        );
        repo.uncovered();
        fs::create_dir(repo.root().join("../tmp")).unwrap();
        let out = repo
            .crapts(&repo.root().join("src"))
            .env("TMPDIR", "../../tmp")
            .args([
                "--coverage",
                "../cov.info",
                "--base",
                "main",
                "--format",
                "json",
                "--fail-changed",
            ])
            .output()
            .unwrap();
        common::check(&out, 1);
        let changed = &report_of(&out.stdout)["changed"];
        // Rows stay relative to the invocation directory.
        assert_eq!(names(&changed["entries"]), ["app.ts::fresh"]);
        assert_eq!(changed["entries"][0]["line"], json!(19));
        let tmp: Vec<_> = fs::read_dir(repo.root().join("../tmp")).unwrap().collect();
        assert!(tmp.is_empty(), "{tmp:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_that_the_clean_filter_removes_selects_nothing() {
        let repo = filtered("*.ts -text filter=dbg\n", "dbg", "sed '/DEBUG/d'");
        let head = app(6, 2, 1).replacen("{\n", "{\n  if (x === 99) return 99 // DEBUG\n", 1);
        repo.write("src/app.ts", head);
        let report = repo.report(&["--fail-changed"], 0);
        let changed = &report["changed"];
        assert_eq!(changed["entries"], json!([]));
        assert_eq!(changed["removed"], json!([]));
        assert_eq!(changed["skipped"], json!([]));
        assert_eq!(changed["counts"]["touched"], 0);
        let hot = report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["function"] == "hot")
            .expect("a hot row");
        assert_eq!(hot["cyclomatic"], 7);
    }

    #[test]
    fn an_edited_file_holding_no_function_reports_no_row_and_no_skip() {
        let repo = Repo::with(&[
            ("src/app.ts", &app(6, 2, 1)),
            ("src/data.ts", "export const x = 1\n"),
        ]);
        repo.write("src/data.ts", "export const x = 2\n");
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["entries"]), [] as [String; 0]);
        assert_eq!(changed["skipped"], json!([]));
        assert_eq!(changed["counts"]["touched"], 0);
    }

    const SIDE_FILES: &str =
        "cov.info\nbase.json\n.crapts.toml\nout.json\nreport.json\nfresh.json\nout.sarif\n";

    pub(super) fn app(
        hot: usize,
        edge: usize,
        cold: usize,
    ) -> String {
        format!(
            "{}\n{}\n{}\n",
            func("hot", hot),
            func("edge", edge),
            func("cold", cold)
        )
    }

    pub(super) fn line_of(
        source: &str,
        name: &str,
    ) -> usize {
        let needle = format!("function {name}(");
        source
            .lines()
            .position(|line| line.contains(&needle))
            .unwrap_or_else(|| panic!("no {name} in {source}"))
            + 1
    }

    /// A scratch repository whose git calls, and the command's, read no user
    /// or system configuration.
    pub(super) struct Repo {
        dir: TempDir,
    }

    impl Repo {
        pub(super) fn bare() -> Self {
            let dir = TempDir::new().unwrap();
            fs::create_dir(dir.path().join("repo")).unwrap();
            Self { dir }
        }

        pub(super) fn init() -> Self {
            let repo = Self::bare();
            repo.git(&["init", "-q", "-b", "main"]);
            repo.exclude_side_files();
            repo
        }

        /// `main` at B with `src/app.ts`, and `feat` checked out at B.
        pub(super) fn standard() -> Self {
            Self::with(&[("src/app.ts", &app(6, 2, 1))])
        }

        pub(super) fn with(files: &[(&str, &str)]) -> Self {
            let repo = Self::init();
            for (path, text) in files {
                repo.write(path, text);
            }
            repo.commit("B");
            repo.git(&["checkout", "-q", "-b", "feat"]);
            repo
        }

        fn exclude_side_files(&self) {
            let info = self.root().join(".git/info");
            fs::create_dir_all(&info).unwrap();
            fs::write(info.join("exclude"), SIDE_FILES).unwrap();
        }

        pub(super) fn root(&self) -> PathBuf {
            self.dir.path().join("repo")
        }

        #[expect(
            clippy::unused_self,
            reason = "kept beside the other repository helpers; isolation needs no per-repository state"
        )]
        fn command(
            &self,
            program: &Path,
            dir: &Path,
        ) -> Command {
            let mut command = Command::new(program);
            common::isolate_git(&mut command)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
            command
        }

        pub(super) fn git_in(
            &self,
            dir: &Path,
            args: &[&str],
        ) -> String {
            let output = self
                .command(Path::new("git"), dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        pub(super) fn git(
            &self,
            args: &[&str],
        ) -> String {
            self.git_in(&self.root(), args)
        }

        pub(super) fn git_status(
            &self,
            args: &[&str],
        ) -> bool {
            self.command(Path::new("git"), &self.root())
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        }

        pub(super) fn rev(
            &self,
            rev: &str,
        ) -> String {
            self.git(&["rev-parse", rev]).trim().to_owned()
        }

        pub(super) fn write(
            &self,
            path: &str,
            contents: impl AsRef<[u8]>,
        ) {
            let path = self.root().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        pub(super) fn read(
            &self,
            path: &str,
        ) -> String {
            fs::read_to_string(self.root().join(path)).unwrap()
        }

        #[cfg(unix)]
        pub(super) fn remove(
            &self,
            path: &str,
        ) {
            fs::remove_file(self.root().join(path)).unwrap();
        }

        #[cfg(unix)]
        pub(super) fn symlink(
            &self,
            target: &str,
            path: &str,
        ) {
            let path = self.root().join(path);
            if path.symlink_metadata().is_ok() {
                fs::remove_file(&path).unwrap();
            }
            std::os::unix::fs::symlink(target, path).unwrap();
        }

        pub(super) fn commit(
            &self,
            message: &str,
        ) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        }

        pub(super) fn uncovered(&self) {
            let mut text = String::new();
            let mut pending = vec![self.root()];
            while let Some(dir) = pending.pop() {
                for entry in fs::read_dir(dir).unwrap() {
                    let entry = entry.unwrap();
                    let kind = entry.file_type().unwrap();
                    let path = entry.path();
                    if kind.is_dir() && entry.file_name() != ".git" {
                        pending.push(path);
                    } else if kind.is_file()
                        && path.extension().is_some_and(|e| {
                            ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"]
                                .iter()
                                .any(|supported| e == *supported)
                        })
                    {
                        let bytes = fs::read(&path).unwrap();
                        let lines = bytes.split(|&b| b == b'\n').count();
                        let name = path.strip_prefix(self.root()).unwrap();
                        writeln!(text, "SF:{}", name.display()).unwrap();
                        for line in 1..=lines {
                            writeln!(text, "DA:{line},0").unwrap();
                        }
                        text.push_str("end_of_record\n");
                    }
                }
            }
            self.write("cov.info", text);
        }

        pub(super) fn crapts(
            &self,
            dir: &Path,
        ) -> Command {
            let mut command = self.command(Path::new(env!("CARGO_BIN_EXE_crapts")), dir);
            for key in [
                "GITHUB_REPOSITORY",
                "GITHUB_SERVER_URL",
                "GITHUB_SHA",
                "NO_COLOR",
                "FORCE_COLOR",
                "COLUMNS",
            ] {
                command.env_remove(key);
            }
            command
        }

        pub(super) fn run_in(
            &self,
            dir: &Path,
            args: &[&str],
        ) -> Output {
            self.crapts(dir).args(args).output().unwrap()
        }

        /// The command with a `git` on `PATH` that records each call, so a
        /// refusal can be shown to come before any Git work.
        #[cfg(unix)]
        pub(super) fn run_without_git(
            &self,
            args: &[&str],
        ) -> Output {
            use std::os::unix::fs::PermissionsExt;
            let bin = self.dir.path().join("bin");
            fs::create_dir_all(&bin).unwrap();
            let log = self.dir.path().join("git.log");
            let git = bin.join("git");
            fs::write(
                &git,
                format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", log.display()),
            )
            .unwrap();
            fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
            let out = self
                .crapts(&self.root())
                .env("PATH", &bin)
                .args(args)
                .output()
                .unwrap();
            assert!(
                !log.exists(),
                "git ran: {}",
                fs::read_to_string(&log).unwrap()
            );
            out
        }

        /// The command with a `git` on `PATH` that records each call and then
        /// runs `body`, with `$git` naming the real one, and the recorded
        /// argument lists. The command is killed and the test fails after
        /// `limit`.
        #[cfg(unix)]
        pub(super) fn run_logging_git(
            &self,
            body: &str,
            limit: std::time::Duration,
            args: &[&str],
        ) -> (Output, String) {
            use std::os::unix::fs::PermissionsExt;
            let quote =
                |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', r"'\''"));
            let path = std::env::var_os("PATH").unwrap();
            let real = std::env::split_paths(&path)
                .map(|dir| dir.join("git"))
                .find(|git| git.is_file())
                .expect("git on PATH");
            let bin = self.dir.path().join("logging-bin");
            fs::create_dir_all(&bin).unwrap();
            let log = self.dir.path().join("git-calls.log");
            let git = bin.join("git");
            fs::write(
                &git,
                format!(
                    "#!/bin/sh\nlog={}\ngit={}\nprintf '%s\\n' \"$*\" >> \"$log\"\n{body}\n",
                    quote(&log),
                    quote(&real)
                ),
            )
            .unwrap();
            fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
            // A script written moments before may still be busy for `exec`
            // while another test thread forks.
            let ready = (0..100).any(|_| {
                let ran = Command::new(&git)
                    .arg("--version")
                    .output()
                    .is_ok_and(|out| out.status.success());
                if !ran {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                ran
            });
            assert!(ready, "{} never ran", git.display());
            fs::remove_file(&log).unwrap();
            let mut paths = vec![bin];
            paths.extend(std::env::split_paths(&path));
            let child = self
                .crapts(&self.root())
                .env("PATH", std::env::join_paths(paths).unwrap())
                .args(args)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id().to_string();
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(child.wait_with_output());
            });
            let Ok(out) = finished.recv_timeout(limit) else {
                let _ = Command::new("kill").args(["-9", &pid]).status();
                panic!("crapts still running after {limit:?}");
            };
            (out.unwrap(), fs::read_to_string(&log).unwrap())
        }

        pub(super) fn run(
            &self,
            extra: &[&str],
        ) -> Output {
            self.uncovered();
            let args = [
                &[
                    "--coverage",
                    "cov.info",
                    "--base",
                    "main",
                    "--format",
                    "json",
                ][..],
                extra,
            ]
            .concat();
            self.run_in(&self.root(), &args)
        }

        pub(super) fn report(
            &self,
            extra: &[&str],
            code: i32,
        ) -> Value {
            let out = self.run(extra);
            common::check(&out, code);
            report_of(&out.stdout)
        }

        pub(super) fn changed(
            &self,
            extra: &[&str],
        ) -> Value {
            self.report(extra, 0)["changed"].clone()
        }
    }

    pub(super) fn report_of(stdout: &[u8]) -> Value {
        let doc: Value = serde_json::from_slice(stdout).unwrap();
        if doc.get("regression_gate").is_some() {
            common::validated_delta(stdout)
        } else {
            common::validated_report(stdout)
        }
    }

    pub(super) fn names(entries: &Value) -> Vec<String> {
        entries
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                format!(
                    "{}::{}",
                    e["file"].as_str().unwrap(),
                    e["function"].as_str().unwrap()
                )
            })
            .collect()
    }

    fn stderr(out: &Output) -> String {
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn refused(out: &Output) -> String {
        common::check(out, 2);
        assert_eq!(out.stdout.as_slice(), b"", "{}", stderr(out));
        stderr(out)
    }

    fn contains_all(
        text: &str,
        words: &[&str],
    ) {
        for word in words {
            assert!(text.contains(word), "{word:?} not in {text}");
        }
    }

    #[test]
    fn the_base_reservation_is_gone() {
        let repo = Repo::standard();
        repo.uncovered();
        for gate in [&[][..], &["--fail-changed"]] {
            let args = [&["--coverage", "cov.info", "--base", "HEAD"][..], gate].concat();
            let out = repo.run_in(&repo.root(), &args);
            common::check(&out, 0);
            assert_ne!(out.stdout.len(), 0);
            assert!(!stderr(&out).contains("--base is not implemented yet"));
        }
    }

    #[test]
    fn only_the_pull_requests_own_edits_select_functions() {
        let repo = Repo::standard();
        let b = repo.rev("HEAD");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("src/app.ts", app(6, 2, 3));
        repo.commit("T");
        repo.git(&["checkout", "-q", "feat"]);
        repo.write("src/app.ts", app(6, 3, 1));
        repo.commit("edge");
        repo.write("src/app.ts", app(7, 2, 1));
        repo.write("src/extra.ts", func("extra", 2));
        let changed = repo.changed(&[]);
        assert_eq!(
            names(&changed["entries"]),
            ["src/app.ts::hot", "src/extra.ts::extra"]
        );
        let hot = &changed["entries"][0];
        assert_eq!(
            (&hot["change"], &hot["base_cyclomatic"], &hot["cyclomatic"]),
            (&json!("modified"), &json!(6), &json!(7))
        );
        assert_eq!(changed["entries"][1]["change"], "new");
        assert_eq!(changed["base"]["merge_base"], b);
        assert_eq!(changed["head"]["dirty"], true);
    }

    #[test]
    fn a_revision_that_descends_from_head_compares_only_working_tree_edits() {
        let repo = Repo::standard();
        repo.git(&["checkout", "-q", "-b", "ahead"]);
        repo.write("src/app.ts", app(6, 2, 2));
        repo.commit("ahead");
        repo.git(&["checkout", "-q", "feat"]);
        repo.write("src/app.ts", app(7, 2, 1));
        repo.uncovered();
        let out = repo.run_in(
            &repo.root(),
            &[
                "--coverage",
                "cov.info",
                "--base",
                "ahead",
                "--format",
                "json",
            ],
        );
        common::check(&out, 0);
        let changed = &report_of(&out.stdout)["changed"];
        assert_eq!(changed["base"]["merge_base"], repo.rev("HEAD"));
        assert_eq!(names(&changed["entries"]), ["src/app.ts::hot"]);
    }

    #[test]
    fn a_merge_checkout_is_compared_and_scored_as_checked_out() {
        let repo = Repo::standard();
        repo.write("src/app.ts", app(7, 2, 1));
        repo.commit("P");
        let p = repo.rev("HEAD");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("src/app.ts", app(6, 2, 3));
        repo.commit("T");
        repo.git(&["checkout", "-q", "--detach", &p]);
        repo.git(&["merge", "-q", "--no-ff", "-m", "X", "main"]);
        let x = repo.rev("HEAD");
        let report = repo.report(&[], 0);
        let changed = &report["changed"];
        assert_eq!(changed["base"]["merge_base"], repo.rev("main"));
        assert_eq!(changed["head"]["commit"], x);
        assert_ne!(x, p);
        assert_eq!(changed["head"]["dirty"], false);
        assert_eq!(names(&changed["entries"]), ["src/app.ts::hot"]);
        assert_eq!(changed["entries"][0]["base_cyclomatic"], 6);
        assert_eq!(changed["entries"][0]["cyclomatic"], 7);
        let cold = report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["function"] == "cold")
            .unwrap();
        assert_eq!(cold["cyclomatic"], 3);
        let at_p = repo.git(&["show", &format!("{p}:src/app.ts")]);
        assert_eq!(at_p, app(7, 2, 1));
    }

    fn outside_case(
        setup: impl FnOnce(&Repo),
        display: &str,
        reason: &str,
    ) {
        let repo = Repo::standard();
        setup(&repo);
        repo.uncovered();
        let out = repo.run_in(
            &repo.root(),
            &[
                "src",
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                "json",
            ],
        );
        common::check(&out, 0);
        let changed = &report_of(&out.stdout)["changed"];
        let record = json!({"path": display, "reason": reason});
        assert!(
            changed["skipped"].as_array().unwrap().contains(&record),
            "{display}: {changed:#}"
        );
        for list in ["entries", "removed"] {
            for row in changed[list].as_array().unwrap() {
                assert_ne!(row["file"], display, "{display}: {changed:#}");
            }
        }
        assert_eq!(changed["counts"]["fail"], 0, "{display}");
    }

    fn committed(
        repo: &Repo,
        path: &str,
        base: impl AsRef<[u8]>,
        head: impl AsRef<[u8]>,
    ) {
        repo.git(&["checkout", "-q", "main"]);
        repo.write(path, base);
        repo.commit("more at B");
        repo.git(&["checkout", "-q", "-B", "feat"]);
        repo.write(path, head);
    }

    #[test]
    fn paths_outside_the_scored_file_set_are_skipped_with_a_reason() {
        let edited = |path: &'static str| {
            move |repo: &Repo| committed(repo, path, func("f", 2), func("f", 3))
        };
        outside_case(edited("src/dist/out.ts"), "src/dist/out.ts", "excluded");
        outside_case(edited("src/app.test.ts"), "src/app.test.ts", "excluded");
        outside_case(edited("lib/other.ts"), "lib/other.ts", "outside-path");
        outside_case(
            |repo| committed(repo, "src/notes.md", "# a\n", "# b\n"),
            "src/notes.md",
            "unsupported",
        );
        outside_case(
            |repo| committed(repo, "src/blob.ts", "const a = 1\n", b"const a = 1\n\0\n"),
            "src/blob.ts",
            "binary",
        );
        outside_case(
            |repo| repo.write("src/raw.ts", b"const a = 1\0\n"),
            "src/raw.ts",
            "binary",
        );
        outside_case(
            |repo| {
                let one = repo.rev("HEAD");
                repo.git(&["commit", "-q", "--allow-empty", "-m", "two"]);
                let two = repo.rev("HEAD");
                repo.git(&["checkout", "-q", "main"]);
                repo.git(&[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{one},src/vendor"),
                ]);
                repo.git(&["commit", "-q", "-m", "vendor"]);
                repo.git(&["checkout", "-q", "-B", "feat"]);
                repo.git(&[
                    "update-index",
                    "--cacheinfo",
                    &format!("160000,{two},src/vendor"),
                ]);
                fs::create_dir_all(repo.root().join("src/vendor")).unwrap();
            },
            "src/vendor",
            "submodule",
        );
        #[cfg(unix)]
        outside_case(
            |repo| {
                repo.git(&["checkout", "-q", "main"]);
                repo.symlink("app.ts", "src/link.ts");
                repo.commit("link");
                repo.git(&["checkout", "-q", "-B", "feat"]);
                repo.write("src/other.ts", func("other", 1));
                repo.symlink("other.ts", "src/link.ts");
            },
            "src/link.ts",
            "symlink",
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_path_crossing_the_scope_boundary_enters_as_an_addition_and_leaves_as_a_deletion() {
        let repo = Repo::with(&[
            ("src/app.ts", &app(6, 2, 1)),
            ("src/gen/a.ts", &func("alpha", 2)),
            ("src/b.ts", &func("beta", 6)),
            ("src/c.ts", &func("gamma", 3)),
        ]);
        repo.git(&["mv", "src/gen/a.ts", "src/a.ts"]);
        repo.git(&["mv", "src/b.ts", "src/gen/b.ts"]);
        repo.symlink("app.ts", "src/c.ts");
        let changed = repo.changed(&["--exclude", "src/gen/**"]);
        assert_eq!(names(&changed["entries"]), ["src/a.ts::alpha"]);
        assert_eq!(changed["entries"][0]["change"], "new");
        assert_eq!(
            names(&changed["removed"]),
            ["src/b.ts::beta", "src/c.ts::gamma"]
        );
        let skipped = changed["skipped"].as_array().unwrap();
        for record in [
            json!({"path": "src/gen/a.ts", "reason": "excluded"}),
            json!({"path": "src/gen/b.ts", "reason": "excluded"}),
            json!({"path": "src/c.ts", "reason": "symlink"}),
        ] {
            assert!(skipped.contains(&record), "{record}: {changed:#}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_type_change_between_a_regular_file_and_a_symbolic_link_scopes_each_side_by_its_own_mode() {
        let link = json!([{"path": "src/c.ts", "reason": "symlink"}]);
        let repo = Repo::with(&[
            ("src/app.ts", &app(6, 2, 1)),
            ("src/c.ts", &func("gamma", 3)),
        ]);
        repo.symlink("app.ts", "src/c.ts");
        let report = repo.report(&[], 0);
        let changed = &report["changed"];
        let plain = repo.run_in(
            &repo.root(),
            &["--coverage", "cov.info", "--format", "json"],
        );
        common::check(&plain, 0);
        assert_eq!(report["entries"], report_of(&plain.stdout)["entries"]);
        assert_eq!(
            changed["removed"],
            json!([{"file": "src/c.ts", "function": "gamma", "base_line": 1, "base_cyclomatic": 3}])
        );
        assert_eq!(changed["entries"], json!([]));
        assert_eq!(changed["skipped"], link);

        let repo = Repo::init();
        repo.write("src/app.ts", app(6, 2, 1));
        repo.symlink("app.ts", "src/c.ts");
        repo.commit("B");
        repo.git(&["checkout", "-q", "-b", "feat"]);
        repo.remove("src/c.ts");
        repo.write("src/c.ts", func("gamma", 3));
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["entries"]), ["src/c.ts::gamma"]);
        let gamma = &changed["entries"][0];
        assert_eq!(
            (&gamma["change"], &gamma["crap"], &gamma["verdict"]),
            (&json!("new"), &json!(12.0), &json!("pass"))
        );
        assert_eq!(changed["removed"], json!([]));
        assert_eq!(changed["skipped"], link);
    }

    fn assert_nothing_selected(
        changed: &Value,
        case: &str,
    ) {
        for list in ["entries", "removed", "skipped"] {
            assert_eq!(changed[list], json!([]), "{case}: {changed:#}");
        }
        assert_eq!(changed["counts"]["touched"], 0, "{case}");
    }

    #[test]
    fn edits_that_preserve_a_functions_identity_and_tokens_select_nothing() {
        type Rewrite<'a> = Box<dyn Fn(&Repo) + 'a>;
        let (hot, edge, cold) = (func("hot", 6), func("edge", 2), func("cold", 1));
        let rewrites: [(&str, Rewrite<'_>); 7] = [
            (
                "move within the file",
                Box::new(|r: &Repo| r.write("src/app.ts", format!("{hot}\n{cold}\n{edge}\n"))),
            ),
            (
                "rename",
                Box::new(|r: &Repo| {
                    r.write(
                        "src/app.ts",
                        app(6, 2, 1).replace("function edge(", "function edgeCase("),
                    );
                }),
            ),
            (
                "move to an untracked file",
                Box::new(|r: &Repo| {
                    r.write("src/app.ts", format!("{hot}\n{cold}\n"));
                    r.write("src/moved.ts", &edge);
                }),
            ),
            (
                "file rename",
                Box::new(|r: &Repo| drop(r.git(&["mv", "src/app.ts", "src/main.ts"]))),
            ),
            (
                "comment and indent",
                Box::new(|r: &Repo| {
                    let body = hot.lines().skip(1).fold(String::new(), |mut body, line| {
                        writeln!(body, "    {line}").unwrap();
                        body
                    });
                    let head = format!("export function hot(x: number) {{\n  // note\n{body}");
                    r.write("src/app.ts", format!("{head}\n{edge}\n{cold}\n"));
                }),
            ),
            (
                "CRLF",
                Box::new(|r: &Repo| r.write("src/app.ts", app(6, 2, 1).replace('\n', "\r\n"))),
            ),
            (
                "blank line removed",
                Box::new(|r: &Repo| r.write("src/app.ts", format!("{hot}{edge}\n{cold}\n"))),
            ),
        ];
        for (case, rewrite) in rewrites {
            let repo = Repo::standard();
            rewrite(&repo);
            assert_nothing_selected(&repo.changed(&[]), case);
        }
    }

    #[test]
    fn the_changed_object_records_the_comparison_and_every_touched_row() {
        let repo = recorded_tree();
        let b = repo.rev("main");
        let out = repo.run(&[]);
        common::check(&out, 0);
        let report = report_of(&out.stdout);
        let raw = String::from_utf8(out.stdout).unwrap();
        let changed_raw = member(&raw, "changed");
        assert_eq!(
            keys(&changed_raw),
            [
                "$schema",
                "version",
                "name_scheme",
                "threshold",
                "base",
                "head",
                "entries",
                "removed",
                "skipped",
                "counts"
            ]
        );
        let changed = &report["changed"];
        assert_eq!(
            changed["$schema"],
            "https://raw.githubusercontent.com/minikin/cargo-crap/main/schemas/crapts/changed-v1.json"
        );
        assert_eq!(changed["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(changed["name_scheme"], 1);
        assert_eq!(changed["threshold"].as_f64(), Some(30.0));
        assert_eq!(
            changed["base"],
            json!({"rev": "main", "commit": b, "merge_base": b, "merge_base_count": 1, "shallow": false})
        );
        assert_eq!(
            changed["head"],
            json!({"commit": repo.rev("HEAD"), "dirty": true})
        );
        assert_eq!(
            names(&changed["entries"]),
            ["src/app.ts::legacy", "src/app.ts::fresh"]
        );
        let entries = member(&changed_raw, "entries");
        assert_eq!(
            keys(&element(&entries, 0)),
            [
                "file",
                "function",
                "line",
                "end_line",
                "cyclomatic",
                "coverage",
                "crap",
                "change",
                "base_line",
                "base_cyclomatic",
                "cyclomatic_delta",
                "verdict",
                "reason"
            ]
        );
        assert_eq!(
            keys(&element(&entries, 1)),
            [
                "file",
                "function",
                "line",
                "end_line",
                "cyclomatic",
                "coverage",
                "crap",
                "change",
                "verdict",
                "reason"
            ]
        );
        assert_recorded_entries(changed);
        let base = repo.git(&["show", "main:src/app.ts"]);
        assert_eq!(
            changed["removed"],
            json!([{"file": "src/app.ts", "function": "gone", "base_line": line_of(&base, "gone"), "base_cyclomatic": 3}])
        );
        assert_eq!(
            changed["skipped"],
            json!([{"path": "src/dist/x.ts", "reason": "excluded"}])
        );
        assert_eq!(
            changed["counts"],
            json!({"touched": 2, "new": 1, "ambiguous": 0, "modified": 1, "worse": 1, "fail": 1, "over": 0, "allowed": 0, "missing_skipped": 0, "coverage_null": 0})
        );
        assert_eq!(report["summary"]["changed_failures"], 1);
        let schema = common::compile("schemas/crapts/changed-v1.json");
        assert!(schema.is_valid(changed), "{changed:#}");
    }

    fn assert_recorded_entries(changed: &Value) {
        let legacy = &changed["entries"][0];
        assert_eq!(legacy["change"], "modified");
        assert_eq!(
            (
                &legacy["cyclomatic"],
                &legacy["base_cyclomatic"],
                &legacy["cyclomatic_delta"]
            ),
            (&json!(11), &json!(10), &json!(1))
        );
        assert_eq!(legacy["verdict"], "fail");
        assert_eq!(
            legacy["reason"],
            "complexity rose from 10 to 11, CRAP 132.0 above 30"
        );
        let fresh = &changed["entries"][1];
        assert_eq!(
            (&fresh["change"], &fresh["verdict"]),
            (&json!("new"), &json!("pass"))
        );
        assert_eq!(fresh["reason"], "CRAP 6.0 at or below 30");
    }

    pub(super) fn recorded_tree() -> Repo {
        let repo = Repo::with(&[
            (
                "src/app.ts",
                &format!("{}\n{}", func("legacy", 10), func("gone", 3)),
            ),
            ("src/dist/x.ts", &func("bundled", 1)),
        ]);
        repo.write(
            "src/app.ts",
            format!("{}\n{}", func("legacy", 11), func("fresh", 2)),
        );
        repo.write("src/dist/x.ts", func("bundled", 2));
        repo
    }

    #[test]
    fn an_empty_diff_writes_a_zero_touched_changed_object() {
        let repo = Repo::standard();
        let report = repo.report(&["--fail-changed"], 0);
        let changed = &report["changed"];
        for list in ["entries", "removed", "skipped"] {
            assert_eq!(changed[list], json!([]));
        }
        for (name, count) in changed["counts"].as_object().unwrap() {
            assert_eq!(count, 0, "{name}");
        }
        assert_eq!(changed["head"]["dirty"], false);
        assert_eq!(report["summary"]["changed_failures"], 0);
    }

    #[cfg(unix)]
    #[test]
    fn base_blobs_are_read_through_the_same_git_processes_however_many_files_changed() {
        let batches = [2, 7].map(|files| {
            let sources: Vec<(String, String)> = (0..files)
                .map(|i| {
                    (
                        format!("src/f{i}.ts"),
                        format!("export function f{i}(x: number) {{ return x }}\n"),
                    )
                })
                .collect();
            let committed: Vec<(&str, &str)> = sources
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str()))
                .collect();
            let repo = Repo::with(&committed);
            for (i, (path, text)) in sources.iter().enumerate() {
                repo.write(
                    path,
                    format!("{text}export function g{i}(x: number) {{ return x ? 1 : 2 }}\n"),
                );
            }
            let (out, calls) = repo.run_logging_git(
                "exec \"$git\" \"$@\"",
                std::time::Duration::from_secs(60),
                &["--duplicates", "--base", "main", "--format", "json"],
            );
            common::check(&out, 0);
            let changed = &report_of(&out.stdout)["changed"];
            assert_eq!(changed["counts"]["touched"], files, "{calls}");
            let blob_reads = calls
                .lines()
                .filter(|l| l.contains(" cat-file blob "))
                .count();
            assert_eq!(blob_reads, 0, "{calls}");
            calls
                .lines()
                .filter(|l| l.ends_with(" cat-file --batch"))
                .count()
        });
        assert_eq!(batches, [2, 2]);
    }

    /// Git behind such a wrapper waits for the next request while the
    /// wrapper waits for Git to exit.
    #[cfg(unix)]
    #[test]
    fn a_git_wrapper_that_holds_output_until_exit_still_compares() {
        let repo = Repo::with(&[
            ("src/a.ts", "export function a(x: number) { return x }\n"),
            ("src/b.ts", "export function b(x: number) { return x }\n"),
        ]);
        for name in ["a", "b"] {
            repo.write(
                &format!("src/{name}.ts"),
                format!(
                    "export function {name}(x: number) {{ return x }}\nexport function {name}2(x: number) {{ return x ? 1 : 2 }}\n"
                ),
            );
        }
        let args = ["--duplicates", "--base", "main", "--format", "json"];
        let (out, calls) = repo.run_logging_git(
            "out=$(mktemp) || exit 1\n\"$git\" \"$@\" > \"$out\"\nstatus=$?\ncat \"$out\"\nrm -f \"$out\"\nexit $status",
            std::time::Duration::from_secs(60),
            &args,
        );
        common::check(&out, 0);
        let direct = repo.run_in(&repo.root(), &args);
        assert_eq!(out.stdout, direct.stdout);
        assert_eq!(out.stderr, direct.stderr);
        let batches = calls
            .lines()
            .filter(|l| l.ends_with(" cat-file --batch"))
            .count();
        assert_eq!(batches, 1, "{calls}");
    }

    #[test]
    fn sarif_refuses_base_before_any_git_or_output_work() {
        let repo = Repo::bare();
        repo.write("out.sarif", "keep");
        #[cfg(unix)]
        let run = |args: &[&str]| repo.run_without_git(args);
        #[cfg(not(unix))]
        let run = |args: &[&str]| repo.run_in(&repo.root(), args);
        let out = run(&[
            "--coverage",
            "absent.info",
            "--base",
            "nope",
            "--format",
            "sarif",
            "--output",
            "out.sarif",
        ]);
        let err = refused(&out);
        assert_eq!(repo.read("out.sarif"), "keep");
        assert!(err.contains("SARIF does not support --base"), "{err}");
        assert!(
            !err.contains("nope") && !err.contains("absent.info"),
            "{err}"
        );
    }

    fn conflicted(resolve: bool) -> Repo {
        let repo = Repo::standard();
        repo.write("src/app.ts", app(7, 2, 1));
        repo.commit("feat hot");
        repo.git(&["checkout", "-q", "main"]);
        repo.write(
            "src/app.ts",
            app(6, 2, 1).replace(
                "return 0\n}\n\nexport function edge",
                "return -1\n}\n\nexport function edge",
            ),
        );
        repo.commit("main hot");
        repo.git(&["checkout", "-q", "feat"]);
        assert!(!repo.git_status(&["merge", "-q", "main"]));
        if resolve {
            repo.write("src/app.ts", app(7, 2, 1));
        }
        repo
    }

    fn git_failure(
        repo: &Repo,
        rev: &str,
        path: Option<&str>,
        detail: &[&str],
    ) {
        repo.uncovered();
        repo.write("out.json", "keep");
        let base = format!("--base={rev}");
        for output in ["out.json", "fresh.json"] {
            let mut command = repo.crapts(&repo.root());
            if let Some(path) = path {
                command.env("PATH", path);
            }
            let out = command
                .args(["--coverage", "cov.info", &base, "--output", output])
                .output()
                .unwrap();
            let err = refused(&out);
            contains_all(&err, detail);
            assert_eq!(repo.read("out.json"), "keep");
            assert!(!repo.root().join("fresh.json").exists());
        }
    }

    #[test]
    fn git_failures_exit_2_before_the_report_is_opened() {
        let outside = Repo::bare();
        outside.write("src/app.ts", app(6, 2, 1));
        git_failure(&outside, "main", None, &["--base needs a Git worktree"]);
        let dashed = Repo::standard();
        git_failure(&dashed, "-main", None, &["--base", "must not start with -"]);
        #[cfg(unix)]
        refused(&dashed.run_without_git(&["--coverage", "cov.info", "--base=-main"]));
        git_failure(
            &Repo::standard(),
            "nope",
            None,
            &["nope", "is not a commit"],
        );
        let orphan = Repo::standard();
        orphan.git(&["checkout", "-q", "--orphan", "other"]);
        orphan.git(&["rm", "-q", "-rf", "."]);
        orphan.write("src/other.ts", func("other", 1));
        orphan.commit("other");
        orphan.git(&["checkout", "-q", "feat"]);
        git_failure(
            &orphan,
            "other",
            None,
            &["no merge base", "unrelated histories"],
        );
        let source = Repo::standard();
        source.git(&["checkout", "-q", "main"]);
        source.write("src/app.ts", app(6, 2, 2));
        source.commit("T");
        source.git(&["checkout", "-q", "feat"]);
        source.write("src/app.ts", app(7, 2, 1));
        source.commit("P");
        let shallow = Repo::bare();
        fs::remove_dir(shallow.root()).unwrap();
        let url = format!("file://{}", source.root().display());
        shallow.git_in(
            shallow.dir.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                "--no-single-branch",
                &url,
                "repo",
            ],
        );
        shallow.git(&["checkout", "-q", "feat"]);
        shallow.exclude_side_files();
        git_failure(
            &shallow,
            "origin/main",
            None,
            &["shallow clone", "fetch-depth: 0", "git fetch --deepen"],
        );
        git_failure(
            &conflicted(false),
            "main",
            None,
            &["src/app.ts", "unresolved merge"],
        );
        git_failure(
            &conflicted(true),
            "main",
            None,
            &["src/app.ts", "unresolved merge"],
        );
        #[cfg(unix)]
        {
            let empty = tempfile::tempdir().unwrap();
            git_failure(
                &Repo::standard(),
                "main",
                empty.path().to_str(),
                &["git executable not found"],
            );
        }
        let unborn = Repo::init();
        unborn.write("src/app.ts", app(6, 2, 1));
        git_failure(&unborn, "main", None, &["HEAD has no commit"]);
        // Filter commands run through the shell, which Windows runners lack.
        #[cfg(unix)]
        {
            let required = filtered("*.ts -text filter=req\n", "req", "exit 1");
            required.git(&["config", "filter.req.required", "true"]);
            required.write("src/app.ts", app(7, 2, 1));
            git_failure(
                &required,
                "main",
                None,
                &["src/app.ts", "clean filter 'req' failed"],
            );
        }
    }

    const RECOVERABLE: &str = "const x; let [a]; function kept() { if (x) go() }";
    const FATAL: &str = "function partial() { if (x) {";
    const INVALID_UTF8: &[u8] = b"\x66\x80\x0a";

    fn bad_side(
        base: &[u8],
        head: &[u8],
    ) -> Repo {
        let repo = Repo::init();
        repo.write("src/app.ts", base);
        repo.commit("B");
        repo.git(&["checkout", "-q", "-b", "feat"]);
        repo.write("src/app.ts", head);
        repo
    }

    #[test]
    fn a_parse_or_decoding_error_on_either_side_of_a_changed_file_exits_2() {
        let valid = app(6, 2, 1);
        for content in [RECOVERABLE.as_bytes(), FATAL.as_bytes(), INVALID_UTF8] {
            for (side, repo) in [
                ("base", bad_side(content, valid.as_bytes())),
                ("head", bad_side(valid.as_bytes(), content)),
            ] {
                let out = repo.run(&["--fail-changed", "--output", "out.json"]);
                let err = refused(&out);
                contains_all(&err, &[side, "src/app.ts"]);
                assert!(!repo.root().join("out.json").exists());
            }
        }
    }

    #[test]
    fn a_too_deeply_nested_side_of_a_changed_file_exits_2() {
        let valid = app(6, 2, 1);
        let deep = format!(
            "export const f = (x) => {}x{}\n",
            "(".repeat(1_001),
            ")".repeat(1_001)
        );
        for (side, repo) in [
            ("base", bad_side(deep.as_bytes(), valid.as_bytes())),
            ("head", bad_side(valid.as_bytes(), deep.as_bytes())),
        ] {
            let out = repo.run(&["--fail-changed", "--output", "out.json"]);
            let err = refused(&out);
            contains_all(
                &err,
                &[&format!(
                    "{side} src/app.ts: nested deeper than 1,000 levels"
                )],
            );
            assert!(!repo.root().join("out.json").exists());
        }
    }

    #[test]
    fn a_recoverable_parse_in_an_unchanged_file_stays_a_warning() {
        let repo = Repo::with(&[("src/app.ts", &app(6, 2, 1)), ("src/old.ts", RECOVERABLE)]);
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", 2)),
        );
        let out = repo.run(&[]);
        common::check(&out, 0);
        let err = stderr(&out);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert_eq!(
            err,
            "warning: src/old.ts: parse error: Missing initializer in const declaration\n"
        );
        assert_eq!(
            names(&report_of(&out.stdout)["changed"]["entries"]),
            ["src/app.ts::fresh"]
        );
    }

    #[test]
    fn comparison_inputs_take_their_place_in_the_input_order() {
        let order = |repo: &Repo, args: &[&str]| {
            if !args.contains(&"gone.info") && !args.contains(&"broken.info") {
                repo.uncovered();
            }
            let args = [args, &["--format", "json", "--output", "out.json"]].concat();
            let out = repo.run_in(&repo.root(), &args);
            let err = refused(&out);
            assert!(
                !repo.root().join("out.json").exists() || repo.root().join("out.json").is_dir()
            );
            err
        };
        let err = order(&Repo::standard(), &["--coverage", "gone.info", "--base=-x"]);
        assert!(
            err.contains("--base") && !err.contains("gone.info"),
            "{err}"
        );

        let repo = Repo::standard();
        repo.write("broken.info", "SF:src/app.ts\nDA:x\n");
        let err = order(&repo, &["--coverage", "broken.info", "--base", "nope"]);
        assert!(
            err.contains("broken.info") && !err.contains("nope"),
            "{err}"
        );

        let repo = Repo::standard();
        repo.write("broken.json", "{");
        let err = order(
            &repo,
            &[
                "--coverage",
                "cov.info",
                "--baseline",
                "broken.json",
                "--base",
                "nope",
            ],
        );
        assert!(
            err.contains("broken.json") && !err.contains("nope"),
            "{err}"
        );

        let err = order(
            &Repo::standard(),
            &[
                "--coverage",
                "cov.info",
                "--exclude",
                "gone/**",
                "--base",
                "nope",
            ],
        );
        let unused = err
            .find("excluded no file")
            .unwrap_or_else(|| panic!("{err}"));
        let named = err.find("nope").unwrap_or_else(|| panic!("{err}"));
        assert!(unused < named, "{err}");

        let repo = bad_side(FATAL.as_bytes(), app(6, 2, 1).as_bytes());
        let err = order(&repo, &["--coverage", "cov.info", "--base", "nope"]);
        assert!(err.contains("nope") && !err.contains("src/app.ts"), "{err}");

        let repo = Repo::with(&[("src/app.ts", &app(6, 2, 1)), ("src/old.ts", RECOVERABLE)]);
        repo.write("src/app.ts", FATAL);
        let err = order(&repo, &["--coverage", "cov.info", "--base", "main"]);
        contains_all(&err, &["head", "src/app.ts"]);
        assert!(!err.contains("src/old.ts"), "{err}");

        let repo = bad_side(FATAL.as_bytes(), app(6, 2, 1).as_bytes());
        fs::create_dir(repo.root().join("out.json")).unwrap();
        let err = order(&repo, &["--coverage", "cov.info", "--base", "main"]);
        contains_all(&err, &["base", "src/app.ts"]);
        assert!(!err.contains("out.json"), "{err}");
        assert!(repo.root().join("out.json").is_dir());
    }

    pub(super) fn binary_transition(
        base: &[u8],
        head: &[u8],
    ) -> Repo {
        let repo = Repo::init();
        repo.write("src/app.ts", app(6, 2, 1));
        repo.write("src/a.ts", base);
        repo.commit("B");
        repo.git(&["checkout", "-q", "-b", "feat"]);
        repo.write("src/a.ts", head);
        repo
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_replaced_by_a_symbolic_link_keeps_its_files_removals() {
        let repo = Repo::with(&[
            ("src/app.ts", &app(6, 2, 1)),
            ("src/pkg/a.ts", &func("alpha", 3)),
            ("lib/readme.md", "lib\n"),
        ]);
        repo.git(&["rm", "-q", "-r", "src/pkg"]);
        repo.symlink("../lib", "src/pkg");
        repo.git(&["add", "src/pkg"]);
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["removed"]), ["src/pkg/a.ts::alpha"]);
        assert_eq!(
            changed["skipped"],
            json!([{"path": "src/pkg", "reason": "symlink"}])
        );
    }

    #[test]
    fn an_explicitly_named_and_excluded_file_is_skipped_as_excluded() {
        let repo = Repo::with(&[("src/app.ts", &app(6, 2, 1))]);
        repo.write("src/app.ts", app(7, 2, 1));
        repo.uncovered();
        let out = repo.run_in(
            &repo.root(),
            &[
                "src/app.ts",
                "--exclude",
                "src/app.ts",
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                "json",
            ],
        );
        common::check(&out, 0);
        let changed = &report_of(&out.stdout)["changed"];
        assert_eq!(
            changed["skipped"],
            json!([{"path": "src/app.ts", "reason": "excluded"}])
        );
    }

    #[test]
    fn changed_files_are_analyzed_in_the_display_order_discovery_uses() {
        let repo = Repo::standard();
        repo.write("src/a.ts", FATAL);
        repo.write("src/a/x.ts", FATAL);
        let err = refused(&repo.run(&[]));
        assert!(
            err.contains("src/a.ts") && !err.contains("src/a/x.ts"),
            "{err}"
        );
    }

    fn only_entry(changed: &Value) -> &Value {
        let entries = changed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{changed:#}");
        &entries[0]
    }

    #[test]
    fn inserting_a_sibling_callback_shifts_ordinals_without_touching_the_old_ones() {
        let base = "useEffect(() => { if (a) load() })\nuseEffect(() => { if (b) save() })\n";
        let repo = Repo::with(&[("src/hooks.ts", base)]);
        repo.write(
            "src/hooks.ts",
            format!("useEffect(() => {{ track() }})\n{base}"),
        );
        let changed = repo.changed(&[]);
        let entry = only_entry(&changed);
        assert_eq!(
            (&entry["file"], &entry["function"], &entry["line"]),
            (&json!("src/hooks.ts"), &json!("useEffect()"), &json!(1))
        );
        assert_eq!(
            (&entry["change"], &entry["verdict"], &entry["crap"]),
            (&json!("new"), &json!("pass"), &json!(2.0))
        );
        assert_eq!(changed["removed"], json!([]));
    }

    #[test]
    fn deleting_the_first_of_two_callbacks_and_appending_another_leaves_the_new_one_ambiguous() {
        let repo = Repo::with(&[(
            "src/hooks.ts",
            &format!("{}{}", callback(5, "a"), callback(30, "b")),
        )]);
        repo.write(
            "src/hooks.ts",
            format!("{}{}", callback(30, "b"), callback(2, "c")),
        );
        let changed = repo.changed(&[]);
        let entry = only_entry(&changed);
        assert_eq!(entry["function"], "useEffect()#2");
        assert_eq!(
            (&entry["change"], &entry["verdict"]),
            (&json!("ambiguous"), &json!("pass"))
        );
        assert_eq!(entry["reason"], "CRAP 6.0 at or below 30");
        assert_eq!(
            entry["candidates"],
            json!([{"function": "useEffect()", "line": 1, "cyclomatic": 5}])
        );
        assert_eq!(changed["removed"].as_array().unwrap().len(), 1);
        assert_eq!(changed["removed"][0]["function"], "useEffect()");
        assert_eq!(changed["removed"][0]["base_cyclomatic"], 5);
    }

    #[test]
    fn a_copy_is_new_and_the_original_keeps_its_partner() {
        let repo = Repo::standard();
        let copy = func("edge", 2).replace("function edge(", "function edgeCopy(");
        repo.write("src/app.ts", format!("{}{copy}", app(6, 2, 1)));
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["entries"]), ["src/app.ts::edgeCopy"]);
        let entry = only_entry(&changed);
        assert_eq!(
            (&entry["change"], &entry["verdict"], &entry["crap"]),
            (&json!("new"), &json!("pass"), &json!(6.0))
        );
        assert_eq!(changed["removed"], json!([]));
    }

    #[test]
    fn a_rename_with_an_edit_is_new_and_its_base_row_is_removed() {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            app(6, 3, 1).replace("function edge(", "function edgeCase("),
        );
        let changed = repo.changed(&[]);
        let entry = only_entry(&changed);
        assert_eq!(entry["function"], "edgeCase");
        assert_eq!(
            (
                &entry["change"],
                &entry["cyclomatic"],
                &entry["crap"],
                &entry["verdict"]
            ),
            (&json!("new"), &json!(3), &json!(12.0), &json!("pass"))
        );
        assert_eq!(
            changed["removed"],
            json!([{"file": "src/app.ts", "function": "edge", "base_line": line_of(&app(6, 2, 1), "edge"), "base_cyclomatic": 2}])
        );
    }

    #[test]
    fn identical_trivial_functions_renamed_together_are_new() {
        let repo = Repo::with(&[(
            "src/t.ts",
            &format!("{}\n{}", func("one", 1), func("uno", 1)),
        )]);
        repo.write(
            "src/t.ts",
            format!("{}\n{}", func("first", 1), func("primero", 1)),
        );
        let changed = repo.changed(&[]);
        assert_eq!(
            names(&changed["entries"]),
            ["src/t.ts::first", "src/t.ts::primero"]
        );
        for entry in changed["entries"].as_array().unwrap() {
            assert_eq!(
                (&entry["change"], &entry["crap"], &entry["verdict"]),
                (&json!("new"), &json!(2.0), &json!("pass"))
            );
        }
        assert_eq!(
            names(&changed["removed"]),
            ["src/t.ts::one", "src/t.ts::uno"]
        );
    }

    #[test]
    fn an_edit_inside_a_nested_row_touches_only_the_nested_row() {
        let source = |branches: &str| {
            format!(
                "function outer() {{\n  function inner() {{\n{branches}    return 0\n  }}\n  return inner()\n}}\n"
            )
        };
        let repo = Repo::with(&[("src/n.ts", &source("    if (x) return 1\n"))]);
        repo.write(
            "src/n.ts",
            source("    if (x) return 1\n    if (y) return 2\n"),
        );
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["entries"]), ["src/n.ts::outer::inner"]);
        let entry = only_entry(&changed);
        assert_eq!(
            (
                &entry["change"],
                &entry["base_cyclomatic"],
                &entry["cyclomatic"]
            ),
            (&json!("modified"), &json!(2), &json!(3))
        );
    }

    #[test]
    fn a_new_field_initializer_touches_the_implied_constructor() {
        let repo = Repo::with(&[(
            "src/c.ts",
            "class Cart {\n  items = []\n  add(x: number) { this.items.push(x) }\n}\n",
        )]);
        repo.write("src/c.ts", "class Cart {\n  items = []\n  mode = a ? 1 : 2\n  add(x: number) { this.items.push(x) }\n}\n");
        let changed = repo.changed(&[]);
        assert_eq!(names(&changed["entries"]), ["src/c.ts::Cart::constructor"]);
        let entry = only_entry(&changed);
        assert_eq!(
            (
                &entry["change"],
                &entry["base_cyclomatic"],
                &entry["cyclomatic"]
            ),
            (&json!("modified"), &json!(1), &json!(2))
        );
    }

    #[test]
    fn renaming_a_class_leaves_its_unchanged_methods_out_of_the_gate() {
        let body = "  m() { return 1 }\n  n() { return 1 }\n}\n";
        let repo = Repo::with(&[("src/k.ts", &format!("class A {{\n{body}"))]);
        repo.write("src/k.ts", format!("class B {{\n{body}"));
        let changed = repo.changed(&[]);
        assert_eq!(changed["entries"], json!([]));
        assert_eq!(changed["counts"]["touched"], 0);
        assert_eq!(
            names(&changed["removed"]),
            ["src/k.ts::A::m", "src/k.ts::A::n"]
        );
    }
}

#[path = "changed/signals.rs"]
mod signals;

mod gates {
    use std::fmt::Write as _;

    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::cli::{Repo, app, binary_transition, names, report_of};
    use super::{callback, common, func, outer_with_member, support};

    #[test]
    fn s50_an_absolute_git_comparison_keeps_the_signal_count_unavailable() {
        let repo = Repo::standard();
        repo.write(".crapts.toml", "[signals]\nenabled = true\n");
        for flags in [
            &[][..],
            &["--top", "1"],
            &["--min", "500"],
            &["--summary"],
            &["--fail-changed"],
        ] {
            let doc = repo.report(flags, 0);
            assert!(doc.get("changed").is_some());
            assert_eq!(doc["summary"].get("signal_regressions"), Some(&Value::Null));
        }
    }

    fn code(out: &std::process::Output) -> i32 {
        out.status.code().unwrap()
    }

    fn only_entry(changed: &Value) -> &Value {
        let entries = changed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{changed:#}");
        &entries[0]
    }

    fn with_fresh(cc: usize) -> Repo {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", cc)),
        );
        repo
    }

    #[test]
    fn the_changed_gate_trips_only_when_it_is_requested() {
        let rows: [(&str, &[&str], i32); 7] = [
            ("", &["--base", "main"], 0),
            ("", &["--base", "main", "--fail-changed"], 1),
            ("fail-changed = true\n", &["--base", "main"], 1),
            ("fail-changed = true\n", &[], 0),
            ("fail-changed = true\nfail-changed-over = true\n", &[], 0),
            (
                "fail-changed = true\n",
                &["--threshold", "50", "--base", "main"],
                0,
            ),
            ("", &["--base", "main", "--fail-above"], 1),
        ];
        for (config, flags, expected) in rows {
            let repo = with_fresh(6);
            repo.write(".crapts.toml", config);
            repo.uncovered();
            let args = [&["--coverage", "cov.info", "--format", "json"][..], flags].concat();
            let out = repo.run_in(&repo.root(), &args);
            common::check(&out, expected);
            let report = report_of(&out.stdout);
            let changed = &report["changed"];
            match flags {
                [] => {
                    assert!(report.get("changed").is_none());
                    assert_eq!(report["summary"]["changed_failures"], Value::Null);
                },
                [.., "50", _, _] => assert_eq!(changed["entries"][0]["verdict"], "pass"),
                [.., "--fail-above"] => {
                    assert_eq!(report["summary"]["crappy"], 2);
                    assert_eq!(changed["counts"]["fail"], 1);
                },
                _ => {
                    assert_eq!(changed["counts"]["fail"], 1, "{config} {flags:?}");
                    assert_eq!(report["summary"]["changed_failures"], 1);
                },
            }
        }
    }

    fn branch_neutral_legacy() -> Repo {
        let base = func("legacy", 12);
        let repo = Repo::with(&[("src/l.ts", &base)]);
        repo.write(
            "src/l.ts",
            base.replace("return 3\n", "return 33\n")
                .replace("return 4\n", "return 44\n"),
        );
        repo
    }

    #[test]
    fn fail_changed_over_counts_an_over_verdict_as_a_changed_failure() {
        let rows: [(&str, &[&str], u64, i32); 5] = [
            ("", &["--fail-changed"], 0, 0),
            ("fail-changed-over = false\n", &["--fail-changed"], 0, 0),
            ("fail-changed-over = true\n", &["--fail-changed"], 1, 1),
            ("fail-changed-over = true\n", &[], 1, 0),
            ("fail-changed = true\nfail-changed-over = true\n", &[], 1, 1),
        ];
        for (config, flags, failures, expected) in rows {
            let repo = branch_neutral_legacy();
            repo.write(".crapts.toml", config);
            let report = repo.report(flags, expected);
            let changed = &report["changed"];
            let entry = only_entry(changed);
            assert_eq!(
                (&entry["change"], &entry["verdict"], &entry["reason"]),
                (
                    &json!("modified"),
                    &json!("over"),
                    &json!("complexity did not rise (12 to 12), CRAP 156.0 above 30")
                ),
                "{config} {flags:?}"
            );
            assert_eq!(
                (&changed["counts"]["over"], &changed["counts"]["fail"]),
                (&json!(1), &json!(0))
            );
            assert_eq!(
                report["summary"]["changed_failures"], failures,
                "{config} {flags:?}"
            );
        }
    }

    #[test]
    fn an_over_row_fails_every_format_under_fail_changed_over_until_allowed_or_skipped() {
        let base = func("legacy", 12);
        let repo = Repo::with(&[("src/l.ts", &base), ("src/other.ts", &func("other", 1))]);
        repo.write(".crapts.toml", "fail-changed-over = true\n");
        repo.write(
            "src/l.ts",
            base.replace("return 3\n", "return 33\n")
                .replace("return 4\n", "return 44\n"),
        );
        repo.uncovered();
        for format in [
            "json",
            "text",
            "markdown",
            "pr-comment",
            "github",
            "shields",
        ] {
            for shown in [&[][..], &["--min", "500"]] {
                let args = [
                    &[
                        "--coverage",
                        "cov.info",
                        "--base",
                        "main",
                        "--format",
                        format,
                    ][..],
                    &["--fail-changed"],
                    shown,
                ]
                .concat();
                let out = repo.run_in(&repo.root(), &args);
                assert_eq!(code(&out), 1, "{format} {shown:?}");
                if format == "json" {
                    let report = report_of(&out.stdout);
                    assert_eq!(report["changed"]["counts"]["over"], 1);
                    assert_eq!(report["summary"]["changed_failures"], 1);
                }
            }
        }
        let allowed = repo.report(&["--fail-changed", "--allow", "legacy"], 0);
        assert_eq!(allowed["changed"]["counts"]["allowed"], 1);
        assert_eq!(allowed["changed"]["counts"]["over"], 0);
        assert_eq!(allowed["summary"]["changed_failures"], 0);
        let skipped = other_only(&repo, &["--fail-changed", "--missing", "skip"]);
        common::check(&skipped, 0);
        let skipped = report_of(&skipped.stdout);
        assert_eq!(skipped["changed"]["counts"]["missing_skipped"], 1);
        assert_eq!(skipped["changed"]["counts"]["over"], 0);
        assert_eq!(skipped["summary"]["changed_failures"], 0);
    }

    #[test]
    fn an_edit_that_lowers_a_score_that_stays_above_the_threshold_fails_under_fail_changed_over() {
        let base = func("legacy", 6);
        let repo = Repo::with(&[("src/q.ts", &base)]);
        repo.write(".crapts.toml", "fail-changed-over = true\n");
        repo.write("src/q.ts", base.replace("  if (x === 5) return 5\n", ""));
        let report = repo.report(&["--threshold", "15", "--fail-changed"], 1);
        let entry = only_entry(&report["changed"]);
        assert_eq!(
            (
                &entry["change"],
                &entry["cyclomatic_delta"],
                &entry["verdict"],
                &entry["reason"]
            ),
            (
                &json!("modified"),
                &json!(-1),
                &json!("over"),
                &json!("complexity did not rise (6 to 5), CRAP 30.0 above 15")
            )
        );
        assert_eq!(report["summary"]["changed_failures"], 1);
    }

    #[test]
    fn fail_changed_over_is_a_config_only_boolean() {
        let rows: [(&str, &[&str], &[&str]); 3] = [
            (
                "fail-changed-over = \"yes\"\n",
                &["--format", "json"],
                &["fail-changed-over"],
            ),
            (
                "fail_changed_over = true\n",
                &["--format", "json"],
                &["unknown key fail_changed_over"],
            ),
            (
                "",
                &["--fail-changed-over"],
                &["unknown option --fail-changed-over"],
            ),
        ];
        for (config, args, named) in rows {
            let repo = Repo::standard();
            repo.write(".crapts.toml", config);
            repo.uncovered();
            let args = [&["--coverage", "cov.info", "--base", "main"][..], args].concat();
            let out = repo.run_in(&repo.root(), &args);
            common::check(&out, 2);
            let stderr = String::from_utf8(out.stderr).unwrap();
            for name in named {
                assert!(stderr.contains(name), "{config}: {stderr}");
            }
        }
        let repo = Repo::standard();
        repo.write(".crapts.toml", "fail-changed-over = true\n");
        let out = repo.run_in(
            &repo.root(),
            &["--coverage", "cov.info", "--base", "main", "--print-config"],
        );
        common::check(&out, 0);
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["settings"]["fail_changed_over"],
            json!({"value": true, "origin": "config"})
        );
    }

    /// Thresholds that equal a generated score, since an uncovered function
    /// of complexity `n` scores `n * n + n`, and others between them.
    fn threshold() -> impl Strategy<Value = u32> {
        prop_oneof![
            proptest::sample::select(vec![2u32, 6, 12, 20, 30, 42, 56, 72]),
            0u32..=80,
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 8, ..support::proptest_config() })]
        #[test]
        fn under_fail_changed_over_the_changed_gate_is_the_threshold_over_every_judged_touched_row(
            base in functions(),
            head in functions(),
            threshold in threshold(),
        ) {
            let repo = Repo::with(&[("src/p.ts", &source(&base))]);
            repo.write("src/p.ts", source(&head));
            let limit = threshold.to_string();
            let flags = ["--threshold", limit.as_str(), "--fail-changed"];
            let lenient = report_of(&repo.run(&flags).stdout);
            repo.write(".crapts.toml", "fail-changed-over = true\n");
            let out = repo.run(&flags);
            let strict = report_of(&out.stdout);
            prop_assert_eq!(&strict["changed"], &lenient["changed"]);
            let counts = &strict["changed"]["counts"];
            let failing = counts["fail"].as_u64().unwrap() + counts["over"].as_u64().unwrap();
            prop_assert_eq!(&strict["summary"]["changed_failures"], &json!(failing));
            let above = strict["changed"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["crap"].as_f64().unwrap() > f64::from(threshold));
            prop_assert_eq!(code(&out), i32::from(above));
        }
    }

    fn baseline(
        repo: &Repo,
        edge: f64,
        version: Option<&str>,
    ) {
        repo.uncovered();
        let out = repo.run_in(
            &repo.root(),
            &["--coverage", "cov.info", "--format", "json"],
        );
        common::check(&out, 0);
        let mut doc = report_of(&out.stdout);
        for row in doc["entries"].as_array_mut().unwrap() {
            if row["function"] == "edge" {
                row["crap"] = json!(edge);
            }
        }
        if let Some(version) = version {
            doc["version"] = json!(version);
        }
        repo.write("base.json", serde_json::to_vec_pretty(&doc).unwrap());
    }

    #[test]
    fn base_with_baseline_reports_both_comparisons_and_trips_each_gate_alone() {
        type Row<'a> = (usize, f64, &'a [&'a str], usize, usize, i32);
        let rows: [Row<'_>; 8] = [
            (6, 2.0, &[], 1, 1, 0),
            (6, 2.0, &["--fail-changed"], 1, 1, 1),
            (6, 2.0, &["--fail-regression"], 1, 1, 1),
            (6, 2.0, &["--fail-changed", "--fail-regression"], 1, 1, 1),
            (5, 2.0, &["--fail-changed"], 1, 0, 0),
            (5, 2.0, &["--fail-regression"], 1, 0, 1),
            (6, 6.0, &["--fail-regression"], 0, 1, 0),
            (6, 6.0, &["--fail-changed"], 0, 1, 1),
        ];
        for (cc, edge, flags, regressed, failures, expected) in rows {
            let repo = Repo::standard();
            baseline(&repo, edge, None);
            repo.write(
                "src/app.ts",
                format!("{}{}", app(6, 2, 1), func("fresh", cc)),
            );
            let out = repo.run(&[&["--baseline", "base.json"][..], flags].concat());
            common::check(&out, expected);
            let report = common::validated_delta(&out.stdout);
            for member in ["regression_gate", "removed", "changed"] {
                assert!(report.get(member).is_some(), "{member}");
            }
            assert_eq!(
                report["summary"]["regressed"], regressed,
                "{cc} {edge} {flags:?}"
            );
            assert_eq!(
                report["summary"]["changed_failures"], failures,
                "{cc} {edge} {flags:?}"
            );
        }
        let repo = Repo::standard();
        let (major, rest) = env!("CARGO_PKG_VERSION").split_once('.').unwrap();
        let minor: u64 = rest.split('.').next().unwrap().parse().unwrap();
        baseline(&repo, 2.0, Some(&format!("{major}.{}.0", minor + 1)));
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", 6)),
        );
        let out = repo.run(&[
            "--baseline",
            "base.json",
            "--fail-changed",
            "--fail-regression",
        ]);
        common::check(&out, 1);
        let report = common::validated_delta(&out.stdout);
        assert_eq!(report["regression_gate"]["skipped"], true);
        assert_eq!(report["summary"]["changed_failures"], 1);
    }

    #[test]
    fn each_side_of_a_binary_transition_is_judged_by_its_own_bytes() {
        let binary: &[u8] = b"\x00\xff\x0a";
        for (base, head, expected) in [
            (binary.to_vec(), func("fresh", 6).into_bytes(), 1),
            (func("gone", 3).into_bytes(), binary.to_vec(), 0),
        ] {
            let repo = binary_transition(&base, &head);
            let out = repo.run(&["--fail-changed"]);
            common::check(&out, expected);
            assert_eq!(out.stderr.as_slice(), b"");
            let report = report_of(&out.stdout);
            let changed = &report["changed"];
            assert_eq!(
                changed["skipped"],
                json!([{"path": "src/a.ts", "reason": "binary"}])
            );
            if expected == 1 {
                assert_eq!(names(&changed["entries"]), ["src/a.ts::fresh"]);
                let entry = only_entry(changed);
                assert_eq!(
                    (&entry["change"], &entry["verdict"]),
                    (&json!("new"), &json!("fail"))
                );
                assert_eq!(changed["removed"], json!([]));
            } else {
                assert_eq!(changed["entries"], json!([]));
                assert_eq!(names(&changed["removed"]), ["src/a.ts::gone"]);
                assert!(
                    names(&report["entries"])
                        .iter()
                        .all(|name| !name.starts_with("src/a.ts::"))
                );
            }
        }
    }

    #[test]
    fn top_and_min_choose_changed_rows_without_changing_counts_or_the_verdict() {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            format!("{}{}\n{}", app(7, 2, 1), func("fresh", 6), func("small", 2)),
        );
        let top = repo.report(&["--top", "1", "--fail-changed"], 1);
        let changed = &top["changed"];
        assert_eq!(names(&changed["entries"]), ["src/app.ts::hot"]);
        assert_eq!(
            (&changed["counts"]["touched"], &changed["counts"]["fail"]),
            (&json!(3), &json!(2))
        );
        let min = repo.report(&["--min", "10", "--fail-changed"], 1);
        assert_eq!(
            names(&min["changed"]["entries"]),
            ["src/app.ts::hot", "src/app.ts::fresh"]
        );
        assert_eq!(min["changed"]["counts"], changed["counts"]);
    }

    #[test]
    fn a_staged_removal_with_a_working_tree_replacement_keeps_its_ancestry() {
        let original = app(6, 2, 1);
        let edited = original.replacen("return 1\n", "return 11\n", 1).replacen(
            "return 2\n",
            "return 12\n",
            1,
        );
        for head in [original.clone(), edited] {
            let repo = Repo::standard();
            repo.git(&["rm", "-q", "--cached", "src/app.ts"]);
            repo.write("src/app.ts", &head);
            let changed = repo.report(&["--fail-changed"], 0)["changed"].clone();
            assert_eq!(changed["removed"], json!([]));
            if head == original {
                assert_eq!(changed["entries"], json!([]));
                assert_eq!(changed["counts"]["touched"], 0);
            } else {
                let entry = only_entry(&changed);
                assert_eq!(entry["function"], "hot");
                assert_eq!(
                    (&entry["change"], &entry["verdict"]),
                    (&json!("modified"), &json!("over"))
                );
                assert_eq!(
                    entry["reason"],
                    "complexity did not rise (6 to 6), CRAP 42.0 above 30"
                );
            }
        }
    }

    #[test]
    fn an_edited_function_with_two_same_stem_base_candidates_fails_as_ambiguous() {
        let repo = Repo::with(&[(
            "src/hooks.ts",
            &format!("{}{}", callback(5, "first"), callback(15, "second")),
        )]);
        repo.write("src/hooks.ts", callback(12, "third"));
        let changed = repo.report(&["--fail-changed"], 1)["changed"].clone();
        let entry = only_entry(&changed);
        assert_eq!(entry["function"], "useEffect()");
        assert_eq!(
            (&entry["change"], &entry["verdict"]),
            (&json!("ambiguous"), &json!("fail"))
        );
        assert_eq!(
            entry["reason"],
            "no unique base match among 2 candidates, CRAP 156.0 above 30"
        );
        assert_eq!(
            entry["candidates"],
            json!([
                {"function": "useEffect()", "line": 1, "cyclomatic": 5},
                {"function": "useEffect()#2", "line": 8, "cyclomatic": 15},
            ])
        );
        assert_eq!(
            names(&changed["removed"]),
            ["src/hooks.ts::useEffect()", "src/hooks.ts::useEffect()#2"]
        );
        assert_eq!(
            (&changed["counts"]["ambiguous"], &changed["counts"]["fail"]),
            (&json!(1), &json!(1))
        );
    }

    #[test]
    fn a_split_keeps_the_surviving_name_and_judges_the_extracted_function_on_its_own() {
        let repo = Repo::with(&[("src/s.ts", &func("big", 12))]);
        let mut head = String::from("export function big(x: number) {\n  if (part(x)) return 1\n");
        for i in 7..12 {
            writeln!(head, "  if (x === {i}) return {i}").unwrap();
        }
        head.push_str("  return 0\n}\n\n");
        head.push_str(&func("part", 6));
        repo.write("src/s.ts", head);
        let changed = repo.report(&["--fail-changed"], 1)["changed"].clone();
        assert_eq!(
            names(&changed["entries"]),
            ["src/s.ts::big", "src/s.ts::part"]
        );
        let (big, part) = (&changed["entries"][0], &changed["entries"][1]);
        assert_eq!(
            (&big["change"], &big["verdict"]),
            (&json!("modified"), &json!("over"))
        );
        assert_eq!(
            big["reason"],
            "complexity did not rise (12 to 7), CRAP 56.0 above 30"
        );
        assert_eq!(
            (&part["change"], &part["verdict"]),
            (&json!("new"), &json!("fail"))
        );
        assert_eq!(part["reason"], "new function, CRAP 42.0 above 30");
    }

    #[test]
    fn a_deletion_only_hunk_inside_a_function_touches_it() {
        let base = func("legacy", 12);
        let repo = Repo::with(&[("src/l.ts", &base)]);
        repo.write("src/l.ts", base.replace("  if (x === 5) return 5\n", ""));
        let changed = repo.report(&["--fail-changed"], 0)["changed"].clone();
        let entry = only_entry(&changed);
        assert_eq!(entry["function"], "legacy");
        assert_eq!(
            (
                &entry["cyclomatic"],
                &entry["base_cyclomatic"],
                &entry["cyclomatic_delta"],
                &entry["verdict"]
            ),
            (&json!(11), &json!(12), &json!(-1), &json!("over"))
        );
        assert_eq!(
            entry["reason"],
            "complexity did not rise (12 to 11), CRAP 132.0 above 30"
        );
    }

    #[test]
    fn a_decision_added_in_a_nested_methods_decorator_or_key_touches_the_enclosing_function() {
        for (base, head, method_entry) in [
            ("  @dec(x) m() {}", "  @dec(x ? 1 : 2) m() {}", true),
            ("  [x]() {}", "  [x ? 1 : 2]() {}", false),
        ] {
            let repo = Repo::with(&[("src/d.ts", &outer_with_member(base))]);
            repo.write("src/d.ts", outer_with_member(head));
            let changed = repo.report(&["--fail-changed"], 1)["changed"].clone();
            let outer = &changed["entries"][0];
            assert_eq!(outer["function"], "outer");
            assert_eq!(
                (
                    &outer["change"],
                    &outer["base_cyclomatic"],
                    &outer["cyclomatic"],
                    &outer["verdict"]
                ),
                (&json!("modified"), &json!(5), &json!(6), &json!("fail"))
            );
            assert_eq!(
                outer["reason"],
                "complexity rose from 5 to 6, CRAP 42.0 above 30"
            );
            assert_eq!(changed["counts"]["fail"], 1);
            let fails: Vec<_> = changed["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["verdict"] == "fail")
                .collect();
            assert_eq!(fails, [outer]);
            if method_entry {
                assert_eq!(
                    names(&changed["entries"]),
                    ["src/d.ts::outer", "src/d.ts::outer::K::m"]
                );
                let method = &changed["entries"][1];
                assert_eq!(
                    (
                        &method["change"],
                        &method["base_cyclomatic"],
                        &method["cyclomatic"],
                        &method["verdict"]
                    ),
                    (&json!("modified"), &json!(1), &json!(1), &json!("pass"))
                );
                let counts = &changed["counts"];
                assert_eq!(
                    (&counts["touched"], &counts["modified"], &counts["worse"]),
                    (&json!(2), &json!(2), &json!(1))
                );
            } else {
                assert_eq!(names(&changed["entries"]), ["src/d.ts::outer"]);
            }
        }
    }

    #[test]
    fn a_complexity_increase_fails_even_when_historical_crap_may_have_fallen() {
        let repo = Repo::with(&[("src/q.ts", &func("legacy", 10))]);
        let head = func("legacy", 12);
        repo.write("src/q.ts", &head);
        let statements: Vec<usize> = (2..=13).collect();
        let mut lcov = String::from("SF:src/q.ts\n");
        for (i, line) in statements.iter().enumerate() {
            writeln!(lcov, "DA:{line},{}", u32::from(i < 3)).unwrap();
        }
        lcov.push_str("end_of_record\n");
        repo.write("cov.info", lcov);
        let out = repo.run_in(
            &repo.root(),
            &[
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                "json",
                "--fail-changed",
            ],
        );
        common::check(&out, 1);
        let changed = &report_of(&out.stdout)["changed"];
        let entry = only_entry(changed);
        assert_eq!(
            (
                &entry["cyclomatic_delta"],
                &entry["coverage"],
                &entry["crap"],
                &entry["verdict"]
            ),
            (&json!(2), &json!(25.0), &json!(72.75), &json!("fail"))
        );
    }

    #[test]
    fn a_branch_neutral_edit_to_a_function_above_the_threshold_is_over_and_passes_the_gate() {
        let base = func("legacy", 12);
        let repo = Repo::with(&[("src/l.ts", &base)]);
        repo.write(
            "src/l.ts",
            base.replace("return 3\n", "return 33\n")
                .replace("return 4\n", "return 44\n"),
        );
        let changed = repo.report(&["--fail-changed"], 0)["changed"].clone();
        let entry = only_entry(&changed);
        assert_eq!(
            (&entry["change"], &entry["verdict"]),
            (&json!("modified"), &json!("over"))
        );
        assert_eq!(
            entry["reason"],
            "complexity did not rise (12 to 12), CRAP 156.0 above 30"
        );
        assert_eq!(
            (&changed["counts"]["over"], &changed["counts"]["fail"]),
            (&json!(1), &json!(0))
        );
    }

    fn other_only(
        repo: &Repo,
        flags: &[&str],
    ) -> std::process::Output {
        let other = repo.read("src/other.ts");
        let mut lcov = String::from("SF:src/other.ts\n");
        for line in 1..=other.lines().count() {
            writeln!(lcov, "DA:{line},0").unwrap();
        }
        lcov.push_str("end_of_record\n");
        repo.write("cov.info", lcov);
        let args = [
            &[
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                "json",
            ][..],
            flags,
        ]
        .concat();
        repo.run_in(&repo.root(), &args)
    }

    fn legacy_and_fresh() -> Repo {
        let repo = Repo::with(&[
            ("src/m.ts", &func("legacy", 10)),
            ("src/other.ts", &func("other", 1)),
        ]);
        repo.write(
            "src/m.ts",
            format!("{}\n{}", func("legacy", 11), func("fresh", 6)),
        );
        repo
    }

    fn seen(entries: &Value) -> Vec<(String, Value, Value, Value)> {
        entries
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["function"].as_str().unwrap().to_owned(),
                    e["coverage"].clone(),
                    e["crap"].clone(),
                    e["verdict"].clone(),
                )
            })
            .collect()
    }

    #[test]
    fn missing_head_coverage_follows_the_selected_policy() {
        let entry = |name: &str, crap: f64, verdict: &str| {
            (name.to_owned(), Value::Null, json!(crap), json!(verdict))
        };
        for (policy, entries, skipped, nulls, fail, expected) in [
            (
                "pessimistic",
                vec![entry("legacy", 132.0, "fail"), entry("fresh", 42.0, "fail")],
                0,
                2,
                2,
                1,
            ),
            (
                "optimistic",
                vec![entry("legacy", 11.0, "pass"), entry("fresh", 6.0, "pass")],
                0,
                2,
                0,
                0,
            ),
            ("skip", vec![], 2, 0, 0, 0),
        ] {
            let repo = legacy_and_fresh();
            let out = other_only(&repo, &["--missing", policy, "--fail-changed"]);
            common::check(&out, expected);
            let changed = &report_of(&out.stdout)["changed"];
            assert_eq!(seen(&changed["entries"]), entries, "{policy}");
            let counts = &changed["counts"];
            assert_eq!(
                (
                    &counts["missing_skipped"],
                    &counts["coverage_null"],
                    &counts["fail"]
                ),
                (&json!(skipped), &json!(nulls), &json!(fail)),
                "{policy}"
            );
            assert_eq!(changed["removed"], json!([]));
        }
    }

    #[test]
    fn a_matched_empty_coverage_record_is_measured_zero_and_the_null_count_ignores_slicing() {
        let heavy = ("heavy".to_owned(), json!(0.0), json!(42.0), json!("fail"));
        let light = ("light".to_owned(), Value::Null, json!(6.0), json!("pass"));
        for (flags, entries, touched, nulls, skipped) in [
            (
                &["--missing", "pessimistic"][..],
                vec![heavy.clone(), light],
                2,
                1,
                0,
            ),
            (
                &["--missing", "pessimistic", "--min", "10"][..],
                vec![heavy.clone()],
                2,
                1,
                0,
            ),
            (
                &["--missing", "pessimistic", "--top", "1"][..],
                vec![heavy.clone()],
                2,
                1,
                0,
            ),
            (&["--missing", "skip"][..], vec![heavy.clone()], 1, 0, 1),
        ] {
            let repo = Repo::standard();
            repo.write("src/e.ts", func("heavy", 6));
            repo.write("src/n.ts", func("light", 2));
            let app_lines = repo.read("src/app.ts").lines().count();
            let mut lcov = String::from("SF:src/app.ts\n");
            for line in 1..=app_lines {
                writeln!(lcov, "DA:{line},0").unwrap();
            }
            lcov.push_str("end_of_record\nSF:src/e.ts\nend_of_record\n");
            repo.write("cov.info", lcov);
            let args = [
                &[
                    "--coverage",
                    "cov.info",
                    "--base",
                    "main",
                    "--format",
                    "json",
                ][..],
                flags,
            ]
            .concat();
            let out = repo.run_in(&repo.root(), &args);
            common::check(&out, 0);
            let changed = &report_of(&out.stdout)["changed"];
            assert_eq!(seen(&changed["entries"]), entries, "{flags:?}");
            let counts = &changed["counts"];
            assert_eq!(
                (
                    &counts["touched"],
                    &counts["coverage_null"],
                    &counts["missing_skipped"]
                ),
                (&json!(touched), &json!(nulls), &json!(skipped)),
                "{flags:?}"
            );
        }
    }

    #[test]
    fn allowed_touched_rows_are_counted_and_never_fail() {
        let repo = Repo::with(&[("src/m.ts", &func("legacy", 10))]);
        repo.write(
            "src/m.ts",
            format!("{}\n{}", func("legacy", 11), func("fresh", 6)),
        );
        let changed = repo.report(&["--allow", "legacy", "--fail-changed"], 1)["changed"].clone();
        let entry = only_entry(&changed);
        assert_eq!(
            (&entry["function"], &entry["verdict"]),
            (&json!("fresh"), &json!("fail"))
        );
        assert_eq!(
            (&changed["counts"]["allowed"], &changed["counts"]["fail"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(changed["removed"], json!([]));
        let changed = repo.report(
            &["--allow", "legacy", "--allow", "fresh", "--fail-changed"],
            0,
        )["changed"]
            .clone();
        assert_eq!(changed["entries"], json!([]));
        assert_eq!(changed["counts"]["allowed"], 2);
    }

    /// One file's functions as `(name, cyclomatic)`.
    fn functions() -> impl Strategy<Value = Vec<(String, usize)>> {
        proptest::collection::btree_map("[a-e]", 1usize..=8, 0..=4)
            .prop_map(|map| map.into_iter().collect())
    }

    fn source(functions: &[(String, usize)]) -> String {
        functions
            .iter()
            .map(|(name, cc)| func(name, *cc))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn presentation() -> impl Strategy<Value = Vec<String>> {
        (
            proptest::option::of(1usize..=3),
            proptest::option::of(0u32..=60),
            proptest::bool::ANY,
        )
            .prop_map(|(top, min, by_file)| {
                let mut flags = Vec::new();
                if let Some(top) = top {
                    flags.extend(["--top".to_owned(), top.to_string()]);
                }
                if let Some(min) = min {
                    flags.extend(["--min".to_owned(), min.to_string()]);
                }
                if by_file {
                    flags.extend(["--sort".to_owned(), "file".to_owned()]);
                }
                flags
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 6, ..support::proptest_config() })]
        #[test]
        fn the_changed_verdict_and_counts_are_invariant_under_presentation(
            base in functions(),
            head in functions(),
            shown in presentation(),
            summary in proptest::bool::ANY,
            gate in proptest::bool::ANY,
            over_fails in proptest::bool::ANY,
        ) {
            let repo = Repo::with(&[("src/p.ts", &source(&base))]);
            repo.write("src/p.ts", source(&head));
            if over_fails {
                repo.write(".crapts.toml", "fail-changed-over = true\n");
            }
            let gate: &[&str] = if gate { &["--fail-changed"] } else { &[] };
            let oracle = repo.run(gate);
            let expected = code(&oracle);
            let oracle = report_of(&oracle.stdout);
            let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
            let json = repo.run(&[gate, &shown].concat());
            prop_assert_eq!(code(&json), expected);
            let json = report_of(&json.stdout);
            prop_assert_eq!(&json["changed"]["counts"], &oracle["changed"]["counts"]);
            prop_assert_eq!(&json["summary"]["changed_failures"], &oracle["summary"]["changed_failures"]);
            let all = oracle["changed"]["entries"].as_array().unwrap();
            for entry in json["changed"]["entries"].as_array().unwrap() {
                prop_assert!(all.contains(entry));
            }
            for format in ["text", "markdown", "pr-comment", "github", "shields"] {
                let mut args = [&["--coverage", "cov.info", "--base", "main", "--format", format][..], gate, &shown].concat();
                if summary && matches!(format, "text" | "markdown" | "pr-comment") {
                    args.push("--summary");
                }
                let out = repo.run_in(&repo.root(), &args);
                prop_assert_eq!(code(&out), expected, "{}", format);
                let body = String::from_utf8(out.stdout).unwrap();
                match format {
                    "text" | "markdown" | "pr-comment" => {
                        let line = stated_counts(&oracle["changed"]["counts"], summary, over_fails);
                        prop_assert!(
                            body.lines().any(|l| l.starts_with(&line)),
                            "{}: {} not in {}", format, line, body
                        );
                    },
                    "github" => {
                        for annotation in body.lines().filter(|l| l.contains("title=Changed function::")) {
                            let (_, message) = annotation.split_once("title=Changed function::").unwrap();
                            let (name, _) = message.split_once(": ").unwrap();
                            prop_assert!(
                                all.iter().any(|e| e["function"] == name
                                    && (e["verdict"] == "fail" || (over_fails && e["verdict"] == "over"))),
                                "{}", annotation
                            );
                        }
                    },
                    _ => {},
                }
            }
        }
    }

    fn stated_counts(
        counts: &Value,
        summary: bool,
        over_fails: bool,
    ) -> String {
        let count = |name: &str| counts[name].as_u64().unwrap();
        let (touched, fail, over) = (count("touched"), count("fail"), count("over"));
        if summary && over_fails && over > 0 {
            format!(
                "Changed functions: {touched} touched, {} failing ({fail} fail, {over} over).",
                fail + over
            )
        } else if summary {
            format!("Changed functions: {touched} touched, {fail} fail.")
        } else if touched == 0 {
            "No touched functions against main.".to_owned()
        } else {
            let noun = if touched == 1 {
                "function"
            } else {
                "functions"
            };
            format!(
                "{fail} fail, {over} over, {} pass among {touched} touched {noun}",
                touched - fail - over
            )
        }
    }
}

mod rendering {
    use std::fmt::Write as _;

    use serde_json::{Value, json};

    use super::cli::{Repo, app, line_of, recorded_tree};
    #[cfg(unix)]
    use super::common;
    use super::func;

    const ARROW: &str = "\u{2192}";
    const DASH: &str = "\u{2014}";

    fn text(
        repo: &Repo,
        format: &str,
        extra: &[&str],
    ) -> (String, i32) {
        repo.uncovered();
        let args = [
            &[
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                format,
            ][..],
            extra,
        ]
        .concat();
        let out = repo.run_in(&repo.root(), &args);
        (
            String::from_utf8(out.stdout).unwrap(),
            out.status.code().unwrap(),
        )
    }

    fn nonempty(body: &str) -> Vec<&str> {
        body.lines()
            .filter(|line| !line.trim().is_empty())
            .collect()
    }

    fn table_rows<'b>(lines: &[&'b str]) -> Vec<&'b str> {
        lines
            .iter()
            .skip_while(|line| !line.starts_with("| Verdict"))
            .skip(2)
            .take_while(|line| line.starts_with('|'))
            .copied()
            .collect()
    }

    fn cells(row: &str) -> Vec<&str> {
        row.trim_matches('|').split(" | ").map(str::trim).collect()
    }

    #[test]
    fn a_pr_comment_leads_with_the_changed_section_directly_after_the_marker() {
        let repo = recorded_tree();
        for format in ["pr-comment", "markdown"] {
            let (body, code) = text(&repo, format, &[]);
            assert_eq!(code, 0, "{body}");
            let lines = nonempty(&body);
            let start = if format == "pr-comment" {
                assert_eq!(body.lines().next(), Some("<!-- crapts-report -->"));
                1
            } else {
                lines
                    .iter()
                    .position(|line| *line == "## Changed functions")
                    .unwrap()
            };
            assert_eq!(lines[start], "## Changed functions", "{body}");
            assert_eq!(
                lines[start + 1],
                "1 fail, 0 over, 1 pass among 2 touched functions against main."
            );
            assert_eq!(
                lines[start + 2],
                format!(
                    "| Verdict | Function | Location | CC (base {ARROW} head) | Coverage | CRAP | Change |"
                )
            );
            let rows = table_rows(&lines);
            assert_eq!(rows.len(), 2, "{body}");
            let legacy = cells(rows[0]);
            assert_eq!(legacy[0], "fail");
            assert_eq!(legacy[1], "`legacy`");
            assert_eq!(
                &legacy[3..],
                [
                    format!("10 {ARROW} 11").as_str(),
                    "0.0",
                    "132.0",
                    "modified"
                ]
            );
            let fresh = cells(rows[1]);
            assert_eq!(fresh[0], "pass");
            assert_eq!(fresh[1], "`fresh`");
            assert_eq!(
                &fresh[3..],
                [format!("{DASH} {ARROW} 2").as_str(), "0.0", "6.0", "new"]
            );
            let after = lines.iter().position(|line| *line == rows[1]).unwrap() + 1;
            assert_eq!(lines[after], "Removed: 1 function. Skipped: 1 path.");
            let heading = lines
                .iter()
                .skip(after)
                .position(|line| line.starts_with("## "))
                .unwrap();
            assert!(heading > 0, "{body}");
        }
    }

    #[test]
    fn the_text_report_shows_failures_first_then_the_removed_and_skipped_summary() {
        let repo = recorded_tree();
        let b = repo.rev("main");
        let (body, code) = text(&repo, "text", &[]);
        assert_eq!(code, 0, "{body}");
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(
            lines[0],
            format!("Changed functions against main (merge base {})", &b[..12])
        );
        let header = lines
            .iter()
            .position(|line| line.contains("Verdict"))
            .unwrap();
        for column in [
            "Verdict",
            "Function",
            "Location",
            &format!("CC (base {ARROW} head)"),
            "Coverage",
            "CRAP",
            "Change",
        ] {
            assert!(lines[header].contains(column), "{column}: {body}");
        }
        let legacy = lines
            .iter()
            .position(|line| line.contains("legacy"))
            .unwrap();
        let fresh = lines
            .iter()
            .position(|line| line.contains("fresh"))
            .unwrap();
        assert!(header < legacy && legacy < fresh, "{body}");
        assert!(lines[legacy].starts_with("fail "), "{body}");
        assert!(lines[fresh].starts_with("pass "), "{body}");
        let counts = lines
            .iter()
            .position(|line| *line == "1 fail, 0 over, 1 pass among 2 touched functions.")
            .unwrap_or_else(|| panic!("{body}"));
        assert!(counts > fresh);
        assert_eq!(lines[counts + 1], "Removed: 1 function. Skipped: 1 path.");
        assert!(
            lines[counts + 2..]
                .iter()
                .any(|line| line.contains("cold") || line.contains("legacy")),
            "{body}"
        );
    }

    #[test]
    fn a_run_with_no_touched_rows_says_so_in_every_text_format() {
        let repo = Repo::standard();
        for (format, heading) in [
            ("text", "Changed functions against main (merge base"),
            ("markdown", "## Changed functions"),
            ("pr-comment", "## Changed functions"),
        ] {
            let (body, _) = text(&repo, format, &[]);
            let lines = nonempty(&body);
            let at = lines
                .iter()
                .position(|line| line.starts_with(heading))
                .unwrap_or_else(|| panic!("{format}: {body}"));
            assert_eq!(
                lines[at + 1],
                "No touched functions against main.",
                "{format}"
            );
            assert!(!lines[at + 2].contains("Verdict"), "{format}: {body}");
        }
    }

    fn many(count: usize) -> String {
        (1..=count).fold(String::new(), |mut source, i| {
            writeln!(source, "{}", func(&format!("f{i:02}"), 6)).unwrap();
            source
        })
    }

    #[test]
    fn the_pr_comment_caps_the_changed_table_at_25_rows() {
        let repo = Repo::standard();
        repo.write("src/many.ts", many(30));
        let (body, _) = text(&repo, "pr-comment", &[]);
        let lines = nonempty(&body);
        let rows = table_rows(&lines);
        let names: Vec<String> = rows
            .iter()
            .map(|row| cells(row)[1].trim_matches('`').to_owned())
            .collect();
        let expected: Vec<String> = (1..=25).map(|i| format!("f{i:02}")).collect();
        assert_eq!(names, expected);
        let after = lines
            .iter()
            .position(|line| *line == *rows.last().unwrap())
            .unwrap()
            + 1;
        assert_eq!(lines[after], "and 5 more changed functions");
        assert!(
            lines.contains(&"30 fail, 0 over, 0 pass among 30 touched functions against main.")
        );
    }

    #[test]
    fn github_annotates_failing_changed_rows_by_gate_setting() {
        let repo = Repo::standard();
        let source = format!("{}{}\n{}", app(6, 2, 1), func("fresh", 6), func("small", 2));
        repo.write("src/app.ts", &source);
        let line = line_of(&source, "fresh");
        for (flags, level) in [(&[][..], "::warning"), (&["--fail-changed"][..], "::error")] {
            for dir in [repo.root(), repo.root().join("src")] {
                repo.uncovered();
                let coverage = repo.root().join("cov.info");
                let args = [
                    &[
                        "--coverage",
                        coverage.to_str().unwrap(),
                        "--base",
                        "main",
                        "--format",
                        "github",
                    ][..],
                    flags,
                ]
                .concat();
                let out = repo.run_in(&dir, &args);
                let body = String::from_utf8(out.stdout).unwrap();
                let changed: Vec<&str> = body
                    .lines()
                    .filter(|l| l.contains("title=Changed function"))
                    .collect();
                assert_eq!(
                    changed,
                    [format!(
                        "{level} file=src/app.ts,line={line},title=Changed function::fresh: new function, CRAP 42.0 above 30"
                    )],
                    "{body}"
                );
                assert!(body.starts_with(changed[0]), "{body}");
                assert!(body.lines().count() > 1, "{body}");
            }
        }
    }

    fn over_counted_as_failure() -> Repo {
        let base = func("legacy", 12);
        let repo = Repo::with(&[("src/l.ts", &base)]);
        repo.write(".crapts.toml", "fail-changed-over = true\n");
        repo.write(
            "src/l.ts",
            format!(
                "{}\n{}",
                base.replace("return 3\n", "return 33\n")
                    .replace("return 4\n", "return 44\n"),
                func("fresh", 2)
            ),
        );
        repo
    }

    #[test]
    fn text_formats_say_that_over_counts_as_a_failure() {
        let repo = over_counted_as_failure();
        let note = "Over counts as a failure: fail-changed-over is set.";
        for (format, counts) in [
            (
                "pr-comment",
                "0 fail, 1 over, 1 pass among 2 touched functions against main.",
            ),
            (
                "markdown",
                "0 fail, 1 over, 1 pass among 2 touched functions against main.",
            ),
            ("text", "0 fail, 1 over, 1 pass among 2 touched functions."),
        ] {
            let (body, code) = text(&repo, format, &[]);
            assert_eq!(code, 0, "{format}: {body}");
            let lines: Vec<&str> = body.lines().collect();
            let at = lines
                .iter()
                .position(|line| *line == counts)
                .unwrap_or_else(|| panic!("{format}: no counts line in {body}"));
            assert_eq!(lines.get(at + 1), Some(&note), "{format}: {body}");
            assert_eq!(body.matches(note).count(), 1, "{format}: {body}");
            let (summary, _) = text(&repo, format, &["--summary"]);
            let line = "Changed functions: 2 touched, 1 failing (0 fail, 1 over).";
            let lines: Vec<&str> = nonempty(&summary)
                .into_iter()
                .filter(|l| *l != "<!-- crapts-report -->")
                .collect();
            assert_eq!(lines.first(), Some(&line), "{format}: {summary}");
            assert!(
                !lines[1..].iter().any(|l| l.starts_with("Changed functions")
                    || *l == note
                    || l.starts_with("0 fail, 1 over")),
                "{format}: {summary}"
            );
        }
    }

    #[test]
    fn github_annotates_over_rows_that_count_as_failures() {
        let repo = over_counted_as_failure();
        for (flags, level, expected) in [
            (&[][..], "::warning", 0),
            (&["--fail-changed"][..], "::error", 1),
        ] {
            let (body, code) = text(&repo, "github", flags);
            assert_eq!(code, expected, "{body}");
            assert_eq!(
                body.lines().next(),
                Some(
                    format!(
                        "{level} file=src/l.ts,line=1,title=Changed function::legacy: \
                         complexity did not rise (12 to 12), CRAP 156.0 above 30"
                    )
                    .as_str()
                ),
                "{body}"
            );
            let changed: Vec<&str> = body
                .lines()
                .filter(|line| line.contains("title=Changed function::"))
                .collect();
            assert_eq!(changed.len(), 1, "{body}");
        }
    }

    #[test]
    fn summary_mode_keeps_a_one_line_changed_result() {
        let repo = recorded_tree();
        for format in ["text", "markdown", "pr-comment"] {
            let (body, _) = text(&repo, format, &["--summary"]);
            let lines = nonempty(&body);
            assert!(
                lines.contains(&"Changed functions: 2 touched, 1 fail."),
                "{format}: {body}"
            );
            if format == "pr-comment" {
                assert_eq!(
                    body.lines().nth(1),
                    Some("Changed functions: 2 touched, 1 fail."),
                    "{body}"
                );
            }
            if format == "markdown" {
                let head: Vec<&str> = body.lines().take(3).collect();
                assert_eq!(
                    head,
                    [
                        "<!-- crapts-report -->",
                        "",
                        "Changed functions: 2 touched, 1 fail."
                    ],
                    "{body}"
                );
            }
        }
    }

    #[test]
    fn text_formats_show_the_touched_rows_the_gate_did_not_judge() {
        let cases: [(&[&str], &str, &str, &str); 3] = [
            (
                &["--missing", "skip"],
                "No touched functions against main.",
                "Also: 2 skipped for missing coverage.",
                "Changed functions: 0 touched, 0 fail.",
            ),
            (
                &["--missing", "pessimistic"],
                "2 fail, 0 over, 0 pass among 2 touched functions",
                "Also: 2 scored without coverage data.",
                "Changed functions: 2 touched, 2 fail.",
            ),
            (
                &["--missing", "skip", "--allow", "legacy"],
                "No touched functions against main.",
                "Also: 1 allowed, 1 skipped for missing coverage.",
                "Changed functions: 0 touched, 0 fail.",
            ),
        ];
        for (flags, full, also, summary) in cases {
            let repo = Repo::with(&[
                ("src/m.ts", &func("legacy", 10)),
                ("src/other.ts", &func("other", 1)),
            ]);
            repo.write(
                "src/m.ts",
                format!("{}\n{}", func("legacy", 11), func("fresh", 6)),
            );
            repo.write(
                "cov.info",
                "SF:src/other.ts\nDA:1,0\nDA:2,0\nend_of_record\n",
            );
            for format in ["text", "markdown", "pr-comment"] {
                for summarized in [false, true] {
                    let args = [
                        &[
                            "--coverage",
                            "cov.info",
                            "--base",
                            "main",
                            "--format",
                            format,
                        ][..],
                        flags,
                        if summarized { &["--summary"][..] } else { &[] },
                    ]
                    .concat();
                    let out = repo.run_in(&repo.root(), &args);
                    let body = String::from_utf8(out.stdout).unwrap();
                    let lines = nonempty(&body);
                    let first = if summarized { summary } else { full };
                    let at = lines
                        .iter()
                        .position(|line| line.starts_with(first))
                        .unwrap_or_else(|| panic!("{format} {flags:?} {summarized}: {body}"));
                    assert_eq!(
                        lines[at + 1],
                        also,
                        "{format} {flags:?} {summarized}: {body}"
                    );
                    let has_table = lines.iter().any(|line| line.contains("CC (base"));
                    assert_eq!(
                        has_table,
                        !summarized && flags.len() == 2 && flags[1] == "pessimistic",
                        "{format} {flags:?}: {body}"
                    );
                    if has_table {
                        for name in ["legacy", "fresh"] {
                            assert_eq!(coverage_cell(&lines, format, name), DASH, "{body}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_shields_badge_shows_current_scores_while_the_changed_gate_still_trips() {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", 6)),
        );
        let (body, code) = text(&repo, "shields", &["--fail-changed"]);
        assert_eq!(code, 1);
        let badge: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (&badge["message"], &badge["color"]),
            (&json!("2 crappy"), &json!("yellow"))
        );
        assert!(!body.contains("Changed"), "{body}");
    }

    /// These fixtures reach the limit through a path of about 2,500
    /// characters, which macOS refuses and Linux, with `PATH_MAX` 4096, takes.
    #[cfg(target_os = "linux")]
    mod budget {
        use super::*;

        fn long_dir(
            length: usize,
            last: char,
        ) -> String {
            let rest = length - "src".len();
            let parts = rest.div_ceil(201);
            let mut names = vec![rest / parts - 1; parts];
            for name in names.iter_mut().take(rest % parts) {
                *name += 1;
            }
            let mut dir = String::from("src");
            for name in names {
                dir.push('/');
                dir.push_str(&"d".repeat(name));
            }
            dir.pop();
            dir.push(last);
            assert_eq!(dir.chars().count(), length);
            dir
        }

        fn sized(
            dir: &str,
            marker: &str,
        ) -> (String, usize, i32, i32) {
            let repo = Repo::standard();
            repo.write(&format!("{dir}/many.ts"), many(30));
            let (json, json_code) = text(&repo, "json", &[]);
            assert_ne!(json.len(), 0);
            let (body, code) = text(&repo, "pr-comment", &["--comment-marker", marker]);
            let units = body.encode_utf16().count();
            (body, units, code, json_code)
        }

        fn tuned(
            target: usize,
            wide_path: bool,
        ) -> (String, String) {
            let (_, short, ..) = sized(&long_dir(40, 'd'), &marker(0));
            let (_, longer, ..) = sized(&long_dir(41, 'd'), &marker(0));
            let per_char = longer - short;
            let extra = if wide_path { per_char } else { 0 };
            let room = target - extra - short;
            let length = 40 + room / per_char;
            let wide = room % per_char;
            let last = if wide_path { '\u{1F600}' } else { 'd' };
            let dir = long_dir(length, 'd');
            let (_, plain, ..) = sized(&dir, &marker(0));
            assert_eq!(plain + extra + wide, target);
            (long_dir(length, last), marker(wide))
        }

        #[test]
        fn the_whole_pr_comment_fits_the_65536_unit_comment_limit() {
            let counts = "30 fail, 0 over, 0 pass among 30 touched functions against main.";
            let (dir, mark) = tuned(65_536, false);
            let (body, units, code, json_code) = sized(&dir, &mark);
            assert_eq!(units, 65_536);
            assert_eq!(code, json_code);
            let lines = nonempty(&body);
            assert_eq!(lines[0], mark);
            assert!(lines.contains(&"## Changed functions") && lines.contains(&counts));
            assert_eq!(table_rows(&lines).len(), 25);
            assert!(lines.contains(&"and 5 more changed functions"));
            assert!(
                body.contains("| CRAP | CC |"),
                "the core report is complete"
            );

            let (dir, mark) = tuned(65_538, true);
            let (body, units, code, json_code) = sized(&dir, &mark);
            assert!(units <= 65_536, "{units}");
            assert_eq!(code, json_code);
            let lines = nonempty(&body);
            assert_eq!(lines[0], mark);
            assert!(lines.contains(&counts));
            assert_eq!(table_rows(&lines).len(), 25);
            assert!(
                !body.contains("| CRAP | CC |"),
                "the core report is in its summary form"
            );

            let (body, units, code, json_code) = sized(&long_dir(3_000, 'd'), &marker(0));
            assert!(units <= 65_536, "{units}");
            assert_eq!(code, json_code);
            assert!(nonempty(&body).contains(&counts));
            assert_longest_prefix(&body);
        }
    }

    /// Long source links grow every row as a long path would, without a
    /// path that macOS refuses, so this case runs everywhere.
    #[test]
    fn a_comment_still_over_the_limit_keeps_the_longest_prefix_of_changed_rows() {
        let repo = Repo::standard();
        repo.write("src/many.ts", many(30));
        let reference = "r".repeat(1_400);
        let link_flags = [
            "--repo-url",
            "https://example.invalid/o/r",
            "--commit-ref",
            reference.as_str(),
        ];
        let (body, code) = text(&repo, "pr-comment", &link_flags);
        let (_, json_code) = text(&repo, "json", &[]);
        assert_eq!(code, json_code, "{body}");
        assert!(body.encode_utf16().count() <= 65_536);
        assert!(
            !body.contains("| CRAP | CC |"),
            "the core report is in its summary form"
        );
        let lines = nonempty(&body);
        assert!(
            table_rows(&lines)
                .iter()
                .all(|row| row.contains(&reference))
        );
        assert_longest_prefix(&body);
    }

    #[cfg(unix)]
    #[test]
    fn a_pr_comment_that_cannot_fit_even_without_changed_rows_exits_2() {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", 6)),
        );
        repo.uncovered();
        let marker = "m".repeat(65_536);
        let out = repo.run_in(
            &repo.root(),
            &[
                "--coverage",
                "cov.info",
                "--base",
                "main",
                "--format",
                "pr-comment",
                "--comment-marker",
                &marker,
                "--output",
                "out.md",
            ],
        );
        common::check(&out, 2);
        assert_eq!(out.stdout.as_slice(), b"");
        assert!(!repo.root().join("out.md").exists());
        assert!(String::from_utf8_lossy(&out.stderr).contains("65536"));
    }

    /// Windows limits a whole command line to 32,767 characters, so the
    /// oversized marker goes through the library entry point here.
    #[test]
    fn an_oversized_marker_is_refused_before_the_output_is_touched() {
        let repo = Repo::standard();
        repo.write(
            "src/app.ts",
            format!("{}{}", app(6, 2, 1), func("fresh", 6)),
        );
        repo.uncovered();
        let marker = "m".repeat(65_536);
        let cases: [&[&str]; 3] = [&["--base", "main"], &[], &["--base", "main", "--summary"]];
        for base in cases {
            repo.write("out.md", "keep");
            let args: Vec<std::ffi::OsString> = [
                &["--coverage", "cov.info", "--format", "pr-comment"][..],
                base,
                &["--comment-marker", &marker, "--output", "out.md"],
            ]
            .concat()
            .into_iter()
            .map(Into::into)
            .collect();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = crapts::cli::run(&repo.root(), &args, &mut out, &mut err);
            assert_eq!(code, std::process::ExitCode::from(2), "{base:?}");
            assert_eq!(out.as_slice(), b"");
            assert_eq!(repo.read("out.md"), "keep");
            assert!(String::from_utf8_lossy(&err).contains("65536"));
        }
    }

    fn marker(wide: usize) -> String {
        let mut marker: String = "\u{1F600}".repeat(wide);
        marker.push_str(&"m".repeat(60 - wide));
        marker
    }

    fn coverage_cell(
        lines: &[&str],
        format: &str,
        name: &str,
    ) -> String {
        if format == "text" {
            let row = lines
                .iter()
                .find(|line| line.split_whitespace().nth(1) == Some(name))
                .unwrap_or_else(|| panic!("no {name} row"));
            let cells: Vec<&str> = row
                .split("  ")
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect();
            return cells[4].to_owned();
        }
        let span = format!("`{name}`");
        let row = table_rows(lines)
            .into_iter()
            .find(|row| cells(row)[1] == span)
            .unwrap_or_else(|| panic!("no {name} row"));
        cells(row)[4].to_owned()
    }

    /// Checks that the changed table keeps f01 onward in order and that one
    /// more row, with its omission line adjusted, would pass the limit.
    fn assert_longest_prefix(body: &str) {
        let lines = nonempty(body);
        let rows = table_rows(&lines);
        let kept = rows.len();
        assert!(kept > 0 && kept < 25, "{kept}");
        for (i, row) in rows.iter().enumerate() {
            assert!(cells(row)[1].contains(&format!("`f{:02}`", i + 1)), "{row}");
        }
        let omitted = 30 - kept;
        let omission = format!("and {omitted} more changed functions");
        let after = lines
            .iter()
            .position(|line| *line == rows[kept - 1])
            .unwrap()
            + 1;
        assert_eq!(lines[after], omission);
        let line = |i: usize| 9 * (i - 1) + 1;
        let next = rows[kept - 1]
            .replace(&format!("`f{kept:02}`"), &format!("`f{:02}`", kept + 1))
            .replace(
                &format!(":{}`", line(kept)),
                &format!(":{}`", line(kept + 1)),
            )
            .replace(
                &format!("#L{})", line(kept)),
                &format!("#L{})", line(kept + 1)),
            );
        let noun = if omitted == 2 {
            "function"
        } else {
            "functions"
        };
        let fewer = format!("and {} more changed {noun}", omitted - 1);
        let units = |text: &str| text.encode_utf16().count();
        let grown = units(body) + units(&next) + 1 + units(&fewer) - units(&omission);
        assert!(grown > 65_536, "{grown}");
    }

    fn plain_comment(
        reference: usize,
        marker: &str,
    ) -> (String, i32) {
        let repo = Repo::standard();
        repo.write("src/many.ts", many(30));
        repo.uncovered();
        let reference = "r".repeat(reference);
        let out = repo.run_in(
            &repo.root(),
            &[
                "--coverage",
                "cov.info",
                "--format",
                "pr-comment",
                "--comment-marker",
                marker,
                "--repo-url",
                "https://example.invalid/o/r",
                "--commit-ref",
                &reference,
            ],
        );
        (
            String::from_utf8(out.stdout).unwrap(),
            out.status.code().unwrap(),
        )
    }

    #[test]
    fn a_comment_without_base_is_fitted_to_the_limit_as_well() {
        let units = |body: &str| body.encode_utf16().count();
        let (short, _) = plain_comment(100, &marker(0));
        let (longer, _) = plain_comment(101, &marker(0));
        let per_char = units(&longer) - units(&short);
        assert!(per_char <= 61, "{per_char}");
        let room = 65_536 - units(&short);
        let (body, code) = plain_comment(100 + room / per_char, &marker(room % per_char));
        assert_eq!(units(&body), 65_536);
        assert_eq!(code, 0);
        assert!(
            body.contains("| CRAP | CC |"),
            "the core report is complete"
        );
        let (body, code) = plain_comment(100 + room / per_char, &marker(room % per_char + 1));
        assert!(units(&body) <= 65_536);
        assert_eq!(code, 0);
        assert!(
            !body.contains("| CRAP | CC |"),
            "the core report is in its summary form"
        );
        assert!(!body.contains("## Changed functions"));
    }
}

#[test]
fn s21_git_keeps_untouched_peers_and_json_alone_supplies_duplicate_history() {
    let src = "export function copy(x){if (x) return 1; return 0}";
    let repo = cli::Repo::with(&[("a.ts", src), (".crapts.toml", "[duplicates]\nmin-nodes=0")]);
    repo.uncovered();
    let recorded = repo.run_in(
        &repo.root(),
        &["--coverage", "cov.info", "--duplicates", "--format", "json"],
    );
    common::check(&recorded, 0);
    repo.write("baseline.json", recorded.stdout);
    repo.write("b.ts", src);
    repo.commit("copy");
    let gate = ["--fail-changed", "--threshold", "1"];
    let plain = repo.report(&gate, 1);
    for (flags, recorded) in [
        (&["--duplicates"][..], false),
        (&["--duplicates", "--baseline", "baseline.json"][..], true),
    ] {
        let doc = repo.report(&[flags, &gate].concat(), 1);
        assert_eq!(doc["changed"], plain["changed"]);
        let group = &doc["duplicate_groups"][0];
        assert_eq!(group["members"][0]["file"], "a.ts");
        assert_eq!(group["members"][1]["file"], "b.ts");
        assert_eq!(
            group.get("status").and_then(Value::as_str),
            recorded.then_some("new")
        );
    }
    let out = repo.run_in(
        &repo.root(),
        &[
            "--duplicates",
            "--base",
            "main",
            "--format",
            "json",
            "--missing",
            "skip",
        ],
    );
    common::check(&out, 0);
    let doc = common::validated_report(&out.stdout);
    assert_eq!(
        doc["duplicate_groups"][0]["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(doc["coverage_kind"], "none");
    assert_eq!(doc["changed"]["entries"], json!([]));
    assert_eq!(doc["changed"]["counts"]["missing_skipped"], 1);
}

mod duplicate_fitting {
    use super::cli::Repo;
    use std::{ffi::OsString, fs, process::ExitCode};

    fn project() -> Repo {
        let repo = Repo::init();
        repo.write(
            ".crapts.toml",
            "[duplicates]\nmin-nodes=0\nmin-similarity=1.0",
        );
        for (n, body) in ["return x+1", "return x()", "throw x"]
            .into_iter()
            .enumerate()
        {
            for i in 0..2 {
                let name = format!("f{n}_{i}{}", "𐐀".repeat(220));
                repo.write(
                    &format!("g{n}_{i}.ts"),
                    format!("function {name}(x){{{body}}}"),
                );
            }
        }
        repo.commit("duplicate fixture");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write(
            "change.ts",
            "function changedOnly(x){if(x) return 1;return 0}",
        );
        repo.commit("add changed row");
        repo.uncovered();
        repo
    }

    fn render(
        repo: &Repo,
        mark: &str,
        flags: &[&str],
    ) -> (ExitCode, String, String) {
        let args = [
            "--coverage",
            "cov.info",
            "--duplicates",
            "--format",
            "pr-comment",
            "--threshold",
            "1",
            "--comment-marker",
            mark,
        ]
        .into_iter()
        .chain(flags.iter().copied())
        .map(OsString::from)
        .collect::<Vec<_>>();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crapts::cli::run(&repo.root(), &args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn two_rows_marker(
        full: &str,
        spare: usize,
    ) -> String {
        let row = full.lines().rfind(|l| l.contains("<br><sub>")).unwrap();
        let footer = "\n_…and 1 more, see CI artifact for the full report._\n";
        let cost = full.encode_utf16().count() - row.encode_utf16().count() - 1
            + footer.encode_utf16().count();
        "M".repeat(65_536 - cost + 1 - spare)
    }

    #[test]
    fn s24_s50_first_fit_reduces_duplicate_rows_before_changed_details() {
        let repo = project();
        for base in [true, false] {
            let flags: &[&str] = if base {
                &["--base", "main", "--fail-changed"]
            } else {
                &[]
            };
            let summary = [flags, &["--summary"]].concat();
            let (expected, short, _) = render(&repo, "M", &summary);
            assert_eq!(short.lines().filter(|l| l.contains("<br><sub>")).count(), 3);
            let mark = two_rows_marker(&short, 0);
            let (code, body, err) = render(&repo, &mark, &summary);
            assert_eq!(code, expected, "{err}");
            assert_eq!(body.encode_utf16().count(), 65_536);
            assert_eq!(body.lines().next(), Some(mark.as_str()));
            assert_eq!(body.lines().filter(|l| l.contains("<br><sub>")).count(), 2);
            assert!(body.contains("and 1 more, see CI artifact"));
            assert_eq!(body.contains("Changed functions: 1 touched, 1 fail."), base);
            assert!(!body.contains("changedOnly`"));
            if base {
                let mark = two_rows_marker(&short, 550);
                let (code, fitted, err) = render(&repo, &mark, flags);
                assert_eq!(code, ExitCode::from(1), "{err}");
                assert_eq!(fitted.lines().next(), Some(mark.as_str()));
                assert_eq!(fitted.lines().nth(1), Some(""));
                assert!(fitted.encode_utf16().count() <= 65_536);
                assert_eq!(
                    fitted.lines().filter(|l| l.contains("<br><sub>")).count(),
                    2
                );
                assert!(
                    fitted.contains("## Changed functions")
                        && fitted.contains("changedOnly")
                        && fitted.contains("and 1 more, see CI artifact")
                );
                let third_row = short.lines().rfind(|l| l.contains("<br><sub>")).unwrap();
                let shorter = &mark[..mark.len() - third_row.encode_utf16().count()];
                let (code, three_rows, err) = render(&repo, shorter, flags);
                assert_eq!(code, ExitCode::from(1), "{err}");
                assert_eq!(
                    three_rows
                        .lines()
                        .filter(|l| l.contains("<br><sub>"))
                        .count(),
                    3
                );
                assert!(three_rows.contains("changedOnly"));
                assert!(!three_rows.contains("| CRAP | CC |"));
                let body = three_rows.strip_prefix(shorter).unwrap();
                assert!(body.encode_utf16().count() + mark.len() > 65_536);
                assert!(!fitted.contains("| CRAP | CC |"));
            }
        }
    }

    #[test]
    fn s25_the_smallest_duplicate_summary_fits_at_the_limit_and_preserves_a_file_above_it() {
        let repo = project();
        let flags = ["--summary", "--base", "main", "--fail-changed"];
        let (_, full, _) = render(&repo, "M", &flags);
        let first = full.find("| Pair | Similarity |").unwrap();
        let expected = format!(
            "{}\n_…and 3 more, see CI artifact for the full report._\n",
            &full[..first]
        );
        let mark = "M".repeat(65_536 + 1 - expected.encode_utf16().count());
        let mut output = flags.to_vec();
        output.extend(["--output", "out.md"]);
        let (code, stdout, err) = render(&repo, &mark, &output);
        assert_eq!(code, ExitCode::from(1), "{err}");
        assert_eq!(stdout, "");
        let out = repo.read("out.md");
        assert_eq!(out.encode_utf16().count(), 65_536);
        assert_eq!(out, expected.replacen("M\n", &format!("{mark}\n"), 1));
        fs::write(repo.root().join("out.md"), "keep me").unwrap();
        let (code, stdout, err) = render(&repo, &format!("{mark}x"), &output);
        assert_eq!(code, ExitCode::from(2));
        assert!(err.contains("65536") || err.contains("65,536"), "{err}");
        assert!(
            err.contains("even with the smallest summary and no duplicate or changed rows"),
            "{err}"
        );
        assert_eq!(stdout, "");
        assert_eq!(repo.read("out.md"), "keep me");
    }
}
