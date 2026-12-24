//! Translated from src/backend/access/transam/commit_ts.c of the reference (see NOTICE): when each transaction committed.

use teseladb_hlc::Hlc;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use super::FIRST_NORMAL;
use crate::client::stamps;
use crate::locks::view::EPOCH_MS;
use crate::sequence::functions::record;
use crate::service::Txns;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_xact_commit_timestamp", commit_timestamp),
    ("pg_xact_commit_timestamp_origin", commit_timestamp_origin),
    ("pg_last_committed_xact", last_committed),
];

const TRACK: &str = "track_commit_timestamp";
/// Every how many numbers the oldest stamps are taken away.
const TRIM_EVERY: u64 = 1 << 16;
/// `autovacuum_freeze_max_age`, unless the variable says otherwise.
const FREEZE_MAX_AGE: i64 = 200_000_000;

/// Where the changes of the session come from (`replorigin_xact_state.origin`), 0 for itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Origin(pub u16);

/// Leaves the stamp of the transaction that is going to commit.
pub(crate) fn stamp(txns: &Txns, s: &mut Session) -> SqlResult<()> {
    if !s.guc.on(TRACK, false) {
        return Ok(());
    }
    let Origin(origin) = *s.slot::<Origin>();
    txns.client(s)?.borrow_mut().stamp(origin)
}

/// Takes away the stamps of the numbers the reference would no longer tell apart, once in many commits.
pub(crate) fn trim(txns: &Txns, s: &Session, xid: Option<u64>) {
    let Some(xid) = xid.filter(|xid| xid % TRIM_EVERY == 0 && s.guc.on(TRACK, false)) else {
        return;
    };
    let age = s.guc.int("autovacuum_freeze_max_age", FREEZE_MAX_AGE).unsigned_abs();
    if let Some(oldest) = xid.checked_sub(age) {
        // The transaction is done: if this fails, a later one does it.
        let _ = txns.cluster().clear((&stamps::key(0), &stamps::key(oldest)));
    }
}

fn enabled(s: &Session) -> SqlResult<()> {
    if s.guc.on(TRACK, false) {
        return Ok(());
    }
    let message = "could not get commit timestamp data";
    Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
        .hint(format!("Make sure the configuration parameter \"{TRACK}\" is set.")))
}

/// The number with those halves that was given last, if it was.
pub(super) fn whole(xid: u32, next: u64) -> Option<u64> {
    let here = next & !u64::from(u32::MAX) | u64::from(xid);
    if here < next { Some(here) } else { here.checked_sub(1 << 32) }
}

/// `TransactionIdGetCommitTsData`.
fn data(s: &mut Session, xid: u32) -> SqlResult<Option<(Hlc, u16)>> {
    if xid == 0 {
        let message = "cannot retrieve commit timestamp for transaction 0";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    if u64::from(xid) < FIRST_NORMAL {
        return Ok(None);
    }
    enabled(s)?;
    let txns = Txns::of(s)?;
    let Some(xid) = whole(xid, txns.cluster().next_xid()?) else { return Ok(None) };
    txns.client(s)?.borrow_mut().stamp_of(xid)
}

fn timestamp(at: Hlc) -> Datum {
    Datum::Int8((at.physical.cast_signed() - EPOCH_MS) * 1_000)
}

fn commit_timestamp(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(data(s, call.arg_oid(0)?.0)?.map(|(at, _)| timestamp(at)))
}

fn commit_timestamp_origin(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let found = data(s, call.arg_oid(0)?.0)?;
    let row = match found {
        Some((at, origin)) => vec![Some(timestamp(at)), Some(Datum::Oid(Oid(origin.into())))],
        None => vec![None, None],
    };
    record(s, &[("timestamp", pg_type::TIMESTAMPTZOID), ("roident", pg_type::OIDOID)], row)
}

fn last_committed(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    enabled(s)?;
    let txns = Txns::of(s)?;
    let row = match txns.cluster().last_commit()? {
        Some((xid, at)) => {
            let stamp = txns.client(s)?.borrow_mut().stamp_of(xid)?;
            let origin = stamp.map_or(0, |(_, origin)| origin);
            vec![
                Some(Datum::Oid(Oid(xid as u32))),
                Some(timestamp(at)),
                Some(Datum::Oid(Oid(origin.into()))),
            ]
        }
        None => vec![None, None, None],
    };
    let columns = [
        ("xid", pg_type::XIDOID),
        ("timestamp", pg_type::TIMESTAMPTZOID),
        ("roident", pg_type::OIDOID),
    ];
    record(s, &columns, row)
}
