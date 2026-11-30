//! The cursor of the `sql` command produces its rows as they are asked for (025 T229, FR-025, FR-038): the statement's
//! operators stay in its shard between two `getMore`s and each `getMore` steps them until it has a batch, so a large
//! result is not computed before its first batch; `killCursors`, an error halfway and the cursor timeout of an idle
//! cursor end the statement and let go of what it holds; between two `getMore`s the statement holds no place of the
//! node's queue.
//!
//! The counters these cases read (`sql::cursor`) are the process's, so the cases run one after another on one node,
//! in one test.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::Node;
#[cfg(target_os = "linux")]
use teseladb_server::sql::{cursor, metrics};

/// The rows of each batch of the statements of these cases.
#[cfg(target_os = "linux")]
const BATCH_ROWS: i64 = 64;
/// The rows of the table the cases read: many batches.
#[cfg(target_os = "linux")]
const ROWS: i32 = 2_000;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_statement_runs_as_its_cursor_is_read_and_ends_when_its_cursor_ends",
            a_statement_runs_as_its_cursor_is_read_and_ends_when_its_cursor_ends,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
fn rows(range: std::ops::Range<i32>) -> Value {
    Value::Array(
        range.map(|i| Value::Document(Document::new().with("_id", i).with("v", i * 10))).collect(),
    )
}

/// The cursor of reply `r`: its id and the rows of its batch `field`.
#[cfg(target_os = "linux")]
fn cursor_of(r: &Document, field: &str) -> (i64, usize) {
    let Some(Value::Document(c)) = r.get("cursor") else { panic!("no cursor in {r:?}") };
    let Some(Value::Int64(id)) = c.get("id") else { panic!("no cursor id in {r:?}") };
    (*id, batch(r, field).len())
}

#[cfg(target_os = "linux")]
fn more(id: i64) -> Document {
    Document::new().with("getMore", id).with("collection", "$cmd.sql")
}

#[cfg(target_os = "linux")]
fn a_statement_runs_as_its_cursor_is_read_and_ends_when_its_cursor_ends() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let r =
        c.run("admin", Document::new().with("setParameter", 1).with("sqlBatchRows", BATCH_ROWS));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let r =
        c.run("shop", Document::new().with("insert", "orders").with("documents", rows(0..ROWS)));
    assert_eq!(r.get("n"), Some(&Value::Int32(ROWS)), "{r:?}");

    a_large_result_is_not_computed_before_its_first_batch(&mut c);
    killing_the_cursor_halfway_ends_its_statement(&mut c);
    an_error_halfway_ends_the_statement_and_its_cursor(&mut c);
    an_idle_cursor_ends_its_statement_at_the_cursor_timeout(&mut c);
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_large_result_is_not_computed_before_its_first_batch(c: &mut Client) {
    let before = cursor::rows_produced();
    let r = c.run("shop", Document::new().with("sql", "SELECT v FROM orders").with("batchSize", 1));
    let (id, first) = cursor_of(&r, "firstBatch");
    assert_eq!(first, 1, "{r:?}");
    assert_ne!(id, 0, "the cursor stays open: {r:?}");
    let produced = cursor::rows_produced() - before;
    assert!(
        produced <= u64::try_from(2 * BATCH_ROWS).unwrap(),
        "{produced} rows were made for a first batch of one row"
    );
    assert_eq!(cursor::open_statements(), 1, "the statement waits for its cursor");
    // Between two `getMore`s the statement holds no place of the queue (FR-038).
    assert_eq!(metrics::running(), 0);

    let mut read = first;
    let mut id = id;
    let mut asks = 0;
    while id != 0 {
        let r = c.run("shop", more(id).with("batchSize", 100));
        let (next, n) = cursor_of(&r, "nextBatch");
        read += n;
        id = next;
        asks += 1;
        // Each `getMore` makes about what it answers, never the rest of the result.
        let made = cursor::rows_produced() - before;
        if id != 0 {
            assert!(
                made <= u64::try_from(read).unwrap() + u64::try_from(2 * BATCH_ROWS).unwrap(),
                "{made} rows made after {read} were read"
            );
        }
    }
    assert!(asks > 1, "the result came in several getMore");
    assert_eq!(read, usize::try_from(ROWS).unwrap());
    assert_eq!(cursor::rows_produced() - before, u64::try_from(ROWS).unwrap());
    until("the statement to end", || (cursor::open_statements() == 0).then_some(()));
    assert_eq!(metrics::running(), 0);
}

#[cfg(target_os = "linux")]
fn killing_the_cursor_halfway_ends_its_statement(c: &mut Client) {
    let before = cursor::rows_produced();
    let r = c.run("shop", Document::new().with("sql", "SELECT v FROM orders").with("batchSize", 1));
    let (id, _) = cursor_of(&r, "firstBatch");
    assert_eq!(cursor::open_statements(), 1);
    let kill = Document::new()
        .with("killCursors", "$cmd.sql")
        .with("cursors", Value::Array(vec![Value::Int64(id)]));
    let r = c.run("shop", kill);
    assert_eq!(r.get("cursorsKilled"), Some(&Value::Array(vec![Value::Int64(id)])), "{r:?}");
    until("the killed statement to end", || (cursor::open_statements() == 0).then_some(()));
    // Nothing more was computed for it.
    let made = cursor::rows_produced() - before;
    assert!(made <= u64::try_from(2 * BATCH_ROWS).unwrap(), "{made} rows made");
    let r = c.run("shop", more(id));
    assert_eq!(r.get("code"), Some(&Value::Int32(43)), "{r:?}");
}

#[cfg(target_os = "linux")]
fn an_error_halfway_ends_the_statement_and_its_cursor(c: &mut Client) {
    // `v` is 15,000 at the 1,501st row: the division fails in a later batch, not in the first.
    let text = "SELECT 1 / (v - 15000) AS x FROM orders";
    let r = c.run("shop", Document::new().with("sql", text).with("batchSize", 1));
    let (mut id, _) = cursor_of(&r, "firstBatch");
    let failed = loop {
        assert_ne!(id, 0, "the statement ended without its error");
        let r = c.run("shop", more(id).with("batchSize", 100));
        if r.get("ok") != Some(&Value::Double(1.0)) {
            break r;
        }
        id = cursor_of(&r, "nextBatch").0;
    };
    assert!(failed.get("code").is_some(), "{failed:?}");
    until("the failed statement to end", || (cursor::open_statements() == 0).then_some(()));
    let r = c.run("shop", more(id));
    assert_eq!(r.get("code"), Some(&Value::Int32(43)), "the error killed the cursor: {r:?}");
}

#[cfg(target_os = "linux")]
fn an_idle_cursor_ends_its_statement_at_the_cursor_timeout(c: &mut Client) {
    let quick = Document::new()
        .with("setParameter", 1)
        .with("cursorTimeoutMillis", 200_i64)
        .with("clientCursorMonitorFrequencySecs", 1);
    let r = c.run("admin", quick);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let r = c.run("shop", Document::new().with("sql", "SELECT v FROM orders").with("batchSize", 1));
    let (id, _) = cursor_of(&r, "firstBatch");
    assert_eq!(cursor::open_statements(), 1);
    until("the idle statement to end", || (cursor::open_statements() == 0).then_some(()));
    let r = c.run("shop", more(id));
    assert_eq!(r.get("code"), Some(&Value::Int32(43)), "{r:?}");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
