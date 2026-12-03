//! Runs of column blocks (010 FR-033): with the piece on, a file keeps one column block for the data blocks that
//! follow one another, and a scan that asks for columns gets the documents of a run in one batch where it got a
//! batch for each data block. The scan still decides data block by data block: where it starts or ends inside a run,
//! or another source holds a key of one of its blocks, it takes the blocks it may and reads the others as rows. A
//! file written without the piece reads as before.

mod common;

use std::sync::Arc;

use common::{open, small, ts};
use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::RUN_DOCS;
use teseladb_lsm::{ColumnPieces, ColumnStep, DOCUMENT_VALUE, Lsm, LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const FIELDS: [&str; 3] = ["n", "country", "amount"];

fn runs() -> ColumnPieces {
    ColumnPieces { runs: true, ..ColumnPieces::NONE }
}

/// An LSM whose flush writes one file, so that the runs are those of its data blocks.
fn open_with(pieces: ColumnPieces, disk: &mut MemDisk) -> Lsm {
    open_caching(pieces, 16 << 20, disk)
}

/// [`open_with`] a block cache of `cache_bytes`.
fn open_caching(pieces: ColumnPieces, cache_bytes: u64, disk: &mut MemDisk) -> Lsm {
    let cfg = LsmConfig {
        memtable_bytes: 64 << 20,
        target_file_bytes: 64 << 20,
        cache_bytes,
        column_pieces: pieces,
        ..small()
    };
    open(&cfg, disk)
}

fn key(i: u64) -> Vec<u8> {
    KeyBuilder::document(1, 7, RawValue::Int64(i as i64)).as_bytes().to_vec()
}

/// Event `i`: a number, a text and an amount one document in four does not hold.
fn doc(i: u64, version: u32) -> Vec<u8> {
    let d = Document::new()
        .with("n", i as i64)
        .with("country", ["ES", "FR", "PT"][i as usize % 3])
        .with("version", i64::from(version));
    let d = if i.is_multiple_of(4) { d } else { d.with("amount", i as f64 / 2.0) };
    [&[DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
}

fn write(lsm: &mut Lsm, disk: &mut MemDisk, keys: u64) {
    for i in 0..keys {
        lsm.put(G, i + 1, &key(i), ts(10, 0), &doc(i, 0)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

fn span() -> (Vec<u8>, Vec<u8>) {
    let (s, e) = (KeyBuilder::collection_start(1, 7), KeyBuilder::collection_end(1, 7));
    (s.as_bytes().to_vec(), e.as_bytes().to_vec())
}

/// The newest version of each document of `[start, end)`, as the scan of the rows gives them.
fn rows(lsm: &mut Lsm, disk: &mut MemDisk, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut s = lsm.view().scan(start, end, ts(1 << 40, 0));
    let mut out = Vec::new();
    loop {
        match s.next(lsm) {
            Step::Item(i) => out.push((i.key, i.value.to_vec())),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return out,
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// What a scan that asks for columns gave, in its order: the documents of a batch, or one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece {
    Batch(usize),
    Row,
}

/// The documents of each batch among `pieces`.
fn batches(pieces: &[Piece]) -> Vec<usize> {
    pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Batch(docs) => Some(*docs),
            Piece::Row => None,
        })
        .collect()
}

/// The rows that came one by one among `pieces`.
fn single(pieces: &[Piece]) -> usize {
    pieces.iter().filter(|p| **p == Piece::Row).count()
}

/// Scans `[start, end)` asking for the columns of [`FIELDS`] and checks every row and every cell of every batch
/// against the scan of the rows.
fn scan(lsm: &mut Lsm, disk: &mut MemDisk, start: &[u8], end: &[u8]) -> Vec<Piece> {
    let all = rows(lsm, disk, start, end);
    let want: Arc<[String]> = FIELDS.iter().map(|f| (*f).to_owned()).collect();
    let mut s = lsm.view().scan(start, end, ts(1 << 40, 0)).with_columns(want);
    let mut at = 0;
    let mut out = Vec::new();
    loop {
        match s.next_columns(lsm, None) {
            ColumnStep::Step(Step::Item(i)) => {
                assert_eq!((&i.key, &i.value.to_vec()), (&all[at].0, &all[at].1), "row {at}");
                at += 1;
                out.push(Piece::Row);
            }
            ColumnStep::Step(Step::Miss(_)) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            ColumnStep::Step(Step::Done) => break,
            ColumnStep::Step(Step::Failed(e)) => panic!("{e}"),
            ColumnStep::Columns(c) => {
                let view = c.view();
                assert_eq!(view.docs(), c.docs);
                for field in FIELDS {
                    let cells = view.cells(field).expect("a batch gives every field asked for");
                    assert_eq!(cells.len(), c.docs, "{field}");
                    for (j, cell) in cells.enumerate() {
                        let stored = RawDoc::from_bytes(&all[at + j].1[1..]).unwrap();
                        let expected = stored.get(field).map(Value::from);
                        assert_eq!(cell.map(Value::from), expected, "{field} of row {}", at + j);
                    }
                }
                at += c.docs;
                assert_eq!(c.last, all[at - 1].0, "the batch ends at its last document");
                out.push(Piece::Batch(c.docs));
            }
        }
    }
    assert_eq!(at, all.len(), "every row");
    out
}

/// The reason of the runs: the documents of a file's data blocks that follow one another come in one batch. The
/// same documents written without the piece come in a batch for each data block.
#[test]
fn a_scan_takes_the_data_blocks_of_a_run_in_one_batch() {
    const KEYS: u64 = 3_000;
    let (start, end) = span();

    let mut disk = MemDisk::new();
    let mut plain = open_with(ColumnPieces::NONE, &mut disk);
    write(&mut plain, &mut disk, KEYS);
    let by_block = scan(&mut plain, &mut disk, &start, &end);
    assert_eq!(plain.files_with_column_pieces(), 0);
    assert_eq!(batches(&by_block).iter().sum::<usize>(), KEYS as usize);
    assert!(batches(&by_block).len() > 30, "a batch for each data block: {by_block:?}");

    let mut disk = MemDisk::new();
    let mut lsm = open_with(runs(), &mut disk);
    write(&mut lsm, &mut disk, KEYS);
    assert_eq!(lsm.files_with_column_pieces(), 1);
    assert_eq!(scan(&mut lsm, &mut disk, &start, &end), [Piece::Batch(KEYS as usize)]);

    // The file reads the same after the node stops and starts, and after its compaction writes it again.
    drop(lsm);
    let mut lsm = open_with(runs(), &mut disk);
    assert_eq!(scan(&mut lsm, &mut disk, &start, &end), [Piece::Batch(KEYS as usize)]);
    lsm.compact_all();
    lsm.run_io(&mut disk, Nanos::ZERO);
    assert_eq!(scan(&mut lsm, &mut disk, &start, &end), [Piece::Batch(KEYS as usize)]);
}

/// A run takes data blocks until it holds its documents: a file of more keeps several runs.
#[test]
fn a_file_of_more_documents_than_a_run_keeps_several() {
    const KEYS: u64 = 20_000;
    let (start, end) = span();
    let mut disk = MemDisk::new();
    let mut lsm = open_with(runs(), &mut disk);
    write(&mut lsm, &mut disk, KEYS);

    let pieces = scan(&mut lsm, &mut disk, &start, &end);

    let sizes = batches(&pieces);
    assert_eq!((sizes.iter().sum::<usize>(), single(&pieces)), (KEYS as usize, 0));
    assert_eq!(sizes.len(), 3, "{sizes:?}");
    // The data block that reaches the documents of a run is its last: at most a block's documents more.
    assert!(sizes[..2].iter().all(|docs| (RUN_DOCS..RUN_DOCS + 200).contains(docs)), "{sizes:?}");
}

/// A scan that starts or ends inside a run takes the data blocks it holds whole, in one batch, and reads as rows
/// only the block it starts in and the one it ends in.
#[test]
fn a_scan_that_starts_or_ends_inside_a_run_takes_the_blocks_it_holds_whole() {
    const KEYS: u64 = 3_000;
    let (start, end) = span();
    let mut disk = MemDisk::new();
    let mut lsm = open_with(runs(), &mut disk);
    write(&mut lsm, &mut disk, KEYS);
    let all = rows(&mut lsm, &mut disk, &start, &end);
    // The documents of the largest data block: what a scan may have to read as rows at each end.
    let mut plain_disk = MemDisk::new();
    let mut plain = open_with(ColumnPieces::NONE, &mut plain_disk);
    write(&mut plain, &mut plain_disk, KEYS);
    let block = *batches(&scan(&mut plain, &mut plain_disk, &start, &end)).iter().max().unwrap();

    for (from, to) in [(1_000, 2_500), (0, 1_777), (1_234, KEYS as usize), (40, 45)] {
        let stop = all.get(to).map_or(end.clone(), |row| row.0.clone());
        let pieces = scan(&mut lsm, &mut disk, &all[from].0, &stop);
        let (sizes, alone) = (batches(&pieces), single(&pieces));
        assert_eq!(sizes.iter().sum::<usize>() + alone, to - from, "{from}..{to}");
        assert!(
            sizes.len() <= 1,
            "the blocks held whole come in one batch: {from}..{to} {sizes:?}"
        );
        assert!(
            alone < 2 * block,
            "only the blocks at the ends come as rows: {from}..{to} {alone}"
        );
    }
}

/// A newer version of one document, in the memtable, leaves its data block to the rows: the blocks of the run
/// before it and after it still come as columns, in a batch each.
#[test]
fn a_newer_write_over_a_key_of_a_run_leaves_only_its_block_to_the_rows() {
    const KEYS: u64 = 3_000;
    let (start, end) = span();
    let mut disk = MemDisk::new();
    let mut lsm = open_with(runs(), &mut disk);
    write(&mut lsm, &mut disk, KEYS);
    let all = rows(&mut lsm, &mut disk, &start, &end);
    let changed = RawDoc::from_bytes(&all[1_500].1[1..]).unwrap().get("n");
    let Some(RawValue::Int64(n)) = changed else { panic!("a document of the collection") };

    lsm.put(G, KEYS + 1, &all[1_500].0, ts(20, 0), &doc(n as u64, 1)).unwrap();

    let pieces = scan(&mut lsm, &mut disk, &start, &end);
    let (sizes, alone) = (batches(&pieces), single(&pieces));
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    assert_eq!(sizes.iter().sum::<usize>() + alone, KEYS as usize);
    assert!((1..200).contains(&alone), "one data block as rows: {alone}");
    let first = pieces.iter().position(|p| *p == Piece::Row).unwrap();
    assert_eq!(
        pieces[..first],
        [Piece::Batch(sizes[0])],
        "a batch, the rows of the block, a batch"
    );
}

/// A run is read whole from the disk and kept whole in the cache: one larger than the cache's room is still read,
/// each time from the disk.
#[test]
fn a_run_larger_than_the_cache_is_read_all_the_same() {
    const KEYS: u64 = 9_000;
    let (start, end) = span();
    let mut disk = MemDisk::new();
    let mut lsm = open_caching(runs(), 64 << 10, &mut disk);
    write(&mut lsm, &mut disk, KEYS);

    for _ in 0..2 {
        let pieces = scan(&mut lsm, &mut disk, &start, &end);
        assert_eq!((batches(&pieces).iter().sum::<usize>(), single(&pieces)), (KEYS as usize, 0));
        assert_eq!(batches(&pieces).len(), 2, "{pieces:?}");
    }
}

/// The runs of a file whose columns of one type are plain buffers (the piece `typed`) read as the same rows, whole,
/// in part and around a newer write.
#[test]
fn runs_of_plain_buffers_read_the_same_rows() {
    const KEYS: u64 = 9_000;
    let (start, end) = span();
    let mut disk = MemDisk::new();
    let mut lsm = open_with(ColumnPieces { typed: true, ..runs() }, &mut disk);
    write(&mut lsm, &mut disk, KEYS);
    let all = rows(&mut lsm, &mut disk, &start, &end);

    let pieces = scan(&mut lsm, &mut disk, &start, &end);
    assert_eq!((batches(&pieces).len(), single(&pieces)), (2, 0), "{pieces:?}");
    let pieces = scan(&mut lsm, &mut disk, &all[1_000].0, &all[8_500].0);
    assert_eq!(batches(&pieces).iter().sum::<usize>() + single(&pieces), 7_500);
    assert!(batches(&pieces).len() <= 2, "{pieces:?}");

    let stored = RawDoc::from_bytes(&all[4_000].1[1..]).unwrap();
    let Some(RawValue::Int64(n)) = stored.get("n") else { panic!("a document of the collection") };
    lsm.put(G, KEYS + 1, &all[4_000].0, ts(20, 0), &doc(n as u64, 1)).unwrap();
    let pieces = scan(&mut lsm, &mut disk, &start, &end);
    assert_eq!(batches(&pieces).iter().sum::<usize>() + single(&pieces), KEYS as usize);
    assert!((1..200).contains(&single(&pieces)), "one data block as rows: {pieces:?}");
}
