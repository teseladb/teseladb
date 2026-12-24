//! What the ranges leave out or add up is what comes of looking at every row here.

use std::rc::Rc;

use teseladb_rel_core::pushed::{Call, Filter, Side, State, Test};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::{Direction, ScanSpec};
use teseladb_rel_core::{Datum, HashMap, Oid, Row};

use super::columns_tests::{COLUMNS, row, table};
use crate::testing::Db;

const ID: i16 = 1;
const SMALL: i16 = 2;
const BIG: i16 = 3;
const REAL: i16 = 4;
const DOUBLE: i16 = 5;
const FLAG: i16 = 6;
const LETTER: i16 = 7;
const OBJECT: i16 = 8;
const CALLED: i16 = 9;
const BODY: i16 = 10;
const PARTS: [u32; 2] = [1, 3];

fn compare(column: i16, test: Test, value: impl Into<Datum>) -> Filter {
    Filter::Compare(column, test, Side::Value(value.into()))
}

fn not(filter: Filter) -> Filter {
    Filter::Not(Box::new(filter))
}

fn id(row: &Row) -> i32 {
    row.need(ID).unwrap().as_i32().unwrap()
}

type Holds = fn(i32) -> bool;

/// Conditions, and the same said of the number of the row all its values come from.
fn conditions() -> Vec<(Filter, Holds)> {
    use Test::{Equal, Greater, GreaterOrEqual, Less, LessOrEqual, NotEqual};
    let long = "again ".repeat(1_000);
    vec![
        (compare(SMALL, Less, 41i16), |i| i < 50),
        (compare(BIG, GreaterOrEqual, 100i64 << 33), |i| i % 3 != 0 && i >= 100),
        (not(compare(BIG, GreaterOrEqual, 100i64 << 33)), |i| i % 3 != 0 && i < 100),
        (Filter::IsNull(BIG), |i| i % 3 == 0),
        (compare(DOUBLE, LessOrEqual, 10.0f64), |i| i <= 70),
        (compare(REAL, Greater, 90.0f32), |i| i > 270),
        (compare(FLAG, Equal, true), |i| i % 2 == 0),
        (compare(LETTER, Equal, b'c'), |i| i % 26 == 2),
        (compare(OBJECT, Greater, Oid(4_000_000_200)), |i| i > 200),
        // The range has some of these compressed or apart.
        (compare(BODY, Equal, "text 12"), |i| i % 100 == 12),
        (compare(BODY, NotEqual, "text 12"), |i| i % 100 != 12),
        (compare(BODY, Equal, long.as_str()), |i| i % 100 == 7),
        (Filter::Any(vec![compare(BODY, Equal, long.as_str()), compare(FLAG, Equal, true)]), |i| {
            i % 100 == 7 || i % 2 == 0
        }),
        // The number of the row is in its key in some of the tables.
        (Filter::All(vec![compare(FLAG, Equal, true), compare(ID, Greater, 150)]), |i| {
            i % 2 == 0 && i > 150
        }),
    ]
}

/// The rows of a scan, by their numbers and the values of some columns.
fn filtered(
    db: &mut Db,
    rel: &Rc<Relation>,
    wanted: Option<&[i16]>,
    filter: &Filter,
    part: (u32, u32),
) -> Option<Vec<Row>> {
    let s = &mut db.kit.session;
    let spec = ScanSpec { columns: wanted.map(<[i16]>::to_vec), ..ScanSpec::default() };
    let mut scan = s.store().scan_filtered(s, rel, &spec, filter, part).unwrap()?;
    let mut rows = Vec::new();
    while let Some(row) = scan.next(s, Direction::Forward).unwrap() {
        rows.push(row.row);
    }
    // Back from the end it gives them all again, and forward from the start too.
    let mut back = Vec::new();
    while let Some(row) = scan.next(s, Direction::Backward).unwrap() {
        back.push(row.row);
    }
    back.reverse();
    assert_eq!(format!("{back:?}"), format!("{rows:?}"));
    assert_eq!(scan.next(s, Direction::Forward).unwrap().map(|r| r.row), rows.first().cloned());
    Some(rows)
}

/// The rows of a table that a condition takes, looking at all of them.
fn looked_at(db: &mut Db, t: Oid, wanted: Option<&[i16]>, holds: Holds) -> Vec<String> {
    let rows = db.all(t).into_iter().filter(|r| holds(id(&r.row)));
    let hidden = |mut row: Row| {
        if let Some(wanted) = wanted {
            let values = row.0.iter_mut().zip(1i16..);
            values.filter(|(_, n)| !wanted.contains(n)).for_each(|(v, _)| *v = None);
        }
        format!("{row:?}")
    };
    rows.map(|r| hidden(r.row)).collect()
}

#[test]
fn a_filter_takes_the_same_rows_wherever_it_is_looked_at() {
    for key in [&["id"][..], &["called", "id"], &[]] {
        for block in [1, 40] {
            let (mut db, t) = table(key, block);
            let rel = db.rel(t);
            for (filter, holds) in conditions() {
                for wanted in [None, Some(&[ID, REAL][..]), Some(&[BODY])] {
                    let expected = looked_at(&mut db, t, wanted, holds);
                    assert!(!expected.is_empty(), "{filter:?}");
                    for of in PARTS {
                        db.ranges.kv.worked();
                        let mut found = Vec::new();
                        for at in 0..of {
                            let part = filtered(&mut db, &rel, wanted, &filter, (at, of)).unwrap();
                            found.extend(part.iter().map(|row| format!("{row:?}")));
                        }
                        assert!(db.ranges.kv.worked() > 0, "it was not asked of the ranges");
                        let mut expected = expected.clone();
                        if of > 1 {
                            // The sessions take the slices of the keys in turns.
                            expected.sort();
                            found.sort();
                        }
                        assert_eq!(found, expected, "{key:?} {block} {wanted:?} {filter:?}");
                    }
                }
            }
        }
    }
}

/// What some calls add up, by group, of all the parts of a table.
fn grouped(
    db: &mut Db,
    rel: &Rc<Relation>,
    filter: Option<&Filter>,
    (by, calls): (&[i16], &[Call]),
    of: u32,
) -> Option<HashMap<String, Vec<State>>> {
    let s = &mut db.kit.session;
    let mut out: HashMap<String, Vec<State>> = HashMap::default();
    for at in 0..of {
        let mut scan = s.store().scan_groups(s, rel, filter, by, calls, (at, of)).unwrap()?;
        while let Some((group, states)) = scan.next(s).unwrap() {
            let name = format!("{group:?}");
            let both = match out.remove(&name) {
                None => states,
                Some(old) => {
                    let pairs = calls.iter().zip(old.into_iter().zip(states));
                    pairs.map(|(call, (a, b))| joined(*call, a, b)).collect()
                }
            };
            out.insert(name, both);
        }
    }
    Some(out)
}

fn joined(call: Call, a: State, b: State) -> State {
    match (a, b) {
        (State::Count(a), State::Count(b)) => State::Count(a + b),
        (State::Sum(a, n), State::Sum(b, m)) => State::Sum(a + b, n + m),
        (State::Best(Some(a)), State::Best(Some(b))) => {
            let is_less = number(&a) < number(&b);
            State::Best(Some(if is_less == matches!(call, Call::Min(_)) { a } else { b }))
        }
        (State::Best(a), State::Best(b)) => State::Best(a.or(b)),
        other => panic!("{other:?}"),
    }
}

fn number(value: &Datum) -> f64 {
    match value {
        Datum::Int2(n) => f64::from(*n),
        Datum::Int8(n) => *n as f64,
        Datum::Float8(n) => *n,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_groups_are_those_of_the_rows() {
    let calls = [
        Call::Rows,
        Call::Count(BIG),
        Call::Sum(BIG),
        Call::Sum(SMALL),
        Call::Min(DOUBLE),
        Call::Max(BIG),
    ];
    let long = "again ".repeat(1_000);
    let filters: [Option<(Filter, Holds)>; 3] = [
        None,
        Some((compare(SMALL, Test::Less, 141i16), |i| i < 150)),
        Some((not(compare(BODY, Test::Equal, long.as_str())), |i| i % 100 != 7)),
    ];
    for block in [1, 40] {
        let (mut db, t) = table(&["id"], block);
        let rel = db.rel(t);
        let rows: Vec<Row> = db.all(t).into_iter().map(|r| r.row).collect();
        for filter in &filters {
            for by in [&[][..], &[FLAG], &[LETTER, FLAG], &[BODY], &[BIG]] {
                let mut expected: HashMap<String, Vec<State>> = HashMap::default();
                for row in rows.iter().filter(|r| filter.as_ref().is_none_or(|f| f.1(id(r)))) {
                    let group: Vec<_> = by.iter().map(|c| row.get(*c).cloned()).collect();
                    let sum = |c| match row.get(c) {
                        Some(n) => State::Sum(number(n) as i128, 1),
                        None => State::Sum(0, 0),
                    };
                    let states = vec![
                        State::Count(1),
                        State::Count(i64::from(row.get(BIG).is_some())),
                        sum(BIG),
                        sum(SMALL),
                        State::Best(row.get(DOUBLE).cloned()),
                        State::Best(row.get(BIG).cloned()),
                    ];
                    let name = format!("{group:?}");
                    let states = match expected.remove(&name) {
                        None => states,
                        Some(old) => {
                            let pairs = calls.iter().zip(old.into_iter().zip(states));
                            pairs.map(|(call, (a, b))| joined(*call, a, b)).collect()
                        }
                    };
                    expected.insert(name, states);
                }
                for of in PARTS {
                    let filter = filter.as_ref().map(|f| &f.0);
                    let found = grouped(&mut db, &rel, filter, (by, &calls), of).unwrap();
                    assert_eq!(found, expected, "{block} {by:?} {filter:?} {of}");
                }
            }
        }
    }
}

#[test]
fn there_is_a_group_without_rows_only_when_it_is_of_no_column() {
    let (mut db, t) = table(&["id"], 40);
    let rel = db.rel(t);
    let none = compare(SMALL, Test::Greater, i16::MAX);
    let calls = [Call::Rows, Call::Sum(BIG), Call::Max(BIG)];
    for of in PARTS {
        let all = grouped(&mut db, &rel, Some(&none), (&[], &calls), of).unwrap();
        let empty = vec![State::Count(0), State::Sum(0, 0), State::Best(None)];
        assert_eq!(all.into_values().collect::<Vec<_>>(), [empty]);
        assert!(grouped(&mut db, &rel, Some(&none), (&[FLAG], &calls), of).unwrap().is_empty());
    }
}

#[test]
fn what_the_bytes_do_not_say_is_not_asked() {
    let (mut db, t) = table(&["id"], 40);
    let rel = db.rel(t);
    let flag = compare(FLAG, Test::Equal, true);
    let filters = [
        compare(BODY, Test::Less, "text"),
        compare(CALLED, Test::Equal, "name1"),
        compare(SMALL, Test::Equal, 1i32),
        Filter::Compare(SMALL, Test::Equal, Side::Column(BIG)),
        // All of it is in the key.
        compare(ID, Test::Equal, 1),
        compare(COLUMNS.len() as i16 + 1, Test::Equal, 1),
        Filter::IsNull(0),
        (0..70).fold(flag.clone(), |f, _| not(f)),
    ];
    for filter in &filters {
        assert!(filtered(&mut db, &rel, None, filter, (0, 1)).is_none(), "{filter:?}");
    }
    assert!(filtered(&mut db, &rel, None, &flag, (2, 2)).is_none(), "no such part");
    let asks: [(&[i16], &[Call]); 7] = [
        (&[REAL], &[Call::Rows]),
        (&[CALLED], &[Call::Rows]),
        (&[ID], &[Call::Rows]),
        (&[], &[Call::Sum(DOUBLE)]),
        (&[], &[Call::Max(BODY)]),
        (&[], &[Call::Min(ID)]),
        (&[], &[Call::Count(99)]),
    ];
    for ask in asks {
        assert!(grouped(&mut db, &rel, None, ask, 1).is_none(), "{ask:?}");
    }
    let index = db.index(t, "by_small", &[SMALL], false);
    let s = &mut db.kit.session;
    let spec = ScanSpec { index: Some(index), ..ScanSpec::default() };
    assert!(s.store().scan_filtered(s, &rel, &spec, &flag, (0, 1)).unwrap().is_none());
}

#[test]
fn ranges_that_only_give_rows_leave_the_filter_to_the_scan() {
    let mut db = Db::new(&crate::kv::memory::MemoryKv::new());
    let t = db.table(&COLUMNS, &["id"]);
    db.rows(t, (1..=50).map(row).collect());
    let rel = db.rel(t);
    let flag = compare(FLAG, Test::Equal, true);
    let found = filtered(&mut db, &rel, None, &flag, (0, 1)).unwrap();
    assert_eq!(
        found.iter().map(id).collect::<Vec<_>>(),
        (1..=25).map(|i| 2 * i).collect::<Vec<_>>()
    );
    assert!(grouped(&mut db, &rel, None, (&[], &[Call::Rows]), 1).is_none());
}
