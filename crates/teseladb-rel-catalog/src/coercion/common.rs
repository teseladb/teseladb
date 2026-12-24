//! Translated from the choice of a common type in parser/parse_coerce.c of the reference (see NOTICE), for types without
//! their expressions.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::CoercionContext;

use super::pathway::can_coerce_type;
use crate::lsyscache::{format_type_be, get_base_type, get_type_category_preferred};

const IMPLICIT: CoercionContext = CoercionContext::CoercionImplicit;

/// The type chosen among some, and the first of them it was taken from.
pub struct Choice {
    /// The type.
    pub oid: Oid,
    /// The place of that type.
    pub from: usize,
}

/// Two types of different categories: the one chosen so far, and another with its place in the list.
pub struct Unmatched(pub Oid, pub Oid, pub usize);

/// Chooses a type to which the others may be converted. The first ones count more when there is doubt.
pub fn choose_common_type(s: &mut Session, types: &[Oid]) -> SqlResult<Result<Choice, Unmatched>> {
    let first = types.first().copied().unwrap_or(t::UNKNOWNOID);
    let same = types.iter().take_while(|oid| **oid == first).count();
    // Only when all are of a domain is the result of it: otherwise their base types are compared.
    if first != t::UNKNOWNOID && same == types.len() {
        return Ok(Ok(Choice { oid: first, from: 0 }));
    }
    let mut chosen = Choice { oid: get_base_type(s, first)?, from: 0 };
    let (mut category, mut preferred) = get_type_category_preferred(s, chosen.oid)?;
    for (from, oid) in types.iter().enumerate().skip(1) {
        let oid = get_base_type(s, *oid)?;
        if oid == t::UNKNOWNOID || oid == chosen.oid {
            continue;
        }
        let (other, other_preferred) = get_type_category_preferred(s, oid)?;
        let takes = if chosen.oid == t::UNKNOWNOID {
            true
        } else if other != category {
            return Ok(Err(Unmatched(chosen.oid, oid, from)));
        } else {
            !preferred
                && can_coerce_type(s, chosen.oid, oid, IMPLICIT)?
                && !can_coerce_type(s, oid, chosen.oid, IMPLICIT)?
        };
        if takes {
            chosen = Choice { oid, from };
            (category, preferred) = (other, other_preferred);
        }
    }
    // Constants without a type are texts.
    if chosen.oid == t::UNKNOWNOID {
        chosen.oid = t::TEXTOID;
    }
    Ok(Ok(chosen))
}

/// The error of two types that cannot be matched. `what` is what they are of.
pub fn unmatched_types(s: &mut Session, what: &str, pair: &Unmatched) -> SqlResult<SqlError> {
    let (one, other) = (format_type_be(s, pair.0)?, format_type_be(s, pair.1)?);
    let message = format!("{what} types {one} and {other} cannot be matched");
    Ok(SqlError::new(states::DATATYPE_MISMATCH, message))
}

/// The common type of the arguments of a function.
pub fn common_type_from_oids(
    s: &mut Session,
    types: &[Oid],
    missing_ok: bool,
) -> SqlResult<Option<Oid>> {
    match choose_common_type(s, types)? {
        Ok(chosen) => Ok(Some(chosen.oid)),
        Err(_) if missing_ok => Ok(None),
        Err(pair) => Err(unmatched_types(s, "argument", &pair)?),
    }
}

/// Whether values of some types can be converted to another.
pub fn verify_common_type_from_oids(
    s: &mut Session,
    common: Oid,
    types: &[Oid],
) -> SqlResult<bool> {
    for oid in types {
        if !can_coerce_type(s, *oid, common, IMPLICIT)? {
            return Ok(false);
        }
    }
    Ok(true)
}
