//! `explainOptions.traceDocumentIds` and `searchNodePreference` of `$vectorSearch` (026 FR-075).

use teseladb_bson::{Document, Value};

use super::super::*;
use super::{floats, indexer};
use crate::query::vector_search::{
    DROP_FILTER, DROP_LIMIT, DROP_NO_VECTOR, DROP_NOT_CANDIDATE, DROP_NOT_FOUND,
};

fn spec(edit: impl FnOnce(&mut Document)) -> Document {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[1.0, 0.2, 0.1]))
        .with("numCandidates", 10)
        .with("limit", 2);
    edit(&mut d);
    d
}

fn traced(ids: Vec<Value>) -> impl FnOnce(&mut Document) {
    move |d: &mut Document| {
        d.push("explainOptions", Document::new().with("traceDocumentIds", Value::Array(ids)));
    }
}

fn error(d: &Document) -> String {
    VectorQuery::parse(d).expect_err("refused").0
}

fn entry(trace: &[Document], id: i32) -> &Document {
    trace
        .iter()
        .find(|t| t.get("documentId") == Some(&Value::Int32(id)))
        .unwrap_or_else(|| panic!("no trace of {id}: {trace:?}"))
}

#[test]
fn explain_options_and_search_node_preference_are_read_with_their_shapes() {
    let q = VectorQuery::parse(&spec(traced(vec![1.into(), 2.into()]))).expect("valid");
    assert_eq!(q.trace_ids, vec![Value::Int32(1), Value::Int32(2)]);
    assert!(VectorQuery::parse(&spec(|_| {})).expect("valid").trace_ids.is_empty());
    let pref = spec(|d| d.push("searchNodePreference", Document::new().with("key", "a")));
    assert_eq!(VectorQuery::parse(&pref).expect("valid").node_preference.as_deref(), Some("a"));
    let cases = [
        (spec(|d| d.push("explainOptions", 1)), "\"explainOptions\" must be a document"),
        (
            spec(|d| d.push("explainOptions", Document::new().with("x", 1))),
            "\"explainOptions\" unrecognized field \"x\"",
        ),
        (
            spec(|d| d.push("explainOptions", Document::new().with("traceDocumentIds", 1))),
            "\"explainOptions.traceDocumentIds\" must be an array",
        ),
        (
            spec(|d| d.push("searchNodePreference", "a")),
            "\"searchNodePreference\" must be a document",
        ),
        (
            spec(|d| d.push("searchNodePreference", Document::new())),
            "\"searchNodePreference.key\" is required",
        ),
        (
            spec(|d| d.push("searchNodePreference", Document::new().with("key", 1))),
            "\"searchNodePreference.key\" must be a string",
        ),
        (
            spec(|d| d.push("searchNodePreference", Document::new().with("key", "a").with("y", 1))),
            "\"searchNodePreference\" unrecognized field \"y\"",
        ),
    ];
    for (d, want) in cases {
        assert_eq!(error(&d), want);
    }
}

#[test]
fn search_node_preference_changes_nothing() {
    let ix = indexer("euclidean");
    let plain = VectorQuery::parse(&spec(|_| {})).expect("valid");
    let pref = spec(|d| d.push("searchNodePreference", Document::new().with("key", "node-b")));
    let with = VectorQuery::parse(&pref).expect("valid");
    let ids = |q: &VectorQuery| -> Vec<Vec<u8>> {
        ix.search(q).expect("runs").into_iter().map(|f| f.key).collect()
    };
    assert_eq!(ids(&with), ids(&plain));
}

#[test]
fn each_traced_document_says_whether_it_was_visited_scored_and_returned() {
    let ix = indexer("euclidean");
    let ids: Vec<Value> = [1, 3, 5, 7, 42].into_iter().map(Value::Int32).collect();
    let q = VectorQuery::parse(&spec(traced(ids))).expect("valid");
    let returned: Vec<i32> = ix
        .search(&q)
        .expect("runs")
        .iter()
        .filter_map(|f| match f.doc.get("_id") {
            Some(Value::Int32(n)) => Some(*n),
            _ => None,
        })
        .collect();
    assert_eq!(returned, [1, 3]);
    let trace = ix.trace(&q).expect("traces");
    assert_eq!(trace.len(), 5);
    let first = entry(&trace, 1);
    // The fields of the reference's `vectorTracing` (measured on the reference search server
    // 1.70.6, 026 T203): `documentId`, `vectorSearchScore`, `visited` and, for a document that
    // did not come back, `dropReason`.
    assert_eq!(first.get("visited"), Some(&Value::Boolean(true)));
    assert!(first.get("returned").is_none() && first.get("rank").is_none(), "{first:?}");
    assert!(matches!(first.get("vectorSearchScore"), Some(Value::Double(s)) if *s > 0.0));
    assert!(first.get("dropReason").is_none());
    // Scored, but past the limit: the reference's `LimitCap`.
    let fifth = entry(&trace, 5);
    assert_eq!(fifth.get("visited"), Some(&Value::Boolean(true)));
    assert!(fifth.get("returned").is_none(), "{fifth:?}");
    assert_eq!(DROP_LIMIT, "LimitCap");
    assert_eq!(fifth.get("dropReason"), Some(&Value::from(DROP_LIMIT)));
    // In the collection without a vector, and not in it at all.
    assert_eq!(entry(&trace, 7).get("dropReason"), Some(&Value::from(DROP_NO_VECTOR)));
    assert_eq!(entry(&trace, 42).get("dropReason"), Some(&Value::from(DROP_NOT_FOUND)));
    assert_eq!(entry(&trace, 42).get("visited"), Some(&Value::Boolean(false)));
}

#[test]
fn the_trace_names_the_filter_and_a_document_the_graph_did_not_reach() {
    let ix = indexer("euclidean");
    let filtered = spec(|d| {
        traced(vec![1.into(), 3.into()])(d);
        d.push("filter", Document::new().with("g", "b"));
    });
    let q = VectorQuery::parse(&filtered).expect("valid");
    let trace = ix.trace(&q).expect("traces");
    assert_eq!(entry(&trace, 1).get("dropReason"), Some(&Value::from(DROP_FILTER)));
    // `parentFilter` without `nestedRoot` filters the documents too (026 FR-073).
    let parent = spec(|d| {
        traced(vec![1.into()])(d);
        d.push("parentFilter", Document::new().with("g", "b"));
    });
    let trace = ix.trace(&VectorQuery::parse(&parent).expect("valid")).expect("traces");
    assert_eq!(entry(&trace, 1).get("dropReason"), Some(&Value::from(DROP_FILTER)));
    // One candidate only: a document with a vector that is not it was not reached.
    let mut narrow = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[1.0, 0.2, 0.1]))
        .with("numCandidates", 1)
        .with("limit", 1);
    traced(vec![5.into()])(&mut narrow);
    let q = VectorQuery::parse(&narrow).expect("valid");
    let trace = ix.trace(&q).expect("traces");
    let five = entry(&trace, 5);
    assert_eq!(five.get("dropReason"), Some(&Value::from(DROP_NOT_CANDIDATE)), "{trace:?}");
    assert_eq!(five.get("visited"), Some(&Value::Boolean(false)));
    // No ids, no trace.
    let none = VectorQuery::parse(&spec(|_| {})).expect("valid");
    assert!(ix.trace(&none).expect("traces").is_empty());
}
