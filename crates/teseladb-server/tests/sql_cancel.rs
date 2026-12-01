//! The cursor of the `sql` command produces its rows as they are asked for (025 T229, FR-025, FR-038): the statement's
//! operators stay in its shard between two `getMore`s and each `getMore` steps them until it has a batch, so a large
//! result is not computed before its first batch; `killCursors`, an error halfway and the cursor timeout of an idle
//! cursor end the statement and let go of what it holds; between two `getMore`s the statement holds no place of the
//! node's queue. An open cursor does not hold the history back: once the GC threshold passes its statement's mark,
//! its next `getMore` fails with `SnapshotTooOld` (239) and the statement goes.
//!
//! The counters these cases read (`sql::cursor`) are the process's, so the cases run one after another on one node,
//! in one test.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::net::{SocketAddr, TcpStream};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, until, wait_sql_ready_with};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_http::server::Settings;
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::http_listener::HttpPortConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};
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
    let http = HttpPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: Settings::default(),
    };
    let cfg = NodeConfig { http: Some(http), ..config(Vec::new()) };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    let r =
        c.run("admin", Document::new().with("setParameter", 1).with("sqlBatchRows", BATCH_ROWS));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let r =
        c.run("shop", Document::new().with("insert", "orders").with("documents", rows(0..ROWS)));
    assert_eq!(r.get("n"), Some(&Value::Int32(ROWS)), "{r:?}");

    a_large_result_is_not_computed_before_its_first_batch(&mut c);
    killing_the_cursor_halfway_ends_its_statement(&mut c);
    an_error_halfway_ends_the_statement_and_its_cursor(&mut c);
    // Before the cursor timeout is shortened: only the client's leaving may end this statement.
    a_client_that_leaves_the_arrow_stream_ends_its_statement(node.http_addrs()[0]);
    an_idle_cursor_ends_its_statement_at_the_cursor_timeout(&mut c);
    // After the cursor timeout: it lengthens the timeout again, and shortens the history for the rest of the node.
    a_cursor_whose_mark_the_history_left_behind_ends_with_snapshot_too_old(&mut c);
    a_node_that_stops_ends_the_statements_its_cursors_keep(&mut c, node);
}

/// A node that stops with an open SQL cursor ends its statement before its engine stops: the statement's thread,
/// operators and memory go, not with the process.
#[cfg(target_os = "linux")]
fn a_node_that_stops_ends_the_statements_its_cursors_keep(c: &mut Client, node: Node) {
    // Only the stop may end this one: the cursor timeout the case before shortened is long again.
    let long = Document::new().with("setParameter", 1).with("cursorTimeoutMillis", 600_000_i64);
    let r = c.run("admin", long);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let r = c.run("shop", Document::new().with("sql", "SELECT v FROM orders").with("batchSize", 1));
    let (id, _) = cursor_of(&r, "firstBatch");
    assert_ne!(id, 0);
    assert_eq!(cursor::open_statements(), 1, "the statement waits for its cursor");
    node.stop();
    assert_eq!(cursor::open_statements(), 0, "the stop ended the statement before the engine went");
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
    let (ok_before, killed_before) =
        (metrics::finished_of(metrics::Port::Wire).0, metrics::killed_of(metrics::Port::Wire));
    let r = c.run("shop", Document::new().with("sql", "SELECT v FROM orders").with("batchSize", 1));
    let (id, _) = cursor_of(&r, "firstBatch");
    assert_eq!(cursor::open_statements(), 1);
    let kill = Document::new()
        .with("killCursors", "$cmd.sql")
        .with("cursors", Value::Array(vec![Value::Int64(id)]));
    let r = c.run("shop", kill);
    assert_eq!(r.get("cursorsKilled"), Some(&Value::Array(vec![Value::Int64(id)])), "{r:?}");
    until("the killed statement to end", || (cursor::open_statements() == 0).then_some(()));
    // Counted as killed, not as a statement that ended well.
    assert_eq!(metrics::killed_of(metrics::Port::Wire), killed_before + 1);
    assert_eq!(metrics::finished_of(metrics::Port::Wire).0, ok_before);
    // Nothing more was computed for it.
    let made = cursor::rows_produced() - before;
    assert!(made <= u64::try_from(2 * BATCH_ROWS).unwrap(), "{made} rows made");
    let r = c.run("shop", more(id));
    assert_eq!(r.get("code"), Some(&Value::Int32(43)), "{r:?}");
}

#[cfg(target_os = "linux")]
fn an_error_halfway_ends_the_statement_and_its_cursor(c: &mut Client) {
    // `v` is 15,000 at the 1,501st row in the order of `v`: the division fails in a later batch, not in the first.
    // The division is above the sort, so it runs at the coordinator batch by batch as the cursor is read: a
    // projection right over the table runs in the range's fragment, which reads its whole piece before the first
    // batch, and would fail there.
    let text = "SELECT 1 / (v - 15000) AS x FROM (SELECT v FROM orders ORDER BY v LIMIT 5000) s";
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

/// `POST /v1/sql` asking for the Arrow stream, whose client reads the head of the answer and leaves: the listener stops
/// calling the stream, and the stream's cursor, and with it the statement, must still go at once, not at the cursor
/// timeout (10 minutes by default).
#[cfg(target_os = "linux")]
fn a_client_that_leaves_the_arrow_stream_ends_its_statement(at: SocketAddr) {
    // Four million rows: far more than the connection's buffers take before the client leaves.
    let body: &[u8] =
        br#"{"sql":"SELECT a.v FROM orders a CROSS JOIN orders b","database":"shop"}"#;
    let head = format!(
        "POST /v1/sql HTTP/1.1\r\nHost: h\r\nAccept: application/vnd.apache.arrow.stream\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let (rest_killed, wire_killed) =
        (metrics::killed_of(metrics::Port::Rest), metrics::killed_of(metrics::Port::Wire));
    let mut s = TcpStream::connect(at).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut first = [0u8; 4096];
    let n = s.read(&mut first).unwrap();
    assert!(first[..n].starts_with(b"HTTP/1.1 200"), "{}", String::from_utf8_lossy(&first[..n]));
    assert_eq!(cursor::open_statements(), 1, "the statement streams its rows");
    drop(s);
    until("the statement of the client that left to end", || {
        (cursor::open_statements() == 0).then_some(())
    });
    let made = cursor::rows_produced();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cursor::rows_produced(), made, "nothing more is computed for it");
    // `teseladb_sql_statements_total{port="rest",result="killed"}` (FR-086): the statement came by REST, whose
    // cursor is the `sql` command's, and counts under its port, not under the drivers' one.
    assert_eq!(metrics::killed_of(metrics::Port::Rest), rest_killed + 1);
    assert_eq!(metrics::killed_of(metrics::Port::Wire), wire_killed);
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

/// How long the GC threshold takes to pass the marks of the open statements once the history is one second: the
/// window and a round of the threshold, which rises every second at most.
#[cfg(target_os = "linux")]
const HISTORY_SETTLE: Duration = Duration::from_secs(3);

/// An open cursor does not hold the ranges' GC threshold back (FR-023, as no MQL cursor does): once the threshold
/// passes the statement's mark, its next `getMore` fails with `SnapshotTooOld` (239) and the statement and the cursor
/// go. It holds for a statement whose next rows read the table again and for one whose sort already read all of it.
#[cfg(target_os = "linux")]
fn a_cursor_whose_mark_the_history_left_behind_ends_with_snapshot_too_old(c: &mut Client) {
    let long = Document::new().with("setParameter", 1).with("cursorTimeoutMillis", 600_000_i64);
    let r = c.run("admin", long);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let mut open = |text: &str| {
        let r = c.run("shop", Document::new().with("sql", text).with("batchSize", 1));
        let (id, first) = cursor_of(&r, "firstBatch");
        assert_eq!((first, id != 0), (1, true), "{r:?}");
        id
    };
    let scanning = open("SELECT v FROM orders");
    // The sort reads the whole table for its first row: its next rows read no range.
    let sorted = open("SELECT v FROM orders ORDER BY v DESC");
    assert_eq!(cursor::open_statements(), 2, "both statements wait for their cursors");
    let window = Document::new().with("seconds", 1);
    let set = Document::new().with("teselaHistoryRetention", window);
    let r = c.run("admin", Document::new().with("setClusterParameter", set));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    std::thread::sleep(HISTORY_SETTLE);
    for id in [scanning, sorted] {
        // A round of the threshold may still be on its way: the cursor reads on until it ends, which must be 239.
        let failed = until("the threshold to pass the statement's mark", || {
            let r = c.run("shop", more(id).with("batchSize", 1));
            if r.get("ok") != Some(&Value::Double(1.0)) {
                return Some(r);
            }
            assert_ne!(cursor_of(&r, "nextBatch").0, 0, "the rows ended first: {r:?}");
            None
        });
        assert_eq!(failed.get("code"), Some(&Value::Int32(239)), "{failed:?}");
        let r = c.run("shop", more(id));
        assert_eq!(r.get("code"), Some(&Value::Int32(43)), "the error killed the cursor: {r:?}");
    }
    until("both statements to end", || (cursor::open_statements() == 0).then_some(()));
    // The node keeps its day of history again for what follows.
    let window = Document::new().with("seconds", 86_400);
    let set = Document::new().with("teselaHistoryRetention", window);
    let r = c.run("admin", Document::new().with("setClusterParameter", set));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
