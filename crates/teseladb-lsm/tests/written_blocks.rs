//! The blocks a flush or a compaction writes stay in the block cache (FR-048): the first read of
//! each asks the disk for nothing, from the core and from a view read on another thread, with
//! packed documents (003 FR-024) and with documents stored whole, and a file that leaves the
//! version takes with it the blocks nobody read.

mod common;

use common::{get, open, scan, small, ts};
use teseladb_bson::Document;
use teseladb_lsm::{DOCUMENT_VALUE, Lsm, LsmConfig, SharedRead};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const DOCS: u64 = 2_000;

fn key(i: u64) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// The stored value of document `i` of a round, of one of two shapes.
fn document(i: u64, round: u64) -> Vec<u8> {
    let d = Document::new().with("_id", i as i64).with("round", round as i64);
    let d = match i % 2 {
        0 => d.with("name", format!("user {i}")).with("note", "x".repeat(100 + (i % 50) as usize)),
        _ => {
            d.with("name", format!("user {i}")).with("age", (i % 90) as i32).with("city", "Bilbao")
        }
    };
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

/// One memtable holds a round and no compaction starts by itself; the cache is the shared one.
fn config(pack_documents: bool) -> LsmConfig {
    LsmConfig {
        memtable_bytes: 8 << 20,
        target_file_bytes: 8 << 20,
        cache_bytes: 32 << 20,
        l0_trigger: 100,
        l0_slow: 100,
        l0_reject: 100,
        pack_documents,
        ..small()
    }
}

/// Writes a round of every document and flushes it into a file.
fn round(lsm: &mut Lsm, disk: &mut MemDisk, round: u64) {
    for i in 0..DOCS {
        lsm.put(G, round * DOCS + i + 1, &key(i), ts(round, 0), &document(i, round)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
    lsm.publish();
}

/// Reads every document from the core, by a scan and by key, and checks it is the one of
/// `round`.
fn read_all(lsm: &mut Lsm, disk: &mut MemDisk, of_round: u64) {
    let view = lsm.view();
    let rows = scan(lsm, disk, &view, b"k", b"l", ts(of_round + 5, 0));
    assert_eq!(rows.len() as u64, DOCS);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.0, key(i as u64));
        assert_eq!(row.3, document(i as u64, of_round), "document {i}");
    }
    for i in (0..DOCS).step_by(37) {
        let found = get(lsm, disk, &view, &key(i), ts(of_round + 5, 0)).expect("the document");
        assert_eq!(found.3, document(i, of_round), "document {i}");
    }
}

#[test]
fn the_blocks_a_flush_writes_are_read_without_the_disk() {
    for pack in [true, false] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&config(pack), &mut disk);
        round(&mut lsm, &mut disk, 10);
        assert!(lsm.space().data.blocks > 20, "pack {pack}");
        let before = lsm.metrics();
        read_all(&mut lsm, &mut disk, 10);
        let after = lsm.metrics();
        assert_eq!(
            after.cache_misses_total, before.cache_misses_total,
            "disk reads of blocks the flush wrote (pack {pack})"
        );
        assert!(after.cache_hits_total > before.cache_hits_total);
    }
}

#[test]
fn a_reader_on_another_thread_finds_the_blocks_a_flush_wrote() {
    for pack in [true, false] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&config(pack), &mut disk);
        round(&mut lsm, &mut disk, 10);
        let shared = lsm.shared();
        let other = shared.view();
        for i in 0..DOCS {
            match other.get(&shared, &key(i), ts(15, 0)) {
                SharedRead::Hit(f) => assert_eq!(f.value.to_vec(), document(i, 10), "{i}"),
                r => panic!("document {i} (pack {pack}): {r:?}, not a hit"),
            }
        }
        // The core finds them ready too: nobody asked the disk for a block.
        read_all(&mut lsm, &mut disk, 10);
        assert_eq!(lsm.metrics().cache_misses_total, 0, "pack {pack}");
    }
}

#[test]
fn the_blocks_a_compaction_writes_are_read_without_the_disk() {
    for pack in [true, false] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&config(pack), &mut disk);
        round(&mut lsm, &mut disk, 10);
        round(&mut lsm, &mut disk, 20);
        lsm.compact_all();
        lsm.run_io(&mut disk, Nanos::ZERO);
        lsm.publish();
        let before = lsm.metrics();
        read_all(&mut lsm, &mut disk, 20);
        assert_eq!(
            lsm.metrics().cache_misses_total,
            before.cache_misses_total,
            "disk reads of blocks the compaction wrote (pack {pack})"
        );
    }
}

#[test]
fn a_file_that_leaves_the_version_takes_the_blocks_its_writer_left() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&config(true), &mut disk);
    round(&mut lsm, &mut disk, 10);
    // Nobody read the first file: its blocks are in the cache as its writer left them.
    let one_file = lsm.metrics().shared_cache_bytes;
    assert!(one_file > 0);
    round(&mut lsm, &mut disk, 20);
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    lsm.publish();
    let m = lsm.metrics();
    assert_eq!(m.retired_cache_bytes, 0, "blocks of files that left the version");
    // What is left is what the compaction wrote: the two rounds, not four.
    assert!(
        m.shared_cache_bytes < 3 * one_file,
        "{} bytes, a file is {one_file}",
        m.shared_cache_bytes
    );
    read_all(&mut lsm, &mut disk, 20);
}

/// FR-048: a block its writer left that nobody reads goes from the cache between one and two
/// sweeps after it was written, and a block somebody read stays. Kept until a file left, they
/// were 836 MiB of the shared cache of the one-node load beside 799 MiB of blocks read.
#[test]
fn a_written_block_nobody_reads_leaves_the_cache_and_one_read_stays() {
    const WRITTEN: usize = 1;
    const READY: usize = 0;
    let cfg = config(true);
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    round(&mut lsm, &mut disk, 1);
    let before = lsm.metrics();
    assert!(before.shared_cache_kind_bytes[WRITTEN] > 0, "{before:?}");
    assert_eq!(before.cache_unread_dropped_bytes, 0);
    // The first documents are read, from the blocks their writer left: those are ready now.
    let view = lsm.view();
    for i in 0..DOCS / 4 {
        let row = get(&mut lsm, &mut disk, &view, &key(i), ts(1, 0)).expect("written");
        assert_eq!(row.3, document(i, 1));
    }
    let read = lsm.metrics();
    assert_eq!(read.cache_misses_total, before.cache_misses_total, "read from the disk");
    assert!(read.shared_cache_kind_bytes[READY] > 0, "{read:?}");
    // Two sweeps of the cache, a shard at each step.
    let shards = 64;
    let every = teseladb_lsm::UNREAD_SWEEP.0 / shards;
    for step in 1..=2 * shards {
        lsm.run_io(&mut disk, Nanos(step * every));
    }
    let after = lsm.metrics();
    assert_eq!(after.shared_cache_kind_bytes[WRITTEN], 0, "{after:?}");
    assert_eq!(after.shared_cache_kind_bytes[READY], read.shared_cache_kind_bytes[READY]);
    assert_eq!(
        after.cache_unread_dropped_bytes, read.shared_cache_kind_bytes[WRITTEN],
        "what went is what nobody read"
    );
    // A document of a block that went is read from the disk, as before the rule.
    let last = DOCS - 1;
    let row = get(&mut lsm, &mut disk, &view, &key(last), ts(1, 0)).expect("written");
    assert_eq!(row.3, document(last, 1));
    assert!(lsm.metrics().cache_misses_total > after.cache_misses_total);
}
