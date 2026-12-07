//! 026 FR-098: the recall of a vector index, each approximate search against the exact one over the
//! same segments, with the index's own vectors as queries when none are given.

use super::{FakeSource, auto_definition, body, indexer};
use crate::embed_source::testing::fake_vector;
use crate::vector_indexer::{RecallAsk, VectorIndexer};

fn ask(path: &str, limit: usize, num_candidates: usize) -> RecallAsk {
    RecallAsk { path: path.to_owned(), limit, num_candidates }
}

#[test]
fn the_sample_takes_vectors_evenly_in_key_order() {
    let ix = indexer("euclidean");
    // Documents 1, 2, 3, 4, 5 and 9 have a vector of three dimensions; 6, 7 and 8 have none.
    let want: Vec<Vec<f32>> = vec![vec![1.0, 0.0, 0.0], vec![0.5, 0.5, 0.0], vec![-1.0, 0.0, 0.5]];
    assert_eq!(ix.sample_vectors("v", 3), want);
    assert_eq!(ix.sample_vectors("v", 100).len(), 6, "no more than the index holds");
    assert!(ix.sample_vectors("v", 0).is_empty());
    assert!(ix.sample_vectors("g", 3).is_empty(), "a filter field has no vectors");
}

#[test]
fn the_recall_of_a_small_index_is_whole_and_has_its_mean() {
    let ix = indexer("euclidean");
    let queries = ix.sample_vectors("v", 3);
    let got = ix.recall(&ask("v", 3, 10), &queries).expect("measured");
    assert_eq!(got.per_query, vec![1.0; 3]);
    assert_eq!(got.mean, Some(1.0));
    let none = ix.recall(&ask("v", 3, 10), &[]).expect("measured");
    assert_eq!((none.per_query, none.mean), (Vec::new(), None));
    // An empty index: the exact search finds nothing, which the approximate one finds whole.
    let empty = VectorIndexer::new(super::definition("euclidean"));
    let got = empty.recall(&ask("v", 3, 10), &[vec![1.0, 0.0, 0.0]]).expect("measured");
    assert_eq!(got.per_query, vec![1.0]);
}

#[test]
fn the_recall_keeps_the_checks_of_a_vector_search() {
    let ix = indexer("euclidean");
    let err = ix.recall(&ask("nope", 3, 10), &[]).expect_err("refused");
    assert_eq!(err.0, "nope is not indexed as vector");
    assert!(ix.recall(&ask("v", 3, 10), &[vec![1.0, 0.0]]).is_err(), "other dimensions");
    assert!(ix.recall(&ask("v", 20, 10), &[vec![1.0, 0.0, 0.0]]).is_err(), "limit past candidates");
}

/// Over an automatic embedding field each sampled vector stands for a query text already embedded.
#[test]
fn the_recall_of_an_auto_embed_field_reads_its_embedded_vectors() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([body(1, "gato"), body(2, "perro"), body(3, "raton")], &mut source);
    let queries = ix.sample_vectors("body", 2);
    assert_eq!(queries, vec![fake_vector("gato", 4), fake_vector("perro", 4)]);
    let got = ix.recall(&ask("body", 2, 10), &queries).expect("measured");
    assert_eq!(got.mean, Some(1.0));
}
