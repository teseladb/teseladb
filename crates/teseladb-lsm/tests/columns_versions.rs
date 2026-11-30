//! The column pieces and the version of the cluster (025 FR-056): a flush and a compaction write
//! the pieces of 025 FR-058 only once the node is told every node reads them, and before the
//! version goes down a compaction writes again, without them, every file that holds them, so
//! that a node from before them reads every file left.

mod common;

use common::columnar::{batched, rows};
use common::{open, small, ts};
use teseladb_bson::{Document, RawValue, Value};
use teseladb_keys::KeyBuilder;
use teseladb_lsm::{ColumnPieces, DOCUMENT_VALUE, Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const KEYS: u64 = 300;

/// A document that uses every piece: a subdocument, a long string and many fields.
fn doc(i: u64) -> Vec<u8> {
    let mut d = Document::new()
        .with("o", Document::new().with("a", i as i32))
        .with("url", format!("{}{}", "u".repeat(90), i % 3));
    for f in 0..80 {
        d.push(format!("f{f:02}"), Value::from(f));
    }
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn write(lsm: &mut Lsm, disk: &mut MemDisk, from: u64) {
    for i in from..from + KEYS {
        let key = KeyBuilder::document(1, 7, RawValue::Int64(i as i64));
        lsm.put(G, i + 1, key.as_bytes(), ts(10 + i, 0), &doc(i)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

fn compact(lsm: &mut Lsm, disk: &mut MemDisk) {
    lsm.compact_all();
    lsm.run_io(disk, Nanos::ZERO);
}

fn cfg() -> LsmConfig {
    LsmConfig { memtable_bytes: 8 << 20, ..small() }
}

#[test]
fn no_piece_is_written_until_the_node_is_told_every_node_reads_them() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&cfg(), &mut disk);
    assert_eq!(lsm.column_pieces(), ColumnPieces::NONE, "off by default");
    write(&mut lsm, &mut disk, 0);
    compact(&mut lsm, &mut disk);
    assert_eq!(lsm.files_with_column_pieces(), 0);
    lsm.set_column_pieces(ColumnPieces::ALL);
    write(&mut lsm, &mut disk, KEYS);
    assert!(lsm.files_with_column_pieces() > 0, "the flush wrote them");
    assert!(batched(&mut lsm, &mut disk, &[&["o", "a"], &["url"], &["f79"]]) > 0);
}

#[test]
fn before_the_version_goes_down_a_compaction_writes_again_every_file_that_holds_a_piece() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { column_pieces: ColumnPieces::ALL, ..cfg() }, &mut disk);
    write(&mut lsm, &mut disk, 0);
    compact(&mut lsm, &mut disk);
    // A file of the last level alone, and a newer one of level 0.
    write(&mut lsm, &mut disk, KEYS);
    let before = rows(&mut lsm, &mut disk);
    assert!(lsm.files_with_column_pieces() >= 2);
    lsm.set_column_pieces(ColumnPieces::NONE);
    compact(&mut lsm, &mut disk);
    assert_eq!(lsm.files_with_column_pieces(), 0);
    assert_eq!(rows(&mut lsm, &mut disk), before, "the same documents");
    // What is left reads as files from before the pieces: no column for what they added.
    assert_eq!(batched(&mut lsm, &mut disk, &[&["o", "a"]]), 0);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["url"]]), 0);
    assert!(batched(&mut lsm, &mut disk, &[&["f00"]]) > 0);
    // Reopened, the node finds no file with a piece.
    drop(lsm);
    let lsm = open(&cfg(), &mut disk);
    assert_eq!(lsm.files_with_column_pieces(), 0);
}

/// The way down from the cluster's versions (FR-056): when the pieces the versions allow narrow
/// below what some file holds, the LSM compacts everything by itself, and once that ends it
/// neither holds nor writes a piece.
#[test]
fn pieces_the_versions_no_longer_allow_are_compacted_away_without_being_asked() {
    let mut disk = MemDisk::new();
    let mut lsm = open(&LsmConfig { column_pieces: ColumnPieces::ALL, ..cfg() }, &mut disk);
    write(&mut lsm, &mut disk, 0);
    let before = rows(&mut lsm, &mut disk);
    assert!(lsm.files_with_column_pieces() > 0);
    assert!(lsm.column_pieces_left() > lsm.files_with_column_pieces(), "it still writes them");
    // The same pieces again change nothing.
    assert!(!lsm.set_column_pieces_by_versions(ColumnPieces::ALL));
    assert!(lsm.set_column_pieces_by_versions(ColumnPieces::NONE));
    assert!(lsm.files_with_column_pieces_beyond(ColumnPieces::NONE) > 0);
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(lsm.column_pieces_left(), 0);
    assert_eq!(rows(&mut lsm, &mut disk), before, "the same documents");
}

/// A node restarted without the pieces it had pinned holds files with them while its versions
/// allow none: the first time it is told so it compacts them away, though nothing changed.
#[test]
fn files_with_pieces_left_by_an_earlier_run_are_compacted_away_once_opened() {
    let mut disk = MemDisk::new();
    let pinned =
        LsmConfig { column_pieces: ColumnPieces::ALL, column_pieces_pinned: true, ..cfg() };
    let mut lsm = open(&pinned, &mut disk);
    write(&mut lsm, &mut disk, 0);
    assert!(lsm.files_with_column_pieces() > 0);
    drop(lsm);
    let mut lsm = open(&cfg(), &mut disk);
    assert_eq!(lsm.column_pieces(), ColumnPieces::NONE);
    assert!(lsm.files_with_column_pieces() > 0);
    assert!(!lsm.set_column_pieces_by_versions(ColumnPieces::NONE), "no change of pieces");
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(lsm.column_pieces_left(), 0);
    // Told again, it asks for nothing more.
    assert!(!lsm.set_column_pieces_by_versions(ColumnPieces::NONE));
}

/// Pieces pinned for a measurement run stay: the way down then waits for whoever pinned them.
#[test]
fn pinned_pieces_are_left_to_whoever_pinned_them() {
    let mut disk = MemDisk::new();
    let pinned =
        LsmConfig { column_pieces: ColumnPieces::ALL, column_pieces_pinned: true, ..cfg() };
    let mut lsm = open(&pinned, &mut disk);
    write(&mut lsm, &mut disk, 0);
    assert!(!lsm.set_column_pieces_by_versions(ColumnPieces::NONE));
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(lsm.column_pieces_left() > 0);
}
