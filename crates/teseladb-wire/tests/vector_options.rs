//! Options of a vector index and of `$vectorSearch` through the commands (026 T195 to T199):
//! `storedSource` and `returnStoredSource` (FR-076).

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};

const DB: &str = "t";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

/// A node with collection `c` of `docs` and vector index `vi` of `definition`.
fn node(docs: Vec<Document>, definition: Document) -> Mem {
    let mut m = Mem::new();
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
    let index = Document::new()
        .with("name", "vi")
        .with("type", "vectorSearch")
        .with("definition", definition);
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    m
}

fn vector_field() -> Document {
    Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean")
}

fn plain_docs() -> Vec<Document> {
    (1..=4)
        .map(|i| {
            doc(&[
                ("_id", i.into()),
                ("v", floats(&[f64::from(i), 0.0])),
                ("g", format!("g{i}").as_str().into()),
                ("n", i.into()),
            ])
        })
        .collect()
}

/// The reply of `aggregate` on `c` with `stage` first.
fn aggregate(m: &mut Mem, stage: Document) -> Document {
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![Document::new().with("$vectorSearch", stage)]))
        .with("cursor", Document::new());
    m.run(DB, cmd)
}

fn batch(r: &Document) -> Vec<Document> {
    match field(r, "cursor.firstBatch") {
        Value::Array(items) => items
            .iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

fn search(edit: impl FnOnce(Document) -> Document) -> Document {
    edit(
        Document::new()
            .with("index", "vi")
            .with("path", "v")
            .with("queryVector", floats(&[0.0, 0.0]))
            .with("numCandidates", 10)
            .with("limit", 2),
    )
}

#[test]
fn return_stored_source_gives_what_the_index_keeps() {
    let include = Document::new().with("include", Value::Array(vec!["g".into()]));
    let definition =
        Document::new().with("fields", arr(vec![vector_field()])).with("storedSource", include);
    let mut m = node(plain_docs(), definition);
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    let got = batch(&r);
    let want = vec![
        doc(&[("_id", 1.into()), ("g", "g1".into())]),
        doc(&[("_id", 2.into()), ("g", "g2".into())]),
    ];
    assert_eq!(got, want, "{r:?}");
    let whole = batch(&aggregate(&mut m, search(|d| d)));
    assert_eq!(whole[0].get("n"), Some(&Value::Int32(1)));
}

/// An index made on a view keeps the documents as the view gives them; on the collection the
/// stored source is still the index's, not the collection's document.
#[test]
fn return_stored_source_of_an_index_on_a_view_is_the_view_document() {
    let mut m = Mem::new();
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(plain_docs())));
    let set = Document::new().with("$set", Document::new().with("g", "seen"));
    let view =
        Document::new().with("create", "vw").with("viewOn", "c").with("pipeline", arr(vec![set]));
    assert_eq!(m.run(DB, view).get("ok"), Some(&Value::Double(1.0)));
    let include = Document::new().with("include", Value::Array(vec!["g".into()]));
    let definition =
        Document::new().with("fields", arr(vec![vector_field()])).with("storedSource", include);
    let index = Document::new()
        .with("name", "vi")
        .with("type", "vectorSearch")
        .with("definition", definition);
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "vw").with("indexes", arr(vec![index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    let want = vec![
        doc(&[("_id", 1.into()), ("g", "seen".into())]),
        doc(&[("_id", 2.into()), ("g", "seen".into())]),
    ];
    assert_eq!(batch(&r), want, "{r:?}");
}

/// `explain` of `aggregate` on `c` with `stage` first, at `verbosity`.
fn explain(m: &mut Mem, stage: Document, verbosity: &str) -> Document {
    let aggregate = Document::new()
        .with("aggregate", "c")
        .with("pipeline", arr(vec![Document::new().with("$vectorSearch", stage)]))
        .with("cursor", Document::new());
    let r = m.run(DB, Document::new().with("explain", aggregate).with("verbosity", verbosity));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    r
}

/// The value of `name` anywhere in `r`.
fn find(r: &Value, name: &str) -> Option<Value> {
    match r {
        Value::Document(d) => {
            d.get(name).cloned().or_else(|| d.iter().find_map(|(_, v)| find(v, name)))
        }
        Value::Array(items) => items.iter().find_map(|v| find(v, name)),
        _ => None,
    }
}

#[test]
fn explain_traces_the_documents_it_is_asked_for() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let ids = Value::Array(vec![1.into(), 4.into(), 99.into()]);
    let stage = search(|d| d.with("explainOptions", Document::new().with("traceDocumentIds", ids)));
    let r = explain(&mut m, stage.clone(), "executionStats");
    let Some(Value::Array(trace)) = find(&Value::Document(r.clone()), "vectorTracing") else {
        panic!("no vectorTracing: {r:?}")
    };
    let of = |i: usize, k: &str| match &trace[i] {
        Value::Document(d) => d.get(k).cloned(),
        other => panic!("{other:?}"),
    };
    assert_eq!(of(0, "documentId"), Some(Value::Int32(1)));
    // The reference's fields and words (the reference search server 1.70.6, 026 T203).
    assert_eq!(of(0, "visited"), Some(Value::Boolean(true)));
    assert_eq!(of(0, "dropReason"), None);
    assert_eq!(of(0, "returned"), None);
    assert_eq!(of(1, "dropReason"), Some(Value::from("LimitCap")));
    assert_eq!(of(2, "dropReason"), Some(Value::from("NOT_FOUND")));
    // `queryPlanner` runs nothing and traces nothing.
    let planned = explain(&mut m, stage, "queryPlanner");
    assert!(find(&Value::Document(planned), "vectorTracing").is_none());
}

#[test]
fn a_nested_index_scores_each_document_by_its_elements() {
    let section = |x: f64, page: i32| {
        Value::Document(Document::new().with("v", floats(&[x, 0.0])).with("page", page))
    };
    let docs = vec![
        doc(&[
            ("_id", 1.into()),
            ("kind", "a".into()),
            ("s", Value::Array(vec![section(0.0, 1), section(9.0, 2)])),
        ]),
        doc(&[("_id", 2.into()), ("kind", "b".into()), ("s", Value::Array(vec![section(0.5, 3)]))]),
    ];
    let fields = vec![
        Document::new()
            .with("type", "vector")
            .with("path", "s.v")
            .with("numDimensions", 2)
            .with("similarity", "euclidean"),
        Document::new().with("type", "filter").with("path", "s.page"),
        Document::new().with("type", "filter").with("path", "kind"),
    ];
    let definition = Document::new().with("fields", arr(fields)).with("nestedRoot", "s");
    let mut m = node(docs, definition);
    let nested = |d: Document| d.with("path", "s.v");
    let base = Document::new()
        .with("index", "vi")
        .with("queryVector", floats(&[0.0, 0.0]))
        .with("numCandidates", 10)
        .with("limit", 5);
    let ids = |r: &Document| -> Vec<Value> {
        batch(r).iter().map(|d| d.get("_id").cloned().unwrap_or(Value::Null)).collect()
    };
    let all = aggregate(&mut m, nested(base.clone()));
    assert_eq!(ids(&all), vec![Value::Int32(1), Value::Int32(2)], "{all:?}");
    let avg = nested(base.clone()).with("nestedOptions", Document::new().with("scoreMode", "avg"));
    assert_eq!(ids(&aggregate(&mut m, avg)), vec![Value::Int32(2), Value::Int32(1)]);
    let page = nested(base.clone()).with("filter", Document::new().with("s.page", 3));
    assert_eq!(ids(&aggregate(&mut m, page)), vec![Value::Int32(2)]);
    let parent = nested(base).with("parentFilter", Document::new().with("kind", "a"));
    assert_eq!(ids(&aggregate(&mut m, parent)), vec![Value::Int32(1)]);
}

/// `explainOptions` outside `explain` is the reference search server's error, code 8 (1.70.6,
/// 026 T203); `explain` still traces.
#[test]
fn explain_options_outside_explain_is_refused() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let ids = Value::Array(vec![1.into()]);
    let stage = search(|d| d.with("explainOptions", Document::new().with("traceDocumentIds", ids)));
    let (code, msg) = refusal(&aggregate(&mut m, stage.clone()));
    assert_eq!(code, "UnknownError", "{msg}");
    assert!(
        msg.ends_with(":: caused by :: Query must be run in explain mode, because 'explainOptions' are present."),
        "{msg}"
    );
    let r = explain(&mut m, stage, "executionStats");
    assert!(find(&Value::Document(r.clone()), "vectorTracing").is_some(), "{r:?}");
}

/// Without `nestedRoot`, `parentFilter` filters the documents as `filter` does (the reference
/// search server 1.70.6, 026 T203).
#[test]
fn parent_filter_without_nested_root_filters_the_documents() {
    let fields = vec![vector_field(), Document::new().with("type", "filter").with("path", "g")];
    let mut m = node(plain_docs(), Document::new().with("fields", arr(fields)));
    let r = aggregate(&mut m, search(|d| d.with("parentFilter", Document::new().with("g", "g3"))));
    let ids: Vec<Option<Value>> = batch(&r).iter().map(|d| d.get("_id").cloned()).collect();
    assert_eq!(ids, vec![Some(Value::Int32(3))], "{r:?}");
}

#[test]
fn search_node_preference_is_accepted_and_changes_nothing() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let plain = batch(&aggregate(&mut m, search(|d| d)));
    let pref = Document::new().with("key", "node-b");
    let with = batch(&aggregate(&mut m, search(|d| d.with("searchNodePreference", pref))));
    assert_eq!(with, plain);
}

/// The code and message of a refused `aggregate`.
fn refusal(r: &Document) -> (String, String) {
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    let name = match r.get("codeName") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("{other:?}"),
    };
    let msg = match r.get("errmsg") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("{other:?}"),
    };
    (name, msg)
}

/// The options TeselaDB adds to `$vectorSearch` are `BadValue` when they are wrong (026
/// `contracts/embed-index.md`); the errors the reference search server also gives stay its code 8.
#[test]
fn an_extension_option_error_is_bad_value_and_a_reference_error_is_code_8() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let exact = |name: &str, value: Value| {
        Document::new()
            .with("index", "vi")
            .with("path", "v")
            .with("queryVector", floats(&[0.0, 0.0]))
            .with("exact", true)
            .with("limit", 2)
            .with(name, value)
    };
    for (name, value) in [("oversampling", Value::Int32(2)), ("rescore", Value::Boolean(true))] {
        let (code, msg) = refusal(&aggregate(&mut m, exact(name, value)));
        assert_eq!(code, "BadValue", "{msg}");
        assert!(msg.contains("must be omitted when \"exact\" is set to true"), "{msg}");
    }
    let range = search(|d| d.with("oversampling", 0));
    assert_eq!(refusal(&aggregate(&mut m, range)).0, "BadValue");
    let candidates = search(|d| d.with("numCandidates", 0));
    assert_eq!(refusal(&aggregate(&mut m, candidates)).0, "UnknownError");
}

/// What the native SQL asks of a vector index (026 FR-043, FR-054): the keys of the nearest
/// documents in a span, the path a query reads and the mark the segments embedded up to; a missing
/// index fails, and one of type `search` is no vector index.
#[test]
fn the_sql_reads_a_vector_index_by_keys_path_and_mark() {
    use teseladb_meta::catalog::Namespace;
    use teseladb_wire::commands::search_ops::{embedded_mark, vector_keys, vector_path};
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let text_index = Document::new().with("name", "ti").with(
        "definition",
        Document::new().with("mappings", Document::new().with("dynamic", true)),
    );
    let made = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![text_index])),
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    // The index is built once a query reads it.
    assert_eq!(batch(&aggregate(&mut m, search(|d| d))).len(), 2);
    let shared = std::mem::take(&mut m.shared);
    let ns = Namespace { db: DB.into(), coll: "c".into() };
    let everything: (&[u8], &[u8]) = (&[], &[0xff; 8]);
    let keys = vector_keys(&mut m, &shared, &ns, &search(|d| d), (everything, &|_| true)).unwrap();
    assert_eq!(keys.len(), 2, "the two nearest documents");
    let none = vector_keys(&mut m, &shared, &ns, &search(|d| d), (everything, &|_| false));
    assert!(none.unwrap().is_empty(), "none accepted");
    let gone = search(|d| d.with("index", "nope"));
    let e = vector_keys(&mut m, &shared, &ns, &gone, (everything, &|_| true)).unwrap_err();
    assert_eq!(e.errmsg, "no vector search index nope on t.c");
    let text = search(|d| d.with("index", "ti"));
    assert!(vector_keys(&mut m, &shared, &ns, &text, (everything, &|_| true)).is_err());
    let bad = Document::new().with("index", "vi");
    assert!(vector_keys(&mut m, &shared, &ns, &bad, (everything, &|_| true)).is_err());
    assert_eq!(vector_path(&mut m, &ns, "vi", false).unwrap(), "v");
    assert_eq!(vector_path(&mut m, &ns, "vi", true).unwrap(), "v", "no text field: the vector");
    assert_eq!(vector_path(&mut m, &ns, "ti", false).unwrap(), "", "not a vector index");
    let missing = Namespace { db: DB.into(), coll: "none".into() };
    assert_eq!(vector_path(&mut m, &missing, "vi", false).unwrap(), "");
    assert!(embedded_mark(&mut m, &shared, &ns, "vi").is_some(), "the segments this node built");
    assert_eq!(embedded_mark(&mut m, &shared, &ns, "nope"), None);
    assert_eq!(embedded_mark(&mut m, &shared, &missing, "vi"), None);
    m.shared = shared;
}

#[test]
fn return_stored_source_on_an_index_without_it_is_refused() {
    let mut m = node(plain_docs(), Document::new().with("fields", arr(vec![vector_field()])));
    let r = aggregate(&mut m, search(|d| d.with("returnStoredSource", true)));
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    let Some(Value::String(msg)) = r.get("errmsg") else { panic!("{r:?}") };
    assert!(msg.contains("storedSource is not configured for this index"), "{msg}");
}
