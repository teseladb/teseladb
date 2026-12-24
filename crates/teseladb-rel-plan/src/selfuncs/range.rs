//! Translated from utils/adt/rangetypes_selfuncs.c and multirangetypes_selfuncs.c of the reference (see NOTICE): what part
//! of the rows the operators of ranges keep, from the histograms of their bounds and of their lengths. Of a multirange the
//! statistics know the range from its first bound to its last.

use teseladb_rel_core::ids::{pg_opclass, pg_operator as op, pg_range, pg_statistic};
use teseladb_rel_core::{CacheId, Datum, FnCall, Oid, Session, SqlError, SqlResult};
use teseladb_rel_data::multirange::Multirange;
use teseladb_rel_data::range::{Bound, Range, RangeInfo, multirange_info, range_info};
use teseladb_rel_data::support::typcache::family_function;
use teseladb_rel_nodes::{Const, Node};

use super::scalar::{DEFAULT_INEQ_SEL, DEFAULT_RANGE_INEQ_SEL};
use super::variable::{Restriction, VariableStats, get_restriction_variable};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::Planner;
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};
use crate::util::catalog::commutator;

/// What an operator asks of a range on its left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Left,
    Right,
    OverlapsLeft,
    OverlapsRight,
    Overlaps,
    HasValue,
    Has,
    IsIn {
        /// Whether the histogram of the lengths is read. The reference forgets a multirange in a range, and counts every
        /// length as short enough.
        lengths: bool,
    },
}

/// What the constant of an operator is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum With {
    Value,
    Range,
    Same,
}

fn number(operator: Oid) -> i32 {
    i32::try_from(operator.0).unwrap_or_default()
}

/// `default_range_selectivity` and `default_multirange_selectivity`.
fn default(operator: Oid) -> f64 {
    match number(operator) {
        op::OID_RANGE_CONTAINS_OP
        | op::OID_RANGE_CONTAINED_OP
        | op::OID_RANGE_CONTAINS_MULTIRANGE_OP
        | op::OID_RANGE_MULTIRANGE_CONTAINED_OP
        | op::OID_MULTIRANGE_CONTAINS_RANGE_OP
        | op::OID_MULTIRANGE_CONTAINS_MULTIRANGE_OP
        | op::OID_MULTIRANGE_RANGE_CONTAINED_OP
        | op::OID_MULTIRANGE_MULTIRANGE_CONTAINED_OP => 0.005,
        op::OID_RANGE_CONTAINS_ELEM_OP
        | op::OID_RANGE_ELEM_CONTAINED_OP
        | op::OID_MULTIRANGE_CONTAINS_ELEM_OP
        | op::OID_MULTIRANGE_ELEM_CONTAINED_OP => DEFAULT_RANGE_INEQ_SEL,
        op::OID_RANGE_LESS_OP
        | op::OID_RANGE_LESS_EQUAL_OP
        | op::OID_RANGE_GREATER_OP
        | op::OID_RANGE_GREATER_EQUAL_OP
        | op::OID_RANGE_LEFT_OP
        | op::OID_RANGE_RIGHT_OP
        | op::OID_RANGE_OVERLAPS_LEFT_OP
        | op::OID_RANGE_OVERLAPS_RIGHT_OP
        | op::OID_MULTIRANGE_LESS_OP
        | op::OID_MULTIRANGE_LESS_EQUAL_OP
        | op::OID_MULTIRANGE_GREATER_OP
        | op::OID_MULTIRANGE_GREATER_EQUAL_OP
        | op::OID_MULTIRANGE_LEFT_RANGE_OP
        | op::OID_MULTIRANGE_LEFT_MULTIRANGE_OP
        | op::OID_RANGE_LEFT_MULTIRANGE_OP
        | op::OID_MULTIRANGE_RIGHT_RANGE_OP
        | op::OID_MULTIRANGE_RIGHT_MULTIRANGE_OP
        | op::OID_RANGE_RIGHT_MULTIRANGE_OP
        | op::OID_MULTIRANGE_OVERLAPS_LEFT_RANGE_OP
        | op::OID_RANGE_OVERLAPS_LEFT_MULTIRANGE_OP
        | op::OID_MULTIRANGE_OVERLAPS_LEFT_MULTIRANGE_OP
        | op::OID_MULTIRANGE_OVERLAPS_RIGHT_RANGE_OP
        | op::OID_RANGE_OVERLAPS_RIGHT_MULTIRANGE_OP
        | op::OID_MULTIRANGE_OVERLAPS_RIGHT_MULTIRANGE_OP => DEFAULT_INEQ_SEL,
        // Those that ask whether they overlap, and any other.
        _ => 0.01,
    }
}

/// What an operator with a range on its left asks.
fn of_range(operator: Oid) -> Option<(Asks, With)> {
    let asks = match number(operator) {
        op::OID_RANGE_CONTAINS_ELEM_OP => return Some((Asks::HasValue, With::Value)),
        op::OID_RANGE_LESS_OP => Asks::Less,
        op::OID_RANGE_LESS_EQUAL_OP => Asks::LessEqual,
        op::OID_RANGE_GREATER_OP => Asks::Greater,
        op::OID_RANGE_GREATER_EQUAL_OP => Asks::GreaterEqual,
        op::OID_RANGE_LEFT_OP => Asks::Left,
        op::OID_RANGE_RIGHT_OP => Asks::Right,
        op::OID_RANGE_OVERLAPS_LEFT_OP => Asks::OverlapsLeft,
        op::OID_RANGE_OVERLAPS_RIGHT_OP => Asks::OverlapsRight,
        op::OID_RANGE_OVERLAP_OP => Asks::Overlaps,
        op::OID_RANGE_CONTAINS_OP => Asks::Has,
        op::OID_RANGE_CONTAINED_OP => Asks::IsIn { lengths: true },
        _ => return None,
    };
    Some((asks, With::Same))
}

/// What an operator with a multirange on its left asks.
fn of_multirange(operator: Oid) -> Option<(Asks, With)> {
    Some(match number(operator) {
        op::OID_MULTIRANGE_CONTAINS_ELEM_OP => (Asks::HasValue, With::Value),
        op::OID_RANGE_MULTIRANGE_CONTAINED_OP => (Asks::IsIn { lengths: false }, With::Range),
        op::OID_MULTIRANGE_CONTAINS_RANGE_OP => (Asks::Has, With::Range),
        op::OID_MULTIRANGE_OVERLAPS_RANGE_OP => (Asks::Overlaps, With::Range),
        op::OID_MULTIRANGE_OVERLAPS_LEFT_RANGE_OP => (Asks::OverlapsLeft, With::Range),
        op::OID_MULTIRANGE_OVERLAPS_RIGHT_RANGE_OP => (Asks::OverlapsRight, With::Range),
        op::OID_MULTIRANGE_LEFT_RANGE_OP => (Asks::Left, With::Range),
        op::OID_MULTIRANGE_RIGHT_RANGE_OP => (Asks::Right, With::Range),
        op::OID_MULTIRANGE_LESS_OP => (Asks::Less, With::Same),
        op::OID_MULTIRANGE_LESS_EQUAL_OP => (Asks::LessEqual, With::Same),
        op::OID_MULTIRANGE_GREATER_OP => (Asks::Greater, With::Same),
        op::OID_MULTIRANGE_GREATER_EQUAL_OP => (Asks::GreaterEqual, With::Same),
        op::OID_MULTIRANGE_LEFT_MULTIRANGE_OP => (Asks::Left, With::Same),
        op::OID_MULTIRANGE_RIGHT_MULTIRANGE_OP => (Asks::Right, With::Same),
        op::OID_MULTIRANGE_OVERLAPS_LEFT_MULTIRANGE_OP => (Asks::OverlapsLeft, With::Same),
        op::OID_MULTIRANGE_OVERLAPS_RIGHT_MULTIRANGE_OP => (Asks::OverlapsRight, With::Same),
        op::OID_MULTIRANGE_OVERLAPS_MULTIRANGE_OP => (Asks::Overlaps, With::Same),
        op::OID_MULTIRANGE_CONTAINS_MULTIRANGE_OP => (Asks::Has, With::Same),
        op::OID_MULTIRANGE_MULTIRANGE_CONTAINED_OP => (Asks::IsIn { lengths: true }, With::Same),
        _ => return None,
    })
}

/// The function `rangesel`.
pub fn rangesel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| selectivity(p, e, false))
}

/// The function `multirangesel`.
pub fn multirangesel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| selectivity(p, e, true))
}

fn selectivity(p: &mut Planner<'_>, e: &EstimateArgs, is_multirange: bool) -> SqlResult<f64> {
    let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
    let Some(Restriction { vardata, other: Node::Const(other), varonleft }) = found else {
        return Ok(default(e.operator));
    };
    let Some(value) = &other.constvalue else { return Ok(0.0) };
    let operator = if varonleft { e.operator } else { commutator(p.s, e.operator)? };
    let asked = if is_multirange { of_multirange(operator) } else { of_range(operator) };
    let Some((asks, with)) = asked else { return Ok(default(operator)) };
    let info = if is_multirange { multirange_info } else { range_info };
    let info = match with {
        // Of an operator of two types that are the same the type can be another, such as a domain.
        With::Same if other.consttype != vardata.vartype => return Ok(default(operator)),
        _ => info(p.s, vardata.vartype)?,
    };
    let Some(range) = constant_range(p.s, &info, with, is_multirange, &other, value)? else {
        return Ok(default(operator));
    };
    let of = Of { info: &info, vardata: &vardata };
    Ok(clamp_probability(of.selectivity(p, asks, &range, default(operator))?))
}

/// The constant as a range; `None` when it is of another type.
fn constant_range(
    s: &mut Session,
    info: &RangeInfo,
    with: With,
    is_multirange: bool,
    other: &Const,
    value: &Datum,
) -> SqlResult<Option<Range>> {
    Ok(match with {
        With::Value if other.consttype == info.subtype => {
            let bound = |lower| Bound { value: Some(value.clone()), inclusive: true, lower };
            let (lower, upper) = (bound(true), bound(false));
            Some(Range { empty: false, lower, upper, ..Range::empty(info.type_oid) })
        }
        With::Range if other.consttype == info.type_oid => Some(Range::from_datum(value, info)?),
        With::Same if is_multirange => Some(Multirange::from_datum(value, info)?.span(s, info)?),
        With::Same => Some(Range::from_datum(value, info)?),
        _ => None,
    })
}

/// A column of ranges.
struct Of<'a> {
    info: &'a RangeInfo,
    vardata: &'a VariableStats,
}

impl Of<'_> {
    /// `calc_rangesel`.
    fn selectivity(
        &self,
        p: &mut Planner<'_>,
        asks: Asks,
        with: &Range,
        default: f64,
    ) -> SqlResult<f64> {
        let mut empty = 0.0;
        if let Some(row) = self.vardata.stats.clone() {
            let kind = pg_statistic::STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM;
            if let Some(slot) = stats_slot(p.s, &row, kind, None, SLOT_NUMBERS)? {
                let [part] = slot.numbers[..] else {
                    return Err(SqlError::internal("invalid empty fraction statistic"));
                };
                empty = f64::from(part);
            }
        }
        let selec = if with.empty {
            match asks {
                Asks::Overlaps
                | Asks::OverlapsLeft
                | Asks::OverlapsRight
                | Asks::Left
                | Asks::Right
                | Asks::Less => 0.0,
                Asks::IsIn { .. } | Asks::LessEqual => empty,
                Asks::Has | Asks::GreaterEqual => 1.0,
                Asks::Greater => 1.0 - empty,
                Asks::HasValue => return Err(SqlError::internal("a value is not an empty range")),
            }
        } else {
            let full = (1.0 - empty) * self.of_histogram(p, asks, with)?.unwrap_or(default);
            // An empty range is in any other.
            if matches!(asks, Asks::IsIn { .. }) { full + empty } else { full }
        };
        Ok(clamp_probability(selec * (1.0 - self.vardata.null_fraction()?)))
    }

    /// `calc_hist_selectivity`: the part of the ranges with values; `None` without statistics.
    fn of_histogram(
        &self,
        p: &mut Planner<'_>,
        asks: Asks,
        with: &Range,
    ) -> SqlResult<Option<f64>> {
        let compare = compare_function(p.s, self.info)?;
        let subdiff = self.info.subdiff;
        if !self.vardata.may_call(p, compare)?
            || (subdiff.is_valid() && !self.vardata.may_call(p, subdiff)?)
        {
            return Ok(None);
        }
        let Some(row) = self.vardata.stats.clone() else { return Ok(None) };
        let kind = pg_statistic::STATISTIC_KIND_BOUNDS_HISTOGRAM;
        let bounds = stats_slot(p.s, &row, kind, None, SLOT_VALUES)?.unwrap_or_default().values;
        if bounds.len() < 2 {
            return Ok(None);
        }
        let (mut lowers, mut uppers) = (Vec::new(), Vec::new());
        for value in &bounds {
            let range = Range::from_datum(value, self.info)?;
            if range.empty {
                return Err(SqlError::internal("bounds histogram contains an empty range"));
            }
            lowers.push(range.lower);
            uppers.push(range.upper);
        }
        let mut lengths = Vec::new();
        if matches!(asks, Asks::Has | Asks::IsIn { lengths: true }) {
            let kind = pg_statistic::STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM;
            let slot = stats_slot(p.s, &row, kind, None, SLOT_VALUES)?.unwrap_or_default();
            lengths = slot.values.iter().map(Datum::as_f64).collect::<SqlResult<_>>()?;
            if lengths.len() < 2 {
                return Ok(None);
            }
        }
        let known = Histograms { info: self.info, lowers, uppers, lengths };
        known.selectivity(p.s, asks, with).map(Some)
    }
}

/// The function that orders the bounds of a type of ranges.
fn compare_function(s: &mut Session, info: &RangeInfo) -> SqlResult<Oid> {
    let row = s.need(CacheId::Rangetype, &[info.type_oid.into()])?;
    let class = s.need(CacheId::Claoid, &[row.oid(pg_range::RNGSUBOPC)?.into()])?;
    let input = class.oid(pg_opclass::OPCINTYPE)?;
    family_function(s, class.oid(pg_opclass::OPCFAMILY)?, input, input, 1)
}

/// The histograms of a column.
struct Histograms<'a> {
    info: &'a RangeInfo,
    lowers: Vec<Bound>,
    uppers: Vec<Bound>,
    lengths: Vec<f64>,
}

impl Histograms<'_> {
    fn selectivity(&self, s: &mut Session, asks: Asks, with: &Range) -> SqlResult<f64> {
        let (lower, upper) = (&with.lower, &with.upper);
        Ok(match asks {
            Asks::Less => self.below(s, lower, &self.lowers, false)?,
            Asks::LessEqual => self.below(s, lower, &self.lowers, true)?,
            Asks::Greater => 1.0 - self.below(s, lower, &self.lowers, false)?,
            Asks::GreaterEqual => 1.0 - self.below(s, lower, &self.lowers, true)?,
            Asks::Left => self.below(s, lower, &self.uppers, false)?,
            Asks::Right => 1.0 - self.below(s, upper, &self.lowers, true)?,
            Asks::OverlapsRight => 1.0 - self.below(s, lower, &self.lowers, false)?,
            Asks::OverlapsLeft => self.below(s, upper, &self.uppers, true)?,
            Asks::Overlaps | Asks::HasValue => {
                // Those that are on neither side.
                let left = self.below(s, lower, &self.uppers, false)?;
                1.0 - (left + (1.0 - self.below(s, upper, &self.lowers, true)?))
            }
            Asks::Has => self.has(s, lower, upper)?,
            Asks::IsIn { .. } if lower.value.is_none() => {
                self.below(s, upper, &self.uppers, true)?
            }
            Asks::IsIn { .. } if upper.value.is_none() => {
                1.0 - self.below(s, lower, &self.lowers, false)?
            }
            Asks::IsIn { .. } => self.is_in(s, lower, &upper.flipped())?,
        })
    }

    /// `rbound_bsearch`: the last bound of a histogram before another, or up to it.
    fn last_before(
        &self,
        s: &mut Session,
        value: &Bound,
        bounds: &[Bound],
        or_equal: bool,
    ) -> SqlResult<Option<usize>> {
        let (mut low, mut high) = (0, bounds.len());
        while low < high {
            let middle = (low + high) / 2;
            let order = self.info.compare_bounds(s, &bounds[middle], value)?;
            if order.is_lt() || (or_equal && order.is_eq()) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Ok(low.checked_sub(1))
    }

    /// `calc_hist_selectivity_scalar`: the part of the bounds before another.
    fn below(
        &self,
        s: &mut Session,
        value: &Bound,
        bounds: &[Bound],
        or_equal: bool,
    ) -> SqlResult<f64> {
        let bins = bounds.len() as f64 - 1.0;
        let Some(at) = self.last_before(s, value, bounds, or_equal)? else { return Ok(0.0) };
        let mut selec = at as f64 / bins;
        if let Some(next) = bounds.get(at + 1) {
            selec += self.place(s, value, (&bounds[at], next))? / bins;
        }
        Ok(selec)
    }

    /// The distance between two values, if the type measures it.
    fn subtract(&self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<Option<f64>> {
        if !self.info.subdiff.is_valid() {
            return Ok(None);
        }
        let args = [Some(a.clone()), Some(b.clone())];
        let result = s.call(self.info.subdiff, self.info.collation, &args)?;
        result.map(|r| r.as_f64()).transpose()
    }

    /// `get_position`: where in a bin a bound is, from 0 to 1.
    fn place(&self, s: &mut Session, value: &Bound, bin: (&Bound, &Bound)) -> SqlResult<f64> {
        const MIDDLE: f64 = 0.5;
        Ok(match (&bin.0.value, &bin.1.value) {
            (Some(from), Some(to)) => {
                let Some(value) = &value.value else { return Ok(MIDDLE) };
                let Some(width) = self.subtract(s, to, from)?.filter(|w| *w > 0.0) else {
                    return Ok(MIDDLE);
                };
                let place = self.subtract(s, value, from)?.unwrap_or(f64::NAN) / width;
                if place.is_nan() { MIDDLE } else { place.clamp(0.0, 1.0) }
            }
            (None, Some(_)) => f64::from(!(value.value.is_none() && value.lower)),
            (Some(_), None) => f64::from(value.value.is_none() && !value.lower),
            (None, None) => MIDDLE,
        })
    }

    /// `get_distance`.
    fn distance(&self, s: &mut Session, a: &Bound, b: &Bound) -> SqlResult<f64> {
        Ok(match (&a.value, &b.value) {
            (Some(from), Some(to)) => {
                self.subtract(s, to, from)?.filter(|d| *d >= 0.0).unwrap_or(1.0)
            }
            (None, None) if a.lower == b.lower => 0.0,
            _ => f64::INFINITY,
        })
    }

    /// `calc_hist_selectivity_contained`: the part of the ranges inside others. `end` is the upper bound as a lower one.
    fn is_in(&self, s: &mut Session, lower: &Bound, end: &Bound) -> SqlResult<f64> {
        let Some(last) = self.last_before(s, end, &self.lowers, false)? else { return Ok(0.0) };
        let last = last.min(self.lowers.len() - 2);
        let bins = self.lowers.len() as f64 - 1.0;
        let mut width = self.place(s, end, (&self.lowers[last], &self.lowers[last + 1]))?;
        let (mut before, mut sum) = (0.0, 0.0);
        for at in (0..=last).rev() {
            let bin = (&self.lowers[at], &self.lowers[at + 1]);
            let is_last = self.info.compare_bounds(s, bin.0, lower)?.is_lt();
            let distance = if is_last {
                width = (width - self.place(s, lower, bin)?).max(0.0);
                self.distance(s, lower, end)?
            } else {
                self.distance(s, bin.0, end)?
            };
            sum += length_part(&self.lengths, before, distance, true) * width / bins;
            if is_last {
                break;
            }
            width = 1.0;
            before = distance;
        }
        Ok(sum)
    }

    /// `calc_hist_selectivity_contains`: the part of the ranges with another inside.
    fn has(&self, s: &mut Session, lower: &Bound, upper: &Bound) -> SqlResult<f64> {
        let Some(last) = self.last_before(s, lower, &self.lowers, true)? else { return Ok(0.0) };
        let last = last.min(self.lowers.len() - 2);
        let bins = self.lowers.len() as f64 - 1.0;
        let mut width = self.place(s, lower, (&self.lowers[last], &self.lowers[last + 1]))?;
        let mut before = self.distance(s, lower, upper)?;
        let mut sum = 0.0;
        for at in (0..=last).rev() {
            let distance = self.distance(s, &self.lowers[at], upper)?;
            let part = 1.0 - length_part(&self.lengths, before, distance, false);
            sum += part * width / bins;
            width = 1.0;
            before = distance;
        }
        Ok(sum)
    }
}

/// `get_len_position`: where in a bin a length is.
fn length_place(value: f64, from: f64, to: f64) -> f64 {
    match (from.is_infinite(), to.is_infinite()) {
        (false, false) if value.is_infinite() => 0.5,
        (false, false) => 1.0 - (to - value) / (to - from),
        (true, false) => 1.0,
        (true, true) => 0.0,
        (false, true) => 0.5,
    }
}

/// `calc_length_hist_frac`: the mean, for the lengths between two, of the part of the ranges shorter than each.
fn length_part(lengths: &[f64], from: f64, to: f64, or_equal: bool) -> f64 {
    if to < 0.0 {
        return 0.0;
    }
    if to.is_infinite() && or_equal {
        return 1.0;
    }
    let shorter = |length: f64, than: f64| length < than || (or_equal && length <= than);
    let found = lengths.partition_point(|length| shorter(*length, from));
    if found >= lengths.len() {
        return 1.0;
    }
    let bins = lengths.len() - 1;
    let part = |at: usize, place: f64| (at as f64 + place) / bins as f64;
    let mut at = found.saturating_sub(1);
    let place = if found == 0 { 0.0 } else { length_place(from, lengths[at], lengths[at + 1]) };
    let (mut b, mut part_b) = (from, part(at, place));
    if to == from {
        return part_b;
    }
    // The area below the line of the parts, bin by bin.
    let mut area = 0.0;
    let mut add = |part_a: f64, part_b: f64, width: f64| {
        if part_a > 0.0 || part_b > 0.0 {
            area += 0.5 * (part_b + part_a) * width;
        }
    };
    while at < bins && shorter(lengths[at + 1], to) {
        let (a, part_a) = (b, part_b);
        b = lengths[at + 1];
        part_b = part(at, 0.0);
        add(part_a, part_b, b - a);
        at += 1;
    }
    let place = if at >= bins || lengths[at] == lengths[at + 1] {
        0.0
    } else {
        length_place(to, lengths[at], lengths[at + 1])
    };
    add(part_b, part(at, place), to - b);
    if area.is_infinite() && to.is_infinite() { 0.5 } else { area / (to - from) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTHS: [f64; 3] = [0.0, 10.0, 20.0];

    #[test]
    fn a_length_is_between_the_known_ones() {
        assert_eq!(length_part(&LENGTHS, 5.0, 5.0, true), 0.25);
        assert_eq!(length_part(&LENGTHS, 30.0, 40.0, true), 1.0);
        assert_eq!(length_part(&LENGTHS, 0.0, -1.0, true), 0.0);
        assert_eq!(length_part(&LENGTHS, 0.0, f64::INFINITY, true), 1.0);
    }

    #[test]
    fn without_lengths_every_range_is_short_enough() {
        assert_eq!(length_part(&[], 0.0, 100.0, true), 1.0);
    }

    #[test]
    fn a_length_without_end_is_in_the_middle_of_what_has_none() {
        assert_eq!(length_place(3.0, 1.0, f64::INFINITY), 0.5);
        assert_eq!(length_place(3.0, f64::INFINITY, f64::INFINITY), 0.0);
        assert_eq!(length_place(3.0, 1.0, 5.0), 0.5);
    }
}
