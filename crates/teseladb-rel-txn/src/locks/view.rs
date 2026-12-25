//! Translated from src/backend/utils/adt/lockfuncs.c and waitfuncs.c of the reference (see NOTICE): the locks and who
//! waits for whom, as `pg_locks` and its functions tell it (033 FR-017).

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

use super::node::{Owner, PREPARED};
use super::{EXCLUSIVE, Object, SHARE_UPDATE_EXCLUSIVE, conflict, mode_name};
use crate::deadlock::{Blocker, SessionView, Wait};
use crate::port::Cluster;
use crate::prepared;
use crate::service::Txns;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_lock_status", lock_status),
    ("pg_blocking_pids", blocking_pids),
    ("pg_safe_snapshot_blocking_pids", safe_snapshot_blocking_pids),
    ("pg_isolation_test_session_is_blocked", session_is_blocked),
];

/// The milliseconds from the start of the clock to 2000-01-01 UTC.
pub(crate) const EPOCH_MS: i64 = 946_684_800_000;
/// The columns of `pg_locks`.
const COLUMNS: usize = 16;

/// The numbers of a transaction of 64 bits as `xid` keeps them: the low half.
fn xid(xid: u64) -> Datum {
    Datum::Oid(Oid(xid as u32))
}

fn virtual_xid((place, n): (i32, u32)) -> Datum {
    Datum::text(format!("{place}/{n}"))
}

/// A row of `pg_locks`. `since_ms` is of one that waits.
fn row(object: Object, of: &SessionView, mode: u8, since_ms: Option<u64>) -> Row {
    let mut row = vec![None; COLUMNS];
    row[0] = Some(Datum::text(object.kind()));
    match object {
        Object::Relation { database, relation } => {
            (row[1], row[2]) = (Some(Datum::Oid(database)), Some(Datum::Oid(relation)));
        }
        Object::Advisory { database, high, low, kind } => {
            row[1] = Some(Datum::Oid(database));
            (row[7], row[8]) = (Some(Datum::Oid(Oid(high))), Some(Datum::Oid(Oid(low))));
            row[9] = Some(Datum::Int2(kind.cast_signed()));
        }
        Object::Transaction { xid: number } => row[6] = Some(xid(number)),
        Object::Virtual { xid } => row[5] = Some(virtual_xid(xid)),
    }
    row[10] = Some(virtual_xid(of.virtual_xid));
    row[11] = Some(of.pid).filter(|pid| *pid != 0).map(Datum::Int4);
    row[12] = Some(Datum::text(mode_name(mode)));
    row[13] = Some(Datum::Bool(since_ms.is_none()));
    // The weak ones and the number of its own never leave the memory of the session's node.
    let weak = matches!(object, Object::Relation { database, .. } if database != Oid(0))
        && mode < SHARE_UPDATE_EXCLUSIVE;
    let near = weak || matches!(object, Object::Virtual { .. });
    row[14] = Some(Datum::Bool(near && since_ms.is_none() && of.pid != 0));
    row[15] = since_ms.map(|ms| Datum::Int8((ms.cast_signed() - EPOCH_MS) * 1_000));
    Row(row)
}

fn lock_status(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    let sessions = txns.cluster().sessions()?;
    let mut rows = Vec::new();
    let ghost = |xid: u64| SessionView {
        session: PREPARED | xid,
        pid: 0,
        xid: Some(xid),
        virtual_xid: (-1, xid as u32),
        in_transaction: false,
        wait: None,
        schema: Vec::new(),
    };
    for (xid, _) in prepared::list(txns.cluster())? {
        rows.push(row(Object::Transaction { xid }, &ghost(xid), EXCLUSIVE, None));
    }
    for (object, owner, mode) in txns.cluster().locks()? {
        if owner.session >= PREPARED {
            rows.push(row(object, &ghost(owner.session & !PREPARED), mode, None));
            continue;
        }
        // One that is gone since then has nothing any more.
        if let Some(of) = sessions.iter().find(|v| v.session == owner.session) {
            rows.push(row(object, of, mode, None));
        }
    }
    for of in sessions.iter().filter(|v| v.in_transaction) {
        rows.push(row(Object::Virtual { xid: of.virtual_xid }, of, EXCLUSIVE, None));
        if let Some(xid) = of.xid {
            rows.push(row(Object::Transaction { xid }, of, EXCLUSIVE, None));
        }
        if let Some(w) = &of.wait {
            rows.push(row(w.object, of, w.mode, Some(w.since_ms)));
        }
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// The sessions in the way of one, by the number their clients know them by; 0 is a prepared transaction.
fn blocking(s: &mut Session, pid: i32) -> SqlResult<Vec<i32>> {
    let txns = Txns::of(s)?;
    let sessions = txns.cluster().sessions()?;
    let Some(wait) = sessions.iter().find(|v| v.pid == pid).and_then(|v| v.wait.as_ref()) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for (blocker, _) in &wait.on {
        let of = sessions.iter().find(|v| v.is(*blocker));
        if in_the_way(txns.cluster(), wait, *blocker, of)? {
            found.push(of.map_or(0, |v| v.pid));
        }
    }
    Ok(found)
}

/// Whether someone still is in the way of a wait. Who waits says for whom when it looks, and learns a little later that
/// the other one ended or released it.
fn in_the_way(
    cluster: &Rc<dyn Cluster>,
    wait: &Wait,
    blocker: Blocker,
    of: Option<&SessionView>,
) -> SqlResult<bool> {
    if let Some(older) = wait.older {
        return Ok(of.is_some_and(|v| v.works_at(older)));
    }
    let session = match (blocker, wait.object) {
        (Blocker::Xid(xid), _) => {
            return Ok(of.is_some() || prepared::list(cluster)?.iter().any(|(x, _)| *x == xid));
        }
        (Blocker::Session(_), Object::Virtual { xid }) => {
            return Ok(of.is_some_and(|v| v.in_transaction && v.virtual_xid == xid));
        }
        (Blocker::Session(_), Object::Transaction { .. }) => return Ok(of.is_some()),
        (Blocker::Session(session), _) => session,
    };
    // One that came first waits for the same.
    let asks = of.and_then(|v| v.wait.as_ref()).is_some_and(|w| w.object == wait.object);
    let holds = |(object, owner, mode): &(Object, Owner, u8)| {
        *object == wait.object && owner.session == session && conflict(*mode, wait.mode)
    };
    Ok(asks || cluster.locks()?.iter().any(holds))
}

fn pids(pids: Vec<i32>) -> Answer {
    let layout = ElementLayout::builtin(INT4OID)
        .ok_or_else(|| SqlError::internal("integer without a layout"))?;
    let values = pids.into_iter().map(|p| Some(Datum::Int4(p))).collect();
    Array::vector(INT4OID, values).to_datum(layout).map(Some)
}

fn blocking_pids(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let found = blocking(s, call.arg_i32(0)?)?;
    pids(found)
}

/// Nobody: a transaction that only reads never waits for its snapshot, which is checked when it ends.
fn safe_snapshot_blocking_pids(_: &mut Session, _: &mut FnCall<'_>) -> Answer {
    pids(Vec::new())
}

/// Whether any of some sessions is in the way of one: how the tests of several sessions know that one waits.
fn session_is_blocked(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let layout = ElementLayout::builtin(INT4OID)
        .ok_or_else(|| SqlError::internal("integer without a layout"))?;
    let interesting = Array::from_datum(call.arg(1)?, layout)?.values;
    let found = blocking(s, call.arg_i32(0)?)?;
    let is = |pid: &i32| interesting.iter().flatten().any(|d| *d == Datum::Int4(*pid));
    Ok(Some(Datum::Bool(found.iter().any(is))))
}
