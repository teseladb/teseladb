//! The blocks of value files in the block cache (004 FR-052): the cache lets go of the block of
//! a separated value once a flush writes a newer version of its key, so a document rewritten
//! over and over keeps one block there and not one for each version its value files still hold
//! for the history.

mod common;

use common::{get, open, small, ts};
use teseladb_lsm::{Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const KEYS: u64 = 10;
/// Bytes of each document: above the 4 KiB from which a value goes to a value file.
const DOC: usize = 20_000;

fn key(i: u64) -> Vec<u8> {
    format!("doc{i:05}").into_bytes()
}

/// A document of key `i` in round `round`. Its first byte is the type of a collection's
/// document: the LSM reads the first byte of a stored value, and one that says the value only
/// serves the history is no version a read by key gives.
fn doc(i: u64, round: u8) -> Vec<u8> {
    let mut v = vec![round; DOC];
    v[0] = teseladb_lsm::DOCUMENT_VALUE;
    v[1..9].copy_from_slice(&i.to_le_bytes());
    v
}

/// No compaction runs: the value files of every flush stay, as they do in a node while a
/// history file points to them.
fn cfg() -> LsmConfig {
    LsmConfig { cache_bytes: 64 << 20, memtable_bytes: 4 << 20, l0_trigger: 100, ..small() }
}

fn flush(lsm: &mut Lsm, disk: &mut MemDisk) {
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

/// Writes round `round` of every key at mark `at` and flushes it.
fn rewrite(lsm: &mut Lsm, disk: &mut MemDisk, index: &mut u64, round: u8, at: u64) {
    for i in 0..KEYS {
        *index += 1;
        lsm.put(G, *index, &key(i), ts(at, 0), &doc(i, round)).unwrap();
    }
    flush(lsm, disk);
}

#[test]
fn a_newer_version_takes_the_block_of_the_older_value_out_of_the_cache() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    rewrite(&mut lsm, &mut disk, &mut index, 1, 1);
    let one = lsm.metrics();
    let held = one.shared_cache_bytes;
    assert!(held >= KEYS * DOC as u64, "the flush left its values there: {one:?}");
    assert_eq!(one.value_blocks_dropped_total, 0);
    // Ten more rounds: the cache holds the values of the last one, not of the eleven.
    for round in 2..=11 {
        rewrite(&mut lsm, &mut disk, &mut index, round, u64::from(round));
    }
    let m = lsm.metrics();
    assert_eq!(m.value_blocks_dropped_total, 10 * KEYS, "{m:?}");
    assert!(m.shared_cache_bytes < held * 2, "{} bytes after eleven rounds", m.shared_cache_bytes);
    // A read of today asks the disk for nothing, and gives the last round.
    let view = lsm.view();
    for i in 0..KEYS {
        let got = get(&mut lsm, &mut disk, &view, &key(i), ts(99, 0)).expect("the document");
        assert!(got.3 == doc(i, 11), "document {i}");
    }
    assert_eq!(lsm.metrics().cache_misses_total, 0, "{:?}", lsm.metrics());
    // A read below a newer version still gives the older one, from the disk.
    let got = get(&mut lsm, &mut disk, &view, &key(3), ts(4, 0)).expect("the document");
    assert!(got.3 == doc(3, 4));
    assert!(lsm.metrics().cache_misses_total >= 1, "{:?}", lsm.metrics());
}

#[test]
fn a_deletion_and_a_small_value_take_it_out_too_and_an_intent_does_not() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    rewrite(&mut lsm, &mut disk, &mut index, 1, 1);
    // An intent over key 0: the version under it stays current if its transaction aborts.
    index += 1;
    lsm.put_intent(G, index, &key(0), ts(2, 0), &doc(0, 2)).unwrap();
    flush(&mut lsm, &mut disk);
    assert_eq!(lsm.metrics().value_blocks_dropped_total, 0);
    // A deletion of key 1 and a small value of key 2: neither needs its old block.
    index += 1;
    lsm.delete(G, index, &key(1), ts(3, 0)).unwrap();
    index += 1;
    lsm.put(G, index, &key(2), ts(3, 0), b"small").unwrap();
    flush(&mut lsm, &mut disk);
    assert_eq!(lsm.metrics().value_blocks_dropped_total, 2);
    // A value written over the intent of key 0 takes out the intent's and the one under it.
    index += 1;
    lsm.put(G, index, &key(0), ts(4, 0), &doc(0, 4)).unwrap();
    flush(&mut lsm, &mut disk);
    assert_eq!(lsm.metrics().value_blocks_dropped_total, 4);
    let view = lsm.view();
    let got = get(&mut lsm, &mut disk, &view, &key(0), ts(9, 0)).expect("the document");
    assert!(got.3 == doc(0, 4));
    assert!(get(&mut lsm, &mut disk, &view, &key(1), ts(9, 0)).is_none());
    assert_eq!(lsm.metrics().cache_misses_total, 0, "{:?}", lsm.metrics());
}

#[test]
fn without_the_setting_every_value_stays_in_the_cache_until_its_file_goes() {
    let off = cfg().with_track_values_from(Some(" off "));
    assert!(!off.track_values && cfg().track_values);
    assert!(cfg().with_track_values_from(None).track_values);
    assert!(cfg().with_track_values_from(Some("1")).track_values);
    let mut disk = MemDisk::new();
    let mut lsm = open(&off, &mut disk);
    let mut index = 0;
    for round in 1..=3 {
        rewrite(&mut lsm, &mut disk, &mut index, round, u64::from(round));
    }
    let m = lsm.metrics();
    assert_eq!(m.value_blocks_dropped_total, 0);
    assert!(m.shared_cache_bytes >= 3 * KEYS * DOC as u64, "{m:?}");
}

#[test]
fn two_versions_of_a_key_in_one_flush_leave_only_the_newest_value_in_the_cache() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    let mut index = 0;
    for round in 1..=3u8 {
        for i in 0..KEYS {
            index += 1;
            lsm.put(G, index, &key(i), ts(u64::from(round), 0), &doc(i, round)).unwrap();
        }
    }
    flush(&mut lsm, &mut disk);
    let m = lsm.metrics();
    let held = m.shared_cache_bytes;
    let view = lsm.view();
    assert!(held >= KEYS * DOC as u64, "{m:?}");
    assert!(held < 2 * KEYS * DOC as u64, "{held} bytes for one round");
    for i in 0..KEYS {
        let got = get(&mut lsm, &mut disk, &view, &key(i), ts(99, 0)).expect("the document");
        assert!(got.3 == doc(i, 3), "document {i}");
    }
    assert_eq!(lsm.metrics().cache_misses_total, 0, "{:?}", lsm.metrics());
}
