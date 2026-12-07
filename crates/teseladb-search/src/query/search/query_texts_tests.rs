//! The `vectorSearch` operator of `$search` with query text (026 FR-038, FR-039, T102): the coordinator finds each
//! text with the field it reads, embeds it once and puts the vector in its place; the operator then scores the
//! vectors the index embedded for its documents.

use teseladb_bson::{Document, Value};

use super::*;
use crate::definition::{
    CatalogModel, Definition, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
    TYPE_AUTO_EMBED,
};

/// Dimensions of the test model.
const DIMS: i64 = 2;

/// A `search` index with an `autoEmbed` field `t` of a model of [`DIMS`] dimensions, a nested one at `n.t` and a
/// `knnVector` field `v`, holding documents 1, 2 and 3 with the vectors of `t` given.
fn index() -> MemIndex {
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let auto = || {
        Document::new()
            .with("type", TYPE_AUTO_EMBED)
            .with("model", model)
            .with("modality", MODALITY_TEXT)
    };
    let n =
        Document::new().with("type", "document").with("fields", Document::new().with("t", auto()));
    let v = Document::new()
        .with("type", "knnVector")
        .with("dimensions", DIMS)
        .with("similarity", "euclidean");
    let fields = Document::new().with("t", auto()).with("n", n).with("v", v);
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", false).with("fields", fields));
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: DIMS,
        matryoshka_dimensions: Vec::new(),
        max_tokens: Some(512),
        normalized: true,
    }];
    let ctx = EmbedContext {
        models: &models,
        provider_configured: false,
        inference_threads: false,
        encrypted_paths: &[],
    };
    let mut idx = MemIndex::new(Definition::parse_with(&def, &ctx).expect("valid"));
    for (key, vector) in [(1u8, [1.0f32, 0.0]), (2, [0.0, 1.0]), (3, [0.6, 0.8])] {
        idx.put(&[key], &Document::new().with("_id", i32::from(key)).with("t", "texto"))
            .expect("indexed");
        let passage = crate::embed_source::PassageVector {
            ordinal: 0,
            start: 0,
            end: 5,
            vector: vector.to_vec(),
        };
        idx.put_embedded(&[key], "t", vec![passage]);
    }
    idx
}

fn vector_search(path: &str, query: impl Into<Value>) -> Document {
    let args = Document::new()
        .with("path", path)
        .with("query", query)
        .with("limit", 2)
        .with("numCandidates", 5);
    Document::new().with("vectorSearch", args)
}

fn hits(idx: &MemIndex, spec: &Document) -> Result<Vec<(u8, f32)>, String> {
    run(idx, spec).map(|h| h.into_iter().map(|h| (h.key[0], h.score)).collect()).map_err(|e| e.0)
}

#[test]
fn finds_each_text_with_the_field_it_reads_in_the_order_of_the_query() {
    let idx = index();
    let compound = Document::new().with(
        "compound",
        Document::new().with(
            "should",
            Value::Array(vec![
                Value::Document(vector_search("t", "gato")),
                Value::Document(vector_search("n.t", Document::new().with("text", "perro"))),
                Value::Document(vector_search("v", "ignored: not an automatic embedding field")),
            ]),
        ),
    );
    let found = query_texts(idx.definition(), &compound);
    let got: Vec<(String, String, Option<i64>)> = found
        .iter()
        .map(|t| (t.field.source.clone(), t.text.text.clone(), t.field.dimensions))
        .collect();
    assert_eq!(
        got,
        vec![
            ("t".to_owned(), "gato".to_owned(), Some(DIMS)),
            ("n.t".to_owned(), "perro".to_owned(), Some(DIMS)),
        ]
    );
    assert_eq!(found[0].field.catalog_name(), teseladb_names::MODEL_STATIC_MULTILINGUAL_1);
}

/// The node that serves an index reads its definition as stored, without the catalog that checked it.
#[test]
fn a_stored_definition_reads_its_fields_without_the_catalog() {
    let stored = index().definition().normalized();
    assert!(Definition::parse(&stored).is_err(), "without a catalog the check refuses the model");
    let read = Definition::read(&stored).expect("as stored");
    let found = query_texts(&read, &vector_search("t", "gato"));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].field.dimensions, Some(DIMS));
}

#[test]
fn a_query_vector_given_with_the_text_is_left_to_the_operator_error() {
    let idx = index();
    let Some(Value::Document(args)) = vector_search("t", "gato").get("vectorSearch").cloned()
    else {
        panic!("an operator")
    };
    let both = args.with("queryVector", Value::Array(vec![1.into(), 0.into()]));
    let spec = Document::new().with("vectorSearch", both);
    assert!(query_texts(idx.definition(), &spec).is_empty());
    assert_eq!(
        hits(&idx, &spec).unwrap_err(),
        "Exactly one and only one of query and queryVector can be present"
    );
}

#[test]
fn the_embedded_query_scores_the_vectors_the_index_embedded() {
    let idx = index();
    let spec = vector_search("t", "gato");
    // Before the coordinator embeds the text the operator refuses to score.
    assert_eq!(hits(&idx, &spec).unwrap_err(), "query text of t is not embedded");
    let texts = query_texts(idx.definition(), &spec);
    assert_eq!(texts.len(), 1);
    let ready = with_query_vectors(idx.definition(), &spec, &[vec![1.0, 0.0]]);
    // dotProduct, as the definition fills it in for `float`: (1 + x) / 2 against [1, 0], [0, 1] and [0.6, 0.8].
    assert_eq!(hits(&idx, &ready), Ok(vec![(1, 1.0), (3, 0.8)]));
}

#[test]
fn a_query_vector_of_other_dimensions_is_refused() {
    let idx = index();
    let spec = vector_search("t", "gato");
    let ready = with_query_vectors(idx.definition(), &spec, &[vec![1.0, 0.0, 0.0]]);
    assert_eq!(
        hits(&idx, &ready).unwrap_err(),
        "autoEmbed field is indexed with 2 dimensions but queried with 3"
    );
}
