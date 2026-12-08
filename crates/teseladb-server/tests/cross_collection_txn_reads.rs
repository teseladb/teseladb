//! Transactions over two collections in different ranges, one born on its first insert, are
//! committed across ranges: intents, a record, then the resolution of the intents (008 FR-001 to
//! FR-005), each document's change meta (014) with it. Once the writers stop, a read of each
//! whole collection, by MQL and by SQL, gives every document as BSON. F004 of the 026 tester
//! (08-12-2026, cycle 1 round r03): the quiet read of a collection written that way failed with
//! 22 «stored document with a broken frame».
#![cfg(target_os = "linux")]

mod common;

use common::{Client, READY, batch, config, ok, wait_sql_ready_with};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_lsm::LsmConfig;
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "f004x";
/// Transactions, each writing a document of both collections.
const TXNS: i64 = 2_000;
const MEMTABLE: u64 = 64 << 10;
/// Documents of each collection the transactions write again and again.
const KEPT: i64 = 20;

fn lsid() -> Document {
    Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![3; 16] })
}

/// A statement of transaction `txn`: the first one starts it.
fn in_txn(cmd: Document, txn: i64, first: bool) -> Document {
    let cmd =
        cmd.with("lsid", lsid()).with("txnNumber", Value::Int64(txn)).with("autocommit", false);
    match first {
        true => cmd.with("startTransaction", true),
        false => cmd,
    }
}

/// `$set` of `v` on document `id` of `coll`, inserting it the first time.
fn set(coll: &str, id: i64, v: i64) -> Document {
    let q = Document::new().with("_id", id);
    let u = Document::new().with("$set", Document::new().with("v", v).with("pad", "x".repeat(64)));
    let one = Document::new().with("q", q).with("u", u).with("upsert", true);
    Document::new().with("update", coll).with("updates", vec![one.into()])
}

/// Every document of `coll` by `find` in batches of 7, and the errors it met.
fn read_all(c: &mut Client, coll: &str) -> (usize, Vec<String>) {
    let find =
        Document::new().with("find", coll).with("filter", Document::new()).with("batchSize", 7);
    let r = c.run(DB, find);
    if !ok(&r) {
        return (0, vec![format!("find: {r:?}")]);
    }
    let mut n = batch(&r, "firstBatch").len();
    let mut id = match r.get("cursor") {
        Some(Value::Document(cur)) => cur.get("id").cloned().unwrap_or(Value::Int64(0)),
        _ => Value::Int64(0),
    };
    let mut errors = Vec::new();
    while id != Value::Int64(0) && id != Value::Int32(0) {
        let more = c.run(DB, Document::new().with("getMore", id.clone()).with("collection", coll));
        if !ok(&more) {
            errors.push(format!("getMore: {more:?}"));
            break;
        }
        n += batch(&more, "nextBatch").len();
        id = match more.get("cursor") {
            Some(Value::Document(cur)) => cur.get("id").cloned().unwrap_or(Value::Int64(0)),
            _ => Value::Int64(0),
        };
    }
    (n, errors)
}

#[test]
fn a_quiet_read_after_transactions_over_two_collections_gives_every_document() {
    // Small memtables: the writes reach files, and the old metas their history files (004
    // FR-031, FR-035), as hours of a load do.
    let lsm = LsmConfig { memtable_bytes: MEMTABLE, ..LsmConfig::default() };
    let node =
        Node::start(NodeConfig { lsm, ..config(Vec::new()) }, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    // `a` born on its first insert, outside any transaction, in the range of the node's first
    // collections; `b` created, over its partitions in ranges of their own (D-186): every
    // transaction goes across ranges, as one over two collections a split set apart does.
    assert!(ok(&c.run(DB, Document::new().with("create", "b"))));
    for coll in ["a", "b"] {
        let doc = Document::new().with("_id", -1).with("v", 0);
        let r = c.run(DB, Document::new().with("insert", coll).with("documents", vec![doc.into()]));
        assert!(ok(&r), "{r:?}");
    }
    let mut failed = Vec::new();
    for txn in 1..=TXNS {
        let id = txn % KEPT;
        let r = c.run(DB, in_txn(set("a", id, txn), txn, true));
        let r = match ok(&r) {
            true => c.run(DB, in_txn(set("b", id, txn), txn, false)),
            false => r,
        };
        let end = match ok(&r) {
            true => "commitTransaction",
            false => "abortTransaction",
        };
        let r2 = c.run("admin", in_txn(Document::new().with(end, 1), txn, false));
        if !ok(&r) || !ok(&r2) {
            failed.push(format!("txn {txn}: {r:?} {r2:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
    // Quiet: no write in flight. Every document of each collection, by MQL and by SQL.
    let want = usize::try_from(KEPT).unwrap() + 1;
    for coll in ["a", "b"] {
        assert_eq!(read_all(&mut c, coll), (want, Vec::new()), "find of {coll}");
        let sql = format!("SELECT count(*) AS n, sum(v) AS s FROM {coll}");
        let r = c.run(DB, Document::new().with("sql", sql));
        assert!(ok(&r), "SQL over {coll}: {r:?}");
    }
    node.stop();
}
