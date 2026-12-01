//! 025, the original's `AggregateStatistics` for `min` and `max`: on a node whose compactions write the bounds of the
//! column blocks (pinned, as a measurement run pins them until FR-059 lets the piece in), and `SELECT min(v),
//! max(v)` answers the pieces whose documents are all in such blocks from those bounds, without reading them. The
//! answer is the one a scan gives.
#![cfg(target_os = "linux")]

mod common;

use common::{Client, READY, batch, docs, ok, until, wait_sql_ready_with};
use std::fs;
use std::path::PathBuf;
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;

use teseladb_server::backend::pieces_bounded_at_mark;
use teseladb_server::node::{Node, NodeConfig, lock_dir};

const DOCS: i32 = 4000;

fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("not an integer: {other:?}"),
    }
}

/// A data directory removed when the test ends: the scan reads the blocks the cache lacks from the files.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The one row of `sql` over collection `c` of database `app`.
fn row(c: &mut Client, sql: &str) -> Document {
    let r = c.run("app", Document::new().with("sql", sql).with("batchSize", 10));
    assert!(ok(&r), "{sql}: {r:?}");
    match batch(&r, "firstBatch").as_slice() {
        [Value::Document(row)] => row.clone(),
        other => panic!("{sql}: one row expected, got {other:?}"),
    }
}

#[test]
fn min_and_max_of_a_compacted_collection_come_from_the_bounds_of_its_blocks_and_equal_the_scan() {
    let dir = Dir(std::env::temp_dir().join(format!("teseladb-sql-bounds-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    // The bounds pinned, as a measurement run pins them (FR-059): no piece has been let in by default.
    let mut config =
        NodeConfig { cores: Some(1), data_dir: Some(dir.0.clone()), ..common::config(Vec::new()) };
    config.lsm = config.lsm.with_column_pieces_from(Some("bounds"));
    assert!(config.lsm.column_pieces_pinned && config.lsm.column_pieces.bounds);
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(config, DiskPlace::Files(dir.0.clone()), Some(lock)).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let compact = Document::new().with("compact", "c").with("force", true);
    assert!(ok(&c.run("app", compact)));

    // The oracle: a filter every document passes makes the fragments read their documents.
    let scanned = row(&mut c, "SELECT min(v) AS lo, max(v) AS hi FROM c WHERE v >= 0");
    let want = (0, i64::from(DOCS - 1) * 10);
    assert_eq!((int(scanned.get("lo")), int(scanned.get("hi"))), want, "{scanned:?}");
    let bounded = until("min and max from the bounds of the blocks", || {
        let before = pieces_bounded_at_mark();
        let r = row(&mut c, "SELECT min(v) AS lo, max(v) AS hi FROM c");
        (pieces_bounded_at_mark() > before).then_some(r)
    });
    assert_eq!((int(bounded.get("lo")), int(bounded.get("hi"))), want, "{bounded:?}");
    // A document written after the compaction is in the memtable: the pieces it may change are read, and the answer
    // still is the scan's.
    let insert = Document::new().with("insert", "c").with("documents", docs(DOCS..DOCS + 1));
    assert!(ok(&c.run("app", insert)));
    let after = row(&mut c, "SELECT min(v) AS lo, max(v) AS hi FROM c");
    assert_eq!(
        (int(after.get("lo")), int(after.get("hi"))),
        (0, i64::from(DOCS) * 10),
        "{after:?}"
    );
    node.stop();
}
