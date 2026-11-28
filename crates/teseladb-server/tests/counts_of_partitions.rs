//! The count of a collection spread over partitions (D-186) while its partitions go to their
//! cores (007 FR-039 and FR-040, T095). Each partition is born in a range of its own, cut from
//! the range that held its keys, and a reader's routes may still name that range for a while.
//! Once it recounted, its counts are exact and name the collection no more: a count that took
//! them gave 199, 300 and 298 of 400 documents for some milliseconds, up to a second after the
//! collection was made, while a `find` gave them all.
//!
//! And the count right after an insert whose documents fall in several partitions, a transaction
//! between ranges (T096): its client is answered at the commit and each range takes the change of
//! its counts when the intents are resolved, so the same session's count gave 300 of 400 and took
//! 1 to 2.5 ms to give them all.
#![cfg(target_os = "linux")]

mod common;

use std::time::{Duration, Instant};

use common::{Client, READY, config, docs, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "counts";
const DOCS: i32 = 400;
/// How long the counts are asked for after the documents are written: the partitions of a new
/// collection reached their cores within a second or so.
const WATCHED: Duration = Duration::from_secs(2);
/// Documents of each insert of the count after a transaction: enough to fall in several
/// partitions, and few enough that the collection gives many inserts to count after.
const BATCH: i32 = 10;

fn count(c: &mut Client) -> Option<i32> {
    let r = c.run(DB, Document::new().with("count", "c"));
    match (ok(&r), r.get("n")) {
        (true, Some(Value::Int32(n))) => Some(*n),
        _ => None,
    }
}

#[test]
fn a_count_leaves_no_partition_out_while_the_partitions_go_to_their_cores() {
    let config = NodeConfig { cores: Some(4), ..config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    // Unordered: each partition's documents are a write of its range alone, not a transaction
    // between ranges whose count waits for its intents to be resolved.
    for at in (0..DOCS).step_by(100) {
        let insert = Document::new()
            .with("insert", "c")
            .with("documents", docs(at..at + 100))
            .with("ordered", false);
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    until("the count of what was written", || (count(&mut c) == Some(DOCS)).then_some(()));
    // From here on nothing is written: every count is the whole collection.
    let began = Instant::now();
    let mut short: Vec<(Duration, Option<i32>)> = Vec::new();
    while began.elapsed() < WATCHED {
        let n = count(&mut c);
        if n != Some(DOCS) {
            short.push((began.elapsed(), n));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(short.is_empty(), "counts short of {DOCS} documents: {short:?}");
    node.stop();
}

#[test]
fn the_first_count_after_an_insert_across_partitions_gives_all_it_wrote() {
    let config = NodeConfig { cores: Some(4), ..config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    // The partitions of a new collection reach their cores first: what is left is the count
    // right after the session's own transaction.
    std::thread::sleep(Duration::from_secs(3));
    let mut short = Vec::new();
    for round in 0..DOCS / BATCH {
        // Ordered, the default: one write of documents in several ranges.
        let (at, to) = (round * BATCH, (round + 1) * BATCH);
        let insert = Document::new().with("insert", "c").with("documents", docs(at..to));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
        let n = count(&mut c);
        if n != Some(to) {
            short.push((to, n));
        }
    }
    assert!(short.is_empty(), "counts short of what was written (written, counted): {short:?}");
    node.stop();
}

/// D-192: an ordered insert whose documents fall in several partitions writes its intents with
/// each range's majority and commits as soon as they answer applied, without asking any range
/// whether they were. Asked from each leader's log alone, every such insert then asked each of
/// its ranges again before its commit: a third round over all of them.
#[test]
fn an_insert_across_partitions_asks_no_range_for_its_intents_again() {
    let config = NodeConfig { cores: Some(4), ..config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    // The partitions of a new collection reach their cores first.
    std::thread::sleep(Duration::from_secs(3));
    let before = teseladb_range::host::intent_checks();
    for round in 0..DOCS / BATCH {
        let (at, to) = (round * BATCH, (round + 1) * BATCH);
        let insert = Document::new().with("insert", "c").with("documents", docs(at..to));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    until("the count of what was written", || (count(&mut c) == Some(DOCS)).then_some(()));
    let checks = teseladb_range::host::intent_checks() - before;
    assert_eq!(checks, 0, "ranges asked again for the intents of {} inserts", DOCS / BATCH);
    node.stop();
}
