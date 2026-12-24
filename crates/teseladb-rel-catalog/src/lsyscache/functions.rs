//! The functions.

use teseladb_rel_core::ids::pg_proc as p;
use teseladb_rel_core::{CacheId, Oid, Row, Session, SqlError, SqlResult};

use super::{column, need};
use crate::forms::PgProc;

/// The row of a function that has to be there.
pub fn get_function(s: &mut Session, function: Oid) -> SqlResult<PgProc> {
    need(s, CacheId::Procoid, function, "function")
}

fn of<T>(s: &mut Session, function: Oid, get: impl FnOnce(&Row) -> SqlResult<T>) -> SqlResult<T> {
    let row = s.lookup(CacheId::Procoid, &[function.into()])?;
    let missing = || SqlError::internal(format!("cache lookup failed for function {function}"));
    get(&*row.ok_or_else(missing)?)
}

/// Its name.
pub fn get_func_name(s: &mut Session, function: Oid) -> SqlResult<Option<String>> {
    column(s, CacheId::Procoid, function, |r| r.str(p::PRONAME).map(|n| Some(n.to_owned())))
}

/// Its schema.
pub fn get_func_namespace(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Procoid, function, |r| r.oid(p::PRONAMESPACE))
}

/// The type of its result.
pub fn get_func_rettype(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    of(s, function, |r| r.oid(p::PRORETTYPE))
}

/// How many arguments it takes.
pub fn get_func_nargs(s: &mut Session, function: Oid) -> SqlResult<usize> {
    of(s, function, |r| Ok(usize::try_from(r.need(p::PRONARGS)?.as_i16()?).unwrap_or(0)))
}

/// The type of its result and those of its arguments.
pub fn get_func_signature(s: &mut Session, function: Oid) -> SqlResult<(Oid, Vec<Oid>)> {
    let function = get_function(s, function)?;
    Ok((function.prorettype, function.proargtypes.0))
}

/// The type of the elements of its last argument, if it takes any number of them.
pub fn get_func_variadictype(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    of(s, function, |r| r.oid(p::PROVARIADIC))
}

/// Whether it returns a set.
pub fn get_func_retset(s: &mut Session, function: Oid) -> SqlResult<bool> {
    of(s, function, |r| r.bool(p::PRORETSET))
}

/// Whether a null argument makes its result null.
pub fn func_strict(s: &mut Session, function: Oid) -> SqlResult<bool> {
    of(s, function, |r| r.bool(p::PROISSTRICT))
}

/// `provolatile`.
pub fn func_volatile(s: &mut Session, function: Oid) -> SqlResult<u8> {
    of(s, function, |r| r.char(p::PROVOLATILE))
}

/// `proparallel`.
pub fn func_parallel(s: &mut Session, function: Oid) -> SqlResult<u8> {
    of(s, function, |r| r.char(p::PROPARALLEL))
}

/// `prokind`.
pub fn get_func_prokind(s: &mut Session, function: Oid) -> SqlResult<u8> {
    of(s, function, |r| r.char(p::PROKIND))
}

/// Whether it tells nothing of its arguments but by its result.
pub fn get_func_leakproof(s: &mut Session, function: Oid) -> SqlResult<bool> {
    of(s, function, |r| r.bool(p::PROLEAKPROOF))
}

/// The function that helps the planner with it.
pub fn get_func_support(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Procoid, function, |r| r.oid(p::PROSUPPORT))
}
