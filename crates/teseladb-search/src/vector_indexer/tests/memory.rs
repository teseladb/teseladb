//! 026 T138 (FR-024, SC-008, 012 FR-013): the estimate of the memory of a `vectorSearch` index's segments, which
//! `teseladb_search_segment_bytes` shows and the node keeps within its part for segments: it counts each document
//! with its passages, grows with a large document and gives the bytes back when the document goes.

use teseladb_bson::Value;

use super::body;
use super::passages::{fixed16, words};
use crate::embed_source::testing::FakeSource;
use crate::vector_indexer::VectorIndexer;

#[test]
fn the_estimate_counts_the_documents_and_their_passages() {
    let mut ix = VectorIndexer::new(fixed16());
    let empty = ix.memory_bytes();
    let mut source = FakeSource::new(64);
    ix.apply_with([body(1, words(20).as_str())], &mut source);
    let small = ix.memory_bytes();
    assert!(small > empty, "{small} after one document, {empty} empty");
    // A text of a megabyte: the estimate counts its bytes at least once more.
    let text = "gato negro perro blanco ".repeat(1 << 16);
    ix.apply_with([body(2, text.as_str())], &mut source);
    let large = ix.memory_bytes();
    assert!(large >= small + text.len() as u64, "{large} with a text of {} bytes", text.len());
    // More passages for the same bytes count more.
    let mut cut = VectorIndexer::new(fixed16());
    cut.apply_with([body(1, words(400).as_str())], &mut source);
    let mut whole = VectorIndexer::new(super::auto_definition());
    whole.apply_with([body(1, words(400).as_str())], &mut source);
    assert!(cut.passages_indexed() > whole.passages_indexed());
    assert!(cut.memory_bytes() > whole.memory_bytes());
    // The document goes, and its bytes with it.
    ix.apply_with([(vec![2], None)], &mut source);
    assert!(
        ix.memory_bytes() < large - text.len() as u64,
        "{} after the delete",
        ix.memory_bytes()
    );
    // An index of `vector` fields counts its documents too.
    let mut plain = VectorIndexer::new(super::definition("cosine"));
    let before = plain.memory_bytes();
    let v = Value::Array(vec![Value::Double(1.0); 3]);
    plain.apply([(vec![1], Some(teseladb_bson::Document::new().with("v", v)))]);
    assert!(plain.memory_bytes() > before);
}
