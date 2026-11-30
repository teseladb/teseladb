//! 025 T229 (FR-025, FR-038): the cursor of the `sql` command takes its statement's rows as it is read. Its first
//! batch and each `getMore` ask the statement for its next batch only when the rows in hand do not fill them; a first
//! batch of no rows asks for nothing but lets the statement's place go; the end of the rows, `killCursors` and a
//! failed `getMore` let the statement go. A node that runs its statements whole does not give them as Arrow.

mod common;

use std::sync::atomic::Ordering;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_wire::commands::sql::SqlWant;

const ROWS: SqlWant = SqlWant { arrow: false, empty: false };

fn streaming(rows: usize) -> Mem {
    let mut m = Mem::new();
    let docs: Vec<Value> = (1..=5)
        .map(|i| Value::Document(Document::new().with("_id", i).with("n", i * 10)))
        .collect();
    let r =
        m.run("shop", doc(&[("insert", Value::from("orders")), ("documents", Value::Array(docs))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.sql_stream_rows = Some(rows);
    m
}

fn statement(batch: i32) -> Document {
    Document::new().with("sql", "SELECT _id FROM orders ORDER BY _id").with("batchSize", batch)
}

/// The cursor's id and the number of rows of its batch `name`.
fn cursor_of(r: &Document, name: &str) -> (i64, usize) {
    let Value::Document(c) = field(r, "cursor") else { panic!("no cursor: {r:?}") };
    let id = match field(c, "id") {
        Value::Int64(id) => *id,
        other => panic!("no id: {other:?}"),
    };
    let Value::Array(rows) = field(c, name) else { panic!("no {name}: {r:?}") };
    (id, rows.len())
}

fn more(id: i64, batch: i32) -> Document {
    Document::new().with("getMore", id).with("collection", "$cmd.sql").with("batchSize", batch)
}

fn asks(m: &Mem) -> Vec<SqlWant> {
    m.sql_asks.lock().unwrap().clone()
}

#[test]
fn each_batch_asks_the_statement_only_for_the_rows_it_lacks() {
    let mut m = streaming(2);
    let r = m.run("shop", statement(1));
    let (id, n) = cursor_of(&r, "firstBatch");
    assert_eq!(n, 1);
    assert_ne!(id, 0, "rows remain: {r:?}");
    assert_eq!(asks(&m), vec![ROWS], "one batch of the statement for a first batch of one row");

    // One row in hand and one more batch of two.
    let r = m.run("shop", more(id, 2));
    assert_eq!(cursor_of(&r, "nextBatch"), (id, 2));
    assert_eq!(asks(&m).len(), 2);
    assert_eq!(m.sql_streams_ended.load(Ordering::Relaxed), 0, "the statement waits");

    // The last row, then an ask that finds the end: the cursor closes and the statement goes.
    let r = m.run("shop", more(id, 10));
    assert_eq!(cursor_of(&r, "nextBatch"), (0, 2));
    assert_eq!(asks(&m).len(), 4);
    assert_eq!(m.sql_streams_ended.load(Ordering::Relaxed), 1);
}

/// The `getMore` of a statement's cursor takes a `maxTimeMS`, the time its next batch may take, which the BI port
/// gives from the session's `statement_timeout`; a cursor of a collection still refuses it.
#[test]
fn a_get_more_of_a_statements_cursor_takes_a_time_limit() {
    let mut m = streaming(2);
    let r = m.run("shop", statement(1));
    let (id, _) = cursor_of(&r, "firstBatch");
    let r = m.run("shop", more(id, 2).with("maxTimeMS", 60_000));
    let (_, n) = cursor_of(&r, "nextBatch");
    assert_eq!(n, 2, "{r:?}");
    let r = m.run("shop", Document::new().with("find", "orders").with("batchSize", 1));
    let (id, _) = cursor_of(&r, "firstBatch");
    let r = m.run(
        "shop",
        Document::new().with("getMore", id).with("collection", "orders").with("maxTimeMS", 60_000),
    );
    assert_eq!(field(&r, "code"), &Value::Int32(2), "{r:?}");
}

#[test]
fn killing_the_cursor_lets_its_statement_go_without_asking_more() {
    let mut m = streaming(2);
    let (id, _) = cursor_of(&m.run("shop", statement(1)), "firstBatch");
    let kill = Document::new()
        .with("killCursors", "$cmd.sql")
        .with("cursors", Value::Array(vec![Value::Int64(id)]));
    let r = m.run("shop", kill);
    assert_eq!(field(&r, "cursorsKilled"), &Value::Array(vec![Value::Int64(id)]), "{r:?}");
    assert_eq!(m.sql_streams_ended.load(Ordering::Relaxed), 1);
    assert_eq!(asks(&m).len(), 1);
}

#[test]
fn a_first_batch_of_no_rows_asks_for_nothing_and_lets_the_place_go() {
    let mut m = streaming(2);
    let (id, n) = cursor_of(&m.run("shop", statement(0)), "firstBatch");
    assert_eq!(n, 0);
    assert_ne!(id, 0, "the rows are still to come");
    assert_eq!(asks(&m), vec![SqlWant { arrow: false, empty: true }]);
    let r = m.run("shop", more(id, 100));
    assert_eq!(cursor_of(&r, "nextBatch"), (0, 5));
}

#[test]
fn a_result_that_fits_its_first_batch_leaves_no_cursor() {
    let mut m = streaming(10);
    let (id, n) = cursor_of(&m.run("shop", statement(101)), "firstBatch");
    assert_eq!((id, n), (0, 5));
    assert_eq!(m.sql_streams_ended.load(Ordering::Relaxed), 1);
}

#[test]
fn arrow_is_refused_where_statements_run_whole_and_must_be_a_boolean() {
    let mut m = streaming(2);
    m.sql_stream_rows = None;
    let r = m.run("shop", statement(1).with("arrow", true));
    assert_eq!(field(&r, "code"), &Value::Int32(115), "{r:?}");
    let r = m.run("shop", statement(1).with("arrow", 1));
    assert_eq!(field(&r, "code"), &Value::Int32(14), "{r:?}");
}
