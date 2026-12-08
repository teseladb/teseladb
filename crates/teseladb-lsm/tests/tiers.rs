//! Size-tiered compaction above level 2 (004 FR-036): the flushes of level 0 join files of a
//! similar size among themselves, and level 1 is rewritten only once level 0 holds about as many
//! bytes as it; from level 2 down the compaction stays leveled.

mod common;

use common::{check_all, get, open, small, ts};
use teseladb_lsm::{Commit, GcTable, Kind, Lsm, LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);

fn key(i: u64) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// Puts keys `keys` at mark `at` and flushes them into a file of level 0.
fn flush(lsm: &mut Lsm, disk: &mut MemDisk, index: &mut u64, keys: std::ops::Range<u64>, at: u64) {
    for i in keys {
        *index += 1;
        lsm.put(G, *index, &key(i), ts(at, 0), &[at as u8; 60]).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

fn cfg() -> LsmConfig {
    LsmConfig { l1_bytes: 8 << 20, memtable_bytes: 4 << 20, ..small() }
}

#[test]
fn flushes_join_in_level_0_until_it_weighs_as_much_as_level_1() {
    let mut disk = MemDisk::new();
    let cfg = cfg();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    // Level 1 starts empty: the first four flushes go down to it.
    for round in 0..4 {
        flush(&mut lsm, &mut disk, &mut index, round * 1000..(round + 1) * 1000, 1);
    }
    let m = lsm.metrics();
    assert_eq!(m.level_files[0], 0, "{m:?}");
    let level_1 = m.level_bytes[1];
    assert!(level_1 > 0, "{m:?}");
    // Small flushes against a large level 1 join among themselves in level 0, and level 1 is
    // not rewritten: sixteen flushes leave a few files, one of them several flushes big.
    let mut largest_flush = 0;
    for round in 0..16 {
        flush(&mut lsm, &mut disk, &mut index, round * 50..round * 50 + 50, 2);
        let m = lsm.metrics();
        assert_eq!(m.level_bytes[1], level_1, "round {round}: {m:?}");
        assert!(m.level_files[0] < cfg.l0_trigger * 2, "round {round}: {m:?}");
        if round == 0 {
            largest_flush = m.level_bytes[0];
        }
    }
    let m = lsm.metrics();
    assert!(m.level_files[0] <= 4, "{m:?}");
    assert!(m.level_bytes[0] > 4 * largest_flush, "{m:?}");
    assert!(m.compactions_total >= 5, "{m:?}");
    // Level 0 as heavy as level 1: the next tier goes down.
    for round in 0..40 {
        flush(&mut lsm, &mut disk, &mut index, round * 100..round * 100 + 100, 4);
    }
    let m = lsm.metrics();
    assert!(m.level_bytes[1] != level_1, "level 1 never took level 0: {m:?}");
    assert!(m.level_files[0] < cfg.l0_slow, "{m:?}");
    // Every key reads its newest version.
    let view = lsm.view();
    for i in [0, 49, 799, 3999] {
        let row = get(&mut lsm, &mut disk, &view, &key(i), ts(10, 0)).expect("a version");
        assert_eq!(row.1, ts(4, 0), "key {i}");
    }
    assert_eq!(get(&mut lsm, &mut disk, &view, &key(3999), ts(1, 0)).map(|r| r.1), Some(ts(1, 0)));
}

#[test]
fn with_a_level_0_limit_level_0_goes_down_once_it_holds_that_many_files() {
    // Tiers kept level 0 at five to seven files against a heavier level 1, each one more source
    // for every scan (002 runs p42-p43: 3.9 entries for each item). With `l0_down` level 0 goes
    // down to level 1 once it holds that many files, whatever level 1 weighs.
    let mut disk = MemDisk::new();
    let cfg = LsmConfig { l0_trigger: 2, l0_down: Some(2), ..cfg() };
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    for round in 0..4 {
        flush(&mut lsm, &mut disk, &mut index, round * 1000..(round + 1) * 1000, 1);
    }
    for round in 0..16 {
        flush(&mut lsm, &mut disk, &mut index, round * 50..round * 50 + 50, 2);
        let m = lsm.metrics();
        assert!(m.level_files[0] < 2, "round {round}: {m:?}");
    }
    let view = lsm.view();
    let row = get(&mut lsm, &mut disk, &view, &key(10), ts(10, 0)).expect("a version");
    assert_eq!(row.1, ts(2, 0));
}

/// Puts one version of key `k` at mark `at` and flushes it into a file of level 0 of its own.
fn flush_one(lsm: &mut Lsm, disk: &mut MemDisk, index: &mut u64, k: &[u8], at: u64) {
    *index += 1;
    lsm.put(G, *index, k, ts(at, 0), &[at as u8; 60]).unwrap();
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

/// F018 of the functional tests: a tier of level 0 that holds the `Retract` of an intent but not the older file of
/// level 0 with the intent is not the bottommost compaction of those keys, even with nothing of them in the levels
/// below. Before, the tier took itself for the last one and dropped the `Retract`: the resolved intent showed again,
/// to reads and to the change streams, whose resolved mark stayed below it for good (a range's lag of minutes, and
/// every search of its collection waiting for that mark).
#[test]
fn a_tier_keeps_the_retract_of_an_intent_in_an_older_file_of_level_0() {
    let mut disk = MemDisk::new();
    let cfg = cfg();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    // Level 1 holds other keys only (`k…`), heavier than level 0: the flushes after join in tiers of level 0.
    for round in 0..4 {
        flush(&mut lsm, &mut disk, &mut index, round * 1000..(round + 1) * 1000, 1);
    }
    assert_eq!(lsm.metrics().level_files[0], 0);
    // An intent at mark 10 with many other versions: a file of level 0 too large for the tiers of the small
    // flushes after it.
    for i in 0..400u64 {
        index += 1;
        lsm.put(G, index, format!("y{i:05}").as_bytes(), ts(10, 0), &[7; 60]).unwrap();
    }
    index += 1;
    lsm.put_intent(G, index, b"z", ts(10, 0), b"intent").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // Its transaction commits at mark 11: the `Retract` of the intent and the commit, in a small flush.
    index += 1;
    let commit = Commit { ts: ts(11, 0), kind: Kind::Put, value: b"committed" };
    lsm.resolve_intent(G, index, b"z", ts(10, 0), Some(commit)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    // Small flushes of keys between the two: with the one above, a tier of level 0 without the intent's file.
    for (i, k) in [b"y99990", b"y99991", b"y99992", b"y99993"].iter().enumerate() {
        flush_one(&mut lsm, &mut disk, &mut index, *k, 12 + i as u64);
    }
    let m = lsm.metrics();
    assert!(m.compactions_total > 1, "the tier ran: {m:?}");
    assert!(m.level_files[0] >= 2, "the intent's file stayed apart: {m:?}");
    let view = lsm.view();
    let row = get(&mut lsm, &mut disk, &view, b"z", ts(20, 0)).expect("a version");
    assert_eq!((row.1, row.2), (ts(11, 0), Kind::Put), "the commit reads, not the intent");
    let mut s = view.scan_time(b"z", b"z\0", ts(0, 0), ts(20, 0));
    let mut kinds = Vec::new();
    loop {
        match s.next(&mut lsm) {
            Step::Item(i) => kinds.push((i.ts, i.kind)),
            Step::Miss(_) => {
                lsm.run_io(&mut disk, Nanos::ZERO);
            }
            Step::Done => break,
            Step::Failed(e) => panic!("{e}"),
        }
    }
    assert_eq!(kinds, vec![(ts(11, 0), Kind::Put)], "a change stream sees no intent left");
}

/// The same tier with a deletion below the GC threshold: it keeps it, so the version it deleted in the older file of
/// level 0 does not show again.
#[test]
fn a_tier_keeps_a_deletion_over_a_version_in_an_older_file_of_level_0() {
    let mut disk = MemDisk::new();
    let cfg = cfg();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    for round in 0..4 {
        flush(&mut lsm, &mut disk, &mut index, round * 1000..(round + 1) * 1000, 1);
    }
    lsm.set_gc_thresholds(GcTable::new(vec![(b"y".to_vec(), b"{".to_vec(), ts(100, 0))]));
    for i in 0..400u64 {
        index += 1;
        lsm.put(G, index, format!("y{i:05}").as_bytes(), ts(10, 0), &[7; 60]).unwrap();
    }
    flush_one(&mut lsm, &mut disk, &mut index, b"z", 10);
    index += 1;
    lsm.delete(G, index, b"z", ts(11, 0)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    for (i, k) in [b"y99990", b"y99991", b"y99992", b"y99993"].iter().enumerate() {
        flush_one(&mut lsm, &mut disk, &mut index, *k, 12 + i as u64);
    }
    let m = lsm.metrics();
    assert!(m.level_files[0] >= 2, "the older file stayed apart: {m:?}");
    let view = lsm.view();
    let row = get(&mut lsm, &mut disk, &view, b"z", ts(20, 0));
    assert!(
        row.as_ref().is_none_or(|r| r.2 == Kind::Delete),
        "the deleted version shows again: {row:?}"
    );
}

/// The same tier with a range tombstone below the GC threshold: it keeps it, so the versions it hides in the older
/// file of level 0 do not show again.
#[test]
fn a_tier_keeps_a_range_tombstone_over_versions_in_an_older_file_of_level_0() {
    let mut disk = MemDisk::new();
    let cfg = cfg();
    let mut lsm = open(&cfg, &mut disk);
    let mut index = 0;
    for round in 0..4 {
        flush(&mut lsm, &mut disk, &mut index, round * 1000..(round + 1) * 1000, 1);
    }
    lsm.set_gc_thresholds(GcTable::new(vec![(b"y".to_vec(), b"{".to_vec(), ts(100, 0))]));
    for i in 0..400u64 {
        index += 1;
        lsm.put(G, index, format!("y{i:05}").as_bytes(), ts(10, 0), &[7; 60]).unwrap();
    }
    flush_one(&mut lsm, &mut disk, &mut index, b"z", 10);
    index += 1;
    lsm.delete_range(G, index, b"z", b"z\0", ts(11, 0)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    for (i, k) in [b"y99990", b"y99991", b"y99992", b"y99993"].iter().enumerate() {
        flush_one(&mut lsm, &mut disk, &mut index, *k, 12 + i as u64);
    }
    let m = lsm.metrics();
    assert!(m.level_files[0] >= 2, "the older file stayed apart: {m:?}");
    let view = lsm.view();
    let row = get(&mut lsm, &mut disk, &view, b"z", ts(20, 0));
    assert!(row.is_none(), "the version the range tombstone hid shows again: {row:?}");
}

/// A tier is never joined above a newer file: a version written later always wins, also after
/// a restart, whatever the tiers did in between.
#[test]
fn random_histories_read_as_the_model_through_the_tiers() {
    for seed in 1..=6 {
        let mut disk = MemDisk::new();
        let cfg = LsmConfig { memtable_bytes: 8 << 10, ..cfg() };
        let mut lsm = open(&cfg, &mut disk);
        let m = common::history(seed, 3000, &mut lsm, &mut disk);
        // The memtable is not durable on its own (the log replays it): it goes to a file first.
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
        drop(lsm);
        let mut lsm = open(&cfg, &mut disk);
        check_all(&mut lsm, &mut disk, &m, 1_000_000);
    }
}
