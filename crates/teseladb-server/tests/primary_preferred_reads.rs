//! `primaryPreferred` reads the leader whenever one is reachable (007 FR-013): three node processes, the client on a
//! node that follows the collection's ranges. Each round writes a document with `w: majority`, splits the collection
//! at it, so the routing table holds the new half without its leader yet, and reads it at once with
//! `primaryPreferred`: the read finds it. Before, a range without a known leader was read on the nearest follower at
//! its closed mark, up to seconds old, and the read missed the write it followed (025 T080, scenario
//! `dump-restore-indexes` of the battery).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_raft::Role;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_primary_preferred_read_after_a_majority_write_and_a_split_finds_the_write",
            a_primary_preferred_read_after_a_majority_write_and_a_split_finds_the_write,
        )],
        &[("node", |a| config(a.join.clone()))],
    );
}

/// Rounds of write, split and read.
#[cfg(target_os = "linux")]
const ROUNDS: i32 = 20;

/// Three node processes of [`config`], the first one the seed.
#[cfg(target_os = "linux")]
fn cluster() -> Vec<NodeProc> {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    for _ in 0..2 {
        nodes.push(start_self("node", &seed, None, &[]));
    }
    for n in &nodes {
        assert!(n.wait_ready(READY));
    }
    nodes
}

/// A node that follows the data range: the ranges split from it are led elsewhere.
#[cfg(target_os = "linux")]
fn follower(nodes: &[NodeProc]) -> &NodeProc {
    until("a replica that follows", || {
        nodes.iter().find(|n| {
            n.data_status(Duration::from_secs(2)).is_some_and(|s| s.role == Some(Role::Follower))
        })
    })
}

#[cfg(target_os = "linux")]
fn primary_preferred() -> Document {
    Document::new().with("mode", "primaryPreferred")
}

#[cfg(target_os = "linux")]
fn a_primary_preferred_read_after_a_majority_write_and_a_split_finds_the_write() {
    let nodes = cluster();
    let client = follower(&nodes);
    let mut c = Client::new(client);
    let majority = Document::new().with("w", "majority");
    let first = Document::new()
        .with("insert", "c")
        .with("documents", Value::Array(vec![Value::Document(Document::new().with("_id", -1))]))
        .with("writeConcern", majority.clone());
    assert!(ok(&c.run("app", first)));
    let shard = Document::new()
        .with("shardCollection", "app.c")
        .with("key", Document::new().with("_id", 1));
    assert!(ok(&c.run("admin", shard)));
    // A unique index: each insert reads its entries first, with the preference the driver sends on every command.
    let index = Document::new()
        .with("key", Document::new().with("v", 1))
        .with("name", "v_1")
        .with("unique", true);
    let create = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![Value::Document(index)]))
        .with("$readPreference", primary_preferred());
    assert!(ok(&c.run("app", create)));
    let mut missed = Vec::new();
    for i in 0..ROUNDS {
        let doc = Document::new().with("_id", i).with("v", i * 10);
        let insert = Document::new()
            .with("insert", "c")
            .with("documents", Value::Array(vec![Value::Document(doc)]))
            .with("writeConcern", majority.clone())
            .with("$readPreference", primary_preferred());
        let began = std::time::Instant::now();
        let r = c.run("app", insert);
        assert!(ok(&r), "{r:?}");
        assert!(r.get("writeErrors").is_none(), "{r:?}");
        assert!(began.elapsed() < Duration::from_secs(5), "insert {i} took {:?}", began.elapsed());
        let split =
            Document::new().with("split", "app.c").with("middle", Document::new().with("_id", i));
        until("the split", || ok(&c.run("admin", split.clone())).then_some(()));
        let find = Document::new()
            .with("find", "c")
            .with("filter", Document::new().with("_id", i))
            .with("$readPreference", primary_preferred());
        let r = c.run("app", find);
        assert!(ok(&r), "{r:?}");
        if batch(&r, "firstBatch").len() != 1 {
            missed.push(i);
        }
    }
    assert!(missed.is_empty(), "reads that missed the write they followed: {missed:?}");
    for n in nodes {
        n.stop();
    }
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
