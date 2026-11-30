//! Blocks of more than 64 field names (025 FR-058): with the piece on, a block of documents with
//! hundreds of fields keeps a column for each, and a scan that asks for any of them gets each
//! document's value in its batches. A file written without the piece reads as before: a field
//! past the 64 first ones has no column.

mod common;

use common::columnar::batched;
use common::{open, small, ts};
use teseladb_bson::{Document, RawValue};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::MAX_NAMES;
use teseladb_lsm::{ColumnPieces, DOCUMENT_VALUE, Lsm, LsmConfig};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const KEYS: u64 = 200;
const FIELDS: usize = 200;
const _: () = assert!(FIELDS > MAX_NAMES);

fn wide() -> ColumnPieces {
    ColumnPieces { wide: true, ..ColumnPieces::NONE }
}

fn open_with(pieces: ColumnPieces, disk: &mut MemDisk) -> Lsm {
    open(&LsmConfig { memtable_bytes: 8 << 20, column_pieces: pieces, ..small() }, disk)
}

/// A document of [`FIELDS`] small fields, some of them missing in some documents.
fn doc(i: u64) -> Vec<u8> {
    let mut d = Document::new();
    for f in 0..FIELDS {
        if !(i as usize + f).is_multiple_of(7) {
            d.push(format!("f{f:03}"), (i as i32) * 1000 + f as i32);
        }
    }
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
fn every_field_of_a_wide_block_comes_in_batches() {
    let mut disk = MemDisk::new();
    let mut lsm = open_with(wide(), &mut disk);
    write(&mut lsm, &mut disk);
    assert!(lsm.files_with_column_pieces() > 0);
    let last = format!("f{:03}", FIELDS - 1);
    let n = batched(&mut lsm, &mut disk, &[&["f000"], &[last.as_str()], &["absent"]]);
    assert!(n > KEYS as usize / 2, "{n} documents in batches");
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert!(batched(&mut lsm, &mut disk, &[&[last.as_str()]]) > KEYS as usize / 2);
}

#[test]
fn a_file_written_without_the_piece_has_no_column_past_the_first_names() {
    let mut disk = MemDisk::new();
    let mut lsm = open_with(ColumnPieces::NONE, &mut disk);
    write(&mut lsm, &mut disk);
    let last = format!("f{:03}", FIELDS - 1);
    assert_eq!(batched(&mut lsm, &mut disk, &[&[last.as_str()]]), 0);
    assert!(batched(&mut lsm, &mut disk, &[&["f000"]]) > KEYS as usize / 2);
    drop(lsm);
    let mut lsm = open_with(wide(), &mut disk);
    assert_eq!(batched(&mut lsm, &mut disk, &[&[last.as_str()]]), 0);
}
