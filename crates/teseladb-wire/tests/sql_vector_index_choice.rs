//! The vector index a SQL top-k searches (026 FR-053, F019 of the 026 probe): a statement chooses a `READY` index when
//! it is planned, and a range that runs it later searches it only while this node can still query it. An index
//! dropped after the statement chose it, or one of the same field still building, makes the range rank its rows
//! exactly instead of failing the statement with `IndexNotFound` or «while in state INITIAL_SYNC».

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_meta::catalog::Namespace;
use teseladb_wire::commands::search_indexes::build_pending;
use teseladb_wire::commands::search_ops::{is_ready, vector_keys_if_ready};

const DB: &str = "t";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

/// A point of two dimensions.
fn point(x: f64) -> Value {
    Value::Array(vec![Value::Double(x), Value::Double(0.0)])
}

/// A node with a builder and a collection `c` of three documents with a vector `v`.
fn with_builder() -> Mem {
    let mut m = Mem::new();
    m.shared.lock().unwrap().search.set_background();
    let docs = (1..=3).map(|i| doc(&[("_id", i.into()), ("v", point(f64::from(i)))])).collect();
    let r = m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m
}

/// Creates `vectorSearch` index `name` on `v`.
fn create(m: &mut Mem, name: &str) {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean");
    let index = Document::new()
        .with("name", name)
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![vector])));
    let cmd = Document::new().with("createSearchIndexes", "c").with("indexes", arr(vec![index]));
    let r = m.run(DB, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
}

/// One pass of the builder, as the node's thread runs it.
fn build(m: &mut Mem) -> usize {
    let shared = std::mem::take(&mut m.shared);
    let built = build_pending(m, &shared).expect("pass");
    m.shared = shared;
    built
}

/// What a range of the whole collection reads by index `name` for the query at the origin.
fn range_keys(m: &mut Mem, name: &str) -> Result<Option<usize>, (i32, String)> {
    let spec = Document::new()
        .with("index", name)
        .with("path", "v")
        .with("queryVector", point(0.0))
        .with("numCandidates", 10)
        .with("limit", 10);
    let ns = Namespace { db: DB.to_owned(), coll: "c".to_owned() };
    let shared = std::mem::take(&mut m.shared);
    let all = |_: &[u8]| true;
    let found = vector_keys_if_ready(m, &shared, &ns, &spec, ((&[], &[]), &all));
    m.shared = shared;
    found.map(|keys| keys.map(|k| k.len())).map_err(|e| (e.code.code, e.errmsg))
}

/// Whether index `name` of `c` is one a statement chooses now.
fn chosen(m: &mut Mem, name: &str) -> bool {
    let r = m.run(DB, Document::new().with("listSearchIndexes", "c"));
    let Value::Array(all) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    assert!(!all.is_empty(), "{r:?}");
    let coll = m.catalog.collections.values().next().expect("c").id;
    let entries = m.indexes.search_of(coll).filter(|e| e.name == name).cloned().collect::<Vec<_>>();
    entries.iter().any(|e| is_ready(&m.shared, e))
}

#[test]
fn a_ready_index_is_searched() {
    let mut m = with_builder();
    create(&mut m, "vec");
    assert_eq!(build(&mut m), 1);
    assert!(chosen(&mut m, "vec"));
    assert_eq!(range_keys(&mut m, "vec"), Ok(Some(3)));
}

#[test]
fn an_index_still_building_when_the_range_runs_is_ranked_exactly() {
    let mut m = with_builder();
    create(&mut m, "vec");
    assert_eq!(build(&mut m), 1);
    // Another index on the same field, created after the statement was planned and not built yet.
    create(&mut m, "churn1_6");
    assert!(!chosen(&mut m, "churn1_6"), "a statement never chooses it");
    assert_eq!(range_keys(&mut m, "churn1_6"), Ok(None), "the range ranks exactly");
}

#[test]
fn an_index_dropped_after_the_statement_chose_it_is_ranked_exactly() {
    let mut m = with_builder();
    create(&mut m, "churn0_1");
    assert_eq!(build(&mut m), 1);
    assert!(chosen(&mut m, "churn0_1"), "the statement chooses it");
    let drop = Document::new().with("dropSearchIndex", "c").with("name", "churn0_1");
    let r = m.run(DB, drop);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(range_keys(&mut m, "churn0_1"), Ok(None), "the range ranks exactly");
}
