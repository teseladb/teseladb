//! Translated from utils/cache/typcache.c of the reference (see NOTICE), with the search of the default class of a type of
//! commands/indexcmds.c and the types that are the same in memory of parser/parse_coerce.c.
//!
//! What the types can do: their equality, their order, their hash and what is in the containers.

mod coercible;
mod contents;

use std::rc::Rc;

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_am, pg_opclass, pg_type as t};
use teseladb_rel_core::{CacheId, HashMap, Oid, Session, SqlError, SqlResult, TupleDesc, states};

use crate::forms::{Form, PgOpclass, PgType};
use crate::known;
use crate::lsyscache::{
    format_type_be, get_base_element_type, get_base_type, get_opclass_family,
    get_opclass_input_type, get_opfamily_member, get_opfamily_proc, get_range_subtype,
};

pub use coercible::*;
pub use contents::{
    DomainConstraint, RangeInfo, domain_constraints, enum_labels, multirange_info, range_info,
    rowtype_desc, rowtype_desc_domain,
};

/// The strategies of a B-tree.
const LESS: i16 = 1;
const EQUAL: i16 = 3;
const GREATER: i16 = 5;
/// The strategy of equality of a hash index.
const HASH_EQUAL: i16 = 1;
/// The function of a class of B-tree that orders two values.
const ORDER_PROC: i16 = 1;
/// The functions of a class of hashes.
const HASH_PROC: i16 = 1;
const HASH_EXTENDED_PROC: i16 = 2;

/// What a type can do. What it cannot is the invalid identifier.
#[derive(Clone, Debug, Default)]
pub struct TypeCache {
    /// Its row in `pg_type`.
    pub form: PgType,
    /// The family of its default class of B-tree, and the type the class is for.
    pub btree_family: Oid,
    /// The type that class is for.
    pub btree_input: Oid,
    /// The family of its default class of hashes.
    pub hash_family: Oid,
    /// The type that class is for.
    pub hash_input: Oid,
    /// The operator of equality.
    pub eq_opr: Oid,
    /// The operator of less than.
    pub lt_opr: Oid,
    /// The operator of greater than.
    pub gt_opr: Oid,
    /// The function that orders two values.
    pub cmp_proc: Oid,
    /// The function that gives a hash.
    pub hash_proc: Oid,
    /// The function that gives a hash of 64 bits with a seed.
    pub hash_extended_proc: Oid,
}

/// What every value inside a container can do.
#[derive(Clone, Copy)]
struct Contents {
    equality: bool,
    compare: bool,
    hashing: bool,
    extended_hashing: bool,
}

impl Contents {
    const NONE: Contents =
        Contents { equality: false, compare: false, hashing: false, extended_hashing: false };

    fn of(entry: &TypeCache) -> Contents {
        Contents {
            equality: entry.eq_opr.is_valid(),
            compare: entry.cmp_proc.is_valid(),
            hashing: entry.hash_proc.is_valid(),
            extended_hashing: entry.hash_extended_proc.is_valid(),
        }
    }

    fn and(self, other: Contents) -> Contents {
        Contents {
            equality: self.equality && other.equality,
            compare: self.compare && other.compare,
            hashing: self.hashing && other.hashing,
            extended_hashing: self.extended_hashing && other.extended_hashing,
        }
    }
}

#[derive(Default)]
struct Slot {
    version: u64,
    types: HashMap<Oid, Rc<TypeCache>>,
}

/// What a type can do.
pub fn lookup(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<TypeCache>> {
    let version = s.catalog().version(s);
    let slot = s.slot::<Slot>();
    if slot.version != version {
        *slot = Slot { version, ..Slot::default() };
    }
    if let Some(entry) = slot.types.get(&type_oid) {
        return Ok(entry.clone());
    }
    let entry = Rc::new(load(s, type_oid)?);
    let slot = s.slot::<Slot>();
    if slot.version == version {
        slot.types.insert(type_oid, entry.clone());
    }
    Ok(entry)
}

/// The row of a type whose values can be used.
fn usable(s: &mut Session, type_oid: Oid) -> SqlResult<PgType> {
    let row = s.lookup(CacheId::Typeoid, &[type_oid.into()])?.ok_or_else(|| {
        let text = format!("type with OID {type_oid} does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    let form = PgType::of(&row)?;
    if !form.typisdefined {
        let text = format!("type \"{}\" is only a shell", form.typname);
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    Ok(form)
}

fn load(s: &mut Session, type_oid: Oid) -> SqlResult<TypeCache> {
    s.check_stack()?;
    let form = usable(s, type_oid)?;
    let mut e = TypeCache { form, ..TypeCache::default() };
    let class = default_opclass(s, type_oid, pg_am::BTREE_AM_OID)?;
    if class.is_valid() {
        e.btree_family = get_opclass_family(s, class)?;
        e.btree_input = get_opclass_input_type(s, class)?;
        let (family, input) = (e.btree_family, e.btree_input);
        e.eq_opr = get_opfamily_member(s, family, input, input, EQUAL)?;
        e.lt_opr = get_opfamily_member(s, family, input, input, LESS)?;
        e.gt_opr = get_opfamily_member(s, family, input, input, GREATER)?;
        e.cmp_proc = get_opfamily_proc(s, family, input, input, ORDER_PROC)?;
    }
    let class = default_opclass(s, type_oid, pg_am::HASH_AM_OID)?;
    if class.is_valid() {
        e.hash_family = get_opclass_family(s, class)?;
        e.hash_input = get_opclass_input_type(s, class)?;
        let (family, input) = (e.hash_family, e.hash_input);
        let equal = get_opfamily_member(s, family, input, input, HASH_EQUAL)?;
        if !e.eq_opr.is_valid() {
            e.eq_opr = equal;
        }
        e = without_unable(s, e, true)?;
        // A hash that goes with another equality is of no use.
        if !e.eq_opr.is_valid() || e.eq_opr == equal {
            e.hash_proc = get_opfamily_proc(s, family, input, input, HASH_PROC)?;
            e.hash_extended_proc = get_opfamily_proc(s, family, input, input, HASH_EXTENDED_PROC)?;
        }
    }
    without_unable(s, e, false)
}

/// Takes away what a container cannot do because of what is in it.
fn without_unable(s: &mut Session, mut e: TypeCache, only_equality: bool) -> SqlResult<TypeCache> {
    let container = [known::ARRAY_EQ_OP, known::RECORD_EQ_OP].contains(&e.eq_opr)
        || [f::F_HASH_ARRAY, f::F_HASH_RECORD, f::F_HASH_RANGE, f::F_HASH_MULTIRANGE]
            .contains(&e.hash_proc);
    if !container {
        return Ok(e);
    }
    let able = contents(s, &e)?;
    let ordered = [known::ARRAY_EQ_OP, known::RECORD_EQ_OP].contains(&e.eq_opr);
    if ordered && !able.equality {
        e.eq_opr = Oid::INVALID;
    }
    if only_equality {
        return Ok(e);
    }
    if [known::ARRAY_LT_OP, known::RECORD_LT_OP].contains(&e.lt_opr) && !able.compare {
        (e.lt_opr, e.gt_opr, e.cmp_proc) = (Oid::INVALID, Oid::INVALID, Oid::INVALID);
    }
    if !able.hashing {
        e.hash_proc = Oid::INVALID;
    }
    if !able.extended_hashing {
        e.hash_extended_proc = Oid::INVALID;
    }
    Ok(e)
}

/// What the elements of an array, the columns of a row or the bounds of a range can do, all of them.
fn contents(s: &mut Session, e: &TypeCache) -> SqlResult<Contents> {
    let type_oid = e.form.oid;
    match e.form.typtype {
        t::TYPTYPE_RANGE => {
            let bound = get_range_subtype(s, type_oid)?;
            return Ok(Contents { equality: true, compare: true, ..of_type(s, bound)? });
        }
        t::TYPTYPE_MULTIRANGE => {
            let (_, info) = multirange_info(s, type_oid)?;
            return Ok(Contents { equality: true, compare: true, ..of_type(s, info.subtype)? });
        }
        _ => {}
    }
    let base = get_base_type(s, type_oid)?;
    if base != type_oid
        && matches!(s.type_info(base)?.kind, t::TYPTYPE_RANGE | t::TYPTYPE_MULTIRANGE)
    {
        // Only the range itself knows how its bounds are hashed.
        return Ok(Contents { equality: true, compare: true, ..Contents::NONE });
    }
    match base {
        // The columns of a row are not known until there is one, and neither are the bounds of any range.
        t::RECORDOID | t::ANYRANGEOID | t::ANYMULTIRANGEOID => {
            return Ok(Contents { equality: true, compare: true, ..Contents::NONE });
        }
        // Nobody knows the elements of any array, as those of a column of the statistics.
        t::ANYARRAYOID => return Ok(Contents::NONE),
        _ => {}
    }
    let element = get_base_element_type(s, base)?;
    if element.is_valid() {
        return of_type(s, element);
    }
    if e.eq_opr == known::ARRAY_EQ_OP || e.hash_proc == f::F_HASH_ARRAY {
        // `anyarray` does not say of what.
        return Ok(Contents::NONE);
    }
    let desc: Rc<TupleDesc> = rowtype_desc(s, base, -1)?;
    let mut able =
        Contents { equality: true, compare: true, hashing: true, extended_hashing: true };
    for column in desc.attributes.iter().filter(|a| !a.dropped) {
        able = able.and(of_type(s, column.type_oid)?);
    }
    Ok(able)
}

fn of_type(s: &mut Session, type_oid: Oid) -> SqlResult<Contents> {
    lookup(s, type_oid).map(|e| Contents::of(&e))
}

/// The default class of operators of a type in an access method, or the invalid identifier.
pub fn default_opclass(s: &mut Session, type_oid: Oid, method: Oid) -> SqlResult<Oid> {
    let type_oid = get_base_type(s, type_oid)?;
    let category = category_of(s, type_oid)?;
    let filter = [(pg_opclass::OPCMETHOD, method.into())];
    let rows = s.catalog().known(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &filter)?;
    let (mut exact, mut preferred, mut other) = (Vec::new(), Vec::new(), Vec::new());
    for row in rows.iter() {
        let class = PgOpclass::of(row)?;
        if !class.opcdefault {
            continue;
        }
        if class.opcintype == type_oid {
            exact.push(class.oid);
        } else if exact.is_empty() && is_binary_coercible(s, type_oid, class.opcintype)? {
            let input = s.type_info(class.opcintype)?;
            let is_preferred =
                input.row.bool(t::TYPISPREFERRED)? && input.row.char(t::TYPCATEGORY)? == category;
            if is_preferred { preferred.push(class.oid) } else { other.push(class.oid) }
        }
    }
    match (&exact[..], &preferred[..], &other[..]) {
        ([class], ..) | ([], [class], _) | ([], [], [class]) => Ok(*class),
        ([_, _, ..], ..) => {
            let name = format_type_be(s, type_oid)?;
            let text = format!("there are multiple default operator classes for data type {name}");
            Err(SqlError::new(states::DUPLICATE_OBJECT, text))
        }
        _ => Ok(Oid::INVALID),
    }
}

fn category_of(s: &mut Session, type_oid: Oid) -> SqlResult<u8> {
    s.type_info(type_oid)?.row.char(t::TYPCATEGORY)
}

#[cfg(test)]
mod tests;
