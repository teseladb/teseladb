//! Where the partitions of new collections go on a node that keeps its core 0 without data
//! ranges (007 FR-040, 003 FR-012): a partition for each core with data, each in a range of its
//! own on a core of its own.
//!
//! With a partition for every core of the node and the ranges cut from the second partition on,
//! the last partition of a collection shared its range with the first of the next one, and a
//! node of eight cores had two ranges of each collection on one of its seven cores with data. In
//! the sustained load with sixteen clients at once (002 run cal1-t) four ranges applied twice
//! the entries of the others, all on one core, which ran at 99 % with the rest at 37 to 46 %,
//! and an aggregation over a whole collection took 496 ms on average.
#![cfg(target_os = "linux")]

mod common;

use std::collections::BTreeSet;

use common::{Client, READY, config, docs, ok, until};
use teseladb_bson::Document;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_keys::KeyBuilder;
use teseladb_router::table::RouteEntry;
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "spread";
/// The cores of the node: from eight, core 0 holds no data range.
const CORES: u16 = 8;
/// The partitions of a collection the node creates: one for each core with data ranges.
const PARTITIONS: usize = 7;
/// The length of the first key of a collection: its space, its tenant and its number.
const COLLECTION_START: usize = 9;

/// The tenant and the collection number of the collection a range starts at, when it starts at
/// the first key of one.
fn starts_at(e: &RouteEntry) -> Option<(u32, u32)> {
    let word = |i: usize| {
        e.start.get(i..i + 4).and_then(|w| <[u8; 4]>::try_from(w).ok()).map(u32::from_be_bytes)
    };
    let data = e.start.first() == Some(&teseladb_keys::space::DATA);
    (data && e.start.len() == COLLECTION_START).then(|| word(1).zip(word(5))).flatten()
}

/// Whether `ranges`, those of one collection in the order of their numbers, are its partitions
/// each in a range of its own, on cores of their own that hold data; the last one's range may
/// go on past the collection when `open`.
fn one_each(ranges: &[(u32, u32, RouteEntry)], open: bool) -> bool {
    let consecutive = ranges.windows(2).all(|w| w[0].1 + 1 == w[1].1);
    let own = ranges.iter().enumerate().all(|(i, (tenant, number, e))| {
        let next = KeyBuilder::collection_start(*tenant, number + 1);
        let within = !e.end.is_empty() && e.end.as_slice() <= next.as_bytes();
        within || (open && i + 1 == ranges.len())
    });
    let cores: BTreeSet<u16> = ranges.iter().map(|(_, _, e)| e.core).collect();
    consecutive && own && cores.len() == ranges.len() && !cores.contains(&0)
}

#[test]
fn every_partition_of_two_new_collections_has_its_range_on_a_core_of_its_own() {
    let config = NodeConfig { cores: Some(CORES), ..config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    // One after the other: their collection numbers follow one another.
    for name in ["a", "b"] {
        let r = c.run(DB, Document::new().with("create", name));
        assert!(ok(&r), "{r:?}");
        let insert = Document::new().with("insert", name).with("documents", docs(0..200));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    let spread = || {
        let mut starts: Vec<(u32, u32, RouteEntry)> = node
            .ranges()
            .into_iter()
            .filter_map(|e| starts_at(&e).map(|(tenant, number)| (tenant, number, e)))
            .collect();
        starts.sort_by_key(|(tenant, number, _)| (*tenant, *number));
        // The ranges of the collections created here: the last ones, a partition each.
        let ours = starts.len().checked_sub(2 * PARTITIONS).map(|from| starts.split_off(from))?;
        let (first, second) = ours.split_at(PARTITIONS);
        (one_each(first, false) && one_each(second, true)).then_some(())
    };
    let shown = || {
        let all: Vec<String> = node
            .ranges()
            .iter()
            .map(|e| format!("{:?} core {} {:02x?}..{:02x?}", e.group, e.core, e.start, e.end))
            .collect();
        all.join("\n")
    };
    // The cuts and the moves to the cores take some rounds of the ranges' leaders.
    let began = std::time::Instant::now();
    while spread().is_none() {
        assert!(
            began.elapsed() < READY,
            "the partitions of the two collections are not each in a range and on a core of \
             their own:\n{}",
            shown()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // And the collections answer whole from there.
    for name in ["a", "b"] {
        until("the count of what was written", || {
            let r = c.run(DB, Document::new().with("count", name));
            (ok(&r) && r.get("n") == Some(&teseladb_bson::Value::Int32(200))).then_some(())
        });
    }
    drop(c);
    node.stop();
}
