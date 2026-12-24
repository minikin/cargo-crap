//! Parse LCOV coverage reports into a per-file, per-line hit map.
//!
//! LCOV is the common output format for `cargo llvm-cov --lcov` and
//! `cargo tarpaulin --out Lcov`. A minimal record looks like:
//!
//! ```text
//! SF:src/foo.rs          ← source file
//! FN:42,foo::bar         ← function at line 42
//! FNDA:3,foo::bar        ← function hit count
//! DA:43,7                ← line 43 was executed 7 times
//! DA:44,0                ← line 44 was reachable but never executed
//! end_of_record
//! ```
//!
//! We only consume `SF`, `DA`, and `end_of_record`. Function-level records
//! (`FN`/`FNDA`) are tempting but unreliable: they tell us where a function
//! *starts* but not where it *ends*, so we can't compute coverage of the
//! function's body from them. Instead, we intersect the line-level `DA`
//! records with spans we already have from the AST.

use anyhow::{Context, Result};
use lcov::reader::Error as LcovReadError;
use lcov::record::ParseRecordError;
use lcov::{Reader, Record};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Inclusive range of instrumented-but-never-hit lines.
///
/// Endpoints are always lines that carry a `DA` record with 0 hits;
/// non-instrumented lines may sit *inside* a range (they don't break a
/// run) but never start or end one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

#[cfg(test)]
impl LineRange {
    pub(crate) fn list(pairs: &[(u32, u32)]) -> Vec<Self> {
        pairs
            .iter()
            .map(|&(start, end)| Self { start, end })
            .collect()
    }
}

/// Per-file coverage, indexed by line number.
///
/// Only lines that appear in a `DA` record are tracked — these are the
/// "executable" lines per LLVM's coverage mapping. Blank lines, comments,
/// and purely declarative lines (use statements, struct definitions) do
/// not appear here, and we treat them as "not applicable" rather than
/// "uncovered".
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileCoverage {
    /// Line number (1-indexed) → hit count.
    pub lines: BTreeMap<u32, u64>,
}

impl FileCoverage {
    /// Fold another file's line data into this one: union of lines,
    /// per-line saturating sum of hit counts (spec 26).
    ///
    /// This is the aggregation `lcov -a` performs, so multi-leg reports
    /// pre-merged by lcov and raw aliased reports converge to the same
    /// data.
    pub fn merge_from(
        &mut self,
        other: &FileCoverage,
    ) {
        for (&line, &hits) in &other.lines {
            let slot = self.lines.entry(line).or_insert(0);
            *slot = slot.saturating_add(hits);
        }
    }

    fn span_lines(
        &self,
        start: usize,
        end: usize,
    ) -> impl Iterator<Item = (&u32, &u64)> {
        let range = u32::try_from(start)
            .ok()
            .filter(|_| start <= end)
            .map(|s| s..=u32::try_from(end).unwrap_or(u32::MAX));
        range.into_iter().flat_map(|r| self.lines.range(r))
    }

    /// Percentage of instrumented lines in `[start..=end]` hit at least once.
    ///
    /// An `end` above `u32::MAX` is clamped to `u32::MAX`. Returns `None` if
    /// `start > end`, `start > u32::MAX`, or no LCOV `DA` records fall inside
    /// the span.
    #[must_use]
    pub fn coverage_in_span(
        &self,
        start: usize,
        end: usize,
    ) -> Option<f64> {
        let mut total = 0_usize;
        let mut covered = 0;
        for (_, &hits) in self.span_lines(start, end) {
            total += 1;
            covered += usize::from(hits > 0);
        }
        (total > 0).then_some((covered as f64 / total as f64) * 100.0)
    }

    /// Maximal runs of uncovered instrumented lines in `[start..=end]`.
    ///
    /// Only a *covered* instrumented line (hits > 0) closes a run, so
    /// non-instrumented gaps are coalesced over. A range's `end` is the
    /// last unhit line seen, so ranges never extend onto non-instrumented
    /// padding. An `end` above `u32::MAX` is clamped to `u32::MAX`, while
    /// `start > end`, `start > u32::MAX`, and spans with no LCOV `DA` records
    /// yield an empty vector.
    #[must_use]
    pub fn uncovered_ranges_in_span(
        &self,
        start: usize,
        end: usize,
    ) -> Vec<LineRange> {
        let mut ranges = Vec::new();
        let mut open: Option<LineRange> = None;
        for (&line, &hits) in self.span_lines(start, end) {
            if hits == 0 {
                match open.as_mut() {
                    Some(range) => range.end = line,
                    None => {
                        open = Some(LineRange {
                            start: line,
                            end: line,
                        });
                    },
                }
            } else if let Some(range) = open.take() {
                ranges.push(range);
            }
        }
        ranges.extend(open);
        ranges
    }
}

/// Parse an LCOV file into a map keyed by the source paths it declares.
///
/// **Path normalization is deliberately NOT done here.** Paths in LCOV may
/// be absolute, relative to the CWD at the time coverage was generated, or
/// relative to the workspace root. The caller is responsible for matching
/// them against the analyzed source paths. A line outside a source record is ignored.
pub fn parse_lcov(path: &Path) -> Result<HashMap<PathBuf, FileCoverage>> {
    parse_lcov_with(path, Strictness::Lenient)
}

/// How the reader handles line data outside an open source record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strictness {
    /// Ignore stray line data.
    Lenient,
    /// Return an error naming the input file and stray record.
    Strict,
}

/// Read an LCOV file with the requested treatment of stray line data.
///
/// # Errors
///
/// Returns an error if the file cannot be read, a known record is malformed,
/// or strict reading encounters line data outside a source record.
pub fn parse_lcov_with(
    path: &Path,
    strictness: Strictness,
) -> Result<HashMap<PathBuf, FileCoverage>> {
    let reader =
        Reader::open_file(path).with_context(|| format!("opening LCOV file {}", path.display()))?;

    let mut files: HashMap<PathBuf, FileCoverage> = HashMap::new();
    let mut current_file: Option<&mut FileCoverage> = None;

    for record in reader {
        let record = match record {
            Ok(r) => r,
            // cargo-llvm-cov (and future LCOV versions) may emit record types
            // the lcov crate doesn't know about. Skip them — we only care about
            // SF, DA, and end_of_record anyway.
            Err(LcovReadError::ParseRecord(_, ParseRecordError::UnknownRecord)) => continue,
            Err(e) => {
                return Err(
                    anyhow::Error::new(e).context(format!("parsing record in {}", path.display()))
                );
            },
        };
        match record {
            Record::SourceFile { path: sf_path } => {
                current_file = Some(files.entry(sf_path).or_default());
            },
            Record::LineData { line, count, .. } => {
                if let Some(file) = current_file.as_deref_mut() {
                    // LCOV can repeat a line across branches or SF blocks, saturating at u64::MAX.
                    let slot = file.lines.entry(line).or_insert(0);
                    *slot = slot.saturating_add(count);
                } else if strictness == Strictness::Strict {
                    anyhow::bail!("{}: DA:{line} outside a source record", path.display());
                }
            },
            Record::EndOfRecord => current_file = None,
            _ => {},
        }
    }

    Ok(files)
}

/// Counts follow binary64 addition in physical record order.
#[derive(Debug, Clone, PartialEq)]
pub struct StrictLcovFile {
    pub key: String,
    pub lines: BTreeMap<u64, f64>,
}

#[derive(Default)]
struct StrictReader<'a> {
    files: Vec<StrictLcovFile>,
    indices: HashMap<&'a str, usize>,
    current: Option<usize>,
}

impl<'a> StrictReader<'a> {
    fn record(
        &mut self,
        record: &'a str,
    ) -> Result<(), &'static str> {
        if let Some(key) = record.strip_prefix("SF:") {
            if key.is_empty() {
                return Err("missing SF path");
            }
            let index = self.indices.entry(key).or_insert_with(|| {
                let i = self.files.len();
                self.files.push(StrictLcovFile {
                    key: key.to_owned(),
                    lines: BTreeMap::new(),
                });
                i
            });
            self.current = Some(*index);
        } else if record == "end_of_record" {
            self.current = None;
        } else if let Some(data) = record.strip_prefix("DA:") {
            let i = self.current.ok_or("DA outside an SF record")?;
            add_strict_line(&mut self.files[i].lines, data)?;
        }
        Ok(())
    }
}

fn decimal(field: &str) -> bool {
    !field.is_empty() && field.bytes().all(|b| b.is_ascii_digit())
}

fn add_strict_line(
    lines: &mut BTreeMap<u64, f64>,
    data: &str,
) -> Result<(), &'static str> {
    let mut fields = data.split(',');
    let line = fields
        .next()
        .filter(|s| decimal(s))
        .ok_or("invalid DA record")?;
    let hits = fields
        .next()
        .filter(|s| decimal(s))
        .ok_or("invalid DA record")?;
    if fields.next() == Some("") || fields.next().is_some() {
        return Err("invalid DA record");
    }
    let line = line
        .parse::<u64>()
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or("invalid DA number")?;
    let count = lines.entry(line).or_default();
    *count += hits.parse::<f64>().map_err(|_| "invalid DA number")?;
    if !count.is_finite() {
        return Err("invalid DA number");
    }
    Ok(())
}

/// The caller removes the initial BOM and decodes lossy UTF-8 before parsing records.
///
/// # Errors
/// An invalid SF or DA names the report and the one-based physical line.
pub fn read_strict_lcov(
    text: &str,
    label: &Path,
) -> Result<Vec<StrictLcovFile>> {
    let mut reader = StrictReader::default();
    for (i, line) in text.split('\n').enumerate() {
        reader
            .record(line.strip_suffix('\r').unwrap_or(line))
            .map_err(|reason| anyhow::anyhow!("{}: line {}: {reason}", label.display(), i + 1))?;
    }
    Ok(reader.files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;

    fn read_strict(text: &str) -> Result<Vec<StrictLcovFile>> {
        read_strict_lcov(text, Path::new("reports/cov.info"))
    }

    #[test]
    fn strict_files_keep_first_sf_order_and_resume_previous_counts() {
        let text = "TN:suite\r\nSF:./a.ts\r\nDA:4,0\r\nDA:4,2,checksum\r\nFN:not,a,record\r\nSF:b.ts\r\nDA:4,7\r\nend_of_record\r\nSF:./a.ts\r\nDA:4,3\r\nSF:a.ts\r";
        let actual = read_strict(text).unwrap();
        assert_eq!(
            actual.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            ["./a.ts", "b.ts", "a.ts"]
        );
        assert_eq!(actual[0].lines, BTreeMap::from([(4, 5.0)]));
        assert_eq!(actual[1].lines, BTreeMap::from([(4, 7.0)]));
        assert_eq!(actual[2].lines, BTreeMap::new());
        assert_eq!(read_strict(&format!("{text}\n")).unwrap(), actual);
        let names = ["src/a\u{feff}b.ts", r"\\ci\share\a.ts", "trailing.ts "];
        let report = format!("SF:{}\n", names.join("\nSF:"));
        let files = read_strict(&report).unwrap();
        assert_eq!(
            files.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
            names
        );
        let one_cr = read_strict("SF:a.ts\r\r\nend_of_record \nDA:1,1").unwrap();
        assert_eq!(one_cr[0].key, "a.ts\r");
        assert_eq!(one_cr[0].lines[&1], 1.0);
    }

    #[test]
    fn strict_record_errors_include_the_path_physical_line_and_first_failed_check() {
        for (text, expected) in [
            ("TN:x\nDA:8,1\nSF:a.ts", "2: DA outside an SF record"),
            ("TN:x\nDA:malformed\nSF:a.ts", "2: DA outside an SF record"),
            (
                "SF:a.ts\nend_of_record\nDA:8,1",
                "3: DA outside an SF record",
            ),
            ("SF:a.ts\nSF:", "2: missing SF path"),
            ("SF:a.ts\nDA:0,1", "2: invalid DA number"),
            ("SF:a.ts\nDA:9007199254740992,1", "2: invalid DA number"),
            (
                "SF:a.ts\nDA:9999999999999999999999,1",
                "2: invalid DA number",
            ),
        ] {
            assert_eq!(
                read_strict(text).unwrap_err().to_string(),
                format!("reports/cov.info: line {expected}")
            );
        }
        for data in [
            "",
            "3",
            ",",
            ",2",
            "1,",
            "+1,+2",
            "1,-1",
            "1,1.5",
            "1,1,",
            "0,1,checksum,extra",
            "1a,3",
            "1,3a",
            " 1,1",
            "1, 1",
            "\u{661},1",
            "1,\u{661}",
        ] {
            let text = format!("\nSF:a.ts\nDA:{data}");
            assert_eq!(
                read_strict(&text).unwrap_err().to_string(),
                "reports/cov.info: line 3: invalid DA record",
                "{data:?}"
            );
        }
    }

    #[test]
    fn strict_numbers_round_each_decimal_and_each_addition_as_binary64() {
        let report = "SF:a\nDA:4294967296,1\nDA:9007199254740991,0\nDA:1,18446744073709551616\nDA:2,9007199254740993\nDA:2,1\nDA:2,1\nDA:3,9007199254740995\nDA:00004,00013";
        assert_eq!(
            read_strict(report).unwrap()[0].lines,
            BTreeMap::from([
                (4_294_967_296, 1.0),
                (9_007_199_254_740_991, 0.0),
                (1, 2_f64.powi(64)),
                (2, 9_007_199_254_740_992.0),
                (3, 9_007_199_254_740_996.0),
                (4, 13.0)
            ])
        );
        let huge = format!("1{}", "0".repeat(308));
        for (report, line) in [
            (format!("SF:a\nDA:2,{huge}\nDA:2,{huge}"), 3),
            (format!("SF:a\nDA:1,{huge}0"), 2),
        ] {
            assert_eq!(
                read_strict(&report).unwrap_err().to_string(),
                format!("reports/cov.info: line {line}: invalid DA number")
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn permuting_complete_strict_records_preserves_line_sums(
            records in proptest::collection::vec((
                0..5_u8, 1..8_u64, 0..50_u16, proptest::num::u32::ANY,
                proptest::bool::ANY, proptest::bool::ANY
            ), 0..32)
        ) {
            use std::fmt::Write as _;
            use std::collections::HashSet;
            let key = |id, dotted| if dotted { format!("./{id}.ts") } else { format!("{id}.ts") };
            let mut expected = BTreeMap::<String, BTreeMap<u64, f64>>::new();
            for &(file, line, hits, _, dotted, _) in &records {
                *expected.entry(key(file, dotted)).or_default().entry(line).or_default() += f64::from(hits);
            }
            let mut reordered = records.clone();
            reordered.sort_by_key(|r| r.3);
            for items in [records, reordered] {
                let mut text = String::new();
                let mut order = Vec::new();
                for (file, line, hits, _, dotted, closed) in items {
                    let name = key(file, dotted);
                    writeln!(text, "SF:{name}\nDA:{line},{hits}").unwrap();
                    if closed { text.push_str("end_of_record\n"); }
                    if !order.contains(&name) { order.push(name); }
                }
                let files = read_strict(&text).unwrap();
                proptest::prop_assert_eq!(files.len(), expected.len());
                let names: Vec<_> = files.iter().map(|f| &f.key).collect();
                proptest::prop_assert_eq!(names.iter().collect::<HashSet<_>>().len(), files.len());
                proptest::prop_assert_eq!(names, order.iter().collect::<Vec<_>>());
                let sums: BTreeMap<_, _> = files.into_iter().map(|f| (f.key, f.lines)).collect();
                proptest::prop_assert_eq!(&sums, &expected);
            }
        }
    }

    #[test]
    fn unknown_lcov_records_are_skipped_not_fatal() {
        let f = write_lcov(
            "VER:2\nTN:\nSF:src/foo.rs\nDA:10,3\nUNKNOWN_RECORD:whatever\nend_of_record\n",
        );
        let result = parse_lcov(f.path()).expect("unknown records must not be fatal");
        let cov = result
            .get(Path::new("src/foo.rs"))
            .expect("src/foo.rs in result");
        assert_eq!(cov.lines[&10], 3);
    }

    fn write_lcov(content: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        f.write_all(content.as_bytes()).expect("write");
        f
    }

    #[test]
    fn lenient_lcov_reading_drops_a_stray_da_record() {
        let f = write_lcov(
            "SF:src/a.rs\nDA:1,1\nend_of_record\nDA:99,99\nSF:src/b.rs\nDA:2,4\nend_of_record\n",
        );
        let files = parse_lcov(f.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[Path::new("src/a.rs")].lines, BTreeMap::from([(1, 1)]));
        assert_eq!(files[Path::new("src/b.rs")].lines, BTreeMap::from([(2, 4)]));
    }

    fn strict_error(
        text: &str,
        record: &str,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cov.info");
        std::fs::write(&path, text).unwrap();
        let error = parse_lcov_with(&path, Strictness::Strict)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("cov.info") && error.contains(record),
            "{error}"
        );
    }

    #[test]
    fn strict_lcov_reading_rejects_a_da_after_end_of_record() {
        strict_error("SF:src/a.rs\nDA:1,1\nend_of_record\nDA:99,99\n", "DA:99");
    }

    #[test]
    fn strict_lcov_reading_rejects_a_da_before_the_first_sf() {
        strict_error("TN:\nDA:3,1\nSF:src/a.rs\nend_of_record\n", "DA:3");
    }

    #[test]
    fn both_strictness_modes_reject_a_malformed_da_count() {
        let path = Path::new("src/coverage/p_bad_known.info");
        assert!(path.is_file());
        for mode in [Strictness::Strict, Strictness::Lenient] {
            let error = parse_lcov_with(path, mode).unwrap_err().to_string();
            assert!(
                error.contains("parsing record") && error.contains("p_bad_known.info"),
                "{error}"
            );
        }
    }

    proptest::proptest! {
        #[test]
        fn strict_and_lenient_reading_agree_on_well_formed_lcov(
            records in proptest::collection::vec(
                (proptest::bool::ANY, 0u8..4, proptest::collection::vec(
                    (proptest::prop_oneof![1..=4u32, 1..=u32::MAX], 0..=u32::MAX), 0..8)),
                0..7)
        ) {
            use std::fmt::Write as _;
            let mut text = String::new();
            let mut expected: HashMap<PathBuf, FileCoverage> = HashMap::new();
            for (named, id, hits) in records {
                if named { writeln!(text, "TN:run-{id}").unwrap(); }
                let file = format!("src/{id}.rs");
                writeln!(text, "SF:{file}").unwrap();
                let lines = &mut expected.entry(file.into()).or_default().lines;
                for (line, count) in hits {
                    writeln!(text, "DA:{line},{count}").unwrap();
                    *lines.entry(line).or_default() += u64::from(count);
                }
                text.push_str("end_of_record\n");
            }
            let f = write_lcov(&text);
            for mode in [Strictness::Strict, Strictness::Lenient] {
                proptest::prop_assert_eq!(&parse_lcov_with(f.path(), mode).unwrap(), &expected);
            }
        }
    }

    #[test]
    fn parse_lcov_reads_correct_file_and_hit_counts() {
        // Kills: replace parse_lcov with dummy Ok(...), delete LineData arm, += with *=
        let f = write_lcov("TN:\nSF:src/foo.rs\nDA:10,3\nDA:11,0\nend_of_record\n");
        let result = parse_lcov(f.path()).expect("parse_lcov");

        let cov = result
            .get(Path::new("src/foo.rs"))
            .expect("src/foo.rs must be in result");
        assert_eq!(cov.lines[&10], 3, "line 10 should have 3 hits");
        assert_eq!(cov.lines[&11], 0, "line 11 should have 0 hits");
    }

    #[test]
    fn parse_lcov_accumulates_duplicate_line_entries() {
        // LCOV can repeat a DA line for different branches on the same line.
        // Hits must be summed, not overwritten. Kills: += with *=.
        let f = write_lcov("TN:\nSF:src/foo.rs\nDA:10,2\nDA:10,3\nend_of_record\n");
        let result = parse_lcov(f.path()).expect("parse_lcov");
        assert_eq!(
            result[Path::new("src/foo.rs")].lines[&10],
            5,
            "duplicate DA entries must be summed"
        );
    }

    #[test]
    fn parse_lcov_saturates_duplicate_line_hits_instead_of_overflowing() {
        let f = write_lcov(&format!(
            "TN:\nSF:src/foo.rs\nDA:10,{max}\nDA:10,1\nend_of_record\nSF:src/foo.rs\nDA:10,5\nend_of_record\n",
            max = u64::MAX
        ));
        for mode in [Strictness::Strict, Strictness::Lenient] {
            let result = parse_lcov_with(f.path(), mode).expect("parse_lcov_with");
            assert_eq!(result[Path::new("src/foo.rs")].lines[&10], u64::MAX);
        }
    }

    #[test]
    fn parse_lcov_isolates_multiple_source_files() {
        // Kills: delete EndOfRecord arm (if current_file leaks, lines can bleed).
        // Lines from src/a.rs must never appear under src/b.rs.
        let f = write_lcov(
            "TN:\nSF:src/a.rs\nDA:1,1\nend_of_record\nSF:src/b.rs\nDA:2,4\nend_of_record\n",
        );
        let result = parse_lcov(f.path()).expect("parse_lcov");

        let a = result.get(Path::new("src/a.rs")).expect("a.rs in result");
        let b = result.get(Path::new("src/b.rs")).expect("b.rs in result");

        assert_eq!(a.lines[&1], 1);
        assert_eq!(b.lines[&2], 4);
        assert!(
            !b.lines.contains_key(&1),
            "line 1 from a.rs must not bleed into b.rs"
        );
        assert!(
            !a.lines.contains_key(&2),
            "line 2 from b.rs must not bleed into a.rs"
        );
    }

    #[test]
    fn stray_da_after_end_of_record_is_not_attributed_to_previous_file() {
        // Kills: delete match arm Record::EndOfRecord in parse_lcov.
        // If EndOfRecord does not clear current_file, a stray DA line between
        // records would be attributed to the previous file.
        let f = write_lcov(concat!(
            "TN:\n",
            "SF:src/a.rs\n",
            "DA:1,1\n",
            "end_of_record\n",
            "DA:99,99\n",
            "SF:src/b.rs\n",
            "DA:2,4\n",
            "end_of_record\n",
        ));
        let result = parse_lcov(f.path()).expect("parse_lcov");

        let a = result.get(Path::new("src/a.rs")).expect("a.rs in result");
        assert!(
            !a.lines.contains_key(&99),
            "stray DA:99,99 must not bleed into src/a.rs (EndOfRecord not resetting current_file)"
        );
    }

    fn fc_from(lines: &[(u32, u64)]) -> FileCoverage {
        FileCoverage {
            lines: lines.iter().copied().collect(),
        }
    }

    #[test]
    fn merge_from_unions_lines_and_sums_hits() {
        // Spec 26: same aggregation as `lcov -a` — union of line keys,
        // per-line sum of hit counts (kills swapping + for * or dropping
        // the overlapping-line case).
        let mut a = fc_from(&[(1, 2), (3, 0)]);
        let b = fc_from(&[(1, 3), (2, 1)]);
        a.merge_from(&b);
        assert_eq!(a.lines.get(&1), Some(&5), "overlapping line sums: 2 + 3");
        assert_eq!(a.lines.get(&2), Some(&1), "other-side-only line is added");
        assert_eq!(a.lines.get(&3), Some(&0), "self-only line is kept");
    }

    #[test]
    fn merge_from_saturates_instead_of_overflowing() {
        let mut a = fc_from(&[(1, u64::MAX)]);
        a.merge_from(&fc_from(&[(1, 1)]));
        assert_eq!(a.lines.get(&1), Some(&u64::MAX));
    }

    #[test]
    fn empty_span_yields_no_coverage() {
        let fc = fc_from(&[(9, 1), (21, 0)]);
        assert_eq!(fc.coverage_in_span(10, 20), None);
    }

    #[test]
    fn all_executable_lines_hit_is_100_percent() {
        let fc = fc_from(&[(10, 3), (11, 3), (12, 1)]);
        assert_eq!(fc.coverage_in_span(10, 12), Some(100.0));
    }

    #[test]
    fn half_hit_is_50_percent() {
        let fc = fc_from(&[(10, 5), (11, 0), (12, 1), (13, 0)]);
        assert_eq!(fc.coverage_in_span(10, 13), Some(50.0));
    }

    #[test]
    fn no_executable_lines_hit_is_zero_percent() {
        let fc = fc_from(&[(10, 0), (12, 0)]);
        assert_eq!(fc.coverage_in_span(10, 12), Some(0.0));
    }

    #[test]
    fn span_is_inclusive_on_both_ends() {
        let fc = fc_from(&[(9, 0), (10, 1), (20, 0), (21, 0)]);
        assert_eq!(fc.coverage_in_span(10, 20), Some(50.0));
        assert_eq!(fc.coverage_in_span(10, 10), Some(100.0));
    }

    #[test]
    fn reversed_span_is_empty() {
        let fc = fc_from(&[(15, 0)]);
        assert_eq!(fc.coverage_in_span(20, 10), None);
        assert_eq!(fc.uncovered_ranges_in_span(20, 10), []);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn oversized_span_bounds_clamp_instead_of_wrapping() {
        let fc = fc_from(&[(1, 0), (u32::MAX, 0)]);
        let past_max = u32::MAX as usize + 2;
        assert_eq!(fc.coverage_in_span(past_max, past_max + 3), None);
        assert_eq!(fc.uncovered_ranges_in_span(past_max, past_max + 3), []);
        assert_eq!(fc.coverage_in_span(u32::MAX as usize, past_max), Some(0.0));
        assert_eq!(
            fc.uncovered_ranges_in_span(u32::MAX as usize, past_max),
            LineRange::list(&[(u32::MAX, u32::MAX)])
        );
    }

    #[test]
    fn uncovered_runs_split_only_on_covered_lines() {
        let fc = fc_from(&[(10, 3), (12, 0), (13, 0), (14, 0), (16, 2), (18, 0)]);
        assert_eq!(
            fc.uncovered_ranges_in_span(10, 20),
            LineRange::list(&[(12, 14), (18, 18)])
        );
    }

    #[test]
    fn non_instrumented_gaps_do_not_split_a_range() {
        // Spec 28: lines 13–14 and 16–17 carry no DA records — the run
        // coalesces across them into 12–18, and endpoints stay on
        // instrumented lines.
        let fc = fc_from(&[(12, 0), (15, 0), (18, 0)]);
        assert_eq!(
            fc.uncovered_ranges_in_span(10, 20),
            LineRange::list(&[(12, 18)])
        );
    }

    #[test]
    fn fully_covered_span_has_no_ranges() {
        let fc = fc_from(&[(10, 1), (11, 2)]);
        assert_eq!(fc.uncovered_ranges_in_span(10, 20), []);
    }

    #[test]
    fn span_with_no_instrumented_lines_has_no_ranges() {
        let fc = fc_from(&[(5, 0), (25, 0)]);
        assert_eq!(fc.uncovered_ranges_in_span(10, 20), []);
    }

    #[test]
    fn uncovered_lines_outside_the_span_never_contribute() {
        let fc = fc_from(&[(12, 0), (25, 0)]);
        assert_eq!(
            fc.uncovered_ranges_in_span(10, 20),
            LineRange::list(&[(12, 12)])
        );
    }

    #[test]
    fn trailing_open_run_is_closed_at_its_last_unhit_line() {
        // A run still open at the end of the span must be emitted, ending
        // on the last unhit line — not on the span bound.
        let fc = fc_from(&[(10, 1), (11, 0), (12, 0)]);
        assert_eq!(
            fc.uncovered_ranges_in_span(10, 20),
            LineRange::list(&[(11, 12)])
        );
    }
}
