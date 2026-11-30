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
//! `min(x)` and `max(x)` without a filter are answered the same way ([`bounds_only`], [`bound_states`]), from the
//! bounds the column blocks keep of each field type by type (`teseladb_keys::columns::Bounds`): the node of the range
//! gives them when every document of a piece at the mark is in a block the scan takes whole, each keeping the
//! field's bounds, and the type of the column can be read from them (`teseladb_sql::source::bounds`). The zone maps
//! are not used: they hold every version of a block and compare the stored values across types, where a column of
//! the statement takes only the values of its types.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::fragment::{AggregateSpec, ExprSpec, FragmentSpec, Literal, PartialSpec};
use crate::physical_planner::OperatorSpec;
use crate::stage::{Stage, StageKind};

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
/// [`counts_only`] or gives only [`bounds_only`].
#[must_use]
pub fn from_statistics(spec: &FragmentSpec) -> bool {
    spec.statistics && (counts_only(spec) || bounds_only(spec).is_some())
}

/// A `min` or a `max` of a column of the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    /// The column, by its name in the scan.
    pub column: String,
    /// `max`; `min` otherwise.
    pub greatest: bool,
}

/// The column and the end of `aggregate` when it is `min` or `max` of one column of the scan, without `DISTINCT`
/// (whose partial state is another), an order or a `FILTER`.
fn bound_of(aggregate: &AggregateSpec) -> Option<Bound> {
    let greatest = match aggregate.function.as_str() {
        "min" => false,
        "max" => true,
        _ => return None,
    };
    let [ExprSpec::Column(column)] = aggregate.args.as_slice() else { return None };
    let plain = !aggregate.distinct && aggregate.order.is_empty() && aggregate.filter.is_none();
    plain.then(|| Bound { column: column.clone(), greatest })
}

/// The bounds the fragment `spec` gives, when it gives only `min` and `max` of columns of its range: the partial half
/// of an aggregation without groups whose every aggregate is one, straight over the scan (no filter, projection or
/// limit between) of a collection without an archive the fragment adds.
#[must_use]
pub fn bounds_only(spec: &FragmentSpec) -> Option<Vec<Bound>> {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &spec.partial else {
        return None;
    };
    let straight = group_by.is_empty()
        && !aggregates.is_empty()
        && spec.filter.is_none()
        && spec.project.is_empty()
        && spec.scan.limit.is_none()
        && !spec.archive;
    if !straight {
        return None;
    }
    aggregates.iter().map(bound_of).collect()
}

/// What the partial half of an aggregation that gives only [`bounds_only`] gives, of its output `schema` (one state
/// per aggregate, of the column's type: its least or greatest value), from `values`, one array of one row for each
/// aggregate: the batch a fragment answered from statistics sends.
///
/// # Errors
///
/// A number of values or a type that is not the state's (the caller then scans).
pub fn bound_states(schema: &SchemaRef, values: Vec<ArrayRef>) -> Result<RecordBatch> {
    let fits = values.len() == schema.fields().len()
        && !values.is_empty()
        && values
            .iter()
            .zip(schema.fields().iter())
            .all(|(v, f)| v.len() == 1 && v.data_type() == f.data_type());
    if !fits {
        return Err(SqlError::Internal("bounds that are not the states of min and max".into()));
    }
    Ok(RecordBatch::try_new(Rc::clone(schema), values)?)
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
    leaf_aggregates(operators).is_some_and(|specs| specs.iter().all(counts_rows))
}

/// Whether a leaf stage whose operators are `operators` gives only `min` and `max` of columns, so that each of its
/// fragments answers from the bounds of its range's blocks where they can give them: what `EXPLAIN` shows.
#[must_use]
pub fn leaf_bounds_only(operators: &[OperatorSpec]) -> bool {
    leaf_aggregates(operators).is_some_and(|specs| specs.iter().all(|s| bound_of(s).is_some()))
}

/// The line `EXPLAIN` gives a leaf stage whose fragments answer from statistics, and its kind for the document of
/// `EXPLAIN` (`count` or `bounds`).
#[must_use]
pub fn leaf_statistics(operators: &[OperatorSpec]) -> Option<(&'static str, &'static str)> {
    if leaf_counts_only(operators) {
        return Some(("count", EXPLAIN_LINE));
    }
    leaf_bounds_only(operators).then_some(("bounds", EXPLAIN_BOUNDS_LINE))
}

/// [`leaf_statistics`] of `stage` when it is a leaf whose coordinator lets its fragments answer from statistics (its
/// `statistics`, which the coordinator sends them as `FragmentSpec::statistics`): a leaf of a statement that reads
/// replicas, at a client's mark or under another read concern scans every range, and `EXPLAIN` says nothing of
/// statistics for it.
#[must_use]
pub fn stage_statistics(stage: &Stage) -> Option<(&'static str, &'static str)> {
    match &stage.kind {
        StageKind::Leaf { statistics: true, .. } => leaf_statistics(&stage.operators),
        _ => None,
    }
}

/// The aggregates of a leaf stage that is an aggregation without groups straight over a scan without filters, as
/// a fragment carries them.
fn leaf_aggregates(operators: &[OperatorSpec]) -> Option<Vec<AggregateSpec>> {
    let [OperatorSpec::Scan(scan), OperatorSpec::Aggregate(aggregate)] = operators else {
        return None;
    };
    if !scan.filters.is_empty()
        || scan.fetch.is_some()
        || !aggregate.group_by.is_empty()
        || aggregate.aggregates.is_empty()
    {
        return None;
    }
    let schema = &aggregate.input_schema;
    aggregate
        .aggregates
        .iter()
        .enumerate()
        .map(|(index, each)| {
            let filter = aggregate.filters.get(index).and_then(Option::as_ref);
            crate::leaf::aggregate_spec(each, filter, schema).ok()
        })
        .collect()
}

/// The line `EXPLAIN` gives a leaf stage whose fragments answer `min` and `max` from the bounds of the blocks.
pub const EXPLAIN_BOUNDS_LINE: &str = "statistics: min/max of each piece from the bounds of its column blocks at the statement's mark; a piece that cannot give them is scanned";

/// The line `EXPLAIN` gives a leaf stage whose fragments answer from statistics.
pub const EXPLAIN_LINE: &str = "statistics: count(*) of each range at the statement's mark; a range that cannot give it is scanned";
