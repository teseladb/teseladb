//! A statement over a collection spread over cores and nodes (025 FR-039, FR-044, FR-046): its scans run as leaf
//! fragments on the cores and nodes of the collection's ranges, which send their rows to the statement's
//! coordinator, and the statement gives the rows it gives on one core.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, ClientPort, READY, batch, config, docs, ok};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};
#[cfg(target_os = "linux")]
use teseladb_server::procs::start_self;

#[cfg(target_os = "linux")]
const DB: &str = "spread";
#[cfg(target_os = "linux")]
const ROWS: i32 = 3000;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core",
                a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core,
            ),
            (
                "a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node",
                a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node,
            ),
        ],
        &[("node", |a| config(a.join.clone()))],
    );
}

/// The statements and the rows one core gives for `docs(0..ROWS)` (`_id` = i, `v` = 10 i).
#[cfg(target_os = "linux")]
fn statements() -> Vec<(&'static str, Vec<Document>)> {
    let ids = |range: std::ops::Range<i64>| -> Vec<Document> {
        range.map(|i| Document::new().with("_id", Value::Int64(i))).collect()
    };
    let total: i64 = (0..i64::from(ROWS)).map(|i| i * 10).sum();
    let sevens = (0..i64::from(ROWS)).filter(|i| i % 7 == 3).count();
    vec![
        (
            "SELECT count(*) AS n, sum(v) AS s FROM events",
            vec![
                Document::new()
                    .with("n", Value::Int64(i64::from(ROWS)))
                    .with("s", Value::Int64(total)),
            ],
        ),
        ("SELECT _id FROM events WHERE v >= 29000 ORDER BY _id", ids(2900..3000)),
        (
            "SELECT count(*) AS n FROM events WHERE _id % 7 = 3",
            vec![Document::new().with("n", Value::Int64(sevens as i64))],
        ),
        (
            "SELECT a._id FROM events AS a JOIN events AS b ON a._id = b._id + 1 WHERE a._id < 4 ORDER BY a._id",
            ids(1..4),
        ),
    ]
}

/// The rows `sql` gives through `c`, or its error.
#[cfg(target_os = "linux")]
fn rows(c: &mut Client, sql: &str) -> Result<Vec<Document>, Document> {
    let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
    if !ok(&r) {
        return Err(r);
    }
    Ok(batch(&r, "firstBatch")
        .into_iter()
        .map(|row| match row {
            Value::Document(d) => d,
            other => panic!("a row that is not a document: {other:?}"),
        })
        .collect())
}

#[cfg(target_os = "linux")]
fn load(node: &impl ClientPort) {
    let mut c = Client::new(node);
    let r = c.run(DB, Document::new().with("create", "events"));
    assert!(ok(&r), "{r:?}");
    for from in (0..ROWS).step_by(500) {
        let insert =
            Document::new().with("insert", "events").with("documents", docs(from..from + 500));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
}

#[cfg(target_os = "linux")]
fn a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core()
 {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    load(&node);
    let (before, _) = teseladb_server::sql_host::fragments_run();
    let mut c = Client::new(&node);
    for (sql, want) in statements() {
        assert_eq!(rows(&mut c, sql), Ok(want), "{sql}");
    }
    let (after, cores) = teseladb_server::sql_host::fragments_run();
    assert!(after > before, "no fragment ran: {before} then {after}");
    assert!(cores.count_ones() >= 2, "the fragments ran on the cores {cores:#b} only");
    // Once answered, no statement holds a place or waits.
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node() {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let others: Vec<_> = (0..2)
        .map(|_| {
            let p = start_self("node", &seed, None, &[]);
            assert!(p.wait_ready(READY), "a node did not join");
            p
        })
        .collect();
    load(&first);
    for node in std::iter::once(&first).chain(&others) {
        let mut c = Client::new(node);
        for (sql, want) in statements() {
            // A node that joined late may not know the collection for a moment.
            let end = Instant::now() + READY;
            let got = loop {
                let got = rows(&mut c, sql);
                if got.as_ref() == Ok(&want) || Instant::now() >= end {
                    break got;
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            assert_eq!(got, Ok(want), "{sql} on {:?}", node.client_port());
        }
    }
    assert!(others.into_iter().chain([first]).map(|p| p.stop()).all(|s| s.success()));
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
