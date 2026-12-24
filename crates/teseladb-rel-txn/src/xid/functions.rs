//! Translated from src/backend/utils/adt/xid8funcs.c of the reference (see NOTICE).
//!
//! The functions of `pg_snapshot`.

use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::{Datum, Row, Session, states};

use super::snapshot::PgSnapshot;
use super::{FIRST_GIVEN, FIRST_NORMAL};
use crate::service::Txns;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_snapshot_in", snapshot_in),
    ("pg_snapshot_out", snapshot_out),
    ("pg_snapshot_recv", snapshot_recv),
    ("pg_snapshot_send", snapshot_send),
    ("pg_visible_in_snapshot", visible_in_snapshot),
    ("pg_snapshot_xmin", snapshot_xmin),
    ("pg_snapshot_xmax", snapshot_xmax),
    ("pg_snapshot_xip", snapshot_xip),
    ("pg_current_xact_id", current_xact_id),
    ("pg_current_xact_id_if_assigned", current_xact_id_if_assigned),
    ("pg_current_snapshot", current_snapshot),
    ("pg_xact_status", xact_status),
];

fn snapshot(call: &FnCall<'_>, n: usize) -> SqlResult<PgSnapshot> {
    PgSnapshot::decode(call.arg_bytes(n)?)
}

/// A number of a transaction as `xid8` keeps it.
fn xid8(xid: u64) -> Datum {
    Datum::Int8(xid.cast_signed())
}

fn snapshot_in(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    match PgSnapshot::parse(call.arg_str(0)?) {
        Ok(s) => Ok(Some(Datum::bytes(s.encode()))),
        Err(e) => call.soft_fail(e),
    }
}

fn snapshot_out(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(Some(Datum::text(snapshot(call, 0)?.to_string())))
}

fn snapshot_recv(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(Some(Datum::bytes(snapshot(call, 0)?.encode())))
}

fn snapshot_send(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(Some(Datum::bytes(snapshot(call, 0)?.encode())))
}

fn visible_in_snapshot(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let xid = call.arg_i64(0)?.cast_unsigned();
    Ok(Some(Datum::Bool(snapshot(call, 1)?.sees(xid))))
}

fn snapshot_xmin(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(Some(xid8(snapshot(call, 0)?.xmin)))
}

fn snapshot_xmax(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    Ok(Some(xid8(snapshot(call, 0)?.xmax)))
}

fn snapshot_xip(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let rows = snapshot(call, 0)?.xip.into_iter().map(|x| Row(vec![Some(xid8(x))]));
    call.state.set.rows = Some(rows.collect());
    Ok(None)
}

fn current_xact_id(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    s.txn().xid(s).map(|xid| Some(xid8(xid)))
}

fn current_xact_id_if_assigned(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let client = Txns::of(s)?.client(s)?;
    let xid = client.borrow().xid_if_any();
    Ok(xid.map(xid8))
}

/// The numbers of the transactions at the mark of the active snapshot. The transaction itself is among those that run:
/// the numbers of the cores do not come in order, and its own may be below the end of the snapshot.
fn current_snapshot(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    let at = txns.active(s)?.mark.ts();
    Ok(Some(Datum::bytes(txns.cluster().running_at(at)?.encode())))
}

fn xact_status(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let xid = call.arg_i64(0)?.cast_unsigned();
    if xid == 0 {
        return Ok(None);
    }
    // The two of before the first are always committed.
    if xid < FIRST_NORMAL {
        return Ok(Some(Datum::text("committed")));
    }
    if xid < FIRST_GIVEN {
        return Ok(None);
    }
    let txns = Txns::of(s)?;
    let cluster = txns.cluster();
    if xid >= cluster.next_xid()? {
        let message = format!("transaction ID {xid} is in the future");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    let now = cluster.now();
    if !cluster.running_at(now)?.sees(xid) {
        return Ok(Some(Datum::text("in progress")));
    }
    let outcome = txns.client(s)?.borrow_mut().outcome(xid)?;
    Ok(outcome.map(|done| Datum::text(if done { "committed" } else { "aborted" })))
}
