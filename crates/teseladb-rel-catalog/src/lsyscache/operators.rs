//! The operators, their classes and their families.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{
    pg_am, pg_amop, pg_opclass as cla, pg_operator as o, pg_opfamily as fam, pg_type,
};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::CompareType;

use super::{column, find, func_strict, func_volatile, need};
use crate::access_method::builtin_method;
use crate::forms::{Form, PgAmop, PgOpclass, PgOperator, PgOpfamily};
use crate::{known, typcache};

/// The strategy of equality of a hash index.
const HASH_EQUAL: i16 = 1;
/// The function that gives the hash of a class.
const HASH_STANDARD: i16 = 1;
/// The function of a class of GiST that says which strategy a comparison is.
const GIST_TRANSLATE: i16 = 12;

/// Whether the entries of an access method are in order, which only those of the B-tree are.
fn can_order(method: Oid) -> bool {
    method == pg_am::BTREE_AM_OID
}

/// Whether the operators of equality of a family of a method agree on what is equal.
fn consistent_equality(method: Oid) -> bool {
    matches!(method, pg_am::BTREE_AM_OID | pg_am::HASH_AM_OID)
}

/// The comparison a strategy of an ordered method is.
fn comparison(strategy: i16) -> Option<CompareType> {
    Some(match strategy {
        1 => CompareType::CompareLt,
        2 => CompareType::CompareLe,
        3 => CompareType::CompareEq,
        4 => CompareType::CompareGe,
        5 => CompareType::CompareGt,
        _ => return None,
    })
}

/// The comparison a strategy of a method of the initial catalogs is, if it is one.
pub fn index_am_translate_strategy(strategy: i16, method: Oid) -> CompareType {
    let found = match method {
        pg_am::BTREE_AM_OID => comparison(strategy),
        pg_am::HASH_AM_OID if strategy == HASH_EQUAL => Some(CompareType::CompareEq),
        _ => None,
    };
    found.unwrap_or(CompareType::CompareInvalid)
}

/// The strategy a comparison is in an access method, or zero.
pub fn index_am_translate_compare_type(
    s: &mut Session,
    compare: CompareType,
    method: Oid,
    family: Oid,
) -> SqlResult<i16> {
    match builtin_method(s, method)?.unwrap_or(method) {
        pg_am::BTREE_AM_OID => Ok((1..=5).find(|n| comparison(*n) == Some(compare)).unwrap_or(0)),
        pg_am::HASH_AM_OID if compare == CompareType::CompareEq => Ok(HASH_EQUAL),
        pg_am::GIST_AM_OID => {
            let any = pg_type::ANYOID;
            let function = get_opfamily_proc(s, family, any, any, GIST_TRANSLATE)?;
            if !function.is_valid() {
                return Ok(0);
            }
            let args = [Some((compare as i32).into())];
            s.call(function, Oid::INVALID, &args)?.map_or(Ok(0), |v| v.as_i16())
        }
        _ => Ok(0),
    }
}

/// The rows of `pg_amop` of an operator.
fn uses(s: &mut Session, operator: Oid) -> SqlResult<Vec<PgAmop>> {
    let rows = s.catalog().list(s, CacheId::Amopopid, &[operator.into()])?;
    rows.iter().map(|r| PgAmop::of(r)).collect()
}

/// The same, each with the method of the initial catalogs that its own works as.
fn uses_as(s: &mut Session, operator: Oid) -> SqlResult<Vec<(PgAmop, Oid)>> {
    let found = uses(s, operator)?.into_iter();
    found
        .map(|m| {
            let method = builtin_method(s, m.amopmethod)?.unwrap_or(m.amopmethod);
            Ok((m, method))
        })
        .collect()
}

fn member(s: &mut Session, op: Oid, family: Oid, ordering: bool) -> SqlResult<Option<PgAmop>> {
    let purpose = if ordering { pg_amop::AMOP_ORDER } else { pg_amop::AMOP_SEARCH };
    let row = s.lookup(CacheId::Amopopid, &[op.into(), purpose.into(), family.into()])?;
    row.map(|r| PgAmop::of(&r)).transpose()
}

/// Whether an operator is of a family.
pub fn op_in_opfamily(s: &mut Session, operator: Oid, family: Oid) -> SqlResult<bool> {
    member(s, operator, family, false).map(|m| m.is_some())
}

/// Its strategy in a family, or zero.
pub fn get_op_opfamily_strategy(s: &mut Session, operator: Oid, family: Oid) -> SqlResult<i16> {
    member(s, operator, family, false).map(|m| m.map_or(0, |m| m.amopstrategy))
}

/// The family that orders what an ordering operator gives.
pub fn get_op_opfamily_sortfamily(s: &mut Session, operator: Oid, family: Oid) -> SqlResult<Oid> {
    member(s, operator, family, true).map(|m| m.map_or(Oid::INVALID, |m| m.amopsortfamily))
}

/// Its strategy in a family and the types it takes there.
pub fn get_op_opfamily_properties(
    s: &mut Session,
    operator: Oid,
    family: Oid,
    ordering: bool,
) -> SqlResult<(i16, Oid, Oid)> {
    let member = member(s, operator, family, ordering)?.ok_or_else(|| {
        SqlError::internal(format!("operator {operator} is not a member of opfamily {family}"))
    })?;
    Ok((member.amopstrategy, member.amoplefttype, member.amoprighttype))
}

/// The operator of a family with a strategy between two types.
pub fn get_opfamily_member(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    strategy: i16,
) -> SqlResult<Oid> {
    let keys = [family.into(), left.into(), right.into(), strategy.into()];
    s.lookup(CacheId::Amopstrategy, &keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(pg_amop::AMOPOPR))
}

/// The operator of a family that makes a comparison between two types.
pub fn get_opfamily_member_for_cmptype(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    compare: CompareType,
) -> SqlResult<Oid> {
    let method = get_opfamily_method(s, family)?;
    let strategy = index_am_translate_compare_type(s, compare, method, family)?;
    if strategy == 0 {
        return Ok(Oid::INVALID);
    }
    get_opfamily_member(s, family, left, right, strategy)
}

/// The family of an operator that orders, the type it orders and whether it is less or greater.
pub fn get_ordering_op_properties(
    s: &mut Session,
    operator: Oid,
) -> SqlResult<Option<(Oid, Oid, CompareType)>> {
    let found = uses_as(s, operator)?.into_iter().find_map(|(m, method)| {
        let compare = index_am_translate_strategy(m.amopstrategy, method);
        let orders = can_order(method)
            && matches!(compare, CompareType::CompareLt | CompareType::CompareGt)
            // An operator between two types does not say how to order either of them.
            && m.amoplefttype == m.amoprighttype;
        orders.then_some((m.amopfamily, m.amoplefttype, compare))
    });
    Ok(found)
}

/// The equality that goes with an operator that orders, and whether it orders from the greatest.
pub fn get_equality_op_for_ordering_op(s: &mut Session, operator: Oid) -> SqlResult<(Oid, bool)> {
    let Some((family, taken, compare)) = get_ordering_op_properties(s, operator)? else {
        return Ok((Oid::INVALID, false));
    };
    let equal = CompareType::CompareEq;
    let found = get_opfamily_member_for_cmptype(s, family, taken, taken, equal)?;
    Ok((found, compare == CompareType::CompareGt))
}

/// An operator that orders one of the types of an equality.
pub fn get_ordering_op_for_equality_op(
    s: &mut Session,
    operator: Oid,
    left: bool,
) -> SqlResult<Oid> {
    for family in ordered_equalities(s, operator)? {
        let taken = if left { family.amoplefttype } else { family.amoprighttype };
        let less = CompareType::CompareLt;
        let found = get_opfamily_member_for_cmptype(s, family.amopfamily, taken, taken, less)?;
        if found.is_valid() {
            return Ok(found);
        }
    }
    Ok(Oid::INVALID)
}

/// Where an operator is the equality of an ordered family.
fn ordered_equalities(s: &mut Session, operator: Oid) -> SqlResult<Vec<PgAmop>> {
    let mut found = uses_as(s, operator)?;
    found.retain(|(m, method)| {
        can_order(*method)
            && index_am_translate_strategy(m.amopstrategy, *method) == CompareType::CompareEq
    });
    Ok(found.into_iter().map(|(m, _)| m).collect())
}

/// The ordered families an operator is the equality of.
pub fn get_mergejoin_opfamilies(s: &mut Session, operator: Oid) -> SqlResult<Vec<Oid>> {
    Ok(ordered_equalities(s, operator)?.iter().map(|m| m.amopfamily).collect())
}

/// Where an operator is the equality of a family of hashes.
fn hash_equalities(s: &mut Session, operator: Oid) -> SqlResult<Vec<PgAmop>> {
    let mut found = uses(s, operator)?;
    found.retain(|m| m.amopmethod == pg_am::HASH_AM_OID && m.amopstrategy == HASH_EQUAL);
    Ok(found)
}

/// The equalities of each of the types of an equality, of the same family of hashes.
pub fn get_compatible_hash_operators(
    s: &mut Session,
    operator: Oid,
) -> SqlResult<Option<(Oid, Oid)>> {
    for m in hash_equalities(s, operator)? {
        if m.amoplefttype == m.amoprighttype {
            return Ok(Some((operator, operator)));
        }
        let mut of = |t| get_opfamily_member(s, m.amopfamily, t, t, HASH_EQUAL);
        let (left, right) = (of(m.amoplefttype)?, of(m.amoprighttype)?);
        if left.is_valid() && right.is_valid() {
            return Ok(Some((left, right)));
        }
    }
    Ok(None)
}

/// The functions that give the hash of each of the types of an equality.
pub fn get_op_hash_functions(s: &mut Session, operator: Oid) -> SqlResult<Option<(Oid, Oid)>> {
    for m in hash_equalities(s, operator)? {
        let mut of = |t| get_opfamily_proc(s, m.amopfamily, t, t, HASH_STANDARD);
        let (left, right) = (of(m.amoplefttype)?, of(m.amoprighttype)?);
        if left.is_valid() && right.is_valid() {
            return Ok(Some((left, right)));
        }
    }
    Ok(None)
}

/// The same when the type of the values is known: the hash of an array, a row or a range needs that of what is in it.
pub fn get_op_hash_functions_ext(
    s: &mut Session,
    operator: Oid,
    type_oid: Oid,
) -> SqlResult<Option<(Oid, Oid)>> {
    if let Some((_, hash)) = container(operator)
        && typcache::lookup(s, type_oid)?.hash_proc != hash
    {
        return Ok(None);
    }
    get_op_hash_functions(s, operator)
}

/// The functions that compare and give the hash of the values an equality of containers takes.
fn container(operator: Oid) -> Option<(Oid, Oid)> {
    Some(match operator {
        known::ARRAY_EQ_OP => (f::F_BTARRAYCMP, f::F_HASH_ARRAY),
        known::RECORD_EQ_OP => (f::F_BTRECORDCMP, f::F_HASH_RECORD),
        known::RANGE_EQ_OP => (Oid::INVALID, f::F_HASH_RANGE),
        known::MULTIRANGE_EQ_OP => (Oid::INVALID, f::F_HASH_MULTIRANGE),
        _ => return None,
    })
}

/// What an operator means in an ordered family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpIndexInterpretation {
    /// The family.
    pub family: Oid,
    /// The comparison it makes.
    pub compare: CompareType,
    /// The types it takes.
    pub left: Oid,
    /// The types it takes.
    pub right: Oid,
}

/// What an operator means in each ordered family; one that is in none can be the opposite of an equality that is.
pub fn get_op_index_interpretation(
    s: &mut Session,
    operator: Oid,
) -> SqlResult<Vec<OpIndexInterpretation>> {
    let read = |m: PgAmop, compare| OpIndexInterpretation {
        family: m.amopfamily,
        compare,
        left: m.amoplefttype,
        right: m.amoprighttype,
    };
    let mut found = Vec::new();
    for (m, method) in uses_as(s, operator)?.into_iter().filter(|(_, method)| can_order(*method)) {
        let compare = index_am_translate_strategy(m.amopstrategy, method);
        if compare != CompareType::CompareInvalid {
            found.push(read(m, compare));
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }
    let negator = get_negator(s, operator)?;
    if !negator.is_valid() {
        return Ok(found);
    }
    let equalities = ordered_equalities(s, negator)?;
    Ok(equalities.into_iter().map(|m| read(m, CompareType::CompareNe)).collect())
}

fn compatible(s: &mut Session, a: Oid, b: Oid, agrees: fn(Oid) -> bool) -> SqlResult<bool> {
    if a == b {
        return Ok(true);
    }
    for (m, method) in uses_as(s, a)? {
        if op_in_opfamily(s, b, m.amopfamily)? && agrees(method) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether two equalities agree on what is equal.
pub fn equality_ops_are_compatible(s: &mut Session, a: Oid, b: Oid) -> SqlResult<bool> {
    compatible(s, a, b, consistent_equality)
}

/// Whether two comparisons agree on the order.
pub fn comparison_ops_are_compatible(s: &mut Session, a: Oid, b: Oid) -> SqlResult<bool> {
    compatible(s, a, b, can_order)
}

/// Whether an operator is of an index that takes values as equal or in order, so that it does not fail nor lie.
pub fn op_is_safe_index_member(s: &mut Session, operator: Oid) -> SqlResult<bool> {
    Ok(uses(s, operator)?.iter().any(|m| consistent_equality(m.amopmethod)))
}

/// A function of a family for two types.
pub fn get_opfamily_proc(
    s: &mut Session,
    family: Oid,
    left: Oid,
    right: Oid,
    number: i16,
) -> SqlResult<Oid> {
    use teseladb_rel_core::ids::pg_amproc;
    let keys = [family.into(), left.into(), right.into(), number.into()];
    s.lookup(CacheId::Amprocnum, &keys)?.map_or(Ok(Oid::INVALID), |r| r.oid(pg_amproc::AMPROC))
}

fn class(s: &mut Session, class: Oid) -> SqlResult<PgOpclass> {
    need(s, CacheId::Claoid, class, "opclass")
}

/// The family of a class.
pub fn get_opclass_family(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    class(s, oid).map(|c| c.opcfamily)
}

/// The type a class is for.
pub fn get_opclass_input_type(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    class(s, oid).map(|c| c.opcintype)
}

/// The family of a class and the type it is for, if there is such a class.
pub fn get_opclass_opfamily_and_input_type(
    s: &mut Session,
    oid: Oid,
) -> SqlResult<Option<(Oid, Oid)>> {
    column(s, CacheId::Claoid, oid, |r| Ok(Some((r.oid(cla::OPCFAMILY)?, r.oid(cla::OPCINTYPE)?))))
}

/// The access method of a class.
pub fn get_opclass_method(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    class(s, oid).map(|c| c.opcmethod)
}

/// The access method of a family.
pub fn get_opfamily_method(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    need::<PgOpfamily>(s, CacheId::Opfamilyoid, oid, "operator family").map(|f| f.opfmethod)
}

/// The name of a family.
pub fn get_opfamily_name(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    column(s, CacheId::Opfamilyoid, oid, |r| r.str(fam::OPFNAME).map(|n| Some(n.to_owned())))
}

/// The row of an operator.
pub fn get_operator(s: &mut Session, operator: Oid) -> SqlResult<Option<PgOperator>> {
    find(s, CacheId::Operoid, operator)
}

/// The name of an operator.
pub fn get_opname(s: &mut Session, operator: Oid) -> SqlResult<Option<String>> {
    column(s, CacheId::Operoid, operator, |r| r.str(o::OPRNAME).map(|n| Some(n.to_owned())))
}

macro_rules! columns {
    ($($(#[$doc:meta])* $function:ident = $column:ident;)*) => {
        $($(#[$doc])*
        pub fn $function(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
            column(s, CacheId::Operoid, operator, |r| r.oid(o::$column))
        })*
    };
}
columns! {
    /// The function of an operator.
    get_opcode = OPRCODE;
    /// The type of its result.
    get_op_rettype = OPRRESULT;
    /// The operator that gives the same with the operands the other way round.
    get_commutator = OPRCOM;
    /// The operator that gives the opposite.
    get_negator = OPRNEGATE;
    /// The function that estimates how many rows it takes.
    get_oprrest = OPRREST;
    /// The function that estimates how many pairs of rows it takes.
    get_oprjoin = OPRJOIN;
}

/// The types an operator takes.
pub fn op_input_types(s: &mut Session, operator: Oid) -> SqlResult<(Oid, Oid)> {
    let found: PgOperator = need(s, CacheId::Operoid, operator, "operator")?;
    Ok((found.oprleft, found.oprright))
}

/// Whether two tables in order can be joined by an equality.
pub fn op_mergejoinable(s: &mut Session, operator: Oid, type_oid: Oid) -> SqlResult<bool> {
    match container(operator) {
        Some((compare, _)) if compare.is_valid() => {
            Ok(typcache::lookup(s, type_oid)?.cmp_proc == compare)
        }
        _ => column(s, CacheId::Operoid, operator, |r| r.bool(o::OPRCANMERGE)),
    }
}

/// Whether two tables can be joined by the hash of the operands of an equality.
pub fn op_hashjoinable(s: &mut Session, operator: Oid, type_oid: Oid) -> SqlResult<bool> {
    match container(operator) {
        Some((_, hash)) => Ok(typcache::lookup(s, type_oid)?.hash_proc == hash),
        None => column(s, CacheId::Operoid, operator, |r| r.bool(o::OPRCANHASH)),
    }
}

fn function_of(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
    let function = get_opcode(s, operator)?;
    if !function.is_valid() {
        return Err(SqlError::internal(format!("operator {operator} does not exist")));
    }
    Ok(function)
}

/// Whether a null operand makes the result null.
pub fn op_strict(s: &mut Session, operator: Oid) -> SqlResult<bool> {
    let function = function_of(s, operator)?;
    func_strict(s, function)
}

/// `provolatile` of the function of an operator.
pub fn op_volatile(s: &mut Session, operator: Oid) -> SqlResult<u8> {
    let function = function_of(s, operator)?;
    func_volatile(s, function)
}
