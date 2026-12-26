//! The prepared transactions, with the cases of `prepared_xacts.sql` (033 FR-011).

mod cluster;

use std::cell::Cell;
use std::rc::Rc;

use cluster::TestCluster;
use cluster::conn::{A, B, Conn, Ended, Meanwhile, NOBODY, call, set, some, two};
use teseladb_rel_core::functions::*;
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlState, Txn, states};
use teseladb_rel_txn::locks::node::NodeAsk;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::prepared;

const SERIALIZABLE: Isolation = Isolation::Serializable;
const COMMITTED: Isolation = Isolation::ReadCommitted;
const TABLE: Oid = Oid(30_000);
const ROW_EXCLUSIVE: i32 = 3;
const ACCESS_EXCLUSIVE: i32 = 8;

/// Two sessions of a cluster that takes prepared transactions.
fn both() -> (Conn, Conn, Rc<TestCluster>) {
    let (mut one, mut two, cluster) = two();
    for c in [&mut one, &mut two] {
        c.s().guc.set("max_prepared_transactions", "3");
    }
    (one, two, cluster)
}

fn prepare(c: &mut Conn, name: &str) -> Result<(), SqlError> {
    let txns = c.txns.clone();
    let result = txns.prepare(c.s(), name);
    if result.is_err() {
        c.rollback();
    }
    result
}

/// `COMMIT PREPARED` or `ROLLBACK PREPARED`, in a transaction of its own.
fn finish(c: &mut Conn, name: &str, commit: bool) -> Result<(), SqlError> {
    c.begin(COMMITTED);
    let txns = c.txns.clone();
    let result = txns.finish_prepared(c.s(), name, commit);
    c.rollback();
    result
}

fn told<T: std::fmt::Debug>(result: Result<T, SqlError>) -> (SqlState, String) {
    let e = result.unwrap_err();
    (e.code, e.message)
}

fn seen(c: &mut Conn, key: &[u8]) -> Option<String> {
    c.begin(COMMITTED);
    let value = c.read(key);
    c.commit().unwrap();
    value
}

fn names(cluster: &Rc<TestCluster>) -> Vec<String> {
    let cluster: Rc<dyn Cluster> = cluster.clone();
    prepared::list(&cluster).unwrap().into_iter().map(|(_, p)| p.gid).collect()
}

fn lock(c: &mut Conn, mode: i32, wait: WaitPolicy) -> bool {
    let txns = c.txns.clone();
    txns.lock_table(c.s(), TABLE, mode, wait).unwrap()
}

#[test]
fn it_is_not_seen_until_someone_commits_it() {
    let (mut one, mut two, cluster) = both();
    one.begin(SERIALIZABLE);
    one.write(A, "aaa");
    prepare(&mut one, "regress_foo1").unwrap();
    assert_eq!((seen(&mut one, A), seen(&mut two, A)), (some("a0"), some("a0")));
    // Its session goes, and nobody undoes it for being silent.
    let txns = one.txns.clone();
    txns.close(one.s()).unwrap();
    cluster.pass(20_000);
    assert_eq!(names(&cluster), ["regress_foo1"]);
    finish(&mut two, "regress_foo1", true).unwrap();
    assert_eq!(seen(&mut two, A), some("aaa"));
    assert!(names(&cluster).is_empty());
    let gone = "prepared transaction with identifier \"regress_foo1\" does not exist".to_string();
    for commit in [true, false] {
        let again = finish(&mut two, "regress_foo1", commit);
        assert_eq!(told(again), (states::UNDEFINED_OBJECT, gone.clone()));
    }
    // Its name is free, and nothing stops who writes the same row.
    two.begin(COMMITTED);
    two.write(A, "bbb");
    prepare(&mut two, "regress_foo1").unwrap();
    finish(&mut two, "regress_foo1", false).unwrap();
    assert_eq!(seen(&mut two, A), some("aaa"));
}

#[test]
fn what_its_savepoints_undid_is_not_committed() {
    let (mut one, _, _) = both();
    let txns = one.txns.clone();
    one.begin(SERIALIZABLE);
    one.write(A, "1");
    txns.sub_begin(one.s()).unwrap();
    one.write(A, "2");
    one.write(B, "2");
    txns.sub_abort(one.s()).unwrap();
    prepare(&mut one, "regress_sub1").unwrap();
    finish(&mut one, "regress_sub1", true).unwrap();
    assert_eq!((seen(&mut one, A), seen(&mut one, B)), (some("1"), some("b0")));
}

#[test]
fn a_name_is_of_one_transaction() {
    let (mut one, mut two, _) = both();
    one.begin(COMMITTED);
    one.write(A, "ddd");
    prepare(&mut one, "regress_foo3").unwrap();
    two.begin(SERIALIZABLE);
    two.write(B, "fff");
    let message = "transaction identifier \"regress_foo3\" is already in use".to_string();
    assert_eq!(told(prepare(&mut two, "regress_foo3")), (states::DUPLICATE_OBJECT, message));
    assert_eq!(seen(&mut two, B), some("b0"));
    two.begin(COMMITTED);
    let long = "x".repeat(200);
    let message = format!("transaction identifier \"{long}\" is too long");
    assert_eq!(told(prepare(&mut two, &long)), (states::INVALID_PARAMETER_VALUE, message));
    for name in ["2", "3"] {
        two.begin(COMMITTED);
        prepare(&mut two, name).unwrap();
    }
    two.begin(COMMITTED);
    let message = "maximum number of prepared transactions reached".to_string();
    assert_eq!(told(prepare(&mut two, "4")), (states::OUT_OF_MEMORY, message));
    two.s().guc.set("max_prepared_transactions", "0");
    two.begin(COMMITTED);
    let message = "prepared transactions are disabled".to_string();
    let prerequisite = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    assert_eq!(told(prepare(&mut two, "4")), (prerequisite, message));
}

#[test]
fn only_who_prepared_it_ends_it_and_in_its_database() {
    let (mut one, mut two, _) = both();
    one.begin(COMMITTED);
    one.write(A, "a1");
    prepare(&mut one, "p").unwrap();
    let database = two.s().database;
    two.s().database = Oid(1);
    let message = "prepared transaction belongs to another database".to_string();
    assert_eq!(told(finish(&mut two, "p", true)), (states::FEATURE_NOT_SUPPORTED, message));
    two.s().database = database;
    two.s().user = NOBODY;
    let message = "permission denied to finish prepared transaction".to_string();
    assert_eq!(told(finish(&mut two, "p", true)), (states::INSUFFICIENT_PRIVILEGE, message));
    finish(&mut one, "p", true).unwrap();
}

/// `prepared_xacts.sql`: the second one is prepared with what the first one changed already read.
#[test]
fn two_that_read_what_the_other_wrote_are_not_both_prepared() {
    let (mut one, mut two, cluster) = both();
    one.begin(SERIALIZABLE);
    two.begin(SERIALIZABLE);
    assert_eq!((one.read(B), two.read(A)), (some("b0"), some("a0")));
    one.write(A, "eee");
    two.write(B, "fff");
    // Neither can wait for the other: the first one already finds the second one writing.
    let skew = "could not serialize access due to read/write dependencies among transactions";
    let failure = (states::T_R_SERIALIZATION_FAILURE, skew.to_string());
    assert_eq!(told(prepare(&mut one, "regress_foo4")), failure);
    prepare(&mut two, "regress_foo5").unwrap();
    assert_eq!(names(&cluster), ["regress_foo5"]);
}

#[test]
fn what_a_prepared_one_read_does_not_change_until_it_ends() {
    let skew = states::T_R_SERIALIZATION_FAILURE;
    for prepares in [false, true] {
        let (mut one, mut two, _) = both();
        one.begin(SERIALIZABLE);
        assert_eq!(one.read(B), some("b0"));
        one.write(A, "a1");
        prepare(&mut one, "p").unwrap();
        two.begin(SERIALIZABLE);
        // It reads what the other is writing, which takes the commit of the other above its mark.
        assert_eq!(two.read(A), some("a0"));
        two.write(B, "b1");
        let ended = if prepares { prepare(&mut two, "q") } else { two.commit() };
        assert_eq!(ended.unwrap_err().code, skew);
        if !prepares {
            two.rollback();
        }
        finish(&mut two, "p", true).unwrap();
        assert_eq!((seen(&mut two, A), seen(&mut two, B)), (some("a1"), some("b0")));
        // Once it ended it stops nobody.
        two.begin(SERIALIZABLE);
        assert_eq!(two.read(A), some("a1"));
        two.write(B, "b2");
        two.commit().unwrap();
    }
}

/// The record of who is being prepared may go with a leader that had it in its log alone. A name without a record is of
/// someone of whom it is not known what it read, and the first who has to wait for its locks creates its record again.
#[test]
fn one_that_lost_its_record_is_still_being_prepared() {
    let (mut one, mut two, cluster) = both();
    let mut three = Conn::new(&cluster);
    one.begin(SERIALIZABLE);
    assert_eq!(one.read(B), some("b0"));
    one.write(A, "a1");
    assert!(lock(&mut one, ROW_EXCLUSIVE, WaitPolicy::Block));
    two.begin(SERIALIZABLE);
    assert_eq!(two.read(A), some("a0"));
    let ended = Rc::new(Cell::new(None));
    let told = ended.clone();
    cluster.lose_record();
    // What the first one read was the last there was when it looked, and its record is on its way.
    cluster.before("record", move || {
        two.write(B, "b1");
        told.set(Some(two.commit().map_err(|e| e.code)));
        two.rollback();
        three.begin(COMMITTED);
        assert!(!lock(&mut three, ACCESS_EXCLUSIVE, WaitPolicy::Skip));
        three.rollback();
    });
    let first = prepare(&mut one, "p").map_err(|e| e.code);
    let both = (first, ended.take().unwrap());
    assert_eq!(both, (Ok(()), Err(states::T_R_SERIALIZATION_FAILURE)));
}

/// A session that went while it prepared its transaction stops nobody for longer than any other that goes.
#[test]
fn one_that_was_being_prepared_when_its_session_went_stops_nobody() {
    for loses_record in [false, true] {
        let (mut one, mut two, cluster) = both();
        one.begin(SERIALIZABLE);
        assert_eq!(one.read(B), some("b0"));
        one.write(A, "a1");
        if loses_record {
            cluster.lose_record();
        }
        let at_prepare = one.cluster.clone();
        cluster.before("record", move || at_prepare.go_deaf());
        assert!(one.txns.clone().prepare(one.s(), "p").is_err());
        cluster.hear();
        cluster.pass(6_000);
        two.begin(SERIALIZABLE);
        assert_eq!(two.read(A), some("a0"));
        two.write(B, "b1");
        assert_eq!(two.commit().map_err(|e| e.code), Ok(()), "{loses_record}");
    }
}

#[test]
fn it_keeps_the_locks_of_its_tables() {
    let (mut one, mut two, cluster) = both();
    for (held, asked) in [(ROW_EXCLUSIVE, ACCESS_EXCLUSIVE), (ACCESS_EXCLUSIVE, 1)] {
        one.begin(COMMITTED);
        assert!(lock(&mut one, held, WaitPolicy::Block));
        prepare(&mut one, "regress_sub2").unwrap();
        // Also for the session that prepared it, and after every node starts again.
        one.begin(COMMITTED);
        assert!(!lock(&mut one, asked, WaitPolicy::Skip));
        one.rollback();
        let all: Rc<dyn Cluster> = cluster.clone();
        let notes: Vec<NodeAsk> = prepared::locks(&all).unwrap();
        cluster.restart();
        notes.into_iter().for_each(|n| drop(cluster.lock(n, true).unwrap()));
        two.begin(COMMITTED);
        assert!(!lock(&mut two, asked, WaitPolicy::Skip));
        two.rollback();
        finish(&mut two, "regress_sub2", true).unwrap();
        two.begin(COMMITTED);
        assert!(lock(&mut two, asked, WaitPolicy::Skip));
        two.rollback();
    }
}

#[test]
fn it_takes_the_advisory_locks_of_the_transaction_and_not_those_of_the_session() {
    let (mut one, mut two, _) = both();
    let key = |n: i64| [Datum::Int8(n)];
    one.begin(COMMITTED);
    call(&mut one, F_PG_ADVISORY_LOCK_INT8, &key(1)).unwrap();
    call(&mut one, F_PG_ADVISORY_XACT_LOCK_SHARED_INT8, &key(1)).unwrap();
    let message = "cannot PREPARE while holding both session-level and transaction-level locks on the same object";
    let result = prepare(&mut one, "regress_foo6");
    assert_eq!(told(result), (states::FEATURE_NOT_SUPPORTED, message.to_string()));
    one.begin(COMMITTED);
    call(&mut one, F_PG_ADVISORY_XACT_LOCK_INT8, &key(2)).unwrap();
    prepare(&mut one, "p").unwrap();
    two.begin(COMMITTED);
    let try_lock = |two: &mut Conn, n| {
        call(two, F_PG_TRY_ADVISORY_XACT_LOCK_INT8, &key(n)).unwrap() == Some(Datum::Bool(true))
    };
    assert!(!try_lock(&mut two, 1) && !try_lock(&mut two, 2));
    let txns = one.txns.clone();
    txns.close(one.s()).unwrap();
    assert!(try_lock(&mut two, 1) && !try_lock(&mut two, 2));
    two.rollback();
    finish(&mut two, "p", false).unwrap();
    two.begin(COMMITTED);
    assert!(try_lock(&mut two, 2));
}

#[test]
fn it_is_listed_with_its_locks() {
    let (mut one, mut two, _) = both();
    one.begin(COMMITTED);
    lock(&mut one, ROW_EXCLUSIVE, WaitPolicy::Block);
    let txns = one.txns.clone();
    let xid = txns.xid(one.s()).unwrap();
    prepare(&mut one, "p").unwrap();
    two.begin(COMMITTED);
    let list = set(&mut two, F_PG_PREPARED_XACT);
    let xid = Some(Datum::Oid(Oid(xid as u32)));
    let owner = Some(two.s().user.into());
    assert_eq!(list.len(), 1);
    let Row(row) = &list[0];
    assert_eq!((&row[0], &row[1], &row[3]), (&xid, &Some(Datum::text("p")), &owner));
    let locks = set(&mut two, F_PG_LOCK_STATUS);
    let of_it: Vec<&Row> = locks.iter().filter(|r| r.0[11].is_none()).collect();
    let kinds: Vec<_> = of_it.iter().map(|r| r.0[0].clone().unwrap()).collect();
    assert_eq!(kinds, [Datum::text("transactionid"), Datum::text("relation")]);
    assert_eq!(of_it[0].0[6], xid);
}

#[test]
fn what_is_left_for_its_end_runs_there() {
    let (mut one, mut two, _) = both();
    let txns = one.txns.clone();
    one.begin(COMMITTED);
    txns.at_end(
        one.s(),
        Box::new(|s, commits| {
            let txn = s.txn();
            assert!(commits && txn.preparing(s));
            txn.keep_prepared(s, "test", vec![7])
        }),
    );
    prepare(&mut one, "p").unwrap();
    assert!(one.s().slot::<Ended>().0.is_empty());
    finish(&mut two, "p", true).unwrap();
    assert_eq!(two.s().slot::<Ended>().0, [(vec![7], true)]);
}

/// Prepares a transaction that wrote one key and has to write another when it commits.
fn prepare_with_more(c: &mut Conn, name: &str) {
    c.begin(COMMITTED);
    c.write(A, "aaa");
    let left = |s: &mut Session, _| s.txn().keep_prepared(s, "write", B.to_vec());
    let txns = c.txns.clone();
    txns.at_end(c.s(), Box::new(left));
    prepare(c, name).unwrap();
}

fn both_seen(c: &mut Conn) -> (Option<String>, Option<String>) {
    (seen(c, A), seen(c, B))
}

fn failure() -> SqlError {
    SqlError::internal("a node that falls")
}

/// What it has to write when it commits is seen with the rest of it, and holds back nobody until then.
#[test]
fn what_its_end_writes_is_seen_with_it() {
    let (mut one, mut two, _) = both();
    prepare_with_more(&mut one, "p");
    two.begin(COMMITTED);
    two.write(B, "b1");
    two.commit().unwrap();
    assert_eq!(both_seen(&mut two), (some("a0"), some("b1")));
    finish(&mut two, "p", true).unwrap();
    assert_eq!(both_seen(&mut one), (some("aaa"), some("b1+")));
    prepare_with_more(&mut one, "p");
    finish(&mut two, "p", false).unwrap();
    assert_eq!(both_seen(&mut one), (some("aaa"), some("b1+")));
}

/// One that fails half way leaves the transaction prepared and nothing of what it wrote.
#[test]
fn an_end_that_fails_can_be_tried_again() {
    let (mut one, mut two, cluster) = both();
    prepare_with_more(&mut one, "p");
    two.s().slot::<Meanwhile>().0 = Some(Box::new(|| Err(failure())));
    assert_eq!(told(finish(&mut two, "p", true)).1, "a node that falls");
    assert_eq!(names(&cluster), ["p"]);
    one.begin(COMMITTED);
    one.s().guc.set("lock_timeout", "100");
    one.write(B, "b1");
    one.commit().unwrap();
    finish(&mut two, "p", true).unwrap();
    assert_eq!(both_seen(&mut one), (some("aaa"), some("b1+")));
}

/// The node of who commits it falls once it wrote, or is only slow: nobody else ends it while it seems to go on. Then who
/// wants what it wrote gets it, and the commit of the slow one no longer counts (`spec/tla/PreparedSchema.tla`).
#[test]
fn an_attempt_that_says_nothing_gives_way() {
    let (mut one, mut two, cluster) = both();
    prepare_with_more(&mut one, "p");
    let mut others = (Conn::new(&cluster), Conn::new(&cluster));
    for c in [&mut others.0, &mut others.1] {
        c.s().guc.set("max_prepared_transactions", "3");
    }
    let (done, clock) = (Rc::new(Cell::new(false)), cluster.clone());
    let ended = done.clone();
    two.s().slot::<Meanwhile>().0 = Some(Box::new(move || {
        let (three, four) = (&mut others.0, &mut others.1);
        let busy = "prepared transaction with identifier \"p\" is busy".to_string();
        let busy = (states::OBJECT_NOT_IN_PREREQUISITE_STATE, busy);
        for commit in [true, false] {
            assert_eq!(told(finish(three, "p", commit)), busy);
        }
        three.begin(COMMITTED);
        three.s().guc.set("lock_timeout", "1000");
        let held = three.try_write(B, "b1", WaitPolicy::Block);
        assert_eq!(told(held).0, states::LOCK_NOT_AVAILABLE);
        three.rollback();
        clock.pass(5_000);
        three.begin(COMMITTED);
        three.write(B, "b1");
        three.commit().unwrap();
        assert_eq!(both_seen(four), (some("a0"), some("b1")));
        // Another one ends it, or the first one tries again.
        ended.set(true);
        Ok(())
    }));
    let late = told(finish(&mut two, "p", true));
    assert!(done.get());
    assert_eq!(late.0, states::OBJECT_NOT_IN_PREREQUISITE_STATE);
    assert_eq!(
        (names(&cluster), both_seen(&mut one)),
        (vec!["p".into()], (some("a0"), some("b1")))
    );
    finish(&mut one, "p", true).unwrap();
    assert_eq!(both_seen(&mut two), (some("aaa"), some("b1+")));
}

/// The one that takes its place commits before the slow one goes on: what it wrote stands.
#[test]
fn a_slow_end_leaves_that_of_who_took_its_place() {
    let (mut one, mut two, cluster) = both();
    prepare_with_more(&mut one, "p");
    let clock = cluster.clone();
    two.s().slot::<Meanwhile>().0 = Some(Box::new(move || {
        clock.pass(6_000);
        finish(&mut one, "p", true).unwrap();
        assert_eq!(both_seen(&mut one), (some("aaa"), some("b0+")));
        Ok(())
    }));
    // It finds out, by its record, that the transaction is committed.
    let _ = finish(&mut two, "p", true);
    cluster.pass(100);
    assert_eq!(both_seen(&mut two), (some("aaa"), some("b0+")));
    assert!(names(&cluster).is_empty());
    two.begin(COMMITTED);
    two.write(B, "b1");
    two.commit().unwrap();
}

#[test]
fn some_transactions_cannot_be_prepared() {
    let (mut one, _, _) = both();
    one.begin(COMMITTED);
    call(&mut one, F_PG_EXPORT_SNAPSHOT, &[]).unwrap();
    let message = "cannot PREPARE a transaction that has exported snapshots".to_string();
    assert_eq!(told(prepare(&mut one, "p")), (states::FEATURE_NOT_SUPPORTED, message));
    one.begin(COMMITTED);
    let txns = one.txns.clone();
    let message = "cannot PREPARE a transaction that has executed LISTEN, UNLISTEN, or NOTIFY";
    txns.cannot_prepare(one.s(), SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    let why = (states::FEATURE_NOT_SUPPORTED, message.to_string());
    assert_eq!(told(prepare(&mut one, "p")), why);
}

/// A prepared one has its tables until someone ends it, and has no session to ask.
#[test]
fn who_waits_for_those_of_a_table_waits_for_a_prepared_one() {
    let (mut one, mut two, _) = both();
    one.begin(COMMITTED);
    one.write(A, "aaa");
    assert!(lock(&mut one, ROW_EXCLUSIVE, WaitPolicy::Block));
    prepare(&mut one, "waited").unwrap();
    two.begin(COMMITTED);
    two.s().guc.set("lock_timeout", "50");
    let wait = |c: &mut Conn, mode| c.txns.clone().wait_for_lockers(c.s(), TABLE, mode);
    wait(&mut two, ROW_EXCLUSIVE).unwrap();
    assert_eq!(told(wait(&mut two, ACCESS_EXCLUSIVE)).0, states::LOCK_NOT_AVAILABLE);
    finish(&mut one, "waited", true).unwrap();
    wait(&mut two, ACCESS_EXCLUSIVE).unwrap();
    two.commit().unwrap();
}
