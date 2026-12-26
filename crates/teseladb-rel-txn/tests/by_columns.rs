//! The reads of a transaction that do not bring the rows one by one (032 FR-008, FR-013): they see what the others see, and
//! what they looked at counts when it commits.

mod cluster;

use std::rc::Rc;

use cluster::{KINDS, TABLE, TestCluster};
use teseladb_keys::rel::row::{Cell, Head, write as stored};
use teseladb_range::push::Piece;
use teseladb_range::pushdown::{Call, Filter, Order, Output, Program, Room, Side, State, Test};
use teseladb_range::rows::LockMode;
use teseladb_rel_core::states;
use teseladb_rel_txn::client::{Client, Mark, Put, Waits, Wants, Written};

const WAIT: Waits =
    Waits { block: true, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };
const ROWS: u32 = 400;

fn key(i: u32) -> Vec<u8> {
    TABLE.row(&i.to_be_bytes())
}

fn put(i: u32, n: i32) -> Put {
    let number = n.to_le_bytes();
    let cells = [Cell::Absent, Cell::Fixed(&number), Cell::Var(0, b"a text of some length")];
    let row = stored(Head { xid: 3, number: 0 }, &KINDS, &cells);
    Put { key: key(i), value: row, wants: Wants::Any, mode: LockMode::Update }
}

fn write(t: &mut Client, puts: &[Put]) {
    let written = t.write(puts, &[], WAIT).unwrap();
    assert!(matches!(written, Written::Done(_)), "{written:?}");
}

/// Rows whose number is their key, in files.
fn seeded() -> Rc<TestCluster> {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &(0..ROWS).map(|i| put(i, i as i32)).collect::<Vec<_>>());
    t.commit(None, false).unwrap();
    c.pass(200);
    c.flush();
    c
}

fn now(c: &Rc<TestCluster>) -> Rc<Mark> {
    Mark::now(&**c, true).unwrap()
}

/// The sum of the numbers under some, as the range adds them up, by pages.
fn pushed(t: &mut Client, mark: &Mark, below: i32) -> i128 {
    let side = Side::Value(below.to_le_bytes().to_vec());
    let program = Rc::new(Program {
        kinds: KINDS.to_vec(),
        filter: Some(Filter::Compare(1, Order::Signed, Test::Less, side)),
        output: Output::Groups { by: Vec::new(), calls: vec![Call::Sum(1)] },
    });
    let (mut from, end, mut sum) = (key(0), key(u32::MAX), 0);
    let seen = Some(t.orders.seen());
    loop {
        let room = Room { looked: 150, bytes: 1 << 20 };
        let page = t.pushdown(mark, seen, (&from, &end), (&program, room)).unwrap().unwrap();
        assert!(page.rows.is_empty());
        for (_, states) in page.groups {
            let [State::Sum(n, _)] = states[..] else { panic!("{states:?}") };
            sum += n;
        }
        match page.next {
            Some(next) => from = next,
            None => return sum,
        }
    }
}

/// The same from the rows and the columns the range gives, and how many rows came in blocks.
fn by_columns(t: &mut Client, mark: &Mark, below: i32) -> (i128, usize) {
    let (mut from, end, mut sum, mut in_blocks) = (key(0), key(u32::MAX), 0, 0);
    let seen = Some(t.orders.seen());
    let mut add = |cell: Cell<'_>| {
        let Cell::Fixed(bytes) = cell else { panic!("{cell:?}") };
        let n = i32::from_le_bytes(bytes.try_into().unwrap());
        sum += if n < below { i128::from(n) } else { 0 };
    };
    loop {
        let (pieces, next) = t.scan_columns(mark, seen, (&from, &end), 150).unwrap().unwrap();
        for piece in pieces {
            match piece {
                Piece::Row((_, (_, value))) => {
                    let view = teseladb_keys::rel::row::RowView::open(&value[16..]).unwrap();
                    let mut cells = Vec::new();
                    view.cells(&KINDS, &mut cells).unwrap();
                    add(cells[1]);
                }
                Piece::Columns(columns) => {
                    let view = columns.rows().unwrap();
                    in_blocks += view.rows();
                    let column = view.column(1).unwrap();
                    (0..view.rows()).for_each(|row| add(column.cell(row)));
                }
                Piece::Passed(p) => panic!("{p:?}"),
            }
        }
        match next {
            Some(next) => from = next,
            None => return (sum, in_blocks),
        }
    }
}

const ALL: i128 = (ROWS as i128 - 1) * ROWS as i128 / 2;

fn check(t: &mut Client, mark: &Mark, sum: i128) -> usize {
    assert_eq!(pushed(t, mark, i32::MAX), sum);
    let (found, in_blocks) = by_columns(t, mark, i32::MAX);
    assert_eq!(found, sum);
    in_blocks
}

/// Looking for what the reader wrote goes row by row, and is for the pages where it did.
#[test]
fn a_transaction_that_wrote_in_another_interval_reads_by_columns() {
    let c = seeded();
    let mut t = Client::new(c.seat());
    let elsewhere = Put { key: b"\x01elsewhere".to_vec(), ..put(0, 1) };
    write(&mut t, &[elsewhere]);
    t.orders.advance();
    let blocks = check(&mut t, &now(&c), ALL);
    assert!(blocks > 150, "{blocks} rows came in blocks");
    write(&mut t, &[put(7, 1_007)]);
    t.orders.advance();
    let left = check(&mut t, &now(&c), ALL + 1_000);
    assert!((1..=blocks - 100).contains(&left), "{left} of {blocks} rows came in blocks");
    t.commit(None, false).unwrap();
}

#[test]
fn a_transaction_sees_its_writes_but_not_those_it_undid_nor_those_of_its_command() {
    let c = seeded();
    let mut t = Client::new(c.seat());
    assert!(check(&mut t, &now(&c), ALL) > 0);
    write(&mut t, &[put(7, 1_007)]);
    // The command that writes does not see it.
    check(&mut t, &now(&c), ALL);
    t.orders.advance();
    check(&mut t, &now(&c), ALL + 1_000);
    t.orders.open();
    write(&mut t, &[put(8, 2_008), put(ROWS, 5)]);
    t.orders.advance();
    check(&mut t, &now(&c), ALL + 3_005);
    t.undo().unwrap();
    t.orders.advance();
    let mark = now(&c);
    check(&mut t, &mark, ALL + 1_000);
    t.commit(None, false).unwrap();
}

#[test]
fn what_another_writes_is_seen_once_it_commits_and_only_after() {
    let c = seeded();
    let (mut writer, mut reader) = (Client::new(c.seat()), Client::new(c.seat()));
    write(&mut writer, &[put(200, 1_200), put(ROWS + 1, 5)]);
    c.flush();
    let before = now(&c);
    check(&mut reader, &before, ALL);
    writer.commit(None, false).unwrap();
    check(&mut reader, &before, ALL);
    check(&mut reader, &now(&c), ALL + 1_005);
    c.pass(200);
    c.flush();
    assert!(check(&mut reader, &now(&c), ALL + 1_005) > 0);
}

/// Each reads the rows under a number and adds one. The row the other changes is not among those the filter takes.
#[test]
fn a_row_the_filter_left_out_was_read_too() {
    for by_program in [true, false] {
        let c = seeded();
        let (mut one, mut two) = (Client::new(c.seat()), Client::new(c.seat()));
        let (m1, m2) = (now(&c), now(&c));
        for (t, mark) in [(&mut one, &m1), (&mut two, &m2)] {
            let sum = if by_program { pushed(t, mark, 10) } else { by_columns(t, mark, 10).0 };
            assert_eq!(sum, 45);
        }
        write(&mut one, &[put(300, 1)]);
        write(&mut two, &[put(301, 1)]);
        one.commit(Some(&m1), false).unwrap();
        let e = two.commit(Some(&m2), false).unwrap_err();
        assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
        two.abort().unwrap();
    }
}

#[test]
fn a_write_that_may_be_from_before_moves_the_mark() {
    let c = seeded();
    c.many_clocks();
    let (mut writer, mut reader) = (Client::new(c.seat()), Client::new(c.seat()));
    let mark = now(&c);
    write(&mut writer, &[put(200, 1_200)]);
    writer.commit(None, false).unwrap();
    // It is above the mark but may be from before the read began.
    check(&mut reader, &mark, ALL + 1_000);
}
