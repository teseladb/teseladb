//! F011 of the probador (011 FR-002, 026 FR-038): the `vectorSearch` and `knnBeta` operators of `$search` give the
//! `limit` (`k`) nearest documents of the whole collection, also when the collection is spread over partitions
//! (D-186) and its index has a segment for each. Each segment kept its own `limit` nearest and the operator joined
//! them: a collection created with `create` on a node of two cores gave twice its `limit`.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

const DB: &str = "t";
/// Documents of the collection: document `i` has the vector `[i, 0]`, so the nearest to `[0, 0]` are `0, 1, 2…`.
const DOCS: i32 = 40;

fn parse(json: &str) -> Document {
    extjson::parse(json).expect("JSON")
}

fn run_ok(m: &mut Mem, cmd: &Document) -> Document {
    let r = m.run(DB, cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

/// A collection created with `create` over `parts` partitions, its documents and a `search` index over `v` and
/// `text`.
fn corpus(parts: u8) -> Mem {
    let mut m = Mem::new();
    m.partitions = parts;
    run_ok(&mut m, &parse(r#"{"create": "c"}"#));
    m.partitions = 1;
    let docs: Vec<Value> = (0..DOCS)
        .map(|i| {
            let text = if i % 2 == 0 { "par" } else { "impar" };
            let v = Value::Array(vec![Value::Double(f64::from(i)), Value::Double(0.0)]);
            doc(&[("_id", i.into()), ("text", text.into()), ("v", v)]).into()
        })
        .collect();
    run_ok(&mut m, &doc(&[("insert", "c".into()), ("documents", Value::Array(docs))]));
    run_ok(
        &mut m,
        &parse(
            r#"{"createSearchIndexes": "c", "indexes": [{"name": "s", "definition":
            {"mappings": {"dynamic": false, "fields": {"text": {"type": "string"},
            "v": {"type": "knnVector", "dimensions": 2, "similarity": "euclidean"}}}}}]}"#,
        ),
    );
    m
}

/// The documents of the first batch of `stage` (`$search` or `$searchMeta`) with `spec`.
fn answer(m: &mut Mem, stage: &str, spec: &str) -> Vec<Document> {
    let cmd = parse(&format!(
        r#"{{"aggregate": "c", "pipeline": [{{"{stage}": {spec}}}], "cursor": {{"batchSize": 1000}}}}"#
    ));
    let r = run_ok(m, &cmd);
    let Value::Document(cursor) = field(&r, "cursor") else { panic!("cursor: {r:?}") };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { panic!("batch: {r:?}") };
    batch
        .iter()
        .map(|v| match v {
            Value::Document(d) => d.clone(),
            other => panic!("document: {other:?}"),
        })
        .collect()
}

fn ids(docs: &[Document]) -> Vec<i32> {
    docs.iter()
        .map(|d| match d.get("_id") {
            Some(Value::Int32(i)) => *i,
            other => panic!("_id: {other:?}"),
        })
        .collect()
}

fn vector_search(limit: usize) -> String {
    format!(
        r#"{{"index": "s", "vectorSearch": {{"path": "v", "queryVector": [0.0, 0.0], "limit": {limit},
            "numCandidates": {}}}}}"#,
        limit * 10
    )
}

/// The collection over two partitions answers as over one, and both give the `limit` nearest, best first.
#[test]
fn the_vector_search_operator_gives_its_limit_over_two_partitions() {
    for parts in [1, 2] {
        let mut m = corpus(parts);
        for limit in [1, 3] {
            let got = ids(&answer(&mut m, "$search", &vector_search(limit)));
            let nearest: Vec<i32> = (0..i32::try_from(limit).expect("limit")).collect();
            assert_eq!(got, nearest, "{parts} partitions, limit {limit}");
        }
    }
}

/// `knnBeta` with its `k`, likewise.
#[test]
fn the_knn_beta_operator_gives_its_k_over_two_partitions() {
    let mut m = corpus(2);
    let spec = r#"{"index": "s", "knnBeta": {"path": "v", "vector": [0.0, 0.0], "k": 3}}"#;
    assert_eq!(ids(&answer(&mut m, "$search", spec)), [0, 1, 2]);
}

/// Inside `compound`, the operator selects the `limit` nearest of the collection: a `must` with it and a `filter` on
/// the even documents keeps the even ones among those nearest (0 and 2), not the even ones among each segment's.
#[test]
fn the_vector_search_operator_in_a_compound_selects_its_limit_over_two_partitions() {
    let mut m = corpus(2);
    let spec = r#"{"index": "s", "compound": {
        "must": [{"vectorSearch": {"path": "v", "queryVector": [0.0, 0.0], "limit": 3, "numCandidates": 30}}],
        "filter": [{"text": {"path": "text", "query": "par"}}]}}"#;
    assert_eq!(ids(&answer(&mut m, "$search", spec)), [0, 2]);
}

/// `$searchMeta` counts the `limit` documents of the operator, not those of each segment added up.
#[test]
fn the_search_meta_count_of_the_vector_search_operator_is_its_limit_over_two_partitions() {
    let mut m = corpus(2);
    let spec = r#"{"index": "s", "count": {"type": "total"},
        "vectorSearch": {"path": "v", "queryVector": [0.0, 0.0], "limit": 3, "numCandidates": 30}}"#;
    let got = answer(&mut m, "$searchMeta", spec);
    assert_eq!(got.len(), 1, "{got:?}");
    let count = doc(&[("total", Value::Int64(3))]);
    assert_eq!(got[0].get("count"), Some(&Value::Document(count)), "{got:?}");
}
