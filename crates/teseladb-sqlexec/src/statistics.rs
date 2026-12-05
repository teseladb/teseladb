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
//!
//! A fragment that adds the archive of its collection to its range ([`archive_statistics`], 025 T240) answers the
//! row groups of the archived files it takes whole from their exact statistics (rows, least and greatest value of
//! each column, a double's NaNs and zeros included) and reads the others; its local part answers as a fragment
//! without the archive would, or is read; every part sends its own states.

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
    counts_straight(spec) && !spec.archive
}

/// Whether `spec` is the partial half of an aggregation without groups whose every aggregate counts its rows,
/// straight over the scan, whether or not it adds an archive.
fn counts_straight(spec: &FragmentSpec) -> bool {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &spec.partial else {
        return false;
    };
    group_by.is_empty()
        && !aggregates.is_empty()
        && aggregates.iter().all(counts_rows)
        && spec.filter.is_none()
        && spec.project.is_empty()
        && spec.scan.limit.is_none()
}

/// What a fragment that adds the archive to its range gives from statistics (025 T240).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveShape {
    /// Only counts of its rows: a row group taken whole gives its rows.
    Count,
    /// Only `min` and `max` of columns: a row group taken whole gives the least and greatest value of each.
    Bounds(Vec<Bound>),
}

impl ArchiveShape {
    /// The columns whose bounds the row groups must give, each once, in the order the aggregates first name them.
    #[must_use]
    pub fn columns(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Self::Bounds(bounds) = self {
            for bound in bounds {
                if !out.contains(&bound.column) {
                    out.push(bound.column.clone());
                }
            }
        }
        out
    }
}

/// What the fragment `spec`, which adds the archive of its range's collection (`archive`), may answer from
/// statistics, when its coordinator lets it: the row groups of the archived files it takes whole are answered from
/// their statistics and the rest read (`teseladb_sql::archive::ArchiveStatistics`), and the local part answers
/// from its own statistics ([`counts_only`], [`bounds_only`] of the same fragment without the archive) or is read.
/// Each part sends its states; the coordinator's final half merges them, so the result is the scan's.
#[must_use]
pub fn archive_statistics(spec: &FragmentSpec) -> Option<ArchiveShape> {
    if !spec.statistics {
        return None;
    }
    archive_shape(spec)
}

/// The shape a fragment that adds the archive gives ([`archive_statistics`]) whether or not its coordinator lets it
/// answer from statistics: what the coordinator asks before it lets it.
#[must_use]
pub fn archive_shape(spec: &FragmentSpec) -> Option<ArchiveShape> {
    if !spec.archive {
        return None;
    }
    if counts_straight(spec) {
        return Some(ArchiveShape::Count);
    }
    bounds_straight(spec).map(ArchiveShape::Bounds)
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
    if spec.archive {
        return None;
    }
    bounds_straight(spec)
}

/// The bounds `spec` gives when it gives only `min` and `max` of columns straight over the scan, whether or not it
/// adds an archive.
fn bounds_straight(spec: &FragmentSpec) -> Option<Vec<Bound>> {
    let Some(PartialSpec::Aggregate { group_by, aggregates, .. }) = &spec.partial else {
        return None;
    };
    let straight = group_by.is_empty()
        && !aggregates.is_empty()
        && spec.filter.is_none()
        && spec.project.is_empty()
        && spec.scan.limit.is_none();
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::StringArray;
    use teseladb_columns::datatypes::{Field, Schema};

    use super::*;
    use crate::fragment::{OrderSpec, OutKind, OutSpec, ScanSpec, StatementSpec};

    fn column(name: &str) -> ExprSpec {
        ExprSpec::Column(name.to_owned())
    }

    fn aggregate(function: &str, args: Vec<ExprSpec>) -> AggregateSpec {
        AggregateSpec {
            function: function.to_owned(),
            args,
            name: function.to_owned(),
            distinct: false,
            ignore_nulls: false,
            order: Vec::new(),
            filter: None,
        }
    }

    /// The partial half of an aggregation of `aggregates` without groups, straight over a scan.
    fn straight(aggregates: Vec<AggregateSpec>) -> FragmentSpec {
        FragmentSpec {
            statement: StatementSpec::default(),
            scan: ScanSpec {
                collection: "shop.orders".to_owned(),
                schema_version: 1,
                start: Vec::new(),
                end: Vec::new(),
                columns: vec!["total".to_owned(), "user".to_owned()],
                types: Vec::new(),
                limit: None,
            },
            filter: None,
            project: Vec::new(),
            partial: Some(PartialSpec::Aggregate { group_by: Vec::new(), aggregates, top: None }),
            archive: false,
            out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: vec![(0, 0)] },
            batch_rows: 8192,
            client_batch_rows: None,
            statistics: true,
            vector: None,
        }
    }

    fn count_star() -> AggregateSpec {
        aggregate("count", vec![ExprSpec::Literal(Literal::Int64(1))])
    }

    #[test]
    fn only_a_plain_count_of_literals_counts_rows() {
        assert!(counts_only(&straight(vec![count_star()])));
        let mut distinct = count_star();
        distinct.distinct = true;
        let mut ordered = count_star();
        ordered.order =
            vec![OrderSpec { expr: column("total"), descending: false, nulls_first: false }];
        let mut filtered = count_star();
        filtered.filter = Some(column("total"));
        for not_a_count in [
            distinct,
            ordered,
            filtered,
            aggregate("count", vec![column("total")]),
            aggregate("sum", vec![column("total")]),
        ] {
            assert!(!counts_only(&straight(vec![not_a_count])));
        }
        assert!(!counts_only(&straight(Vec::new())));
    }

    #[test]
    fn a_count_over_anything_but_the_bare_scan_is_read() {
        let mut grouped = straight(vec![count_star()]);
        grouped.partial = Some(PartialSpec::Aggregate {
            group_by: vec![("user".to_owned(), column("user"))],
            aggregates: vec![count_star()],
            top: None,
        });
        let mut filtered = straight(vec![count_star()]);
        filtered.filter = Some(column("total"));
        let mut projected = straight(vec![count_star()]);
        projected.project = vec![("t".to_owned(), column("total"))];
        let mut limited = straight(vec![count_star()]);
        limited.scan.limit = Some(3);
        let mut no_aggregation = straight(vec![count_star()]);
        no_aggregation.partial = None;
        for spec in [grouped, filtered, projected, limited, no_aggregation] {
            assert!(!counts_only(&spec));
            assert!(!from_statistics(&spec));
            assert_eq!(bounds_only(&spec), None);
        }
    }

    #[test]
    fn only_plain_min_and_max_of_columns_give_bounds() {
        let spec = straight(vec![
            aggregate("min", vec![column("total")]),
            aggregate("max", vec![column("total")]),
        ]);
        assert_eq!(
            bounds_only(&spec),
            Some(vec![
                Bound { column: "total".to_owned(), greatest: false },
                Bound { column: "total".to_owned(), greatest: true },
            ])
        );
        assert!(from_statistics(&spec));
        let mut distinct = aggregate("min", vec![column("total")]);
        distinct.distinct = true;
        let mut ordered = aggregate("max", vec![column("total")]);
        ordered.order =
            vec![OrderSpec { expr: column("user"), descending: false, nulls_first: false }];
        let mut filtered = aggregate("max", vec![column("total")]);
        filtered.filter = Some(column("user"));
        assert_eq!(bounds_only(&straight(Vec::new())), None, "no aggregate");
        for not_a_bound in [
            distinct,
            ordered,
            filtered,
            aggregate("min", vec![ExprSpec::Literal(Literal::Int64(1))]),
            aggregate("avg", vec![column("total")]),
        ] {
            assert_eq!(bounds_only(&straight(vec![not_a_bound])), None);
        }
    }

    #[test]
    fn a_fragment_with_the_archive_answers_from_the_archive_s_statistics_only_when_let() {
        let mut counts = straight(vec![count_star()]);
        assert_eq!(archive_statistics(&counts), None, "no archive");
        counts.archive = true;
        assert!(!counts_only(&counts));
        assert_eq!(archive_statistics(&counts), Some(ArchiveShape::Count));
        assert_eq!(ArchiveShape::Count.columns(), Vec::<String>::new());
        counts.statistics = false;
        assert_eq!(archive_statistics(&counts), None, "not let");
        assert_eq!(archive_shape(&counts), Some(ArchiveShape::Count));

        let mut bounds = straight(vec![
            aggregate("max", vec![column("user")]),
            aggregate("min", vec![column("total")]),
            aggregate("min", vec![column("user")]),
        ]);
        bounds.archive = true;
        assert_eq!(bounds_only(&bounds), None);
        let shape = archive_statistics(&bounds).expect("bounds");
        assert_eq!(shape.columns(), vec!["user".to_owned(), "total".to_owned()]);

        let mut sums = straight(vec![aggregate("sum", vec![column("total")])]);
        sums.archive = true;
        assert_eq!(archive_statistics(&sums), None);
    }

    #[test]
    fn bound_states_take_one_value_of_each_state_s_type() -> Result<()> {
        let schema: SchemaRef = Rc::new(Schema::new(vec![Field::new("m", DataType::Int64, true)]));
        let one: ArrayRef = Rc::new(Int64Array::from(vec![7]));
        assert_eq!(bound_states(&schema, vec![Rc::clone(&one)])?.num_rows(), 1);
        for wrong in [
            vec![],
            vec![Rc::clone(&one), Rc::clone(&one)],
            vec![Rc::new(Int64Array::from(vec![1, 2])) as ArrayRef],
            vec![Rc::new(StringArray::from(vec!["x"])) as ArrayRef],
        ] {
            let err = bound_states(&schema, wrong).unwrap_err();
            assert!(matches!(err, SqlError::Internal(ref m) if m.contains("not the states")));
        }
        // No state at all is no bound either.
        let err = bound_states(&Rc::new(Schema::empty()), Vec::new()).unwrap_err();
        assert!(matches!(err, SqlError::Internal(ref m) if m.contains("not the states")));
        Ok(())
    }

    #[test]
    fn a_leaf_answers_from_statistics_only_over_a_bare_scan_without_groups() {
        use teseladb_columns::array::RecordBatch;

        use crate::memory::MemoryCatalogue;
        use crate::physical_planner::PhysicalPlan;
        use crate::stage::RangeInfo;

        let schema: SchemaRef = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, true)]));
        let batch = RecordBatch::try_new(
            Rc::clone(&schema),
            vec![Rc::new(Int64Array::from(vec![1, 2, 3])) as ArrayRef],
        )
        .expect("a batch");
        let catalogue = MemoryCatalogue::new().with_table(
            "t",
            schema,
            vec![batch],
            vec![RangeInfo { id: 1, node: 0, rows: 3 }],
        );
        // The scan and the aggregation of `sql`, as a leaf stage holds them.
        let leaf = |sql: &str| -> Vec<OperatorSpec> {
            fn walk(plan: &PhysicalPlan, out: &mut Vec<OperatorSpec>) {
                if matches!(plan.op, OperatorSpec::Scan(_) | OperatorSpec::Aggregate(_)) {
                    out.push(plan.op.clone());
                }
                for input in &plan.inputs {
                    walk(input, out);
                }
            }
            let plan = catalogue.physical(sql).expect("a plan");
            let mut out = Vec::new();
            walk(&plan, &mut out);
            out.reverse();
            out
        };
        let counts = leaf("SELECT count(*) FROM t");
        assert_eq!(counts.len(), 2, "{counts:?}");
        assert_eq!(leaf_statistics(&counts).map(|(kind, _)| kind), Some("count"));
        let bounds = leaf("SELECT min(n), max(n) FROM t");
        assert_eq!(leaf_statistics(&bounds).map(|(kind, _)| kind), Some("bounds"));
        // A filter of the scan, a limit of its rows, groups or no aggregate: no statistics.
        let with = |change: &dyn Fn(&mut Vec<OperatorSpec>)| {
            let mut ops = counts.clone();
            change(&mut ops);
            leaf_statistics(&ops)
        };
        assert_eq!(
            with(&|ops| if let OperatorSpec::Scan(scan) = &mut ops[0] {
                scan.filters.push(crate::physical_expr::expressions::lit(true));
            }),
            None
        );
        assert_eq!(
            with(&|ops| if let OperatorSpec::Scan(scan) = &mut ops[0] {
                scan.fetch = Some(1);
            }),
            None
        );
        let key = leaf("SELECT n, count(*) FROM t GROUP BY n");
        assert_eq!(leaf_statistics(&key), None);
        assert_eq!(
            with(&|ops| if let OperatorSpec::Aggregate(aggregate) = &mut ops[1] {
                aggregate.aggregates.clear();
                aggregate.filters.clear();
            }),
            None
        );
    }

    #[test]
    fn count_states_need_int64_states_and_a_count_that_fits() -> Result<()> {
        let counts: SchemaRef = Rc::new(Schema::new(vec![Field::new("c", DataType::Int64, false)]));
        let batch = count_states(&counts, 5)?;
        assert_eq!(batch.column(0).as_ref(), &Int64Array::from(vec![5]));

        let err = count_states(&counts, u64::MAX).unwrap_err();
        assert!(
            matches!(err, SqlError::Execution(ref m) if m == "a count past the largest integer")
        );
        let err = count_states(&Rc::new(Schema::empty()), 1).unwrap_err();
        assert!(matches!(err, SqlError::Internal(ref m) if m == "a count without its state"));
        let texts: SchemaRef = Rc::new(Schema::new(vec![Field::new("c", DataType::Utf8, false)]));
        let err = count_states(&texts, 1).unwrap_err();
        assert!(matches!(err, SqlError::Internal(ref m) if m == "a count state of type Utf8"));
        Ok(())
    }
}
