//! 026 T342 (FR-093): the search in two steps over an `autoEmbed` field with
//! `candidateDimensions`: the graph takes its candidates with the first dimensions of each vector
//! and the second pass scores them with all of them.

use teseladb_bson::{Document, Value};

use super::super::*;
use crate::definition::graph::CANDIDATE_DIMENSIONS;
use crate::definition::{
    CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use crate::embed_source::testing::{FakeSource, fake_vector};
use crate::segment::hnsw::{Hnsw, Rerank};
use crate::vector::{Quantization, Similarity};
use crate::vector_indexer::VectorIndexer;

const MODEL: &str = "teseladb/test-nested-dims";
/// The model's dimensions.
const DIMS: usize = 8;
/// Its shorter Matryoshka dimension.
const SHORT: usize = 2;

/// Thirty vectors whose first two components are all alike: only the rest tells them apart.
fn alike() -> Vec<Option<Vec<f32>>> {
    (0..30)
        .map(|i| {
            let x = i as f32 / 30.0;
            Some(vec![0.6, 0.8, x, 1.0 - x, x * x, 0.5, -x, 0.25])
        })
        .collect()
}

#[test]
fn the_graph_ranks_with_the_first_dimensions_and_the_second_pass_scores_with_all() {
    let vectors = alike();
    let space = (Similarity::Euclidean, Quantization::None);
    let g = Hnsw::build_prefixed(DIMS, space, Default::default(), Some(SHORT), vectors.clone());
    assert_eq!(g.candidate_dims(), Some(SHORT));
    let target = 21;
    let q = vectors[target].clone().expect("a vector");
    // Every vector is alike in its first two components: with all of them ranked, the second
    // pass finds the nearest whole vector and gives its whole score.
    let all = Rerank { oversampling: 30, rescore: true };
    let got = g.candidates_with(&q, 1, |_| true, all);
    assert_eq!(got.len(), 30);
    assert_eq!((got[0].doc, got[0].score), (target as u32, 1.0));
    for c in &got[1..] {
        let whole = vectors[c.doc as usize].as_deref().expect("a vector");
        assert_eq!(c.score, Similarity::Euclidean.score(whole, &q));
        assert!(c.score < 1.0);
    }
    // Without the second pass every candidate keeps the score of its first two components.
    let first = g.candidates_with(&q, 1, |_| true, Rerank { oversampling: 30, rescore: false });
    assert!(first.iter().all(|c| c.score == 1.0), "{first:?}");
    // A graph without `candidateDimensions` ranks with every component.
    let whole = Hnsw::build_prefixed(DIMS, space, Default::default(), None, vectors);
    assert_eq!(whole.candidate_dims(), None);
    let got = whole.candidates_with(&q, 1, |_| true, Rerank::defaults(Quantization::None));
    assert_eq!((got[0].doc, got[0].score), (target as u32, 1.0));
}

/// An index whose `autoEmbed` field `body` has `numDimensions` 8 and, when given,
/// `candidateDimensions`, over the model with the Matryoshka dimension 2.
fn index(short: Option<i32>, texts: &[&str]) -> VectorIndexer {
    let mut auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", MODEL)
        .with("modality", MODALITY_TEXT)
        .with("numDimensions", DIMS as i32)
        .with("similarity", "euclidean");
    if let Some(n) = short {
        auto.push(CANDIDATE_DIMENSIONS, n);
    }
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
    let def =
        VectorDefinition::parse_with(&Document::new().with("fields", fields), &ctx).expect("valid");
    let mut ix = VectorIndexer::new(def);
    let changes = texts.iter().enumerate().map(|(i, t)| {
        let doc = Document::new().with("_id", i as i32).with("body", *t);
        (vec![i as u8], Some(doc))
    });
    ix.apply_with(changes, &mut FakeSource::new(64));
    ix
}

#[test]
fn an_auto_embed_field_with_candidate_dimensions_searches_in_two_steps() {
    let texts = ["gato negro", "perro blanco", "pájaro azul", "pez rojo", "gato blanco"];
    let two = index(Some(SHORT as i32), &texts);
    assert_eq!(two.candidate_dims("body"), Some(SHORT));
    assert_eq!(index(None, &texts).candidate_dims("body"), None);
    for (i, t) in texts.iter().enumerate() {
        let d = Document::new()
            .with("index", "ve")
            .with("path", "body")
            .with("query", Document::new().with("text", *t))
            .with("numCandidates", texts.len() as i32)
            .with("limit", 1);
        let mut q = VectorQuery::parse(&d).expect("valid");
        q.vector = fake_vector(t, DIMS);
        let got = two.search(&q).expect("runs");
        // The second pass gives the score of the whole vector: 1 for the text itself.
        assert_eq!(got.len(), 1, "{t}");
        assert_eq!((got[0].key.clone(), got[0].score), (vec![i as u8], 1.0), "{t}");
    }
}
