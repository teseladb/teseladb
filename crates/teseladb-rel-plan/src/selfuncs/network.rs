//! Translated from utils/adt/network_selfuncs.c of the reference (see NOTICE): what part of the rows the operators of
//! subnets keep. The limits of an index that they give come from the support function of utils/adt/network.c.

use std::cmp::Ordering;

use teseladb_rel_catalog::lsyscache::get_opfamily_member_for_cmptype;
use teseladb_rel_core::ids::{pg_operator as op, pg_statistic, pg_type};
use teseladb_rel_core::{Datum, FnCall, Oid, Row, Session, SqlError, SqlResult, functions};
use teseladb_rel_nodes::{CompareType, JoinType, Node, OpExpr};
use teseladb_rel_types::inet::Inet;
use teseladb_rel_types::support::Arg;

use super::scalar::{Comparison, mcv_selectivity};
use super::variable::{Restriction, VariableStats, get_join_variables, get_restriction_variable};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::Planner;
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};
use crate::util::catalog::{commutator, opcode};
use crate::util::make::constant;

/// The most values of the statistics that are looked at.
const MAX_CONSIDERED_ELEMS: usize = 1024;

const fn oid(id: i32) -> Oid {
    Oid(id as u32)
}

/// `match_network_function` with `match_network_subset`: the conditions of an index for a function of subnets whose argument in
/// a place is the column, which are the limits of the network. There are none unless the other one is a constant.
pub fn index_conditions(
    s: &mut Session,
    function: Oid,
    (left, right): (&Node, &Node),
    place: usize,
    family: Oid,
) -> SqlResult<Vec<Node>> {
    let (column, network, or_equal) = match (function, place) {
        (functions::F_NETWORK_SUB, 0) => (left, right, false),
        (functions::F_NETWORK_SUBEQ, 0) => (left, right, true),
        (functions::F_NETWORK_SUP, 1) => (right, left, false),
        (functions::F_NETWORK_SUPEQ, 1) => (right, left, true),
        _ => return Ok(Vec::new()),
    };
    let Node::Const(network) = network else { return Ok(Vec::new()) };
    let Some(network) = &network.constvalue else { return Ok(Vec::new()) };
    let network = Inet::read(network)?;
    let low = if or_equal { CompareType::CompareGe } else { CompareType::CompareGt };
    let mut conditions = Vec::with_capacity(2);
    for (compare, limit) in [(low, network.network()), (CompareType::CompareLe, network.last())] {
        let of = pg_type::INETOID;
        let operator = get_opfamily_member_for_cmptype(s, family, of, of, compare)?;
        if !operator.is_valid() {
            return Ok(Vec::new());
        }
        let limit = constant(s, of, -1, Oid::INVALID, Some(limit.into()))?;
        let condition = OpExpr {
            opno: operator,
            opresulttype: pg_type::BOOLOID,
            args: vec![column.clone(), limit.into()],
            location: -1,
            ..OpExpr::default()
        };
        conditions.push(condition.into());
    }
    Ok(conditions)
}

/// Which operator of subnets, as a number: negative when the first contains the second, positive when it is contained,
/// and farther from 0 without the equal ones. The operator with its sides changed has the opposite number.
fn code(operator: Oid) -> SqlResult<i32> {
    Ok(match i32::try_from(operator.0).unwrap_or_default() {
        op::OID_INET_SUP_OP => -2,
        op::OID_INET_SUPEQ_OP => -1,
        op::OID_INET_OVERLAP_OP => 0,
        op::OID_INET_SUBEQ_OP => 1,
        op::OID_INET_SUB_OP => 2,
        _ => {
            let message = format!("unrecognized operator {operator} for inet selectivity");
            return Err(SqlError::internal(message));
        }
    })
}

/// What an operator keeps when nothing is known.
fn default(operator: Oid) -> f64 {
    if operator == oid(op::OID_INET_OVERLAP_OP) { 0.01 } else { 0.005 }
}

/// The function `networksel`.
pub fn networksel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| {
        let code = code(e.operator)?;
        let default = default(e.operator);
        let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
        let Some(Restriction { vardata, other: Node::Const(other), varonleft }) = found else {
            return Ok(default);
        };
        let Some(value) = &other.constvalue else { return Ok(0.0) };
        let Some(row) = vardata.stats.clone() else { return Ok(default) };
        let with = Comparison { operator: e.operator, collation: Oid::INVALID, varonleft };
        let (common, all_common) = mcv_selectivity(p, &vardata, with, value)?;
        let rest = match histogram(p.s, &row)? {
            Some(known) => {
                value_selectivity(&known, &Inet::read(value)?, if varonleft { code } else { -code })
            }
            None => default,
        };
        Ok(clamp_probability(common + (1.0 - vardata.null_fraction()? - all_common) * rest))
    })
}

/// The function `networkjoinsel`.
pub fn networkjoinsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| join(p, e).map(clamp_probability))
}

fn join(p: &mut Planner<'_>, e: &EstimateArgs) -> SqlResult<f64> {
    let code = code(e.operator)?;
    let Some(sjinfo) = &e.sjinfo else {
        return Err(SqlError::internal("networkjoinsel called without its join"));
    };
    let (left, right, reversed) = get_join_variables(p, e.root, &e.args, sjinfo)?;
    let (a, b) = (Known::of(p, &left)?, Known::of(p, &right)?);
    match sjinfo.jointype {
        JoinType::JoinInner | JoinType::JoinLeft | JoinType::JoinFull => {
            inner(p, (e.operator, code), &a, &b)
        }
        JoinType::JoinSemi | JoinType::JoinAnti if !reversed => semi(p, (e.operator, code), &a, &b),
        JoinType::JoinSemi | JoinType::JoinAnti => {
            let turned = commutator(p.s, e.operator)?;
            semi(p, (turned, -code), &b, &a)
        }
        other => Err(SqlError::internal(format!("unrecognized join type: {}", other as i32))),
    }
}

/// The values of the histogram of a column, if it has one.
fn histogram(s: &mut Session, row: &Row) -> SqlResult<Option<Vec<Inet>>> {
    let kind = pg_statistic::STATISTIC_KIND_HISTOGRAM;
    let Some(slot) = stats_slot(s, row, kind, None, SLOT_VALUES)? else { return Ok(None) };
    slot.values.iter().map(Inet::read).collect::<SqlResult<_>>().map(Some)
}

/// What the statistics say of a side of a join.
#[derive(Debug, Default)]
struct Known {
    nulls: f64,
    /// The commonest values, if they are known.
    common: Option<Vec<(Datum, f32)>>,
    histogram: Option<Vec<Inet>>,
    /// The rows of the relation, if it is one.
    rows: Option<f64>,
}

impl Known {
    fn of(p: &mut Planner<'_>, vardata: &VariableStats) -> SqlResult<Known> {
        let rows = vardata.rel.map(|rel| p.st[rel].rows);
        let Some(row) = vardata.stats.clone() else {
            return Ok(Known { rows, ..Known::default() });
        };
        let kind = pg_statistic::STATISTIC_KIND_MCV;
        let slot = stats_slot(p.s, &row, kind, None, SLOT_VALUES | SLOT_NUMBERS)?;
        let common = slot.map(|slot| {
            slot.values.into_iter().zip(slot.numbers).take(MAX_CONSIDERED_ELEMS).collect()
        });
        let histogram = histogram(p.s, &row)?;
        Ok(Known { nulls: vardata.null_fraction()?, common, histogram, rows })
    }

    fn is_unknown(&self) -> bool {
        self.common.is_none() && self.histogram.is_none()
    }

    fn common(&self) -> &[(Datum, f32)] {
        self.common.as_deref().unwrap_or_default()
    }

    /// The part of the rows that are neither null nor common.
    fn rest(&self) -> f64 {
        1.0 - self.nulls - self.common().iter().map(|(_, part)| f64::from(*part)).sum::<f64>()
    }
}

/// `networkjoinsel_inner`: the part of the pairs of rows.
fn inner(
    p: &mut Planner<'_>,
    (operator, code): (Oid, i32),
    a: &Known,
    b: &Known,
) -> SqlResult<f64> {
    if a.is_unknown() || b.is_unknown() {
        return Ok((1.0 - a.nulls) * (1.0 - b.nulls) * default(operator));
    }
    let function = opcode(p.s, operator)?;
    let mut selec = 0.0;
    for (x, part) in a.common() {
        for (y, other) in b.common() {
            if holds(p.s, function, x, y)? {
                selec += f64::from(part * other);
            }
        }
    }
    if let Some(known) = &b.histogram {
        selec += b.rest() * common_with_histogram(a.common(), known, code)?;
    }
    if let Some(known) = &a.histogram {
        selec += a.rest() * common_with_histogram(b.common(), known, -code)?;
    }
    if let (Some(x), Some(y)) = (&a.histogram, &b.histogram) {
        selec += a.rest() * b.rest() * between_histograms(x, y, code);
    }
    Ok(selec)
}

/// `networkjoinsel_semi`: the part of the rows of the first with some row of the second.
fn semi(p: &mut Planner<'_>, (operator, code): (Oid, i32), a: &Known, b: &Known) -> SqlResult<f64> {
    if a.is_unknown() || b.is_unknown() {
        return Ok((1.0 - a.nulls) * (1.0 - b.nulls) * default(operator));
    }
    let function = opcode(p.s, operator)?;
    // How many rows the histogram of the second is of.
    let weight = b.rows.filter(|_| b.histogram.is_some()).map_or(0.0, |rows| b.rest() * rows);
    let mut has_match = |value: &Datum| -> SqlResult<f64> {
        for (known, _) in b.common() {
            if holds(p.s, function, value, known)? {
                return Ok(1.0);
            }
        }
        let Some(known) = b.histogram.as_ref().filter(|_| weight > 0.0) else { return Ok(0.0) };
        let part = value_selectivity(known, &Inet::read(value)?, -code);
        Ok(if part > 0.0 { (weight * part).min(1.0) } else { 0.0 })
    };
    let mut selec = 0.0;
    for (value, part) in a.common() {
        selec += f64::from(*part) * has_match(value)?;
    }
    if let Some(known) = a.histogram.as_ref().filter(|known| known.len() > 2) {
        let (mut sum, mut count) = (0.0, 0);
        for value in typical(known) {
            sum += has_match(&Datum::from(*value))?;
            count += 1;
        }
        selec += a.rest() * sum / f64::from(count);
    }
    Ok(selec)
}

fn holds(s: &mut Session, function: Oid, a: &Datum, b: &Datum) -> SqlResult<bool> {
    let result = s.call(function, Oid::INVALID, &[Some(a.clone()), Some(b.clone())])?;
    result.map_or(Ok(false), |r| r.as_bool())
}

/// Some of the values of a histogram, without the first and the last.
fn typical(known: &[Inet]) -> impl Iterator<Item = &Inet> {
    let inside = known.get(1..known.len().saturating_sub(1)).unwrap_or_default();
    let step = inside.len().saturating_sub(1) / MAX_CONSIDERED_ELEMS + 1;
    inside.iter().step_by(step)
}

/// `inet_hist_value_sel`: the part of a histogram for which the operator is true with a value on its right.
fn value_selectivity(known: &[Inet], query: &Inet, code: i32) -> f64 {
    if known.len() <= 1 {
        return 0.0;
    }
    let step = (known.len() - 2) / MAX_CONSIDERED_ELEMS + 1;
    let (mut matched, mut count) = (0.0, 0);
    let mut left = &known[0];
    let mut left_order = compare(left, query, code);
    for right in known[step..].iter().step_by(step) {
        let right_order = compare(right, query, code);
        if left_order.is_eq() && right_order.is_eq() {
            matched += 1.0;
        } else if (left_order.is_le() && right_order.is_ge())
            || (left_order.is_ge() && right_order.is_le())
        {
            // The value is inside the bin: how much of it depends on the bits that are different.
            let bits = divider(left, query, code).max(divider(right, query, code));
            if let Some(bits) = bits {
                matched += 1.0 / 2.0_f64.powi(bits);
            }
        }
        left = right;
        left_order = right_order;
        count += 1;
    }
    matched / f64::from(count)
}

/// `inet_mcv_hist_sel`: the part of the pairs of a common value and a row of the histogram.
fn common_with_histogram(common: &[(Datum, f32)], known: &[Inet], code: i32) -> SqlResult<f64> {
    let mut selec = 0.0;
    for (value, part) in common {
        selec += f64::from(*part) * value_selectivity(known, &Inet::read(value)?, -code);
    }
    Ok(selec)
}

/// `inet_hist_inclusion_join_sel`.
fn between_histograms(a: &[Inet], b: &[Inet], code: i32) -> f64 {
    if b.len() <= 2 {
        return 0.0;
    }
    let (mut matched, mut count) = (0.0, 0);
    for value in typical(b) {
        matched += value_selectivity(a, value, code);
        count += 1;
    }
    matched / f64::from(count)
}

/// `inet_inclusion_cmp`: equal when the operator can be true of the two, and else which goes first.
fn compare(left: &Inet, right: &Inet, code: i32) -> Ordering {
    if left.family() != right.family() {
        return left.family().cmp(&right.family());
    }
    let shared = left.bits.min(right.bits);
    if left.common_bits(right, shared) < shared {
        return left.bytes().cmp(right.bytes());
    }
    compare_masks(left, right, code)
}

/// `inet_masklen_inclusion_cmp`.
fn compare_masks(left: &Inet, right: &Inet, code: i32) -> Ordering {
    let holds = match left.bits.cmp(&right.bits) {
        Ordering::Greater => code >= 0,
        Ordering::Equal => (-1..=1).contains(&code),
        Ordering::Less => code <= 0,
    };
    if holds { Ordering::Equal } else { code.cmp(&0) }
}

/// `inet_hist_match_divider`: how many bits a limit of the histogram and the value differ in, of those that decide. `None`
/// when the operator cannot be true of them.
fn divider(limit: &Inet, query: &Inet, code: i32) -> Option<i32> {
    if limit.family() != query.family() || compare_masks(limit, query, code).is_ne() {
        return None;
    }
    let least = limit.bits.min(query.bits);
    let decisive = match code.cmp(&0) {
        Ordering::Less => limit.bits,
        Ordering::Greater => query.bits,
        Ordering::Equal => least,
    };
    let common = if least > 0 { limit.common_bits(query, least) } else { 0 };
    Some(i32::from(decisive) - i32::from(common))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_types::inet::parse;

    fn network(text: &str) -> Inet {
        parse(text, false).expect("a network")
    }

    #[test]
    fn a_network_is_equal_to_what_it_has() {
        let (wide, narrow) = (network("10.1.0.0/16"), network("10.1.2.0/24"));
        assert_eq!(compare(&narrow, &wide, 2), Ordering::Equal);
        assert_eq!(compare(&wide, &narrow, 2), Ordering::Greater);
        assert_eq!(compare(&wide, &narrow, -2), Ordering::Equal);
        assert_eq!(compare(&network("10.0.0.0/24"), &wide, 2), Ordering::Less);
        assert_eq!(compare(&network("::1"), &wide, 0), Ordering::Greater);
    }

    #[test]
    fn the_bits_that_differ_divide_a_bin() {
        let wide = network("10.1.0.0/16");
        assert_eq!(divider(&network("10.1.2.0/24"), &wide, 1), Some(0));
        assert_eq!(divider(&network("10.0.2.0/24"), &wide, 1), Some(1));
        assert_eq!(divider(&wide, &network("10.1.2.0/24"), 1), None);
    }
}
