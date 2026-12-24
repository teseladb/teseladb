//! Translated from utils/adt/selfuncs.c of the reference (see NOTICE): what part of the rows a comparison with a value
//! keeps.

use teseladb_rel_core::ids::{pg_operator, pg_statistic, pg_type};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlResult};
use teseladb_rel_nodes::{BoolTestType, Node, NullTestType};

use super::convert::to_scalars;
use super::ends::{End, actual_end};
use super::variable::{
    Restriction, SELF_ITEM_POINTER, VariableStats, examine_variable, get_restriction_variable,
    num_distinct,
};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::{Planner, RootId};
use crate::path::clausesel::{Within, clause_selectivity};
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};
use crate::util::catalog::{commutator, negator, opcode};
use crate::util::opfamily::are_compatible;

/// What `=` keeps when nothing is known.
pub const DEFAULT_EQ_SEL: f64 = 0.005;
/// What `<` and the like keep when nothing is known.
pub const DEFAULT_INEQ_SEL: f64 = 0.333_333_333_333_333_3;
/// What two limits keep when nothing is known.
pub const DEFAULT_RANGE_INEQ_SEL: f64 = 0.005;
/// The part of the rows that are null, or `UNKNOWN`, when nothing is known.
const DEFAULT_UNK_SEL: f64 = 0.005;
/// `=` of `boolean`.
pub const BOOLEAN_EQUAL: Oid = Oid(pg_operator::BOOLEAN_EQUAL_OPERATOR as u32);

/// The function `eqsel`.
pub fn eqsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| equality(p, e, false))
}

/// The function `neqsel`.
pub fn neqsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| equality(p, e, true))
}

/// The function `scalarltsel`.
pub fn scalarltsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| inequality(p, e, false, false))
}

/// The function `scalarlesel`.
pub fn scalarlesel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| inequality(p, e, false, true))
}

/// The function `scalargtsel`.
pub fn scalargtsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| inequality(p, e, true, false))
}

/// The function `scalargesel`.
pub fn scalargesel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| inequality(p, e, true, true))
}

fn equality(p: &mut Planner<'_>, e: &EstimateArgs, negate: bool) -> SqlResult<f64> {
    let default = if negate { 1.0 - DEFAULT_EQ_SEL } else { DEFAULT_EQ_SEL };
    // Of `<>`, what `=` leaves out.
    let operator = if negate { negator(p.s, e.operator)? } else { e.operator };
    if !operator.is_valid() {
        return Ok(default);
    }
    let Some(found) = get_restriction_variable(p, e.root, &e.args, e.var_relid)? else {
        return Ok(default);
    };
    let Restriction { vardata, other, varonleft } = found;
    let with = Comparison { operator, collation: e.collation, varonleft };
    match other {
        Node::Const(c) => var_eq_const(p, &vardata, with, c.constvalue.as_ref(), negate),
        _ => var_eq_non_const(p, &vardata, negate),
    }
}

/// How a column is compared with a value.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct Comparison {
    pub operator: Oid,
    pub collation: Oid,
    pub varonleft: bool,
}

impl Comparison {
    /// Whether the comparison holds for one of the values of the statistics.
    pub fn holds(
        &self,
        p: &mut Planner<'_>,
        function: Oid,
        known: &Datum,
        value: &Datum,
    ) -> SqlResult<bool> {
        let (known, value) = (Some(known.clone()), Some(value.clone()));
        let args = if self.varonleft { [known, value] } else { [value, known] };
        let result = p.s.call(function, self.collation, &args)?;
        result.map_or(Ok(false), |r| r.as_bool())
    }
}

fn unique_selectivity(p: &Planner<'_>, vardata: &VariableStats) -> Option<f64> {
    let tuples = p.st[vardata.rel?].tuples;
    (vardata.isunique && tuples >= 1.0).then(|| 1.0 / tuples)
}

/// `var_eq_const`: the part of the rows where a column is, or is not, a value.
pub fn var_eq_const(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    with: Comparison,
    value: Option<&Datum>,
    negate: bool,
) -> SqlResult<f64> {
    // The operator is strict.
    let Some(value) = value else { return Ok(0.0) };
    let nulls = vardata.null_fraction()?;
    let function = opcode(p.s, with.operator)?;
    let selec = if let Some(unique) = unique_selectivity(p, vardata) {
        unique
    } else if let Some(row) = vardata.stats.clone()
        && vardata.may_call(p, function)?
    {
        let mcv = pg_statistic::STATISTIC_KIND_MCV;
        let slot =
            stats_slot(p.s, &row, mcv, None, SLOT_VALUES | SLOT_NUMBERS)?.unwrap_or_default();
        let mut common = None;
        for (known, number) in slot.values.iter().zip(&slot.numbers) {
            if with.holds(p, function, known, value)? {
                common = Some(f64::from(*number));
                break;
            }
        }
        match common {
            Some(number) => number,
            None => uncommon(p, vardata, &slot.numbers, nulls)?,
        }
    } else {
        1.0 / num_distinct(p, vardata)?.0
    };
    Ok(clamp_probability(if negate { 1.0 - selec - nulls } else { selec }))
}

/// The part of the rows with a value that is not one of the common ones, supposing all of those as common as each other.
fn uncommon(
    p: &Planner<'_>,
    vardata: &VariableStats,
    numbers: &[f32],
    nulls: f64,
) -> SqlResult<f64> {
    let common: f64 = numbers.iter().map(|n| f64::from(*n)).sum();
    let mut selec = clamp_probability(1.0 - common - nulls);
    let others = num_distinct(p, vardata)?.0 - numbers.len() as f64;
    if others > 1.0 {
        selec /= others;
    }
    // It cannot be more common than the least common of them.
    Ok(numbers.last().map_or(selec, |last| selec.min(f64::from(*last))))
}

/// `var_eq_non_const`: the same with a value that is not known yet.
pub fn var_eq_non_const(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    negate: bool,
) -> SqlResult<f64> {
    let nulls = vardata.null_fraction()?;
    let selec = if let Some(unique) = unique_selectivity(p, vardata) {
        unique
    } else if let Some(row) = vardata.stats.clone() {
        let distinct = num_distinct(p, vardata)?.0;
        let selec = if distinct > 1.0 { (1.0 - nulls) / distinct } else { 1.0 - nulls };
        let mcv = pg_statistic::STATISTIC_KIND_MCV;
        let slot = stats_slot(p.s, &row, mcv, None, SLOT_NUMBERS)?.unwrap_or_default();
        slot.numbers.first().map_or(selec, |first| selec.min(f64::from(*first)))
    } else {
        1.0 / num_distinct(p, vardata)?.0
    };
    Ok(clamp_probability(if negate { 1.0 - selec - nulls } else { selec }))
}

fn inequality(
    p: &mut Planner<'_>,
    e: &EstimateArgs,
    mut greater: bool,
    or_equal: bool,
) -> SqlResult<f64> {
    let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
    let Some(Restriction { vardata, other: Node::Const(other), varonleft }) = found else {
        return Ok(DEFAULT_INEQ_SEL);
    };
    let Some(value) = &other.constvalue else { return Ok(0.0) };
    let mut operator = e.operator;
    if !varonleft {
        operator = commutator(p.s, operator)?;
        if !operator.is_valid() {
            return Ok(DEFAULT_INEQ_SEL);
        }
        greater = !greater;
    }
    let bound = Bound { operator, greater, or_equal, collation: e.collation };
    scalarineqsel(p, &vardata, bound, (value, other.consttype))
}

/// The side of a value where the rows are.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct Bound {
    pub operator: Oid,
    pub greater: bool,
    pub or_equal: bool,
    pub collation: Oid,
}

/// `scalarineqsel`: the part of the rows on a side of a value.
pub fn scalarineqsel(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    bound: Bound,
    value: (&Datum, Oid),
) -> SqlResult<f64> {
    if vardata.stats.is_none() {
        return by_place(p, vardata, bound, value);
    }
    let function = opcode(p.s, bound.operator)?;
    let with = Comparison { operator: bound.operator, collation: bound.collation, varonleft: true };
    let (common, all_common) = mcv_selectivity(p, vardata, with, value.0)?;
    let histogram = ineq_histogram_selectivity(p, vardata, bound, function, value)?;
    let rest = 1.0 - vardata.null_fraction()? - all_common;
    // Without a histogram, half of the others.
    Ok(clamp_probability(rest * histogram.unwrap_or(0.5) + common))
}

/// A condition on `ctid`: the pages say how many rows are before it.
fn by_place(
    p: &Planner<'_>,
    vardata: &VariableStats,
    bound: Bound,
    value: (&Datum, Oid),
) -> SqlResult<f64> {
    let (value, of) = value;
    let is_ctid = matches!(&vardata.var, Node::Var(v) if v.varattno == SELF_ITEM_POINTER);
    let Some(rel) = vardata.rel.filter(|_| is_ctid && of == pg_type::TIDOID) else {
        return Ok(DEFAULT_INEQ_SEL);
    };
    let (pages, tuples) = (p.st[rel].pages, p.st[rel].tuples);
    if pages == 0.0 {
        return Ok(1.0);
    }
    let bytes = value.as_bytes()?;
    let half = |at: usize| {
        bytes.get(at..at + 2).and_then(|b| b.try_into().ok()).map_or(0, u16::from_le_bytes)
    };
    let mut block = f64::from(u32::from(half(0)) << 16 | u32::from(half(2)));
    let mut density = tuples / (pages - 0.5);
    // The last page is half full.
    if block >= pages - 1.0 {
        density *= 0.5;
    }
    if density > 0.0 {
        block += (f64::from(half(4)) / density).min(1.0);
    }
    let mut selec = block / (pages - 0.5);
    if bound.or_equal == bound.greater && tuples >= 1.0 {
        selec -= 1.0 / tuples;
    }
    Ok(clamp_probability(if bound.greater { 1.0 - selec } else { selec }))
}

/// `mcv_selectivity`: the part of the rows with common values that hold a condition, and with any common value.
pub fn mcv_selectivity(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    with: Comparison,
    value: &Datum,
) -> SqlResult<(f64, f64)> {
    let function = opcode(p.s, with.operator)?;
    mcv_selectivity_of(p, vardata, function, with, value)
}

/// The same with the function of the comparison, for one that is not of an operator.
pub fn mcv_selectivity_of(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    function: Oid,
    with: Comparison,
    value: &Datum,
) -> SqlResult<(f64, f64)> {
    let Some(row) = vardata.stats.clone() else { return Ok((0.0, 0.0)) };
    if !vardata.may_call(p, function)? {
        return Ok((0.0, 0.0));
    }
    let mcv = pg_statistic::STATISTIC_KIND_MCV;
    let slot = stats_slot(p.s, &row, mcv, None, SLOT_VALUES | SLOT_NUMBERS)?.unwrap_or_default();
    let (mut held, mut all) = (0.0, 0.0);
    for (known, number) in slot.values.iter().zip(&slot.numbers) {
        if with.holds(p, function, known, value)? {
            held += f64::from(*number);
        }
        all += f64::from(*number);
    }
    Ok((held, all))
}

/// `ineq_histogram_selectivity`: the part of the rows of the histogram on a side of a value; `None` without one.
pub fn ineq_histogram_selectivity(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    bound: Bound,
    function: Oid,
    value: (&Datum, Oid),
) -> SqlResult<Option<f64>> {
    let Some(row) = vardata.stats.clone() else { return Ok(None) };
    if !vardata.may_call(p, function)? {
        return Ok(None);
    }
    let kind = pg_statistic::STATISTIC_KIND_HISTOGRAM;
    let mut slot = stats_slot(p.s, &row, kind, None, SLOT_VALUES)?.unwrap_or_default();
    let values = &mut slot.values;
    if values.len() < 2 {
        return Ok(None);
    }
    let last = values.len() - 1;
    // The ends can have moved since the statistics were taken, and an index says where they are now.
    let mut have_end = false;
    let with = Comparison { operator: bound.operator, collation: bound.collation, varonleft: true };
    let bins = values.len() as f64 - 1.0;
    let selec =
        if slot.collation == bound.collation && are_compatible(p.s, slot.op, bound.operator)? {
            let mut low = 0;
            let mut high = values.len();
            if last == 1
                && let Some(first) = actual_end(p, vardata, slot.op, bound.collation, End::First)?
            {
                values[0] = first;
                let end = actual_end(p, vardata, slot.op, bound.collation, End::Last)?;
                have_end = end.is_some();
                if let Some(end) = end {
                    values[1] = end;
                }
            }
            while low < high {
                let probe = (low + high) / 2;
                if last > 1 && (probe == 0 || probe == last) {
                    let end = if probe == 0 { End::First } else { End::Last };
                    let found = actual_end(p, vardata, slot.op, bound.collation, end)?;
                    have_end = found.is_some();
                    if let Some(found) = found {
                        values[probe] = found;
                    }
                }
                if with.holds(p, function, &values[probe], value.0)? != bound.greater {
                    low = probe + 1;
                } else {
                    high = probe;
                }
            }
            let below = if low == 0 {
                0.0
            } else if low >= values.len() {
                1.0
            } else {
                let bin = (&values[low - 1], &values[low]);
                part_below(p, vardata, bound, value, (low, bin), bins)?
            };
            if bound.greater { 1.0 - below } else { below }
        } else {
            // The order of the histogram is another: its values are only a sample.
            let mut held = 0;
            for known in &*values {
                held += usize::from(with.holds(p, function, known, value.0)?);
            }
            held as f64 / values.len() as f64
        };
    if have_end {
        return Ok(Some(clamp_probability(selec)));
    }
    // The column can have changed since, so no limit is taken as certain.
    let cutoff = 0.01 / bins;
    Ok(Some(selec.clamp(cutoff, 1.0 - cutoff)))
}

/// The part of the histogram below a value that is in one of its bins.
fn part_below(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    bound: Bound,
    value: (&Datum, Oid),
    bin: (usize, (&Datum, &Datum)),
    bins: f64,
) -> SqlResult<f64> {
    let (i, (from, to)) = bin;
    let mut equal = 0.0;
    if i == 1 || bound.greater == bound.or_equal {
        let mut others = num_distinct(p, vardata)?.0;
        if let Some(row) = vardata.stats.clone() {
            let mcv = pg_statistic::STATISTIC_KIND_MCV;
            let slot = stats_slot(p.s, &row, mcv, None, SLOT_NUMBERS)?;
            others -= slot.map_or(0.0, |slot| slot.numbers.len() as f64);
        }
        if others > 1.0 {
            equal = 1.0 / others;
        }
    }
    let scaled = to_scalars(p.s, value, bound.collation, (from, to, vardata.vartype))?;
    let within = match scaled {
        Some([_, low, high]) if high <= low => 0.5,
        Some([value, low, _]) if value <= low => 0.0,
        Some([value, _, high]) if value >= high => 1.0,
        Some([value, low, high]) => {
            let part = (value - low) / (high - low);
            if (0.0..=1.0).contains(&part) { part } else { 0.5 }
        }
        None => 0.5,
    };
    let mut below = (i as f64 - 1.0 + within) / bins;
    // The first bin has its lower limit too, and the others do not.
    if i == 1 {
        below += equal * (1.0 - within);
    }
    if bound.greater == bound.or_equal {
        below -= equal;
    }
    Ok(below)
}

/// `boolvarsel`: the part of the rows where an expression is true.
pub fn boolvarsel(
    p: &mut Planner<'_>,
    root: RootId,
    node: &Node,
    var_relid: i32,
) -> SqlResult<f64> {
    let vardata = examine_variable(p, root, node, var_relid)?;
    if vardata.stats.is_some() {
        let with = Comparison { operator: BOOLEAN_EQUAL, collation: Oid::INVALID, varonleft: true };
        return var_eq_const(p, &vardata, with, Some(&true.into()), false);
    }
    Ok(if matches!(node, Node::FuncExpr(_)) { 0.333_333_3 } else { 0.5 })
}

/// `booltestsel`: the part of the rows where an expression `IS TRUE` and the like.
pub fn booltestsel(
    p: &mut Planner<'_>,
    root: RootId,
    test: BoolTestType,
    node: &Node,
    within: Within<'_>,
) -> SqlResult<f64> {
    use BoolTestType::{IsFalse, IsNotFalse, IsNotTrue, IsNotUnknown, IsTrue, IsUnknown};
    let vardata = examine_variable(p, root, node, within.var_relid)?;
    let Some(row) = vardata.stats.clone() else {
        return Ok(match test {
            IsUnknown => DEFAULT_UNK_SEL,
            IsNotUnknown => 1.0 - DEFAULT_UNK_SEL,
            IsTrue | IsNotFalse => clause_selectivity(p, root, node, within)?,
            IsFalse | IsNotTrue => 1.0 - clause_selectivity(p, root, node, within)?,
        });
    };
    let nulls = vardata.null_fraction()?;
    let mcv = pg_statistic::STATISTIC_KIND_MCV;
    let slot = stats_slot(p.s, &row, mcv, None, SLOT_VALUES | SLOT_NUMBERS)?.unwrap_or_default();
    let (yes, no) = match (slot.values.first(), slot.numbers.first()) {
        (Some(value), Some(number)) => {
            let number = f64::from(*number);
            let yes = if value.as_bool()? { number } else { 1.0 - number - nulls };
            (yes, 1.0 - yes - nulls)
        }
        _ => ((1.0 - nulls) / 2.0, (1.0 - nulls) / 2.0),
    };
    Ok(clamp_probability(match test {
        IsUnknown => nulls,
        IsNotUnknown => 1.0 - nulls,
        IsTrue => yes,
        IsNotTrue => 1.0 - yes,
        IsFalse => no,
        IsNotFalse => 1.0 - no,
    }))
}

/// `nulltestsel`: the part of the rows where an expression is null, or is not.
pub fn nulltestsel(
    p: &mut Planner<'_>,
    root: RootId,
    test: NullTestType,
    node: &Node,
    var_relid: i32,
) -> SqlResult<f64> {
    let vardata = examine_variable(p, root, node, var_relid)?;
    let nulls = if vardata.stats.is_some() {
        vardata.null_fraction()?
    } else if matches!(&vardata.var, Node::Var(v) if v.varattno < 0) {
        0.0
    } else {
        DEFAULT_UNK_SEL
    };
    Ok(clamp_probability(if test == NullTestType::IsNull { nulls } else { 1.0 - nulls }))
}
