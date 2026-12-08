//! 018 FR-001 on a node in a process of its own: `shardCollection` of a collection that already has its documents keys
//! each one again by the shard key, and answers in a time of the order of writing those documents once more. With
//! 30,000 documents of about 1 KiB it did not answer within a client's 40 s (lane e026-ka), with or without an
//! `autoEmbed` index over the collection. An index built before keeps finding the documents at their new keys without
//! embedding them again.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, batch, ok, until};
#[cfg(target_os = "linux")]
use embed::{MEMORY, create, found, index_ready, load, passages_embedded, static_file};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_filled_collection_is_sharded_in_the_time_of_writing_it",
                a_filled_collection_is_sharded_in_the_time_of_writing_it,
            ),
            (
                "a_filled_collection_with_a_vector_index_is_sharded_without_embedding_again",
                a_filled_collection_with_a_vector_index_is_sharded_without_embedding_again,
            ),
        ],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// Documents of the collection.
#[cfg(target_os = "linux")]
const MANY: i32 = 30_000;
/// Documents of each insert that fills it.
#[cfg(target_os = "linux")]
const PER_INSERT: usize = 1_000;
/// Times «gato perro » repeats in each document's text: about 1 KiB.
#[cfg(target_os = "linux")]
const REPEATS: usize = 90;
/// What `shardCollection` may take: each document leaves its key and goes in at its new one with its entry in the
/// `_id_` index, two writes of the collection, so twice what inserting the same documents into a collection sharded
/// while empty takes (the layout the command leaves).
#[cfg(target_os = "linux")]
const WRITES_OF_THE_COLLECTION: u32 = 2;
/// The collection sharded while empty whose fill gives the bound.
#[cfg(target_os = "linux")]
const REFERENCE: &str = "reference";
/// How long the timed client waits for `shardCollection`: enough to see the time of a slow one.
#[cfg(target_os = "linux")]
const PATIENCE: Duration = Duration::from_secs(600);

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

/// Fills `db.<coll>` with [`MANY`] documents of text and returns how long the inserts took.
#[cfg(target_os = "linux")]
fn fill(c: &mut Client, coll: &str) -> Duration {
    let text = "gato perro ".repeat(REPEATS);
    let at = Instant::now();
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(PER_INSERT) {
        let docs = chunk
            .iter()
            .map(|&i| Value::Document(Document::new().with("_id", i).with("t", text.as_str())));
        let r = c.run(
            "db",
            Document::new().with("insert", coll).with("documents", Value::Array(docs.collect())),
        );
        assert_eq!(r.get("n"), Some(&Value::Int32(i32::try_from(chunk.len()).unwrap())), "{r:?}");
    }
    at.elapsed()
}

/// `shardCollection` of `db.<coll>` by `_id`.
#[cfg(target_os = "linux")]
fn shard(coll: &str) -> Document {
    let ns = format!("db.{coll}");
    Document::new().with("shardCollection", ns).with("key", Document::new().with("_id", 1))
}

/// How long filling [`REFERENCE`], sharded while empty, takes: the writes of the layout `shardCollection` leaves.
#[cfg(target_os = "linux")]
fn sharded_fill(c: &mut Client) -> Duration {
    assert!(ok(&c.run("admin", shard(REFERENCE))));
    fill(c, REFERENCE)
}

/// Shards `db.c` from a client that waits [`PATIENCE`], and checks that it took at most
/// [`WRITES_OF_THE_COLLECTION`] times `reference`, what filling a sharded collection took.
#[cfg(target_os = "linux")]
fn shard_in_time(n: &teseladb_server::procs::NodeProc, reference: Duration) {
    let mut timed = Client::waiting(n, PATIENCE);
    let at = Instant::now();
    let r = timed.run("admin", shard("c"));
    let took = at.elapsed();
    assert!(ok(&r), "{r:?}");
    let bound = reference * WRITES_OF_THE_COLLECTION;
    let shown = format!(
        "shardCollection of {MANY} documents took {took:?}, filling a sharded collection with them {reference:?}"
    );
    assert!(took <= bound, "{shown} (bound {bound:?})");
    eprintln!("{shown}");
}

/// Every document is still there and found by its `_id` at its new key.
#[cfg(target_os = "linux")]
fn all_found(c: &mut Client) {
    let r = c.run("db", Document::new().with("count", "c"));
    assert_eq!(r.get("n"), Some(&Value::Int32(MANY)), "{r:?}");
    for id in [1, MANY / 2, MANY] {
        let r = c.run(
            "db",
            Document::new().with("find", "c").with("filter", Document::new().with("_id", id)),
        );
        assert_eq!(batch(&r, "firstBatch").len(), 1, "{id}: {r:?}");
    }
    let r = c.run("config", Document::new().with("find", "collections"));
    let sharded = batch(&r, "firstBatch")
        .into_iter()
        .any(|d| matches!(d, Value::Document(d) if d.get("_id") == Some(&Value::from("db.c"))));
    assert!(sharded, "{r:?}");
}

#[cfg(target_os = "linux")]
fn a_filled_collection_is_sharded_in_the_time_of_writing_it() {
    let d = common::DataDir::new("shard-filled");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    fill(&mut c, "c");
    let reference = sharded_fill(&mut c);
    shard_in_time(&n, reference);
    all_found(&mut c);
    assert!(n.stop().success());
}

#[cfg(target_os = "linux")]
fn a_filled_collection_with_a_vector_index_is_sharded_without_embedding_again() {
    let d = common::DataDir::new("shard-filled-vector");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    fill(&mut c, "c");
    let reference = sharded_fill(&mut c);
    create(&mut c, "big", 4);
    // The build's time is not what this test bounds: it waits for it longer than `until` does.
    let end = Instant::now() + 4 * common::READY;
    while !index_ready(&mut c, "big") {
        assert!(Instant::now() < end, "the build did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    let embedded = passages_embedded(&n, "big");
    shard_in_time(&n, reference);
    all_found(&mut c);
    // Every text is the same: the ten found are ties, in no order to compare.
    until("the index finds the documents at their new keys", || {
        (found(&mut c, "big", "gato").len() == 10).then_some(())
    });
    assert_eq!(passages_embedded(&n, "big"), embedded, "nothing embedded again");
    assert!(n.stop().success());
}
