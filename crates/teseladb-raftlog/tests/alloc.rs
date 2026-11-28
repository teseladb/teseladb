//! Allocations on the hot path, counted with a test allocator (per thread, so that other tests do
//! not interfere). Reading entries kept in memory does not allocate; appending a small entry
//! allocates a bounded amount (the entry itself, its WAL record and amortized growth of vectors).
#![allow(unsafe_code)]

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::*;
use teseladb_raftlog::format::wal::EntryKind;
use teseladb_raftlog::{LogEntry, MemDisk};
use teseladb_types::{Bytes, Durability, GroupId, Nanos};

struct Counting;

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    /// The most bytes one call asked for on this thread.
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: delegates to `System` without changing anything; it only counts the calling thread's calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        LARGEST.with(|c| c.set(c.get().max(layout.size())));
        // SAFETY: same contract as `GlobalAlloc::alloc`, which the caller upholds.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was allocated by `System` with this `layout` (every allocation goes through here).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        LARGEST.with(|c| c.set(c.get().max(new_size)));
        // SAFETY: same contract as `GlobalAlloc::realloc`, which the caller upholds.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocs() -> u64 {
    ALLOCS.with(Cell::get)
}

fn entry(index: u64) -> LogEntry {
    LogEntry { index, term: 1, kind: EntryKind::Normal, data: Bytes::from_vec(vec![7; 200]) }
}

/// `n / d` as a float: counts of a test, far below 2^53.
#[expect(clippy::cast_precision_loss, reason = "counts of a test are far below 2^53")]
fn ratio(n: u64, d: u64) -> f64 {
    n as f64 / d as f64
}

#[test]
fn hot_path_allocations_are_bounded() {
    let cfg = small_cfg();
    let mut disk = MemDisk::new();
    let mut s = recover(&cfg, &mut disk);
    let mut now = Nanos::ZERO;
    let g = GroupId(1);
    s.create_group(g, Bytes::new(), Durability::Strict).expect("create_group succeeds");
    // Warm-up: the group's log and the batch vectors already have their size.
    for i in 1..=10_000 {
        s.append_raft(g, &[entry(i)], None, Durability::Strict).expect("append_raft succeeds");
        if i % 100 == 0 {
            settle(&mut s, &mut disk, &mut now);
        }
    }

    // Reading entries kept in memory: no allocation.
    let before = allocs();
    for i in 1..=10_000 {
        assert_eq!(s.entries(g, i, i + 1, u64::MAX).expect("entries succeeds").len(), 1);
    }
    assert_eq!(allocs() - before, 0, "reading an entry kept in memory does not allocate");

    // Appending until durable: bounded and amortized.
    let before = allocs();
    let mut appends = 0u64;
    for i in 10_001..=20_000 {
        s.append_raft(g, &[entry(i)], None, Durability::Strict).expect("append_raft succeeds");
        appends += 1;
        if i % 100 == 0 {
            settle(&mut s, &mut disk, &mut now);
        }
    }
    let per_append = ratio(allocs() - before, appends);
    println!("allocations per append (including the batch and the test disk): {per_append:.2}");
    // Includes closing each batch and what `MemDisk` allocates to store the data (same thread): a
    // generous bound that trips if anything starts allocating per byte.
    assert!(per_append < 8.0, "{per_append} allocations per append");

    // Without closing batches: only `append_raft`.
    let before = allocs();
    for i in 20_001..=21_000 {
        s.append_raft(g, &[entry(i)], None, Durability::Strict).expect("append_raft succeeds");
    }
    let per_append = ratio(allocs() - before, 1000);
    println!("allocations per append (the request only): {per_append:.3}");
    assert!(per_append < 4.0, "{per_append} allocations per append without closing batches");
}

/// A content cache that grows asks for no large piece of memory. Its table of slots was one
/// vector that doubled as it grew: taking a slot then copied every slot there was into fresh
/// memory, 49 ms of a core in one step of a compaction on the one-node load, where the block
/// cache of each core holds some hundred thousand blocks (run n7s of 002).
#[test]
fn a_content_cache_grows_without_a_large_piece_of_memory() {
    use teseladb_raftlog::cache::ContentCache;
    /// Slots of the cache of the test: more than a core's block cache holds blocks.
    const SLOTS: u64 = 300_000;
    /// The most one call may ask for: a piece of the table, far from the megabytes of a table
    /// in one vector.
    const MOST: usize = 256 << 10;
    let mut cache = ContentCache::<u64>::new(u64::MAX);
    LARGEST.with(|c| c.set(0));
    for owner in 0..SLOTS {
        let (slot, evicted) = cache.insert(owner, Bytes::from_vec(Vec::new()), false);
        assert_eq!(u64::from(slot), owner);
        assert!(evicted.is_empty());
    }
    let largest = LARGEST.with(Cell::get);
    assert!(largest <= MOST, "a call asked for {largest} bytes while the cache grew");
    // Every slot is where it was put.
    assert_eq!(cache.len_of(0), 0);
    assert!(cache.get(0).is_some() && cache.get(299_999).is_some() && cache.get(300_000).is_none());
}
