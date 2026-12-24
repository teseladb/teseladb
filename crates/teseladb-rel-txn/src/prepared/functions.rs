//! Translated from src/backend/access/transam/twophase.c of the reference (see NOTICE): `pg_prepared_xacts`.

use teseladb_hlc::Hlc;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::ids::{CacheId, pg_authid};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlResult};

use super::list;
use crate::service::Txns;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[("pg_prepared_xact", prepared_xact)];

/// The milliseconds from the start of the clock to 2000-01-01 UTC.
const EPOCH_MS: i64 = 946_684_800_000;

/// A mark as `timestamptz` keeps it.
pub(super) fn timestamp(at: Hlc) -> i64 {
    (at.physical.cast_signed() - EPOCH_MS) * 1_000
}

pub(super) fn is_superuser(s: &mut Session) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Authoid, &[s.user.into()])?;
    row.map_or(Ok(false), |r| r.bool(pg_authid::ROLSUPER))
}

fn prepared_xact(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let txns = Txns::of(s)?;
    let row = |(xid, p): (u64, teseladb_range::rows::record::Prepared)| {
        Row(vec![
            Some(Datum::Oid(Oid(xid as u32))),
            Some(Datum::text(p.gid)),
            Some(Datum::Int8(p.at)),
            Some(Datum::Oid(Oid(p.owner))),
            Some(Datum::Oid(Oid(p.database))),
        ])
    };
    call.state.set.rows = Some(list(txns.cluster())?.into_iter().map(row).collect());
    Ok(None)
}
