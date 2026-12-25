//! The service of transactions and the ranges as the store sees them, with several sessions over one cluster
//! (033 FR-001 to FR-003, FR-009, FR-010, FR-016).

mod cluster;

use std::cell::RefCell;
use std::rc::Rc;

use cluster::conn::{A, B, Conn, call, read, some, two};
use teseladb_rel_core::functions;
use teseladb_rel_core::services::{Direction, Isolation, RowLock, TxnModes, WaitPolicy};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, Txn, states};
use teseladb_rel_store::kv::{
    Expect, KvSource, KvWrite, LockOutcome, ScanOpts, See, Span, SpanStats, WriteBatch,
};
use teseladb_rel_txn::port::Cluster;

#[test]
fn a_statement_of_read_committed_sees_what_was_committed_before_it() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::ReadCommitted);
    assert_eq!(one.read(A), some("a0"));
    two.begin(Isolation::ReadCommitted);
    two.write(A, "a1");
    assert_eq!((one.read(A), two.read(A)), (some("a0"), some("a1")));
    two.commit().unwrap();
    assert_eq!(one.read(A), some("a1"));
    one.commit().unwrap();
}

#[test]
fn repeatable_read_sees_the_same_until_it_ends() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::RepeatableRead);
    assert_eq!(one.read(A), some("a0"));
    two.begin(Isolation::ReadCommitted);
    two.write(A, "a1");
    two.write(B, "b1");
    two.commit().unwrap();
    assert_eq!((one.read(A), one.read(B)), (some("a0"), some("b0")));
    // What it writes itself it does see, and it knows that the row changed.
    let changed = one.statement(|txns, s, at| {
        let kv = txns.kv(s).unwrap();
        let mut kv = kv.borrow_mut();
        let version = kv.get(A, at).unwrap().unwrap().version;
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(A.to_vec(), Some(b"mine".to_vec()), Expect::Version(version));
        kv.write(batch).unwrap()
    });
    assert!(matches!(changed, KvWrite::Changed { op: 0, own: false, .. }), "{changed:?}");
    one.rollback();
}

#[test]
fn write_skew_is_only_undone_in_serializable() {
    for (isolation, second) in [
        (Isolation::RepeatableRead, None),
        (Isolation::Serializable, Some(states::T_R_SERIALIZATION_FAILURE)),
    ] {
        let (mut one, mut two, _) = two();
        one.begin(isolation);
        two.begin(isolation);
        one.read(A);
        two.read(B);
        one.write(B, "b1");
        two.write(A, "a1");
        one.commit().unwrap();
        let ended = two.commit();
        assert_eq!(ended.err().map(|e| e.code), second);
        two.rollback();
    }
}

/// Who writes several keys hears of the first one that could not be, in the order it gave them: `ON CONFLICT` puts first the
/// index it asks about.
/// The statement that writes says that the transaction can no longer commit; what is not written yet does not count.
#[test]
fn a_statement_says_that_what_was_read_changed() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::Serializable);
    two.begin(Isolation::Serializable);
    assert_eq!((two.read(B), one.read(A)), (some("b0"), some("a0")));
    one.write(B, "b1");
    // It has not committed: whoever commits second fails.
    two.write(A, "a1");
    two.rollback();
    two.begin(Isolation::Serializable);
    two.read(B);
    one.commit().unwrap();
    // One that only reads may go before the other.
    assert_eq!(two.read(B), some("b0"));
    let changed = two.last_words(A, "a2").unwrap_err();
    assert_eq!(changed.code, states::T_R_SERIALIZATION_FAILURE);
    two.rollback();
}

#[test]
fn the_first_write_that_cannot_be_is_told_whatever_the_order_of_the_keys() {
    let (mut one, mut two, _) = two();
    // `A` and `C` are of one range, and `B` of the next.
    const C: &[u8] = b"\x01c";
    one.begin(Isolation::ReadCommitted);
    one.write(C, "c0");
    one.commit().unwrap();
    let refused = |c: &mut Conn, keys: &[&[u8]], wait| {
        c.statement(|t, s, at| {
            let mut batch = WriteBatch { at, wait, ..WriteBatch::default() };
            keys.iter().for_each(|k| batch.add(k.to_vec(), Some("new".into()), Expect::Absent));
            t.kv(s).unwrap().borrow_mut().write(batch).unwrap()
        })
    };
    one.begin(Isolation::ReadCommitted);
    let new: &[u8] = b"\x01z";
    let orders: [(&[&[u8]], usize); 6] = [
        (&[A, C, B], 0),
        (&[C, A, B], 0),
        (&[B, C, A], 0),
        (&[new, C, A], 1),
        (&[b"\x01d", new, B, A], 2),
        (&[new, b"\x01d", C, B, A], 2),
    ];
    for (keys, first) in orders {
        let KvWrite::Exists { op, value } = refused(&mut one, keys, WaitPolicy::Block) else {
            panic!("{keys:?}")
        };
        let there = one.read(keys[first]);
        assert_eq!((op, some(std::str::from_utf8(&value.bytes).unwrap())), (first, there));
        // Nothing of the batch stays.
        assert_eq!((one.read(new), one.read(b"\x01d")), (None, None));
    }
    // One that another transaction holds is also told in its place.
    two.begin(Isolation::ReadCommitted);
    two.write(B, "two");
    let held = refused(&mut one, &[B, A], WaitPolicy::Skip);
    assert_eq!(held, KvWrite::Blocked { op: 0 });
    let there = refused(&mut one, &[A, B], WaitPolicy::Skip);
    assert!(matches!(there, KvWrite::Exists { op: 0, .. }), "{there:?}");
    two.rollback();
    one.commit().unwrap();
}

/// One that only locks changes nothing: it goes before whoever changed what it read, also when its commit leaves its time.
#[test]
fn a_serializable_one_that_only_locks_commits_after_what_it_read_changes() {
    let (mut one, mut two, _) = two();
    one.s().guc.set("track_commit_timestamp", "on");
    one.begin(Isolation::Serializable);
    assert_eq!(one.read(A), some("a0"));
    one.statement(|t, s, at| {
        let kv = t.kv(s).unwrap();
        let got = kv.borrow_mut().lock(&[B.to_vec()], at, RowLock::KeyShare, WaitPolicy::Block);
        assert_eq!(got.unwrap(), [LockOutcome::Locked]);
        // A write that is refused leaves nothing either: the store looks at a row so.
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(B.to_vec(), Some("b1".into()), Expect::Absent);
        assert!(matches!(kv.borrow_mut().write(batch).unwrap(), KvWrite::Exists { .. }));
    });
    two.begin(Isolation::Serializable);
    two.write(A, "a1");
    two.commit().unwrap();
    assert_eq!(one.read(A), some("a0"));
    one.commit().unwrap();
}

#[test]
fn the_depth_of_what_only_reads_is_that_of_the_outermost() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    let modes = TxnModes { read_only: Some(true), ..TxnModes::default() };
    assert_eq!(txns.read_only_depth(one.s()), 0);
    one.begin(Isolation::ReadCommitted);
    txns.sub_begin(one.s()).unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 0);
    txns.sub_begin(one.s()).unwrap();
    txns.set_modes(one.s(), modes).unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 3);
    // The ones inside it only read too.
    txns.sub_begin(one.s()).unwrap();
    assert!(txns.read_only(one.s()));
    assert_eq!(txns.read_only_depth(one.s()), 3);
    txns.sub_commit(one.s()).unwrap();
    txns.sub_commit(one.s()).unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 0);
    txns.sub_abort(one.s()).unwrap();
    txns.set_modes(one.s(), modes).unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 1);
    txns.sub_begin(one.s()).unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 1);
    txns.sub_abort(one.s()).unwrap();
    one.commit().unwrap();
    assert_eq!(txns.read_only_depth(one.s()), 0);
}

#[test]
fn a_subtransaction_undone_takes_its_writes_its_locks_and_its_modes() {
    let (mut one, mut two, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a1");
    txns.sub_begin(one.s()).unwrap();
    let modes = TxnModes { read_only: Some(true), ..TxnModes::default() };
    one.write(A, "a2");
    one.write(B, "b2");
    txns.set_modes(one.s(), modes).unwrap();
    assert_eq!((txns.depth(one.s()), txns.read_only(one.s())), (2, true));
    txns.sub_abort(one.s()).unwrap();
    assert_eq!((txns.depth(one.s()), txns.read_only(one.s())), (1, false));
    assert_eq!((one.read(A), one.read(B)), (some("a1"), some("b0")));
    two.begin(Isolation::ReadCommitted);
    let a = two.try_write(A, "x", WaitPolicy::Error).unwrap();
    assert_eq!(a, KvWrite::Blocked { op: 0 });
    two.write(B, "b3");
    two.commit().unwrap();
    txns.sub_begin(one.s()).unwrap();
    one.write(B, "b4");
    txns.sub_commit(one.s()).unwrap();
    one.commit().unwrap();
    two.begin(Isolation::ReadCommitted);
    assert_eq!((two.read(A), two.read(B)), (some("a1"), some("b4")));
    two.rollback();
}

#[test]
fn an_open_snapshot_goes_on_seeing_what_there_was() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a1");
    let held = txns.statement_snapshot(one.s()).unwrap();
    one.write(A, "a2");
    one.write(A, "a3");
    txns.push_snapshot(one.s(), held);
    let at = txns.at(one.s()).unwrap();
    assert_eq!(read(&txns, one.s(), at, A), some("a1"));
    txns.pop_snapshot(one.s());
    assert_eq!(one.read(A), some("a3"));
    one.rollback();
}

#[test]
fn the_end_is_told_to_whoever_asked() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    let told: Rc<RefCell<Vec<(&str, bool)>>> = Rc::default();
    let note = |name: &'static str| {
        let told = told.clone();
        Box::new(move |_: &mut Session, commit| {
            told.borrow_mut().push((name, commit));
            Ok(())
        })
    };
    one.begin(Isolation::ReadCommitted);
    txns.at_end(one.s(), note("first"));
    txns.sub_begin(one.s()).unwrap();
    txns.at_sub_end(one.s(), note("undone")).unwrap();
    txns.at_end(one.s(), note("second"));
    txns.sub_abort(one.s()).unwrap();
    txns.sub_begin(one.s()).unwrap();
    txns.at_sub_end(one.s(), note("joined")).unwrap();
    txns.sub_commit(one.s()).unwrap();
    one.commit().unwrap();
    one.begin(Isolation::ReadCommitted);
    txns.at_end(one.s(), note("rolled back"));
    one.rollback();
    let expected = [
        ("undone", false),
        ("joined", true),
        ("first", true),
        ("second", true),
        ("rolled back", false),
    ];
    assert_eq!(*told.borrow(), expected);
}

/// Notes in the slot a number for each hook that runs, with whether it commits.
fn numbered(n: usize) -> teseladb_rel_core::services::EndHook {
    Box::new(move |s, commits| {
        s.slot::<Told>().0.push((n, commits));
        Ok(())
    })
}

#[test]
fn what_goes_last_goes_after_what_the_others_leave() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    let last = |s: &mut Session, commits: bool| {
        s.slot::<Told>().0.push((3, commits));
        // It is run too, and before the other one that goes last.
        s.txn().at_end(s, numbered(4));
        Ok(())
    };
    txns.at_last(one.s(), Box::new(last));
    txns.at_last(one.s(), numbered(5));
    let first = |s: &mut Session, commits: bool| {
        s.slot::<Told>().0.push((1, commits));
        s.txn().at_end(s, numbered(2));
        Ok(())
    };
    txns.at_end(one.s(), Box::new(first));
    one.commit().unwrap();
    let all: Vec<_> = (1..=5).map(|n| (n, true)).collect();
    assert_eq!(one.s().slot::<Told>().0, all);
}

#[test]
fn what_goes_last_is_told_that_the_transaction_is_undone() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    txns.at_last(one.s(), numbered(2));
    txns.at_end(one.s(), numbered(1));
    one.rollback();
    assert_eq!(one.s().slot::<Told>().0, [(1, false), (2, false)]);
    // One that fails leaves those after it for when it is undone.
    one.begin(Isolation::ReadCommitted);
    txns.at_last(one.s(), Box::new(|_, _| Err(SqlError::internal("not now"))));
    txns.at_last(one.s(), numbered(3));
    assert_eq!(txns.commit(one.s()).unwrap_err().message, "not now");
    one.rollback();
    assert_eq!(one.s().slot::<Told>().0, [(1, false), (2, false), (3, false)]);
}

/// What the hooks were told: how deep the transaction was, and whether the level joined.
#[derive(Default)]
struct Told(Vec<(usize, bool)>);

/// Asks to be told of the end of the level, and of the one that holds it when it joins.
fn follow(s: &mut Session) {
    let hook = |s: &mut Session, joined: bool| {
        let depth = s.txn().depth(s);
        s.slot::<Told>().0.push((depth, joined));
        if joined && depth > 0 {
            follow(s);
        }
        Ok(())
    };
    s.txn().at_sub_end(s, Box::new(hook)).unwrap();
}

#[test]
fn who_follows_a_level_that_joined_is_told_that_the_outer_one_is_undone() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    txns.sub_begin(one.s()).unwrap();
    txns.sub_begin(one.s()).unwrap();
    follow(one.s());
    txns.sub_commit(one.s()).unwrap();
    assert_eq!(one.s().slot::<Told>().0, [(2, true)]);
    txns.sub_abort(one.s()).unwrap();
    assert_eq!(one.s().slot::<Told>().0, [(2, true), (1, false)]);
    one.commit().unwrap();
    assert_eq!(one.s().slot::<Told>().0.len(), 2);
}

#[test]
fn who_follows_a_level_is_told_once_of_the_commit() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    txns.sub_begin(one.s()).unwrap();
    follow(one.s());
    txns.sub_commit(one.s()).unwrap();
    one.commit().unwrap();
    assert_eq!(one.s().slot::<Told>().0, [(1, true), (1, true)]);
}

#[test]
fn who_follows_a_level_is_told_that_the_commit_failed() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    follow(one.s());
    let fails = |_: &mut Session, stays: bool| {
        if stays { Err(SqlError::internal("not now")) } else { Ok(()) }
    };
    txns.at_end(one.s(), Box::new(fails));
    follow(one.s());
    assert_eq!(txns.commit(one.s()).unwrap_err().message, "not now");
    assert_eq!(one.s().slot::<Told>().0, [(1, true)]);
    one.rollback();
    // The one told of the commit, and the one it had not got to.
    assert_eq!(one.s().slot::<Told>().0, [(1, true), (0, false), (0, false)]);
}

/// What is only of the session follows what was decided, and not what was asked for.
#[test]
fn what_comes_after_the_end_knows_how_it_was() {
    let after = |c: &mut Conn| {
        let hook = |s: &mut Session, committed: bool| {
            let depth = s.txn().depth(s);
            s.slot::<Told>().0.push((depth, committed));
            Err(SqlError::internal("too late"))
        };
        c.txns.clone().after_end(c.s(), Box::new(hook));
    };
    let (mut one, mut two, _) = two();
    one.begin(Isolation::ReadCommitted);
    after(&mut one);
    one.commit().unwrap();
    assert_eq!(one.s().slot::<Told>().0, [(0, true)]);
    one.begin(Isolation::ReadCommitted);
    after(&mut one);
    one.rollback();
    assert_eq!(one.s().slot::<Told>().0, [(0, true), (0, false)]);
    // The commit is asked for and does not come.
    for c in [&mut one, &mut two] {
        c.begin(Isolation::Serializable);
        c.read(A);
        c.read(B);
    }
    after(&mut one);
    one.write(A, "one");
    two.write(B, "two");
    two.commit().unwrap();
    assert_eq!(one.commit().unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
    assert_eq!(one.s().slot::<Told>().0.len(), 2);
    one.rollback();
    assert_eq!(one.s().slot::<Told>().0[2..], [(0, false)]);
}

/// The place of a write that is not of the ranges: the commands after it see it, and those before do not.
#[test]
fn a_write_of_the_session_has_a_place_among_those_of_the_ranges() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    let place =
        |c: &mut Conn| c.statement(|t, s, at| t.kv(s).unwrap().borrow_mut().place(at)).unwrap();
    let first = place(&mut one);
    assert_eq!(first.txn, txns.xid(one.s()).unwrap());
    let sees = one.statement(|_, _, at| at.order);
    assert!(first.order < sees, "{first:?} {sees}");
    let kept = txns.statement_snapshot(one.s()).unwrap();
    txns.sub_begin(one.s()).unwrap();
    one.write(A, "x");
    let second = place(&mut one);
    assert!(second.order > first.order + 1, "{second:?}");
    let keep = second.keep.unwrap();
    // The snapshot open and the savepoint read below the write between the two.
    assert!(keep.contains(&sees) && keep.iter().all(|o| *o <= second.order), "{keep:?}");
    drop(kept);
    txns.sub_abort(one.s()).unwrap();
    one.commit().unwrap();
}

/// The workers of a parallel query see what the one that starts them does, and leave nothing.
#[test]
fn who_reads_for_a_transaction_sees_what_it_does() {
    let (mut one, mut two, cluster) = two();
    let mut worker = Conn::new(&cluster);
    let table = Oid(30_000);
    let (txns, readers) = (one.txns.clone(), worker.txns.clone());
    one.begin(Isolation::ReadCommitted);
    txns.lock_table(one.s(), table, 8, WaitPolicy::Block).unwrap();
    one.write(A, "mine");
    txns.sub_begin(one.s()).unwrap();
    one.write(B, "undone");
    txns.sub_abort(one.s()).unwrap();
    let shared = one.statement(|t, s, _| {
        let shared = t.share(s).unwrap().unwrap();
        // The command in course does not see what it writes itself, and neither do those that read for it.
        let mut batch = WriteBatch { at: t.at(s).unwrap(), ..WriteBatch::default() };
        batch.put(B.to_vec(), "later".into());
        t.kv(s).unwrap().borrow_mut().write(batch).unwrap();
        shared
    });
    two.begin(Isolation::ReadCommitted);
    assert_eq!((two.read(A), two.read(B)), (some("a0"), some("b0")));
    two.commit().unwrap();
    readers.join(worker.s(), &shared).unwrap();
    let at = readers.at(worker.s()).unwrap();
    let seen = |c: &mut Conn, key| read(&readers, c.s(), at, key);
    assert_eq!((seen(&mut worker, A), seen(&mut worker, B)), (some("mine"), some("b0")));
    assert!(readers.read_only(worker.s()));
    // The table of who started it does not stop it.
    assert!(readers.lock_table(worker.s(), table, 1, WaitPolicy::Error).unwrap());
    let e = readers.xid(worker.s()).unwrap_err();
    assert_eq!(e.message, "cannot assign transaction IDs during a parallel operation");
    assert_eq!(e.code, states::INVALID_TRANSACTION_STATE);
    worker.commit().unwrap();
    // Its end changes nothing for the other one.
    assert_eq!((one.read(A), one.read(B)), (some("mine"), some("later")));
    one.commit().unwrap();
    worker.begin(Isolation::ReadCommitted);
    assert_eq!(worker.read(A), some("mine"));
    worker.commit().unwrap();
}

/// With several clocks the mark has to be above every commit that was answered, because nobody else can move it.
#[test]
fn a_mark_is_only_shared_when_nothing_from_before_can_be_missing() {
    let (mut one, mut two, cluster) = two();
    let mut worker = Conn::new(&cluster);
    cluster.many_clocks();
    let share = |c: &mut Conn| c.statement(|t, s, _| t.share(s).unwrap());
    one.begin(Isolation::RepeatableRead);
    let kept = one.txns.clone().statement_snapshot(one.s()).unwrap();
    two.begin(Isolation::ReadCommitted);
    two.write(A, "a1");
    two.commit().unwrap();
    // The mark of a transaction is above them all and stays there.
    let shared = share(&mut one).unwrap();
    let readers = worker.txns.clone();
    readers.join(worker.s(), &shared).unwrap();
    assert_eq!((worker.read(A), one.read(A)), (some("a0"), some("a0")));
    worker.rollback();
    drop(kept);
    one.commit().unwrap();
    // A node does not say its clock, and what was read changed: the mark cannot go up.
    cluster.lose_a_node();
    one.begin(Isolation::RepeatableRead);
    let first = one.txns.clone().statement_snapshot(one.s()).unwrap();
    assert_eq!(one.read(A), some("a1"));
    two.begin(Isolation::ReadCommitted);
    two.write(A, "a2");
    two.commit().unwrap();
    assert_eq!(share(&mut one), None);
    let again = one.statement(|t, s, at| t.kv(s).unwrap().borrow_mut().get(A, at));
    assert_eq!(again.unwrap_err().code, states::T_R_SERIALIZATION_FAILURE);
    drop(first);
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    assert_eq!(share(&mut one), None);
    one.commit().unwrap();
    // And what a SERIALIZABLE one reads has to be known to it.
    one.begin(Isolation::Serializable);
    assert_eq!(share(&mut one), None);
    one.commit().unwrap();
}

#[test]
fn a_level_whose_end_fails_is_still_there_to_be_undone() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "outer");
    txns.sub_begin(one.s()).unwrap();
    one.write(A, "inner");
    let fails = |s: &mut Session, joined: bool| {
        // It can open levels of its own.
        s.txn().sub_begin(s)?;
        s.txn().sub_abort(s)?;
        if joined { Err(SqlError::internal("not now")) } else { Ok(()) }
    };
    txns.at_sub_end(one.s(), Box::new(fails)).unwrap();
    follow(one.s());
    assert_eq!(txns.sub_commit(one.s()).unwrap_err().message, "not now");
    assert_eq!(txns.depth(one.s()), 2);
    txns.sub_abort(one.s()).unwrap();
    // The one that had not been told of the commit is told how it ended.
    assert_eq!(one.s().slot::<Told>().0, [(1, false)]);
    assert_eq!(one.read(A), some("outer"));
    one.commit().unwrap();
}

#[test]
fn the_active_snapshot_can_be_brought_up_to_the_last_command() {
    let (mut one, mut other, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    let first = txns.statement_snapshot(one.s()).unwrap();
    txns.push_snapshot(one.s(), first.clone());
    one.write(A, "mine");
    other.begin(Isolation::ReadCommitted);
    other.write(B, "theirs");
    other.commit().unwrap();
    let see = |c: &mut Conn, key: &[u8]| {
        let at = txns.at(c.s()).unwrap();
        read(&txns, c.s(), at, key)
    };
    assert_eq!(see(&mut one, A), some("a0"));
    txns.update_active_snapshot(one.s()).unwrap();
    assert_eq!((see(&mut one, A), see(&mut one, B)), (some("mine"), some("b0")));
    // Whoever kept it reads as before.
    txns.push_snapshot(one.s(), first);
    assert_eq!(see(&mut one, A), some("a0"));
    txns.pop_snapshot(one.s());
    txns.pop_snapshot(one.s());
    assert!(txns.update_active_snapshot(one.s()).is_err());
    one.rollback();
}

#[test]
fn the_store_reads_writes_locks_and_waits() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::ReadCommitted);
    let xid = one.statement(|txns, s, at| {
        let kv = txns.kv(s).unwrap();
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(A.to_vec(), Some(b"x".to_vec()), Expect::Absent);
        let exists = kv.borrow_mut().write(batch).unwrap();
        assert!(matches!(exists, KvWrite::Exists { op: 0, .. }), "{exists:?}");
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.put(b"\x01b".to_vec(), b"new".to_vec());
        batch.delete(B.to_vec());
        kv.borrow_mut().write(batch).unwrap();
        // The command does not see it, and the last state does.
        assert!(kv.borrow_mut().get(b"\x01b", at).unwrap().is_none());
        assert!(kv.borrow_mut().get(b"\x01b", at.seeing(See::Latest)).unwrap().is_some());
        let locked = kv.borrow_mut().lock(&[A.to_vec()], at, RowLock::Share, WaitPolicy::Error);
        assert_eq!(locked.unwrap(), [LockOutcome::Locked]);
        txns.xid(s).unwrap()
    });
    let keys = |c: &mut Conn, see: See, direction: Direction| {
        c.statement(|txns, s, at| {
            let span = Span { start: b"\x01".to_vec(), end: b"\x02".to_vec() };
            let kv = txns.kv(s).unwrap();
            let mut scan = kv
                .borrow_mut()
                .scan(span, at.seeing(see), ScanOpts { direction, limit: 1 })
                .unwrap();
            let mut keys = Vec::new();
            while let Some((key, value)) = scan.next().unwrap() {
                keys.push((key[1] as char, value.pending));
            }
            keys
        })
    };
    two.begin(Isolation::ReadCommitted);
    for see in [See::Snapshot, See::Latest] {
        assert_eq!(keys(&mut one, see, Direction::Forward), [('a', None), ('b', None)]);
        assert_eq!(keys(&mut one, see, Direction::Backward), [('b', None), ('a', None)]);
        assert_eq!(keys(&mut two, see, Direction::Backward), [('x', None), ('a', None)]);
    }
    let dirty = keys(&mut two, See::Dirty, Direction::Forward);
    assert_eq!(dirty, [('a', None), ('b', Some(xid)), ('x', Some(xid))]);
    two.statement(|txns, s, at| {
        let kv = txns.kv(s).unwrap();
        let mut kv = kv.borrow_mut();
        let share = kv.lock(&[A.to_vec()], at, RowLock::KeyShare, WaitPolicy::Error).unwrap();
        let update = kv.lock(&[A.to_vec()], at, RowLock::Update, WaitPolicy::Skip).unwrap();
        assert_eq!((share, update), (vec![LockOutcome::Locked], vec![LockOutcome::Blocked]));
        assert!(!kv.wait_for(at, xid, WaitPolicy::Error).unwrap());
        // Numbers are never given twice, also if the transaction is undone.
        assert_eq!((kv.reserve(b"\x01n", 5).unwrap(), kv.reserve(b"\x01n", 1).unwrap()), (0, 5));
    });
    one.commit().unwrap();
    two.statement(|txns, s, at| {
        let kv = txns.kv(s).unwrap();
        assert!(kv.borrow_mut().wait_for(at, xid, WaitPolicy::Block).unwrap());
    });
    two.rollback();
    two.begin(Isolation::ReadCommitted);
    two.statement(|txns, s, at| {
        let kv = txns.kv(s).unwrap();
        assert_eq!(kv.borrow_mut().reserve(b"\x01n", 1).unwrap(), 6);
        let span = Span { start: A.to_vec(), end: b"\x01b".to_vec() };
        kv.borrow_mut().clear(span).unwrap();
        assert!(kv.borrow_mut().get(A, at.seeing(See::Latest)).unwrap().is_none());
    });
    two.rollback();
}

/// `xid.sql`: what came of each transaction.
#[test]
fn the_status_of_a_transaction_is_that_of_its_end() {
    let (mut one, _, _) = two();
    let status = |c: &mut Conn, xid: i64| {
        let found = call(c, functions::F_PG_XACT_STATUS, &[Datum::Int8(xid)])?;
        found.map(|d| d.as_str().map(str::to_string)).transpose()
    };
    let xid = |c: &mut Conn| {
        call(c, functions::F_PG_CURRENT_XACT_ID, &[]).unwrap().unwrap().as_i64().unwrap()
    };
    one.begin(Isolation::ReadCommitted);
    let assigned = call(&mut one, functions::F_PG_CURRENT_XACT_ID_IF_ASSIGNED, &[]).unwrap();
    assert!(assigned.is_none());
    let committed = xid(&mut one);
    let assigned = call(&mut one, functions::F_PG_CURRENT_XACT_ID_IF_ASSIGNED, &[]).unwrap();
    assert_eq!(assigned.unwrap().as_i64().unwrap(), committed);
    one.commit().unwrap();
    one.begin(Isolation::ReadCommitted);
    let rolled_back = xid(&mut one);
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    let running = xid(&mut one);
    let snapshot = call(&mut one, functions::F_PG_CURRENT_SNAPSHOT, &[]).unwrap().unwrap();
    let seen = |c: &mut Conn, xid: i64| {
        let args = [Datum::Int8(xid), snapshot.clone()];
        call(c, functions::F_PG_VISIBLE_IN_SNAPSHOT, &args).unwrap().unwrap().as_bool().unwrap()
    };
    assert_eq!([committed, running].map(|x| seen(&mut one, x)), [true, false]);
    let told = [committed, rolled_back, running, 0, 1, 2].map(|x| status(&mut one, x).unwrap());
    let expected = [some("committed"), some("aborted"), some("in progress"), None];
    assert_eq!(told[..4], expected);
    assert_eq!(told[4..], [some("committed"), some("committed")]);
    let e = status(&mut one, running + 10_000).unwrap_err();
    assert_eq!(e.code, states::INVALID_PARAMETER_VALUE);
    assert_eq!(e.message, format!("transaction ID {} is in the future", running + 10_000));
    one.rollback();
}

#[test]
fn a_snapshot_left_for_others_is_read_by_them() {
    let (mut one, mut two, _) = two();
    let (first, second) = (one.txns.clone(), two.txns.clone());
    one.begin(Isolation::RepeatableRead);
    let name = call(&mut one, functions::F_PG_EXPORT_SNAPSHOT, &[]).unwrap().unwrap();
    let name = name.as_str().unwrap().to_string();
    two.begin(Isolation::ReadCommitted);
    two.write(A, "a1");
    two.commit().unwrap();
    let import = |c: &mut Conn, isolation, name: &str| {
        c.begin(isolation);
        let done = second.import_snapshot(c.s(), name);
        let error = done.err().map(|e| (e.code, e.message));
        if error.is_some() {
            c.rollback();
        }
        error
    };
    let refused = |code, message: &str| Some((code, message.to_string()));
    assert_eq!(
        import(&mut two, Isolation::ReadCommitted, &name),
        refused(
            states::FEATURE_NOT_SUPPORTED,
            "a snapshot-importing transaction must have isolation level SERIALIZABLE or REPEATABLE READ"
        )
    );
    assert_eq!(
        import(&mut two, Isolation::Serializable, &name),
        refused(
            states::FEATURE_NOT_SUPPORTED,
            "a serializable transaction cannot import a snapshot from a non-serializable transaction"
        )
    );
    // `transactions.sql`.
    assert_eq!(
        import(&mut two, Isolation::RepeatableRead, "Incorrect Identifier"),
        refused(
            states::INVALID_PARAMETER_VALUE,
            "invalid snapshot identifier: \"Incorrect Identifier\""
        )
    );
    assert_eq!(
        import(&mut two, Isolation::RepeatableRead, "FFF-FFF-F"),
        refused(states::UNDEFINED_OBJECT, "snapshot \"FFF-FFF-F\" does not exist")
    );
    assert_eq!(import(&mut two, Isolation::RepeatableRead, &name), None);
    assert_eq!((one.read(A), two.read(A)), (some("a0"), some("a0")));
    let late = second.import_snapshot(two.s(), &name).unwrap_err();
    assert_eq!(late.message, "SET TRANSACTION SNAPSHOT must be called before any query");
    two.rollback();
    first.sub_begin(one.s()).unwrap();
    let e = call(&mut one, functions::F_PG_EXPORT_SNAPSHOT, &[]).unwrap_err();
    assert_eq!(e.message, "cannot export a snapshot from a subtransaction");
    one.rollback();
    assert!(import(&mut two, Isolation::RepeatableRead, &name).is_some());
}

/// `synchronous_commit = off`: the answer does not wait for a majority, and what it wrote is only released once one has it.
#[test]
fn a_commit_that_does_not_wait_is_seen_and_releases_what_it_has_later() {
    let (mut one, mut two, cluster) = two();
    one.s().guc.set("synchronous_commit", "off");
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a1");
    one.write(B, "b1");
    one.commit().unwrap();
    two.begin(Isolation::ReadCommitted);
    assert_eq!((two.read(A), two.read(B)), (some("a1"), some("b1")));
    // Who writes finds what is left by a transaction that ended.
    two.write(A, "a2");
    two.commit().unwrap();
    cluster.pass(100);
    one.begin(Isolation::ReadCommitted);
    assert_eq!((one.read(A), one.read(B)), (some("a2"), some("b1")));
    one.commit().unwrap();
}

#[test]
fn a_sample_reads_some_blocks_of_each_range() {
    let (mut one, _, cluster) = two();
    let key = |n: u32| [if n < 2_000 { b"\x01b" } else { b"\x01y" }, &n.to_be_bytes()[..]].concat();
    one.begin(Isolation::ReadCommitted);
    for from in (0..4_000).step_by(500) {
        one.statement(|t, s, at| {
            let mut batch = WriteBatch { at, ..WriteBatch::default() };
            (from..from + 500).for_each(|n| batch.put(key(n), vec![7; 200]));
            t.kv(s).unwrap().borrow_mut().write(batch).unwrap();
        });
    }
    one.commit().unwrap();
    cluster.pass(100);
    cluster.flush();
    let parts = cluster.pieces((b"\x01b", b"\x02")).unwrap();
    assert!(parts.len() == 2 && parts.iter().all(|p| p.pieces > 10), "{parts:?}");
    let mut sample = |start: &[u8], most, seed| {
        let span = Span { start: start.to_vec(), end: b"\x02".to_vec() };
        one.begin(Isolation::ReadCommitted);
        let kv = |t: &teseladb_rel_txn::service::Txns, s: &mut Session, at| {
            t.kv(s).unwrap().borrow_mut().sample(span, at, (most, seed)).unwrap()
        };
        let sample = one.statement(kv);
        one.commit().unwrap();
        sample
    };
    let all = sample(b"\x01b", 10_000, 1);
    // The value `b0` is among them.
    assert_eq!((all.keys.len(), all.total), (4_001, 4_001.0));
    let mut total = 0.0;
    for seed in 0..40u64 {
        let some = sample(b"\x01b", 10, seed << 32 | seed);
        assert_eq!(some.keys.len(), 10);
        assert!(some.keys.is_sorted_by(|a, b| a.0 < b.0));
        total += some.total / 40.0;
    }
    assert!((3_200.0..4_800.0).contains(&total), "{total}");
    let (a, b) = (sample(b"\x01b", 10, 5 << 32), sample(b"\x01b", 10, 5 << 32));
    assert_eq!((a.keys, a.total), (b.keys, b.total));
}

#[test]
fn a_span_holds_what_was_committed_in_it() {
    let (mut one, _, _) = two();
    let txns = one.txns.clone();
    let stats = |c: &mut Conn, start: &[u8], end: &[u8]| {
        let kv = txns.kv(c.s()).unwrap();
        let stats = kv.borrow_mut().stats(&Span { start: start.to_vec(), end: end.to_vec() });
        stats.unwrap()
    };
    one.begin(Isolation::ReadCommitted);
    let before = stats(&mut one, A, b"\x01m");
    assert_eq!((before.keys, before.leaders.len()), (1, 1));
    assert!(before.bytes > 0, "{before:?}");
    assert_eq!(
        stats(&mut one, b"\x01b", b"\x01c"),
        SpanStats { leaders: vec![1], here: 1, keys: 0, bytes: 0 }
    );
    one.write(b"\x01b", &"b".repeat(1_000));
    one.commit().unwrap();
    one.begin(Isolation::ReadCommitted);
    let after = stats(&mut one, A, b"\x01z");
    assert_eq!((after.keys, after.leaders.len()), (3, 2));
    assert!(after.bytes >= before.bytes + 1_000, "{after:?}");
    one.rollback();
}
