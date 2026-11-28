//! Reads of a collection spread over partitions (003 FR-012, D-186) see every write their client
//! was answered before: an unordered insert over several partitions and a multi update, each
//! followed at once by the aggregation that counts the client's documents, as the control
//! aggregation of the one-node load does, on a node of four cores whose partitions get their own
//! ranges while the client writes.
#![cfg(target_os = "linux")]

mod common;

use common::{Client, READY, ok};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};

const ROUNDS: i32 = 300;

fn count_and_sum(c: &mut Client) -> (i64, i64) {
    let matched = Document::new().with("$match", Document::new().with("c", 1));
    let sum = |f: Value| Value::Document(Document::new().with("$sum", f));
    let spec = Document::new()
        .with("_id", Value::Null)
        .with("n", sum(1.into()))
        .with("v", sum("$v".into()));
    let group = Document::new().with("$group", spec);
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![matched.into(), group.into()]))
        .with("cursor", Document::new());
    let r = c.run("app", cmd);
    assert!(ok(&r), "{r:?}");
    let first = common::batch(&r, "firstBatch");
    let Some(Value::Document(d)) = first.first() else { return (0, 0) };
    let number = |k: &str| match d.get(k) {
        Some(Value::Int32(i)) => i64::from(*i),
        Some(Value::Int64(i)) => *i,
        other => panic!("{k}: {other:?}"),
    };
    (number("n"), number("v"))
}

#[test]
fn a_client_s_aggregation_sees_each_write_it_was_answered() {
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    let (mut n, mut v) = (0i64, 0i64);
    for round in 0..ROUNDS {
        // Five new documents over the partitions, unordered.
        let docs: Vec<Value> = (0..5)
            .map(|k| {
                let id = round * 5 + k;
                Value::Document(Document::new().with("_id", id).with("c", 1).with("v", 0))
            })
            .collect();
        let insert = Document::new()
            .with("insert", "c")
            .with("documents", Value::Array(docs))
            .with("ordered", false);
        assert!(ok(&c.run("app", insert)));
        n += 5;
        // One in three rounds, every document of the client one more.
        if round % 3 == 0 {
            let u = Document::new()
                .with("q", Document::new().with("c", 1))
                .with("u", Document::new().with("$inc", Document::new().with("v", 1)))
                .with("multi", true);
            let updates = Value::Array(vec![u.into()]);
            assert!(
                ok(&c.run("app", Document::new().with("update", "c").with("updates", updates)))
            );
            v += n;
        }
        assert_eq!(count_and_sum(&mut c), (n, v), "round {round}");
    }
}

#[test]
fn a_client_s_aggregation_sees_each_transaction_over_partitions_it_committed() {
    // A transaction's writes in several partitions go across ranges: the range of its record
    // answers the commit, and the next read still sees every document (control_agg of p7, p8).
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![7; 16] });
    let mut n = 0i64;
    for round in 0..ROUNDS {
        let txn = |cmd: Document, start: bool| {
            let cmd = cmd.with("lsid", lsid.clone()).with("txnNumber", i64::from(round) + 1);
            let cmd = if start { cmd.with("startTransaction", true) } else { cmd };
            cmd.with("autocommit", false)
        };
        let docs: Vec<Value> = (0..4)
            .map(|k| {
                let id = round * 4 + k;
                Value::Document(Document::new().with("_id", id).with("c", 1).with("v", 0))
            })
            .collect();
        let insert = Document::new().with("insert", "c").with("documents", Value::Array(docs));
        let r = c.run("app", txn(insert, true));
        assert!(ok(&r), "{r:?}");
        let r = c.run("admin", txn(Document::new().with("commitTransaction", 1), false));
        assert!(ok(&r), "{r:?}");
        n += 4;
        assert_eq!(count_and_sum(&mut c).0, n, "round {round}");
    }
}

/// The `_id` and `v` of the documents a `find` of `filter` sorted by `sort` gives, by batches of
/// `size`: its first batch, then each `getMore` until the cursor ends.
/// 010 FR-037: the planner keeps the multikey marks of an index while the ranges that hold them
/// note no entry that writes one, and a write that leaves a mark is noted before its document
/// can be read. A read by an index between two bounds finds only the documents whose value is
/// between them while the index holds no array; once a document with an array is written, the
/// same read finds it too, by one of its values above the first bound and another below the
/// second, which only a plan that knows the index is multikey reads.
#[test]
fn a_read_by_an_index_plans_with_the_mark_a_write_just_left() {
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let create = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", create)));
    let insert = |c: &mut Client, docs: Vec<Value>| {
        let cmd = Document::new().with("insert", "c").with("documents", Value::Array(docs));
        assert!(ok(&c.run("app", cmd)));
    };
    insert(
        &mut c,
        (0..200).map(|i| Document::new().with("_id", i).with("v", i % 10).into()).collect(),
    );
    let between = Document::new().with("v", Document::new().with("$gt", 3).with("$lt", 5));
    let by_id = Document::new().with("_id", 1);
    // Read several times, so that the marks the plan keeps are those of a read before.
    let fours: Vec<i32> = (0..200).filter(|i| i % 10 == 4).collect();
    for _ in 0..3 {
        assert_eq!(read_by_batches(&mut c, (&between, &by_id), 1000), fours);
    }
    // A document whose `v` is an array with a value on each side of the bounds, and none between.
    let array = Value::Array(vec![1.into(), 10.into()]);
    insert(&mut c, vec![Document::new().with("_id", 500).with("v", array).into()]);
    let with_array: Vec<i32> = fours.iter().copied().chain([500]).collect();
    for _ in 0..3 {
        assert_eq!(read_by_batches(&mut c, (&between, &by_id), 1000), with_array);
    }
    node.stop();
}

fn read_by_batches(c: &mut Client, (filter, sort): (&Document, &Document), size: i32) -> Vec<i32> {
    let find = Document::new()
        .with("find", "c")
        .with("filter", filter.clone())
        .with("sort", sort.clone())
        .with("batchSize", size);
    let r = c.run("app", find);
    assert!(ok(&r), "{r:?}");
    let mut got = common::batch(&r, "firstBatch");
    let id_of = |r: &Document| match r.get("cursor") {
        Some(Value::Document(d)) => d.get("id").cloned().unwrap_or(Value::Int64(0)),
        _ => panic!("no cursor in {r:?}"),
    };
    let mut id = id_of(&r);
    while id != Value::Int64(0) {
        let more =
            Document::new().with("getMore", id).with("collection", "c").with("batchSize", size);
        let r = c.run("app", more);
        assert!(ok(&r), "a getMore after {} documents: {r:?}", got.len());
        got.extend(common::batch(&r, "nextBatch"));
        id = id_of(&r);
    }
    got.iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(i)) => *i,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A collection spread over partitions read in key order, forward and backward, by `_id` and by
/// an index, in one batch and by batches that `getMore` goes on with, gives each document once
/// and in its order (25-11-2026, 0.2.1: a read backward took each partition's rows forward and
/// gave repeated documents out of order, and a cursor's `getMore` read in the partition's
/// numbers ended after its first batch).
#[test]
fn a_collection_over_partitions_reads_in_order_forward_and_backward_by_batches() {
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let r = c.run(
        "app",
        Document::new()
            .with("createIndexes", "c")
            .with("indexes", Value::Array(vec![index.into()])),
    );
    assert!(ok(&r), "{r:?}");
    const N: i32 = 3000;
    for chunk in (0..N).collect::<Vec<_>>().chunks(500) {
        let docs: Vec<Value> = chunk
            .iter()
            .map(|&i| Value::Document(Document::new().with("_id", i).with("v", i % 17)))
            .collect();
        let r =
            c.run("app", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
        assert!(ok(&r), "{r:?}");
    }
    let by_id: Vec<i32> = (0..N).collect();
    let by_v: Vec<i32> = {
        let mut ids: Vec<i32> = (0..N).filter(|i| i % 17 >= 3).collect();
        ids.sort_by_key(|i| (i % 17, *i));
        ids
    };
    let none = Document::new();
    let from_3 = Document::new().with("v", Document::new().with("$gte", 3));
    let reads: [(&Document, Document, Vec<i32>); 4] = [
        (&none, Document::new().with("_id", 1), by_id.clone()),
        (&none, Document::new().with("_id", -1), by_id.iter().rev().copied().collect()),
        (&from_3, Document::new().with("v", 1).with("_id", 1), by_v.clone()),
        (
            &from_3,
            Document::new().with("v", -1).with("_id", -1),
            by_v.iter().rev().copied().collect(),
        ),
    ];
    for (filter, sort, want) in &reads {
        for size in [100_000, 10] {
            let got = read_by_batches(&mut c, (filter, sort), size);
            assert_eq!(got.len(), want.len(), "{filter:?} {sort:?} by {size}");
            assert_eq!(&got, want, "{filter:?} {sort:?} by {size}");
        }
    }
}

/// A retryable write of a collection with a secondary index looks for the result an earlier
/// send may have left across ranges (009 FR-003) where its connection runs, in the view of the
/// range that would hold it (005 FR-028): no core reads a key for it. Before, each such write
/// made a trip to a core first, 670,796 point reads of the cores for 648,448 write commands of
/// the one-node load (002 run n12r).
#[test]
fn a_retryable_write_asks_no_core_for_the_result_of_an_earlier_send() {
    /// The point reads the cores served ([`teseladb_server::data::CoreRead::Point`]).
    fn point_reads() -> u64 {
        let all = teseladb_server::data::CoreRead::ALL;
        let at = all
            .iter()
            .position(|k| *k == teseladb_server::data::CoreRead::Point)
            .expect("the kind of a point read");
        teseladb_server::data::core_reads()[at].0
    }
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", indexes)));
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![9; 16] });
    let mut next = 0i32;
    let mut insert = |c: &mut Client| {
        next += 1;
        let doc = Document::new().with("_id", next).with("v", next * 10);
        let cmd = Document::new()
            .with("insert", "c")
            .with("documents", Value::Array(vec![doc.into()]))
            .with("lsid", lsid.clone())
            .with("txnNumber", i64::from(next));
        let r = c.run("app", cmd);
        assert!(ok(&r), "{r:?}");
        assert_eq!(r.get("n"), Some(&Value::Int32(1)), "{r:?}");
    };
    // The ranges of a new collection may still be on their way to their cores, and a view that
    // does not serve a key sends its read to a core: the next round tries again.
    common::until("retryable writes that ask no core for an earlier result", || {
        let before = point_reads();
        for _ in 0..20 {
            insert(&mut c);
        }
        (point_reads() == before).then_some(())
    });
    // A statement sent again is answered once, as before.
    let doc = Document::new().with("_id", -1).with("v", -10);
    let again = Document::new()
        .with("insert", "c")
        .with("documents", Value::Array(vec![doc.into()]))
        .with("lsid", lsid.clone())
        .with("txnNumber", 1_000_000i64);
    let first = c.run("app", again.clone());
    assert!(ok(&first), "{first:?}");
    let second = c.run("app", again);
    assert!(ok(&second), "{second:?}");
    assert_eq!(second.get("n"), Some(&Value::Int32(1)), "{second:?}");
    let count = c.run(
        "app",
        Document::new().with("count", "c").with("query", Document::new().with("_id", -1)),
    );
    assert_eq!(count.get("n"), Some(&Value::Int32(1)), "{count:?}");
    node.stop();
}
