//! F009 and F010 of the probador (011 FR-031, 026 FR-041): a `$search` reads its hits from the index and, later, the
//! documents of those hits a batch at a time. The documents are those of the versions the index matched: a write
//! applied to the index between the two reads (by another query that brings the index up to a later mark) neither
//! empties a hit (F009: a deleted document came out as `{}` with its score) nor gives a hit the newer version of its
//! document, which no longer matches the query (F010: `t998q0` found document 998 at version 1).

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_meta::catalog::Namespace;
use teseladb_wire::commands::search_ops::{documents, ranked};

const DB: &str = "t";

fn parse(json: &str) -> Document {
    extjson::parse(json).expect("JSON")
}

fn run_ok(m: &mut Mem, cmd: &str) -> Document {
    let r = m.run(DB, parse(cmd));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
    r
}

/// Documents 1 to 4, each with the token of its first version, and a `search` index over `text`.
fn corpus() -> Mem {
    let mut m = Mem::new();
    run_ok(
        &mut m,
        r#"{"insert": "c", "documents": [{"_id": 1, "text": "uno t1q0", "v": [1.0, 0.0]},
            {"_id": 2, "text": "dos t2q0", "v": [0.9, 0.1]}, {"_id": 3, "text": "tres t3q0", "v": [0.8, 0.2]},
            {"_id": 4, "text": "cuatro t4q0", "v": [0.0, 1.0]}]}"#,
    );
    run_ok(
        &mut m,
        r#"{"createSearchIndexes": "c", "indexes": [{"name": "s", "definition":
            {"mappings": {"dynamic": false, "fields": {"text": {"type": "string"},
            "v": {"type": "knnVector", "dimensions": 2, "similarity": "euclidean"}}}}}]}"#,
    );
    // A first search builds the index at the mark of these writes.
    run_ok(&mut m, &search_cmd("t1q0"));
    m
}

fn spec(query: &str) -> Document {
    let text = doc(&[("path", "text".into()), ("query", query.into())]);
    doc(&[("index", "s".into()), ("text", text.into())])
}

fn search_cmd(query: &str) -> String {
    format!(
        r#"{{"aggregate": "c", "pipeline": [{{"$search": {{"index": "s", "text": {{"path": "text",
            "query": "{query}"}}}}}}], "cursor": {{}}}}"#
    )
}

/// The hits of `query`, read from the index, and their documents read after `between` ran.
fn hits_then_documents(m: &mut Mem, query: &str, between: &[&str]) -> Vec<Document> {
    hits_of_spec_then_documents(m, &spec(query), between)
}

/// [`hits_then_documents`] with the `$search` specification `spec`.
fn hits_of_spec_then_documents(m: &mut Mem, spec: &Document, between: &[&str]) -> Vec<Document> {
    let ns = Namespace { db: DB.to_owned(), coll: "c".to_owned() };
    let shared = std::mem::take(&mut m.shared);
    let mut r = ranked(m, &shared, &ns, ("$search", spec), None).expect("ranked");
    m.shared = shared;
    for cmd in between {
        run_ok(m, cmd);
    }
    // Another search brings the index up to the mark of those writes.
    run_ok(m, &search_cmd("cuatro"));
    let n = r.metas.len();
    documents(&mut r, 0, n)
}

fn text(d: &Document) -> Option<&str> {
    match d.get("text") {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

/// F010: the hit of `t1q0` comes with the version of document 1 that has `t1q0`, not with its next version.
#[test]
fn a_hit_comes_with_the_version_of_its_document_the_index_matched() {
    let mut m = corpus();
    let docs = hits_then_documents(
        &mut m,
        "t1q0",
        &[
            r#"{"update": "c", "updates": [{"q": {"_id": 1}, "u": {"$set": {"text": "uno t1q1"}}}]}"#,
        ],
    );
    assert_eq!(docs.len(), 1, "{docs:?}");
    assert_eq!(text(&docs[0]), Some("uno t1q0"), "{docs:?}");
}

/// F009: a document deleted after the index matched it still comes whole, as the index matched it: no hit is empty.
#[test]
fn a_hit_whose_document_is_deleted_afterwards_is_not_empty() {
    let mut m = corpus();
    let docs = hits_then_documents(
        &mut m,
        "t2q0 t3q0",
        &[r#"{"delete": "c", "deletes": [{"q": {"_id": 2}, "limit": 1}]}"#],
    );
    let mut ids: Vec<Option<&Value>> = docs.iter().map(|d| d.get("_id")).collect();
    ids.sort_by_key(|v| format!("{v:?}"));
    assert_eq!(ids, [Some(&Value::Int32(2)), Some(&Value::Int32(3))], "{docs:?}");
    assert!(docs.iter().all(|d| text(d).is_some()), "{docs:?}");
}

/// F009 with the `vectorSearch` operator of `$search`: the nearest documents come whole after one of them is deleted
/// and another changed, each in the version the operator scored.
#[test]
fn the_hits_of_the_vector_search_operator_keep_their_documents() {
    let mut m = corpus();
    let spec = parse(
        r#"{"index": "s", "vectorSearch": {"path": "v", "queryVector": [1.0, 0.0], "limit": 3,
            "numCandidates": 10}}"#,
    );
    let docs = hits_of_spec_then_documents(
        &mut m,
        &spec,
        &[
            r#"{"delete": "c", "deletes": [{"q": {"_id": 2}, "limit": 1}]}"#,
            r#"{"update": "c", "updates": [{"q": {"_id": 1}, "u": {"$set": {"text": "uno t1q1"}}}]}"#,
        ],
    );
    let texts: Vec<Option<&str>> = docs.iter().map(text).collect();
    assert_eq!(texts, [Some("uno t1q0"), Some("dos t2q0"), Some("tres t3q0")], "{docs:?}");
}
