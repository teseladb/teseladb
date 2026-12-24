//! The types whose values are those of another without changing them.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

use crate::forms::{Form, PgCast};
use crate::lsyscache::{
    get_base_type, get_element_type, type_is_enum, type_is_multirange, type_is_range,
    type_is_rowtype,
};

/// The values of `castcontext`: in any expression.
pub const COERCION_CODE_IMPLICIT: u8 = b'i';
/// In an assignment too.
pub const COERCION_CODE_ASSIGNMENT: u8 = b'a';
/// Only when it is written.
pub const COERCION_CODE_EXPLICIT: u8 = b'e';
/// The values of `castmethod`: a function.
pub const COERCION_METHOD_FUNCTION: u8 = b'f';
/// Nothing, since the values are the same.
pub const COERCION_METHOD_BINARY: u8 = b'b';
/// The text of the value.
pub const COERCION_METHOD_INOUT: u8 = b'i';

/// Whether a value of a type is one of another as it is.
pub fn is_binary_coercible(s: &mut Session, from: Oid, to: Oid) -> SqlResult<bool> {
    coercible_cast(s, from, to).map(|c| c.is_some())
}

/// The same, with the cast that says so; the invalid identifier when no cast is needed.
pub fn coercible_cast(s: &mut Session, from: Oid, to: Oid) -> SqlResult<Option<Oid>> {
    const NO_CAST: Option<Oid> = Some(Oid::INVALID);
    if from == to || matches!(to, t::ANYOID | t::ANYELEMENTOID | t::ANYCOMPATIBLEOID) {
        return Ok(NO_CAST);
    }
    let from = if from.is_valid() { get_base_type(s, from)? } else { from };
    if from == to {
        return Ok(NO_CAST);
    }
    let accepted = match to {
        t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => get_element_type(s, from)?.is_valid(),
        t::ANYNONARRAYOID | t::ANYCOMPATIBLENONARRAYOID => !get_element_type(s, from)?.is_valid(),
        t::ANYENUMOID => type_is_enum(s, from)?,
        t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => type_is_range(s, from)?,
        t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => type_is_multirange(s, from)?,
        t::RECORDOID => type_is_rowtype(s, from)?,
        t::RECORDARRAYOID => {
            let element = get_element_type(s, from)?;
            element.is_valid() && type_is_rowtype(s, element)?
        }
        _ => false,
    };
    if accepted {
        return Ok(NO_CAST);
    }
    let row = s.lookup(CacheId::Castsourcetarget, &[from.into(), to.into()])?;
    let Some(row) = row else { return Ok(None) };
    let cast = PgCast::of(&row)?;
    let same =
        cast.castmethod == COERCION_METHOD_BINARY && cast.castcontext == COERCION_CODE_IMPLICIT;
    Ok(same.then_some(cast.oid))
}
