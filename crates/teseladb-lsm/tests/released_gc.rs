//! The compaction drops released documents (025 FR-065, T156): once a range's GC threshold
//! passes the mark of a `Release`, the range hands the window with the threshold, and a
//! compaction into the last level drops the newest version at or below the threshold of each
//! document of the window's keys whose rule field is a date in it. Documents outside the window,
//! without the field, with another type, or of other keys stay; a compaction that does not reach
//! the last level drops nothing, since an older version below would show again.

mod common;

use common::{open, scan, small, ts};
use teseladb_bson::{Document, RawValue, Value};
use teseladb_keys::KeyBuilder;
use teseladb_lsm::{DOCUMENT_VALUE, GcTable, Lsm, ReleasedDrop};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);

fn key(coll: u32, i: i32) -> Vec<u8> {
    KeyBuilder::document(1, coll, RawValue::Int32(i)).as_bytes().to_vec()
}

fn dated(ms: i64) -> Vec<u8> {
    let d = Document::new().with("t", Value::DateTime(ms)).with("pad", "p".repeat(20));
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn span(coll: u32) -> (Vec<u8>, Vec<u8>) {
    let (s, e) = (KeyBuilder::collection_start(1, coll), KeyBuilder::collection_end(1, coll));
    (s.as_bytes().to_vec(), e.as_bytes().to_vec())
}

fn everything() -> (Vec<u8>, Vec<u8>) {
    (vec![0], vec![0xff; 4])
}

/// The keys the newest scan sees.
fn keys(lsm: &mut Lsm, disk: &mut MemDisk) -> Vec<Vec<u8>> {
    let (s, e) = everything();
    let view = lsm.view();
    scan(lsm, disk, &view, &s, &e, ts(1 << 40, 0)).into_iter().map(|r| r.0).collect()
}

fn drop_window(coll: u32, low: i64, high: i64) -> ReleasedDrop {
    let (start, end) = span(coll);
    ReleasedDrop { start, end, field: "t".into(), low, high }
}

#[test]
fn a_compaction_into_the_last_level_drops_the_released_documents() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    // In the collection: two old documents, one new, one without a date; one old elsewhere.
    lsm.put(G, 1, &key(7, 1), ts(10, 0), &dated(100)).unwrap();
    lsm.put(G, 2, &key(7, 2), ts(11, 0), &dated(200)).unwrap();
    lsm.put(G, 3, &key(7, 3), ts(12, 0), &dated(5_000)).unwrap();
    let undated =
        [&[DOCUMENT_VALUE][..], &Document::new().with("t", 1).to_bytes().unwrap()].concat();
    lsm.put(G, 4, &key(7, 4), ts(13, 0), &undated).unwrap();
    lsm.put(G, 5, &key(8, 1), ts(14, 0), &dated(100)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    let table = GcTable::new(vec![(s, e, ts(50, 0))]);
    let range = span(7);
    lsm.set_gc_thresholds(
        table.with_released((&range.0, &range.1), vec![drop_window(7, i64::MIN, 1_000)]),
    );
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let left = keys(&mut lsm, &mut disk);
    assert!(!left.contains(&key(7, 1)) && !left.contains(&key(7, 2)), "released, dropped");
    for k in [key(7, 3), key(7, 4), key(8, 1)] {
        assert!(left.contains(&k), "kept: {k:?}");
    }
}

/// A document of `ms` whose value goes to a value file: far above the separation threshold.
fn large(ms: i64) -> Vec<u8> {
    let d = Document::new().with("t", Value::DateTime(ms)).with("pad", "p".repeat(16 << 10));
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

#[test]
fn a_released_document_in_a_value_file_is_dropped_too() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    // Two large old documents (the first with a newer version, also old), one large new one.
    lsm.put(G, 1, &key(7, 1), ts(10, 0), &large(100)).unwrap();
    lsm.put(G, 2, &key(7, 1), ts(20, 0), &large(150)).unwrap();
    lsm.put(G, 3, &key(7, 2), ts(11, 0), &large(200)).unwrap();
    lsm.put(G, 4, &key(7, 3), ts(12, 0), &large(5_000)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    let range = span(7);
    let table = GcTable::new(vec![(s.clone(), e.clone(), ts(50, 0))]);
    lsm.set_gc_thresholds(
        table.with_released((&range.0, &range.1), vec![drop_window(7, i64::MIN, 1_000)]),
    );
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(keys(&mut lsm, &mut disk), vec![key(7, 3)], "the released ones dropped");
    // The document that stays still reads whole from its value file.
    let view = lsm.view();
    let rows = scan(&mut lsm, &mut disk, &view, &s, &e, ts(1 << 40, 0));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3, large(5_000));
}

#[test]
fn nothing_is_dropped_above_the_threshold_or_without_a_window() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, &key(7, 1), ts(100, 0), &dated(100)).unwrap();
    lsm.put(G, 2, &key(7, 2), ts(10, 0), &dated(100)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    let range = span(7);
    // The version at 100 is above the threshold of 50: a read between them still sees it.
    let table = GcTable::new(vec![(s.clone(), e.clone(), ts(50, 0))]);
    lsm.set_gc_thresholds(
        table.with_released((&range.0, &range.1), vec![drop_window(7, i64::MIN, 1_000)]),
    );
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(keys(&mut lsm, &mut disk), vec![key(7, 1)]);
    // Handing no window for the range takes the drops back.
    let table = GcTable::new(vec![(s, e, ts(500, 0))]);
    lsm.set_gc_thresholds(table.with_released((&range.0, &range.1), Vec::new()));
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(keys(&mut lsm, &mut disk), vec![key(7, 1)]);
}

/// A bucket of a time series whose measurements go from `min` to `max`.
fn bucket(min: i64, max: i64) -> Vec<u8> {
    let control = Document::new()
        .with("min", Document::new().with("t", Value::DateTime(min)))
        .with("max", Document::new().with("t", Value::DateTime(max)));
    let d = Document::new().with("control", control).with("pad", "p".repeat(20));
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

/// 025 FR-065, T157: a released time series frees its local buckets. Its range freezes and
/// releases on `control.max.<timeField>` (the archive job's `frozen_field`), so the compaction
/// drops a bucket whose last measurement is in the window and keeps one that reaches past it.
#[test]
fn a_released_time_series_frees_its_buckets_by_their_last_measurement() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&small(), &mut disk);
    lsm.put(G, 1, &key(7, 1), ts(10, 0), &bucket(100, 400)).unwrap();
    lsm.put(G, 2, &key(7, 2), ts(11, 0), &bucket(-500, 900)).unwrap();
    lsm.put(G, 3, &key(7, 3), ts(12, 0), &bucket(800, 2_000)).unwrap();
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let (s, e) = everything();
    let range = span(7);
    let table = GcTable::new(vec![(s, e, ts(50, 0))]);
    let window = ReleasedDrop { field: "control.max.t".into(), ..drop_window(7, 0, 1_000) };
    lsm.set_gc_thresholds(table.with_released((&range.0, &range.1), vec![window]));
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(keys(&mut lsm, &mut disk), vec![key(7, 3)], "the buckets under the window go");
}

#[test]
fn the_windows_of_a_range_replace_its_own_and_leave_the_others() {
    let (s, e) = everything();
    let base = GcTable::new(vec![(s, e, ts(50, 0))]);
    let (a, b) = (span(7), span(8));
    let t = base
        .with_released((&a.0, &a.1), vec![drop_window(7, 0, 10)])
        .with_released((&b.0, &b.1), vec![drop_window(8, 0, 20)]);
    let t = t.with_released((&a.0, &a.1), vec![drop_window(7, 10, 30)]);
    assert_eq!(t.released(), [drop_window(7, 10, 30), drop_window(8, 0, 20)]);
}
