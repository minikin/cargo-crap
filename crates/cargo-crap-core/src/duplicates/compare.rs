//! Jaccard similarity over fingerprint sets, and the pairs it qualifies.

use super::model::{FunctionPrint, Location};

/// One candidate duplicate: two functions and how alike their shapes are.
///
/// Carries locations, not fingerprints: the sets have already done their work
/// by the time a pair exists, and copying them into every reported pair would
/// duplicate the whole index across the results.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicatePair {
    /// The side that sorts first by location.
    pub first: Location,
    /// The side that sorts second.
    pub second: Location,
    /// Jaccard similarity of the two fingerprint sets, in `[0.0, 1.0]`.
    pub score: f64,
}

/// Sort pairs into the one order the tool ever prints them in.
///
/// Score descending puts the strongest candidates first; everything after
/// that is location, so two runs over the same input agree even when the
/// filesystem hands the files over in a different order.
pub fn sort_pairs(pairs: &mut [DuplicatePair]) {
    // Both sides, in the order they print: the tie-break that keeps two runs
    // over the same input agreeing.
    pairs.sort_by(|a, b| {
        strongest_first(
            (a.score, (&a.first, &a.second)),
            (b.score, (&b.first, &b.second)),
        )
    });
}

/// The one order the tool lists duplicates in, pairs and groups alike:
/// score descending, then by `key` (their locations).
///
/// `total_cmp`, not `partial_cmp`: a NaN score would silently make the
/// ordering non-transitive, and `sort_by` on an inconsistent comparator is
/// allowed to panic.
pub fn strongest_first<K: Ord>(
    (a_score, a_key): (f64, K),
    (b_score, b_key): (f64, K),
) -> std::cmp::Ordering {
    b_score.total_cmp(&a_score).then_with(|| a_key.cmp(&b_key))
}

/// Jaccard similarity: shared fingerprints over all fingerprints seen.
///
/// Two empty sets are defined as identical (1.0) rather than undefined: a
/// function with no fingerprints has no shape to disagree about, and `0/0`
/// is not an answer a report can print.
#[must_use]
pub fn jaccard(
    a: &FunctionPrint,
    b: &FunctionPrint,
) -> f64 {
    #[cfg(test)]
    JACCARD_CALLS.with(|calls| calls.set(calls.get() + 1));
    let intersection = a.prints.intersection(&b.prints).count();
    // |A ∪ B| = |A| + |B| − |A ∩ B|, which avoids materializing the union.
    let union = a.prints.len() + b.prints.len() - intersection;
    ratio(intersection, union)
}

// Per thread, because tests run in parallel and each counts only its own calls.
#[cfg(test)]
thread_local! {
    static JACCARD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `num / den` for set sizes, with `0 / 0` read as 1.0: the only way the
/// denominator is zero is two empty sets, which are identical.
fn ratio(
    num: usize,
    den: usize,
) -> f64 {
    if den == 0 {
        return 1.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "set sizes are node counts; f64 is exact far beyond any real function"
    )]
    {
        num as f64 / den as f64
    }
}

/// The highest score two functions of these sizes can reach: the smaller
/// set wholly inside the larger, so `|A ∩ B| = min` and `|A ∪ B| = max`.
///
/// Skipping a pair whose ceiling is below the threshold never drops a pair
/// [`jaccard`] would keep: its numerator is at most `min` and its denominator
/// at least `max`, and correctly rounded division is monotone in both, so the
/// rounded score cannot exceed the rounded ceiling. A subset pair scores the
/// ceiling exactly, which is why the skip must be a strict `<`.
fn score_ceiling(
    a_len: usize,
    b_len: usize,
) -> f64 {
    ratio(a_len.min(b_len), a_len.max(b_len))
}

/// Every unordered pair scoring at or above `threshold`.
///
/// Each unordered pair is visited once, by construction: the inner loop
/// starts after the outer index, so a pair can neither repeat nor appear
/// swapped, and a function is never compared with itself.
#[must_use]
pub fn find_pairs(
    functions: &[FunctionPrint],
    threshold: f64,
) -> Vec<DuplicatePair> {
    let mut pairs = Vec::new();
    for (i, a) in functions.iter().enumerate() {
        for b in functions.iter().skip(i + 1) {
            if let Some(score) = qualifying_score(a, b, threshold) {
                pairs.push(ordered_pair(a, b, score));
            }
        }
    }
    pairs
}

/// The pair's score when it is at or above `threshold`, intersecting the
/// sets only when their sizes leave that possible.
fn qualifying_score(
    a: &FunctionPrint,
    b: &FunctionPrint,
    threshold: f64,
) -> Option<f64> {
    if score_ceiling(a.prints.len(), b.prints.len()) < threshold {
        return None;
    }
    let score = jaccard(a, b);
    (score >= threshold).then_some(score)
}

/// Put the two sides in location order before they are reported, so a pair
/// has one spelling rather than two.
fn ordered_pair(
    a: &FunctionPrint,
    b: &FunctionPrint,
    score: f64,
) -> DuplicatePair {
    let (first, second) = if a.location <= b.location {
        (a, b)
    } else {
        (b, a)
    };
    DuplicatePair {
        first: first.location.clone(),
        second: second.location.clone(),
        score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::duplicates::model::Fingerprint;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    fn function(
        name: &str,
        ids: &[u64],
    ) -> FunctionPrint {
        FunctionPrint {
            location: Location {
                file: "a.rs".into(),
                start_line: 1,
                end_line: 1,
                name: name.into(),
            },
            node_count: ids.len(),
            prints: ids.iter().copied().map(Fingerprint).collect(),
        }
    }

    fn print_of(
        index: usize,
        prints: &BTreeSet<u64>,
    ) -> FunctionPrint {
        let ids: Vec<u64> = prints.iter().copied().collect();
        function(&index.to_string(), &ids)
    }

    fn jaccard_calls() -> usize {
        JACCARD_CALLS.with(std::cell::Cell::get)
    }

    /// Reference loop with no ceiling: the bounded loop must agree with it.
    fn unbounded_pairs(
        functions: &[FunctionPrint],
        threshold: f64,
    ) -> Vec<DuplicatePair> {
        let mut pairs = Vec::new();
        for (i, a) in functions.iter().enumerate() {
            for b in functions.iter().skip(i + 1) {
                let score = jaccard(a, b);
                if score >= threshold {
                    pairs.push(ordered_pair(a, b, score));
                }
            }
        }
        pairs
    }

    #[test]
    fn the_ceiling_is_the_size_ratio() {
        assert!((score_ceiling(1, 4) - 0.25).abs() < f64::EPSILON);
        assert!((score_ceiling(4, 1) - 0.25).abs() < f64::EPSILON);
        assert!((score_ceiling(0, 0) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_pair_too_unequal_in_size_is_never_intersected() {
        let large: Vec<u64> = (1..100).collect();
        let f = [function("a", &[1]), function("b", &large)];
        let before = jaccard_calls();
        assert!(find_pairs(&f, 0.82).is_empty(), "1/99 cannot reach 0.82");
        assert_eq!(jaccard_calls() - before, 0, "the ceiling skipped the pair");
    }

    #[test]
    fn a_pair_that_could_qualify_is_intersected_once() {
        let f = [function("a", &[1, 2]), function("b", &[2, 3])];
        let before = jaccard_calls();
        assert!(find_pairs(&f, 0.82).is_empty(), "1/3 is below 0.82");
        assert_eq!(
            jaccard_calls() - before,
            1,
            "equal sizes reach the intersection"
        );
    }

    #[test]
    fn thresholds_outside_the_unit_interval_behave_as_before() {
        let f = [function("a", &[1]), function("b", &[1])];
        assert!(find_pairs(&f, f64::NAN).is_empty(), "nothing meets NaN");
        assert!(find_pairs(&f, 1.01).is_empty(), "nothing scores above 1");
        assert_eq!(find_pairs(&f, -1.0).len(), 1, "everything meets -1");
    }

    #[test]
    fn two_empty_sets_keep_their_perfect_score() {
        let f = [function("a", &[]), function("b", &[])];
        let pairs = find_pairs(&f, 1.0);
        assert_eq!(pairs.len(), 1, "empty and empty are identical");
        assert!((pairs[0].score - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn an_empty_set_never_matches_a_nonempty_one_above_zero() {
        let f = [function("a", &[]), function("b", &[1])];
        assert_eq!(find_pairs(&f, 0.0).len(), 1, "zero still meets zero");
        assert!(
            find_pairs(&f, f64::MIN_POSITIVE).is_empty(),
            "zero falls below any positive threshold"
        );
    }

    #[test]
    fn a_subset_scoring_exactly_the_threshold_is_kept() {
        let ids: Vec<u64> = (0..50).collect();
        let f = [function("a", &ids), function("b", &ids[..41])];
        let pairs = find_pairs(&f, 0.82);
        assert_eq!(pairs.len(), 1, "41/50 rounds to the same f64 as 0.82");
        assert_eq!(pairs, unbounded_pairs(&f, 0.82));
    }

    #[test]
    fn a_subset_scoring_exactly_a_ratio_threshold_is_kept() {
        for (small, large) in [(1u64, 3u64), (2, 3), (3, 7), (5, 9), (9, 10)] {
            let ids: Vec<u64> = (0..large).collect();
            let f = [
                function("a", &ids),
                function("b", &ids[..usize::try_from(small).unwrap()]),
            ];
            #[expect(clippy::cast_precision_loss, reason = "small exact integers")]
            let threshold = small as f64 / large as f64;
            assert_eq!(find_pairs(&f, threshold).len(), 1, "{small}/{large}");
            assert_eq!(find_pairs(&f, threshold), unbounded_pairs(&f, threshold));
        }
    }

    fn threshold() -> impl Strategy<Value = f64> {
        prop_oneof![
            Just(0.0),
            Just(0.82),
            Just(1.0),
            Just(f64::NAN),
            Just(-1.0),
            Just(1.5),
            0.0..=1.0f64,
            // Exact size ratios, where a subset pair lands on the threshold.
            (0usize..12, 1usize..12).prop_map(|(k, n)| {
                #[expect(clippy::cast_precision_loss, reason = "small exact integers")]
                let ratio = k.min(n) as f64 / n as f64;
                ratio
            }),
        ]
    }

    proptest! {
        /// The size ceiling only skips work: the same pairs, scores and order
        /// as intersecting every pair.
        #[test]
        fn the_ceiling_never_changes_the_pairs(
            sets in prop::collection::vec(prop::collection::btree_set(0..12u64, 0..11), 0..10),
            threshold in threshold(),
        ) {
            let functions: Vec<_> = sets.iter().enumerate().map(|(i, s)| print_of(i, s)).collect();
            prop_assert_eq!(find_pairs(&functions, threshold), unbounded_pairs(&functions, threshold));
        }

        /// The same agreement at real function sizes, where most pairs share
        /// a common body: each function keeps a prefix of one base set and adds
        /// its own extras, so subsets and exact-ratio ties are common.
        #[test]
        fn the_ceiling_never_changes_the_pairs_at_real_sizes(
            base in prop::collection::btree_set(0..400u64, 0..200),
            shapes in prop::collection::vec((0usize..200, prop::collection::btree_set(400..600u64, 0..20)), 0..8),
            threshold in threshold(),
        ) {
            let functions: Vec<_> = shapes
                .iter()
                .enumerate()
                .map(|(i, (keep, extra))| {
                    let set: BTreeSet<u64> = base.iter().take(*keep).chain(extra).copied().collect();
                    print_of(i, &set)
                })
                .collect();
            let mut thresholds = vec![threshold];
            if let [a, b, ..] = functions.as_slice() {
                thresholds.push(score_ceiling(a.prints.len(), b.prints.len()));
            }
            for threshold in thresholds {
                prop_assert_eq!(find_pairs(&functions, threshold), unbounded_pairs(&functions, threshold));
            }
        }

        /// No pair scores above the ceiling, and a subset pair meets it exactly.
        #[test]
        fn the_ceiling_bounds_the_score(
            a in prop::collection::btree_set(0..12u64, 0..11),
            b in prop::collection::btree_set(0..12u64, 0..11),
        ) {
            let (fa, fb) = (print_of(0, &a), print_of(1, &b));
            let ceiling = score_ceiling(a.len(), b.len());
            let score = jaccard(&fa, &fb);
            prop_assert!(score <= ceiling, "score {} above ceiling {}", score, ceiling);
            if a.is_subset(&b) || b.is_subset(&a) {
                prop_assert!(score.total_cmp(&ceiling).is_eq(), "subset score {} vs ceiling {}", score, ceiling);
            }
        }
    }

    #[test]
    fn the_threshold_is_inclusive() {
        let f = [function("a", &[1]), function("b", &[1])];
        let score = jaccard(&f[0], &f[1]);
        assert_eq!(
            find_pairs(&f, score).len(),
            1,
            "a pair at the threshold is reported"
        );
    }

    #[test]
    fn raising_the_threshold_filters_pairs_out() {
        let f = [function("a", &[1, 2]), function("b", &[2, 3])];
        let score = jaccard(&f[0], &f[1]);
        assert!(score > 0.0 && score < 1.0);
        assert!(
            find_pairs(&f, score + 0.01).is_empty(),
            "above the score: filtered"
        );
        assert_eq!(
            find_pairs(&f, score - 0.01).len(),
            1,
            "below the score: reported"
        );
    }

    #[test]
    fn a_function_is_never_paired_with_itself() {
        let f = [function("only", &[1])];
        assert!(
            find_pairs(&f, 0.0).is_empty(),
            "one function cannot be a pair"
        );
    }

    #[test]
    fn each_pair_is_reported_once() {
        let f = [function("a", &[1]), function("b", &[1])];
        let pairs = find_pairs(&f, 0.0);
        assert_eq!(pairs.len(), 1, "not once per orientation");
        assert_ne!(pairs[0].first.name, pairs[0].second.name);
    }

    #[test]
    fn three_identical_functions_yield_three_pairs() {
        let f = ["a", "b", "c"].map(|name| function(name, &[1]));
        assert_eq!(find_pairs(&f, 0.0).len(), 3, "n·(n−1)/2 for n = 3");
    }

    proptest! {
        /// Similarity is always a proportion.
        #[test]
        fn the_score_is_within_bounds(a in prop::collection::vec(0..10u64, 0..12), b in prop::collection::vec(0..10u64, 0..12)) {
            let score = jaccard(&function("a", &a), &function("b", &b));
            prop_assert!((0.0..=1.0).contains(&score), "score was {}", score);
        }

        /// A function is exactly as similar to itself as it is possible to be.
        #[expect(
            clippy::float_cmp,
            reason = "reflexivity is exactly 1.0; an epsilon would weaken the law"
        )]
        #[test]
        fn similarity_is_reflexive(ids in prop::collection::vec(0..10u64, 0..12)) {
            let f = function("a", &ids);
            prop_assert_eq!(jaccard(&f, &f), 1.0);
        }

        /// Order of arguments never changes the answer.
        #[expect(
            clippy::float_cmp,
            reason = "symmetry is exact: both sides run the same operations on the same sets"
        )]
        #[test]
        fn similarity_is_symmetric(a in prop::collection::vec(0..10u64, 0..12), b in prop::collection::vec(0..10u64, 0..12)) {
            let a = function("a", &a);
            let b = function("b", &b);
            prop_assert_eq!(jaccard(&a, &b), jaccard(&b, &a));
        }

        /// Never more pairs than there are unordered pairs.
        #[test]
        fn pair_count_is_bounded(n in 1usize..7) {
            let f: Vec<_> = (0..n).map(|i| function(&i.to_string(), &[1])).collect();
            prop_assert_eq!(find_pairs(&f, 0.0).len(), n * (n - 1) / 2);
        }
    }

    #[test]
    fn stronger_candidates_are_listed_first() {
        let mut pairs = find_pairs(
            &[
                function("a", &[1]),
                function("b", &[1]),
                function("c", &[1, 2]),
            ],
            0.0,
        );
        sort_pairs(&mut pairs);
        assert!(pairs.len() >= 2);
        for w in pairs.windows(2) {
            assert!(w[0].score >= w[1].score, "scores must not ascend");
        }
    }

    #[test]
    fn equal_scores_are_broken_by_location() {
        let functions = ["c", "b", "a"].map(|name| function(name, &[1]));
        let mut pairs = find_pairs(&functions, 0.0);
        sort_pairs(&mut pairs);
        let keys: Vec<_> = pairs
            .iter()
            .map(|p| (p.first.name.as_str(), p.second.name.as_str()))
            .collect();
        assert_eq!(keys, [("a", "b"), ("a", "c"), ("b", "c")]);
    }
}
