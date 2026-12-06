//! The learned sparse vector of `embed` and the oracle's own computation of it (026 T351, FR-095,
//! FR-110).
//!
//! The workload builds a small sparse model from the weights here, as the server's tests build
//! theirs: the logits of each token's row of a table, `log(1 + ReLU(x))`, the maximum over the
//! tokens of a text, and a table of query weights. The leader runs it on the simulated inference
//! threads with the code's encoder and replicates each document's terms as a derived write; a
//! `sparse` search tokenizes its text with the model's tokenizer and weighs each distinct token
//! with the table, with no model run. The oracle computes both on its own from the words of the
//! text, and the score of a document as the sum of the products of the query's weights by the
//! document's: every query weight is a multiple of 1/4 and every document weight an `f32` between
//! 1/4 and 2, so each product and each sum is exact in `f64` and the order of the adds gives the
//! same bits.

use std::collections::BTreeMap;

use teseladb_embed::derived::TermPassage;
use teseladb_hlc::Hlc;

use super::graph::{CLS, SEP, VOCABULARY, value_bits, word_tokens};
use super::{NAME, Write, visible_at};
use crate::checkers::Violation;

/// The first token of the vocabulary that is a word: the ones before are special.
const FIRST_WORD: u32 = 4;
/// The constant of the reciprocal rank of `$rankFusion`.
const RANK_CONSTANT: f64 = 60.0;

/// The logit the sparse model gives term `term` for token `token`: a word weighs its own term and,
/// less, the next one; every other pair, and every special token, is below 0.
pub fn logit(token: u32, term: u32) -> f32 {
    match () {
        () if token < FIRST_WORD => -1.0,
        () if term == token => 1.0 + token as f32 / 4.0,
        () if term == token + 1 => 0.5,
        () => -1.0,
    }
}

/// The model's table of logits, row by row: one row per token, one column per term.
pub fn logits_table() -> Vec<f32> {
    let n = VOCABULARY as u32;
    (0..n * n).map(|i| logit(i / n, i % n)).collect()
}

/// The weight of token `token` in the model's table of query weights: a multiple of 1/4.
pub fn query_weight(token: u32) -> f32 {
    (token % 5) as f32 / 2.0 + 0.25
}

/// The model's table of query weights, one per token.
pub fn query_table() -> Vec<f32> {
    (0..VOCABULARY as u32).map(query_weight).collect()
}

/// The oracle's terms of `text`, by term: for each term the maximum over the start token, the
/// words and the end token of `log(1 + ReLU(logit))`, those above 0.
pub fn oracle_terms(text: &str) -> Vec<(String, f32)> {
    let mut ids = vec![CLS];
    ids.extend(word_tokens(text));
    ids.push(SEP);
    (0..VOCABULARY as u32)
        .filter_map(|term| {
            let weight =
                ids.iter().map(|t| logit(*t, term).max(0.0).ln_1p()).fold(0.0f32, f32::max);
            (weight > 0.0).then(|| (term.to_string(), weight))
        })
        .collect()
}

/// The terms the oracle gives a version whose sparse field holds `text` (`None`: a deletion): one
/// passage with the whole text and its terms; none without text.
pub fn expected_terms(text: Option<&str>) -> Vec<TermPassage> {
    let Some(text) = text.filter(|t| !t.is_empty()) else { return Vec::new() };
    let end = u32::try_from(text.len()).unwrap_or(u32::MAX);
    vec![TermPassage { ordinal: 0, start: 0, end, terms: oracle_terms(text) }]
}

/// The oracle's weights of `query`: its words without special tokens, each distinct token once in
/// the order it first comes, with its weight of the table.
pub fn oracle_query(query: &str) -> Vec<(String, f32)> {
    let mut seen = Vec::new();
    for id in word_tokens(query) {
        if !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen.into_iter()
        .map(|id| (id.to_string(), query_weight(id)))
        .filter(|(_, w)| *w > 0.0)
        .collect()
}

/// The score of a document with `terms` for a query of `weights`: the sum of the products of each
/// query weight by the document's weight of the term; `None` without a term of the query.
pub fn oracle_score(weights: &[(String, f32)], terms: &[(String, f32)]) -> Option<f32> {
    let products: Vec<f64> = weights
        .iter()
        .filter_map(|(t, q)| {
            let (_, d) = terms.iter().find(|(x, _)| x == t)?;
            Some(f64::from(*q) * f64::from(*d))
        })
        .collect();
    (!products.is_empty()).then(|| products.iter().sum::<f64>() as f32)
}

/// A search of the sparse index: its `sparse` answer, the vector search beside it and the
/// `$rankFusion` of both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SparseLog {
    /// The mark it read at.
    pub mark: Hlc,
    /// Its text.
    pub query: String,
    /// What the `sparse` operator found, in its order, with the bits of each score.
    pub found: Vec<(Vec<u8>, u32)>,
    /// What the vector search found, best first, with the bits of each score.
    pub vector: Vec<(Vec<u8>, u32)>,
    /// What `$rankFusion` of the two gave, with the bits of each score.
    pub fused: Vec<(Vec<u8>, u64)>,
}

/// The `_id` the documents of a fusion carry: the byte of their key past the collection's.
pub fn fusion_id(key: &[u8]) -> i32 {
    key.get(1).copied().map_or(0, i32::from)
}

/// What `$rankFusion` gives over two rankings, each document by `fusion_id`: the sum over the
/// rankings that give it of `1 / (60 + rank)`, rank counted from 1; the highest first, equal ones
/// by `_id`.
pub fn expected_fusion(rankings: &[&[(Vec<u8>, u32)]]) -> Vec<(Vec<u8>, u64)> {
    let mut sums: BTreeMap<Vec<u8>, f64> = BTreeMap::new();
    for ranking in rankings {
        for (i, (key, _)) in ranking.iter().enumerate() {
            *sums.entry(key.clone()).or_default() += 1.0 / (RANK_CONSTANT + (i + 1) as f64);
        }
    }
    let mut out: Vec<(Vec<u8>, f64)> = sums.into_iter().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| fusion_id(&a.0).cmp(&fusion_id(&b.0))));
    out.into_iter().map(|(k, s)| (k, value_bits(s))).collect()
}

/// The documents of `writes` visible at `mark` the oracle finds for `query`, by score and then by
/// key: those with a term of the query.
pub fn expected_found(writes: &[Write], mark: Hlc, query: &str) -> Vec<(Vec<u8>, u32)> {
    let weights = oracle_query(query);
    let mut out: Vec<(Vec<u8>, f32)> = visible_at(writes, mark)
        .into_iter()
        .filter_map(|(k, t)| Some((k.to_vec(), oracle_score(&weights, &oracle_terms(t))?)))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.into_iter().map(|(k, s)| (k, s.to_bits())).collect()
}

/// Checks each search of the sparse index against the oracle over the committed `writes`: the
/// `sparse` answer has the oracle's documents and scores (documents of equal score in any order),
/// the vector search `vector` gives the oracle's answer of the vector index at the mark, and the
/// fusion is the oracle's over both rankings in the order they came.
pub fn check_sparse_searches(
    writes: &[Write],
    logs: &[SparseLog],
    vector: impl Fn(&SparseLog) -> Vec<(Vec<u8>, u32)>,
) -> Result<(), Violation> {
    for log in logs {
        let want = expected_found(writes, log.mark, &log.query);
        let mut got = log.found.clone();
        got.sort_by(|a, b| f32::from_bits(b.1).total_cmp(&f32::from_bits(a.1)).then(a.0.cmp(&b.0)));
        let fused = expected_fusion(&[&log.found, &log.vector]);
        let want_vector = vector(log);
        let wrong = match () {
            () if got != want => {
                format!("its sparse answer {:x?}; the oracle's {want:x?}", log.found)
            }
            () if log.vector != want_vector => {
                format!("its vector search {:x?}; the oracle's {want_vector:x?}", log.vector)
            }
            () if log.fused != fused => {
                format!("its $rankFusion {:x?}; the oracle's {fused:x?}", log.fused)
            }
            () => continue,
        };
        let detail = format!("a sparse search for {:?} at {:?} gave {wrong}", log.query, log.mark);
        return Err(Violation::safety(NAME, detail));
    }
    Ok(())
}

/// A version a replica holds of the sparse index and the terms its derived writes gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct SparseStored {
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The sparse field's text at that version; `None` for a deletion.
    pub text: Option<String>,
    /// The terms its derived writes gave; `None` when the replica stores none for it.
    pub terms: Option<Vec<TermPassage>>,
}

/// What one replica of a range holds of the sparse index.
#[derive(Clone, Debug, PartialEq)]
pub struct SparseView {
    /// The node.
    pub node: u32,
    /// The range.
    pub range: u64,
    /// The replica's embedding mark of the index.
    pub mark: Hlc,
    /// The versions it holds above its GC threshold.
    pub stored: Vec<SparseStored>,
}

/// Whether two lists of passages of terms are the same, weight bits included.
fn same_terms(a: &[TermPassage], b: &[TermPassage]) -> bool {
    fn bits(p: &TermPassage) -> (u32, u32, u32, Vec<(&str, u32)>) {
        let terms = p.terms.iter().map(|(t, w)| (t.as_str(), w.to_bits())).collect();
        (p.ordinal, p.start, p.end, terms)
    }
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bits(x) == bits(y))
}

/// Checks one replica of the sparse index against the oracle.
pub fn check_sparse_replica(view: &SparseView) -> Result<(), Violation> {
    for s in &view.stored {
        let at = format!(
            "node {} range {} sparse index: document {:x?} version {:?}",
            view.node, view.range, s.document, s.version
        );
        let want = expected_terms(s.text.as_deref());
        let detail = match &s.terms {
            Some(got) if !same_terms(got, &want) => {
                format!("{at} stores terms {got:?} where the oracle gives {want:?}")
            }
            None if s.version <= view.mark => {
                format!(
                    "{at} has no derived write although the embedding mark {:?} passed it",
                    view.mark
                )
            }
            _ => continue,
        };
        return Err(Violation::safety(NAME, detail));
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn at(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    #[test]
    fn a_word_weighs_its_own_term_and_the_next_and_special_tokens_nothing() {
        // "rio" is token 4: its own term 1 + 4/4 and the next 0.5, through log(1 + x).
        let terms = oracle_terms("w1 rio");
        let want = vec![("4".to_owned(), 2.0f32.ln_1p()), ("5".to_owned(), 0.5f32.ln_1p())];
        assert_eq!(terms, want);
        assert!(oracle_terms("w1 w2").is_empty(), "unknown words have no term");
        // A term two words give keeps the higher weight.
        let both = oracle_terms("rio monte");
        assert_eq!(both[1], ("5".to_owned(), 2.25f32.ln_1p()));
        assert!(expected_terms(None).is_empty() && expected_terms(Some("")).is_empty());
        assert_eq!(expected_terms(Some("w1 rio"))[0].end, 6);
    }

    #[test]
    fn a_query_weighs_each_distinct_word_once_and_scores_exactly() {
        let q = oracle_query("rio monte rio");
        assert_eq!(q, vec![("4".to_owned(), 2.25), ("5".to_owned(), 0.25)]);
        let terms = oracle_terms("w1 rio");
        let s = oracle_score(&q, &terms).expect("a term of the query");
        let want = (2.25 * f64::from(2.0f32.ln_1p()) + 0.25 * f64::from(0.5f32.ln_1p())) as f32;
        assert_eq!(s.to_bits(), want.to_bits());
        assert_eq!(oracle_score(&q, &oracle_terms("w2 isla")), None);
    }

    fn log_of(writes: &[Write], query: &str) -> SparseLog {
        let found = expected_found(writes, at(9), query);
        let vector = vec![(vec![1, 28], 7), (vec![1, 12], 3)];
        let fused = expected_fusion(&[&found, &vector]);
        SparseLog { mark: at(9), query: query.into(), found, vector, fused }
    }

    #[test]
    fn a_sparse_search_is_checked_against_the_oracles_terms_scores_and_fusion() {
        let writes = vec![
            Write { key: vec![1, 12], ts: at(5), text: Some("w1 rio".into()) },
            Write { key: vec![1, 28], ts: at(6), text: Some("w2 rio".into()) },
            Write { key: vec![1, 44], ts: at(7), text: Some("w3 monte".into()) },
            Write { key: vec![1, 60], ts: at(10), text: Some("w4 rio".into()) },
        ];
        let log = log_of(&writes, "rio");
        let vector = |_: &SparseLog| vec![(vec![1, 28], 7), (vec![1, 12], 3)];
        assert_eq!(log.found.len(), 2, "the third has no term of rio; the fourth is late");
        assert_eq!(check_sparse_searches(&writes, std::slice::from_ref(&log), vector), Ok(()));
        // Two documents of equal score in the other order, with the fusion of that order.
        let mut swapped = log.clone();
        swapped.found.swap(0, 1);
        swapped.fused = expected_fusion(&[&swapped.found, &swapped.vector]);
        assert_eq!(check_sparse_searches(&writes, &[swapped], vector), Ok(()));
        // Another score, a missing document, another fusion or another vector answer.
        let mut other = log.clone();
        other.found[0].1 ^= 1;
        assert!(check_sparse_searches(&writes, &[other], vector).is_err());
        let mut short = log.clone();
        short.found.pop();
        short.fused = expected_fusion(&[&short.found, &short.vector]);
        assert!(check_sparse_searches(&writes, &[short], vector).is_err());
        let mut fused = log.clone();
        fused.fused.swap(0, 1);
        assert!(check_sparse_searches(&writes, &[fused], vector).is_err());
        let v = check_sparse_searches(&writes, std::slice::from_ref(&log), |_| Vec::new());
        assert!(v.expect_err("another vector answer").detail.contains("vector search"));
    }

    #[test]
    fn the_fusion_adds_the_reciprocal_ranks_and_ties_go_by_id() {
        let a: Vec<(Vec<u8>, u32)> = vec![(vec![1, 12], 0), (vec![1, 28], 0)];
        let b: Vec<(Vec<u8>, u32)> = vec![(vec![1, 28], 0), (vec![1, 12], 0), (vec![1, 44], 0)];
        let f = expected_fusion(&[&a, &b]);
        let keys: Vec<i32> = f.iter().map(|(k, _)| fusion_id(k)).collect();
        assert_eq!(keys, vec![12, 28, 44]);
        assert_eq!(f[0].1, value_bits(1.0 / 61.0 + 1.0 / 62.0));
        assert_eq!(f[2].1, value_bits(1.0 / 63.0));
    }

    #[test]
    fn a_replica_with_other_terms_or_a_lost_version_is_reported() {
        let good = SparseStored {
            document: vec![1, 12],
            version: at(5),
            text: Some("w1 rio".into()),
            terms: Some(expected_terms(Some("w1 rio"))),
        };
        let view = |s: SparseStored| SparseView { node: 1, range: 2, mark: at(6), stored: vec![s] };
        assert_eq!(check_sparse_replica(&view(good.clone())), Ok(()));
        let deleted = SparseStored { text: None, terms: Some(Vec::new()), ..good.clone() };
        assert_eq!(check_sparse_replica(&view(deleted)), Ok(()));
        let mut rounded = good.clone();
        rounded.terms.as_mut().expect("terms")[0].terms[0].1 = 1.0;
        let v = check_sparse_replica(&view(rounded)).expect_err("another weight");
        assert!(v.detail.contains("node 1") && v.detail.contains("stores terms"), "{}", v.detail);
        let lost = SparseStored { terms: None, ..good };
        assert!(check_sparse_replica(&view(lost)).is_err());
    }
}
