//! The rows of SQL as columns (032 FR-013): a scan that asks for them gets those of a data block, or of a run of them, in
//! one batch with the type of each column, and the same rows as the scan that reads them one by one.

mod common;

use std::sync::Arc;

use common::{open, small, ts};
use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::{Cell, Head, Kind, RowView, write};
use teseladb_lsm::columns::typed::{NAME, RowKinds};
use teseladb_lsm::{ColumnPieces, ColumnStep, DOCUMENT_VALUE, KnownRows, Lsm, LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const G: GroupId = GroupId(1);
const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };
const KINDS: [Kind; 3] = [Kind::InKey, Kind::Int8, Kind::Var];
const ROWS: u64 = 3_000;

/// Knows [`TABLE`] and no other.
#[derive(Debug)]
struct Catalog;

impl RowKinds for Catalog {
    fn kinds(&self, table: TableSpace, part: u32) -> Option<Vec<Kind>> {
        (table == TABLE && part == 0).then(|| KINDS.to_vec())
    }
}

fn open_with(pieces: ColumnPieces, known: bool, disk: &mut MemDisk) -> Lsm {
    let cfg = LsmConfig {
        memtable_bytes: 64 << 20,
        target_file_bytes: 64 << 20,
        cache_bytes: 16 << 20,
        column_pieces: pieces,
        row_kinds: known.then(|| KnownRows(Arc::new(Catalog))),
        ..small()
    };
    open(&cfg, disk)
}

fn typed(runs: bool) -> ColumnPieces {
    ColumnPieces { rows: true, runs, ..ColumnPieces::NONE }
}

fn key(table: TableSpace, i: u64) -> Vec<u8> {
    table.row(&i.to_be_bytes())
}

fn row(i: u64, version: u64) -> Vec<u8> {
    let (number, text) = ((i * 10 + version).to_le_bytes(), vec![b'x'; i as usize % 50]);
    let number = if i.is_multiple_of(7) { Cell::Null } else { Cell::Fixed(&number) };
    let cells = [Cell::Absent, number, Cell::Var(0, &text)];
    let row = write(Head { xid: version, number: i }, &KINDS, &cells).unwrap();
    [&[DOCUMENT_VALUE][..], &u128::from(i).to_be_bytes(), &row].concat()
}

fn fill(lsm: &mut Lsm, disk: &mut MemDisk, table: TableSpace) {
    for i in 0..ROWS {
        lsm.put(G, i + 1, &key(table, i), ts(10, 0), &row(i, 0)).unwrap();
    }
    lsm.flush();
    lsm.run_io(disk, Nanos::ZERO);
}

/// Scans rows `[from, to)` of a table asking for their columns, checks them against the scan of the rows, and gives how
/// many came in each batch and how many alone.
fn scan(
    lsm: &mut Lsm,
    disk: &mut MemDisk,
    table: TableSpace,
    from: u64,
    to: u64,
) -> (Vec<usize>, usize) {
    let (start, end) = (key(table, from), key(table, to));
    let mut all = Vec::new();
    let mut s = lsm.view().scan(&start, &end, ts(1 << 40, 0));
    loop {
        match s.next(lsm) {
            Step::Item(i) => all.push((i.key, i.value.to_vec())),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => break,
            Step::Failed(e) => panic!("{e}"),
        }
    }
    assert_eq!(all.len() as u64, to - from);
    let mut s = lsm.view().scan(&start, &end, ts(1 << 40, 0)).with_rows();
    let (mut at, mut batches, mut alone) = (0, Vec::new(), 0);
    loop {
        match s.next_columns(lsm, None) {
            ColumnStep::Step(Step::Item(i)) => {
                assert_eq!((&i.key, &i.value.to_vec()), (&all[at].0, &all[at].1), "row {at}");
                at += 1;
                alone += 1;
            }
            ColumnStep::Step(Step::Miss(_)) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            ColumnStep::Step(Step::Done) => break,
            ColumnStep::Step(Step::Failed(e)) => panic!("{e}"),
            ColumnStep::Columns(c) => {
                let view = c.rows().expect("rows of SQL");
                assert_eq!((view.rows(), view.table, view.part), (c.docs, table, 0));
                for j in 0..view.rows() {
                    let (key, value) = &all[at + j];
                    assert_eq!(&view.key(j), key);
                    assert_eq!(&view.name(j).unwrap()[..], &value[1..=NAME]);
                    let mut cells = Vec::new();
                    RowView::open(&value[1 + NAME..]).unwrap().cells(&KINDS, &mut cells).unwrap();
                    for (column, cell) in cells.iter().enumerate() {
                        assert_eq!(view.column(column).unwrap().cell(j), *cell);
                    }
                }
                at += c.docs;
                assert_eq!(c.last, all[at - 1].0);
                batches.push(c.docs);
            }
        }
    }
    assert_eq!(at, all.len(), "every row");
    (batches, alone)
}

#[test]
fn a_scan_takes_the_rows_of_each_data_block_or_run_as_columns() {
    let mut disk = MemDisk::new();
    let mut lsm = open_with(typed(false), true, &mut disk);
    fill(&mut lsm, &mut disk, TABLE);
    assert_eq!(lsm.files_with_column_pieces(), 1);
    let (batches, alone) = scan(&mut lsm, &mut disk, TABLE, 0, ROWS);
    assert_eq!((batches.iter().sum::<usize>(), alone), (ROWS as usize, 0));
    assert!(batches.len() > 5, "{batches:?}");

    let mut disk = MemDisk::new();
    let mut lsm = open_with(typed(true), true, &mut disk);
    fill(&mut lsm, &mut disk, TABLE);
    assert_eq!(scan(&mut lsm, &mut disk, TABLE, 0, ROWS), (vec![ROWS as usize], 0));
    // It starts and ends inside a block: those come as rows.
    let (batches, alone) = scan(&mut lsm, &mut disk, TABLE, 5, ROWS - 5);
    assert!(batches.len() == 1 && alone > 0, "{batches:?} {alone}");
    drop(lsm);
    let mut lsm = open_with(typed(true), true, &mut disk);
    assert_eq!(scan(&mut lsm, &mut disk, TABLE, 0, ROWS), (vec![ROWS as usize], 0));
}

#[test]
fn a_newer_row_in_another_file_is_the_one_given() {
    let mut disk = MemDisk::new();
    let mut lsm = open_with(typed(true), true, &mut disk);
    fill(&mut lsm, &mut disk, TABLE);
    lsm.put(G, ROWS + 1, &key(TABLE, 1_500), ts(20, 0), &row(1_500, 3)).unwrap();
    let (batches, alone) = scan(&mut lsm, &mut disk, TABLE, 0, ROWS);
    assert!(!batches.is_empty() && alone > 0, "{batches:?} {alone}");
    assert_eq!(batches.iter().sum::<usize>() + alone, ROWS as usize);
}

#[test]
fn without_the_piece_or_who_knows_the_table_the_rows_come_one_by_one() {
    let other = TableSpace { table: 16_385, ..TABLE };
    for (pieces, known, table) in
        [(ColumnPieces::NONE, true, TABLE), (typed(true), false, TABLE), (typed(true), true, other)]
    {
        let mut disk = MemDisk::new();
        let mut lsm = open_with(pieces, known, &mut disk);
        fill(&mut lsm, &mut disk, table);
        assert_eq!(lsm.files_with_column_pieces(), 0);
        assert_eq!(scan(&mut lsm, &mut disk, table, 0, ROWS), (vec![], ROWS as usize));
    }
}
