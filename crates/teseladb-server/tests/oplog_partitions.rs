//! 003 FR-012 (D-186) with 018 FR-009 and 014 FR-003 on a node of two cores: a collection created
//! with `create` is spread over a partition per core, and the inserts into it show in
//! `local.oplog.rs` whatever partition each document went to, as its change stream gives them.
#![cfg(target_os = "linux")]

#[path = "common/mod.rs"]
mod common;

use common::{Client, batch, config, docs, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::Node;

const DB: &str = "shop";
const COLL: &str = "spread";
/// Documents enough for both partitions of a node of two cores to get some.
const DOCS: i32 = 20;

fn run_ok(c: &mut Client, db: &str, cmd: Document) -> Document {
    let r = c.run(db, cmd);
    assert!(ok(&r), "{r:?}");
    r
}

/// The `_id`s of the inserts into `ns` the oplog holds, those an `applyOps` groups included,
/// sorted.
fn oplog_inserts(c: &mut Client, ns: &str) -> Vec<i32> {
    let find = Document::new().with("find", "oplog.rs").with("batchSize", 100_000);
    let mut ids = Vec::new();
    for e in batch(&run_ok(c, "local", find), "firstBatch") {
        let Value::Document(e) = e else { continue };
        let grouped = match e.get("o") {
            Some(Value::Document(o)) => o.get("applyOps").cloned(),
            _ => None,
        };
        let entries = match grouped {
            Some(Value::Array(g)) => g,
            _ => vec![Value::Document(e)],
        };
        for g in entries {
            let Value::Document(g) = g else { continue };
            if g.get("ns") != Some(&Value::from(ns)) || g.get("op") != Some(&Value::from("i")) {
                continue;
            }
            if let Some(Value::Document(o)) = g.get("o")
                && let Some(Value::Int32(id)) = o.get("_id")
            {
                ids.push(*id);
            }
        }
    }
    ids.sort_unstable();
    ids
}

/// The `_id`s of the inserts a change stream opened at `cursor` gives in one `getMore`.
fn stream_inserts(c: &mut Client, cursor: i64) -> Vec<i32> {
    let more =
        Document::new().with("getMore", cursor).with("collection", COLL).with("maxTimeMS", 200);
    let events = batch(&run_ok(c, DB, more), "nextBatch");
    events
        .iter()
        .filter_map(|e| match e {
            Value::Document(e) => match e.get("documentKey") {
                Some(Value::Document(k)) => match k.get("_id") {
                    Some(Value::Int32(i)) => Some(*i),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn the_oplog_gives_the_inserts_of_every_partition_as_the_change_stream_does() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(common::READY));
    let mut c = Client::new(&node);
    run_ok(&mut c, DB, Document::new().with("create", COLL));
    let stream = Document::new()
        .with("aggregate", COLL)
        .with(
            "pipeline",
            Value::Array(vec![Value::Document(
                Document::new().with("$changeStream", Document::new()),
            )]),
        )
        .with("cursor", Document::new());
    let r = run_ok(&mut c, DB, stream);
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let Some(Value::Int64(stream_id)) = cursor.get("id") else { panic!("{r:?}") };
    let stream_id = *stream_id;

    run_ok(&mut c, DB, Document::new().with("insert", COLL).with("documents", docs(0..DOCS)));
    let all: Vec<i32> = (0..DOCS).collect();
    let mut streamed = Vec::new();
    until("every insert in the change stream", || {
        streamed.extend(stream_inserts(&mut c, stream_id));
        (streamed.len() >= all.len()).then_some(())
    });
    streamed.sort_unstable();
    assert_eq!(streamed, all);
    assert_eq!(oplog_inserts(&mut c, &format!("{DB}.{COLL}")), all);
    node.stop();
}
