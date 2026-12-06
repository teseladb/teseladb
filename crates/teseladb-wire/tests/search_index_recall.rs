//! `searchIndexRecall` (026 FR-098, T348, `contracts/embed-index.md`): the recall of a vector index,
//! its approximate search against the exact one at the same mark, over the queries the command
//! gives or over a sample of the index's own vectors.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::actions::ActionType as A;
use teseladb_auth::authz::{Check, Requirement, Target};
use teseladb_auth::authz_rules::{Subject, check, has_rule};
use teseladb_auth::users::{RoleName, UserName};
use teseladb_bson::{Document, Value};
use teseladb_names::{MODEL_STATIC_MULTILINGUAL_1, SEARCH_INDEX_RECALL};
use teseladb_search::definition::{
    CatalogModel, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use teseladb_wire::commands::search_indexes::EmbedCatalog;

const DB: &str = "t";
/// Documents with a vector in the collection.
const WITH_VECTOR: usize = 40;

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

fn error(r: &Document) -> (i32, String) {
    match (r.get("code"), r.get("errmsg")) {
        (Some(Value::Int32(c)), Some(Value::String(m))) => (*c, m.clone()),
        _ => panic!("no error: {r:?}"),
    }
}

/// The vector of document `i`: spread over the sphere's first octant and beyond.
fn vector(i: usize) -> [f64; 3] {
    let x = i as f64;
    [(x * 0.37).sin(), (x * 0.11).cos(), (x * 0.07).sin() * 0.5]
}

/// A collection `c` with [`WITH_VECTOR`] documents with `v` and one without, and a `vectorSearch`
/// index `ve` over `v` with `quantization`, and a `search` index `default`.
fn node(quantization: Option<&str>) -> Mem {
    let mut m = Mem::new();
    m.now = 1_793_559_095_123;
    let mut docs: Vec<Document> = (0..WITH_VECTOR)
        .map(|i| doc(&[("_id", (i as i32).into()), ("v", floats(&vector(i)))]))
        .collect();
    docs.push(doc(&[("_id", 1000.into()), ("t", "sin vector".into())]));
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
    let mut v = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    if let Some(q) = quantization {
        v.push("quantization", q);
    }
    let ve = Document::new()
        .with("name", "ve")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![v])));
    let search = Document::new()
        .with("name", "default")
        .with("definition", Document::new().with("mappings", doc(&[("dynamic", true.into())])));
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![ve, search])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    m
}

fn recall_cmd(index: &str, edit: impl FnOnce(&mut Document)) -> Document {
    let mut cmd = Document::new().with(SEARCH_INDEX_RECALL, "c").with("index", index);
    edit(&mut cmd);
    cmd
}

/// `recall` and `perQuery` of an answer.
fn report(r: &Document) -> (f64, Vec<f64>) {
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let Value::Double(recall) = field(r, "recall") else { panic!("{r:?}") };
    let Value::Array(each) = field(r, "perQuery") else { panic!("{r:?}") };
    let each = each
        .iter()
        .map(|v| match v {
            Value::Double(x) => *x,
            other => panic!("{other:?}"),
        })
        .collect();
    (*recall, each)
}

fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len() as f64
}

#[test]
fn the_queries_given_give_their_recall_and_its_mean() {
    let mut m = node(None);
    let queries = Value::Array(vec![floats(&[0.2, 0.9, 0.1]), floats(&[-0.5, 0.3, 0.0])]);
    // With every document a candidate the approximate search finds what the exact one finds.
    let all = recall_cmd("ve", |c| {
        c.push("queries", queries.clone());
        c.push("limit", 5);
        c.push("numCandidates", WITH_VECTOR as i32);
    });
    assert_eq!(report(&m.run(DB, all)), (1.0, vec![1.0, 1.0]));
    // With a binary quantization and few candidates the recall is what each query found of the
    // exact search's documents, and the mean of those.
    let mut binary = node(Some("binary"));
    let few = recall_cmd("ve", |c| {
        c.push("queries", queries);
        c.push("limit", 10);
        c.push("numCandidates", 10);
    });
    let (recall, each) = report(&binary.run(DB, few));
    assert_eq!(each.len(), 2);
    for r in &each {
        assert!((0.0..=1.0).contains(r), "{each:?}");
        // Each recall is a count of the ten documents.
        assert_eq!((r * 10.0).round() / 10.0, *r, "{each:?}");
    }
    assert!((recall - mean(&each)).abs() < 1e-12, "{recall} {each:?}");
}

#[test]
fn a_sample_takes_the_vectors_of_the_index_itself() {
    let mut m = node(None);
    let sampled = |n: i32| {
        recall_cmd("ve", |c| {
            c.push("sample", n);
            c.push("limit", 3);
            c.push("numCandidates", WITH_VECTOR as i32);
        })
    };
    let (recall, each) = report(&m.run(DB, sampled(10)));
    assert_eq!((recall, each.len()), (1.0, 10));
    // A sample larger than the index takes each document with a vector once.
    let (_, each) = report(&m.run(DB, sampled(500)));
    assert_eq!(each.len(), WITH_VECTOR);
    // `limit` and `numCandidates` take their defaults: 10, and 20 times `limit`.
    let defaults = m.run(DB, recall_cmd("ve", |c| c.push("sample", 4)));
    assert_eq!(report(&defaults).1.len(), 4);
}

#[test]
fn queries_with_text_are_embedded_with_the_pinned_model() {
    let mut m = Mem::new();
    let model = |name: &str| CatalogModel {
        name: name.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: 256,
        matryoshka_dimensions: Vec::new(),
        max_tokens: Some(512),
        normalized: false,
    };
    m.embed_catalog = EmbedCatalog {
        models: vec![model(MODEL_STATIC_MULTILINGUAL_1)],
        provider_configured: false,
        inference_threads: false,
        pins: Vec::new(),
    };
    m.run(
        DB,
        Document::new().with("insert", "c").with("documents", arr(vec![doc(&[("_id", 1.into())])])),
    );
    let auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "t")
        .with("model", MODEL_STATIC_MULTILINGUAL_1)
        .with("modality", MODALITY_TEXT);
    let ae = Document::new()
        .with("name", "ae")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![auto])));
    m.run(DB, Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![ae])));
    let texts =
        Value::Array(vec![Value::from("gato negro"), Document::new().with("text", "perro").into()]);
    let r = m.run(DB, recall_cmd("ae", |c| c.push("queries", texts)));
    // The node the test runs has no embedder: it records the request and refuses it.
    assert_eq!(error(&r), (1, common::NO_EMBEDDER.to_owned()));
    assert_eq!(m.embedded, vec![(MODEL_STATIC_MULTILINGUAL_1.to_owned(), "gato negro".to_owned())]);
}

#[test]
fn an_index_that_is_not_a_vector_index_or_is_missing_is_refused() {
    let mut m = node(None);
    let sample = |c: &mut Document| c.push("sample", 3);
    assert_eq!(
        error(&m.run(DB, recall_cmd("default", sample))),
        (2, format!("{SEARCH_INDEX_RECALL} needs a vectorSearch index: default is a search index"))
    );
    assert_eq!(
        error(&m.run(DB, recall_cmd("nope", sample))),
        (27, "No index with name nope exists in namespace t.c".to_owned())
    );
    let other =
        Document::new().with(SEARCH_INDEX_RECALL, "zz").with("index", "ve").with("sample", 3);
    assert_eq!(error(&m.run(DB, other)).0, 26);
}

#[test]
fn its_arguments_are_checked() {
    let mut m = node(None);
    let cases: Vec<(Document, (i32, String))> = vec![
        (
            recall_cmd("ve", |_| {}),
            (2, "Exactly one of queries and sample must be present".to_owned()),
        ),
        (
            recall_cmd("ve", |c| {
                c.push("sample", 2);
                c.push("queries", Value::Array(vec![floats(&[1.0, 0.0, 0.0])]));
            }),
            (2, "Exactly one of queries and sample must be present".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("queries", Value::Array(Vec::new()))),
            (2, "\"queries\" cannot be empty".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("queries", Value::Array(vec![Value::Int32(3)]))),
            (2, "\"queries[0]\" must be a vector or a text".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("sample", 0)),
            (2, "\"sample\" must be within bounds [1..10000]".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("sample", 10_001)),
            (2, "\"sample\" must be within bounds [1..10000]".to_owned()),
        ),
        // The query's own checks, with the reference search server's code.
        (
            recall_cmd("ve", |c| {
                c.push("sample", 2);
                c.push("limit", 20);
                c.push("numCandidates", 10);
            }),
            (8, "limit should be less than or equal to numCandidates".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("queries", Value::Array(vec![floats(&[1.0])]))),
            (8, "vector field is indexed with 3 dimensions but queried with 1".to_owned()),
        ),
        (
            recall_cmd("ve", |c| {
                c.push("sample", 2);
                c.push("path", "w");
            }),
            (8, "w is not indexed as vector".to_owned()),
        ),
        (
            recall_cmd("ve", |c| c.push("other", 1)),
            (40415, format!("BSON field '{SEARCH_INDEX_RECALL}.other' is an unknown field.")),
        ),
    ];
    for (cmd, want) in cases {
        assert_eq!(error(&m.run(DB, cmd.clone())), want, "{cmd:?}");
    }
    let unnamed = Document::new().with(SEARCH_INDEX_RECALL, "c").with("sample", 2);
    assert_eq!(error(&m.run(DB, unnamed)).0, 40414);
}

#[test]
fn past_its_time_limit_it_fails() {
    let mut m = node(None);
    // The segments lag the mark the command reads at and cannot reach it within its time.
    m.changes_lag = 3;
    m.pauses_left = 1;
    let r = m.run(
        DB,
        recall_cmd("ve", |c| {
            c.push("sample", 3);
            c.push("maxTimeMS", 100);
        }),
    );
    assert_eq!(error(&r), (50, "operation exceeded time limit".to_owned()));
}

#[test]
fn it_needs_the_privileges_of_list_search_indexes_and_find() {
    assert!(has_rule(SEARCH_INDEX_RECALL));
    let user = UserName::new("ann", DB);
    let roles = [RoleName::new("reader", DB)];
    let cmd = recall_cmd("ve", |c| c.push("sample", 3));
    let got = check(SEARCH_INDEX_RECALL, DB, &cmd, &Subject { user: &user, roles: &roles });
    let want = Requirement::all(&Target::collection(DB, "c"), &[A::ListSearchIndexes, A::Find]);
    assert_eq!(got, Check::Needs(vec![want]));
    // `listCommands` shows it.
    let listed = Mem::new().run("admin", Document::new().with("listCommands", 1));
    assert!(matches!(
        field(&listed, &format!("commands.{SEARCH_INDEX_RECALL}")),
        Value::Document(_)
    ));
}
