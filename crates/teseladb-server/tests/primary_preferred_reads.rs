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
        &[
            (
                "a_primary_preferred_read_after_a_majority_write_and_a_split_finds_the_write",
                a_primary_preferred_read_after_a_majority_write_and_a_split_finds_the_write,
            ),
            (
                "a_new_collection_with_an_archive_rule_reads_every_document_written_before",
                a_new_collection_with_an_archive_rule_reads_every_document_written_before,
            ),
        ],
        &[("node", |a| config(a.join.clone())), ("archived", archived_config)],
    );
}

/// A node of [`config`] with the cold tier's store at the folder `store=` names, which the three nodes share.
#[cfg(target_os = "linux")]
fn archived_config(a: &teseladb_server::procs::NodeArgs) -> teseladb_server::node::NodeConfig {
    let store = a.param("store").expect("store=");
    let mut cfg = config(a.join.clone());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(teseladb_server::archive_job::ArchiveConfig {
            url: format!("file://{store}"),
            ..teseladb_server::archive_job::ArchiveConfig::default()
        });
    }
    cfg
}

/// Rounds of write, split and read.
#[cfg(target_os = "linux")]
const ROUNDS: i32 = 20;

/// Three node processes of [`config`], the first one the seed.
#[cfg(target_os = "linux")]
fn cluster() -> Vec<NodeProc> {
    cluster_of("node", &[])
}

/// Three node processes of `role` with `params`, the first one the seed.
#[cfg(target_os = "linux")]
fn cluster_of(role: &str, params: &[&str]) -> Vec<NodeProc> {
    let first = start_self(role, &[], None, params);
    assert!(first.wait_ready(READY));
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    for _ in 0..2 {
        nodes.push(start_self(role, &seed, None, params));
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

/// Collections made, written and read in a row.
#[cfg(target_os = "linux")]
const COLLECTIONS: i32 = 8;

/// A collection with an archive rule on a date field (025), as the battery's `dump-restore-indexes` makes and restores
/// it: two documents a year apart written with `w: majority`, then read at once with `primaryPreferred`. The battery's
/// read found only the first one.
#[cfg(target_os = "linux")]
fn a_new_collection_with_an_archive_rule_reads_every_document_written_before() {
    let store = std::env::temp_dir().join(format!("teseladb-pp-archive-{}", std::process::id()));
    std::fs::create_dir_all(&store).unwrap();
    let at = format!("store={}", store.display());
    let nodes = cluster_of("archived", &[&at]);
    let client = follower(&nodes);
    let mut c = Client::new(client);
    let mut short = Vec::new();
    for n in 0..COLLECTIONS {
        let name = format!("w{n}");
        let rule = Document::new()
            .with("field", "at")
            .with("afterSeconds", 315_360_000_i64)
            .with("release", false);
        let create = Document::new()
            .with("create", name.as_str())
            .with("archive", rule)
            .with("$readPreference", primary_preferred());
        // Every node says it has the store once its first archive pass ran.
        until("the rule", || ok(&c.run("app", create.clone())).then_some(()));
        let year = |y: i64| Value::DateTime((y - 1970) * 365 * 24 * 3600 * 1000);
        let docs = vec![
            Value::Document(Document::new().with("_id", 1).with("at", year(2027))),
            Value::Document(Document::new().with("_id", 2).with("at", year(2028))),
        ];
        let insert = Document::new()
            .with("insert", name.as_str())
            .with("documents", Value::Array(docs))
            .with("writeConcern", Document::new().with("w", "majority"))
            .with("$readPreference", primary_preferred());
        let r = c.run("app", insert);
        assert!(ok(&r) && r.get("writeErrors").is_none(), "{r:?}");
        let find = Document::new()
            .with("find", name.as_str())
            .with("filter", Document::new())
            .with("sort", Document::new().with("_id", 1))
            .with("$readPreference", primary_preferred());
        let r = c.run("app", find);
        assert!(ok(&r), "{r:?}");
        let found = batch(&r, "firstBatch").len();
        if found != 2 {
            short.push((n, found));
        }
    }
    assert!(short.is_empty(), "collections read short (number, documents): {short:?}");
    for n in nodes {
        n.stop();
    }
    std::fs::remove_dir_all(&store).unwrap();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
