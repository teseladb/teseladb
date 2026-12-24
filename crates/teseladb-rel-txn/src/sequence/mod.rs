//! Translated from src/backend/commands/sequence.c of the reference (see NOTICE): the numbers a session takes from the
//! sequences (033 FR-014). They are outside the transactions: what is undone does not give them back. The statements that
//! make and change a sequence are of 031.

pub mod functions;

use std::rc::Rc;

use teseladb_keys::rel::COUNTERS;
use teseladb_range::rows::sequence::{Options, State};
use teseladb_rel_core::ids::{CacheId, pg_class, pg_sequence};
use teseladb_rel_core::{
    Datum, HashMap, Oid, Relation, Session, SqlError, SqlResult, functions as f, states,
};
use teseladb_rel_store::table::{space_of, storage_of};

use crate::service::Txns;

/// What a session knows of a sequence.
#[derive(Clone, Copy, Debug, Default)]
struct Known {
    /// The storage it was read from: another one is another sequence, though `currval` stays.
    storage: Oid,
    /// The last number given; `None` before the first.
    last: Option<i64>,
    /// The last number taken for the session.
    cached: i64,
    increment: i64,
}

/// What a session knows of the sequences.
#[derive(Default)]
struct Sequences {
    known: HashMap<Oid, Known>,
    /// The one of `lastval`.
    last_used: Option<Oid>,
}

/// Forgets the numbers of the session (`DISCARD SEQUENCES`).
pub fn reset(s: &mut Session) {
    *s.slot::<Sequences>() = Sequences::default();
}

/// Opens a sequence, locked until the end of the transaction, and what the session knows of it.
fn open(txns: &Txns, s: &mut Session, sequence: Oid) -> SqlResult<(Rc<Relation>, Known)> {
    txns.lock_sequence(s, sequence)?;
    let rel = s.relation(sequence)?;
    if rel.kind != pg_class::RELKIND_SEQUENCE {
        let message = format!("\"{}\" is not a sequence", rel.name);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let storage = storage_of(&rel)?;
    let known = s.slot::<Sequences>().known.entry(sequence).or_default();
    if known.storage != storage {
        known.storage = storage;
        known.cached = known.last.unwrap_or(0);
    }
    Ok((rel, *known))
}

/// Whether the user has any of some privileges, written as `has_sequence_privilege` takes them.
fn allowed(s: &mut Session, sequence: Oid, privileges: &str) -> SqlResult<bool> {
    let args = [Some(s.user.into()), Some(sequence.into()), Some(Datum::text(privileges))];
    let answer = s.call(f::F_HAS_SEQUENCE_PRIVILEGE_OID_OID_TEXT, Oid::INVALID, &args)?;
    Ok(answer == Some(Datum::Bool(true)))
}

fn require(s: &mut Session, rel: &Relation, privileges: &str) -> SqlResult<()> {
    if allowed(s, rel.oid, privileges)? {
        return Ok(());
    }
    let message = format!("permission denied for sequence {}", rel.name);
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message))
}

/// Whether it is of the temporary objects of another session.
fn is_other_temp(s: &mut Session, rel: &Relation) -> SqlResult<bool> {
    if rel.persistence != pg_class::RELPERSISTENCE_TEMP {
        return Ok(false);
    }
    let args = [Some(rel.namespace.into())];
    Ok(s.call(f::F_PG_IS_OTHER_TEMP_SCHEMA, Oid::INVALID, &args)? == Some(Datum::Bool(true)))
}

/// Fails in a transaction that only reads, unless the sequence is a temporary one of the session.
fn writes(txns: &Txns, s: &mut Session, rel: &Relation, what: &str) -> SqlResult<()> {
    if !txns.modes(s)?.1 {
        return Ok(());
    }
    if rel.persistence == pg_class::RELPERSISTENCE_TEMP && !is_other_temp(s, rel)? {
        return Ok(());
    }
    let message = format!("cannot execute {what} in a read-only transaction");
    Err(SqlError::new(states::READ_ONLY_SQL_TRANSACTION, message))
}

/// The options of a sequence, its cache and its type, from `pg_sequence`.
fn options(s: &mut Session, sequence: Oid) -> SqlResult<(Options, i64, Oid)> {
    let row = s.lookup(CacheId::Seqrelid, &[sequence.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for sequence {sequence}"))
    })?;
    let number = |column| {
        let missing = || SqlError::internal(format!("null in the row of the sequence {sequence}"));
        row.get(column).ok_or_else(missing)?.as_i64()
    };
    let options = Options {
        start: number(pg_sequence::SEQSTART)?,
        increment: number(pg_sequence::SEQINCREMENT)?,
        min: number(pg_sequence::SEQMIN)?,
        max: number(pg_sequence::SEQMAX)?,
        cycle: row.bool(pg_sequence::SEQCYCLE)?,
    };
    Ok((options, number(pg_sequence::SEQCACHE)?, row.oid(pg_sequence::SEQTYPID)?))
}

/// The key of the numbers of a sequence.
fn key(s: &mut Session, rel: &Relation) -> SqlResult<Vec<u8>> {
    Ok(space_of(s, rel)?.part(COUNTERS))
}

/// The next number of a sequence.
///
/// # Errors
///
/// It has no more, or the user may not take them when `check` says to look at it.
pub fn next(txns: &Txns, s: &mut Session, sequence: Oid, check: bool) -> SqlResult<i64> {
    let (rel, known) = open(txns, s, sequence)?;
    if check {
        require(s, &rel, "USAGE, UPDATE")?;
    }
    writes(txns, s, &rel, "nextval()")?;
    if let Some(last) = known.last.filter(|last| *last != known.cached) {
        let next = last + known.increment;
        return Ok(gave(s, sequence, Known { last: Some(next), ..known }, next));
    }
    let (options, cache, _) = options(s, sequence)?;
    let key = key(s, &rel)?;
    let cache = u32::try_from(cache).unwrap_or(u32::MAX);
    let taken = txns.client(s)?.borrow().numbers(&key, options, cache)?;
    let Some((first, cached)) = taken else {
        let (end, value) = match options.increment > 0 {
            true => ("maximum", options.max),
            false => ("minimum", options.min),
        };
        let message =
            format!("nextval: reached {end} value of sequence \"{}\" ({value})", rel.name);
        return Err(SqlError::new(states::SEQUENCE_GENERATOR_LIMIT_EXCEEDED, message));
    };
    let known = Known { last: Some(first), cached, increment: options.increment, ..known };
    Ok(gave(s, sequence, known, first))
}

/// Notes a number given.
fn gave(s: &mut Session, sequence: Oid, known: Known, number: i64) -> i64 {
    let sequences = s.slot::<Sequences>();
    sequences.known.insert(sequence, known);
    sequences.last_used = Some(sequence);
    number
}

/// Sets a sequence.
///
/// # Errors
///
/// The number is not one of the sequence, or the user may not change it when `check` says to look at it.
pub fn set(txns: &Txns, s: &mut Session, sequence: Oid, to: State, check: bool) -> SqlResult<()> {
    let (rel, mut known) = open(txns, s, sequence)?;
    if check {
        require(s, &rel, "UPDATE")?;
    }
    let (Options { min, max, .. }, ..) = options(s, sequence)?;
    writes(txns, s, &rel, "setval()")?;
    if !(min..=max).contains(&to.value) {
        let message = format!(
            "setval: value {} is out of bounds for sequence \"{}\" ({min}..{max})",
            to.value, rel.name
        );
        return Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message));
    }
    if to.called {
        known.last = Some(to.value);
    }
    known.cached = known.last.unwrap_or(0);
    s.slot::<Sequences>().known.insert(sequence, known);
    let key = key(s, &rel)?;
    txns.client(s)?.borrow().set_number(&key, to)
}

/// Where a sequence is, and how many numbers it can give before it writes in the log again.
pub fn last(txns: &Txns, s: &mut Session, sequence: Oid) -> SqlResult<(State, i64)> {
    let (rel, _) = open(txns, s, sequence)?;
    read(txns, s, &rel)
}

fn read(txns: &Txns, s: &mut Session, rel: &Relation) -> SqlResult<(State, i64)> {
    let key = key(s, rel)?;
    let (state, left) = txns.client(s)?.borrow().last_number(&key)?;
    match state {
        Some(state) => Ok((state, left)),
        None => Ok((State { value: options(s, rel.oid)?.0.start, called: false }, 0)),
    }
}
