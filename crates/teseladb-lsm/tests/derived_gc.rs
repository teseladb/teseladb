//! The compaction retires derived writes (026 T172, FR-066): those of a replaced version go once
//! the range tombstone that retires them is at or below the threshold, and every one of a dropped
//! index goes with the spans the range hands, where nothing older is left below.

mod common;

use common::{open, scan, small, ts};
use teseladb_lsm::{GcTable, Lsm};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);

fn everything() -> (Vec<u8>, Vec<u8>) {
    (vec![0], vec![0xff; 4])
}

/// The keys the newest scan sees.
fn keys(lsm: &mut Lsm, disk: &mut MemDisk) -> Vec<Vec<u8>> {
    let (s, e) = everything();
    let view = lsm.view();
    scan(lsm, disk, &view, &s, &e, ts(1 << 40, 0)).into_iter().map(|r| r.0).collect()
}

#[test]
fn a_retired_version_goes_once_its_tombstone_is_below_the_threshold() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"\x05a1", ts(30, 0), b"\x20old").unwrap();
    lsm.put(G, 2, b"\x05a2", ts(31, 0), b"\x20new").unwrap();
    lsm.delete_range(G, 2, b"\x05a0", b"\x05a2", ts(31, 0)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    lsm.set_gc_thresholds(GcTable::new(vec![(s.clone(), e.clone(), ts(30, 0))]));
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let view = lsm.view();
    let older = scan(&mut lsm, &mut disk, &view, &s, &e, ts(30, 0));
    assert_eq!(older.len(), 1, "a read below the tombstone still sees it");
    lsm.set_gc_thresholds(GcTable::new(vec![(s.clone(), e.clone(), ts(50, 0))]));
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let view = lsm.view();
    let left = scan(&mut lsm, &mut disk, &view, &s, &e, ts(30, 0));
    assert!(left.is_empty(), "gone from the files: {left:?}");
    assert_eq!(keys(&mut lsm, &mut disk), vec![b"\x05a2".to_vec()]);
}

#[test]
fn the_derived_writes_of_a_dropped_index_go_whole() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, b"\x05\x01a", ts(10, 0), b"\x20x").unwrap();
    lsm.put(G, 2, b"\x05\x01b", ts(11, 0), b"\x20y").unwrap();
    lsm.put(G, 3, b"\x05\x02a", ts(12, 0), b"\x20z").unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    let table = GcTable::new(vec![(s, e, ts(5, 0))]);
    let dropped = vec![(b"\x05\x01".to_vec(), b"\x05\x02".to_vec())];
    lsm.set_gc_thresholds(table.with_dropped(dropped));
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(keys(&mut lsm, &mut disk), vec![b"\x05\x02a".to_vec()]);
}
