//! Translated from transformSQLValueFunction of parser/parse_expr.c, anytime_typmod_check of utils/adt/date.c and
//! anytimestamp_typmod_check of utils/adt/timestamp.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{SQLValueFunction, SQLValueFunctionOp};

/// The most decimals of a second.
const MAX_PRECISION: i32 = 6;

fn precision(s: &Session, name: &str, zone: &str, typmod: i32) -> SqlResult<i32> {
    let code = states::INVALID_PARAMETER_VALUE;
    if typmod < 0 {
        let message = format!("{name}({typmod}){zone} precision must not be negative");
        return Err(SqlError::new(code, message));
    }
    if typmod > MAX_PRECISION {
        let message =
            format!("{name}({typmod}){zone} precision reduced to maximum allowed, {MAX_PRECISION}");
        s.notice(SqlError::message(Severity::Warning, code, message));
        return Ok(MAX_PRECISION);
    }
    Ok(typmod)
}

pub(super) fn transform_value_function(
    s: &Session,
    mut f: SQLValueFunction,
) -> SqlResult<SQLValueFunction> {
    use SQLValueFunctionOp::*;
    let zone = " WITH TIME ZONE";
    f.type_ = match f.op {
        SvfopCurrentDate => t::DATEOID,
        SvfopCurrentTime | SvfopCurrentTimeN => t::TIMETZOID,
        SvfopCurrentTimestamp | SvfopCurrentTimestampN => t::TIMESTAMPTZOID,
        SvfopLocaltime | SvfopLocaltimeN => t::TIMEOID,
        SvfopLocaltimestamp | SvfopLocaltimestampN => t::TIMESTAMPOID,
        SvfopCurrentRole | SvfopCurrentUser | SvfopUser | SvfopSessionUser
        | SvfopCurrentCatalog | SvfopCurrentSchema => t::NAMEOID,
    };
    f.typmod = match f.op {
        SvfopCurrentTimeN => precision(s, "TIME", zone, f.typmod)?,
        SvfopCurrentTimestampN => precision(s, "TIMESTAMP", zone, f.typmod)?,
        SvfopLocaltimeN => precision(s, "TIME", "", f.typmod)?,
        SvfopLocaltimestampN => precision(s, "TIMESTAMP", "", f.typmod)?,
        _ => f.typmod,
    };
    Ok(f)
}
