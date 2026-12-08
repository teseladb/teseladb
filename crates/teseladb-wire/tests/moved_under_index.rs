//! A read by an index outside a transaction reads the index's entries and then their documents,
//! one after the other (010 FR-001, FR-027): a write in between can move a document out of the
//! read's filter after its entry was read. The read leaves that document out, as the reference
//! server's `FETCH` leaves out a document whose key changed while its read yielded, and answers
//! the rest. Before (finding F006 of the 026 functional tester, 08-12-2026) the read failed with
//! `InternalError` «a matched document matches no more» whenever another client changed the
//! indexed field of a document in the read's interval, and a document moved within the interval
//! came twice, through its old entry and its new one.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

/// Documents of the collection: `_id` i and `num` i.
const COUNT: i32 = 40;
/// The document another client moves out of the interval `[5, 15)` while the read runs.
const MOVED: i32 = 7;
/// Where it moves to.
const MOVED_TO: i32 = 500;

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn run(m: &mut Mem, cmd: &str) -> Document {
    let r = m.run("p", json(cmd));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
    r
}

/// The key and stored bytes of the document whose `_id` is `id`.
fn stored_doc(m: &Mem, id: i32) -> (Vec<u8>, Vec<u8>) {
    let c = m
        .catalog
        .collections
        .iter()
        .find_map(|(ns, c)| (ns.coll == "c").then(|| c.clone()))
        .expect("the collection");
    let (start, end) = teseladb_wire::commands::query::documents_of(&c);
    m.data
        .range(start..end)
        .find(|(_, v)| {
            teseladb_keys::stored::raw(v)
                .ok()
                .and_then(|d| d.get("_id").map(Value::from))
                .is_some_and(|v| v == Value::Int32(id))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .expect("the document")
}

/// The collection with its index of `num`, and a hook that, at each read of the moved document's
/// key, finds it written with `num` out of the interval: another client's update between the read
/// of the index and the read of the document.
fn loaded() -> Mem {
    let mut m = Mem::new();
    let pad = "x".repeat(16);
    // The moved document's bytes once it moved: written first, kept, and written back as it was.
    run(
        &mut m,
        &format!(
            r#"{{"insert":"c","documents":[{{"_id":{MOVED},"num":{MOVED_TO},"pad":"{pad}"}}]}}"#
        ),
    );
    let (key, moved) = stored_doc(&m, MOVED);
    run(&mut m, &format!(r#"{{"delete":"c","deletes":[{{"q":{{"_id":{MOVED}}},"limit":1}}]}}"#));
    let docs: Vec<String> =
        (0..COUNT).map(|i| format!(r#"{{"_id":{i},"num":{i},"pad":"{pad}"}}"#)).collect();
    run(&mut m, &format!(r#"{{"insert":"c","documents":[{}]}}"#, docs.join(",")));
    run(&mut m, r#"{"createIndexes":"c","indexes":[{"key":{"num":1},"name":"num_1"}]}"#);
    m.on_scan_data = Some(Box::new(move |start, data| {
        if start == key.as_slice() {
            data.insert(key.clone(), moved.clone());
        }
    }));
    m
}

/// The document whose fetch is the moment another client moves [`MOVED`] within the interval.
const MOVED_AT_FETCH_OF: i32 = 8;
/// Where it moves to: an entry of the interval past where the read is when it moves.
const MOVED_WITHIN: i32 = 13;

/// The collection with its index of `num`, and a hook that, when the read fetches document
/// [`MOVED_AT_FETCH_OF`], finds [`MOVED`] (given before) written with `num` [`MOVED_WITHIN`] and
/// its new entry: another client's update while the read goes on, which the read meets again
/// under its new entry.
fn moving_within() -> Mem {
    let mut m = Mem::new();
    let pad = "x".repeat(16);
    run(&mut m, r#"{"createIndexes":"c","indexes":[{"key":{"num":1},"name":"num_1"}]}"#);
    let before: std::collections::BTreeSet<Vec<u8>> = m.data.keys().cloned().collect();
    run(
        &mut m,
        &format!(
            r#"{{"insert":"c","documents":[{{"_id":{MOVED},"num":{MOVED_WITHIN},"pad":"{pad}"}}]}}"#
        ),
    );
    let (key, moved) = stored_doc(&m, MOVED);
    // Its entry under its new value: the keys the insert added besides the document.
    let entries: Vec<(Vec<u8>, Vec<u8>)> = m
        .data
        .iter()
        .filter(|(k, _)| !before.contains(*k) && **k != key)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert!(!entries.is_empty(), "the moved document's entry");
    run(&mut m, &format!(r#"{{"delete":"c","deletes":[{{"q":{{"_id":{MOVED}}},"limit":1}}]}}"#));
    let docs: Vec<String> =
        (0..COUNT).map(|i| format!(r#"{{"_id":{i},"num":{i},"pad":"{pad}"}}"#)).collect();
    run(&mut m, &format!(r#"{{"insert":"c","documents":[{}]}}"#, docs.join(",")));
    let (trigger, _) = stored_doc(&m, MOVED_AT_FETCH_OF);
    m.on_scan_data = Some(Box::new(move |start, data| {
        if start == trigger.as_slice() {
            data.insert(key.clone(), moved.clone());
            data.extend(entries.iter().cloned());
        }
    }));
    m
}

/// The documents of a `find` over `[5, 15)` by the index, every batch of `size`.
fn all_batches(m: &mut Mem, size: i32) -> Vec<i32> {
    let r = run(
        m,
        &format!(
            r#"{{"find":"c","filter":{{"num":{{"$gte":5,"$lt":15}}}},"hint":"num_1",
                "batchSize":{size}}}"#
        ),
    );
    let mut got = ids(field(&r, "cursor.firstBatch"));
    let mut id = field(&r, "cursor.id").clone();
    while id != Value::Int64(0) {
        let more = m.run("p", doc(&[("getMore", id), ("collection", Value::from("c"))]));
        assert_eq!(field(&more, "ok"), &Value::Double(1.0), "{more:?}");
        got.extend(ids(field(&more, "cursor.nextBatch")));
        id = field(&more, "cursor.id").clone();
    }
    got
}

#[test]
fn a_document_moved_within_the_interval_comes_once() {
    // In one batch, and by batches of 4: the first gives it and the next reads its new entry.
    for size in [100, 4] {
        let mut m = moving_within();
        let got = all_batches(&mut m, size);
        let mut sorted = got.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), got.len(), "a document given twice by batches of {size}: {got:?}");
        assert_eq!(sorted, (5..15).collect::<Vec<i32>>(), "by batches of {size}");
    }
}

fn ids(batch: &Value) -> Vec<i32> {
    let Value::Array(docs) = batch else { panic!("{batch:?}") };
    docs.iter()
        .map(|d| match field_of(d, "_id") {
            Value::Int32(i) => *i,
            other => panic!("{other:?}"),
        })
        .collect()
}

fn field_of<'a>(d: &'a Value, name: &str) -> &'a Value {
    let Value::Document(d) = d else { panic!("{d:?}") };
    d.get(name).unwrap_or_else(|| panic!("{name} in {d:?}"))
}

/// `[5, 15)` without the moved document.
fn expected() -> Vec<i32> {
    (5..15).filter(|i| *i != MOVED).collect()
}

#[test]
fn a_read_by_an_index_leaves_out_a_document_moved_out_of_its_interval() {
    let mut m = loaded();
    let r = run(&mut m, r#"{"find":"c","filter":{"num":{"$gte":5,"$lt":15}},"hint":"num_1"}"#);
    assert_eq!(ids(field(&r, "cursor.firstBatch")), expected());
}

#[test]
fn a_read_with_a_projection_leaves_it_out_too() {
    let mut m = loaded();
    let r = run(
        &mut m,
        r#"{"find":"c","filter":{"num":{"$gte":5,"$lt":15}},"projection":{"_id":1,"num":1},
            "hint":"num_1"}"#,
    );
    assert_eq!(ids(field(&r, "cursor.firstBatch")), expected());
}

#[test]
fn a_read_with_a_residual_filter_leaves_it_out_too() {
    let mut m = loaded();
    let r = run(
        &mut m,
        r#"{"find":"c","filter":{"num":{"$gte":5,"$lt":15},"pad":{"$exists":true}},
            "hint":"num_1"}"#,
    );
    assert_eq!(ids(field(&r, "cursor.firstBatch")), expected());
}

#[test]
fn a_cursor_that_goes_on_by_batches_leaves_it_out_too() {
    let mut m = loaded();
    let r = run(
        &mut m,
        r#"{"find":"c","filter":{"num":{"$gte":5,"$lt":15}},"hint":"num_1","batchSize":2}"#,
    );
    let mut got = ids(field(&r, "cursor.firstBatch"));
    let mut id = field(&r, "cursor.id").clone();
    while id != Value::Int64(0) {
        let more = m.run("p", doc(&[("getMore", id), ("collection", Value::from("c"))]));
        assert_eq!(field(&more, "ok"), &Value::Double(1.0), "{more:?}");
        got.extend(ids(field(&more, "cursor.nextBatch")));
        id = field(&more, "cursor.id").clone();
    }
    assert_eq!(got, expected());
}

#[test]
fn an_aggregation_by_the_index_counts_without_it() {
    let mut m = loaded();
    let r = run(
        &mut m,
        r#"{"aggregate":"c","pipeline":[{"$match":{"num":{"$gte":5,"$lt":15}}},
            {"$group":{"_id":null,"n":{"$sum":1}}}],"hint":"num_1","cursor":{}}"#,
    );
    let Value::Array(groups) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    assert_eq!(field_of(&groups[0], "n"), &Value::Int32(9), "{r:?}");
}

#[test]
fn a_count_by_the_index_counts_without_it() {
    let mut m = loaded();
    let r = run(
        &mut m,
        r#"{"count":"c","query":{"num":{"$gte":5,"$lt":15},"pad":{"$exists":true}},"hint":"num_1"}"#,
    );
    assert_eq!(field(&r, "n"), &Value::Int32(9), "{r:?}");
}
