//! Translated from the parts of utils/cache/lsyscache.c of the reference (see NOTICE) that look for the families of an
//! operator.

use teseladb_rel_catalog::access_method::builtin_method;
use teseladb_rel_core::ids::{CacheId, pg_am, pg_amop, pg_operator};
use teseladb_rel_core::{Oid, Session, SqlResult};

/// The strategies of a B-tree: `<`, `<=`, `=`, `>=` and `>`.
pub const LESS: i16 = 1;
/// `BTLessEqualStrategyNumber`.
pub const LESS_EQUAL: i16 = 2;
/// `BTEqualStrategyNumber`.
pub const EQUAL: i16 = 3;
/// `BTGreaterEqualStrategyNumber`.
pub const GREATER_EQUAL: i16 = 4;
/// `BTGreaterStrategyNumber`.
pub const GREATER: i16 = 5;

/// An operator in a family of an access method, to search with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct FamilyMember {
    pub family: Oid,
    pub method: Oid,
    /// Whether the method orders, as the B-tree and those with its handler do.
    pub ordered: bool,
    pub left: Oid,
    pub right: Oid,
    pub strategy: i16,
    /// The family that orders by its result; 0 when it is to search.
    pub sort_family: Oid,
}

/// Every place an operator has in the families.
pub fn members_of(s: &mut Session, op: Oid) -> SqlResult<Vec<FamilyMember>> {
    let rows = s.catalog().list(s, CacheId::Amopopid, &[op.into()])?;
    rows.iter()
        .map(|row| {
            let method = row.oid(pg_amop::AMOPMETHOD)?;
            Ok(FamilyMember {
                family: row.oid(pg_amop::AMOPFAMILY)?,
                method,
                ordered: builtin_method(s, method)? == Some(pg_am::BTREE_AM_OID),
                left: row.oid(pg_amop::AMOPLEFTTYPE)?,
                right: row.oid(pg_amop::AMOPRIGHTTYPE)?,
                strategy: row.need(pg_amop::AMOPSTRATEGY)?.as_i16()?,
                sort_family: row.oid(pg_amop::AMOPSORTFAMILY)?,
            })
        })
        .collect()
}

/// `get_op_opfamily_properties`: the place of an operator in a family, to search with or to order by.
pub fn place_in_family(
    s: &mut Session,
    op: Oid,
    family: Oid,
    ordering: bool,
) -> SqlResult<Option<FamilyMember>> {
    let members = members_of(s, op)?;
    Ok(members.into_iter().find(|m| m.family == family && m.sort_family.is_valid() == ordering))
}

/// `get_op_opfamily_strategy`: the strategy of an operator in a family, or 0.
pub fn strategy_in(s: &mut Session, op: Oid, family: Oid) -> SqlResult<i16> {
    Ok(place_in_family(s, op, family, false)?.map_or(0, |m| m.strategy))
}

/// `op_in_opfamily`.
pub fn op_in_family(s: &mut Session, op: Oid, family: Oid) -> SqlResult<bool> {
    Ok(place_in_family(s, op, family, false)?.is_some())
}

fn is_ordered(member: &FamilyMember) -> bool {
    member.ordered && !member.sort_family.is_valid()
}

/// `get_mergejoin_opfamilies`: the families of the B-trees where an operator is `=`.
pub fn merge_families(s: &mut Session, op: Oid) -> SqlResult<Vec<Oid>> {
    let members = members_of(s, op)?;
    Ok(members.iter().filter(|m| is_ordered(m) && m.strategy == EQUAL).map(|m| m.family).collect())
}

/// `get_ordering_op_properties`: the family of the B-tree where an operator orders one type, that type and the strategy.
pub fn ordering_op(s: &mut Session, op: Oid) -> SqlResult<Option<FamilyMember>> {
    let members = members_of(s, op)?;
    let orders = |m: &FamilyMember| {
        is_ordered(m) && matches!(m.strategy, LESS | GREATER) && m.left == m.right
    };
    Ok(members.into_iter().find(orders))
}

/// `comparison_ops_are_compatible`: whether some family of a B-tree has both.
pub fn are_compatible(s: &mut Session, a: Oid, b: Oid) -> SqlResult<bool> {
    if a == b {
        return Ok(true);
    }
    let of_a = members_of(s, a)?;
    let of_b = members_of(s, b)?;
    Ok(of_a.iter().any(|x| is_ordered(x) && of_b.iter().any(|y| y.family == x.family)))
}

fn operator_field(s: &mut Session, op: Oid, field: i16) -> SqlResult<Oid> {
    match s.lookup(CacheId::Operoid, &[op.into()])? {
        Some(row) => row.oid(field),
        None => Ok(Oid::INVALID),
    }
}

/// `get_oprrest`: the function that estimates what a condition with the operator keeps, or 0.
pub fn restriction_estimator(s: &mut Session, op: Oid) -> SqlResult<Oid> {
    operator_field(s, op, pg_operator::OPRREST)
}

/// `get_oprjoin`.
pub fn join_estimator(s: &mut Session, op: Oid) -> SqlResult<Oid> {
    operator_field(s, op, pg_operator::OPRJOIN)
}

/// `op_mergejoinable`, by the type of the left argument: an equality of arrays or of rows only when its elements have an order.
pub fn can_merge(s: &mut Session, op: Oid, left: Oid) -> SqlResult<bool> {
    use teseladb_rel_core::functions::{F_BTARRAYCMP, F_BTRECORDCMP};
    use teseladb_rel_core::ids::pg_operator::{ARRAY_EQ_OP, RECORD_EQ_OP};
    let (array, record) = (Oid(ARRAY_EQ_OP as u32), Oid(RECORD_EQ_OP as u32));
    if op == array || op == record {
        let compare = super::typcache::type_ops(s, left)?.compare;
        return Ok(compare == if op == array { F_BTARRAYCMP } else { F_BTRECORDCMP });
    }
    let Some(row) = s.lookup(CacheId::Operoid, &[op.into()])? else { return Ok(false) };
    row.bool(pg_operator::OPRCANMERGE)
}

/// `op_hashjoinable`, by the type of the left argument.
pub fn can_hash(s: &mut Session, op: Oid, left: Oid) -> SqlResult<bool> {
    use teseladb_rel_core::functions::{F_HASH_ARRAY, F_HASH_RECORD};
    use teseladb_rel_core::ids::pg_operator::{ARRAY_EQ_OP, RECORD_EQ_OP};
    let (array, record) = (Oid(ARRAY_EQ_OP as u32), Oid(RECORD_EQ_OP as u32));
    if op == array || op == record {
        let hash = super::typcache::type_ops(s, left)?.hash_proc;
        return Ok(hash == if op == array { F_HASH_ARRAY } else { F_HASH_RECORD });
    }
    let Some(row) = s.lookup(CacheId::Operoid, &[op.into()])? else { return Ok(false) };
    row.bool(pg_operator::OPRCANHASH)
}

/// `get_compatible_hash_operators`: the equality of the type of each side in a family where the operator compares the two.
pub fn compatible_hash_operators(s: &mut Session, op: Oid) -> SqlResult<Option<(Oid, Oid)>> {
    for m in members_of(s, op)? {
        if m.method != pg_am::HASH_AM_OID || m.strategy != 1 {
            continue;
        }
        if m.left == m.right {
            return Ok(Some((op, op)));
        }
        let left = super::typcache::opfamily_member(s, m.family, m.left, m.left, 1)?;
        let right = super::typcache::opfamily_member(s, m.family, m.right, m.right, 1)?;
        if left.is_valid() && right.is_valid() {
            return Ok(Some((left, right)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    #[test]
    fn an_operator_is_found_in_its_families() {
        let s = &mut Kit::new(&[]).session;
        let (eq, lt, eq_48, integers) = (Oid(96), Oid(97), Oid(15), Oid(1976));
        assert_eq!(merge_families(s, eq), Ok(vec![integers]));
        assert_eq!(
            (strategy_in(s, lt, integers), strategy_in(s, lt, Oid(1994))),
            (Ok(LESS), Ok(0))
        );
        let order = ordering_op(s, lt).unwrap().unwrap();
        assert_eq!((order.family, order.strategy), (integers, LESS));
        assert_eq!(ordering_op(s, eq), Ok(None));
        assert_eq!(are_compatible(s, lt, eq_48), Ok(true));
        // `=` of `text`.
        assert_eq!(are_compatible(s, lt, Oid(98)), Ok(false));
        assert_eq!(can_merge(s, eq, teseladb_rel_core::ids::pg_type::INT4OID), Ok(true));
    }
}
