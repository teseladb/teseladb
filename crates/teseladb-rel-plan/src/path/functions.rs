//! Translated from `set_function_size_estimates` of optimizer/path/costsize.c, `expression_returns_set_rows` of
//! optimizer/util/clauses.c, `get_function_rows` of optimizer/util/plancat.c and the helpers of `generate_series` and `unnest`
//! of the reference (see NOTICE): how many rows a function gives.

use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{Datum, Oid, SqlResult, functions};
use teseladb_rel_nodes::Node;
use teseladb_rel_types::datetime::Interval;
use teseladb_rel_types::numeric::{self, Numeric};
use teseladb_rel_types::support::Arg;

use super::all::set_baserel_size;
use crate::info::{Planner, RelId, RootId};
use crate::selfuncs::clamp_row_est;
use crate::util::catalog::{function_row, set_opfuncid};
use crate::util::const_fold::estimate_expression_value;
use crate::util::cost::estimate_array_length;
use crate::util::helper::{self, Answer, Helper, Request};

const USECS_PER_DAY: f64 = 86_400_000_000.0;
const DAYS_PER_MONTH: f64 = 30.0;

/// `set_function_size_estimates`: as many rows as the function that gives more.
pub fn set_function_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let functions = p.st[root].rte(p.st[rel].relid)?.functions.clone();
    let mut tuples = 0.0f64;
    for node in &functions {
        let Node::RangeTblFunction(function) = node else { continue };
        let expr = function.funcexpr.as_ref().unwrap_or(&Node::Null);
        tuples = tuples.max(set_rows(p, root, expr)?);
    }
    p.st[rel].tuples = tuples;
    set_baserel_size(p, root, rel)
}

/// `expression_returns_set_rows`.
pub fn set_rows(p: &mut Planner<'_>, root: RootId, node: &Node) -> SqlResult<f64> {
    let function = match node {
        Node::FuncExpr(e) if e.funcretset => e.funcid,
        Node::OpExpr(e) if e.opretset => {
            let mut function = e.opfuncid;
            set_opfuncid(p.s, e.opno, &mut function)?;
            function
        }
        _ => return Ok(1.0),
    };
    let row = function_row(p.s, function)?;
    let known = match (Helper::of_row(p.s, &row)?, node) {
        // Those of the catalogs know the calls and not the operators.
        (Some(Helper::Ours(helper)), Node::FuncExpr(e)) => helper_rows(p, root, helper, &e.args)?,
        (Some(Helper::Called(helper)), _) => {
            let request = Request::Rows { root, function, node: node.clone() };
            match helper::ask(p.s, Some(p.st), helper, request)? {
                Some(Answer::Rows(rows)) => Some(rows),
                _ => None,
            }
        }
        _ => None,
    };
    let rows = match known {
        Some(rows) => rows,
        None => row.need(pg_proc::PROROWS)?.as_f32()?.into(),
    };
    Ok(clamp_row_est(rows))
}

/// What the helper of a function answers to `SupportRequestRows`, if it has one that knows.
fn helper_rows(
    p: &mut Planner<'_>,
    root: RootId,
    helper: Oid,
    args: &[Node],
) -> SqlResult<Option<f64>> {
    let series = [
        functions::F_GENERATE_SERIES_INT4_SUPPORT,
        functions::F_GENERATE_SERIES_INT8_SUPPORT,
        functions::F_GENERATE_SERIES_TIMESTAMP_SUPPORT,
        functions::F_GENERATE_SERIES_NUMERIC_SUPPORT,
    ];
    let is_array = helper == functions::F_ARRAY_UNNEST_SUPPORT;
    if !is_array && !series.contains(&helper) {
        return Ok(None);
    }
    let params = p.st.glob.bound_params.clone();
    let mut known = Vec::with_capacity(args.len());
    for arg in args {
        known.push(estimate_expression_value(p.s, params.as_ref(), arg.clone())?);
    }
    if is_array {
        let array = known.first().unwrap_or(&Node::Null);
        return estimate_array_length(p.s, Some(&mut p.st.view(root)), array).map(Some);
    }
    let count = if helper == functions::F_GENERATE_SERIES_TIMESTAMP_SUPPORT {
        3
    } else {
        known.len().min(3)
    };
    let values: Vec<_> = known
        .iter()
        .take(count)
        .map(|node| match node {
            Node::Const(c) => Some(c.constvalue.clone()),
            _ => None,
        })
        .collect();
    if values.iter().any(|value| matches!(value, Some(None))) {
        // With a null there are no rows.
        return Ok(Some(0.0));
    }
    let Some(values) = values.into_iter().map(Option::flatten).collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    let [start, finish, step @ ..] = &values[..] else { return Ok(None) };
    match helper {
        functions::F_GENERATE_SERIES_TIMESTAMP_SUPPORT => {
            let Some(step) = step.first() else { return Ok(None) };
            timestamp_series(start.as_i64()?, finish.as_i64()?, &Interval::read(step)?)
        }
        functions::F_GENERATE_SERIES_NUMERIC_SUPPORT => {
            let read = |value: &Datum| Numeric::from_bytes(value.as_bytes()?);
            let step = step.first().map(read).transpose()?.unwrap_or_else(Numeric::one);
            numeric_series(&read(start)?, &read(finish)?, &step)
        }
        _ => {
            let read = |value: &Datum| match value {
                Datum::Int4(v) => Ok(f64::from(*v)),
                value => value.as_i64().map(|v| v as f64),
            };
            let step = step.first().map(read).transpose()?.unwrap_or(1.0);
            let (start, finish) = (read(start)?, read(finish)?);
            Ok((step != 0.0).then(|| ((finish - start + step) / step).floor()))
        }
    }
}

/// `generate_series_timestamp_support`.
fn timestamp_series(start: i64, finish: i64, step: &Interval) -> SqlResult<Option<f64>> {
    let is_finite = |moment: i64| moment != i64::MIN && moment != i64::MAX;
    let Some(all) = finish.checked_sub(start) else { return Ok(None) };
    let days = f64::from(step.months) * DAYS_PER_MONTH + f64::from(step.days);
    let step = days * USECS_PER_DAY + step.time as f64;
    if !is_finite(start) || !is_finite(finish) || step == 0.0 {
        return Ok(None);
    }
    Ok(Some((all as f64 / step + 1.0).floor()))
}

/// `generate_series_numeric_support`.
fn numeric_series(start: &Numeric, finish: &Numeric, step: &Numeric) -> SqlResult<Option<f64>> {
    if [start, finish, step].iter().any(|n| n.is_special()) || step.is_zero() {
        return Ok(None);
    }
    let all = numeric::sub(finish, start)?;
    // A zero counts as positive.
    if (all.signum() < 0) != (step.signum() < 0) {
        return Ok(Some(0.0));
    }
    Ok(Some(numeric::div_trunc(&all, step)?.to_f64() + 1.0))
}
