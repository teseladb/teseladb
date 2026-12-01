//! 025 T101 (FR-045, FR-029, 012 FR-037 and FR-039): a range is cut into pieces at the block bounds of its view; the
//! pieces wait in the node's common queue, with those of the folds, and a fold thread takes them when the node has
//! them, the reactor that is free when it has none; a node told to fold each range on its core reads each piece where
//! its fragment runs. Whoever reads them, the statement gives the same rows.
//!
//! The pieces of this binary cover at most [`PIECE_BYTES`] of blocks (`sql::pieces::set_piece_bytes`), so a range of
//! a few thousand documents in table files is several pieces; each test runs in a process of its own.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, DataDir, READY, batch, config, docs, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_lsm::LsmConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig, lock_dir};
#[cfg(target_os = "linux")]
use teseladb_server::sql_host::pieces_read;

#[cfg(target_os = "linux")]
const DB: &str = "pieces";
#[cfg(target_os = "linux")]
const COLL: &str = "c";
/// Documents of the collection: several memtables of [`MEMTABLE`] go to table files.
#[cfg(target_os = "linux")]
const DOCS: i32 = 20_000;
#[cfg(target_os = "linux")]
const MEMTABLE: u64 = 64 << 10;
/// The most bytes of blocks a piece of this binary covers.
#[cfg(target_os = "linux")]
const PIECE_BYTES: u64 = 16 << 10;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "the_pieces_of_a_range_are_read_by_the_reactors_that_are_free",
                the_pieces_of_a_range_are_read_by_the_reactors_that_are_free,
            ),
            (
                "a_node_with_fold_threads_reads_the_pieces_on_them",
                a_node_with_fold_threads_reads_the_pieces_on_them,
            ),
            (
                "a_node_told_to_fold_on_its_cores_reads_each_piece_where_its_fragment_runs",
                a_node_told_to_fold_on_its_cores_reads_each_piece_where_its_fragment_runs,
            ),
        ],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// A node of four cores on `dir` with `cfg`'s fold threads and pieces, and the collection of `docs(0..DOCS)` in table
/// files.
#[cfg(target_os = "linux")]
fn loaded(
    dir: &DataDir,
    fold_threads: Option<usize>,
    fold_pieces: Option<usize>,
) -> (Node, Client) {
    teseladb_server::sql::pieces::set_piece_bytes(PIECE_BYTES);
    let lsm = LsmConfig { memtable_bytes: MEMTABLE, keep_written: false, ..LsmConfig::default() };
    let cfg = NodeConfig {
        cores: Some(4),
        data_dir: Some(dir.0.clone()),
        lsm,
        fold_threads,
        fold_pieces,
        ..config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("create", COLL));
    assert!(ok(&r), "{r:?}");
    for from in (0..DOCS).step_by(1_000) {
        let insert =
            Document::new().with("insert", COLL).with("documents", docs(from..from + 1_000));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    // The memtables go to files in the background: the view's blocks bound the pieces.
    until("the documents in table files", || (tables(&dir.0) > 1).then_some(()));
    (node, c)
}

/// Table files under `dir`, at any depth.
#[cfg(target_os = "linux")]
fn tables(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.path() {
            p if p.is_dir() => tables(&p),
            p => usize::from(p.extension().is_some_and(|x| x == "sst")),
        })
        .sum()
}

#[cfg(target_os = "linux")]
fn int(row: &Value, field: &str) -> Option<i64> {
    let Value::Document(row) = row else { return None };
    match row.get(field) {
        Some(Value::Int64(n)) => Some(*n),
        Some(Value::Int32(n)) => Some(i64::from(*n)),
        _ => None,
    }
}

/// Runs the statements whose answers the tests know, and checks them: a count and a sum, a filter, and every `_id`
/// in order.
#[cfg(target_os = "linux")]
fn check_answers(c: &mut Client) {
    let run = |c: &mut Client, sql: &str| {
        let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 1_000_000));
        assert!(ok(&r), "{sql}: {r:?}");
        batch(&r, "firstBatch")
    };
    let rows = run(c, "SELECT count(*) AS n, sum(v) AS s FROM c");
    let docs = i64::from(DOCS);
    assert_eq!(int(&rows[0], "n"), Some(docs));
    assert_eq!(int(&rows[0], "s"), Some((0..docs).map(|i| i * 10).sum::<i64>()));
    let rows = run(c, "SELECT count(*) AS n FROM c WHERE v % 7 = 3");
    let sevens = (0..docs).filter(|i| (i * 10) % 7 == 3).count();
    assert_eq!(int(&rows[0], "n"), Some(i64::try_from(sevens).expect("a count")));
    let rows = run(c, "SELECT _id FROM c ORDER BY _id");
    let ids: Vec<Option<i64>> = rows.iter().map(|row| int(row, "_id")).collect();
    assert_eq!(ids, (0..docs).map(Some).collect::<Vec<_>>(), "every row once, in order");
}

#[cfg(target_os = "linux")]
fn the_pieces_of_a_range_are_read_by_the_reactors_that_are_free() {
    let dir = DataDir::new("sql-pieces-reactors");
    let (node, mut c) = loaded(&dir, Some(0), None);
    let (here, reactors, fold_threads) = pieces_read();
    check_answers(&mut c);
    let after = pieces_read();
    assert!(after.1 > reactors + 3, "the reactors read {} pieces", after.1 - reactors);
    assert_eq!(after.2, fold_threads, "the node has no fold thread");
    assert_eq!(after.0, here, "no piece was read where its fragment runs");
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_node_with_fold_threads_reads_the_pieces_on_them() {
    let dir = DataDir::new("sql-pieces-fold");
    let (node, mut c) = loaded(&dir, Some(2), None);
    let (here, reactors, fold_threads) = pieces_read();
    check_answers(&mut c);
    let after = pieces_read();
    assert!(after.2 > fold_threads + 3, "the fold threads read {} pieces", after.2 - fold_threads);
    assert_eq!((after.0, after.1), (here, reactors), "every piece went to a fold thread");
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_node_told_to_fold_on_its_cores_reads_each_piece_where_its_fragment_runs() {
    let dir = DataDir::new("sql-pieces-here");
    let (node, mut c) = loaded(&dir, Some(0), Some(0));
    let (here, reactors, fold_threads) = pieces_read();
    check_answers(&mut c);
    let after = pieces_read();
    assert!(after.0 > here + 3, "{} pieces read where their fragment runs", after.0 - here);
    assert_eq!((after.1, after.2), (reactors, fold_threads));
    node.stop();
}
