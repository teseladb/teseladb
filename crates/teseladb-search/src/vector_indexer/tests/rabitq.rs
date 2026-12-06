//! The campaign's switch of RaBitQ (026 FR-094, T343): a field with `quantization: "binary"` builds the graph
//! [`crate::vector::BINARY_BUILDS`] names, finds what an exact search finds, and a segment file keeps it.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::options::{nearest, spread};
use crate::vector::BINARY_BUILDS;

fn binary_definition() -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 8)
        .with("similarity", "euclidean")
        .with("quantization", Quantization::Binary.name());
    let fields = vec![Value::Document(vector)];
    VectorDefinition::parse(&Document::new().with("fields", Value::Array(fields))).expect("valid")
}

#[test]
fn a_binary_field_builds_what_the_switch_names() {
    let want = match cfg!(feature = "rabitq") {
        true => Quantization::Rabitq,
        false => Quantization::Binary,
    };
    assert_eq!(BINARY_BUILDS, want);
    let mut ix = VectorIndexer::new(binary_definition());
    ix.apply(spread(300));
    assert_eq!(ix.segments[0].graphs[0].hnsw.quantization(), BINARY_BUILDS);
    assert_eq!(nearest(&ix, false), nearest(&ix, true));
}

#[test]
fn a_segment_file_keeps_a_rabitq_graph() {
    let mut data = SegmentData::new(teseladb_types::GroupId(0), "i", 1);
    let values: Vec<Option<Vec<f32>>> =
        (0..40).map(|i| Some(vec![i as f32, (i * i % 11) as f32, 1.0])).collect();
    data.docs = (0..40u8)
        .map(|i| DocEntry { key: vec![i], ts: teseladb_keys::Hlc { physical: 1, logical: 0 } })
        .collect();
    data.stored = vec![None; 40];
    let (similarity, quantization) = (Similarity::Euclidean, Quantization::Rabitq);
    data.vectors.insert("e".into(), VectorData { dims: 3, similarity, quantization, values });
    let bytes = file::build(&data);
    let read = File::open(&bytes).expect("opens");
    let graph = read.vectors("e").expect("a graph");
    assert_eq!(graph.quantization(), Quantization::Rabitq);
    let q = [3.0, 9.0, 1.0];
    assert_eq!(graph.search(&q, 40, 3, |_| true).first().map(|s| s.doc), Some(3));
    assert_eq!(read.to_data().expect("reads"), data);
}
