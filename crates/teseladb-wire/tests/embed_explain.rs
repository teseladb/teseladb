//! `explain` of `$vectorSearch` with query text (026 FR-046, T106): the model of the field it
//! reads and, with `executionStats` or `allPlansExecution`, the embedding's time, whether the
//! query cache answered and the passages scored per range; with `queryPlanner` the text is not
//! embedded.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
use teseladb_search::definition::{
    CatalogModel, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use teseladb_wire::commands::search_indexes::EmbedCatalog;

const DB: &str = "t";
/// Dimensions of the test model.
const DIMENSIONS: usize = 4;
/// Milliseconds the test node takes to embed a text.
const EMBED_MS: u64 = 7;
const QUERY_PLANNER: &str = "queryPlanner";
const EXECUTION_STATS: &str = "executionStats";
const ALL_PLANS_EXECUTION: &str = "allPlansExecution";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

/// A node with collection `c`, a ready static model and index `ae` with an `autoEmbed` field
/// `t` of that model and a vector field `v`; it embeds every text in [`EMBED_MS`].
fn node() -> Mem {
    let mut m = Mem::new();
    m.now = 1_793_559_095_123;
    m.embed_catalog = EmbedCatalog {
        models: vec![CatalogModel {
            name: MODEL_STATIC_MULTILINGUAL_1.to_owned(),
            level: ModelLevel::Static,
            kind: ModelKind::Embedding,
            state: ModelState::Ready,
            dimensions: DIMENSIONS as i64,
            matryoshka_dimensions: Vec::new(),
            max_tokens: None,
            normalized: true,
        }],
        ..Default::default()
    };
    m.embed_answer = Some((vec![0.5; DIMENSIONS], EMBED_MS));
    let one =
        doc(&[("_id", 1.into()), ("t", "hola mundo".into()), ("v", floats(&[1.0, 0.0, 0.0]))]);
    let docs = Value::Array(vec![Value::Document(one)]);
    m.run(DB, Document::new().with("insert", "c").with("documents", docs));
    let auto_embed = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "t")
        .with("model", MODEL_STATIC_MULTILINGUAL_1)
        .with("modality", MODALITY_TEXT);
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let index = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![auto_embed, vector])));
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    m
}

/// `$vectorSearch` over index `ae` and `path` with `query` text or `queryVector`.
fn vector_search(path: &str, query: (&str, Value)) -> Document {
    Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", "ae")
            .with("path", path)
            .with(query.0, query.1)
            .with("numCandidates", 10)
            .with("limit", 5),
    )
}

fn text_query() -> Document {
    vector_search("t", ("query", Value::Document(Document::new().with("text", "gato negro"))))
}

/// `explain` of `aggregate` on `c` with `pipeline` at `verbosity`.
fn explain(m: &mut Mem, pipeline: Vec<Document>, verbosity: &str) -> Document {
    let aggregate = Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(pipeline))
        .with("cursor", Document::new());
    let r = m.run(DB, Document::new().with("explain", aggregate).with("verbosity", verbosity));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    r
}

/// The `$vectorSearch` stage of an explain reply, wherever the node's section lists it.
fn vector_stage(r: &Document) -> Document {
    fn find(v: &Value) -> Option<Document> {
        match v {
            Value::Document(d) if d.get("$vectorSearch").is_some() => Some(d.clone()),
            Value::Document(d) => d.iter().find_map(|(_, v)| find(v)),
            Value::Array(items) => items.iter().find_map(find),
            _ => None,
        }
    }
    find(&Value::Document(r.clone())).unwrap_or_else(|| panic!("no $vectorSearch stage: {r:?}"))
}

#[test]
fn query_planner_shows_the_model_without_embedding_the_text() {
    let mut m = node();
    let r = explain(&mut m, vec![text_query()], QUERY_PLANNER);
    let want = Document::new().with("model", MODEL_STATIC_MULTILINGUAL_1);
    assert_eq!(vector_stage(&r).get("embedding"), Some(&Value::Document(want)), "{r:?}");
    // No embedding ran: no provider received the text and no token was spent.
    assert!(m.embedded.is_empty(), "{:?}", m.embedded);
}

#[test]
fn execution_stats_show_the_time_the_cache_and_the_passages() {
    for verbosity in [EXECUTION_STATS, ALL_PLANS_EXECUTION] {
        let mut m = node();
        let r = explain(&mut m, vec![text_query()], verbosity);
        let want = Document::new()
            .with("model", MODEL_STATIC_MULTILINGUAL_1)
            .with("millis", Value::Int64(EMBED_MS as i64))
            .with("cacheHit", false)
            .with("passagesScored", Value::Array(Vec::new()));
        let stage = vector_stage(&r);
        assert_eq!(stage.get("embedding"), Some(&Value::Document(want)), "{verbosity}: {r:?}");
        assert!(stage.get("nReturned").is_some(), "{verbosity}: {r:?}");
        let asked = (MODEL_STATIC_MULTILINGUAL_1.to_owned(), "gato negro".to_owned());
        assert!(m.embedded.contains(&asked), "{verbosity}: {:?}", m.embedded);
    }
}

/// 026 FR-040 (T103): `cacheHit` says whether the core's cache of embedded queries gave the vector.
#[test]
fn execution_stats_show_a_hit_of_the_query_cache() {
    let mut m = node();
    m.embed_cache_hit = true;
    let r = explain(&mut m, vec![text_query()], EXECUTION_STATS);
    let Some(Value::Document(embedding)) = vector_stage(&r).get("embedding").cloned() else {
        panic!("{r:?}")
    };
    assert_eq!(embedding.get("cacheHit"), Some(&Value::Boolean(true)), "{r:?}");
}

#[test]
fn a_query_vector_has_no_embedding_line() {
    for verbosity in [QUERY_PLANNER, EXECUTION_STATS] {
        let mut m = node();
        let query = floats(&[1.0, 0.0, 0.0]);
        let r = explain(&mut m, vec![vector_search("v", ("queryVector", query))], verbosity);
        assert_eq!(vector_stage(&r).get("embedding"), None, "{verbosity}: {r:?}");
        assert!(m.embedded.is_empty(), "{verbosity}: {:?}", m.embedded);
    }
}

#[test]
fn a_failed_embedding_fails_the_explain_with_its_error() {
    let mut m = node();
    m.embed_answer = None;
    let aggregate = Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![text_query()]))
        .with("cursor", Document::new());
    let r =
        m.run(DB, Document::new().with("explain", aggregate).with("verbosity", EXECUTION_STATS));
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    let Some(Value::String(msg)) = r.get("errmsg") else { panic!("{r:?}") };
    assert!(msg.ends_with(common::NO_EMBEDDER), "{r:?}");
}
