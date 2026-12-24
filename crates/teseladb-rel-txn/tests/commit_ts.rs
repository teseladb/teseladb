//! When the transactions committed, with the cases of `commit_timestamp.sql`, and what the reference says of the numbers and the
//! kinds of records that here nobody has.

mod cluster;

use cluster::conn::{A, Conn, NOBODY, call, set, two};
use teseladb_rel_core::functions::*;
use teseladb_rel_core::record::deform;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlState, Txn, states};
use teseladb_rel_txn::xid::commit_ts::Origin;

const EPOCH_MS: i64 = 946_684_800_000;

fn id(xid: u64) -> Datum {
    Datum::Oid(Oid(xid as u32))
}

fn told<T: std::fmt::Debug>(result: Result<T, SqlError>) -> (SqlState, String) {
    let e = result.unwrap_err();
    (e.code, e.message)
}

/// Runs something in a transaction of its own.
fn alone<T>(c: &mut Conn, run: impl FnOnce(&mut Conn) -> T) -> T {
    c.begin(Isolation::ReadCommitted);
    let result = run(c);
    c.rollback();
    result
}

fn stamp(c: &mut Conn, xid: u64) -> Result<Option<Datum>, SqlError> {
    alone(c, |c| call(c, F_PG_XACT_COMMIT_TIMESTAMP, &[id(xid)]))
}

fn row(s: &mut Session, datum: Option<Datum>) -> Vec<Option<Datum>> {
    deform(s, &datum.unwrap()).unwrap().1.0
}

fn written(c: &mut Conn, value: &str) -> u64 {
    c.begin(Isolation::ReadCommitted);
    c.write(A, value);
    let txns = c.txns.clone();
    let xid = txns.xid(c.s()).unwrap();
    c.commit().unwrap();
    xid
}

#[test]
fn a_transaction_has_the_time_of_its_commit() {
    let (mut one, mut two, cluster) = two();
    for c in [&mut one, &mut two] {
        c.s().guc.set("track_commit_timestamp", "on");
    }
    let micros = |ms: u64| (ms.cast_signed() - EPOCH_MS) * 1_000;
    let before = micros(cluster.wall());
    two.s().slot::<Origin>().0 = 7;
    let xid = written(&mut two, "a1");
    let after = micros(cluster.wall());
    let at = stamp(&mut one, xid).unwrap().unwrap();
    assert!((before..=after).contains(&at.as_i64().unwrap()), "{before} {at:?} {after}");
    let (origin, last) = alone(&mut one, |c| {
        let origin = call(c, F_PG_XACT_COMMIT_TIMESTAMP_ORIGIN, &[id(xid)]).unwrap();
        let last = call(c, F_PG_LAST_COMMITTED_XACT, &[]).unwrap();
        (row(c.s(), origin), row(c.s(), last))
    });
    assert_eq!(origin, [Some(at.clone()), Some(id(7))]);
    assert_eq!(last, [Some(id(xid)), Some(at), Some(id(7))]);
    // One that is undone has none, and neither has one that goes on or that nobody has.
    two.begin(Isolation::ReadCommitted);
    let txns = two.txns.clone();
    let undone = txns.xid(two.s()).unwrap();
    assert_eq!(stamp(&mut one, undone).unwrap(), None);
    two.rollback();
    assert_eq!(stamp(&mut one, undone).unwrap(), None);
    assert_eq!(stamp(&mut one, 4_000_000_000).unwrap(), None);
    // The two of before the first are from before any time.
    assert_eq!((stamp(&mut one, 1).unwrap(), stamp(&mut one, 2).unwrap()), (None, None));
    let none = alone(&mut one, |c| {
        let none = call(c, F_PG_XACT_COMMIT_TIMESTAMP_ORIGIN, &[id(1)]).unwrap();
        row(c.s(), none)
    });
    assert_eq!(none, [None, None]);
}

#[test]
fn a_prepared_one_has_the_time_of_its_end() {
    let (mut one, mut two, cluster) = two();
    for name in ["track_commit_timestamp", "max_prepared_transactions"] {
        one.s().guc.set(name, if name == "track_commit_timestamp" { "on" } else { "3" });
    }
    two.s().guc.set("track_commit_timestamp", "on");
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a1");
    let txns = one.txns.clone();
    let xid = txns.xid(one.s()).unwrap();
    txns.prepare(one.s(), "stamped").unwrap();
    assert_eq!(stamp(&mut two, xid).unwrap(), None);
    cluster.pass(100);
    let before = (cluster.wall().cast_signed() - EPOCH_MS) * 1_000;
    alone(&mut one, |c| c.txns.clone().finish_prepared(c.s(), "stamped", true)).unwrap();
    assert!(stamp(&mut two, xid).unwrap().unwrap().as_i64().unwrap() >= before);
}

#[test]
fn without_the_variable_there_is_none() {
    let (mut one, _, _) = two();
    let xid = written(&mut one, "a1");
    let off = (
        states::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "could not get commit timestamp data".to_string(),
    );
    let e = stamp(&mut one, xid).unwrap_err();
    let hint = "Make sure the configuration parameter \"track_commit_timestamp\" is set.";
    assert_eq!(e.fields.hint.as_deref(), Some(hint));
    assert_eq!((e.code, e.message), off);
    assert_eq!(told(alone(&mut one, |c| call(c, F_PG_LAST_COMMITTED_XACT, &[]))), off);
    // These are looked at before the variable.
    assert_eq!(stamp(&mut one, 1).unwrap(), None);
    let zero = "cannot retrieve commit timestamp for transaction 0".to_string();
    assert_eq!(told(stamp(&mut one, 0)), (states::INVALID_PARAMETER_VALUE, zero));
    // What committed while it was off has none later.
    one.s().guc.set("track_commit_timestamp", "on");
    assert_eq!(stamp(&mut one, xid).unwrap(), None);
}

#[test]
fn nobody_takes_a_number_of_several_transactions() {
    let (mut one, _, _) = two();
    one.begin(Isolation::ReadCommitted);
    let mut members =
        |id: u32| told(call(&mut one, F_PG_GET_MULTIXACT_MEMBERS, &[Datum::Oid(Oid(id))]));
    let invalid = "invalid MultiXactId: 0".to_string();
    assert_eq!(members(0), (states::INVALID_PARAMETER_VALUE, invalid));
    let next = "MultiXactId 1 has not been created yet -- apparent wraparound".to_string();
    assert_eq!(members(1), (states::INTERNAL_ERROR, next));
    let old = "MultiXactId 4000000000 does no longer exist -- apparent wraparound".to_string();
    assert_eq!(members(4_000_000_000), (states::INTERNAL_ERROR, old));
    let mut stats = |user: Option<Oid>| {
        let s = one.s();
        s.user = user.unwrap_or(s.user);
        let stats = call(&mut one, F_PG_GET_MULTIXACT_STATS, &[]).unwrap();
        row(one.s(), stats)
    };
    assert_eq!(stats(None), [Datum::Int8(0), Datum::Int8(0), Datum::Int8(0), id(1)].map(Some));
    assert_eq!(stats(Some(NOBODY)), [None, None, None, None]);
}

#[test]
fn the_kinds_of_records_are_those_of_the_reference() {
    let (mut one, _, _) = two();
    one.begin(Isolation::ReadCommitted);
    let rows = set(&mut one, F_PG_GET_WAL_RESOURCE_MANAGERS);
    let kind = |n: usize| rows[n].0.clone();
    assert_eq!(rows.len(), 22);
    assert_eq!(kind(0), [Datum::Int4(0), Datum::text("XLOG"), Datum::Bool(true)].map(Some));
    assert_eq!(
        kind(21),
        [Datum::Int4(21), Datum::text("LogicalMessage"), Datum::Bool(true)].map(Some)
    );
}

#[test]
fn a_number_says_how_its_transaction_ended_while_it_is_kept() {
    let (mut one, mut two, _) = two();
    let status = |c: &mut Conn, xid: u64| {
        let arg = Datum::Int8(xid.cast_signed());
        let found = alone(c, |c| call(c, F_PG_XACT_STATUS, &[arg]));
        found.map(|d| d.map(|d| String::from_utf8(d.as_bytes().unwrap().to_vec()).unwrap()))
    };
    let committed = written(&mut two, "a1");
    assert_eq!(status(&mut one, committed).unwrap().as_deref(), Some("committed"));
    let undone = alone(&mut two, |c| {
        c.write(A, "a2");
        let txns = c.txns.clone();
        let xid = txns.xid(c.s()).unwrap();
        assert_eq!(status(&mut one, xid).unwrap().as_deref(), Some("in progress"));
        xid
    });
    assert_eq!(status(&mut one, undone).unwrap().as_deref(), Some("aborted"));
    // The two of before the first always committed, and nothing is kept of the ones that made the cluster.
    for (xid, expected) in [(0, None), (1, Some("committed")), (2, Some("committed")), (3, None)] {
        assert_eq!(status(&mut one, xid).unwrap().as_deref(), expected, "{xid}");
    }
    let future = 1 << 40;
    let (code, message) = told(status(&mut one, future));
    assert_eq!(code, states::INVALID_PARAMETER_VALUE);
    assert_eq!(message, format!("transaction ID {future} is in the future"));
}
