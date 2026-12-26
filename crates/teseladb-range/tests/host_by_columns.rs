//! The scans of rows of SQL that a range gives by columns or worked on (032 FR-008, FR-013): the same rows, and what comes of
//! them, as the scan that gives them one by one, with what transactions are writing and wherever a page ends.

mod txn_node;

use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::{Cell, Head, Kind, write as stored};
use teseladb_lsm::columns::typed::RowKinds;
use teseladb_lsm::{ColumnPieces, KnownRows, LsmConfig};
use teseladb_range::host::{ReadSpec, Reply, RowsScan, TxnOp};
use teseladb_range::push::{Known, Piece, TxnView};
use teseladb_range::pushdown::{Call, Filter, Order, Output, Page, Program, Side, Test};
use teseladb_range::read::ReadConcern;
use teseladb_range::rows::{Expect, LockMode, RowOp, RowReply, RowWrite, Writer};
use txn_node::*;

const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };
const KINDS: [Kind; 4] = [Kind::InKey, Kind::Int8, Kind::Int4, Kind::Var];
const ROWS: u64 = 600;

#[derive(Debug)]
struct Catalog;

impl RowKinds for Catalog {
    fn kinds(&self, table: TableSpace, part: u32) -> Option<Vec<Kind>> {
        (table == TABLE && part == 0).then(|| KINDS.to_vec())
    }
}

fn key(i: u64) -> Vec<u8> {
    TABLE.row(&i.to_be_bytes())
}

fn value(i: u64, form: u8) -> Vec<u8> {
    let (number, small) = ((i * 3).to_le_bytes(), ((i % 5) as i32).to_le_bytes());
    let number = if i.is_multiple_of(7) { Cell::Null } else { Cell::Fixed(&number) };
    let cells = [Cell::Absent, number, Cell::Fixed(&small), Cell::Var(form, b"some text")];
    let row = stored(Head { xid: 3, number: i }, &KINDS, &cells).unwrap();
    [&u128::from(i).to_be_bytes()[..], &row].concat()
}

/// A range with the rows of a table in a file, by columns too, and some written after.
fn node(form: u8) -> Node {
    let pieces = ColumnPieces { rows: true, runs: false, ..ColumnPieces::NONE };
    let cfg = LsmConfig {
        dir: "core-00/lsm".into(),
        block_bytes: 4096,
        column_pieces: pieces,
        row_kinds: Some(KnownRows(Arc::new(Catalog))),
        ..LsmConfig::default()
    };
    let mut n = Node::over(cfg, (b"\x06", b"\x07"));
    for i in 0..ROWS {
        n.write(&key(i), &value(i, form));
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    n
}

fn order(n: &mut Node, order: u32, key: Vec<u8>, value: Vec<u8>) {
    let by = Writer {
        txn: T1,
        order,
        undone: Vec::new(),
        keep: Vec::new(),
        in_memory: false,
        had: Vec::new(),
    };
    let op = put(&value);
    let writes = vec![RowWrite { key, op, expect: Expect::Any, mode: LockMode::Update }];
    let r = n.txn(TxnOp::Rows(Box::new(RowOp::Write { by, writes })));
    assert!(matches!(r, Ok(Reply::Rows(r)) if matches!(*r, RowReply::Written(_))));
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// Reads what goes from a key on, one page.
fn page(
    n: &mut Node,
    view: &TxnView,
    at: Hlc,
    from: &[u8],
    scan: (usize, Option<RowsScan>),
) -> Reply {
    let spec = ReadSpec {
        g: G,
        key: from.to_vec(),
        scan: Some((key(u64::MAX), scan.0)),
        backward: false,
        at: Some(at),
        concern: ReadConcern::Majority,
        view: view.clone(),
        uncertain_to: None,
    };
    let (now, wall) = (n.now, n.wall());
    let id = match scan.1 {
        Some(rows) => n.host.scan_rows(&mut n.core, (spec, rows), now, wall),
        None => n.host.read_with(&mut n.core, spec, now, wall),
    };
    n.answer(id).expect("a page")
}

fn one_by_one(n: &mut Node, view: &TxnView, at: Hlc) -> Rows {
    let Reply::Batch(rows) = page(n, view, at, &key(0), (usize::MAX, None)) else { panic!() };
    rows.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// The keys and the numbers of a column of all the rows, and how many came in blocks.
fn by_columns(
    n: &mut Node,
    view: &TxnView,
    at: Hlc,
    limit: usize,
) -> (Vec<(Vec<u8>, Vec<u8>)>, usize) {
    let (mut from, mut out, mut in_blocks) = (key(0), Vec::new(), 0);
    loop {
        let reply = page(n, view, at, &from, (limit, Some(RowsScan::Columns)));
        let Reply::Pieces(pieces) = reply else { panic!("{reply:?}") };
        let before = out.len();
        for piece in pieces {
            match piece {
                Piece::Row((k, (_, v))) => {
                    from = [k.as_slice(), &[0]].concat();
                    out.push((k, v[..16].to_vec()));
                }
                Piece::Columns(c) => {
                    let (bytes, rows) = c.block().expect("rows of SQL");
                    let sent =
                        teseladb_lsm::Columns::of_block(c.last.clone(), bytes.to_vec(), rows);
                    assert_eq!(sent.as_ref(), Some(&c));
                    let view = c.rows().expect("rows of SQL");
                    in_blocks += view.rows();
                    for row in 0..view.rows() {
                        out.push((view.key(row), view.name(row).expect("a name").to_vec()));
                    }
                    from = [c.last.as_slice(), &[0]].concat();
                }
                Piece::Passed(p) => panic!("{p:?}"),
            }
        }
        if out.len() - before < limit {
            return (out, in_blocks);
        }
    }
}

fn worked(
    n: &mut Node,
    view: &TxnView,
    at: Hlc,
    program: &Program,
    limit: usize,
    bytes: usize,
) -> Page {
    let (mut from, mut whole) = (key(0), Page::default());
    loop {
        let scan = RowsScan::program(Arc::new(program.clone()), bytes);
        let reply = page(n, view, at, &from, (limit, Some(scan)));
        let Reply::Pushed(part) = reply else { panic!("{reply:?}") };
        whole.rows.extend(part.rows);
        let Output::Groups { calls, .. } = &program.output else {
            match part.next {
                Some(next) => from = next,
                None => return whole,
            }
            continue;
        };
        for (group, states) in part.groups {
            match whole.groups.iter_mut().find(|(g, _)| *g == group) {
                Some((_, before)) => {
                    let both = std::mem::take(before).into_iter().zip(states).zip(calls);
                    *before = both.map(|((a, b), c)| c.merge(a, b).unwrap()).collect();
                }
                None => whole.groups.push((group, states)),
            }
        }
        whole.groups.sort_by(|a, b| a.0.cmp(&b.0));
        match part.next {
            Some(next) => from = next,
            None => return whole,
        }
    }
}

fn programs() -> [Program; 3] {
    let less = |n: i64| {
        Filter::Compare(1, Order::Signed, Test::Less, Side::Value(n.to_le_bytes().to_vec()))
    };
    let calls = vec![Call::Rows, Call::Count(1), Call::Sum(1), Call::Max(3, Order::Bytes)];
    let kinds = KINDS.to_vec();
    [
        Program { kinds: kinds.clone(), filter: Some(less(900)), output: Output::Rows(None) },
        Program {
            kinds: kinds.clone(),
            filter: Some(less(1_200)),
            output: Output::Groups { by: vec![2], calls: calls.clone() },
        },
        Program { kinds, filter: None, output: Output::Groups { by: Vec::new(), calls } },
    ]
}

/// Checks both scans against the one that gives the rows one by one.
fn check(n: &mut Node, view: &TxnView, at: Hlc) -> usize {
    let rows = one_by_one(n, view, at);
    let names: Vec<_> = rows.iter().map(|(k, v)| (k.clone(), v[..16].to_vec())).collect();
    let mut in_blocks = 0;
    for limit in [7, 100, usize::MAX] {
        let (found, blocks) = by_columns(n, view, at, limit);
        assert_eq!(found, names, "{limit}");
        in_blocks = blocks;
        for program in programs() {
            let all = rows.iter().map(|r| Ok::<_, ()>(r.clone()));
            let room = teseladb_range::pushdown::Room { looked: usize::MAX, bytes: usize::MAX };
            let right = program.run(all, room).unwrap();
            for bytes in [1, 1 << 20] {
                assert_eq!(worked(n, view, at, &program, limit, bytes), right, "{limit} {bytes}");
            }
        }
    }
    in_blocks
}

#[test]
fn the_blocks_and_the_programs_give_the_rows_there_are() {
    let mut n = node(0);
    let old = n.write(&key(ROWS), &value(ROWS, 0));
    let nobody = TxnView::default();
    let whole = check(&mut n, &nobody, old);
    assert!(whole > ROWS as usize / 2, "{whole}");
    // A row that changed and one that is gone.
    n.write(&key(300), &value(1_050, 0));
    let new = n.delete(&key(301));
    assert!(check(&mut n, &nobody, old) > 0);
    let some = check(&mut n, &nobody, new);
    assert!(some > 0 && some < whole, "{some} of {whole}");
}

#[test]
fn what_transactions_write_is_seen_as_one_by_one() {
    let mut n = node(0);
    order(&mut n, 1, key(60), value(1_060, 0));
    order(&mut n, 2, key(61), value(1_061, 0));
    order(&mut n, 3, key(ROWS + 5), value(5, 0));
    n.host.lsm().borrow_mut().flush();
    let at = n.write(&key(ROWS), &value(ROWS, 0));
    // Its own writes, those before a command and those a savepoint undid.
    let mut own = TxnView { own: Some(T1), ..TxnView::default() };
    assert_eq!(check(&mut n, &own, at), 0);
    own.rows.below = Some(2);
    check(&mut n, &own, at);
    own.rows.below = None;
    own.rows.undone.insert(T1, vec![(2, 3)]);
    let names: Vec<_> = one_by_one(&mut n, &own, at).into_iter().map(|(_, v)| v).collect();
    assert!(names.contains(&value(1_060, 0)) && names.contains(&value(61, 0)));
    check(&mut n, &own, at);
    // Those of another that goes on, and once it committed.
    for known in [Known::Pushed, Known::Aborted, Known::Committed(at)] {
        let view = TxnView { known: [(T1, known)].into(), ..TxnView::default() };
        assert!(check(&mut n, &view, at) > 0);
    }
}

#[test]
fn a_block_whose_values_are_apart_is_read_row_by_row() {
    let mut n = node(2);
    let at = n.write(&key(ROWS), &value(ROWS, 0));
    let nobody = TxnView::default();
    assert!(check(&mut n, &nobody, at) > 0);
    // The greatest of a column whose values are apart is not for the range to say.
    let [_, _, all] = programs();
    assert!(!worked(&mut n, &nobody, at, &all, usize::MAX, 1 << 20).rows.is_empty());
}
