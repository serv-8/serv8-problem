// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! Pure domain logic: recurrence clustering and the promotion guard.
//!
//! A cluster is a working set, a problem is a decision about one, and a known
//! error is a published workaround. This module keeps the three apart:
//!
//! - Similarity produces a **candidate**, never a confirmed problem.
//! - A cluster becomes a problem only through a recorded decision.
//! - Only a `published` known error may be matched by triage.
//!
//! See `DESIGN.md` section 2 and section 8.

/// The dimension the embedding model produces. Declared once so a model change
/// is a visible migration rather than a silent truncation.
pub const EMBEDDING_DIM: usize = 768;

/// Cosine similarity between two vectors of equal length.
///
/// Returns zero for a zero-length or zero-magnitude input rather than NaN, so a
/// degenerate embedding never sorts above a real match.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())) as f32
}

/// Whether an embedding dimension matches the pinned model.
pub fn dimension_is_valid(len: usize) -> bool {
    len == EMBEDDING_DIM
}

/// Whether a cluster may be promoted to a problem.
///
/// The guard is the whole point of the module: a cluster crossing a threshold is
/// a **candidate**, and only a recorded decision promotes it. A false
/// correlation must not create a phantom problem.
pub fn may_promote_cluster(size: i32, threshold: i32, already_promoted: bool) -> bool {
    !already_promoted && size >= threshold && threshold > 0
}

/// Whether a set of neighbours crosses the recurrence threshold.
pub fn recurrence_reached(neighbour_count: usize, threshold: usize) -> bool {
    threshold > 0 && neighbour_count >= threshold
}

/// Whether a known error's state allows triage to match it.
pub fn is_matchable(state: &str) -> bool {
    state == "published"
}

/// The triage lookup's answer decision.
///
/// A match must clear the threshold. A weaker match returns nothing rather than
/// a poor suggestion, because a wrong workaround is worse than no workaround.
pub fn lookup_accepts(similarity: f32, threshold: f32) -> bool {
    threshold > 0.0 && similarity >= threshold
}

/// The distinct-occurrence count after linking a new incident.
///
/// A problem's occurrence count reflects **distinct** linked incidents, so a
/// duplicate link does not inflate it.
pub fn next_occurrence_count(current: i32, is_new_link: bool) -> i32 {
    if is_new_link {
        current.saturating_add(1)
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_vectors_have_similarity_one() {
        let v = vec![0.5f32; EMBEDDING_DIM];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn orthogonal_vectors_have_similarity_zero() {
        let a = vec![1.0f32, 0.0];
        let b = vec![0.0f32, 1.0];
        assert!(cosine_similarity(&a, &b).abs() < 1e-6);
    }

    #[test]
    fn a_zero_vector_is_never_similar() {
        let a = vec![0.0f32; 4];
        let b = vec![1.0f32; 4];
        assert_eq!(cosine_similarity(&a, &b), 0.0);
    }

    #[test]
    fn mismatched_lengths_are_never_similar() {
        assert_eq!(cosine_similarity(&[1.0, 2.0], &[1.0]), 0.0);
    }

    #[test]
    fn only_the_pinned_dimension_is_valid() {
        assert!(dimension_is_valid(EMBEDDING_DIM));
        assert!(!dimension_is_valid(EMBEDDING_DIM - 1));
    }

    #[test]
    fn a_cluster_needs_both_size_and_a_decision_to_promote() {
        assert!(may_promote_cluster(5, 3, false));
        assert!(!may_promote_cluster(2, 3, false));
        assert!(!may_promote_cluster(5, 3, true));
    }

    #[test]
    fn a_zero_threshold_never_promotes() {
        assert!(!may_promote_cluster(100, 0, false));
    }

    #[test]
    fn a_negative_threshold_never_promotes() {
        assert!(!may_promote_cluster(100, -1, false));
    }

    #[test]
    fn recurrence_needs_a_real_threshold() {
        assert!(recurrence_reached(3, 3));
        assert!(!recurrence_reached(2, 3));
        assert!(!recurrence_reached(100, 0));
    }

    #[test]
    fn only_a_published_known_error_is_matchable() {
        assert!(is_matchable("published"));
        assert!(!is_matchable("draft"));
        assert!(!is_matchable("retired"));
    }

    #[test]
    fn a_weak_match_is_not_offered() {
        assert!(lookup_accepts(0.9, 0.8));
        assert!(!lookup_accepts(0.7, 0.8));
        // A zero threshold would accept everything, so it is treated as absent.
        assert!(!lookup_accepts(0.9, 0.0));
    }

    #[test]
    fn occurrence_count_only_grows_on_a_new_link() {
        assert_eq!(next_occurrence_count(3, true), 4);
        assert_eq!(next_occurrence_count(3, false), 3);
    }
}
