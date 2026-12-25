//! The reranking of the searches of the graph index (026 T330, FR-086, `contracts/rerank.md`): the
//! documents a search found, by the scores the cross encoder gave their texts on a simulated
//! inference thread.

use std::collections::BTreeMap;

use teseladb_embed::encoder::job::Embedding;
use teseladb_types::{Nanos, Rng};

use super::Search;
use super::inference::{Inference, RerankPoll};
use crate::checkers::embed::graph::{RerankLog, value_bits};

/// The first `scores.len()` documents of `keys` by their score, the highest first and in the order
/// they came on a tie, each with the bits of it; the others behind, in the order they came and
/// without a score.
fn order(keys: &[Vec<u8>], scores: &[f64]) -> Vec<(Vec<u8>, Option<u64>)> {
    let mut scored: Vec<(&Vec<u8>, f64)> = keys.iter().zip(scores.iter().copied()).collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let first = scored.into_iter().map(|(k, s)| (k.clone(), Some(value_bits(s))));
    first.chain(keys.iter().skip(scores.len()).map(|k| (k.clone(), None))).collect()
}

/// A searcher's reranking: who asks, on which node, for which search, and the texts of what it
/// read.
pub(super) struct Ask<'a> {
    pub(super) client: u32,
    pub(super) node: u32,
    pub(super) search: &'a Search,
    pub(super) texts: &'a BTreeMap<Vec<u8>, String>,
}

/// Where a searcher's reranking is.
pub(super) enum Step {
    /// The cross encoder has not answered yet.
    Wait,
    /// No inference thread answered before the search's deadline, or one failed.
    Unavailable,
    /// Every text has its score.
    Done(RerankLog),
}

/// The step of `ask`'s reranking of `found`, the documents its search found best first, at
/// `now`: it asks the inference threads for the scores, and once they come orders the documents.
pub(super) fn step(
    inference: &mut Inference,
    ask: &Ask<'_>,
    found: &[(Vec<u8>, u32)],
    deadline: Nanos,
    (now, rng): (Nanos, &mut Rng),
) -> Step {
    let s = ask.search;
    let input: Vec<(Vec<u8>, String)> = found
        .iter()
        .filter_map(|(k, _)| ask.texts.get(k).map(|t| (k.clone(), t.clone())))
        .collect();
    let texts: Vec<&str> = input.iter().map(|(_, t)| t.as_str()).collect();
    let results = match inference.poll_rerank((ask.client, ask.node), &s.query, &texts, now, rng) {
        RerankPoll::Wait if now > deadline => return Step::Unavailable,
        RerankPoll::Wait => return Step::Wait,
        RerankPoll::Scores(r) => r,
    };
    let scores: Option<Vec<f64>> = results
        .iter()
        .take(s.num_docs)
        .map(|r| match r {
            Ok(Embedding::Score(x)) => Some(f64::from(*x)),
            _ => None,
        })
        .collect();
    let Some(scores) = scores.filter(|_| results.len() == texts.len()) else {
        return Step::Unavailable;
    };
    let keys: Vec<Vec<u8>> = input.into_iter().map(|(k, _)| k).collect();
    let output = order(&keys, &scores);
    Step::Done(RerankLog {
        mark: s.mark,
        query: s.query.clone(),
        num_docs: s.num_docs,
        input: keys,
        output,
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_scored_documents_go_first_and_the_rest_behind() {
        let keys = [b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()];
        let out = order(&keys, &[0.25, 1.5, 0.25]);
        let bits = |x: f64| Some(x.to_bits());
        let want = [(1, bits(1.5)), (0, bits(0.25)), (2, bits(0.25)), (3, None)];
        assert_eq!(out, want.map(|(i, s)| (keys[i].clone(), s)));
    }
}
