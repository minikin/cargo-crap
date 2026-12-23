//! Rust excerpts and question wording for the shared triage providers.

use crate::complexity::TestCode;
use crate::duplicates::compare::DuplicatePair;
use crate::duplicates::extract::{FunctionSpan, Location, function_spans_with};
use crate::duplicates::triage::cache::CacheKey;
use crate::duplicates::triage::provider::{Provider, QuestionSet};
use crate::duplicates::triage::verdict::Kind;
pub use cargo_crap_core::duplicates::triage::request::{WORTH_LEVELS, state};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

/// The version of the question set below. Bump it whenever anything changes
/// what the model is asked: a question's wording, options or levels, or how
/// the state's similarity score is computed. It is part of the cache key, so
/// a verdict never outlives the question that produced it.
pub const QUESTION_SET_VERSION: u32 = 1;

const KIND_INSTRUCTIONS: &str = "`function_a` and `function_b` are two Rust functions that a \
     structural clone detector flagged as similar; `structural_similarity` is its score from 0 \
     to 1. What kind of duplication is this?";

const WORTH_INSTRUCTIONS: &str = "How much would merging `function_a` and `function_b` into one shared function improve \
     this codebase?";

const DIVERGENCE_INSTRUCTIONS: &str = "If a bug were fixed in `function_a`, would the same fix \
     likely be needed in `function_b` and be missed there?";

/// The request body for `pair`, with both sides' source read back from disk.
///
/// # Errors
///
/// When either side's file cannot be read, or no longer holds the lines the
/// scan located the function on.
pub fn build(
    provider: &dyn Provider,
    pair: &DuplicatePair,
    model: &str,
) -> io::Result<Value> {
    let (source_a, source_b) = sources(pair)?;
    Ok(body(provider, pair, &source_a, &source_b, model))
}

/// Both sides' source, read back from disk: what the request carries and
/// what the cache key covers.
///
/// # Errors
///
/// When either side's file cannot be read, or no longer holds the lines the
/// scan located the function on.
pub fn sources(pair: &DuplicatePair) -> io::Result<(String, String)> {
    Ok((read_location(&pair.first)?, read_location(&pair.second)?))
}

/// Where each function in the triaged files sits, and which of them share a
/// line with another function in their file.
///
/// A side is sent as whole lines, so a function that shares a line carries
/// its neighbour's text, and two different functions can send the same
/// excerpt under the same name. Their pairs' keys also cover the names and
/// each function's columns within its excerpt.
#[derive(Debug, Default)]
pub struct SharedLines(BTreeMap<Location, Placement>);

#[derive(Debug, Clone, Copy)]
struct Placement {
    columns: [usize; 2],
    shared: bool,
}

impl SharedLines {
    /// The index of `spans`, which must hold every function extracted from
    /// each file, the ones below `min-nodes` included: a function too small
    /// to pair still puts its text in its neighbour's excerpt.
    ///
    /// Linear in the number of functions. Functions nest or follow one
    /// another, never cross, so two of them put text on each other's lines
    /// exactly when a first or last line of one is a first or last line of
    /// the other. A function nested strictly inside another touches neither
    /// of its boundary lines.
    #[must_use]
    pub fn new(spans: &[FunctionSpan]) -> Self {
        let mut boundaries: HashMap<(&Path, usize), usize> = HashMap::new();
        for span in spans {
            for line in boundary_lines(&span.location) {
                *boundaries.entry((&span.location.file, line)).or_default() += 1;
            }
        }
        let index = spans
            .iter()
            .map(|span| {
                let at = &span.location;
                let shared =
                    boundary_lines(at).any(|line| boundaries[&(at.file.as_path(), line)] > 1);
                let placement = Placement {
                    columns: [span.start_column, span.end_column],
                    shared,
                };
                (at.clone(), placement)
            })
            .collect();
        Self(index)
    }

    /// The index of every file `pairs` reference, parsed again from disk.
    ///
    /// # Errors
    ///
    /// When a file cannot be read or no longer parses.
    pub fn for_pairs(pairs: &[DuplicatePair]) -> io::Result<Self> {
        let files: BTreeSet<&Path> = pairs
            .iter()
            .flat_map(|pair| [pair.first.file.as_path(), pair.second.file.as_path()])
            .collect();
        let mut spans = Vec::new();
        for file in files {
            let source = std::fs::read_to_string(file)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?;
            let parsed = syn::parse_file(&source).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "{}: no longer parses ({e}); it changed after it was scanned",
                        file.display()
                    ),
                )
            })?;
            // Test code can be in a pair, and can share a line either way.
            spans.extend(function_spans_with(&parsed, file, TestCode::Include));
        }
        Ok(Self::new(&spans))
    }

    /// Whether the function at `at` shares a line with another function in
    /// its file. `false` for a function the index does not hold.
    #[must_use]
    pub fn contains(
        &self,
        at: &Location,
    ) -> bool {
        self.0.get(at).is_some_and(|p| p.shared)
    }

    /// The cache key identity for `pair`: empty when neither side shares a
    /// line, so the key stays the one cached before identities existed.
    fn identity(
        &self,
        pair: &DuplicatePair,
    ) -> io::Result<Vec<String>> {
        if !self.contains(&pair.first) && !self.contains(&pair.second) {
            return Ok(Vec::new());
        }
        let mut identity = Vec::with_capacity(4);
        for at in [&pair.first, &pair.second] {
            let placement = self.0.get(at).ok_or_else(|| changed(at))?;
            let [start, end] = placement.columns;
            identity.push(at.name.clone());
            identity.push(format!("{start}-{end}"));
        }
        Ok(identity)
    }
}

fn boundary_lines(at: &Location) -> impl Iterator<Item = usize> {
    std::iter::once(at.start_line).chain((at.end_line != at.start_line).then_some(at.end_line))
}

fn changed(at: &Location) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{}: no function {} on lines {}-{}; it changed after it was scanned",
            at.file.display(),
            at.name,
            at.start_line,
            at.end_line
        ),
    )
}

/// The cache key for `pair` sent with these sources.
///
/// # Errors
///
/// When a side shares its lines and `shared` does not hold the other side,
/// which for an index built from the pair's files means a file changed.
pub fn cache_key(
    provider: &dyn Provider,
    pair: &DuplicatePair,
    source_a: &str,
    source_b: &str,
    model: &str,
    shared: &SharedLines,
) -> io::Result<CacheKey> {
    let identity = shared.identity(pair)?;
    let identity: Vec<&str> = identity.iter().map(String::as_str).collect();
    Ok(CacheKey::with_identity(
        provider,
        source_a,
        source_b,
        &identity,
        model,
        QUESTION_SET_VERSION,
    ))
}

/// The request body `provider` sends: the pair's state, the model and the
/// three questions, in that provider's wire shape.
#[must_use]
pub fn body(
    provider: &dyn Provider,
    pair: &DuplicatePair,
    source_a: &str,
    source_b: &str,
    model: &str,
) -> Value {
    provider.encode(state(pair, source_a, source_b), model, &QUESTIONS)
}

/// Rust question text paired with core's wire IDs, choices and levels.
pub const QUESTIONS: QuestionSet = QuestionSet::new(
    KIND_INSTRUCTIONS,
    WORTH_INSTRUCTIONS,
    DIVERGENCE_INSTRUCTIONS,
    KIND_RUBRICS,
    "Yes: the two share logic a fix would have to change in both, and nothing \
                  about them — the same file, a shared name, a common caller — would lead \
                  someone fixing one to the other.",
    "No: a fix in one would not apply to the other, or anyone fixing one would \
                   plainly see the other needs it too.",
);

/// Rust descriptions in the wire order defined by `Kind::ALL`.
const KIND_RUBRICS: [&str; Kind::ALL.len()] = [
    "One routine written twice: the same steps on the same kinds of values, differing \
             only in the names of functions and variables. Either could replace the other as \
             it is, without adding a parameter.",
    "The similarity is only a shared Rust idiom or a run of similar calls, such as a \
             sequence of `writeln!` or builder calls; the two do different jobs and there is \
             nothing to consolidate.",
    "The shared shape is imposed from outside — a trait's method, a visitor, a macro or \
             a framework contract — so it cannot be shared away.",
    "The same routine except for something that genuinely differs between them — a \
             constant, a type, a field, or one step — so merging them needs a new parameter, \
             closure or generic.",
];

fn read_location(at: &Location) -> io::Result<String> {
    read_span(&at.file, at.start_line, at.end_line)
}

/// Lines `start_line..=end_line` (1-indexed, inclusive) of `file` and
/// nothing else, joined by `\n`. CRLF endings come back as `\n` on purpose:
/// a CRLF and an LF checkout of the same code send the same source, and so
/// share cached verdicts.
///
/// # Errors
///
/// When the file cannot be read, or the range is empty or not within it,
/// which for a range the scan produced means the file changed since.
pub fn read_span(
    file: &Path,
    start_line: usize,
    end_line: usize,
) -> io::Result<String> {
    let source = std::fs::read_to_string(file)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?;
    let lines: Vec<&str> = source.lines().collect();
    if start_line == 0 || start_line > end_line || end_line > lines.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{}: lines {start_line}-{end_line} are not in the file ({} lines); it changed \
                 after it was scanned",
                file.display(),
                lines.len()
            ),
        ));
    }
    Ok(lines[start_line - 1..end_line].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::duplicates::extract::{Location, function_spans};
    use crate::duplicates::triage::provider::typesafe::TypeSafe;
    use crate::duplicates::triage::verdict::{
        DIVERGENCE_QUESTION, KIND_QUESTION, Kind, WORTH_QUESTION,
    };
    use proptest::prelude::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    /// The questions as `TypeSafe` sends them: the encoding the version pin
    /// below was taken from.
    fn questions() -> Value {
        TypeSafe.encode(json!({}), "", &QUESTIONS)["questions"].clone()
    }

    #[test]
    fn question_ids_and_types_match_what_the_verdict_decodes() {
        let questions = questions();
        assert_eq!(questions[KIND_QUESTION]["type"], "choice");
        assert_eq!(questions[WORTH_QUESTION]["type"], "score");
        assert_eq!(questions[DIVERGENCE_QUESTION]["type"], "noul");
        assert_eq!(
            questions.as_object().expect("a map").len(),
            3,
            "exactly the three questions"
        );
        let offered: BTreeSet<&str> = questions[KIND_QUESTION]["criteria"]
            .as_object()
            .expect("option -> rubric")
            .keys()
            .map(String::as_str)
            .collect();
        let decodable: BTreeSet<&str> = Kind::ALL.iter().map(|k| k.wire_name()).collect();
        assert_eq!(
            offered, decodable,
            "every offered option decodes, and only those"
        );
    }

    #[test]
    fn every_kind_is_offered_with_its_own_rubric() {
        // The rubric is what the model reads to tell the kinds apart: four
        // options sharing one description, or none, would leave it guessing.
        let questions = questions();
        let rubrics: Vec<&str> = questions[KIND_QUESTION]["criteria"]
            .as_object()
            .expect("option -> rubric")
            .values()
            .map(|rubric| rubric.as_str().expect("a rubric sentence"))
            .collect();
        let distinct: BTreeSet<&str> = rubrics.iter().copied().collect();
        assert_eq!(
            distinct.len(),
            Kind::ALL.len(),
            "one rubric per kind: {rubrics:?}"
        );
        assert!(
            rubrics.iter().all(|r| r.split_whitespace().count() >= 8),
            "each rubric is a sentence: {rubrics:?}"
        );
    }

    fn write_lines(lines: &[String]) -> tempfile::NamedTempFile {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        for line in lines {
            writeln!(file, "{line}").expect("write");
        }
        file
    }

    #[test]
    fn a_span_is_read_back_from_disk() {
        let lines: Vec<String> = (1..=5).map(|n| format!("line {n}")).collect();
        let file = write_lines(&lines);
        assert_eq!(
            read_span(file.path(), 2, 3).expect("in range"),
            "line 2\nline 3"
        );
        assert_eq!(
            read_span(file.path(), 5, 5).expect("the last line"),
            "line 5"
        );
    }

    #[test]
    fn a_span_past_the_end_of_the_file_is_an_error() {
        // The file changed after the scan located the function.
        let file = write_lines(&["only".to_owned()]);
        let err = read_span(file.path(), 1, 2).expect_err("line 2 is gone");
        assert!(err.to_string().contains("changed"), "{err}");
        assert!(read_span(file.path(), 0, 1).is_err(), "lines are 1-indexed");
        assert!(read_span(file.path(), 2, 1).is_err(), "an empty range");
    }

    #[test]
    fn an_unreadable_file_is_an_error_naming_it() {
        let path = Path::new("/nonexistent/cargo-crap/triage.rs");
        let err = read_span(path, 1, 1).expect_err("no such file");
        assert!(
            err.to_string()
                .contains("/nonexistent/cargo-crap/triage.rs"),
            "{err}"
        );
    }

    #[test]
    fn crlf_line_endings_come_back_as_newlines() {
        // Normalised on purpose: a CRLF and an LF checkout of the same code
        // send the same source, and so share cached verdicts.
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().expect("temp file");
        file.write_all(b"fn a() {\r\n    1\r\n}\r\n")
            .expect("write");
        assert_eq!(
            read_span(file.path(), 1, 3).expect("in range"),
            "fn a() {\n    1\n}"
        );
    }

    /// FNV-1a over the bytes: stable across processes and toolchains.
    fn fnv1a(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    #[test]
    fn the_similarity_score_is_pinned_to_the_question_set_version() {
        // The score is sent as `structural_similarity` but is not part of the
        // cache key. If this fails, the fingerprinting changed what the model
        // is shown: bump QUESTION_SET_VERSION, then update the pinned score.
        use crate::duplicates::compare::find_pairs;
        use crate::duplicates::extract::functions_in_source;
        let source = "
            fn a(v: &[i32]) -> i32 { let mut t = 0; for x in v { if *x > 0 { t += x; } } t }
            fn b(v: &[i32]) -> i32 { let mut t = 0; for x in v { if *x > 0 { t += x; } else { t -= 1; } } t }
        ";
        let functions = functions_in_source(source, Path::new("pin.rs")).expect("parses");
        let pairs = find_pairs(&functions, 0.0);
        assert_eq!(pairs.len(), 1);
        assert_eq!(
            (QUESTION_SET_VERSION, pairs[0].score.to_string()),
            (1, "0.46875".to_owned()),
            "the similarity score changed; bump QUESTION_SET_VERSION"
        );
    }

    #[test]
    fn the_question_set_is_pinned_to_its_version() {
        // The version is part of the cache key. If this fails, the questions
        // changed: bump QUESTION_SET_VERSION, then update both values here.
        assert_eq!(
            (
                QUESTION_SET_VERSION,
                fnv1a(questions().to_string().as_bytes())
            ),
            (1, 0x2d2d_1a84_5c08_974a),
            "the question set changed; bump QUESTION_SET_VERSION"
        );
    }

    #[test]
    fn a_missing_file_is_an_error() {
        assert!(read_span(Path::new("/nonexistent/cargo-crap/triage.rs"), 1, 1).is_err());
    }

    #[test]
    fn a_pair_is_built_from_the_files_on_disk() {
        let a = write_lines(&["fn alpha() {".into(), "    1".into(), "}".into()]);
        let b = write_lines(&["// header".into(), "fn beta() { 2 }".into()]);
        let pair = DuplicatePair {
            first: Location {
                file: a.path().to_path_buf(),
                start_line: 1,
                end_line: 3,
                name: "alpha".into(),
            },
            second: Location {
                file: b.path().to_path_buf(),
                start_line: 2,
                end_line: 2,
                name: "beta".into(),
            },
            score: 0.9,
        };
        let body = build(&TypeSafe, &pair, "jev-latest").expect("both spans read");
        assert_eq!(
            body["state"]["function_a"]["source"],
            "fn alpha() {\n    1\n}"
        );
        assert_eq!(body["state"]["function_b"]["source"], "fn beta() { 2 }");
        assert_eq!(body["model"], "jev-latest");
    }

    fn key_file(
        pair: &DuplicatePair,
        shared: &SharedLines,
    ) -> String {
        let (a, b) = sources(pair).expect("both sides read");
        cache_key(&TypeSafe, pair, &a, &b, "jev-latest", shared)
            .expect("indexed")
            .file_name()
    }

    /// The key `pair` had before any identity: what an unshared pair keeps.
    fn plain_key_file(pair: &DuplicatePair) -> String {
        let (a, b) = sources(pair).expect("both sides read");
        CacheKey::new(&TypeSafe, &a, &b, "jev-latest", QUESTION_SET_VERSION).file_name()
    }

    fn located_in(
        spans: &[FunctionSpan],
        file: &tempfile::NamedTempFile,
        name: &str,
    ) -> Location {
        spans
            .iter()
            .map(|s| &s.location)
            .find(|at| at.name == name && at.file == file.path())
            .cloned()
            .expect("extracted")
    }

    fn pair_of(
        first: Location,
        second: Location,
    ) -> DuplicatePair {
        DuplicatePair {
            first,
            second,
            score: 1.0,
        }
    }

    /// Write each source to its file and return every function's span.
    fn extracted(files: &[(&tempfile::NamedTempFile, &str)]) -> Vec<FunctionSpan> {
        files
            .iter()
            .flat_map(|(file, source)| {
                std::fs::write(file.path(), source).expect("write");
                function_spans(&syn::parse_file(source).expect("parses"), file.path())
            })
            .collect()
    }

    fn marked(source: &str) -> Vec<String> {
        let file = write_lines(&[]);
        let spans = extracted(&[(&file, source)]);
        let shared = SharedLines::new(&spans);
        spans
            .iter()
            .filter(|s| shared.contains(&s.location))
            .map(|s| s.location.name.clone())
            .collect()
    }

    #[test]
    fn same_line_pairs_get_distinct_cache_keys() {
        // Pairs (a, b) and (x, y) send the same two whole lines, under
        // different names: one verdict must not answer both.
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[
            (&one, "fn a() -> u8 { 1 } fn x() -> u8 { 2 }\n"),
            (&two, "fn b() -> u8 { 1 } fn y() -> u8 { 2 }\n"),
        ]);
        let shared = SharedLines::new(&spans);
        let ab = pair_of(located_in(&spans, &one, "a"), located_in(&spans, &two, "b"));
        let xy = pair_of(located_in(&spans, &one, "x"), located_in(&spans, &two, "y"));
        assert_eq!(sources(&ab).expect("read"), sources(&xy).expect("read"));
        assert_ne!(key_file(&ab, &shared), key_file(&xy, &shared));
    }

    /// One line that holds a different active `run` depending on whether a
    /// string literal is open when it starts.
    const SWITCHED: &str = "\"; fn run() -> u8 { 1 } fn h() {} const U: &str = \"; \
                            fn run() -> u8 { 2 } fn h() {} const U: &str = \"";

    #[test]
    fn same_named_functions_sharing_identical_lines_get_distinct_cache_keys() {
        let (open, closed) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[
            (&open, &format!("const S: &str = \"\n{SWITCHED}\n;\n")),
            (&closed, &format!("const S: &str =\n{SWITCHED}\n\";\n")),
        ]);
        let shared = SharedLines::new(&spans);
        let first = located_in(&spans, &open, "run");
        let second = located_in(&spans, &closed, "run");
        let (same, other) = (
            pair_of(first.clone(), first.clone()),
            pair_of(second.clone(), second),
        );
        assert_eq!(
            sources(&same).expect("read"),
            sources(&other).expect("read")
        );
        assert_ne!(key_file(&same, &shared), key_file(&other, &shared));
    }

    #[test]
    fn a_pair_on_lines_of_its_own_keeps_its_key() {
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[(&one, "fn a() {}\n"), (&two, "fn b() {}\n")]);
        let shared = SharedLines::new(&spans);
        let pair = pair_of(located_in(&spans, &one, "a"), located_in(&spans, &two, "b"));
        assert_eq!(key_file(&pair, &shared), "fb0a17ca1473c168.json");
        assert_eq!(plain_key_file(&pair), "fb0a17ca1473c168.json");
    }

    #[test]
    fn either_side_sharing_a_line_with_a_tiny_neighbour_changes_the_key() {
        // `h` is far below any min-nodes floor, yet its text is in the
        // excerpt of whichever function it sits beside.
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[
            (&one, "fn a() -> u8 { 1 } fn h() {}\n"),
            (&two, "fn b() -> u8 { 1 }\n"),
        ]);
        let shared = SharedLines::new(&spans);
        let (a, b) = (located_in(&spans, &one, "a"), located_in(&spans, &two, "b"));
        for pair in [pair_of(a.clone(), b.clone()), pair_of(b, a)] {
            assert_ne!(key_file(&pair, &shared), plain_key_file(&pair), "{pair:?}");
        }
    }

    #[test]
    fn a_shared_side_missing_from_the_index_is_a_changed_file() {
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[(&one, "fn a() {} fn h() {}\n"), (&two, "fn b() {}\n")]);
        let shared = SharedLines::new(&spans);
        let mut gone = located_in(&spans, &two, "b");
        gone.name = "renamed".into();
        let pair = pair_of(located_in(&spans, &one, "a"), gone);
        let (a, b) = sources(&pair).expect("both sides read");
        let err = cache_key(&TypeSafe, &pair, &a, &b, "m", &shared).expect_err("unindexed");
        assert!(err.to_string().contains("renamed"), "{err}");
        assert!(err.to_string().contains("changed"), "{err}");
    }

    #[test]
    fn the_index_for_pairs_parses_each_referenced_file() {
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[(&one, "fn a() {} fn h() {}\n"), (&two, "fn b() {}\n")]);
        let pair = pair_of(located_in(&spans, &one, "a"), located_in(&spans, &two, "b"));
        let shared = SharedLines::for_pairs(std::slice::from_ref(&pair)).expect("parses");
        assert!(shared.contains(&pair.first));
        assert!(!shared.contains(&pair.second));
        assert_eq!(
            key_file(&pair, &shared),
            key_file(&pair, &SharedLines::new(&spans))
        );
        std::fs::write(two.path(), "fn b( {").expect("write");
        let err =
            SharedLines::for_pairs(std::slice::from_ref(&pair)).expect_err("no longer parses");
        assert!(err.to_string().contains("changed"), "{err}");
        let missing = pair_of(
            pair.first.clone(),
            Location {
                file: "/nonexistent/cargo-crap/triage.rs".into(),
                ..pair.second
            },
        );
        let err = SharedLines::for_pairs(&[missing]).expect_err("no such file");
        assert!(
            err.to_string()
                .contains("/nonexistent/cargo-crap/triage.rs"),
            "{err}"
        );
    }

    #[test]
    fn a_nested_fn_counts_only_when_it_shares_a_line() {
        assert_eq!(
            marked(
                "fn one() { fn inner_one() {} inner_one() }\n\
                 fn two() {\n    fn inner_two() {}\n    inner_two()\n}\n\
                 fn three() { fn inner_three() {}\n    inner_three()\n}\n\
                 fn four() {\n    fn inner_four() {} }\n"
            ),
            [
                "one",
                "inner_one",
                "three",
                "inner_three",
                "four",
                "inner_four"
            ]
        );
    }

    #[test]
    fn siblings_sharing_a_boundary_line_are_both_marked() {
        assert_eq!(
            marked("fn a() {\n    1;\n} fn b() {\n    2;\n}\nfn c() {\n    3;\n}\n"),
            ["a", "b"]
        );
    }

    #[test]
    fn functions_in_different_files_never_share_lines() {
        let (one, two) = (write_lines(&[]), write_lines(&[]));
        let spans = extracted(&[(&one, "fn a() {}\n"), (&two, "fn b() {}\n")]);
        let shared = SharedLines::new(&spans);
        assert!(spans.iter().all(|s| !shared.contains(&s.location)));
    }

    /// The pairwise definition the index must agree with: two functions
    /// share a line when their lines overlap and neither lies on lines
    /// strictly inside the other's.
    fn shares_with_any(
        at: &Location,
        all: &[FunctionSpan],
    ) -> bool {
        let strictly_inside = |inner: &Location, outer: &Location| {
            outer.start_line < inner.start_line && inner.end_line < outer.end_line
        };
        all.iter()
            .map(|s| &s.location)
            .filter(|b| *b != at)
            .any(|b| {
                at.start_line <= b.end_line
                    && b.start_line <= at.end_line
                    && !strictly_inside(at, b)
                    && !strictly_inside(b, at)
            })
    }

    /// Rust source with functions nested and in sequence, broken across
    /// lines wherever `breaks` says.
    fn generated(
        shape: &[(bool, bool)],
        breaks: &[bool],
    ) -> String {
        use std::fmt::Write;
        let mut cut = breaks.iter().cycle();
        let mut gap = || {
            if *cut.next().expect("cycled") {
                "\n"
            } else {
                " "
            }
        };
        let mut source = String::new();
        for (n, (nested, sibling)) in shape.iter().enumerate() {
            write!(source, "fn f{n}() {{{}", gap()).expect("writing to a String");
            if *nested {
                write!(source, "fn g{n}() {{{}1;{}}}{}", gap(), gap(), gap())
                    .expect("writing to a String");
            }
            write!(source, "}}{}", gap()).expect("writing to a String");
            if *sibling {
                write!(source, "fn s{n}() {{}}{}", gap()).expect("writing to a String");
            }
        }
        source
    }

    proptest! {
        /// The linear index marks exactly what the pairwise definition does.
        #[test]
        fn the_index_matches_the_pairwise_definition(
            shape in proptest::collection::vec((any::<bool>(), any::<bool>()), 1..6),
            breaks in proptest::collection::vec(any::<bool>(), 1..12),
        ) {
            let file = write_lines(&[]);
            let spans = extracted(&[(&file, &generated(&shape, &breaks))]);
            let shared = SharedLines::new(&spans);
            for span in &spans {
                prop_assert_eq!(
                    shared.contains(&span.location),
                    shares_with_any(&span.location, &spans),
                    "{:?}", span.location
                );
            }
        }

        /// The source sent for a side is exactly its lines: nothing before,
        /// nothing after, nothing in between changed.
        #[test]
        fn a_span_is_exactly_its_lines(
            lines in proptest::collection::vec("[^\r\n]{0,20}", 1..30),
            a in 0usize..30,
            b in 0usize..30,
        ) {
            let n = lines.len();
            let (start, end) = {
                let (x, y) = (a % n + 1, b % n + 1);
                if x <= y { (x, y) } else { (y, x) }
            };
            let file = write_lines(&lines);
            prop_assert_eq!(
                read_span(file.path(), start, end).expect("in range"),
                lines[start - 1..end].join("\n")
            );
        }
    }
}
