//! The vectors of a field with `indexingMethod: "flat"` (026 FR-074): no graph links them, and a
//! search compares the query with every vector the prefilter keeps, with the distance kernels of
//! [`crate::vector::Similarity::score`]. It answers the same as `exact: true`, whatever
//! `numCandidates` says, and costs one comparison per vector.

use crate::vector::{self, Scored, Similarity};

/// Every vector of `vectors` (by node number) that `keep` accepts and that has the query's
/// dimensions, scored against `query`, best first.
pub fn scan(
    vectors: &[Option<Vec<f32>>],
    query: &[f32],
    similarity: Similarity,
    keep: impl Fn(u32) -> bool,
) -> Vec<Scored> {
    vector::exact(vectors, query, similarity, usize::MAX, keep)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn every_vector_kept_is_scored_best_first() {
        let vectors = vec![Some(vec![0.0, 0.0]), None, Some(vec![1.0, 1.0]), Some(vec![2.0, 2.0])];
        let all = scan(&vectors, &[1.0, 1.0], Similarity::Euclidean, |_| true);
        assert_eq!(all.iter().map(|s| s.doc).collect::<Vec<_>>(), [2, 0, 3]);
        let kept = scan(&vectors, &[1.0, 1.0], Similarity::Euclidean, |n| n != 2);
        assert_eq!(kept.iter().map(|s| s.doc).collect::<Vec<_>>(), [0, 3]);
        assert!(scan(&vectors, &[1.0], Similarity::Euclidean, |_| true).is_empty());
    }
}
