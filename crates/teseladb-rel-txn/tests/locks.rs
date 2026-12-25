//! The locks of the tables and the advisory ones, and the circles of those who wait, with several sessions over one cluster
//! (033 FR-005 to FR-008, FR-017).

mod cluster;

use std::cell::RefCell;
use std::rc::Rc;

use cluster::TestCluster;
use cluster::conn::{A, B, Conn, call, set, some, two};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::*;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::{Datum, Oid, SqlResult, Txn, states};
use teseladb_rel_txn::deadlock::{Blocker, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::port::Cluster;

const TABLE: Oid = Oid(16_384);
const ACCESS_SHARE: i32 = 1;
const ROW_EXCLUSIVE: i32 = 3;
const SHARE_UPDATE_EXCLUSIVE: i32 = 4;
const SHARE: i32 = 5;
const ACCESS_EXCLUSIVE: i32 = 8;

fn lock(c: &mut Conn, mode: i32, wait: WaitPolicy) -> SqlResult<bool> {
    let txns = c.txns.clone();
    txns.lock_table(c.s(), TABLE, mode, wait)
}

fn has(c: &mut Conn, mode: i32) -> bool {
    lock(c, mode, WaitPolicy::Error).unwrap()
}

/// The rows of `pg_locks` of a kind: classid, objid, objsubid, mode and granted.
fn listed(c: &mut Conn, kind: &str) -> Vec<String> {
    let rows = set(c, F_PG_LOCK_STATUS);
    let text = |d: &Option<Datum>| match d {
        None => String::new(),
        Some(Datum::Oid(o)) => o.to_string(),
        Some(Datum::Int2(n)) => n.to_string(),
        Some(Datum::Bool(b)) => if *b { "t" } else { "f" }.to_string(),
        Some(d) => d.as_str().unwrap().to_string(),
    };
    let mut found: Vec<String> = rows
        .iter()
        .filter(|r| r.0[0] == Some(Datum::text(kind)))
        .map(|r| [2, 7, 8, 9, 12, 13].map(|i| text(&r.0[i])).join("|"))
        .collect();
    found.sort();
    found
}

fn int4_array(values: &[i32]) -> Datum {
    let layout = ElementLayout::builtin(INT4OID).unwrap();
    let values = values.iter().map(|v| Some(Datum::Int4(*v))).collect();
    Array::vector(INT4OID, values).to_datum(layout).unwrap()
}

fn int8(c: &mut Conn, function: Oid, key: i64) -> SqlResult<Option<Datum>> {
    call(c, function, &[Datum::Int8(key)])
}

fn int4(c: &mut Conn, function: Oid, high: i32, low: i32) -> SqlResult<Option<Datum>> {
    call(c, function, &[Datum::Int4(high), Datum::Int4(low)])
}

const HELD: [&str; 4] = [
    "|0|1|1|ExclusiveLock|t",
    "|0|2|1|ShareLock|t",
    "|1|1|2|ExclusiveLock|t",
    "|2|2|2|ShareLock|t",
];

/// `advisory_lock.sql`: those of a transaction go with it and cannot be released before.
#[test]
fn the_advisory_locks_of_a_transaction_go_with_it() {
    let (mut one, mut two, _) = two();
    one.begin(Isolation::ReadCommitted);
    for _ in 0..2 {
        int8(&mut one, F_PG_ADVISORY_XACT_LOCK_INT8, 1).unwrap();
        int8(&mut one, F_PG_ADVISORY_XACT_LOCK_SHARED_INT8, 2).unwrap();
        int4(&mut one, F_PG_ADVISORY_XACT_LOCK_INT4_INT4, 1, 1).unwrap();
        int4(&mut one, F_PG_ADVISORY_XACT_LOCK_SHARED_INT4_INT4, 2, 2).unwrap();
    }
    assert_eq!(listed(&mut one, "advisory"), HELD);
    let released = int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 1).unwrap();
    assert_eq!(released, Some(Datum::Bool(false)));
    assert_eq!(
        one.kit.notices.borrow().last().unwrap().message,
        "you don't own a lock of type ExclusiveLock"
    );
    call(&mut one, F_PG_ADVISORY_UNLOCK_ALL, &[]).unwrap();
    assert_eq!(listed(&mut one, "advisory").len(), 4);
    two.begin(Isolation::ReadCommitted);
    let mut tries =
        |function, key| int8(&mut two, function, key).unwrap().unwrap().as_bool().unwrap();
    assert!(!tries(F_PG_TRY_ADVISORY_XACT_LOCK_SHARED_INT8, 1));
    assert!(!tries(F_PG_TRY_ADVISORY_XACT_LOCK_INT8, 2));
    assert!(tries(F_PG_TRY_ADVISORY_XACT_LOCK_SHARED_INT8, 2));
    one.commit().unwrap();
    assert!(tries(F_PG_TRY_ADVISORY_XACT_LOCK_SHARED_INT8, 1));
    two.rollback();
    one.begin(Isolation::ReadCommitted);
    assert!(listed(&mut one, "advisory").is_empty());
}

/// `advisory_lock.sql`: those of a session outlive its transactions, and are released as many times as they were taken.
#[test]
fn the_advisory_locks_of_a_session_outlive_its_transactions() {
    let (mut one, _, _) = two();
    one.begin(Isolation::ReadCommitted);
    int8(&mut one, F_PG_ADVISORY_LOCK_INT8, 1).unwrap();
    int8(&mut one, F_PG_ADVISORY_LOCK_SHARED_INT8, 2).unwrap();
    int4(&mut one, F_PG_ADVISORY_LOCK_INT4_INT4, 1, 1).unwrap();
    int4(&mut one, F_PG_ADVISORY_LOCK_SHARED_INT4_INT4, 2, 2).unwrap();
    // One of the transaction over what the session has goes with the transaction.
    int8(&mut one, F_PG_ADVISORY_XACT_LOCK_INT8, 1).unwrap();
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    assert_eq!(listed(&mut one, "advisory"), HELD);
    int8(&mut one, F_PG_ADVISORY_LOCK_INT8, 1).unwrap();
    let yes = Some(Datum::Bool(true));
    assert_eq!(int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 1).unwrap(), yes);
    assert_eq!(listed(&mut one, "advisory"), HELD);
    assert_eq!(int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 1).unwrap(), yes);
    assert_eq!(int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 1).unwrap(), Some(Datum::Bool(false)));
    assert_eq!(listed(&mut one, "advisory"), HELD[1..]);
    call(&mut one, F_PG_ADVISORY_UNLOCK_ALL, &[]).unwrap();
    assert!(listed(&mut one, "advisory").is_empty());
}

#[test]
fn releasing_the_exclusive_one_keeps_the_shared_one() {
    let (mut one, mut two, _) = two();
    for exclusive_first in [true, false] {
        one.begin(Isolation::ReadCommitted);
        two.begin(Isolation::ReadCommitted);
        let mut order = [F_PG_ADVISORY_LOCK_INT8, F_PG_ADVISORY_LOCK_SHARED_INT8];
        if !exclusive_first {
            order.reverse();
        }
        order.into_iter().for_each(|f| drop(int8(&mut one, f, 7).unwrap()));
        let mut tries = |f| int8(&mut two, f, 7).unwrap().unwrap().as_bool().unwrap();
        assert!(!tries(F_PG_TRY_ADVISORY_XACT_LOCK_SHARED_INT8));
        int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 7).unwrap();
        assert!(tries(F_PG_TRY_ADVISORY_XACT_LOCK_SHARED_INT8));
        assert!(!tries(F_PG_TRY_ADVISORY_XACT_LOCK_INT8));
        two.rollback();
        int8(&mut one, F_PG_ADVISORY_UNLOCK_SHARED_INT8, 7).unwrap();
        two.begin(Isolation::ReadCommitted);
        let free = int8(&mut two, F_PG_TRY_ADVISORY_XACT_LOCK_INT8, 7).unwrap();
        assert_eq!(free, Some(Datum::Bool(true)));
        two.rollback();
        one.rollback();
    }
}

#[test]
fn the_locks_of_a_table_conflict_by_their_modes() {
    let (mut one, mut two, _) = two();
    let mut held = Vec::new();
    for a in 1..=8 {
        for b in 1..=8 {
            one.begin(Isolation::ReadCommitted);
            two.begin(Isolation::ReadCommitted);
            assert!(has(&mut one, a));
            if has(&mut two, b) {
                held.push((a, b));
            }
            two.rollback();
            one.rollback();
        }
    }
    let expected: Vec<(i32, i32)> = (1..=8)
        .flat_map(|a| (1..=8).map(move |b| (a, b)))
        .filter(|(a, b)| !teseladb_rel_txn::locks::conflict(*a as u8, *b as u8))
        .collect();
    assert_eq!(held, expected);
}

#[test]
fn a_lock_goes_with_the_savepoint_it_was_taken_in() {
    let (mut one, mut two, _) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    assert!(has(&mut one, SHARE));
    txns.sub_begin(one.s()).unwrap();
    assert!(has(&mut one, ACCESS_EXCLUSIVE) && has(&mut one, SHARE));
    txns.sub_begin(one.s()).unwrap();
    assert!(has(&mut one, SHARE_UPDATE_EXCLUSIVE));
    txns.sub_commit(one.s()).unwrap();
    two.begin(Isolation::ReadCommitted);
    assert!(!has(&mut two, ACCESS_SHARE));
    txns.sub_abort(one.s()).unwrap();
    assert!(has(&mut two, ACCESS_SHARE) && !has(&mut two, SHARE_UPDATE_EXCLUSIVE));
    assert_eq!(
        listed(&mut two, "relation"),
        ["16384||||AccessShareLock|t", "16384||||ShareLock|t"]
    );
    // One released before the end lets others in.
    txns.unlock_table(one.s(), TABLE, SHARE);
    assert!(has(&mut two, SHARE_UPDATE_EXCLUSIVE));
    one.commit().unwrap();
    two.commit().unwrap();
}

#[test]
fn who_waits_for_a_table_goes_on_when_it_is_free() {
    for (held, wanted) in
        [(ACCESS_SHARE, ACCESS_EXCLUSIVE), (ACCESS_EXCLUSIVE, ROW_EXCLUSIVE), (SHARE, 6)]
    {
        let (mut one, two, cluster) = two();
        let two = Rc::new(RefCell::new(two));
        two.borrow_mut().begin(Isolation::ReadCommitted);
        assert!(has(&mut two.borrow_mut(), held));
        let other = two.clone();
        cluster.later(700, move || other.borrow_mut().commit().unwrap());
        one.begin(Isolation::ReadCommitted);
        assert!(lock(&mut one, wanted, WaitPolicy::Block).unwrap());
        one.commit().unwrap();
    }
}

/// `WaitForLockers`: those that have the table now, and nobody waits for who waits.
#[test]
fn who_has_a_table_is_waited_for_without_taking_it() {
    let (mut one, mut two, cluster) = two();
    let txns = one.txns.clone();
    one.begin(Isolation::ReadCommitted);
    txns.wait_for_lockers(one.s(), TABLE, ACCESS_EXCLUSIVE).unwrap();
    two.begin(Isolation::ReadCommitted);
    assert!(has(&mut two, ROW_EXCLUSIVE) && has(&mut one, SHARE_UPDATE_EXCLUSIVE));
    // Its own locks and those that do not conflict are not waited for.
    txns.wait_for_lockers(one.s(), TABLE, ACCESS_SHARE).unwrap();
    let mut third = Conn::new(&cluster.seat());
    third.begin(Isolation::ReadCommitted);
    let (seen, later) = (Rc::new(RefCell::new(None)), Rc::new(RefCell::new((two, third))));
    let (said, theirs, c) = (seen.clone(), later.clone(), cluster.clone());
    let began = cluster.wall();
    cluster.later(300, move || {
        let (two, third) = &mut *theirs.borrow_mut();
        *said.borrow_mut() = Some(listed(third, "virtualxid"));
        // One that comes meanwhile takes it, and is not waited for.
        assert!(has(third, ROW_EXCLUSIVE));
        two.commit().unwrap();
        c.view(two.cluster.session(), |v| v.virtual_xid.1 += 1);
    });
    txns.wait_for_lockers(one.s(), TABLE, SHARE).unwrap();
    assert!((300..500).contains(&(cluster.wall() - began)));
    let seen = seen.borrow_mut().take().unwrap();
    assert!(seen.contains(&"||||ShareLock|f".to_string()), "{seen:?}");
    later.borrow_mut().1.rollback();
    one.commit().unwrap();
}

#[test]
fn a_wait_for_a_table_ends_with_its_time() {
    let (mut one, mut two, _) = two();
    two.begin(Isolation::ReadCommitted);
    assert!(has(&mut two, ACCESS_SHARE));
    one.begin(Isolation::ReadCommitted);
    one.s().guc.set("lock_timeout", "200");
    let e = lock(&mut one, ACCESS_EXCLUSIVE, WaitPolicy::Block).unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (states::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout")
    );
    one.rollback();
    // Nothing of it is left in the way.
    one.begin(Isolation::ReadCommitted);
    assert!(has(&mut one, ROW_EXCLUSIVE));
}

#[test]
fn the_strong_lock_of_a_session_that_is_gone_goes() {
    let (mut one, mut two, _) = two();
    two.begin(Isolation::ReadCommitted);
    assert!(has(&mut two, ACCESS_EXCLUSIVE));
    one.begin(Isolation::ReadCommitted);
    assert!(!has(&mut one, ACCESS_SHARE));
    assert!(lock(&mut one, ACCESS_SHARE, WaitPolicy::Block).unwrap());
}

/// The first of two waits for the second, which waits for the first.
#[test]
fn a_circle_ends_with_an_error() {
    let (mut one, mut two, cluster) = two();
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a1");
    two.begin(Isolation::ReadCommitted);
    two.write(B, "b2");
    let (first, second) =
        (one.txns.clone().xid(one.s()).unwrap(), two.txns.clone().xid(two.s()).unwrap());
    let session = 3;
    cluster.view(session, |v| {
        assert_eq!(v.xid, Some(second));
        v.wait = Some(Wait {
            object: Object::Transaction { xid: first },
            mode: 5,
            on: vec![(Blocker::Xid(first), false)],
            since_ms: 1,
            dying: false,
            older: None,
        });
    });
    let blocking = call(&mut one, F_PG_BLOCKING_PIDS, &[Datum::Int4(1_003)]).unwrap().unwrap();
    let is = |c: &mut Conn, pid| {
        call(c, F_PG_ISOLATION_TEST_SESSION_IS_BLOCKED, &[Datum::Int4(pid), blocking.clone()])
    };
    assert_eq!(is(&mut one, 1_003).unwrap(), Some(Datum::Bool(true)));
    assert_eq!(is(&mut one, 1_002).unwrap(), Some(Datum::Bool(false)));
    let e = one.try_write(B, "b1", WaitPolicy::Block).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (states::T_R_DEADLOCK_DETECTED, "deadlock detected"));
    let running = [1_002, 1_003].map(|pid| (pid, format!("the statement of {pid}")));
    assert_eq!(e.fields.running, running);
    assert_eq!(
        e.fields.detail.unwrap(),
        format!(
            "Process 1002 waits for ShareLock on transaction {second}; blocked by process 1003.\n\
             Process 1003 waits for ShareLock on transaction {first}; blocked by process 1002."
        )
    );
    assert_eq!(e.fields.hint, some("See server log for query details."));
    one.rollback();
}

/// `deadlock-parallel` declares them as giving an `int`, and gets a zero.
#[test]
fn an_advisory_lock_that_gives_nothing_gives_a_zero() {
    let (mut one, _, _) = two();
    one.begin(Isolation::ReadCommitted);
    let key = [Datum::Int8(1)];
    for function in [F_PG_ADVISORY_XACT_LOCK_INT8, F_PG_ADVISORY_XACT_LOCK_SHARED_INT8] {
        assert_eq!(call(&mut one, function, &key).unwrap(), Some(Datum::Int4(0)));
    }
    assert_eq!(call(&mut one, F_PG_ADVISORY_UNLOCK_ALL, &[]).unwrap(), Some(Datum::Int4(0)));
    one.rollback();
}

/// Who waits learns a little later that the other one ended: meanwhile it is not said to be in the way.
#[test]
fn who_ended_or_released_it_is_not_in_the_way() {
    let (mut one, mut two, cluster) = two();
    one.begin(Isolation::ReadCommitted);
    two.begin(Isolation::ReadCommitted);
    assert!(has(&mut two, ACCESS_SHARE));
    int8(&mut two, F_PG_ADVISORY_LOCK_INT8, 7).unwrap();
    let xid = two.txns.clone().xid(two.s()).unwrap();
    let relation = Object::Relation { database: one.s().database, relation: TABLE };
    let advisory = Object::Advisory { database: one.s().database, high: 0, low: 7, kind: 1 };
    let waits = [
        (Object::Virtual { xid: (3, 1) }, SHARE, Blocker::Session(3)),
        (Object::Transaction { xid }, SHARE, Blocker::Xid(xid)),
        (relation, ACCESS_EXCLUSIVE, Blocker::Session(3)),
        (advisory, SHARE, Blocker::Session(3)),
    ];
    cluster.view(3, |v| v.virtual_xid = (3, 1));
    let blocking = |one: &mut Conn| {
        let pids = |(object, mode, blocker): (Object, i32, Blocker)| {
            let on = vec![(blocker, false)];
            let mode = mode as u8;
            let wait = Wait { object, mode, on, since_ms: 1, dying: false, older: None };
            cluster.view(4, |v| v.wait = Some(wait));
            let args = [Datum::Int4(1_004), int4_array(&[1_003])];
            let is = call(one, F_PG_ISOLATION_TEST_SESSION_IS_BLOCKED, &args).unwrap();
            is == Some(Datum::Bool(true))
        };
        waits.map(pids)
    };
    let _waiter = cluster.seat();
    assert_eq!(blocking(&mut one), [true; 4]);
    two.commit().unwrap();
    // The one of the session stays.
    cluster.view(3, |v| v.virtual_xid = (3, 2));
    assert_eq!(blocking(&mut one), [false, false, false, true]);
    two.begin(Isolation::ReadCommitted);
    int8(&mut two, F_PG_ADVISORY_UNLOCK_INT8, 7).unwrap();
    assert_eq!(blocking(&mut one), [false; 4]);
    two.rollback();
    one.rollback();
}

/// Runs a statement of twelve seconds: the transaction says every second that it goes on.
fn long_statement(c: &mut Conn, cluster: &TestCluster) {
    let client = c.txns.clone().client(c.s()).unwrap();
    for _ in 0..12 {
        cluster.pass(1_000);
        client.borrow_mut().beat().unwrap();
    }
}

/// Whether another session finds the advisory lock 7 taken.
fn is_taken(two: &mut Conn) -> bool {
    two.begin(Isolation::ReadCommitted);
    let got = int8(two, F_PG_TRY_ADVISORY_XACT_LOCK_INT8, 7).unwrap();
    two.rollback();
    got == Some(Datum::Bool(false))
}

#[test]
fn the_advisory_locks_of_a_session_go_on_through_a_long_statement() {
    let (mut one, mut two, cluster) = two();
    // Taken in the transaction of the statement.
    one.begin(Isolation::ReadCommitted);
    int8(&mut one, F_PG_ADVISORY_LOCK_INT8, 7).unwrap();
    long_statement(&mut one, &cluster);
    assert!(is_taken(&mut two));
    one.commit().unwrap();
    // In one before.
    one.begin(Isolation::ReadCommitted);
    long_statement(&mut one, &cluster);
    assert!(is_taken(&mut two));
    int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 7).unwrap();
    assert!(!is_taken(&mut two));
    // In one that is undone, after another lock was released.
    int8(&mut one, F_PG_ADVISORY_LOCK_INT8, 7).unwrap();
    one.rollback();
    one.begin(Isolation::ReadCommitted);
    long_statement(&mut one, &cluster);
    assert!(is_taken(&mut two));
    // And one of the transaction, which is of the same holder.
    int8(&mut one, F_PG_ADVISORY_XACT_LOCK_INT8, 7).unwrap();
    int8(&mut one, F_PG_ADVISORY_UNLOCK_INT8, 7).unwrap();
    long_statement(&mut one, &cluster);
    assert!(is_taken(&mut two));
    one.commit().unwrap();
    assert!(!is_taken(&mut two));
}

/// `CREATE INDEX CONCURRENTLY` waits between its transactions.
#[test]
fn the_advisory_locks_of_a_session_go_on_without_a_transaction() {
    let (mut one, mut two, cluster) = two();
    let txns = one.txns.clone();
    assert!(txns.holder(one.s()).is_none());
    one.begin(Isolation::ReadCommitted);
    int8(&mut one, F_PG_ADVISORY_LOCK_INT8, 7).unwrap();
    one.commit().unwrap();
    let holder = txns.holder(one.s()).unwrap();
    for _ in 0..12 {
        cluster.pass(1_000);
        holder.borrow_mut().beat().unwrap();
    }
    assert!(is_taken(&mut two));
}
