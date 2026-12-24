//! Translated from utils/cache/lsyscache.c of the reference (see NOTICE).
//!
//! One question about an object at a time, with the names of the reference. What is not there answers as the reference
//! does: the invalid identifier, zero, `None` or the error of a failed lookup.

mod format_type;
mod functions;
mod objects;
mod operators;
mod relations;
mod statistics;
mod types;

use std::rc::Rc;

use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult};

use crate::forms::Form;

pub use format_type::{
    format_type, format_type_be, format_type_be_qualified, format_type_extended,
};
pub use functions::*;
pub use objects::*;
pub use operators::*;
pub use relations::*;
pub use statistics::*;
pub use teseladb_rel_core::quote::{quote_identifier, quote_qualified_identifier};
pub use types::*;

/// A row of a cache whose key is an identifier.
fn row(s: &mut Session, cache: CacheId, oid: Oid) -> SqlResult<Option<Rc<Row>>> {
    s.lookup(cache, &[oid.into()])
}

/// The same with a field for each column.
fn find<F: Form>(s: &mut Session, cache: CacheId, oid: Oid) -> SqlResult<Option<F>> {
    row(s, cache, oid)?.map(|r| F::of(&r)).transpose()
}

/// The same when it has to be there; `what` is how the message calls it.
fn need<F: Form>(s: &mut Session, cache: CacheId, oid: Oid, what: &str) -> SqlResult<F> {
    find(s, cache, oid)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for {what} {oid}")))
}

/// One column of the row, or its default.
fn column<T: Default>(
    s: &mut Session,
    cache: CacheId,
    oid: Oid,
    get: impl FnOnce(&Row) -> SqlResult<T>,
) -> SqlResult<T> {
    row(s, cache, oid)?.map_or_else(|| Ok(T::default()), |r| get(&r))
}

/// The identifier of the row of a cache with these keys: it is the first column of all the catalogs that have one.
pub fn get_oid(s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Oid> {
    s.lookup(cache, keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(1))
}

#[cfg(test)]
mod tests;
