//! An `autoEmbed` field with `candidateDimensions` (026 FR-093) keeps its graph through the segment file (026 FR-028,
//! FR-035): the file writes the segment's graph with the first dimensions it compares, and the index that reads the
//! file takes that graph, so neither links a passage again on the core.

use teseladb_bson::{Document, Value};

use super::super::*;
use super::{body, run};
use crate::definition::graph::CANDIDATE_DIMENSIONS;
use crate::definition::{
    CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use crate::embed_source::testing::{FakeSource, fake_vector};

const MODEL: &str = "teseladb/test-nested-dims";
/// The model's dimensions.
const DIMS: usize = 8;
/// Its shorter Matryoshka dimension, the field's `candidateDimensions`.
const SHORT: usize = 2;
/// Documents of the index.
const DOCS: i32 = 60;

/// An index whose `autoEmbed` field `body` has `numDimensions` 8 and `candidateDimensions` 2.
fn definition() -> VectorDefinition {
    let auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", MODALITY_TEXT)
        .with("numDimensions", DIMS as i32)
        .with("similarity", "euclidean")
        .with(CANDIDATE_DIMENSIONS, SHORT as i32);
    let models = [CatalogModel {
        name: MODEL.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: DIMS as i64,
        matryoshka_dimensions: vec![SHORT as i64],
        max_tokens: None,
        normalized: false,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    let fields = Value::Array(vec![Value::Document(auto)]);
    VectorDefinition::parse_with(&Document::new().with("fields", fields), &ctx).expect("valid")
}

/// The index with [`DOCS`] texts, linked in the reverse order of their keys: the graph's order is not the file's.
fn indexed() -> VectorIndexer {
    let mut ix = VectorIndexer::new(definition());
    let mut source = FakeSource::new(64);
    for i in (0..DOCS).rev() {
        ix.apply_with([body(i, format!("texto {i} palabra{}", i % 7))], &mut source);
    }
    ix
}

const MARK: teseladb_keys::Hlc = teseladb_keys::Hlc { physical: 3, logical: 1 };

/// A query of the graph with `text`'s vector over `body`.
fn near(text: &str) -> VectorQuery {
    let d = Document::new()
        .with("index", "ve")
        .with("path", "body")
        .with("query", Document::new().with("text", text))
        .with("numCandidates", 20)
        .with("limit", 5);
    let mut q = VectorQuery::parse(&d).expect("valid");
    q.vector = fake_vector(text, DIMS);
    q
}

/// Texts of the queries.
const TEXTS: [&str; 3] = ["texto 33 palabra5", "texto 8 palabra1", "texto 59 palabra3"];

/// 026 FR-028, FR-035, FR-093: the file of a segment whose field has `candidateDimensions` keeps the segment's graph,
/// renumbered, with the dimensions it compares, and an index reading the file takes that graph without linking a
/// passage. Before, the section kept no `candidateDimensions`: the writer linked a graph of every component over all
/// the passages on the core at each write of the file, and the reader, whose field compares two, linked them again.
#[test]
fn a_field_with_candidate_dimensions_keeps_its_graph_through_the_file() {
    let ix = indexed();
    assert_eq!(ix.candidate_dims("body"), Some(SHORT));
    let order: Vec<u32> = (0..DOCS as u32).rev().collect();
    let held = ix.segments[0].graphs[0].hnsw.renumbered(&order).expect("a permutation");
    let files = ix.dump(MARK);
    let file = File::open(&files[0].bytes).expect("a segment");
    let written = file.vectors("body").expect("a graph");
    assert_eq!(written.candidate_dims(), Some(SHORT), "the section keeps candidateDimensions");
    assert_eq!(written.encode(), held.encode(), "the file keeps the segment's graph");
    let loaded = VectorIndexer::load(definition(), &files).expect("loaded");
    let g = &loaded.segments[0].graphs[0].hnsw;
    assert_eq!(g.insertions(), 0, "no passage linked again");
    assert_eq!(g.candidate_dims(), Some(SHORT));
    for text in TEXTS {
        let found = run(&ix, &near(text));
        assert_eq!(found.len(), 5, "{text}");
        assert_eq!(run(&loaded, &near(text)), found, "{text}");
    }
}

/// 011 `segment-format.md`, 026 FR-093: a file of version 2, written before the graph section kept
/// `candidateDimensions` (its graph compares every component), still loads; the index links the field's graph again
/// with the first dimensions its definition gives, and finds what the index that wrote it finds. A version 2 file
/// whose section says it keeps them is damaged.
#[test]
fn a_file_without_candidate_dimensions_in_its_section_still_loads() {
    let ix = indexed();
    let files = ix.dump(MARK);
    let mut data = File::open(&files[0].bytes).expect("a segment").to_data().expect("its data");
    assert_eq!(data.candidate_dims.get("body"), Some(&SHORT));
    // A segment of version 2 keeps no candidateDimensions: one that says it does is damaged.
    let before = file::CANDIDATE_DIMS_VERSION - 1;
    assert!(File::open(&file::build_as_version(&data, before)).is_err());
    data.candidate_dims.clear();
    let old = file::build_as_version(&data, before);
    let opened = File::open(&old).expect("a segment of version 2");
    assert_eq!(opened.version, before);
    let section = opened.vectors("body").expect("a graph");
    assert_eq!(section.candidate_dims(), None, "a section as written before");
    let old_files = vec![crate::indexer::SegmentFile { bytes: old, ..files[0].clone() }];
    let loaded = VectorIndexer::load(definition(), &old_files).expect("loaded");
    assert_eq!(loaded.candidate_dims("body"), Some(SHORT));
    assert_eq!((loaded.len(), loaded.passages_indexed()), (ix.len(), ix.passages_indexed()));
    for text in TEXTS {
        assert_eq!(run(&loaded, &near(text)), run(&ix, &near(text)), "{text}");
    }
}
