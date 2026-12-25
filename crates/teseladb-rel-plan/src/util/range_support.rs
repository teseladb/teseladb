//! Translated from the support functions at the end of utils/adt/rangetypes.c of the reference (see NOTICE): a value in a
//! constant range is one comparison with each of its bounds, which an index of the values can use.

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_data::range::{Bound, Range, range_info, type_of};
use teseladb_rel_nodes::{Node, OpExpr};

use super::clauses::{contain_subplans, contain_volatile_functions};
use super::cost::{cost_qual_eval, cpu_operator_cost};
use super::make::{and_clause, bool_const, constant};
use super::typcache::opfamily_member;

/// The strategies of an order.
const LESS: i16 = 1;
const LESS_EQUAL: i16 = 2;
const GREATER_EQUAL: i16 = 4;
const GREATER: i16 = 5;
/// How many operators a value that is worked out twice can cost.
const CHEAP: f64 = 10.0;

/// `find_simplified_clause`.
pub(super) fn value_in_range(
    s: &mut Session,
    range: &Node,
    value: &Node,
) -> SqlResult<Option<Node>> {
    let Node::Const(range) = range else { return Ok(None) };
    let Some(datum) = &range.constvalue else { return Ok(None) };
    let info = range_info(s, type_of(datum)?)?;
    let Range { empty, lower, upper, .. } = Range::from_datum(datum, &info)?;
    if empty {
        return Ok(Some(bool_const(Some(false))));
    }
    if lower.value.is_some() && upper.value.is_some() {
        // The value would be worked out twice.
        if contain_volatile_functions(s, value)? || contain_subplans(value)? {
            return Ok(None);
        }
        let cost = cost_qual_eval(s, None, [value])?;
        if cost.startup + cost.per_tuple > CHEAP * cpu_operator_cost(s) {
            return Ok(None);
        }
    }
    let order = (order_family(s, info.type_oid)?, info.subtype, info.collation);
    let mut clauses = Vec::new();
    for bound in [lower, upper] {
        let Bound { value: Some(end), inclusive, lower } = bound else { continue };
        let strategy = match (lower, inclusive) {
            (true, true) => GREATER_EQUAL,
            (true, false) => GREATER,
            (false, true) => LESS_EQUAL,
            (false, false) => LESS,
        };
        match compared(s, value.clone(), end, strategy, order)? {
            Some(clause) => clauses.push(clause),
            None => return Ok(None),
        }
    }
    Ok(Some(match clauses.len() {
        0 => bool_const(Some(true)),
        1 => clauses.remove(0),
        _ => and_clause(clauses),
    }))
}

/// The family that orders the bounds of a range type.
fn order_family(s: &mut Session, range: Oid) -> SqlResult<Oid> {
    teseladb_rel_catalog::typcache::range_info(s, range).map(|i| i.family)
}

/// `build_bound_expr`: the value against a bound, `None` when the order has no such operator.
fn compared(
    s: &mut Session,
    value: Node,
    end: Datum,
    strategy: i16,
    (family, subtype, order): (Oid, Oid, Oid),
) -> SqlResult<Option<Node>> {
    let opno = opfamily_member(s, family, subtype, subtype, strategy)?;
    if !opno.is_valid() {
        return Ok(None);
    }
    let collation = s.type_info(subtype)?.row.oid(teseladb_rel_core::ids::pg_type::TYPCOLLATION)?;
    let end = constant(s, subtype, -1, collation, Some(end))?;
    let args = vec![value, end.into()];
    let compared =
        OpExpr { opno, opresulttype: BOOLOID, inputcollid: order, args, ..OpExpr::default() };
    Ok(Some(compared.into()))
}
