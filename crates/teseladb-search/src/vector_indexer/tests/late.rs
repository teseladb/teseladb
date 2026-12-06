//! 026 T346 (FR-096): the rerank by late interaction reads the vectors of the passages the index keeps, and gives
//! the brute-force MaxSim of each document asked for.

use super::super::VectorIndexer;
use super::body;
use super::passages::{fixed16, words};
use crate::embed_source::testing::{FakeSource, fake_vector};
use crate::vector::Similarity;

#[test]
fn late_interaction_reranks_the_documents_asked_for_by_the_max_sim_of_their_passages() {
    let mut ix = VectorIndexer::new(fixed16());
    let texts: Vec<String> = (1..=8).map(|i| format!("{} k{i}", words(10 * i))).collect();
    ix.apply_with(
        texts.iter().enumerate().map(|(i, t)| body(i as i32 + 1, t.as_str())),
        &mut FakeSource::new(64),
    );
    let dims = super::AUTO_DIMS as usize;
    let query: Vec<Vec<f32>> =
        ["w3 w4 w5", "k5", "w40 w41"].iter().map(|t| fake_vector(t, dims)).collect();
    let keys: Vec<Vec<u8>> = [1u8, 3, 4, 5, 6, 8, 42].iter().map(|k| vec![*k]).collect();
    let got = ix.late_interaction("body", &query, &keys, 10);

    // The reference: every pair of a query vector and a passage of the document.
    let mut want: Vec<(Vec<u8>, f32)> = keys
        .iter()
        .filter_map(|k| {
            let passages = ix.passages(k, "body");
            if passages.is_empty() {
                return None;
            }
            let sum = query
                .iter()
                .map(|q| {
                    passages
                        .iter()
                        .map(|p| Similarity::Euclidean.score(q, &p.vector))
                        .fold(f32::NEG_INFINITY, f32::max)
                })
                .sum();
            Some((k.clone(), sum))
        })
        .collect();
    want.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    assert_eq!(got, want);
    assert_eq!(got.len(), 6, "the six documents asked for that exist");
    assert!(ix.passages(&[5], "body").len() > 1, "documents of several passages");
    assert_eq!(ix.late_interaction("body", &query, &keys, 2), want[..2]);
    assert!(ix.late_interaction("other", &query, &keys, 10).is_empty());
}
