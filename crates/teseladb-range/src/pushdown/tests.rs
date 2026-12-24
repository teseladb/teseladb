use std::convert::Infallible;

use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::Head;
use teseladb_lsm::columns::typed::RowsBuilder;
use teseladb_types::{Decoder, Encoder};

use super::*;

const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };
/// The key, a number, a text, a float and a truth.
const KINDS: [Kind; 5] = [Kind::InKey, Kind::Int4, Kind::Var, Kind::Float8, Kind::Bool];
const ROOM: Room = Room { looked: 1000, bytes: 1 << 20 };

type Stored = (Vec<u8>, Vec<u8>);
type Holds = fn(&i32, &i32) -> bool;

fn stored(i: u32, kinds: &[Kind], cells: &[Cell<'_>]) -> Stored {
    let head = Head { xid: 3, number: u64::from(i) };
    let row = write(head, kinds, cells).expect("a row");
    (TABLE.row(&i.to_be_bytes()), [&u128::from(i).to_be_bytes()[..], &row].concat())
}

/// Row `i`: the number is `i % 10 - 5` or null, the text one of three, the float `i` halves.
fn row(i: u32) -> Stored {
    let number = (i as i32 % 10 - 5).to_le_bytes();
    let float = (f64::from(i) / 2.0).to_le_bytes();
    let number = if i.is_multiple_of(7) { Cell::Null } else { Cell::Fixed(&number) };
    let text = Cell::Var(0, [&b"one"[..], b"two", b"three"][i as usize % 3]);
    let truth = Cell::Fixed(if i.is_multiple_of(2) { &[1] } else { &[0] });
    stored(i, &KINDS, &[Cell::Absent, number, text, Cell::Fixed(&float), truth])
}

fn number_of(i: u32) -> Option<i32> {
    (!i.is_multiple_of(7)).then_some(i as i32 % 10 - 5)
}

fn run(program: &Program, rows: &[Stored], room: Room) -> Page {
    let page = program.run(rows.iter().cloned().map(Ok::<_, Infallible>), room);
    let Ok(page) = page;
    // It goes and comes back in bytes.
    let mut e = Encoder::new();
    program.encode(&mut e);
    page.encode(&mut e);
    let bytes = e.finish();
    let mut d = Decoder::new(&bytes);
    assert_eq!(Program::decode(&mut d).as_ref(), Ok(program));
    assert_eq!(Page::decode(&mut d).as_ref(), Ok(&page));
    page
}

fn compare(column: u16, order: Order, test: Test, value: &[u8]) -> Filter {
    Filter::Compare(column, order, test, Side::Value(value.to_vec()))
}

fn number(test: Test, n: i32) -> Filter {
    compare(1, Order::Signed, test, &n.to_le_bytes())
}

/// The rows of 0 to 99 that a filter takes, by their number.
fn taken(filter: Filter) -> Vec<u32> {
    let rows: Vec<Stored> = (0..100).map(row).collect();
    let program =
        Program { kinds: KINDS.to_vec(), filter: Some(filter), output: Output::Rows(None) };
    let page = run(&program, &rows, ROOM);
    assert_eq!(page.next, None);
    let index = |(key, value, is_in): (Vec<u8>, Vec<u8>, bool)| {
        assert!(is_in);
        let at = rows.iter().position(|(k, v)| *k == key && *v == value).expect("a row as it was");
        at as u32
    };
    page.rows.into_iter().map(index).collect()
}

fn wanted(keep: impl Fn(u32) -> Option<bool>) -> Vec<u32> {
    (0..100).filter(|i| keep(*i) == Some(true)).collect()
}

#[test]
fn a_filter_takes_the_rows_for_which_it_is_true() {
    use Test::{Equal, Greater, GreaterOrEqual, Less, LessOrEqual, NotEqual};
    let tests: [(Test, Holds); 6] = [
        (Less, i32::lt),
        (LessOrEqual, i32::le),
        (Equal, i32::eq),
        (NotEqual, i32::ne),
        (GreaterOrEqual, i32::ge),
        (Greater, i32::gt),
    ];
    for (test, holds) in tests {
        for n in [-5, -1, 0, 3] {
            let of = |i| number_of(i).map(|v| holds(&v, &n));
            assert_eq!(taken(number(test, n)), wanted(of), "{test:?} {n}");
            // The opposite of a null is a null.
            let not = Filter::Not(Box::new(number(test, n)));
            assert_eq!(taken(not), wanted(|i| of(i).map(|t| !t)));
        }
    }
    assert_eq!(taken(Filter::IsNull(1)), wanted(|i| Some(i % 7 == 0)));
    let text = compare(2, Order::Bytes, Equal, b"two");
    assert_eq!(taken(text.clone()), wanted(|i| Some(i % 3 == 1)));
    let float = compare(3, Order::Float, Less, &4.5f64.to_le_bytes());
    assert_eq!(taken(float.clone()), wanted(|i| Some(i < 9)));
    assert_eq!(taken(compare(4, Order::Unsigned, Equal, &[1])), wanted(|i| Some(i % 2 == 0)));
    let both = Filter::All(vec![text.clone(), number(Less, 0)]);
    assert_eq!(taken(both), wanted(|i| Some(i % 3 == 1 && number_of(i).is_some_and(|n| n < 0))));
    let either = Filter::Any(vec![number(Less, 0), text]);
    assert_eq!(taken(either), wanted(|i| Some(i % 3 == 1 || number_of(i).is_some_and(|n| n < 0))));
    assert_eq!(taken(Filter::All(vec![])).len(), 100);
    assert!(taken(Filter::Any(vec![])).is_empty());
    let same = Filter::Compare(1, Order::Signed, Equal, Side::Column(1));
    assert_eq!(taken(same), wanted(|i| number_of(i).map(|_| true)));
}

#[test]
fn floats_compare_as_sql_does() {
    let bytes = |f: f64| f.to_le_bytes();
    let of = |a, b| Order::Float.compare(&bytes(a), &bytes(b));
    assert_eq!(of(0.0, -0.0), Ordering::Equal);
    assert_eq!(of(f64::NAN, -f64::NAN), Ordering::Equal);
    assert_eq!(of(f64::NAN, f64::INFINITY), Ordering::Greater);
    assert_eq!(of(1.0, f64::NAN), Ordering::Less);
    let of = |a: f32, b: f32| Order::Float.compare(&a.to_le_bytes(), &b.to_le_bytes());
    assert_eq!(of(-1.5, 1.25), Ordering::Less);
    assert_eq!(Order::Signed.compare(&(-2i16).to_le_bytes(), &1i16.to_le_bytes()), Ordering::Less);
    let high = u32::MAX.to_le_bytes();
    assert_eq!(Order::Unsigned.compare(&high, &1u32.to_le_bytes()), Ordering::Greater);
}

#[test]
fn what_the_range_does_not_have_is_left_to_whoever_asks() {
    let four = 4i32.to_le_bytes();
    let float = 1.0f64.to_le_bytes();
    // A text kept elsewhere, a row from before the last columns, one that moved and one that is not a row.
    let away =
        [Cell::Absent, Cell::Fixed(&four), Cell::Var(2, b"far"), Cell::Fixed(&float), Cell::Null];
    let away = stored(0, &KINDS, &away);
    let old = stored(1, &KINDS[..2], &[Cell::Absent, Cell::Fixed(&four)]);
    let moved = (TABLE.row(&[2]), [&[0; NAME][..], &[tag::RECORD, 9]].concat());
    let broken = (TABLE.row(&[3]), vec![1, 2, 3]);
    let rows = [away.clone(), old.clone(), moved, broken.clone()];
    let given = |filter| {
        let output = Output::Groups { by: vec![], calls: vec![Call::Rows, Call::Count(4)] };
        let page = run(&Program { kinds: KINDS.to_vec(), filter, output }, &rows, ROOM);
        (page.rows, page.groups)
    };
    let left = |s: &Stored, is_in| (s.0.clone(), s.1.clone(), is_in);
    let two = compare(2, Order::Bytes, Test::Equal, b"two");
    let counts = |rows, some| vec![(vec![], vec![State::Count(rows), State::Count(some)])];
    // Neither text is known.
    let (undecided, groups) = given(Some(two.clone()));
    assert_eq!(undecided, [left(&away, false), left(&old, false), left(&broken, false)]);
    assert_eq!(groups, counts(0, 0));
    // What is known is enough to leave them out, or to take them.
    let (undecided, _) = given(Some(Filter::All(vec![two.clone(), number(Test::Less, 0)])));
    assert_eq!(undecided, [left(&broken, false)]);
    // The filter takes both; the old one has no last column to count.
    let (undecided, groups) = given(Some(Filter::Any(vec![two, number(Test::Equal, 4)])));
    assert_eq!(undecided, [left(&old, true), left(&broken, false)]);
    assert_eq!(groups, counts(1, 0));
}

#[test]
fn some_columns_come_and_the_others_are_nulls() {
    let output = Output::Rows(Some(vec![0, 2]));
    let program = Program { kinds: KINDS.to_vec(), filter: None, output };
    let old = stored(9, &KINDS[..3], &[Cell::Absent, Cell::Fixed(&[1; 4]), Cell::Var(1, b"x")]);
    let page = run(&program, &[row(1), old.clone()], ROOM);
    let mut cells = Vec::new();
    let read = |at: usize| RowView::open(&page.rows[at].1[NAME..]).expect("a row");
    let first = read(0);
    first.cells(&KINDS, &mut cells).unwrap();
    assert_eq!(cells, [Cell::Absent, Cell::Null, Cell::Var(0, b"two"), Cell::Null, Cell::Null]);
    assert_eq!(first.head, Head { xid: 3, number: 1 });
    assert_eq!(page.rows[0].1[..NAME], row(1).1[..NAME]);
    // Its value, wherever it is, comes as it was, and the columns it never had are still not there.
    read(1).cells(&KINDS, &mut cells).unwrap();
    assert_eq!(cells, [Cell::Absent, Cell::Null, Cell::Var(1, b"x"), Cell::Absent, Cell::Absent]);
}

fn totals() -> Program {
    let calls = vec![
        Call::Rows,
        Call::Count(1),
        Call::Sum(1),
        Call::Min(1, Order::Signed),
        Call::Max(3, Order::Float),
    ];
    let filter = Some(compare(4, Order::Unsigned, Test::Equal, &[1]));
    Program { kinds: KINDS.to_vec(), filter, output: Output::Groups { by: vec![2], calls } }
}

fn expected() -> Vec<(GroupKey, Vec<State>)> {
    // In the order of their bytes.
    [(0, &b"one"[..]), (2, b"three"), (1, b"two")]
        .map(|(rest, name)| {
            let mine: Vec<u32> = (0..100).filter(|i| i % 3 == rest && i % 2 == 0).collect();
            let numbers: Vec<i32> = mine.iter().filter_map(|i| number_of(*i)).collect();
            let total: i32 = numbers.iter().sum();
            let least = numbers.iter().min().map(|n| n.to_le_bytes().to_vec());
            let most = mine.iter().max().map(|i| (f64::from(*i) / 2.0).to_le_bytes().to_vec());
            let states = vec![
                State::Count(mine.len() as u64),
                State::Count(numbers.len() as u64),
                State::Sum(total.into(), numbers.len() as u64),
                State::Best(least),
                State::Best(most),
            ];
            (vec![Some(name.to_vec())], states)
        })
        .to_vec()
}

/// The groups of several pages, put together as whoever asks does.
fn together(program: &Program, pages: Vec<Page>) -> Vec<(GroupKey, Vec<State>)> {
    let Output::Groups { calls, .. } = &program.output else { panic!("{program:?}") };
    let mut all = program.start();
    for page in pages {
        assert!(page.rows.is_empty());
        page.groups.into_iter().for_each(|(group, states)| all.merge(calls, group, states));
    }
    all.finish(None).groups
}

#[test]
fn groups_add_up_the_same_in_one_page_or_in_many() {
    let program = totals();
    let rows: Vec<Stored> = (0..100).map(row).collect();
    assert_eq!(run(&program, &rows, ROOM).groups, expected());
    for room in
        [Room { looked: 7, ..ROOM }, Room { bytes: 1, ..ROOM }, Room { looked: 0, bytes: 0 }]
    {
        let (mut pages, mut from) = (Vec::new(), 0);
        loop {
            let page = run(&program, &rows[from..], room);
            let next = page.next.clone();
            pages.push(page);
            let Some(next) = next else { break };
            let at = rows.iter().position(|(key, _)| *key == next).expect("a key to go on from");
            assert!(at > from, "it goes on");
            from = at;
        }
        assert!(pages.len() > 10, "{room:?}");
        assert_eq!(together(&program, pages), expected());
    }
    // Without rows there is a group only when all of them would be one.
    assert!(run(&program, &[], ROOM).groups.is_empty());
}

#[test]
fn a_column_block_adds_up_as_its_rows_do() {
    let program = totals();
    let mut block = RowsBuilder::new(TABLE, 0, KINDS.to_vec());
    assert!((0..60).map(row).all(|(key, value)| block.add(&key, &value)));
    let bytes = block.finish().unwrap();
    let view = RowsView::parse(&bytes).unwrap();
    let mut work = program.start();
    assert!(work.columns(&view));
    (60..100).map(row).for_each(|(key, value)| work.row(&key, &value));
    assert_eq!(work.finish(None).groups, expected());
    // Rows are read one by one, and so are those of a block with something the range does not have.
    let rows = Program { output: Output::Rows(None), ..program.clone() };
    assert!(!rows.start().columns(&view));
    let mut old = RowsBuilder::new(TABLE, 0, KINDS[..2].to_vec());
    let (key, value) = stored(1, &KINDS[..2], &[Cell::Absent, Cell::Null]);
    assert!(old.add(&key, &value));
    let bytes = old.finish().unwrap();
    let mut work = program.start();
    assert!(!work.columns(&RowsView::parse(&bytes).unwrap()));
    assert!(work.finish(None).groups.is_empty());
}

#[test]
fn a_program_that_cannot_be_done_is_not_read() {
    let good = totals();
    assert!(good.check());
    let filter = |f| Program { filter: Some(f), ..good.clone() };
    let output = |output| Program { output, ..good.clone() };
    let groups = |by, calls| output(Output::Groups { by, calls });
    let deep = (0..MAX_DEPTH).fold(Filter::IsNull(1), |f, _| Filter::Not(Box::new(f)));
    let bad = [
        filter(Filter::IsNull(0)),
        filter(Filter::IsNull(5)),
        filter(compare(1, Order::Bytes, Test::Equal, &[0; 4])),
        filter(compare(1, Order::Signed, Test::Equal, &[0; 8])),
        filter(Filter::Compare(1, Order::Signed, Test::Equal, Side::Column(3))),
        filter(deep),
        output(Output::Rows(Some(vec![5]))),
        groups(vec![0], vec![]),
        groups(vec![3], vec![]),
        groups(vec![], vec![Call::Sum(3)]),
        groups(vec![], vec![Call::Min(2, Order::Signed)]),
    ];
    for program in bad {
        assert!(!program.check(), "{program:?}");
        let mut e = Encoder::new();
        program.encode(&mut e);
        assert!(Program::decode(&mut Decoder::new(&e.finish())).is_err());
    }
    // Any byte changed or cut: it does not read, or what it reads can be done.
    let mut e = Encoder::new();
    good.encode(&mut e);
    let bytes = e.finish();
    for at in 0..bytes.len() {
        assert!(Program::decode(&mut Decoder::new(&bytes[..at])).is_err());
        for flip in 1..=255u8 {
            let mut other = bytes.clone();
            other[at] ^= flip;
            if let Ok(program) = Program::decode(&mut Decoder::new(&other)) {
                assert!(program.check());
                run(&program, &[row(1), row(2)], ROOM);
            }
        }
    }
}
