//! Rust source extraction, question wording and Cargo target resolution for shared triage.

#[cfg(feature = "triage")]
pub use cargo_crap_core::duplicates::triage::{Settings, TriageError, Triaged, client};
pub use cargo_crap_core::duplicates::triage::{budget, cache, verdict};
pub mod provider;
pub mod request;

#[cfg(feature = "triage")]
use crate::duplicates::compare::DuplicatePair;

/// Answer every pair, in parallel, returning one verdict per pair in the
/// pairs' order and how many pairs the budget left unasked.
///
/// Of the pairs the cache cannot answer, the first `settings.max_requests`,
/// in the order given, are asked, and the others get `None`. A key is
/// needed only when something is asked, so a budget of 0 never needs one.
///
/// Failure is all or nothing: one asked pair failing (after its retries)
/// fails the run, so no verdict stands beside an error. No pairs means no
/// requests, even without a key.
///
/// A pair whose two bodies were judged before, by the same model and
/// question set, is answered from the cache, for free. Every fresh verdict is cached
/// as soon as it arrives, including in a run that later fails, so a retry
/// pays only for the pairs that were not answered. A cache that cannot be
/// written costs one warning and nothing else.
///
/// The files the pairs reference are parsed again to find the functions
/// that share a line with another function, whose keys also cover the names
/// and columns. Only the triaged files are parsed, and only when triage runs.
///
/// # Errors
///
/// When the key is missing, a side's source cannot be read back or parsed,
/// or any pair's request fails or answers with something that does not
/// decode.
#[cfg(feature = "triage")]
pub fn run(
    pairs: &[DuplicatePair],
    settings: &Settings,
) -> Result<Triaged, TriageError> {
    request::SharedLines::for_pairs(pairs)
        .map_err(TriageError::Source)
        .and_then(|shared| run_with(pairs, settings, &shared))
}

/// [`run`] with the shared-line index already built. It must hold every
/// function of every file the pairs reference: a shared side the index does
/// not hold fails the run as a changed file.
///
/// # Errors
///
/// As [`run`], apart from parsing.
#[cfg(feature = "triage")]
pub fn run_with(
    pairs: &[DuplicatePair],
    settings: &Settings,
    shared: &request::SharedLines,
) -> Result<Triaged, TriageError> {
    cargo_crap_core::duplicates::triage::run(pairs, settings, &request::QUESTIONS, |pair| {
        let (first, second) = request::sources(pair)?;
        let key = request::cache_key(
            settings.provider,
            pair,
            &first,
            &second,
            &settings.model,
            shared,
        )?;
        Ok(cargo_crap_core::duplicates::triage::Excerpts {
            first,
            second,
            key,
            locations: None,
        })
    })
}
