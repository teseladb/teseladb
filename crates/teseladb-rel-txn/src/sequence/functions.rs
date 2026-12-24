//! Translated from src/backend/commands/sequence.c of the reference (see NOTICE): the functions of the sequences.

use teseladb_range::rows::sequence::State;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::record::{Record, bless, layouts};
use teseladb_rel_core::{
    Attribute, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};

use super::{Sequences, allowed, is_other_temp, last, next, open, options, read, require, set};
use crate::service::Txns;

type Answer = SqlResult<Option<Datum>>;

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("nextval_oid", nextval),
    ("currval_oid", currval),
    ("lastval", lastval),
    ("setval_oid", setval),
    ("setval3_oid", setval3),
    ("pg_sequence_parameters", parameters),
    ("pg_get_sequence_data", data),
    ("pg_sequence_last_value", last_value),
];

fn not_ready(message: String) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
}

fn nextval(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    next(&txns, s, call.arg_oid(0)?, true).map(|n| Some(n.into()))
}

fn currval(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    let (rel, known) = open(&txns, s, call.arg_oid(0)?)?;
    require(s, &rel, "SELECT, USAGE")?;
    let undefined =
        || format!("currval of sequence \"{}\" is not yet defined in this session", rel.name);
    let last = known.last.ok_or_else(|| not_ready(undefined()))?;
    Ok(Some(last.into()))
}

fn lastval(s: &mut Session, _: &mut FnCall<'_>) -> Answer {
    let undefined = || not_ready("lastval is not yet defined in this session".to_string());
    let sequence = s.slot::<Sequences>().last_used.ok_or_else(undefined)?;
    // Someone may have dropped it since then.
    s.catalog().relation(s, sequence)?.ok_or_else(undefined)?;
    let txns = Txns::of(s)?;
    let (rel, known) = open(&txns, s, sequence)?;
    require(s, &rel, "SELECT, USAGE")?;
    Ok(Some(known.last.ok_or_else(undefined)?.into()))
}

fn setval(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    let value = call.arg_i64(1)?;
    set(&txns, s, call.arg_oid(0)?, State { value, called: true }, true)?;
    Ok(Some(value.into()))
}

fn setval3(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let txns = Txns::of(s)?;
    let (value, called) = (call.arg_i64(1)?, call.arg_bool(2)?);
    set(&txns, s, call.arg_oid(0)?, State { value, called }, true)?;
    Ok(Some(value.into()))
}

/// A row of these columns.
pub(crate) fn record(s: &mut Session, columns: &[(&str, Oid)], row: Vec<Option<Datum>>) -> Answer {
    let attributes =
        columns.iter().map(|(name, type_oid)| Attribute::new(name, *type_oid, -1, Oid(0)));
    let desc = bless(s, &TupleDesc { attributes: attributes.collect(), ..TupleDesc::default() });
    let layouts = layouts(s, &desc)?;
    Record::new(&desc, Row(row)).to_datum(&layouts).map(Some)
}

fn parameters(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let sequence = call.arg_oid(0)?;
    if !allowed(s, sequence, "SELECT, UPDATE, USAGE")? {
        let rel = s.catalog().relation(s, sequence)?;
        let name = rel.map_or_else(|| "(null)".to_string(), |r| r.name.clone());
        let message = format!("permission denied for sequence {name}");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let (o, cache, type_oid) = options(s, sequence)?;
    let columns = [
        ("start_value", pg_type::INT8OID),
        ("minimum_value", pg_type::INT8OID),
        ("maximum_value", pg_type::INT8OID),
        ("increment", pg_type::INT8OID),
        ("cycle_option", pg_type::BOOLOID),
        ("cache_size", pg_type::INT8OID),
        ("data_type", pg_type::OIDOID),
    ];
    let row = vec![
        Some(o.start.into()),
        Some(o.min.into()),
        Some(o.max.into()),
        Some(o.increment.into()),
        Some(o.cycle.into()),
        Some(cache.into()),
        Some(type_oid.into()),
    ];
    record(s, &columns, row)
}

/// Where a sequence is, all null when there is none that the user may read. It has no place in a log to tell.
fn data(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let sequence = call.arg_oid(0)?;
    let columns = [
        ("last_value", pg_type::INT8OID),
        ("is_called", pg_type::BOOLOID),
        ("page_lsn", pg_type::PG_LSNOID),
    ];
    let rel = s.catalog().relation(s, sequence)?;
    let mut row = vec![None; columns.len()];
    if let Some(rel) = rel.filter(|r| r.kind == pg_class::RELKIND_SEQUENCE)
        && allowed(s, sequence, "SELECT")?
        && !is_other_temp(s, &rel)?
    {
        let txns = Txns::of(s)?;
        let (state, _) = read(&txns, s, &rel)?;
        row = vec![Some(state.value.into()), Some(state.called.into()), Some(Datum::Int8(0))];
    }
    record(s, &columns, row)
}

fn last_value(s: &mut Session, call: &mut FnCall<'_>) -> Answer {
    let sequence = call.arg_oid(0)?;
    let txns = Txns::of(s)?;
    let (rel, _) = open(&txns, s, sequence)?;
    if !allowed(s, sequence, "SELECT, USAGE")? || is_other_temp(s, &rel)? {
        return Ok(None);
    }
    let (state, _) = last(&txns, s, sequence)?;
    Ok(state.called.then(|| state.value.into()))
}
