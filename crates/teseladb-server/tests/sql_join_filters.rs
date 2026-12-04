//! 025 FR-052 (T110): the bounds of a hash join's build side reach the leaf fragments that still read its probe side,
//! which pass over the blocks whose zone maps fall outside them (`teseladb_sql_blocks_total{kind="pruned"}` where a
//! view serves the part, `kind="core_pruned"` where the range's core reads it at the statement's mark) and drop
//! the rows outside them as they read them; the join gives the rows it gives without them.
//!
//! The probe table is larger than the credit of its exchange (`sqlExchangeCreditBytes` at its least), so its
//! fragments still read when the build side is whole and the bounds come; its documents are in table files of small
//! memtables, the keys in order, so the blocks of the keys outside the bounds are many. Each test runs in a process of
//! its own: a node of one core, whose coordinator runs the join and whose pieces are read where their fragment runs,
//! and a node of four cores with fold threads, whose pieces are read away and whose join may run spread over the
//! cores of its ranges.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use common::{Client, DataDir, READY, batch, config, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_lsm::LsmConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig, lock_dir};

#[cfg(target_os = "linux")]
const DB: &str = "joins";
/// Documents of the probe table `p`: `k` and `_id` from 0, `v = 10 k`.
#[cfg(target_os = "linux")]
const PROBE: i64 = 120_000;
/// Documents of the probe table without a key.
#[cfg(target_os = "linux")]
const PROBE_NULLS: i64 = 10;
/// The first key of the build table `b`, which holds [`BUILD`] keys from it.
#[cfg(target_os = "linux")]
const FIRST: i64 = 60_000;
#[cfg(target_os = "linux")]
const BUILD: i64 = 10;
#[cfg(target_os = "linux")]
const MEMTABLE: u64 = 64 << 10;
/// The most bytes of blocks a piece of this binary covers.
#[cfg(target_os = "linux")]
const PIECE_BYTES: u64 = 16 << 10;
/// The least credit of an exchange (`SQL_EXCHANGE_CREDIT_LEAST`).
#[cfg(target_os = "linux")]
const CREDIT: i64 = 1 << 20;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_join_at_its_coordinator_skips_the_probe_blocks_outside_its_build_keys",
                a_join_at_its_coordinator_skips_the_probe_blocks_outside_its_build_keys,
            ),
            (
                "the_pieces_read_away_skip_the_probe_blocks_outside_the_build_keys",
                the_pieces_read_away_skip_the_probe_blocks_outside_the_build_keys,
            ),
            (
                "the_top_k_of_a_piece_narrows_the_scan_of_its_own_piece",
                the_top_k_of_a_piece_narrows_the_scan_of_its_own_piece,
            ),
            (
                "the_top_k_of_a_piece_read_away_narrows_the_scan_of_its_own_piece",
                the_top_k_of_a_piece_read_away_narrows_the_scan_of_its_own_piece,
            ),
        ],
        &[("node", |a| config(a.join.clone()))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// A node of `cores` cores and `fold_threads` fold threads on `dir`, with the tables of the tests in table files.
#[cfg(target_os = "linux")]
fn loaded(dir: &DataDir, cores: usize, fold_threads: usize) -> (Node, Client) {
    teseladb_server::sql::pieces::set_piece_bytes(PIECE_BYTES);
    let lsm = LsmConfig { memtable_bytes: MEMTABLE, keep_written: false, ..LsmConfig::default() };
    let cfg = NodeConfig {
        cores: Some(u16::try_from(cores).expect("a core count")),
        data_dir: Some(dir.0.clone()),
        lsm,
        fold_threads: Some(fold_threads),
        ..config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let credit = Document::new().with("setParameter", 1).with("sqlExchangeCreditBytes", CREDIT);
    let r = c.run("admin", credit);
    assert!(ok(&r), "{r:?}");
    let insert = |c: &mut Client, coll: &str, docs: Vec<Value>| {
        let r =
            c.run(DB, Document::new().with("insert", coll).with("documents", Value::Array(docs)));
        assert!(ok(&r), "{r:?}");
    };
    for from in (0..PROBE).step_by(1_000) {
        let docs = (from..(from + 1_000).min(PROBE))
            .map(|k| Value::Document(Document::new().with("_id", k).with("k", k).with("v", k * 10)))
            .collect();
        insert(&mut c, "p", docs);
    }
    let nulls = (0..PROBE_NULLS)
        .map(|i| {
            Value::Document(
                Document::new().with("_id", PROBE + i).with("k", Value::Null).with("v", 1_i64),
            )
        })
        .collect();
    insert(&mut c, "p", nulls);
    let mut build: Vec<Value> = (0..BUILD)
        .map(|j| Value::Document(Document::new().with("_id", j).with("k", FIRST + j)))
        .collect();
    // A NULL key and no key: neither matches anything.
    build.push(Value::Document(Document::new().with("_id", 100_i64).with("k", Value::Null)));
    build.push(Value::Document(Document::new().with("_id", 101_i64)));
    insert(&mut c, "b", build);
    // Keys of another type: the join casts the probe side's key to double.
    let mut doubles: Vec<Value> = (0..BUILD)
        .map(|j| Value::Document(Document::new().with("_id", j).with("d", (FIRST + j) as f64)))
        .collect();
    doubles
        .push(Value::Document(Document::new().with("_id", 50_i64).with("d", FIRST as f64 + 0.5)));
    insert(&mut c, "b2", doubles);
    // The memtables go to files in the background: the blocks have zone maps.
    until("the documents in table files", || (tables(&dir.0) > 4).then_some(()));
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

/// The first row of `sql`.
#[cfg(target_os = "linux")]
fn first(c: &mut Client, sql: &str) -> Value {
    let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 1_000_000));
    assert!(ok(&r), "{sql}: {r:?}");
    batch(&r, "firstBatch").into_iter().next().unwrap_or_else(|| panic!("{sql}: no row"))
}

/// The blocks the node's statements ruled out by their zone maps, as `/metrics` gives them: those a view passed over
/// where the fragment read (`kind="pruned"`) and those a range's core passed over for the fragment's filter, reading
/// a part at the statement's mark the view did not serve (`kind="core_pruned"`). Both are the probe side's fragments
/// ruling out blocks (025 FR-052); which one reads a part depends on whether the view applied the mark yet.
#[cfg(target_os = "linux")]
fn pruned() -> u64 {
    let mut out = String::new();
    teseladb_server::sql::metrics::render(&mut out);
    let kind = |name: &str| {
        let prefix = format!("teseladb_sql_blocks_total{{kind=\"{name}\"}} ");
        out.lines()
            .find_map(|line| line.strip_prefix(prefix.as_str()))
            .and_then(|n| n.trim().parse::<u64>().ok())
            .unwrap_or_else(|| panic!("no {name} blocks in {out}"))
    };
    kind("pruned") + kind("core_pruned")
}

/// The join's answer, with every key of the build side matched once.
#[cfg(target_os = "linux")]
fn joined_sum() -> i64 {
    (FIRST..FIRST + BUILD).map(|k| k * 10).sum()
}

/// Runs the join until its probe fragments skipped blocks, at a view or at a range's core ([`pruned`]), checking its
/// answer each time; then the joins whose rows a filter must not change.
#[cfg(target_os = "linux")]
fn check_joins(c: &mut Client) {
    let sql = "SELECT count(*) AS n, sum(p.v) AS s FROM p JOIN b ON p.k = b.k";
    let sent = teseladb_server::sql_dist::filters_sent();
    let before = pruned();
    let mut skipped = false;
    for _ in 0..40 {
        let row = first(c, sql);
        assert_eq!((int(&row, "n"), int(&row, "s")), (Some(BUILD), Some(joined_sum())), "{sql}");
        if pruned() > before {
            skipped = true;
            break;
        }
    }
    assert!(
        skipped,
        "the probe side's fragments ruled out no block; the life of the dynamic filters:\n{}",
        teseladb_server::sql_filter_trace::report()
    );
    assert!(teseladb_server::sql_dist::filters_sent() > sent, "the join sent its bounds");
    // The same join with a key the scan does not read as it is: the filter applies to what the fragments send, and
    // the answer is the same.
    let row = first(c, "SELECT count(*) AS n, sum(p.v) AS s FROM p JOIN b ON p.k + 0 = b.k");
    assert_eq!((int(&row, "n"), int(&row, "s")), (Some(BUILD), Some(joined_sum())));
    // Keys of two types: the probe key cast to double meets every build key, and the half matches none.
    let row = first(c, "SELECT count(*) AS n FROM p JOIN b2 ON p.k = b2.d");
    assert_eq!(int(&row, "n"), Some(BUILD), "a join of an integer key with a double key");
    // A semi join drops the unmatched probe rows too; a left join keeps every probe row, so it sends no bounds.
    let row = first(c, "SELECT count(*) AS n FROM p WHERE p.k IN (SELECT k FROM b)");
    assert_eq!(int(&row, "n"), Some(BUILD), "a semi join");
    let row = first(c, "SELECT count(*) AS n FROM p LEFT JOIN b ON p.k = b.k");
    assert_eq!(int(&row, "n"), Some(PROBE + PROBE_NULLS), "a left join keeps every probe row");
    // NULL keys on both sides match nothing.
    let row = first(c, "SELECT count(*) AS n FROM p JOIN b ON p.k = b.k WHERE p.k IS NULL");
    assert_eq!(int(&row, "n"), Some(0));
}

#[cfg(target_os = "linux")]
fn a_join_at_its_coordinator_skips_the_probe_blocks_outside_its_build_keys() {
    let dir = DataDir::new("sql-join-filters-one");
    let (node, mut c) = loaded(&dir, 1, 0);
    let (here, _, _) = teseladb_server::sql_host::pieces_read();
    check_joins(&mut c);
    assert!(
        teseladb_server::sql_host::pieces_read().0 > here,
        "the pieces were read where their fragment runs"
    );
    node.stop();
}

#[cfg(target_os = "linux")]
fn the_pieces_read_away_skip_the_probe_blocks_outside_the_build_keys() {
    let dir = DataDir::new("sql-join-filters-away");
    let (node, mut c) = loaded(&dir, 4, 2);
    let (_, _, folds) = teseladb_server::sql_host::pieces_read();
    check_joins(&mut c);
    assert!(teseladb_server::sql_host::pieces_read().2 > folds, "the fold threads read pieces");
    node.stop();
}

/// The keys `sql` gives, in its order.
#[cfg(target_os = "linux")]
fn keys(c: &mut Client, sql: &str) -> Vec<Option<i64>> {
    let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 1_000_000));
    assert!(ok(&r), "{sql}: {r:?}");
    batch(&r, "firstBatch").iter().map(|row| int(row, "k")).collect()
}

/// 025 FR-052: the top-k of a piece sends its threshold to the scan of the same piece. The table is one piece of
/// one range here, so no threshold of the coordinator's top-k can come while it is read: the rows of a piece reach
/// the coordinator when the piece ends. The keys grow with the documents, so after the first five rows every block
/// is past the threshold of `ORDER BY k LIMIT 5`, and the scan passes over them by their zone maps. The scan made
/// every row of the piece and its top-k told nearly all of them out: 62 of the 89 ms of the first hundred rows of
/// ten million (025 campaign, profiled pass `o9-all`).
#[cfg(target_os = "linux")]
fn check_top_k(c: &mut Client) {
    teseladb_server::sql::pieces::set_piece_bytes(u64::MAX);
    let before = pruned();
    let sql = "SELECT k FROM p ORDER BY k LIMIT 5";
    assert_eq!(keys(c, sql), (0..5).map(Some).collect::<Vec<_>>(), "{sql}");
    assert!(
        pruned() > before,
        "the scan of the piece ruled out no block by the threshold of its own top-k; the life of the dynamic \
         filters:\n{}",
        teseladb_server::sql_filter_trace::report()
    );
    // Keys that grow as they are read: every row enters and the threshold tightens at every step.
    let sql = "SELECT k FROM p ORDER BY k DESC NULLS LAST LIMIT 5";
    assert_eq!(keys(c, sql), (PROBE - 5..PROBE).rev().map(Some).collect::<Vec<_>>(), "{sql}");
    // With nulls first no bound holds: the rows without a key are the first.
    let sql = "SELECT k FROM p ORDER BY k NULLS FIRST LIMIT 5";
    assert_eq!(keys(c, sql), vec![None; 5], "{sql}");
    // A first key that is no column sends no threshold: the rows are those of the order all the same.
    let sql = "SELECT k FROM p ORDER BY v / 100000, k DESC NULLS LAST LIMIT 3";
    assert_eq!(keys(c, sql), vec![Some(9_999), Some(9_998), Some(9_997)], "{sql}");
}

#[cfg(target_os = "linux")]
fn the_top_k_of_a_piece_narrows_the_scan_of_its_own_piece() {
    let dir = DataDir::new("sql-top-k-own-piece");
    let (node, mut c) = loaded(&dir, 1, 0);
    let (here, _, _) = teseladb_server::sql_host::pieces_read();
    check_top_k(&mut c);
    assert!(
        teseladb_server::sql_host::pieces_read().0 > here,
        "the pieces were read where their fragment runs"
    );
    node.stop();
}

#[cfg(target_os = "linux")]
fn the_top_k_of_a_piece_read_away_narrows_the_scan_of_its_own_piece() {
    let dir = DataDir::new("sql-top-k-own-piece-away");
    let (node, mut c) = loaded(&dir, 4, 2);
    let (_, _, folds) = teseladb_server::sql_host::pieces_read();
    check_top_k(&mut c);
    assert!(teseladb_server::sql_host::pieces_read().2 > folds, "the fold threads read pieces");
    node.stop();
}
