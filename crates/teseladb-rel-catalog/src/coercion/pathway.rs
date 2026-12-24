//! Translated from the search of a conversion in parser/parse_coerce.c of the reference, with the inheritance of types of
//! catalog/pg_inherits.c (see NOTICE).

use crate::forms::{Form, PgCast};
use crate::lsyscache::{
    get_base_type, get_element_type, get_typ_typrelid, get_type, get_type_category_preferred,
    is_true_array,
};
use crate::typcache::{
    COERCION_CODE_ASSIGNMENT, COERCION_CODE_EXPLICIT, COERCION_CODE_IMPLICIT,
    COERCION_METHOD_BINARY, COERCION_METHOD_FUNCTION, COERCION_METHOD_INOUT,
};
use teseladb_rel_core::ids::{pg_class, pg_inherits, pg_type as t};
use teseladb_rel_core::{CacheId, HashSet, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::CoercionContext;

use super::generic::{check_generic_type_consistency, is_polymorphic};

/// How a value becomes one of another type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoercionPath {
    /// It is the same value.
    Relabel,
    /// A function makes it.
    Function(Oid),
    /// Each element of the array is converted.
    Array,
    /// Its text is read again.
    ViaIo,
}

/// The relation of a composite type or of a domain over one; the invalid identifier for another type.
pub fn type_or_domain_relid(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let base = get_base_type(s, type_oid)?;
    get_typ_typrelid(s, base)
}

/// Whether a type has the columns of a relation, or is a domain over one that has.
pub fn is_complex(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    type_or_domain_relid(s, oid).map(Oid::is_valid)
}

/// Whether a type is an array of rows.
pub fn is_complex_array(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    let element = get_element_type(s, oid)?;
    Ok(element.is_valid() && is_complex(s, element)?)
}

/// Whether the rows of a type are of a table that inherits from that of another.
pub fn type_inherits_from(s: &mut Session, sub: Oid, sup: Oid) -> SqlResult<bool> {
    let sub = type_or_domain_relid(s, sub)?;
    if !sub.is_valid() {
        return Ok(false);
    }
    let sup = get_typ_typrelid(s, sup)?;
    if !sup.is_valid() {
        return Ok(false);
    }
    let parent = s.lookup(CacheId::Reloid, &[sup.into()])?;
    if !parent.map_or(Ok(false), |r| r.bool(pg_class::RELHASSUBCLASS))? {
        return Ok(false);
    }
    let mut visited: HashSet<Oid> = HashSet::default();
    let mut queue = vec![sub];
    let mut next = 0;
    while let Some(relation) = queue.get(next).copied() {
        next += 1;
        if !visited.insert(relation) {
            continue;
        }
        let filter = [(pg_inherits::INHRELID, relation.into())];
        for row in s.catalog().scan(s, pg_inherits::INHERITS_RELATION_ID, &filter)? {
            let parent = row.oid(pg_inherits::INHPARENT)?;
            if parent == sup {
                return Ok(true);
            }
            queue.push(parent);
        }
    }
    Ok(false)
}

/// Whether the rows of a type are of a table made `OF` another type.
pub fn type_is_of_typed_table(s: &mut Session, table: Oid, of: Oid) -> SqlResult<bool> {
    let relation = type_or_domain_relid(s, table)?;
    if !relation.is_valid() {
        return Ok(false);
    }
    let Some(row) = s.lookup(CacheId::Reloid, &[relation.into()])? else {
        let message = format!("cache lookup failed for relation {relation}");
        return Err(SqlError::internal(message));
    };
    Ok(row.oid(pg_class::RELOFTYPE)? == of)
}

/// Whether values of some types can be converted to others in a context. The polymorphic ones among those have to agree.
pub fn can_coerce_types(
    s: &mut Session,
    from: &[Oid],
    to: &[Oid],
    context: CoercionContext,
) -> SqlResult<bool> {
    let mut generic = false;
    for (from, to) in from.iter().copied().zip(to.iter().copied()) {
        if from == to {
            continue;
        }
        if from == t::INTERNALOID || to == t::INTERNALOID {
            return Ok(false);
        }
        if to == t::ANYOID {
            continue;
        }
        if is_polymorphic(to) {
            generic = true;
            continue;
        }
        // A constant without a type can be of any.
        let possible = from == t::UNKNOWNOID
            || find_coercion_pathway(s, to, from, context)?.is_some()
            || (from == t::RECORDOID && is_complex(s, to)?)
            || (to == t::RECORDOID && is_complex(s, from)?)
            || (to == t::RECORDARRAYOID && is_complex_array(s, from)?)
            || type_inherits_from(s, from, to)?
            || type_is_of_typed_table(s, from, to)?;
        if !possible {
            return Ok(false);
        }
    }
    Ok(!generic || check_generic_type_consistency(s, from, to)?)
}

/// The same for one type.
pub fn can_coerce_type(
    s: &mut Session,
    from: Oid,
    to: Oid,
    context: CoercionContext,
) -> SqlResult<bool> {
    can_coerce_types(s, &[from], &[to], context)
}

/// The category of a type.
pub fn type_category(s: &mut Session, oid: Oid) -> SqlResult<u8> {
    get_type_category_preferred(s, oid).map(|(category, _)| category)
}

/// The category of [`is_preferred_type`] that stands for any.
pub const ANY_CATEGORY: u8 = 0;

/// Whether a type is the preferred one of a category, or of its own with [`ANY_CATEGORY`].
pub fn is_preferred_type(s: &mut Session, category: u8, oid: Oid) -> SqlResult<bool> {
    let (own, preferred) = get_type_category_preferred(s, oid)?;
    Ok(preferred && (category == own || category == ANY_CATEGORY))
}

fn written_path(cast: &PgCast, context: CoercionContext) -> SqlResult<Option<CoercionPath>> {
    let needed = match cast.castcontext {
        COERCION_CODE_IMPLICIT => CoercionContext::CoercionImplicit,
        COERCION_CODE_ASSIGNMENT => CoercionContext::CoercionAssignment,
        COERCION_CODE_EXPLICIT => CoercionContext::CoercionExplicit,
        other => return Err(SqlError::internal(format!("unrecognized castcontext: {other}"))),
    };
    if context < needed {
        return Ok(None);
    }
    match cast.castmethod {
        COERCION_METHOD_FUNCTION => Ok(Some(CoercionPath::Function(cast.castfunc))),
        COERCION_METHOD_INOUT => Ok(Some(CoercionPath::ViaIo)),
        COERCION_METHOD_BINARY => Ok(Some(CoercionPath::Relabel)),
        other => Err(SqlError::internal(format!("unrecognized castmethod: {other}"))),
    }
}

/// The way between two types that have no cast of their own.
fn unwritten_path(
    s: &mut Session,
    to: Oid,
    from: Oid,
    context: CoercionContext,
) -> SqlResult<Option<CoercionPath>> {
    // The vectors of the catalogs would take what has to go to an array.
    if to != t::OIDVECTOROID && to != t::INT2VECTOROID {
        let (to, from) = (get_element_type(s, to)?, get_element_type(s, from)?);
        if to.is_valid()
            && from.is_valid()
            && find_coercion_pathway(s, to, from, context)?.is_some()
        {
            return Ok(Some(CoercionPath::Array));
        }
    }
    let of_text = (context >= CoercionContext::CoercionAssignment
        && type_category(s, to)? == t::TYPCATEGORY_STRING)
        || (context >= CoercionContext::CoercionExplicit
            && type_category(s, from)? == t::TYPCATEGORY_STRING);
    Ok(of_text.then_some(CoercionPath::ViaIo))
}

/// How a value of a type is converted to another in a context, if it can be.
pub fn find_coercion_pathway(
    s: &mut Session,
    to: Oid,
    from: Oid,
    context: CoercionContext,
) -> SqlResult<Option<CoercionPath>> {
    let from = if from.is_valid() { get_base_type(s, from)? } else { from };
    let to = if to.is_valid() { get_base_type(s, to)? } else { to };
    if from == to {
        return Ok(Some(CoercionPath::Relabel));
    }
    if from == t::INTERNALOID || to == t::INTERNALOID {
        return Ok(None);
    }
    let found = match s.lookup(CacheId::Castsourcetarget, &[from.into(), to.into()])? {
        Some(row) => written_path(&PgCast::of(&row)?, context)?,
        None => unwritten_path(s, to, from, context)?,
    };
    // An assignment of a procedural language goes through the text when there is no other way.
    let last = (context == CoercionContext::CoercionPlpgsql).then_some(CoercionPath::ViaIo);
    Ok(found.or(last))
}

/// How a value gets the modifier of its type, if the type has a function for it.
pub fn find_typmod_coercion_function(
    s: &mut Session,
    type_oid: Oid,
) -> SqlResult<Option<CoercionPath>> {
    let form = get_type(s, type_oid)?;
    let array = is_true_array(&form);
    let of = if array { form.typelem } else { type_oid };
    let Some(row) = s.lookup(CacheId::Castsourcetarget, &[of.into(), of.into()])? else {
        return Ok(None);
    };
    let function = PgCast::of(&row)?.castfunc;
    let path = if array { CoercionPath::Array } else { CoercionPath::Function(function) };
    Ok(function.is_valid().then_some(path))
}
