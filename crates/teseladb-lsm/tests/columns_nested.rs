//! Columns of nested paths (025 FR-058): with the piece on, flushes and compactions write a
//! column for each path into subdocuments that more than half of a block's documents hold, and
//! a zone for the paths most documents of the file hold, within its cap of zones (004 FR-039). A scan that asks for a path
//! gets, in each batch, what the path names in each document: the value where every step of the
//! path is a document, nothing elsewhere. An array on the way leaves the path without a column
//! in its block. A file written without the piece reads as before.

mod common;

use common::columnar::{at_path, batched, files, span};
use common::{open, small, ts};
use teseladb_bson::{Document, RawValue, Value};
use teseladb_keys::columns::path_key;
use teseladb_keys::zone::{Bounds, Zones};
use teseladb_keys::{Direction, KeyBuilder, TypeBits, encode_value};
use teseladb_lsm::{ColumnPieces, DOCUMENT_VALUE, Lsm, LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos, Rng};

const G: GroupId = GroupId(1);
const KEYS: u64 = 400;

fn key(i: u64) -> Vec<u8> {
    KeyBuilder::document(1, 7, RawValue::Int64(i as i64)).as_bytes().to_vec()
}

fn nested() -> ColumnPieces {
    ColumnPieces { nested: true, ..ColumnPieces::NONE }
}

fn cfg(pieces: ColumnPieces) -> LsmConfig {
    LsmConfig { memtable_bytes: 8 << 20, column_pieces: pieces, ..small() }
}

/// A document whose `o` is most often a subdocument with `a`, a number that grows with `i`, and
/// `b.c`, a short string; at times `o` is missing, a number or, when `arrays`, an array.
fn doc(i: u64, rng: &mut Rng, arrays: bool) -> Vec<u8> {
    let mut d = Document::new().with("n", i as i64);
    match rng.range(0, 10) {
        0 => {}
        1 => d.push("o", 5),
        2 if arrays => d.push("o", Value::Array(vec![Value::from(1)])),
        _ => {
            let mut o = Document::new().with("a", i as i32);
            if rng.chance(0.8) {
                o.push("b", Document::new().with("c", format!("c{}", i % 7)));
            }
            d.push("o", o);
        }
    }
    d.push("pad", "p".repeat(rng.range(0, 40) as usize));
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn write(lsm: &mut Lsm, disk: &mut MemDisk, arrays: bool) {
    let mut rng = Rng::new(11);
    let mut keys: Vec<Vec<u8>> = (0..KEYS).map(key).collect();
    keys.sort();
    for (rank, k) in keys.iter().enumerate() {
        let rank = rank as u64;
        lsm.put(G, rank + 1, k, ts(10 + rank, 0), &doc(rank, &mut rng, arrays)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

/// Paths most documents hold, a top-level field, and a path under a field of numbers, which no
/// document holds.
const PATHS: [&[&str]; 4] = [&["o", "a"], &["o", "b", "c"], &["n"], &["n", "x"]];

#[test]
fn a_scan_gets_the_values_of_nested_paths_in_batches_after_a_flush_and_a_compaction() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(nested()), &mut disk);
    write(&mut lsm, &mut disk, false);
    let flushed = batched(&mut lsm, &mut disk, &PATHS);
    assert!(flushed > KEYS as usize / 2, "{flushed} documents in batches");
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let compacted = batched(&mut lsm, &mut disk, &PATHS);
    assert!(compacted > KEYS as usize / 2, "{compacted} after the compaction");
}

#[test]
fn a_path_no_document_holds_under_a_subdocument_is_unknown_and_read_as_rows() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(nested()), &mut disk);
    write(&mut lsm, &mut disk, false);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["o", "zz"]]), 0);
}

#[test]
fn an_array_on_the_way_leaves_its_block_without_the_path_and_the_scan_reads_its_rows() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(nested()), &mut disk);
    write(&mut lsm, &mut disk, true);
    // Every block holds a document whose `o` is an array: no block gives `o.a`, and the
    // scan gives every document as a row; `n` alone still comes in batches.
    assert_eq!(batched(&mut lsm, &mut disk, &[&["o", "a"]]), 0);
    assert!(batched(&mut lsm, &mut disk, &[&["n"]]) > KEYS as usize / 2);
}

fn encoded(a: i32) -> Vec<u8> {
    let mut out = Vec::new();
    encode_value(&mut out, RawValue::Int32(a), Direction::Ascending, &mut TypeBits::default());
    out
}

/// A filtered scan for `o.a >= 300` over the collection: the documents it keeps and the blocks
/// it passed over.
fn filtered(lsm: &mut Lsm, disk: &mut MemDisk, pruned: bool) -> (Vec<Vec<u8>>, u64) {
    let (start, end) = span();
    let path = path_key(&["o", "a"]);
    let at_least = encoded(300);
    let may_match = |z: &dyn Zones| match z.field(&path) {
        Bounds::Absent => false,
        b => b.span().is_none_or(|(_, max)| max >= at_least.as_slice()),
    };
    let mut s = lsm.view().scan(&start, &end, ts(1 << 40, 0));
    let mut kept = Vec::new();
    loop {
        let step = if pruned { s.next_pruned(lsm, &may_match) } else { s.next(lsm) };
        match step {
            Step::Item(i) => {
                if matches!(at_path(&i.value, &["o", "a"]), Some(Value::Int32(a)) if a >= 300) {
                    kept.push(i.key);
                }
            }
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return (kept, s.skipped_blocks()),
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

#[test]
fn the_zone_of_a_nested_path_lets_a_filtered_scan_pass_over_blocks() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(nested()), &mut disk);
    write(&mut lsm, &mut disk, false);
    let (all, none) = filtered(&mut lsm, &mut disk, false);
    assert_eq!(none, 0);
    let (pruned, skipped) = filtered(&mut lsm, &mut disk, true);
    assert!(skipped >= 3, "{skipped} blocks passed over");
    assert_eq!(pruned, all);
    // Without the piece the file keeps no zone for the path, and nothing is passed over.
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(ColumnPieces::NONE), &mut disk);
    write(&mut lsm, &mut disk, false);
    assert_eq!(filtered(&mut lsm, &mut disk, true), (all, 0));
}

#[test]
fn an_array_on_the_way_leaves_the_zone_of_the_path_unknown() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(nested()), &mut disk);
    write(&mut lsm, &mut disk, true);
    let (all, _) = filtered(&mut lsm, &mut disk, false);
    let (pruned, skipped) = filtered(&mut lsm, &mut disk, true);
    assert_eq!(pruned, all);
    assert_eq!(skipped, 0, "every block holds an array at `o`");
}

#[test]
fn a_file_without_subdocuments_is_written_byte_for_byte_as_without_the_piece() {
    let flat = |i: u64| {
        let d = Document::new().with("n", i as i64).with("s", format!("v{}", i % 5));
        [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
    };
    let mut written = Vec::new();
    for pieces in [ColumnPieces::NONE, ColumnPieces::ALL] {
        let mut disk = MemDisk::new();
        let mut lsm = open(&cfg(pieces), &mut disk);
        for i in 0..KEYS {
            lsm.put(G, i + 1, &key(i), ts(10 + i, 0), &flat(i)).unwrap();
        }
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
        assert_eq!(lsm.files_with_column_pieces(), 0);
        written.push(files(&mut disk));
    }
    assert!(!written[0].is_empty());
    assert_eq!(written[0], written[1]);
}

#[test]
fn a_file_written_without_the_piece_reads_as_before_with_it_on() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(ColumnPieces::NONE), &mut disk);
    write(&mut lsm, &mut disk, false);
    let top = batched(&mut lsm, &mut disk, &[&["n"]]);
    // The old file has no column for `o`, a subdocument: a path into it reads as rows.
    assert_eq!(batched(&mut lsm, &mut disk, &[&["o", "a"]]), 0);
    drop(lsm);
    let mut lsm = open(&cfg(nested()), &mut disk);
    assert_eq!(lsm.files_with_column_pieces(), 0);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["n"]]), top);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["o", "a"]]), 0);
    // Once a compaction writes it again with the piece, the path comes in batches.
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(lsm.files_with_column_pieces() > 0);
    assert!(batched(&mut lsm, &mut disk, &[&["o", "a"]]) > KEYS as usize / 2);
}
