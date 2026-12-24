//! Translated from utils/adt/array_selfuncs.c of the reference (see NOTICE): what part of the rows `@>`, `<@` and `&&`
//! between arrays keep.

use std::cmp::Ordering;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_operator, pg_statistic};
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::variable::{Restriction, VariableStats, examine_variable, get_restriction_variable};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::{Planner, RootId};
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};
use crate::util::typcache::{base_type, is_true_array, type_ops};

const DEFAULT_CONTAIN_SEL: f64 = 0.005;
const DEFAULT_OVERLAP_SEL: f64 = 0.01;
/// How much work the distribution of `<@` is worth.
const EFFORT: usize = 100;

const OVERLAP: Oid = Oid(pg_operator::OID_ARRAY_OVERLAP_OP as u32);
const CONTAINS: Oid = Oid(pg_operator::OID_ARRAY_CONTAINS_OP as u32);
const CONTAINED: Oid = Oid(pg_operator::OID_ARRAY_CONTAINED_OP as u32);

fn default_sel(operator: Oid) -> f64 {
    if operator == OVERLAP { DEFAULT_OVERLAP_SEL } else { DEFAULT_CONTAIN_SEL }
}

/// `get_base_element_type`: the type of the elements of an array, under any domains; 0 for another type.
pub fn base_element_type(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    let info = base_type(s, type_oid)?;
    Ok(if is_true_array(&info)? { info.element } else { Oid::INVALID })
}

/// The function `arraycontsel`.
pub fn arraycontsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| array_containment(p, e.root, e.operator, &e.args, e.var_relid))
}

/// The function `arraycontjoinsel`.
pub fn arraycontjoinsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |_, e: &EstimateArgs| Ok(default_sel(e.operator)))
}

/// What part of the rows a condition of containment keeps, by one of the three operators of arrays.
pub fn array_containment(
    p: &mut Planner<'_>,
    root: RootId,
    mut operator: Oid,
    args: &[Node],
    var_relid: i32,
) -> SqlResult<f64> {
    let found = get_restriction_variable(p, root, args, var_relid)?;
    let Some(Restriction { vardata, other: Node::Const(other), varonleft }) = found else {
        return Ok(default_sel(operator));
    };
    let Some(value) = &other.constvalue else { return Ok(0.0) };
    if !varonleft {
        operator = match operator {
            CONTAINS => CONTAINED,
            CONTAINED => CONTAINS,
            other => other,
        };
    }
    let element = base_element_type(p.s, other.consttype)?;
    if !element.is_valid() || element != base_element_type(p.s, vardata.vartype)? {
        return Ok(default_sel(operator));
    }
    Ok(clamp_probability(calc_arraycontsel(p, &vardata, value, element, operator)?))
}

/// The most common elements of a column, how often each one is and how many different ones the arrays have.
#[derive(Default)]
struct Common {
    elements: Vec<Datum>,
    numbers: Vec<f32>,
    histogram: Vec<f32>,
}

impl Common {
    /// The frequencies, if there are as many as there should be.
    fn frequencies(&self) -> Option<&[f32]> {
        (self.numbers.len() == self.elements.len() + 3).then_some(&*self.numbers)
    }
}

/// Compares elements as their type does.
struct Compare<'a> {
    s: &'a mut Session,
    function: Oid,
    collation: Oid,
}

impl Compare<'_> {
    fn compare(&mut self, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        let args = [Some(a.clone()), Some(b.clone())];
        match self.s.call(self.function, self.collation, &args)? {
            Some(order) => Ok(order.as_i32()?.cmp(&0)),
            None => Err(SqlError::internal(format!("function {} returned NULL", self.function))),
        }
    }

    fn sort(&mut self, values: &mut [Datum]) -> SqlResult<()> {
        let mut failed = None;
        values.sort_by(|a, b| {
            self.compare(a, b).unwrap_or_else(|e| {
                failed.get_or_insert(e);
                Ordering::Equal
            })
        });
        failed.map_or(Ok(()), Err)
    }
}

/// The comparison of a type, what is known of the elements of a column and the part of its rows that is not null. `None`
/// when the type has no order.
fn known_of(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    element: Oid,
    with_histogram: bool,
) -> SqlResult<Option<(Oid, Common, f64)>> {
    let function = type_ops(p.s, element)?.compare;
    if !function.is_valid() {
        return Ok(None);
    }
    let Some(row) = vardata.stats.clone() else {
        return Ok(Some((function, Common::default(), 1.0)));
    };
    if !vardata.may_call(p, function)? {
        return Ok(Some((function, Common::default(), 1.0)));
    }
    let mut common = Common::default();
    let kind = pg_statistic::STATISTIC_KIND_MCELEM;
    if let Some(slot) = stats_slot(p.s, &row, kind, None, SLOT_VALUES | SLOT_NUMBERS)? {
        common.elements = slot.values;
        common.numbers = slot.numbers;
        if with_histogram {
            let kind = pg_statistic::STATISTIC_KIND_DECHIST;
            let slot = stats_slot(p.s, &row, kind, None, SLOT_NUMBERS)?;
            common.histogram = slot.map(|s| s.numbers).unwrap_or_default();
        }
    }
    Ok(Some((function, common, 1.0 - vardata.null_fraction()?)))
}

fn calc_arraycontsel(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    value: &Datum,
    element: Oid,
    operator: Oid,
) -> SqlResult<f64> {
    let Some((function, common, not_null)) = known_of(p, vardata, element, operator == CONTAINED)?
    else {
        return Ok(default_sel(operator));
    };
    let info = p.s.type_info(element)?;
    let array = Array::from_datum(value, info.layout)?;
    let has_null = array.values.iter().any(Option::is_none);
    let mut values: Vec<Datum> = array.values.into_iter().flatten().collect();
    // An array never contains one with a null.
    if has_null && operator == CONTAINS {
        return Ok(0.0);
    }
    let mut compare = Compare { s: p.s, function, collation: info.collation };
    compare.sort(&mut values)?;
    let selec = match operator {
        CONTAINS | OVERLAP => contain_overlap(&mut compare, &common, &values, operator)?,
        CONTAINED => contained(&mut compare, &common, &values)?,
        other => {
            return Err(SqlError::internal(format!(
                "arraycontsel called for unrecognized operator {other}"
            )));
        }
    };
    Ok(selec * not_null)
}

fn floor_log2(n: usize) -> usize {
    n.checked_ilog2().unwrap_or(0) as usize
}

/// The rest of the elements are at most half as common as the last one kept.
fn unknown_element(minfreq: f32) -> f64 {
    DEFAULT_CONTAIN_SEL.min(f64::from(minfreq / 2.0))
}

fn contain_overlap(
    compare: &mut Compare<'_>,
    common: &Common,
    values: &[Datum],
    operator: Oid,
) -> SqlResult<f64> {
    let known = common.elements.len();
    let numbers = common.frequencies();
    let minfreq = numbers.map_or(2.0 * DEFAULT_CONTAIN_SEL as f32, |n| n[known]);
    let search = values.len() * floor_log2(known) < known + values.len();
    let mut selec = if operator == CONTAINS { 1.0 } else { 0.0 };
    let mut at = 0;
    for (i, value) in values.iter().enumerate() {
        if i > 0 && compare.compare(&values[i - 1], value)?.is_eq() {
            continue;
        }
        let matched = if search {
            find_next(compare, &common.elements, value, &mut at)?
        } else {
            advance(compare, &common.elements, value, &mut at, |_| ())?
        };
        let element = match numbers {
            Some(numbers) if matched => {
                at += 1;
                f64::from(numbers[at - 1])
            }
            _ => unknown_element(minfreq),
        };
        selec = clamp_probability(if operator == CONTAINS {
            selec * element
        } else {
            selec + element - selec * element
        });
    }
    Ok(selec)
}

/// Goes over the common elements below a value, one by one, and says whether the next is the value.
fn advance(
    compare: &mut Compare<'_>,
    elements: &[Datum],
    value: &Datum,
    at: &mut usize,
    mut passed: impl FnMut(usize),
) -> SqlResult<bool> {
    while let Some(element) = elements.get(*at) {
        match compare.compare(element, value)? {
            Ordering::Less => passed(*at),
            order => return Ok(order.is_eq()),
        }
        *at += 1;
    }
    Ok(false)
}

fn find_next(
    compare: &mut Compare<'_>,
    elements: &[Datum],
    value: &Datum,
    at: &mut usize,
) -> SqlResult<bool> {
    let (mut low, mut high) = (*at, elements.len());
    while low < high {
        let middle = (low + high - 1) / 2;
        match compare.compare(&elements[middle], value)? {
            Ordering::Equal => {
                *at = middle;
                return Ok(true);
            }
            Ordering::Less => low = middle + 1,
            Ordering::Greater => high = middle,
        }
    }
    *at = low;
    Ok(false)
}

/// The part of the arrays all of whose elements are in the constant, supposing that each element comes by itself and
/// correcting it with how many different ones the arrays have.
fn contained(compare: &mut Compare<'_>, common: &Common, values: &[Datum]) -> SqlResult<f64> {
    let known = common.elements.len();
    let Some(numbers) = common.frequencies() else { return Ok(DEFAULT_CONTAIN_SEL) };
    let [histogram @ .., avg_count] = &*common.histogram else { return Ok(DEFAULT_CONTAIN_SEL) };
    if histogram.len() < 2 {
        return Ok(DEFAULT_CONTAIN_SEL);
    }
    let minfreq = numbers[known];
    let null_elements = numbers[known + 2];
    let mut rest = *avg_count;
    let mut mult = 1.0f32;
    let mut elements: Vec<f32> = Vec::with_capacity(values.len());
    let mut at = 0;
    for (i, value) in values.iter().enumerate() {
        if i > 0 && compare.compare(&values[i - 1], value)?.is_eq() {
            continue;
        }
        let matched = advance(compare, &common.elements, value, &mut at, |n| {
            mult *= 1.0 - numbers[n];
            rest -= numbers[n];
        })?;
        if matched {
            elements.push(numbers[at]);
            rest -= numbers[at];
            at += 1;
        } else {
            elements.push(unknown_element(minfreq) as f32);
        }
    }
    for number in &numbers[at..known] {
        mult *= 1.0 - number;
        rest -= number;
    }
    // The elements that are not among the common ones follow the law of Poisson.
    mult = (f64::from(mult) * f64::from(-rest).exp()) as f32;
    if known + elements.len() > 0 && elements.len() > EFFORT * known / (known + elements.len()) {
        let (b, effort) = (known as f64, EFFORT as f64);
        let most = (((b * b + 4.0 * effort * b).sqrt() - b) / 2.0) as usize;
        elements.sort_by(|a, b| b.total_cmp(a));
        elements = elements.into_iter().take(most).collect();
    }
    let count = elements.len();
    let dist = distribution(&elements, count, 0.0);
    let known_dist = distribution(&numbers[..known], count, rest);
    let parts = histogram_parts(histogram, count);
    let mut selec = 0.0f32;
    for i in 0..=count {
        if known_dist[i] > 0.0 {
            selec += parts[i] * mult * dist[i] / known_dist[i];
        }
    }
    Ok(clamp_probability(f64::from(selec * (1.0 - null_elements))))
}

/// `calc_hist`: the part of the arrays with each number of different elements, from 0 to `n`.
fn histogram_parts(histogram: &[f32], n: usize) -> Vec<f32> {
    let frac = 1.0 / (histogram.len() - 1) as f32;
    let mut parts = Vec::with_capacity(n + 1);
    let (mut i, mut before) = (0, 0.0f32);
    for k in 0..=n {
        let from = i;
        while i < histogram.len() && histogram[i] <= k as f32 {
            i += 1;
        }
        if i == from {
            parts.push(if before > 0.0 { frac / before } else { 0.0 });
            continue;
        }
        let after = histogram.get(i).map_or(0.0, |next| next - histogram[i - 1]);
        let mut value = (i - from - 1) as f32;
        if after > 0.0 {
            value += 0.5 / after;
        }
        if before > 0.0 {
            value += 0.5 / before;
        }
        parts.push(frac * value);
        before = after;
    }
    parts
}

/// `calc_distr`: the probability that each number of some independent events happen, from 0 to `m`, with others that
/// follow the law of Poisson with mean `rest`.
fn distribution(p: &[f32], m: usize, rest: f32) -> Vec<f32> {
    let mut row = vec![0.0f32; m + 1];
    row[0] = 1.0;
    for (i, t) in p.iter().enumerate() {
        let before = row.clone();
        for j in 0..=(i + 1).min(m) {
            let mut value = 0.0;
            if j <= i {
                value += before[j] * (1.0 - t);
            }
            if j > 0 {
                value += before[j - 1] * t;
            }
            row[j] = value;
        }
    }
    if f64::from(rest) > DEFAULT_CONTAIN_SEL {
        let before = std::mem::replace(&mut row, vec![0.0; m + 1]);
        let mut t = f64::from(-rest).exp() as f32;
        for i in 0..=m {
            for j in 0..=m - i {
                row[j + i] += before[j] * t;
            }
            t *= rest / (i + 1) as f32;
        }
    }
    row
}

/// The part of the rows a constant `= ANY (column)` or `<> ALL (column)` keeps, and so on. `None` when it cannot be
/// said this way.
pub fn scalararraysel_containment(
    p: &mut Planner<'_>,
    root: RootId,
    sides: (&Node, &Node),
    element: Oid,
    (is_equality, use_or): (bool, bool),
    var_relid: i32,
) -> SqlResult<Option<f64>> {
    let (left, right) = sides;
    let vardata = examine_variable(p, root, right, var_relid)?;
    let (Some(_), Node::Const(left)) = (vardata.rel, left) else { return Ok(None) };
    let Some(value) = &left.constvalue else { return Ok(Some(0.0)) };
    // `<> ANY` is the opposite of `= ALL`.
    let use_or = use_or == is_equality;
    let Some((function, common, not_null)) = known_of(p, &vardata, element, !use_or)? else {
        return Ok(None);
    };
    let collation = p.s.type_info(element)?.collation;
    let mut compare = Compare { s: p.s, function, collation };
    let value = std::slice::from_ref(value);
    let selec = if use_or {
        contain_overlap(&mut compare, &common, value, CONTAINS)?
    } else {
        contained(&mut compare, &common, value)?
    };
    let selec = selec * not_null;
    Ok(Some(clamp_probability(if is_equality { selec } else { 1.0 - selec })))
}

#[cfg(test)]
#[path = "array_tests.rs"]
mod tests;
