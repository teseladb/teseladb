//! Translated from utils/adt/format_type.c of the reference (see NOTICE).
//!
//! The name of a type as SQL writes it.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};

use super::{find, get_namespace_name_or_temp, is_true_array, quote_qualified_identifier};
use crate::forms::PgType;
use crate::namespace;

/// The name of a type for a message.
pub fn format_type_be(s: &mut Session, type_oid: Oid) -> SqlResult<String> {
    format_type(s, type_oid, None, false)
}

/// The name of a type, always with its schema.
pub fn format_type_be_qualified(s: &mut Session, type_oid: Oid) -> SqlResult<String> {
    format_type(s, type_oid, None, true)
}

/// The name of a type that has to be there. `typmod` is `None` when nothing is known of the modifier, and -1 when there
/// is none.
pub fn format_type(
    s: &mut Session,
    type_oid: Oid,
    typmod: Option<i32>,
    qualify: bool,
) -> SqlResult<String> {
    format_type_extended(s, type_oid, typmod, qualify)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for type {type_oid}")))
}

/// The same, or `None` when there is no such type.
pub fn format_type_extended(
    s: &mut Session,
    type_oid: Oid,
    typmod: Option<i32>,
    qualify: bool,
) -> SqlResult<Option<String>> {
    let Some(mut form) = find::<PgType>(s, CacheId::Typeoid, type_oid)? else { return Ok(None) };
    // An array of fixed length, as `name`, is a type of its own.
    let is_array = is_true_array(&form) && form.typstorage != t::TYPSTORAGE_PLAIN;
    if is_array {
        let Some(element) = find::<PgType>(s, CacheId::Typeoid, form.typelem)? else {
            return Ok(None);
        };
        form = element;
    }
    let modifier = typmod.filter(|m| *m >= 0);
    let known = match form.oid {
        // Without a modifier these two are of one character, so their names have to say that this one has no limit.
        t::BITOID | t::BPCHAROID if modifier.is_none() && typmod.is_some() => None,
        t::BITOID => Some("bit"),
        t::BPCHAROID => Some("character"),
        t::BOOLOID => Some("boolean"),
        t::FLOAT4OID => Some("real"),
        t::FLOAT8OID => Some("double precision"),
        t::INT2OID => Some("smallint"),
        t::INT4OID => Some("integer"),
        t::INT8OID => Some("bigint"),
        t::NUMERICOID => Some("numeric"),
        t::INTERVALOID => Some("interval"),
        // The modifiers of these write the rest of the name.
        t::TIMEOID | t::TIMETZOID if modifier.is_some() => Some("time"),
        t::TIMEOID => Some("time without time zone"),
        t::TIMETZOID => Some("time with time zone"),
        t::TIMESTAMPOID | t::TIMESTAMPTZOID if modifier.is_some() => Some("timestamp"),
        t::TIMESTAMPOID => Some("timestamp without time zone"),
        t::TIMESTAMPTZOID => Some("timestamp with time zone"),
        t::VARBITOID => Some("bit varying"),
        t::VARCHAROID => Some("character varying"),
        t::JSONOID => Some("json"),
        _ => None,
    };
    let mut name = match known {
        Some(name) => name.to_owned(),
        None => {
            let hidden = qualify || !namespace::is_visible(s, t::TYPE_RELATION_ID, form.oid)?;
            let schema =
                if hidden { get_namespace_name_or_temp(s, form.typnamespace)? } else { None };
            quote_qualified_identifier(s, schema.as_deref(), &form.typname)
        }
    };
    // Those with one name whatever their modifier have no use for one.
    let alone = matches!(
        form.oid,
        t::BOOLOID
            | t::FLOAT4OID
            | t::FLOAT8OID
            | t::INT2OID
            | t::INT4OID
            | t::INT8OID
            | t::JSONOID
    );
    if let Some(modifier) = modifier.filter(|_| !alone) {
        name += &if form.typmodout.is_valid() {
            let text = s.call(form.typmodout, Oid::INVALID, &[Some(modifier.into())])?;
            text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))?
        } else {
            format!("({modifier})")
        };
    }
    if is_array {
        name += "[]";
    }
    Ok(Some(name))
}
