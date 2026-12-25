//! The operators of a type: those of its default classes. Translated from utils/cache/typcache.c and
//! commands/indexcmds.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::{
    pg_am, pg_amop, pg_amproc, pg_cast, pg_opclass, pg_operator, pg_type as t,
};
use teseladb_rel_core::{
    CacheId, HashMap, Oid, Session, SqlError, SqlResult, functions as f, states,
};

use super::format_type;

/// The operators and the functions of a type; 0 where it has none.
#[derive(Clone, Debug, Default)]
pub struct TypeOps {
    /// The type.
    pub type_oid: Oid,
    /// The family of its class for ordered indexes.
    pub btree_family: Oid,
    /// The type that class takes.
    pub btree_input: Oid,
    /// The operator of equality.
    pub eq_operator: Oid,
    /// The operator `<`.
    pub lt_operator: Oid,
    /// The operator `>`.
    pub gt_operator: Oid,
    /// The function of the operator of equality.
    pub eq: Oid,
    /// The function that compares.
    pub cmp: Oid,
    /// The function that hashes to 32 bits.
    pub hash: Oid,
    /// The one that hashes to 64 with a seed.
    pub hash_extended: Oid,
}

#[derive(Default)]
struct Cache {
    version: u64,
    types: HashMap<Oid, Rc<TypeOps>>,
}

/// The type a domain is over, or the type itself.
pub fn base_type(s: &mut Session, mut oid: Oid) -> SqlResult<Oid> {
    loop {
        let info = s.type_info(oid)?;
        if info.kind != t::TYPTYPE_DOMAIN {
            return Ok(oid);
        }
        oid = info.base;
    }
}

/// Whether a value of a type is one of another without a change.
pub fn binary_coercible(s: &mut Session, source: Oid, target: Oid) -> SqlResult<bool> {
    if source == target || matches!(target, t::ANYOID | t::ANYELEMENTOID | t::ANYCOMPATIBLEOID) {
        return Ok(true);
    }
    let source = base_type(s, source)?;
    if source == target {
        return Ok(true);
    }
    let is_array = is_array(s, source)?;
    let info = s.type_info(source)?;
    if match target {
        t::ANYARRAYOID | t::ANYCOMPATIBLEARRAYOID => is_array,
        t::ANYNONARRAYOID | t::ANYCOMPATIBLENONARRAYOID => !is_array,
        t::ANYENUMOID => info.kind == t::TYPTYPE_ENUM,
        t::ANYRANGEOID | t::ANYCOMPATIBLERANGEOID => info.kind == t::TYPTYPE_RANGE,
        t::ANYMULTIRANGEOID | t::ANYCOMPATIBLEMULTIRANGEOID => info.kind == t::TYPTYPE_MULTIRANGE,
        t::RECORDOID => info.kind == t::TYPTYPE_COMPOSITE,
        t::RECORDARRAYOID => is_array && s.type_info(info.element)?.kind == t::TYPTYPE_COMPOSITE,
        _ => false,
    } {
        return Ok(true);
    }
    let Some(cast) = s.lookup(CacheId::Castsourcetarget, &[source.into(), target.into()])? else {
        return Ok(false);
    };
    Ok(cast.char(pg_cast::CASTMETHOD)? == b'b' && cast.char(pg_cast::CASTCONTEXT)? == b'i')
}

/// Whether a type is an array: one of the arrays of the other types, or a vector of numbers.
pub fn is_array(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    let info = s.type_info(type_oid)?;
    Ok(info.element.is_valid() && info.row.oid(t::TYPSUBSCRIPT)? == f::F_ARRAY_SUBSCRIPT_HANDLER)
}

/// The default class of a type for an access method: its family and the type it takes.
pub fn default_class(s: &mut Session, type_oid: Oid, method: Oid) -> SqlResult<Option<(Oid, Oid)>> {
    let type_oid = base_type(s, type_oid)?;
    let category = s.type_info(type_oid)?.row.char(t::TYPCATEGORY)?;
    let filter = [(pg_opclass::OPCMETHOD, method.into())];
    let rows = s.catalog().known(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &filter)?;
    let (mut preferred, mut compatible) = (Vec::new(), Vec::new());
    for row in rows.iter() {
        if !row.bool(pg_opclass::OPCDEFAULT)? {
            continue;
        }
        let input = row.oid(pg_opclass::OPCINTYPE)?;
        let class = (row.oid(pg_opclass::OPCFAMILY)?, input);
        if input == type_oid {
            return Ok(Some(class));
        }
        if binary_coercible(s, type_oid, input)? {
            let info = s.type_info(input)?;
            let same = info.row.char(t::TYPCATEGORY)? == category;
            if same && info.row.bool(t::TYPISPREFERRED)? {
                &mut preferred
            } else {
                &mut compatible
            }
            .push(class);
        }
    }
    let total = preferred.len() + compatible.len();
    Ok(match (preferred.as_slice(), compatible.as_slice()) {
        ([one], _) => Some(*one),
        ([], [one]) if total == 1 => Some(*one),
        _ => None,
    })
}

/// The operator of a strategy in a family.
pub fn family_operator(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    strategy: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), strategy.into()];
    s.lookup(CacheId::Amopstrategy, &keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(pg_amop::AMOPOPR))
}

/// The support function of a number in a family.
pub fn family_function(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    number: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), number.into()];
    s.lookup(CacheId::Amprocnum, &keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(pg_amproc::AMPROC))
}

/// The function of an operator.
pub fn operator_function(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
    s.need(CacheId::Operoid, &[operator.into()])?.oid(pg_operator::OPRCODE)
}

/// Whether the types inside a type have each kind of operators: equality, order, hash and extended hash.
fn inner_types(s: &mut Session, type_oid: Oid) -> SqlResult<[bool; 4]> {
    match type_oid {
        // Nobody knows what is in any array or in any range.
        t::ANYARRAYOID => return Ok([false; 4]),
        t::ANYRANGEOID | t::ANYMULTIRANGEOID => return Ok([true, true, false, false]),
        _ => {}
    }
    let info = s.type_info(type_oid)?;
    let inner: Vec<Oid> = match info.kind {
        t::TYPTYPE_RANGE => {
            let row = s.need(CacheId::Rangetype, &[type_oid.into()])?;
            vec![row.oid(teseladb_rel_core::ids::pg_range::RNGSUBTYPE)?]
        }
        t::TYPTYPE_MULTIRANGE => {
            let row = s.need(CacheId::Rangemultirange, &[type_oid.into()])?;
            vec![row.oid(teseladb_rel_core::ids::pg_range::RNGSUBTYPE)?]
        }
        t::TYPTYPE_COMPOSITE => {
            let desc = s.relation(info.relation)?.desc.clone();
            desc.attributes.iter().filter(|a| !a.dropped).map(|a| a.type_oid).collect()
        }
        _ if is_array(s, type_oid)? => vec![info.element],
        _ => return Ok([true; 4]),
    };
    let mut out = [true; 4];
    for oid in inner {
        s.check_stack()?;
        let ops = type_ops(s, oid)?;
        // A `record` finds out when it is compared.
        let record = oid == t::RECORDOID;
        for (has, found) in out.iter_mut().zip([ops.eq, ops.cmp, ops.hash, ops.hash_extended]) {
            *has &= record || found.is_valid();
        }
    }
    Ok(out)
}

/// The operators of a type.
pub fn type_ops(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<TypeOps>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, types: HashMap::default() };
    }
    if let Some(ops) = cache.types.get(&type_oid) {
        return Ok(ops.clone());
    }
    let mut ops = TypeOps { type_oid, ..TypeOps::default() };
    let [eq, order, hash, extended] = inner_types(s, type_oid)?;
    if let Some((family, input)) = default_class(s, type_oid, pg_am::BTREE_AM_OID)? {
        (ops.btree_family, ops.btree_input) = (family, input);
        if eq {
            ops.eq_operator = family_operator(s, family, input, input, 3)?;
        }
        if order {
            ops.lt_operator = family_operator(s, family, input, input, 1)?;
            ops.gt_operator = family_operator(s, family, input, input, 5)?;
            ops.cmp = family_function(s, family, input, input, 1)?;
        }
    }
    if let Some((family, input)) = default_class(s, type_oid, pg_am::HASH_AM_OID)? {
        let same = family_operator(s, family, input, input, 1)?;
        if !ops.eq_operator.is_valid() && eq {
            ops.eq_operator = same;
        }
        // The hash goes with the equality it was made for.
        if ops.eq_operator == same {
            if hash {
                ops.hash = family_function(s, family, input, input, 1)?;
            }
            if extended {
                ops.hash_extended = family_function(s, family, input, input, 2)?;
            }
        }
    }
    if ops.eq_operator.is_valid() {
        ops.eq = operator_function(s, ops.eq_operator)?;
    }
    let ops = Rc::new(ops);
    s.slot::<Cache>().types.insert(type_oid, ops.clone());
    Ok(ops)
}

/// The function of equality of a type, or the error of a type without one.
pub fn need_eq(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let found = type_ops(s, type_oid)?.eq;
    need(s, type_oid, found, "an equality operator")
}

/// The function that compares two values of a type, or the error of a type without one.
pub fn need_cmp(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let found = type_ops(s, type_oid)?.cmp;
    need(s, type_oid, found, "a comparison function")
}

/// The hash of a type, or the error of a type without one.
pub fn need_hash(s: &mut Session, type_oid: Oid, extended: bool) -> SqlResult<Oid> {
    let ops = type_ops(s, type_oid)?;
    if extended {
        return need(s, type_oid, ops.hash_extended, "an extended hash function");
    }
    need(s, type_oid, ops.hash, "a hash function")
}

fn need(s: &mut Session, type_oid: Oid, found: Oid, what: &str) -> SqlResult<Oid> {
    if found.is_valid() {
        return Ok(found);
    }
    let name = format_type(s, type_oid)?;
    let message = format!("could not identify {what} for type {name}");
    Err(SqlError::new(states::UNDEFINED_FUNCTION, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Test;

    #[test]
    fn a_container_of_anything_has_what_does_not_need_its_contents() {
        let test = &mut Test::new();
        let array = type_ops(test.s(), t::ANYARRAYOID).unwrap();
        assert_eq!([array.eq, array.cmp, array.hash, array.hash_extended], [Oid::INVALID; 4]);
        for type_oid in [t::ANYRANGEOID, t::ANYMULTIRANGEOID] {
            let range = type_ops(test.s(), type_oid).unwrap();
            assert!(range.eq.is_valid() && range.cmp.is_valid());
            assert_eq!([range.hash, range.hash_extended], [Oid::INVALID; 2]);
        }
        let vector = type_ops(test.s(), t::INT2VECTOROID).unwrap();
        assert_eq!(vector.cmp, f::F_BTARRAYCMP);
    }
}
