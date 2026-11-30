//! The aggregates a leaf fragment answers from the statistics of its range instead of reading it (025, the original's
//! `AggregateStatistics` rule of its physical optimizer): `count(*)` without a filter, from the exact count of the
//! range's documents at the statement's mark (007 FR-039).
//!
//! The original answers the whole aggregation at planning time when every file's statistics are exact. The node
//! decides range by range, where each range is: the coordinator lets a fragment that [`counts_only`] answer so
//! ([`FragmentSpec::statistics`]), the node of the range gives the count when its view holds it exactly at the mark,
//! and sends the partial state of the count ([`count_states`]) in place of the rows; a range that cannot give it is
//! scanned as before. The coordinator's final half merges the states it receives either way, so the result is the
//! scan's.
//!
//! `min` and `max` are not answered so: the node's zone maps hold every version of a block (history, replaced
//! versions, intents) and compare the stored values across types, where a column of the statement takes only the
//! values of its type, so no block's zone gives the column's least or greatest value.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Int64Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::fragment::{AggregateSpec, ExprSpec, FragmentSpec, Literal, PartialSpec};
use crate::physical_planner::OperatorSpec;

/// Whether `aggregate` counts the rows it is given: `count` of no argument or of literals that are never null,
/// without `DISTINCT`, an order or a `FILTER`.
fn counts_rows(aggregate: &AggregateSpec) -> bool {
    let never_null = |arg: &ExprSpec| {
        matches!(
            arg,
            ExprSpec::Literal(
                Literal::Boolean(_)
                    | Literal::Int64(_)
                    | Literal::Float64(_)
                    | Literal::Utf8(_)
                    | Literal::Binary(_)
            )
        )
    };
    aggregate.function == "count"
        && !aggregate.distinct
        && aggregate.order.is_empty()
        && aggregate.filter.is_none()
        && aggregate.args.iter().all(never_null)
}

/// Whether the fragment `spec` gives only counts of the rows of its range: the partial half of an aggregation without
/// groups whose every aggregate counts its rows, straight over the scan (no filter, projection or limit between) of a
/// collection without an archive the fragment adds.
#[must_use]
pub fn counts_only(spec: &FragmentSpec) -> bool {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &spec.partial else {
        return false;
    };
    group_by.is_empty()
        && !aggregates.is_empty()
        && aggregates.iter().all(counts_rows)
        && spec.filter.is_none()
        && spec.project.is_empty()
        && spec.scan.limit.is_none()
        && !spec.archive
}

/// Whether the fragment `spec` may answer from its range's statistics: its coordinator lets it, and it
/// [`counts_only`].
#[must_use]
pub fn from_statistics(spec: &FragmentSpec) -> bool {
    spec.statistics && counts_only(spec)
}

/// What the partial half of an aggregation that [`counts_only`] gives over `rows` rows, of its output `schema` (one
/// `Int64` count state per aggregate): the batch a fragment answered from statistics sends.
///
/// # Errors
///
/// A state that is not an `Int64` count (the caller then scans), or a count past the largest `Int64`.
pub fn count_states(schema: &SchemaRef, rows: u64) -> Result<RecordBatch> {
    let rows = i64::try_from(rows)
        .map_err(|_| SqlError::Execution("a count past the largest integer".into()))?;
    let columns = schema
        .fields()
        .iter()
        .map(|field| match field.data_type() {
            DataType::Int64 => Ok(Rc::new(Int64Array::from(vec![rows])) as ArrayRef),
            other => Err(SqlError::Internal(format!("a count state of type {other}"))),
        })
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(SqlError::Internal("a count without its state".into()));
    }
    Ok(RecordBatch::try_new(Rc::clone(schema), columns)?)
}

/// Whether a leaf stage whose operators are `operators` gives only counts of its rows, so that each of its fragments
/// answers from the statistics of its range where the range can give them: what `EXPLAIN` shows.
#[must_use]
pub fn leaf_counts_only(operators: &[OperatorSpec]) -> bool {
    let [OperatorSpec::Scan(scan), OperatorSpec::Aggregate(aggregate)] = operators else {
        return false;
    };
    if !scan.filters.is_empty()
        || scan.fetch.is_some()
        || !aggregate.group_by.is_empty()
        || aggregate.aggregates.is_empty()
    {
        return false;
    }
    let schema = &aggregate.input_schema;
    aggregate.aggregates.iter().enumerate().all(|(index, each)| {
        let filter = aggregate.filters.get(index).and_then(Option::as_ref);
        crate::leaf::aggregate_spec(each, filter, schema).is_ok_and(|spec| counts_rows(&spec))
    })
}

/// The line `EXPLAIN` gives a leaf stage whose fragments answer from statistics.
pub const EXPLAIN_LINE: &str = "statistics: count(*) of each range at the statement's mark; a range that cannot give it is scanned";
