//! Rerank by late interaction (026 FR-096, T346): the score of a candidate document is the sum, over the vectors of
//! the query, of the best similarity of each with the vectors of the document's stored passages (the MaxSim of
//! Khattab and Zaharia, "ColBERT", SIGIR 2020, arXiv:2004.12832, section 3.3, with passages in place of tokens):
//!
//! ```text
//! score(q, d) = Σᵢ maxⱼ sim(qᵢ, pⱼ)
//! ```
//!
//! The vectors of the passages are the ones the index already keeps for an automatic embedding field (FR-023): no
//! model runs to rerank. The campaign of T352 compares it with the rerank of the cross encoder of FR-086 at equal
//! time ([`VectorIndexer::late_interaction`](crate::vector_indexer::VectorIndexer::late_interaction)).

use crate::vector::Similarity;

/// The MaxSim score of a document whose passages have the vectors `passages` against the vectors of the query:
/// none when the document has no passage of the query's dimensions.
pub fn max_sim(query: &[Vec<f32>], passages: &[&[f32]], similarity: Similarity) -> Option<f32> {
    let mut total = 0.0;
    for q in query {
        let best = passages
            .iter()
            .filter(|p| p.len() == q.len())
            .map(|p| similarity.score(q, p))
            .max_by(f32::total_cmp)?;
        total += best;
    }
    Some(total)
}

/// The candidates `(document, vectors of its passages)` scored by [`max_sim`], best first, equal scores in the
/// order of the documents, at most `limit`; a candidate without a passage of the query's dimensions is left out.
pub fn rerank<D: Ord + Clone>(
    query: &[Vec<f32>],
    candidates: &[(D, Vec<&[f32]>)],
    similarity: Similarity,
    limit: usize,
) -> Vec<(D, f32)> {
    let mut scored: Vec<(D, f32)> = candidates
        .iter()
        .filter_map(|(d, passages)| Some((d.clone(), max_sim(query, passages, similarity)?)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(limit);
    scored
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
