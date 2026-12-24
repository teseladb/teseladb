use teseladb_keys::rel::row::{Head, write};

use super::*;

const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };
const KINDS: [Kind; 5] = [Kind::InKey, Kind::Int4, Kind::Var, Kind::Bool, Kind::Fixed(3)];

fn name(i: usize) -> [u8; NAME] {
    (i as u128).to_be_bytes()
}

fn key(i: usize) -> Vec<u8> {
    let mut key = TABLE.part(0);
    key.extend_from_slice(&(i as u32).to_be_bytes()[..1 + i % 4]);
    key
}

/// The cells of row `i`, whose bytes are in `held`: every third number is null, the texts are of many lengths and one
/// in five is in another form.
fn cells<'a>(i: usize, held: &'a (Vec<u8>, Vec<u8>)) -> [Cell<'a>; 5] {
    let number = if i.is_multiple_of(3) { Cell::Null } else { Cell::Fixed(&held.0[..4]) };
    let form = u8::from(i.is_multiple_of(5));
    let on = if i.is_multiple_of(2) { &[1][..] } else { &[0][..] };
    [Cell::Absent, number, Cell::Var(form, &held.1), Cell::Fixed(on), Cell::Fixed(&held.0[..3])]
}

fn held(i: usize) -> (Vec<u8>, Vec<u8>) {
    ((i as u32).to_le_bytes().to_vec(), vec![b'a' + (i % 26) as u8; i % 40])
}

fn stored(i: usize, kinds: &[Kind], cells: &[Cell<'_>]) -> Vec<u8> {
    let row = write(Head { xid: 9, number: i as u64 }, kinds, cells).expect("a row");
    [&name(i)[..], &row].concat()
}

fn block(rows: Range<usize>) -> Vec<u8> {
    let mut b = RowsBuilder::new(TABLE, 0, KINDS.to_vec());
    for i in rows {
        let held = held(i);
        assert!(b.add(&key(i), &stored(i, &KINDS, &cells(i, &held))));
    }
    b.finish().expect("some rows")
}

/// That row `at` of the view is row `i` of [`block`].
fn is_row(view: &RowsView<'_>, at: usize, i: usize) {
    let held = held(i);
    let read: Vec<Cell<'_>> =
        (0..view.columns()).map(|c| view.column(c).expect("a column").cell(at)).collect();
    assert_eq!(read, cells(i, &held), "row {i}");
    assert_eq!(view.name(at), Some(&name(i)));
    assert_eq!(view.key(at), key(i));
}

#[test]
fn a_block_gives_back_its_rows_with_the_type_of_each_column() {
    let bytes = block(0..100);
    assert!(is_rows(&bytes));
    let view = RowsView::parse(&bytes).expect("a block");
    assert_eq!((view.table, view.part, view.rows(), view.columns()), (TABLE, 0, 100, 5));
    (0..100).for_each(|i| is_row(&view, i, i));
    // The numbers are one after the other, as a vectorized scan reads them.
    let numbers = view.column(1).unwrap();
    let Values::Fixed(buffer) = numbers.values else { panic!("{numbers:?}") };
    assert_eq!((numbers.kind, buffer.len()), (Kind::Int4, 400));
    assert_eq!(buffer[4..8], 1u32.to_le_bytes());
    assert_eq!(view.column(0).unwrap().values, Values::InKey);
    assert_eq!(view.column(3).unwrap().nulls, None, "a column without nulls has no bits of them");
    assert!(view.column(5).is_none());
    // Some of its rows alone, and some of those.
    let part = view.of(10..60).of(5..1000);
    assert_eq!(part.rows(), 45);
    (0..45).for_each(|i| is_row(&part, i, 15 + i));
}

#[test]
fn a_row_written_before_a_column_is_absent_from_it() {
    let old = [Kind::InKey, Kind::Int4];
    let mut b = RowsBuilder::new(TABLE, 0, KINDS.to_vec());
    let four = [7, 0, 0, 0];
    assert!(b.add(&key(0), &stored(0, &old, &[Cell::Absent, Cell::Fixed(&four)])));
    let held = held(1);
    assert!(b.add(&key(1), &stored(1, &KINDS, &cells(1, &held))));
    let bytes = b.finish().unwrap();
    let view = RowsView::parse(&bytes).unwrap();
    assert_eq!(view.column(1).unwrap().cell(0), Cell::Fixed(&four));
    for column in 2..5 {
        assert_eq!(view.column(column).unwrap().cell(0), Cell::Absent);
    }
    is_row(&view, 1, 1);
}

#[test]
fn what_is_not_a_row_of_the_part_does_not_go_in() {
    let fresh = || RowsBuilder::new(TABLE, 0, KINDS.to_vec());
    let held = held(1);
    let good = stored(1, &KINDS, &cells(1, &held));
    assert!(fresh().add(&key(1), &good));
    assert!(!fresh().add(&TABLE.part(1), &good), "another part");
    assert!(!fresh().add(b"x", &good), "another space");
    assert!(!fresh().add(&key(1), &good[..NAME - 1]), "no name");
    assert!(!fresh().add(&key(1), &good[..good.len() - 1]), "cut");
    let moved = [&name(1)[..], &[0x23, 1, 2]].concat();
    assert!(!fresh().add(&key(1), &moved), "a row that moved");
    let mut few = RowsBuilder::new(TABLE, 0, KINDS[..2].to_vec());
    assert!(!few.add(&key(1), &good), "columns nobody told of");
    assert_eq!(fresh().finish(), None, "no rows, no block");
}

#[test]
fn blocks_that_follow_one_another_join_into_the_block_of_all_their_rows() {
    let mut run = RowsRun::new(block(0..30), 30);
    assert!(run.push(&block(30..31)));
    assert!(run.push(&block(31..80)));
    assert_eq!(run.blocks(), 3);
    // Of another table, or with other columns, no.
    let mut other = RowsBuilder::new(TableSpace { table: 1, ..TABLE }, 0, vec![]);
    let row = stored(0, &[], &[]);
    assert!(other.add(&TableSpace { table: 1, ..TABLE }.part(0), &row));
    assert!(!run.push(&other.finish().unwrap()));
    let mut fewer = RowsBuilder::new(TABLE, 0, KINDS[..2].to_vec());
    assert!(fewer.add(&key(0), &stored(0, &KINDS[..2], &[Cell::Absent, Cell::Null])));
    assert!(!run.push(&fewer.finish().unwrap()));
    assert!(!run.push(b"no block"));
    assert_eq!(run.finish(), block(0..80));
    assert_eq!(RowsRun::new(block(3..9), 6).finish(), block(3..9));
    // And it takes no more once it is full.
    let mut full = RowsRun::new(block(0..3), teseladb_keys::columns::RUN_DOCS);
    assert!(!full.push(&block(3..4)));
}

#[test]
fn damaged_blocks_do_not_open() {
    let bytes = block(0..20);
    for end in 0..bytes.len() {
        assert!(RowsView::parse(&bytes[..end]).is_none(), "cut at {end}");
    }
    assert!(RowsView::parse(&[&bytes[..], &[0]].concat()).is_none(), "something left");
    // Any byte changed: it does not open, or it reads without failing.
    for at in 0..bytes.len() {
        for flip in [1, 0x80, 0xFF] {
            let mut bad = bytes.clone();
            bad[at] ^= flip;
            let Some(view) = RowsView::parse(&bad) else { continue };
            for row in 0..view.rows() {
                assert!(view.name(row).is_some());
                assert!(view.key(row).starts_with(&view.table.part(view.part)));
                assert!((0..view.columns()).all(|c| view.column(c).map(|c| c.cell(row)).is_some()));
            }
        }
    }
}
