//! Allocations of a scan (023 FR-012): a scan over blocks already in the cache gives each version
//! with at most one allocation, its key, and the value borrows the block it was read from. A
//! reader that keeps nothing of an item hands its key back, and the scan copies its next key
//! into those bytes (009 FR-024): the fold of an aggregation whose filter rules a document out.

// The counting allocator wraps the system's, as in the pipeline's `group_allocations.rs`.
#![allow(unsafe_code)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::{open, small, ts};
use teseladb_lsm::{LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

/// Counts the allocations of the thread that asks for them.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call goes to the system allocator unchanged; the count is a thread-local cell
// that allocates nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

const KEYS: u32 = 4096;

fn key(i: u32) -> Vec<u8> {
    format!("doc-{i:08}").into_bytes()
}

/// Versions a whole scan gives, and the allocations it made, with the I/O it waits for run
/// outside the count.
fn counted_scan(
    lsm: &mut teseladb_lsm::Lsm,
    disk: &mut MemDisk,
    at: teseladb_keys::Hlc,
) -> (u64, u64, u64) {
    counted(lsm, disk, at, false)
}

/// [`counted_scan`], handing each item's key back to the scan when `hands_back`.
fn counted(
    lsm: &mut teseladb_lsm::Lsm,
    disk: &mut MemDisk,
    at: teseladb_keys::Hlc,
    hands_back: bool,
) -> (u64, u64, u64) {
    counted_by(lsm, disk, at, usize::from(hands_back))
}

/// [`counted_scan`], handing the keys back to the scan `batch` at a time (0: never), as a
/// reader that filters its documents in batches does.
fn counted_by(
    lsm: &mut teseladb_lsm::Lsm,
    disk: &mut MemDisk,
    at: teseladb_keys::Hlc,
    batch: usize,
) -> (u64, u64, u64) {
    let mut held: Vec<Vec<u8>> = Vec::with_capacity(batch);
    let view = lsm.view();
    let mut s = view.scan(b"doc-", b"doc.", at);
    let (mut items, mut bytes, mut made) = (0u64, 0u64, 0u64);
    loop {
        let before = allocations();
        let step = s.next(lsm);
        made += allocations() - before;
        match step {
            Step::Item(i) => {
                items += 1;
                bytes += i.value.len() as u64;
                if batch > 0 {
                    held.push(i.key);
                }
                if batch > 0 && held.len() == batch {
                    for key in held.drain(..) {
                        s.recycle(key);
                    }
                }
            }
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return (items, bytes, made),
            Step::Failed(e) => panic!("scan failed: {e}"),
        }
    }
}

#[test]
fn a_scan_over_cached_blocks_allocates_at_most_once_per_version() {
    // Room in the cache for every block of the megabyte written: with less, the second scan
    // read a third of them from the disk again, and what it allocated was their unpacking.
    let cfg = LsmConfig { cache_bytes: 4 << 20, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 0..KEYS {
        // The first byte of a value is its type: none of these is one that only serves the
        // history, which no scan in key order gives.
        let fill = u8::try_from(i % 251).expect("a byte");
        let mut value = vec![fill; 150 + (i % 200) as usize];
        value[0] = 2;
        lsm.put(GroupId(1), u64::from(i) + 1, &key(i), ts(10, 0), &value).unwrap();
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // The first scan brings the blocks into the cache; the second one is counted.
    let first = counted_scan(&mut lsm, &mut disk, ts(20, 0));
    let read = lsm.metrics().cache_misses_total;
    let (items, bytes, made) = counted_scan(&mut lsm, &mut disk, ts(20, 0));
    assert_eq!(lsm.metrics().cache_misses_total, read, "the second scan read from the disk");
    assert_eq!((items, bytes), (first.0, first.1));
    assert_eq!(items, u64::from(KEYS));
    let per = made as f64 / items as f64;
    println!("{made} allocations for {items} versions: {per:.2} each");
    assert!(per <= 1.1, "{made} allocations for {items} versions");
}

/// A file's cursor gives the cursor of the block it opens the bytes of the key of the one it
/// leaves (009 FR-024): each block's cursor allocated its own, one allocation every dozen
/// entries of a scan.
#[test]
fn a_file_s_cursor_gives_the_bytes_of_the_key_of_the_block_it_leaves_to_the_next_one() {
    let cfg = LsmConfig { cache_bytes: 4 << 20, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 0..KEYS {
        let fill = u8::try_from(i % 251).expect("a byte");
        let mut value = vec![fill; 150 + (i % 200) as usize];
        value[0] = 2;
        lsm.put(GroupId(1), u64::from(i) + 1, &key(i), ts(10, 0), &value).unwrap();
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let first = counted_scan(&mut lsm, &mut disk, ts(20, 0));
    // The blocks of the file, by what a scan of them all takes from the cache.
    let blocks = lsm.metrics().cache_hits_total;
    counted_scan(&mut lsm, &mut disk, ts(20, 0));
    let blocks = lsm.metrics().cache_hits_total - blocks;
    assert!(blocks > 100, "{blocks} blocks read");
    let (items, _, made) = counted(&mut lsm, &mut disk, ts(20, 0), true);
    assert_eq!(items, first.0);
    println!("{made} allocations over {blocks} blocks with the keys handed back");
    assert!(made * 4 < blocks, "{made} allocations over {blocks} blocks");
}

#[test]
fn a_scan_copies_its_next_key_into_the_bytes_of_one_handed_back() {
    let cfg = LsmConfig { cache_bytes: 4 << 20, ..small() };
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg, &mut disk);
    for i in 0..KEYS {
        let fill = u8::try_from(i % 251).expect("a byte");
        let mut value = vec![fill; 150 + (i % 200) as usize];
        value[0] = 2;
        lsm.put(GroupId(1), u64::from(i) + 1, &key(i), ts(10, 0), &value).unwrap();
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // The first scan brings the blocks into the cache; the next two are counted.
    let first = counted_scan(&mut lsm, &mut disk, ts(20, 0));
    let (_, _, kept) = counted(&mut lsm, &mut disk, ts(20, 0), false);
    let (items, bytes, made) = counted(&mut lsm, &mut disk, ts(20, 0), true);
    assert_eq!((items, bytes), (first.0, first.1));
    println!("{made} allocations for {items} versions with the keys handed back, {kept} without");
    // What is left is what a block costs: its cursor's key and its place in the scan.
    assert!(made * 4 < kept, "{made} allocations with the keys handed back, {kept} without");
    // A reader that filters sixty-four documents at a time hands their keys back together, and
    // the scan keeps them all for its next ones.
    let (_, _, in_batches) = counted_by(&mut lsm, &mut disk, ts(20, 0), 64);
    println!("{in_batches} allocations with the keys handed back sixty-four at a time");
    assert!(in_batches * 4 < kept, "{in_batches} allocations in batches, {kept} without");
}
