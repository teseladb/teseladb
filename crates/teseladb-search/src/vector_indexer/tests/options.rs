//! `hnswOptions` of a vector field (026 FR-077): the graphs of the segments are built with them
//! and the segment files keep them.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::floats;
use crate::segment::hnsw::DEFAULT_EF_CONSTRUCTION;

/// A definition of one `vector` field `v` of 8 dimensions with `extra` options.
fn definition_with(extra: impl FnOnce(Document) -> Document) -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 8)
        .with("similarity", "euclidean");
    let fields = vec![Value::Document(extra(vector))];
    VectorDefinition::parse(&Document::new().with("fields", Value::Array(fields))).expect("valid")
}

fn hnsw_options(max_edges: i32, candidates: i32) -> Document {
    Document::new().with("maxEdges", max_edges).with("numEdgeCandidates", candidates)
}

/// `n` documents with deterministic vectors of 8 dimensions.
pub(super) fn spread(n: u32) -> Vec<(Vec<u8>, Option<Document>)> {
    (0..n)
        .map(|i| {
            let x = |k: u32| f64::from((i * 7919 + k * 104_729) % 1000) / 1000.0;
            let v: Vec<f64> = (0..8).map(x).collect();
            let doc = Document::new().with("_id", i as i32).with("v", floats(&v));
            (i.to_be_bytes().to_vec(), Some(doc))
        })
        .collect()
}

pub(super) fn nearest(ix: &VectorIndexer, exact: bool) -> Vec<Value> {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[0.5; 8]))
        .with("limit", 10);
    if exact {
        d.push("exact", true);
    } else {
        d.push("numCandidates", 200);
    }
    let q = VectorQuery::parse(&d).expect("valid");
    ix.search(&q).expect("runs").into_iter().filter_map(|f| f.doc.get("_id").cloned()).collect()
}

#[test]
fn the_graphs_take_max_edges_and_num_edge_candidates_of_the_definition() {
    let mut plain = VectorIndexer::new(definition_with(|d| d));
    plain.apply(spread(300));
    assert_eq!(plain.segments[0].graphs[0].hnsw.params(), GraphParams::default());
    assert_eq!(
        GraphParams::default(),
        GraphParams {
            max_edges: 16,
            num_edge_candidates: DEFAULT_EF_CONSTRUCTION,
            ..GraphParams::default()
        }
    );
    assert!(plain.segments[0].graphs[0].hnsw.widest_node() <= 2 * 16);

    for (edges, candidates) in [(16, 100), (24, 400), (64, 3200)] {
        let def = definition_with(|d| d.with("hnswOptions", hnsw_options(edges, candidates)));
        let mut ix = VectorIndexer::new(def);
        ix.apply(spread(300));
        let g = &ix.segments[0].graphs[0].hnsw;
        let want = GraphParams {
            max_edges: edges as usize,
            num_edge_candidates: candidates as usize,
            ..GraphParams::default()
        };
        assert_eq!(g.params(), want);
        assert!(g.widest_node() <= 2 * edges as usize, "{edges}: {}", g.widest_node());
        // Every setting finds the nearest documents of an exact search here.
        assert_eq!(nearest(&ix, false), nearest(&ix, true), "{edges}, {candidates}");
    }
}

#[test]
fn a_segment_file_keeps_the_graph_parameters() {
    let def = definition_with(|d| d.with("hnswOptions", hnsw_options(32, 800)));
    let mut ix = VectorIndexer::new(def.clone());
    ix.apply(spread(50));
    let files = ix.dump(teseladb_keys::Hlc { physical: 3, logical: 1 });
    let want = GraphParams { max_edges: 32, num_edge_candidates: 800, ..GraphParams::default() };
    // A `vector` field's vectors are read again from the documents: loaded again, the index
    // builds its graphs with the definition's parameters.
    let loaded = VectorIndexer::load(def, &files).expect("loads");
    assert_eq!(loaded.segments[0].graphs[0].hnsw.params(), want);

    // A field whose vectors the file holds keeps them in its graph section.
    let mut data = SegmentData::new(teseladb_types::GroupId(0), "i", 1);
    let values: Vec<Option<Vec<f32>>> = (0..6).map(|i| Some(vec![i as f32, 1.0])).collect();
    data.docs = (0..6u8)
        .map(|i| DocEntry { key: vec![i], ts: teseladb_keys::Hlc { physical: 1, logical: 0 } })
        .collect();
    data.stored = vec![None; 6];
    let (similarity, quantization) = (Similarity::Euclidean, Quantization::None);
    data.vectors.insert("e".into(), VectorData { dims: 2, similarity, quantization, values });
    data.graphs.insert("e".into(), want);
    let bytes = file::build(&data);
    let read = File::open(&bytes).expect("opens");
    assert_eq!(read.vectors("e").expect("a graph").params(), want);
    assert_eq!(read.to_data().expect("reads"), data);
    // The defaults are not listed.
    data.graphs.clear();
    let bytes = file::build(&data);
    assert!(File::open(&bytes).expect("opens").to_data().expect("reads").graphs.is_empty());
}

#[test]
fn a_graph_section_written_before_the_candidates_reads_with_the_default() {
    let vectors: Vec<Option<Vec<f32>>> =
        (0..20).map(|i| Some(vec![i as f32, (i * i) as f32 % 7.0])).collect();
    let params = GraphParams { max_edges: 20, num_edge_candidates: 300, ..GraphParams::default() };
    let space = (Similarity::Euclidean, Quantization::None);
    let g = Hnsw::build_with(2, space, params, vectors);
    let bytes = g.encode();
    assert_eq!(Hnsw::decode(&bytes).expect("decodes").params(), params);
    assert!(!Hnsw::decode(&bytes).expect("decodes").params().flat);
    let older = &bytes[..bytes.len() - 2];
    let read = Hnsw::decode(older).expect("decodes");
    assert_eq!(
        read.params(),
        GraphParams { max_edges: 20, num_edge_candidates: 100, ..GraphParams::default() }
    );
    assert_eq!(read.vectors(), g.vectors());
}
