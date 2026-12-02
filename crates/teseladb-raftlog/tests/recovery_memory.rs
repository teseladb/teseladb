//! Recovery reads the WAL one segment at a time (production, 10-11-2026: a node with 6,4 GB of WAL,
//! almost all of it the padding of small batches, ran out of memory while starting because
//! recovery held every segment in memory at once). Measured with a test allocator that keeps the
//! peak of live bytes.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use teseladb_raftlog::format::wal::EntryKind;
use teseladb_raftlog::{CoreStore, Disk, LogEntry, MemDisk, SnapshotMeta, StorageConfig};
use teseladb_types::{Bytes, Durability, GroupId, Nanos};

struct Peak;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn note(grown: usize) {
    let live = LIVE.fetch_add(grown, Ordering::Relaxed) + grown;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: delegates to `System` without changing anything; it only counts the live bytes.
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: same contract as `GlobalAlloc::alloc`, which the caller upholds.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` was allocated by `System` with this `layout` (every allocation goes through here).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        note(new_size);
        // SAFETY: same contract as `GlobalAlloc::realloc`, which the caller upholds.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Peak = Peak;

/// The peak is one for the whole process: the tests measure one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

const SEGMENT: u64 = 1 << 20;
/// The most recovery may hold at once: a few segments and the records it keeps.
const MOST: usize = 6 << 20;

#[test]
fn recovery_holds_a_few_segments_in_memory_not_the_whole_wal() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cfg = StorageConfig {
        wal_segment_size: SEGMENT,
        max_batch_bytes: 32 << 10,
        ..StorageConfig::default()
    };
    let mut disk = MemDisk::new();
    let (mut store, _) = CoreStore::recover(&cfg, 0, &mut disk).expect("an empty core");
    let g = GroupId(1);
    store.create_group(g, Bytes::new(), Durability::Strict).expect("group");
    let _ = store.run_io(&mut disk, Nanos::ZERO);
    // One small entry per batch, each batch padded to its block, and no snapshot: the WAL grows
    // to some 24 segments and none can be released.
    for index in 1..=6_000u64 {
        let entry = LogEntry {
            index,
            term: 1,
            kind: EntryKind::Normal,
            data: Bytes::from_vec(vec![7; 64]),
        };
        store.append_raft(g, &[entry], None, Durability::Strict).expect("append");
        let _ = store.run_io(&mut disk, Nanos::ZERO);
    }
    drop(store);
    let dir = teseladb_raftlog::paths::wal_dir(0);
    let segments = disk.list(&dir).expect("the WAL");
    let wal: u64 = segments.iter().map(|p| disk.read_all(p).expect("a segment").len() as u64).sum();
    assert!(wal >= 20 * SEGMENT, "the WAL has many segments: {wal} bytes");
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (store, _) = CoreStore::recover(&cfg, 0, &mut disk).expect("recovers");
    let peak = PEAK.load(Ordering::Relaxed) - before;
    assert_eq!(store.group(g).expect("the group").last_index(), 6_000);
    assert!(peak < MOST, "recovery held {peak} bytes for a WAL of {wal}");
}

/// Bytes that do not compress: each WAL region keeps its size.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[0]
        })
        .collect()
}

/// Production, 28-11-2026: a node's WAL held 6.6 GB of segments behind a range that wrote nothing
/// more, while every other range had its snapshots. Recovery kept every record of every segment
/// until it had read the last one, and the node passed its memory limit before it finished. What
/// a snapshot covers goes as recovery reads it: recovery holds a few segments and the entries
/// above the snapshots, not the WAL.
#[test]
fn recovery_holds_the_entries_above_the_snapshots_not_every_record_of_the_wal() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cfg = StorageConfig {
        wal_segment_size: SEGMENT,
        max_batch_bytes: 32 << 10,
        ..StorageConfig::default()
    };
    let mut disk = MemDisk::new();
    let (mut store, _) = CoreStore::recover(&cfg, 0, &mut disk).expect("an empty core");
    let (busy, quiet) = (GroupId(1), GroupId(2));
    store.create_group(busy, Bytes::new(), Durability::Strict).expect("group");
    store.create_group(quiet, Bytes::new(), Durability::Strict).expect("group");
    // The quiet group's entry is larger than what a WAL carries forward for a group: it holds
    // the first segment, and every segment after it, for the whole run.
    let big = LogEntry {
        index: 1,
        term: 1,
        kind: EntryKind::Normal,
        data: Bytes::from_vec(noise(0, 200 << 10)),
    };
    store.append_raft(quiet, &[big], None, Durability::Strict).expect("append");
    let _ = store.run_io(&mut disk, Nanos::ZERO);
    let entries = 6_000u64;
    for index in 1..=entries {
        let entry = LogEntry {
            index,
            term: 1,
            kind: EntryKind::Normal,
            data: Bytes::from_vec(noise(index, 2 << 10)),
        };
        store.append_raft(busy, &[entry], None, Durability::Strict).expect("append");
        let _ = store.run_io(&mut disk, Nanos::ZERO);
        if index % 200 == 0 {
            let meta = SnapshotMeta { index, term: 1, conf: Bytes::new() };
            store.save_snapshot(busy, meta, Bytes::from_vec(vec![1; 64])).expect("snapshot");
            let _ = store.run_io(&mut disk, Nanos::ZERO);
        }
    }
    drop(store);
    let dir = teseladb_raftlog::paths::wal_dir(0);
    let segments = disk.list(&dir).expect("the WAL");
    let wal: u64 = segments.iter().map(|p| disk.read_all(p).expect("a segment").len() as u64).sum();
    assert!(wal >= 12 * SEGMENT, "the WAL has many segments: {wal} bytes");
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (store, _) = CoreStore::recover(&cfg, 0, &mut disk).expect("recovers");
    let peak = PEAK.load(Ordering::Relaxed) - before;
    let log = store.group(busy).expect("the busy group");
    assert_eq!((log.snapshot_index, log.last_index()), (entries, entries));
    let kept = store.entries(quiet, 1, 2, u64::MAX).expect("the quiet group's entry");
    assert_eq!(kept[0].data.len(), 200 << 10);
    assert!(peak < MOST, "recovery held {peak} bytes for a WAL of {wal}");
}
