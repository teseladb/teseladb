//! Translated from `matchingsel` and what it uses of utils/adt/selfuncs.c, and from utils/adt/geo_selfuncs.c, of the
//! reference (see NOTICE): the estimates of operators of which only their result on the values known says something.

use teseladb_rel_core::ids::pg_statistic;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;

use super::scalar::{Comparison, mcv_selectivity_of};
use super::variable::{Restriction, VariableStats, get_restriction_variable};
use super::{EstimateArgs, clamp_probability, estimate};
use crate::info::Planner;
use crate::stats::slot::{SLOT_VALUES, stats_slot};
use crate::util::catalog::opcode;

/// What an operator that looks for something in a value keeps when nothing is known.
const DEFAULT_MATCHING_SEL: f64 = 0.010;
/// A histogram with fewer values says nothing.
const LEAST_VALUES: usize = 10;
/// A histogram with fewer values is not enough by itself.
const ENOUGH_VALUES: usize = 100;

/// The functions `areasel` and `areajoinsel`: a comparison of areas keeps the same of any column.
pub fn area(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(0.005)))
}

/// The functions `positionsel` and `positionjoinsel`.
pub fn position(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(0.1)))
}

/// The functions `contsel` and `contjoinsel`.
pub fn contained(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(0.001)))
}

/// The function `matchingjoinsel`.
pub fn matchingjoinsel(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(DEFAULT_MATCHING_SEL)))
}

/// The function `matchingsel`.
pub fn matchingsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| generic_restriction_selectivity(p, e, DEFAULT_MATCHING_SEL))
}

/// `generic_restriction_selectivity`: the part of the values of the statistics for which the operator is true.
pub fn generic_restriction_selectivity(
    p: &mut Planner<'_>,
    e: &EstimateArgs,
    default: f64,
) -> SqlResult<f64> {
    let Some(found) = get_restriction_variable(p, e.root, &e.args, e.var_relid)? else {
        return Ok(default);
    };
    let Restriction { vardata, other: Node::Const(other), varonleft } = found else {
        return Ok(default);
    };
    let Some(value) = &other.constvalue else { return Ok(0.0) };
    let function = opcode(p.s, e.operator)?;
    let with = Comparison { operator: e.operator, collation: e.collation, varonleft };
    let (common, all_common) = mcv_selectivity_of(p, &vardata, function, with, value)?;
    let selec = histogram_sample(p, &vardata, function, with, value)?.or_else(default);
    Ok(clamp_probability(selec * (1.0 - vardata.null_fraction()? - all_common) + common))
}

/// What the values of a histogram say of a condition.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// The part of them for which it is true, if they are enough to say it.
    held: Option<f64>,
    size: usize,
}

impl Sample {
    /// Whether another estimate changes the result.
    pub fn needs_more(&self) -> bool {
        self.size < ENOUGH_VALUES
    }

    /// The part of the rows, with an estimate made without the values to complete a small histogram. It is never none nor
    /// all.
    pub fn or_else(&self, other: f64) -> f64 {
        let selec = match self.held {
            None => other,
            Some(held) if self.needs_more() => {
                let weight = self.size as f64 / ENOUGH_VALUES as f64;
                held * weight + other * (1.0 - weight)
            }
            Some(held) => held,
        };
        selec.clamp(0.0001, 0.9999)
    }
}

/// `histogram_selectivity`: tries a condition on the values of the histogram, without the first and the last, which are
/// seldom typical.
pub fn histogram_sample(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    function: Oid,
    with: Comparison,
    value: &Datum,
) -> SqlResult<Sample> {
    let Some(row) = vardata.stats.clone() else { return Ok(Sample::default()) };
    if !vardata.may_call(p, function)? {
        return Ok(Sample::default());
    }
    let kind = pg_statistic::STATISTIC_KIND_HISTOGRAM;
    let values = stats_slot(p.s, &row, kind, None, SLOT_VALUES)?.unwrap_or_default().values;
    let size = values.len();
    if size < LEAST_VALUES {
        return Ok(Sample { held: None, size });
    }
    let typical = &values[1..size - 1];
    let mut held = 0;
    for known in typical {
        held += usize::from(with.holds(p, function, known, value)?);
    }
    Ok(Sample { held: Some(held as f64 / typical.len() as f64), size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_histogram_is_completed() {
        let sample = |held, size| Sample { held, size }.or_else(0.5);
        assert_eq!(sample(None, 4), 0.5);
        assert_eq!(sample(Some(0.1), 50), 0.3);
        assert_eq!(sample(Some(0.1), 100), 0.1);
        assert_eq!((sample(Some(0.0), 101), sample(Some(1.0), 101)), (0.0001, 0.9999));
    }
}
