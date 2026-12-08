//! F005 of the functional tester (006 FR-017, 014 FR-003): every batch of a cursor, the first reply and each
//! `getMore`, is cut where the next document would take its array past 16 MiB, counting each document as the reply
//! carries it (its element's type byte and decimal key). The reply's other fields fit in the 16 KiB a reply may pass
//! 16 MiB by, so the reply always encodes; the cursor keeps the document that did not fit for the next batch.
//! `find`, `aggregate`, the `sql` command's cursor and a change stream, over 40,000 documents of about 1 KiB.

mod common;

use std::collections::HashSet;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Limits, MAX_COMMAND_DEPTH, Value};
use teseladb_wire::commands::query::MAX_BATCH_BYTES;
use teseladb_wire::msg::MAX_COMMAND_SIZE;

const DB: &str = "f005";
const COLL: &str = "t";
const DOCS: usize = 40_000;
const INSERT_CHUNK: usize = 1_000;
/// Levels a reply adds around a document it carries.
const REPLY_DEPTH: usize = 4;

fn text() -> String {
    "river stone garden window paper silver orange market ".repeat(20)
}

fn row(i: usize) -> Document {
    doc(&[("_id", Value::from(format!("d{i}"))), ("text", Value::from(text()))])
}

fn load(m: &mut Mem) {
    for from in (0..DOCS).step_by(INSERT_CHUNK) {
        let docs: Vec<Value> =
            (from..from + INSERT_CHUNK).map(|i| Value::Document(row(i))).collect();
        let r = m.run(DB, Document::new().with("insert", COLL).with("documents", docs));
        assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    }
}

/// The bytes of a document as an element `index` of an array: type byte, decimal key and its zero, the document.
fn element(index: usize, doc: &Document) -> usize {
    2 + index.to_string().len() + doc.encoded_len()
}

/// The bytes of a batch's array: its length, its elements and its terminator.
fn array_bytes(batch: &[Document]) -> usize {
    5 + batch.iter().enumerate().map(|(i, d)| element(i, d)).sum::<usize>()
}

fn docs_of(r: &Document, key: &str) -> Vec<Document> {
    match field(r, &format!("cursor.{key}")) {
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?} in reply without the batch"),
    }
}

fn id_of(r: &Document) -> i64 {
    match field(r, "cursor.id") {
        Value::Int64(n) => *n,
        other => panic!("{other:?}"),
    }
}

/// The reply encodes as a reply (16 MiB and 16 KiB at most) and its batch's array holds at most 16 MiB.
fn check_reply(r: &Document, key: &str, what: &str) -> Vec<Document> {
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{what}: {:?}", r.get("errmsg"));
    let limits = Limits { max_size: MAX_COMMAND_SIZE, max_depth: MAX_COMMAND_DEPTH + REPLY_DEPTH };
    let encoded = r.to_bytes_with(limits);
    assert!(encoded.is_ok(), "{what}: the reply of {} bytes does not encode", r.encoded_len());
    let batch = docs_of(r, key);
    assert!(
        array_bytes(&batch) <= MAX_BATCH_BYTES,
        "{what}: a batch of {} bytes",
        array_bytes(&batch)
    );
    batch
}

/// Follows cursor `first` to its end with `getMore` on `coll` and checks every batch: it encodes, it is full (the
/// first document of the next batch would not have fit) and every `_id` comes once. The batches' sizes.
fn follow(m: &mut Mem, first: &Document, coll: &str, what: &str) -> Vec<usize> {
    let mut batches = vec![check_reply(first, "firstBatch", what)];
    let mut id = id_of(first);
    while id != 0 {
        let more = Document::new().with("getMore", id).with("collection", coll);
        let r = m.run(DB, more);
        batches.push(check_reply(&r, "nextBatch", what));
        id = id_of(&r);
    }
    // Each getMore batch but the last is full: its next document would have passed 16 MiB.
    for (n, pair) in batches.windows(2).enumerate().skip(1) {
        let (batch, next) = (&pair[0], &pair[1]);
        let Some(head) = next.first() else { continue };
        let with_next = array_bytes(batch) + element(batch.len(), head);
        assert!(
            with_next > MAX_BATCH_BYTES,
            "{what}: batch {n} of {} bytes was cut early",
            array_bytes(batch)
        );
    }
    let mut seen = HashSet::new();
    for d in batches.iter().flatten() {
        let key = format!("{:?}", d.get("_id"));
        assert!(seen.insert(key.clone()), "{what}: {key} came twice");
    }
    assert_eq!(seen.len(), DOCS, "{what}: every document comes once");
    batches.iter().map(Vec::len).collect()
}

#[test]
fn find_aggregate_and_sql_cursors_cut_each_batch_at_sixteen_mib_of_the_reply() {
    let mut m = Mem::new();
    load(&mut m);

    let find = Document::new()
        .with("find", COLL)
        .with("filter", Document::new())
        .with("projection", Document::new().with("text", 1_i32));
    let r = m.run(DB, find);
    let sizes = follow(&mut m, &r, COLL, "find");
    assert_eq!(sizes.first(), Some(&101), "find's first batch keeps its 101 documents");

    let project = Document::new().with("$project", Document::new().with("text", 1_i32));
    let aggregate = Document::new()
        .with("aggregate", COLL)
        .with("pipeline", vec![Value::Document(project)])
        .with("cursor", Document::new());
    let r = m.run(DB, aggregate);
    follow(&mut m, &r, COLL, "aggregate");

    let sql = Document::new().with("sql", "SELECT _id, text FROM t");
    let r = m.run(DB, sql);
    follow(&mut m, &r, teseladb_wire::commands::sql::CURSOR_COLLECTION, "sql");
}

#[test]
fn a_change_stream_cuts_each_batch_at_sixteen_mib_of_the_reply() {
    let mut m = Mem::new();
    let r = m.run(DB, Document::new().with("create", COLL));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let stage = Document::new().with("$changeStream", Document::new());
    let open = Document::new()
        .with("aggregate", COLL)
        .with("pipeline", vec![Value::Document(stage)])
        .with("cursor", Document::new());
    let r = m.run(DB, open);
    let id = id_of(&r);
    assert_ne!(id, 0, "{r:?}");
    load(&mut m);
    let mut events = 0;
    let mut batches: Vec<Vec<Document>> = Vec::new();
    while events < DOCS {
        let more = Document::new().with("getMore", id).with("collection", COLL);
        let r = m.run(DB, more);
        let batch = check_reply(&r, "nextBatch", "change stream");
        assert!(!batch.is_empty(), "the stream stopped after {events} of {DOCS} events");
        events += batch.len();
        batches.push(batch);
    }
    assert_eq!(events, DOCS, "every insert gives one event");
    let full = batches.windows(2).filter(|p| {
        p[1].first()
            .is_some_and(|head| array_bytes(&p[0]) + element(p[0].len(), head) > MAX_BATCH_BYTES)
    });
    assert!(
        full.count() >= 1,
        "a batch was filled to 16 MiB: sizes {:?}",
        batches.iter().map(Vec::len).collect::<Vec<_>>()
    );
}
