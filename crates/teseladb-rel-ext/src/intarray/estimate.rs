//! How many rows a `query_int` gives, from the statistics of the column.

use teseladb_rel_core::ids::pg_operator::OID_ARRAY_OVERLAP_OP;
use teseladb_rel_core::ids::pg_statistic::STATISTIC_KIND_MCELEM;
use teseladb_rel_core::ids::pg_type::INT4ARRAYOID;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;
use teseladb_rel_plan::selfuncs::array::array_containment;
use teseladb_rel_plan::selfuncs::variable::{Restriction, VariableStats, get_restriction_variable};
use teseladb_rel_plan::selfuncs::{clamp_probability, estimate};
use teseladb_rel_plan::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};

use super::query::{Operator, Query};
use crate::support::sibling_type;

/// What is taken for an equality of which nothing is known.
pub const DEFAULT: f64 = 0.005;

/// What is taken for a join of two arrays by whether they share an element (`DEFAULT_OVERLAP_SEL`), and by whether one has
/// those of the other (`DEFAULT_CONTAIN_SEL`).
const JOINED_BY_OVERLAP: f64 = 0.01;
const JOINED_BY_CONTENT: f64 = 0.005;

/// The part of the rows that an operator of the extension over arrays keeps, which is that of the one of the server that does
/// the same.
pub fn of_arrays(s: &mut Session, c: &FnCall<'_>, same_as: i32) -> SqlResult<Option<Datum>> {
    estimate(s, c, |p, e| array_containment(p, e.root, Oid(same_as as u32), &e.args, e.var_relid))
}

/// The same for a join.
pub fn of_joined_arrays(same_as: i32) -> SqlResult<Option<Datum>> {
    let part = if same_as == OID_ARRAY_OVERLAP_OP { JOINED_BY_OVERLAP } else { JOINED_BY_CONTENT };
    Ok(Some(Datum::Float8(part)))
}

/// The commonest elements of a column.
#[derive(Clone, Copy, Debug)]
pub struct Commonest<'a> {
    /// The elements, in order.
    pub values: &'a [i32],
    /// The part of the rows that have each one.
    pub frequencies: &'a [f32],
    /// The least of those parts.
    pub least: f32,
}

/// The part of the rows that are not null that meet the query.
pub fn selectivity(query: &Query, commonest: Option<Commonest<'_>>) -> SqlResult<f64> {
    query.fold(
        |value| {
            let Some(common) = commonest else { return DEFAULT };
            let part = match common.values.binary_search(&value) {
                Ok(i) => f64::from(common.frequencies[i]),
                // One that is not common is taken for half as common as the last of them.
                Err(_) => f64::from(common.least / 2.0).min(DEFAULT),
            };
            clamp_probability(part)
        },
        |operator, a, b| {
            let b = b.unwrap_or_default();
            let part = match operator {
                Operator::Not => 1.0 - a,
                Operator::And => a * b,
                Operator::Or => a + b - a * b,
            };
            clamp_probability(part)
        },
    )
}

/// The function `_int_matchsel`, of the operators `@@` and `~~`.
pub fn matches(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let function = c.info.oid;
    estimate(s, c, |p, e| {
        let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
        let Some(Restriction { vardata, other: Node::Const(query), .. }) = found else {
            return Ok(DEFAULT);
        };
        if vardata.vartype != INT4ARRAYOID {
            return Ok(DEFAULT);
        }
        let Some(value) = &query.constvalue else { return Ok(0.0) };
        if sibling_type(p.s, function, "query_int")? != Some(query.consttype) {
            return Ok(DEFAULT);
        }
        of_column(p.s, &vardata, &Query::from_datum(value)?)
    })
}

/// The part of the rows of a column that meet the query, with what is known of its elements.
fn of_column(s: &mut Session, column: &VariableStats, query: &Query) -> SqlResult<f64> {
    let kind = STATISTIC_KIND_MCELEM;
    let slot = match &column.stats {
        Some(row) => stats_slot(s, row, kind, None, SLOT_VALUES | SLOT_NUMBERS)?,
        None => None,
    };
    let slot = slot.unwrap_or_default();
    let values = slot.values.iter().map(Datum::as_i32).collect::<SqlResult<Vec<_>>>()?;
    // After the part of the rows of each element go the least of them, the most and that of the null elements.
    let commonest = match slot.numbers.split_at_checked(values.len()) {
        Some((frequencies, &[least, _, _])) => {
            Some(Commonest { values: &values, frequencies, least })
        }
        _ => None,
    };
    let part = selectivity(query, commonest)?;
    Ok(clamp_probability(part * (1.0 - column.null_fraction()?)))
}
