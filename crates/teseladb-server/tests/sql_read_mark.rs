//! The mark a SQL statement reads at (025 FR-023, T074): every table of a statement at one mark, a write confirmed
//! with `majority` visible to a `majority` statement, a statement after a cluster time sees what came before it, and
//! a statement at a mark below the history answers `SnapshotTooOld` (239).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, ClientPort, HeldFragments, READY, batch, config, docs, ok};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
const DB: &str = "marks";
#[cfg(target_os = "linux")]
const ROWS: i32 = 1000;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "every_table_of_a_statement_is_read_at_its_one_mark",
                every_table_of_a_statement_is_read_at_its_one_mark,
            ),
            (
                "a_write_confirmed_with_majority_is_seen_by_a_majority_statement",
                a_write_confirmed_with_majority_is_seen_by_a_majority_statement,
            ),
            (
                "a_statement_after_a_cluster_time_sees_the_writes_before_it",
                a_statement_after_a_cluster_time_sees_the_writes_before_it,
            ),
            (
                "a_statement_at_a_mark_below_the_history_answers_snapshot_too_old",
                a_statement_at_a_mark_below_the_history_answers_snapshot_too_old,
            ),
        ],
        &[("node", |a| config(a.join.clone()))],
    );
}

/// A node of four cores with the collections `a` and `b` of `docs(0..ROWS)`.
#[cfg(target_os = "linux")]
fn loaded() -> Node {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    for table in ["a", "b"] {
        let r = c.run(DB, Document::new().with("create", table));
        assert!(ok(&r), "{r:?}");
        for from in (0..ROWS).step_by(500) {
            let insert =
                Document::new().with("insert", table).with("documents", docs(from..from + 500));
            let r = c.run(DB, insert);
            assert!(ok(&r), "{r:?}");
        }
    }
    node
}

/// The reply of `sql` with the read concern `concern`.
#[cfg(target_os = "linux")]
fn run(c: &mut Client, sql: &str, concern: Option<Document>) -> Document {
    let mut cmd = Document::new().with("sql", sql).with("batchSize", 100_000);
    if let Some(concern) = concern {
        cmd = cmd.with("readConcern", concern);
    }
    c.run(DB, cmd)
}

/// The count `n` of the first row of `reply`.
#[cfg(target_os = "linux")]
fn count(reply: &Document) -> Option<i64> {
    match batch(reply, "firstBatch").first() {
        Some(Value::Document(row)) => match row.get("n") {
            Some(Value::Int64(n)) => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn insert_one(c: &mut Client, table: &str, at: i32, majority: bool) -> Document {
    let mut insert = Document::new().with("insert", table).with("documents", docs(at..at + 1));
    if majority {
        insert = insert.with("writeConcern", Document::new().with("w", "majority"));
    }
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    r
}

/// Two tables written to between the statement's mark and its reads: neither write is in its rows.
#[cfg(target_os = "linux")]
fn every_table_of_a_statement_is_read_at_its_one_mark() {
    let node = loaded();
    let port = node.client_port();
    let sql = "SELECT count(*) AS n FROM a JOIN b ON a._id = b._id";
    let held = HeldFragments::hold();
    // The statement has a deadline: one that never ends answers MaxTimeMSExpired instead of waiting.
    let limit = i64::try_from(READY.as_millis()).unwrap_or(i64::MAX);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let cmd =
            Document::new().with("sql", sql).with("batchSize", 100_000).with("maxTimeMS", limit);
        let _ = tx.send(Client::new(&port).run(DB, cmd));
    });
    let end = Instant::now() + READY;
    while teseladb_server::sql_host::fragments_held() == 0 {
        assert!(Instant::now() < end, "no fragment of the statement came within {READY:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut c = Client::new(&node);
    insert_one(&mut c, "a", ROWS, false);
    insert_one(&mut c, "b", ROWS, false);
    drop(held);
    // At most the statement's deadline and a margin: past it the test fails, saying so, rather than waiting.
    let waited = READY + READY;
    let reply = rx
        .recv_timeout(waited)
        .unwrap_or_else(|e| panic!("the held statement gave no answer within {waited:?}: {e}"));
    assert!(ok(&reply), "the held statement: {reply:?}");
    assert_eq!(count(&reply), Some(i64::from(ROWS)), "{reply:?}");
    assert_eq!(count(&run(&mut c, sql, None)), Some(i64::from(ROWS) + 1));
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_write_confirmed_with_majority_is_seen_by_a_majority_statement() {
    let node = loaded();
    let mut c = Client::new(&node);
    insert_one(&mut c, "a", ROWS, true);
    let concern = Document::new().with("level", "majority");
    let r = run(&mut c, "SELECT count(*) AS n FROM a", Some(concern));
    assert!(ok(&r), "{r:?}");
    assert_eq!(count(&r), Some(i64::from(ROWS) + 1), "{r:?}");
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_statement_after_a_cluster_time_sees_the_writes_before_it() {
    let node = loaded();
    let mut c = Client::new(&node);
    let r = insert_one(&mut c, "b", ROWS, false);
    let then = r.get("operationTime").cloned().expect("the insert's operation time");
    let concern = Document::new().with("level", "local").with("afterClusterTime", then);
    let r = run(&mut c, "SELECT count(*) AS n FROM a JOIN b ON a._id = b._id", Some(concern));
    assert!(ok(&r), "{r:?}");
    // `a` lacks the row `b` gained: the join counts the rows both hold, and `b` alone the new one.
    assert_eq!(count(&r), Some(i64::from(ROWS)), "{r:?}");
    let r = run(&mut c, "SELECT count(*) AS n FROM b", None);
    assert_eq!(count(&r), Some(i64::from(ROWS) + 1), "{r:?}");
    node.stop();
}

/// How long the GC threshold takes to pass a mark once the history is one second: the window and a round of the
/// threshold, which rises every second at most.
#[cfg(target_os = "linux")]
const HISTORY_SETTLE: Duration = Duration::from_secs(3);

/// A mark after the database was made, which the history then leaves behind. A mark before the database was made
/// (`Timestamp(1, 1)`) answers `MigrationConflict` (272) first, for SQL as for every read at a cluster time, as the
/// reference router does (`txn_concern::causal_mark`).
#[cfg(target_os = "linux")]
fn a_statement_at_a_mark_below_the_history_answers_snapshot_too_old() {
    let node = loaded();
    let mut c = Client::new(&node);
    let r = insert_one(&mut c, "a", ROWS, false);
    let old = r.get("operationTime").cloned().expect("the insert's operation time");
    let window = Document::new().with("seconds", 1);
    let set = Document::new().with("teselaHistoryRetention", window);
    let r = c.run("admin", Document::new().with("setClusterParameter", set));
    assert!(ok(&r), "{r:?}");
    std::thread::sleep(HISTORY_SETTLE);
    let concern = Document::new().with("level", "snapshot").with("atClusterTime", old);
    // A round of the threshold may still be on its way: the statement is sent again until it fails, with 239.
    let r = common::until("the threshold to pass the mark", || {
        let r = run(&mut c, "SELECT count(*) AS n FROM a", Some(concern.clone()));
        (!ok(&r)).then_some(r)
    });
    assert_eq!(r.get("code"), Some(&Value::Int32(239)), "{r:?}");
    assert_eq!(r.get("codeName"), Some(&Value::String("SnapshotTooOld".into())), "{r:?}");
    node.stop();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
