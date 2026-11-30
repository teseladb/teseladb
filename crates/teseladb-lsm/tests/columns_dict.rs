//! Strings longer than 64 bytes in the column blocks (025 FR-058): with the piece on, a field
//! whose strings are long keeps its column with a dictionary of its block's distinct values, and
//! a scan that asks for it gets each document's value in its batches. A file written without the
//! piece reads as before: the field has no column and its blocks are read as rows.

mod common;

use common::columnar::{batched, files};
use common::{open, small, ts};
use teseladb_bson::{Document, RawValue};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::MAX_CELL;
use teseladb_lsm::{ColumnPieces, DOCUMENT_VALUE, Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const KEYS: u64 = 400;

fn dictionary() -> ColumnPieces {
    ColumnPieces { dictionary: true, ..ColumnPieces::NONE }
}

fn open_with(pieces: ColumnPieces, disk: &mut MemDisk) -> Lsm {
    open(&LsmConfig { memtable_bytes: 8 << 20, column_pieces: pieces, ..small() }, disk)
}

/// A document whose `url` is one of a few strings of 100 bytes and more, or a short one.
fn doc(i: u64) -> Vec<u8> {
    let url = match i % 9 {
        0 => "short".to_owned(),
        n => format!("https://example.test/{}/{}", "p".repeat(80), n % 4),
    };
    let d = Document::new().with("n", i as i64).with("url", url);
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn write(lsm: &mut Lsm, disk: &mut MemDisk) {
    for i in 0..KEYS {
        let key = KeyBuilder::document(1, 7, RawValue::Int64(i as i64));
        lsm.put(G, i + 1, key.as_bytes(), ts(10 + i, 0), &doc(i)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

#[test]
fn long_strings_come_in_batches_after_a_flush_and_a_compaction() {
    assert!("https://example.test/".len() + 82 > MAX_CELL);
    let mut disk = MemDisk::new();
    let mut lsm = open_with(dictionary(), &mut disk);
    write(&mut lsm, &mut disk);
    assert!(lsm.files_with_column_pieces() > 0);
    assert!(batched(&mut lsm, &mut disk, &[&["url"], &["n"]]) > KEYS as usize / 2);
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(batched(&mut lsm, &mut disk, &[&["url"]]) > KEYS as usize / 2);
}

#[test]
fn the_dictionary_keeps_a_long_string_once_a_block_and_not_once_a_document() {
    let mut sizes = Vec::new();
    for pieces in [ColumnPieces::NONE, dictionary()] {
        let mut disk = MemDisk::new();
        let mut lsm = open_with(pieces, &mut disk);
        write(&mut lsm, &mut disk);
        sizes.push(files(&mut disk).iter().map(|(_, b)| b.len()).sum::<usize>());
    }
    // Each block of about 30 documents keeps its four long strings (107 bytes each) once and a
    // code of one byte for each document: about 16 bytes a document, where a column holding
    // each string would take 107.
    let per_doc = (sizes[1] - sizes[0]) as f64 / KEYS as f64;
    assert!(per_doc < 107.0 / 3.0, "{per_doc:.1} more bytes a document ({sizes:?})");
}

#[test]
fn a_file_written_without_the_piece_reads_its_long_strings_as_rows() {
    let mut disk = MemDisk::new();
    let mut lsm = open_with(ColumnPieces::NONE, &mut disk);
    write(&mut lsm, &mut disk);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["url"]]), 0);
    drop(lsm);
    let mut lsm = open_with(dictionary(), &mut disk);
    assert_eq!(batched(&mut lsm, &mut disk, &[&["url"]]), 0);
    assert!(batched(&mut lsm, &mut disk, &[&["n"]]) > KEYS as usize / 2);
}
