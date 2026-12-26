//! The rows of SQL of an interval read outside the core of their range (005 FR-045, 033 FR-016).

mod txn_node;

use std::cell::RefCell;

use teseladb_hlc::Hlc;
use teseladb_lsm::ViewCache;
use teseladb_range::host::{RangeError, Reply, TxnOp, TxnReq};
use teseladb_range::intents::TxnId;
use teseladb_range::push::{Known, TxnView};
use teseladb_range::rows::{Expect, LockMode, RowEnd, RowOp, RowWrite, Writer};
use teseladb_range::view::rows::{Part, Rows};
use teseladb_types::Nanos;
use txn_node::*;

const C: &[u8] = b"\x01c";
const LAST: &[u8] = b"\x02";
/// Longer than a view holds.
const LATE: Nanos = Nanos::from_millis(60_000);

fn rows<'a>(span: (&'a [u8], &'a [u8]), at: Hlc, view: &'a TxnView) -> Rows<'a> {
    Rows { span, at, view, limit: 100, backward: false }
}

fn read(n: &Node, rows: &Rows<'_>) -> Option<Part> {
    n.host.views().rows(G, &mut ViewCache::default(), rows, || n.now)
}

fn part(rows: &[(&[u8], &[u8])], next: Option<&[u8]>) -> Option<Part> {
    let rows = rows.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
    Some((rows, next.map(<[u8]>::to_vec)))
}

fn op(n: &mut Node, op: RowOp) -> Result<Reply, RangeError> {
    n.txn(TxnOp::Rows(Box::new(op)))
}

fn by(txn: TxnId) -> Writer {
    Writer { txn, order: 1, undone: vec![], keep: vec![], in_memory: false, had: vec![] }
}

fn written(n: &mut Node, txn: TxnId, key: &[u8], value: &[u8]) -> Hlc {
    let w = RowWrite {
        key: key.to_vec(),
        op: put(value),
        expect: Expect::Any,
        mode: LockMode::NoKeyUpdate,
    };
    match op(n, RowOp::Write { by: by(txn), writes: vec![w] }) {
        Ok(Reply::Rows(r)) => match *r {
            teseladb_range::rows::RowReply::Written(ts) => ts,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn above(ts: Hlc) -> Hlc {
    Hlc { logical: ts.logical + 1, ..ts }
}

#[test]
fn an_interval_is_read_at_a_mark_of_before_and_a_later_write_goes_above_it() {
    let mut n = Node::new();
    n.write(A, b"a1");
    n.write(B, b"b1");
    let at = n.delete(C);
    let later = n.write(A, b"a2");
    let nobody = TxnView::default();
    let both = part(&[(A, b"a1"), (B, b"b1")], None);
    assert_eq!(read(&n, &rows((A, LAST), at, &nobody)), both);
    assert_eq!(read(&n, &rows((A, B), later, &nobody)), part(&[(A, b"a2")], None));

    // A mark that no write has reached yet: the next one goes above it.
    let ahead = Hlc { physical: n.wall() + 5, logical: 0 };
    assert_eq!(read(&n, &rows((B, C), ahead, &nobody)), part(&[(B, b"b1")], None));
    assert!(n.write(B, b"b2") > ahead);
    assert_eq!(read(&n, &rows((B, C), ahead, &nobody)), part(&[(B, b"b1")], None));
}

#[test]
fn a_part_stops_at_its_rows_and_says_where_to_go_on() {
    let mut n = Node::new();
    n.write(A, b"1");
    n.write(B, b"2");
    let at = n.write(C, b"3");
    let nobody = TxnView::default();
    let two = Rows { limit: 2, ..rows((A, LAST), at, &nobody) };
    let next = [B, &[0]].concat();
    assert_eq!(read(&n, &two), part(&[(A, b"1"), (B, b"2")], Some(&next)));
    assert_eq!(read(&n, &rows((&next, LAST), at, &nobody)), part(&[(C, b"3")], None));
    let back = Rows { backward: true, ..two };
    assert_eq!(read(&n, &back), part(&[(C, b"3"), (B, b"2")], Some(B)));
    let rest = Rows { span: (A, B), ..back };
    assert_eq!(read(&n, &rest), part(&[(A, b"1")], None));
}

/// Many rows are given in parts, so that the shard of the reader runs its other tasks in between.
#[test]
fn a_long_interval_is_read_in_parts() {
    let mut n = Node::new();
    let key = |i: u32| [A, &i.to_be_bytes()].concat();
    let mut at = Hlc::default();
    for i in 0..600 {
        at = n.write(&key(i), b"v");
    }
    let nobody = TxnView::default();
    for backward in [false, true] {
        let (mut from, mut to, mut found, mut parts) = (A.to_vec(), B.to_vec(), Vec::new(), 0);
        loop {
            let ask = Rows { limit: 10_000, backward, ..rows((&from, &to), at, &nobody) };
            let (rows, next) = read(&n, &ask).expect("it is in memory");
            found.extend(rows.into_iter().map(|(key, _)| key));
            parts += 1;
            match (next, backward) {
                (None, _) => break,
                (Some(next), false) => from = next,
                (Some(next), true) => to = next,
            }
        }
        assert!(parts > 1, "one part gave {} rows", found.len());
        let all = (0..600).map(key);
        match backward {
            false => assert!(all.eq(found)),
            true => assert!(all.rev().eq(found)),
        }
    }
}

#[test]
fn a_write_in_flight_sends_to_the_core_who_reads_its_key_and_nobody_else() {
    let mut n = Node::new();
    n.write(A, b"a");
    let at = n.write(B, b"b");
    let nobody = TxnView::default();
    let w =
        RowWrite { key: A.to_vec(), op: put(b"x"), expect: Expect::Any, mode: LockMode::Update };
    let write = TxnOp::Rows(Box::new(RowOp::Write { by: by(T1), writes: vec![w] }));
    let (now, wall) = (n.now, n.wall());
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op: write, wc: MAJORITY }, now, wall);
    assert_eq!(read(&n, &rows((A, B), at, &nobody)), None);
    assert_eq!(read(&n, &rows((A, LAST), at, &nobody)), None);
    assert_eq!(read(&n, &rows((B, C), at, &nobody)), part(&[(B, b"b")], None));
    n.answer(id).expect("written");
    assert_eq!(read(&n, &rows((A, B), at, &nobody)), part(&[(A, b"a")], None));
}

/// The value of a transaction that committed takes the place of its intent below marks that were read already: whoever read
/// meanwhile may have found neither.
#[test]
fn a_read_that_a_release_went_through_does_not_count() {
    let mut n = Node::new();
    n.write(A, b"old");
    n.write(B, b"b");
    let commit = above(written(&mut n, T1, A, b"new"));
    let views = n.host.views();
    let n = RefCell::new(n);
    let nobody = TxnView::default();
    let release = |key: &'static [u8]| {
        move |n: &mut Node| {
            let end = RowEnd::Committed(commit, Vec::new());
            op(n, RowOp::Release { txn: T1, end, keys: vec![key.to_vec()] }).expect("released");
        }
    };
    let read = |span, during: &dyn Fn(&mut Node)| {
        let ask = rows(span, commit, &nobody);
        views.rows(G, &mut ViewCache::default(), &ask, || {
            during(&mut n.borrow_mut());
            n.borrow().now
        })
    };
    assert_eq!(read((A, B), &release(A)), None);
    // One of another key that is let go meanwhile does not matter.
    let other = |n: &mut Node| assert!(n.write(C, b"c") > commit);
    assert_eq!(read((A, B), &other), part(&[(A, b"new")], None));
}

#[test]
fn an_intent_is_read_by_who_knows_its_transaction() {
    let mut n = Node::new();
    let old = n.write(A, b"old");
    let ts = written(&mut n, T1, A, b"new");
    let commit = above(ts);
    let nobody = TxnView::default();
    assert_eq!(read(&n, &rows((A, B), old, &nobody)), part(&[(A, b"old")], None));
    assert_eq!(read(&n, &rows((A, B), commit, &nobody)), None, "somebody has to ask for it");
    let knows = |known| TxnView { known: [(T1, known)].into(), ..TxnView::default() };
    let committed = knows(Known::Committed(commit));
    assert_eq!(read(&n, &rows((A, B), commit, &committed)), part(&[(A, b"new")], None));
    let aborted = knows(Known::Aborted);
    assert_eq!(read(&n, &rows((A, B), commit, &aborted)), part(&[(A, b"old")], None));
    // What it wrote itself may be at any mark, unless it has nothing there.
    let mut own = TxnView { own: Some(T1), ..TxnView::default() };
    assert_eq!(read(&n, &rows((A, B), old, &own)), None);
    own.rows.elsewhere = true;
    assert_eq!(read(&n, &rows((A, B), old, &own)), part(&[(A, b"old")], None));
}

#[test]
fn what_the_view_does_not_hold_goes_to_the_core() {
    let mut n = Node::new();
    let at = n.write(A, b"a");
    let nobody = TxnView::default();
    for span in [(&b"\x00"[..], B), (A, &b"\x04"[..]), (B, A), (A, A)] {
        assert_eq!(read(&n, &rows(span, at, &nobody)), None, "{span:?}");
    }
    let ask = rows((A, B), at, &nobody);
    let late = n.host.views().rows(G, &mut ViewCache::default(), &ask, || n.now + LATE);
    assert_eq!(late, None);
    let other = teseladb_types::GroupId(99);
    assert_eq!(n.host.views().rows(other, &mut ViewCache::default(), &ask, || n.now), None);
}

/// The core lets go of the latch of a write when it applies it, before it publishes the memtable that the write went to.
#[test]
fn a_version_without_the_memtable_of_the_last_writes_does_not_count() {
    let mut n = Node::new();
    let at = n.write(A, b"a");
    let nobody = TxnView::default();
    let ask = rows((A, B), at, &nobody);
    assert_eq!(read(&n, &ask), part(&[(A, b"a")], None));
    n.host.lsm().borrow_mut().flush();
    assert_eq!(read(&n, &ask), None);
    let later = n.write(A, b"a2");
    assert_eq!(read(&n, &rows((A, B), later, &nobody)), part(&[(A, b"a2")], None));
}
