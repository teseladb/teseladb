//! `indexingMethod: "flat"` (026 FR-074): an index with no graph that compares all its vectors.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::floats;
use super::options::spread;

fn definition(method: &str) -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 8)
        .with("similarity", "euclidean")
        .with("indexingMethod", method);
    let filter = Document::new().with("type", "filter").with("path", "_id");
    let fields = vec![Value::Document(vector), Value::Document(filter)];
    VectorDefinition::parse(&Document::new().with("fields", Value::Array(fields))).expect("valid")
}

fn found(ix: &VectorIndexer, edit: impl FnOnce(&mut Document)) -> Vec<(Value, f32)> {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[0.25; 8]))
        .with("limit", 5);
    edit(&mut d);
    let q = VectorQuery::parse(&d).expect("valid");
    let all = ix.search(&q).expect("runs");
    all.into_iter().map(|f| (f.doc.get("_id").cloned().unwrap_or(Value::Null), f.score)).collect()
}

#[test]
fn a_flat_index_links_no_vector_and_finds_the_exact_nearest_with_few_candidates() {
    let mut ix = VectorIndexer::new(definition(crate::definition::graph::METHOD_FLAT));
    ix.apply(spread(400));
    let nodes = &ix.segments[0].graphs[0].hnsw;
    assert!(nodes.params().flat);
    assert_eq!(nodes.widest_node(), 0, "no graph");
    assert_eq!(nodes.vectors().len(), 400);
    let exact = found(&ix, |d| d.push("exact", true));
    // One candidate asked for, and still every vector is compared.
    let approximate = found(&ix, |d| d.push("numCandidates", 5));
    assert_eq!(approximate, exact);
    assert_eq!(exact.len(), 5);
    // The prefilter leaves documents out as on a graph.
    let filtered = found(&ix, |d| {
        d.push("numCandidates", 5);
        d.push("filter", Document::new().with("_id", Document::new().with("$gte", 200)));
    });
    assert!(filtered.iter().all(|(id, _)| matches!(id, Value::Int32(n) if *n >= 200)));
    assert_eq!(filtered.len(), 5);
    // The same as an index with a graph searched exactly.
    let mut graph = VectorIndexer::new(definition(crate::definition::graph::METHOD_HNSW));
    graph.apply(spread(400));
    assert!(!graph.segments[0].graphs[0].hnsw.params().flat);
    assert_eq!(found(&graph, |d| d.push("exact", true)), exact);
}

#[test]
fn a_flat_index_keeps_its_method_through_changes_and_its_files() {
    let def = definition(crate::definition::graph::METHOD_FLAT);
    let mut ix = VectorIndexer::new(def.clone());
    ix.apply(spread(60));
    // Deletes leave tombstones and the segment is built again without a graph.
    ix.apply((0..30u32).map(|i| (i.to_be_bytes().to_vec(), None)));
    assert!(ix.segments[0].graphs[0].hnsw.params().flat);
    assert_eq!(found(&ix, |d| d.push("numCandidates", 5)), found(&ix, |d| d.push("exact", true)));
    let files = ix.dump(teseladb_keys::Hlc { physical: 3, logical: 1 });
    let loaded = VectorIndexer::load(def, &files).expect("loads");
    assert!(loaded.segments[0].graphs[0].hnsw.params().flat);
    // A graph section of a flat field says so.
    let params = GraphParams { flat: true, ..GraphParams::default() };
    let vectors = vec![Some(vec![1.0, 0.0]), Some(vec![0.0, 1.0]), None];
    let g = Hnsw::build_with(2, (Similarity::Euclidean, Quantization::None), params, vectors);
    let read = Hnsw::decode(&g.encode()).expect("decodes");
    assert!(read.params().flat);
    assert_eq!(read.widest_node(), 0);
    let near = read.candidates(&[1.0, 0.1], 1, |_| true);
    assert_eq!(near.iter().map(|s| s.doc).collect::<Vec<_>>(), [0, 1]);
}
