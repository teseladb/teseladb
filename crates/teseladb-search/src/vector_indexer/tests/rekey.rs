//! 018 FR-001 with 026 FR-035: `shardCollection` keys each document of a filled collection again, in one write that
//! deletes its old key and puts the same document at its new one. The index takes such a pair of one batch as the
//! same document under another key: in its segment it keeps its node and its passages, and into another segment it
//! goes with the passages it had; nothing is embedded again. 30,000 documents with an `autoEmbed` field were embedded
//! and linked again one by one on the core, and the segment was built again whole once a quarter of them had left
//! their keys (lane e026-kf).

use teseladb_bson::{Document, Value};

use super::super::*;
use super::{AUTO_DIMS, auto_definition, dead, insertions, run, text_query};
use crate::embed_source::testing::{FakeSource, fake_vector};

/// Documents of the collection.
const N: u8 = 40;
/// The first byte of the keys the documents take: the shard key's keys, after those of `_id`.
const NEW: u8 = 200;

fn text(i: u8) -> String {
    format!("texto {i} palabra{}", i % 7)
}

fn doc(i: u8) -> Document {
    let v = Value::Array((0..3).map(|c| Value::Double(f64::from(i) + f64::from(c))).collect());
    Document::new().with("_id", i32::from(i)).with("body", text(i)).with("v", v)
}

/// Every document of the collection under its first key `[i]`, embedded.
fn filled(source: &mut FakeSource) -> VectorIndexer {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_with((0..N).map(|i| (vec![i], Some(doc(i)))), source);
    ix
}

/// The batch that keys every document again: its old key deleted and the same document at `[NEW, i]`.
fn keyed_again() -> Vec<(Vec<u8>, Option<Document>)> {
    let gone = (0..N).map(|i| (vec![i], None));
    gone.chain((0..N).map(|i| (vec![NEW, i], Some(doc(i))))).collect()
}

/// Each document is found at its new key with its own vector, and the text of one finds it first.
fn found_at_new_keys(ix: &VectorIndexer) {
    assert_eq!(ix.len(), usize::from(N));
    for i in 0..N {
        let want = fake_vector(&text(i), AUTO_DIMS as usize);
        assert_eq!(ix.vector(&[NEW, i], "body"), Some(&want[..]), "{i}");
        assert_eq!(ix.vector(&[i], "body"), None, "{i}");
    }
    let found = run(ix, &text_query(&text(33)));
    assert_eq!(found.first(), Some(&(33, 1.0)));
}

#[test]
fn a_document_keyed_again_in_its_segment_keeps_its_node_and_its_vectors() {
    let mut source = FakeSource::new(64);
    let mut ix = filled(&mut source);
    let (steps, linked) = (source.steps(), insertions(&ix));
    ix.apply_with(keyed_again(), &mut source);
    assert_eq!(source.steps(), steps, "nothing embedded again");
    assert_eq!((insertions(&ix), dead(&ix)), (linked, 0), "no node linked or left");
    found_at_new_keys(&ix);
    // The vector field is read from the document as before.
    let v: Vec<f32> = [5.0, 6.0, 7.0].to_vec();
    assert_eq!(ix.vector(&[NEW, 5], "v"), Some(&v[..]));
}

#[test]
fn a_document_keyed_again_into_another_segment_takes_its_vectors() {
    let mut source = FakeSource::new(64);
    let mut ix = filled(&mut source);
    ix.reshape(&[(Vec::new(), vec![NEW]), (vec![NEW], Vec::new())]);
    let steps = source.steps();
    ix.apply_with(keyed_again(), &mut source);
    assert_eq!(source.steps(), steps, "nothing embedded again");
    assert_eq!(ix.segments[0].docs.len(), 0);
    found_at_new_keys(&ix);
}

/// A deleted document and another one put in the same batch are no move: the new one is embedded.
#[test]
fn another_document_in_the_batch_is_embedded() {
    let mut source = FakeSource::new(64);
    let mut ix = filled(&mut source);
    let steps = source.steps();
    let other = Document::new().with("_id", 0).with("body", "otro texto");
    ix.apply_with([(vec![0], None), (vec![NEW, 0], Some(other))], &mut source);
    assert!(source.steps() > steps);
    let want = fake_vector("otro texto", AUTO_DIMS as usize);
    assert_eq!(ix.vector(&[NEW, 0], "body"), Some(&want[..]));
    assert_eq!(ix.len(), usize::from(N));
}
