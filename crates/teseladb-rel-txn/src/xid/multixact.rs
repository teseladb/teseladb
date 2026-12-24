//! Translated from src/backend/utils/adt/multixactfuncs.c of the reference (see NOTICE). Those that share a row are all in
//! it (033 FR-004), so nobody ever takes one of these numbers, and the answers are those of a cluster that has none.

use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::functions::F_PG_HAS_ROLE_OID_OID_TEXT;
use teseladb_rel_core::ids::{pg_authid, pg_type};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use crate::sequence::functions::record;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] =
    &[("pg_get_multixact_members", members), ("pg_get_multixact_stats", stats)];

/// `FirstMultiXactId`: the oldest there is and the next one.
const FIRST: u32 = 1;

fn members(_: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let id = call.arg_oid(0)?.0;
    if id < FIRST {
        let message = format!("invalid MultiXactId: {id}");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    // Of the numbers, which go round, half are before each one.
    let before = id.wrapping_sub(FIRST).cast_signed() < 0;
    let why = if before { "does no longer exist" } else { "has not been created yet" };
    Err(SqlError::internal(format!("MultiXactId {id} {why} -- apparent wraparound")))
}

fn stats(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let reader = Oid(pg_authid::ROLE_PG_READ_ALL_STATS.unsigned_abs());
    let args = [Datum::Oid(s.user), Datum::Oid(reader), Datum::text("USAGE")].map(Some);
    let may = s.call(F_PG_HAS_ROLE_OID_OID_TEXT, Oid(0), &args)?;
    let row = match may {
        Some(Datum::Bool(true)) => vec![
            Some(Datum::Int8(0)),
            Some(Datum::Int8(0)),
            Some(Datum::Int8(0)),
            Some(Datum::Oid(Oid(FIRST))),
        ],
        _ => vec![None; 4],
    };
    let columns = [
        ("num_mxids", pg_type::INT8OID),
        ("num_members", pg_type::INT8OID),
        ("members_size", pg_type::INT8OID),
        ("oldest_multixact", pg_type::XIDOID),
    ];
    record(s, &columns, row)
}
