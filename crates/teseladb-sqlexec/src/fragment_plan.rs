//! Leaf fragments from a plan and their operators on the node that runs them (025 FR-039, FR-044).
//!
//! On the coordinator, [`leaf_spec`] turns a leaf stage of a [`StagedPlan`](crate::stage::StagedPlan) into the
//! [`FragmentSpec`] its fragments run, and [`scan_fragment`] does the same for one scan of a plan that keeps the rest
//! of its operators at the coordinator. A leaf carries the columns it reads with their types (so the node that runs
//! it decodes the documents of its range as the coordinator planned them), the filter over them, and the expressions
//! it gives; an operator a leaf stage holds that [`leaf_spec`] does not carry (a partial aggregation or an order) is
//! refused with `CommandNotSupported`: the coordinator cuts those leaves with [`crate::leaf::leaf_cut`].
//!
//! On the node of the range, [`read_schema`] gives the schema of the batches its reader must give, and
//! [`fragment_operators`] puts the filter, the projection, the partial half and the limit over that reader.

use std::rc::Rc;
use std::str::FromStr;

use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};

use teseladb_columns::schema::SortOptions;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use crate::aggregate::{AggregateMode, HashAggregate, TopKAggregate};
use crate::driver::Node;
use crate::dynamic_targets::{top_k_column, unique_name};
use crate::error::{self, Invariant};
use crate::filter::Filter;
use crate::fragment::{
    AggregateSpec, ExprSpec, FragmentSpec, OrderSpec, OutKind, OutSpec, PartialSpec, PartialTop,
    ScanSpec as FragmentScan, StatementSpec, VectorSearchSpec,
};
use crate::fragment_expr::{NodeFunctions, physical_of, spec_of};
use crate::join::BoundsSink;
use crate::limit::Limit;
use crate::operator::Operator;
use crate::physical_expr::aggregate::AggregateExprBuilder;
use crate::physical_expr::{PhysicalExpr, conjunction_opt};
use crate::physical_planner::{OperatorSpec, ScanSpec, VectorScan};
use crate::project::Projection;
use crate::stage::{ExchangeKind, Stage, StageKind, StagedPlan, split_aggregate};
use crate::topk::TopK;

/// The filter of `filters` as a specification, if a fragment can carry it: the plan applies the scan's filters again
/// over what the reader gives, so a filter left at the coordinator changes no row.
fn filter_spec(filters: &[Rc<dyn PhysicalExpr>], schema: &Schema) -> Option<ExprSpec> {
    let predicate = conjunction_opt(filters.iter().cloned())?;
    spec_of(&predicate, schema).ok()
}

/// The fragment that reads the ranges of `scan`, of the collection `collection` (`db.collection`) whose schema the
/// coordinator planned with at `schema_version`, with its filters when it can carry them, gathered to the
/// coordinator. The caller fills each fragment's keys and the destination.
///
/// # Errors
///
/// `CommandNotSupported` when a column's type cannot travel by its name.
pub fn scan_fragment(
    scan: &ScanSpec,
    collection: &str,
    schema_version: i64,
    batch_rows: u32,
) -> Result<FragmentSpec> {
    let schema = &scan.schema;
    let types = schema
        .fields()
        .iter()
        .map(|field| type_name(field.data_type()))
        .collect::<Result<Vec<_>>>()?;
    Ok(FragmentSpec {
        statement: StatementSpec::default(),
        scan: FragmentScan {
            collection: collection.to_owned(),
            schema_version,
            start: Vec::new(),
            end: Vec::new(),
            columns: schema.fields().iter().map(|field| field.name().clone()).collect(),
            types,
            limit: None,
        },
        filter: filter_spec(&scan.filters, schema),
        project: Vec::new(),
        partial: None,
        archive: false,
        out: OutSpec { kind: OutKind::Gather, keys: Vec::new(), destinations: Vec::new() },
        batch_rows: batch_rows.max(1),
        client_batch_rows: None,
        statistics: false,
        vector: scan
            .vector
            .as_ref()
            .map(|search| vector_spec(search, schema).map(Box::new))
            .transpose()?,
    })
}

/// The search of a vector index `search` as a fragment carries it, over the columns of `schema`.
///
/// # Errors
///
/// `CommandNotSupported` when the fragment cannot carry its distance or its prefilter: the search then stays with the
/// coordinator's reader of the scan.
fn vector_spec(search: &VectorScan, schema: &Schema) -> Result<VectorSearchSpec> {
    let to_i64 = |n: usize| {
        i64::try_from(n).map_err(|_| error::not_supported("a vector search of too many rows"))
    };
    Ok(VectorSearchSpec {
        index: search.index.clone(),
        column: search.column.clone(),
        similarity: search.similarity.name().to_owned(),
        query: search.query.clone(),
        k: to_i64(search.k)?,
        candidates: to_i64(search.candidates)?,
        exact: search.exact,
        distance: spec_of(&search.distance, schema)?,
        prefilter: conjunction_opt(search.prefilter.iter().cloned())
            .map(|prefilter| spec_of(&prefilter, schema))
            .transpose()?,
    })
}

pub(crate) fn type_name(data_type: &DataType) -> Result<String> {
    let name = data_type.to_string();
    match DataType::from_str(&name) {
        Ok(back) if &back == data_type => Ok(name),
        _ => Err(error::not_supported(format!(
            "a fragment cannot read a column of type {data_type}"
        ))),
    }
}

/// The fragment of the leaf stage `stage` of `plan`, of the collection `collection` at `schema_version`: its scan, the
/// filters and the projection over the scan's columns, and the exchange it sends to.
///
/// # Errors
///
/// A stage that is not a leaf; `CommandNotSupported` for an operator the fragment cannot carry.
pub fn leaf_spec(
    plan: &StagedPlan,
    stage: &Stage,
    collection: &str,
    schema_version: i64,
    batch_rows: u32,
) -> Result<FragmentSpec> {
    if !matches!(stage.kind, StageKind::Leaf { .. }) {
        return Err(SqlError::Internal(format!("stage {} is not a leaf", stage.id)));
    }
    let mut operators = stage.operators.iter();
    let Some(OperatorSpec::Scan(scan)) = operators.next() else {
        return Err(SqlError::Internal(format!(
            "the leaf stage {} does not start by a scan",
            stage.id
        )));
    };
    let mut spec = scan_fragment(scan, collection, schema_version, batch_rows)?;
    if !scan.filters.is_empty() && spec.filter.is_none() {
        return Err(error::not_supported("a fragment cannot carry the filter of its scan"));
    }
    let mut schema = Rc::clone(&scan.schema);
    for op in operators {
        match op {
            OperatorSpec::Filter { predicate } if spec.project.is_empty() => {
                let more = spec_of(predicate, &schema)?;
                spec.filter = Some(match spec.filter.take() {
                    Some(first) => first.and(more),
                    None => more,
                });
            }
            OperatorSpec::Projection { exprs } if spec.project.is_empty() => {
                spec.project = exprs
                    .iter()
                    .map(|(expr, name)| Ok((name.clone(), spec_of(expr, &schema)?)))
                    .collect::<Result<Vec<_>>>()?;
                let fields = exprs
                    .iter()
                    .map(|(expr, name)| {
                        let field = expr.return_field(&schema)?;
                        Ok(Field::new(name, field.data_type().clone(), field.is_nullable()))
                    })
                    .collect::<Result<Vec<_>>>()?;
                schema = Rc::new(Schema::new(fields));
            }
            other => {
                return Err(error::not_supported(format!(
                    "a fragment cannot carry the operator {}",
                    other.name()
                )));
            }
        }
    }
    let exchange = plan
        .exchanges
        .iter()
        .find(|exchange| exchange.from == stage.id)
        .invariant("the exchange a leaf stage sends to")?;
    let to = plan
        .stages
        .iter()
        .find(|s| s.id == exchange.to)
        .invariant("the stage an exchange sends to")?;
    spec.out.destinations = match &to.kind {
        StageKind::Partitioned { partitions } => partitions.clone(),
        _ => vec![(0, 0)],
    };
    match &exchange.kind {
        ExchangeKind::Hash { keys, .. } => {
            spec.out.kind = OutKind::Hash;
            spec.out.keys = keys.iter().map(|key| ExprSpec::Column(key.clone())).collect();
        }
        ExchangeKind::Broadcast => spec.out.kind = OutKind::Broadcast,
        ExchangeKind::Gather => spec.out.kind = OutKind::Gather,
        // The opener resolves each fragment's own partition (`keyed::resolve_local`).
        ExchangeKind::Local => spec.out.kind = OutKind::Local(0),
    }
    Ok(spec)
}

/// The schema of the batches the reader of `spec` gives: its columns with the types the coordinator planned with.
///
/// # Errors
///
/// A specification without the types of its columns, or with a type the node does not know.
pub fn read_schema(spec: &FragmentSpec) -> Result<SchemaRef> {
    let scan = &spec.scan;
    if scan.types.len() != scan.columns.len() {
        return Err(SqlError::Plan("a fragment without the types of its columns".into()));
    }
    let fields = scan
        .columns
        .iter()
        .zip(&scan.types)
        .map(|(name, data_type)| {
            let data_type = DataType::from_str(data_type).map_err(|_| {
                SqlError::Plan(format!("a fragment with a column of an unknown type {data_type}"))
            })?;
            Ok(Field::new(name, data_type, true))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Rc::new(Schema::new(fields)))
}

/// The operators of `spec` over `reader`, whose batches have [`read_schema`]: its filter, its projection, then its
/// partial half (the partial aggregation or the top-k) and its limit; the functions of its expressions from
/// `functions`, configured by `config`. The schema of what they give comes with them.
///
/// # Errors
///
/// An expression that does not lower; `CommandNotSupported` for an aggregate function the node does not know.
pub fn fragment_operators(
    spec: &FragmentSpec,
    reader: Node,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<(Node, SchemaRef)> {
    chain_operators(spec, reader, read_schema(spec)?, functions, config)
}

/// [`fragment_operators`] of a piece whose own top-k, when `spec` keeps the first rows of an order by a column that
/// puts nulls last, sends its threshold to `threshold` each time it tightens (025 FR-052): the bound a row of the
/// piece must not pass to enter it, named by the column of the first key as the top-k reads it. The host gives it
/// to the scan of the same piece, which then makes no row of what cannot enter: without it the scan made every
/// row and the top-k told nearly all of them out, 62 of the 89 ms of the first hundred rows of ten million (025
/// campaign, profiled pass `o9-all`), since the threshold of the coordinator's top-k comes only when a piece ends.
///
/// # Errors
///
/// Those of [`fragment_operators`].
pub fn fragment_operators_sending(
    spec: &FragmentSpec,
    reader: Node,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
    threshold: Option<BoundsSink>,
) -> Result<(Node, SchemaRef)> {
    chain_operators_sending(spec, reader, read_schema(spec)?, (functions, config), threshold)
}

/// The operators of `spec` (its filter, its projection, its partial half and its limit) over `input`, whose batches
/// have `schema`: a fragment's over its reader, or a step of a keyed stage's chain over what its operator gives.
pub(crate) fn chain_operators(
    spec: &FragmentSpec,
    input: Node,
    schema: SchemaRef,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<(Node, SchemaRef)> {
    chain_operators_sending(spec, input, schema, (functions, config), None)
}

/// [`chain_operators`] whose partial top-k sends its threshold to `threshold`
/// ([`fragment_operators_sending`]).
fn chain_operators_sending(
    spec: &FragmentSpec,
    input: Node,
    schema: SchemaRef,
    (functions, config): (&NodeFunctions, &Rc<ConfigOptions>),
    threshold: Option<BoundsSink>,
) -> Result<(Node, SchemaRef)> {
    let mut schema = schema;
    let mut node = input;
    if let Some(filter) = &spec.filter {
        let predicate = physical_of(filter, &schema, functions, config)?;
        node = Node::new(Box::new(Filter::new(predicate, Rc::clone(&schema))), vec![node]);
    }
    if !spec.project.is_empty() {
        let exprs = spec
            .project
            .iter()
            .map(|(name, expr)| Ok((physical_of(expr, &schema, functions, config)?, name.clone())))
            .collect::<Result<Vec<_>>>()?;
        let projection = Projection::try_new(exprs, &schema)?;
        schema = Operator::schema(&projection);
        node = Node::new(Box::new(projection), vec![node]);
    }
    let reduce: Option<Box<dyn Operator>> = match &spec.partial {
        None => None,
        Some(PartialSpec::Aggregate { group_by, aggregates, top: Some(top) }) => {
            Some(partial_top(group_by, aggregates, top, &schema, functions, config)?)
        }
        Some(PartialSpec::Aggregate { group_by, aggregates, top: None }) => {
            Some(Box::new(partial_aggregate(group_by, aggregates, &schema, functions, config)?))
        }
        Some(PartialSpec::TopK { order, limit }) => {
            let exprs = sort_exprs(order, &schema, functions, config)?;
            let k = usize::try_from(*limit)
                .map_err(|_| SqlError::Plan("a fragment's top-k with a negative limit".into()))?;
            // The column a filter can name its threshold by: its first key, when it puts nulls last.
            let first =
                top_k_column(&exprs).filter(|(column, _)| unique_name(&schema, *column).is_some());
            let top = TopK::try_new(exprs, Rc::clone(&schema), k)?;
            Some(match (threshold, first) {
                (Some(sink), Some((column, descending))) => {
                    Box::new(top.with_threshold(column, descending, sink))
                }
                _ => Box::new(top),
            })
        }
    };
    if let Some(reduce) = reduce {
        schema = reduce.schema();
        node = Node::new(reduce, vec![node]);
    }
    if let Some(limit) = spec.scan.limit {
        let fetch = usize::try_from(limit)
            .map_err(|_| SqlError::Plan("a fragment with a negative limit".into()))?;
        node = Node::new(Box::new(Limit::new(Rc::clone(&schema), 0, Some(fetch))), vec![node]);
    }
    Ok((node, schema))
}

fn sort_exprs(
    order: &[OrderSpec],
    schema: &Schema,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<Vec<PhysicalSortExpr>> {
    order
        .iter()
        .map(|key| {
            Ok(PhysicalSortExpr {
                expr: physical_of(&key.expr, schema, functions, config)?,
                options: SortOptions { descending: key.descending, nulls_first: key.nulls_first },
            })
        })
        .collect()
}

/// The partial half of an aggregation over the rows of `schema`, its aggregates rebuilt by their function's name.
fn partial_aggregate(
    group_by: &[(String, ExprSpec)],
    aggregates: &[AggregateSpec],
    schema: &SchemaRef,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<HashAggregate> {
    let parts = aggregation_of(group_by, aggregates, schema, functions, config)?;
    Ok(HashAggregate::try_new(
        AggregateMode::Partial,
        parts.group_by,
        parts.aggregates,
        parts.input_schema,
    )?
    .with_filters(parts.filters))
}

/// The partial half of an aggregation a top-k above bounds ([`PartialTop`]): at most `limit` groups by its one key,
/// each with the value of its single `min` or `max` (or its key) as the state the final half merges. An aggregation
/// whose shape does not take the bound gets the unbounded partial half, which gives the same rows.
fn partial_top(
    group_by: &[(String, ExprSpec)],
    aggregates: &[AggregateSpec],
    top: &PartialTop,
    schema: &SchemaRef,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<Box<dyn Operator>> {
    let parts = aggregation_of(group_by, aggregates, schema, functions, config)?;
    let (_, last) = split_aggregate(&parts)?;
    let states = last.input_schema;
    let value = match parts.aggregates.as_slice() {
        [] => Some(None),
        [aggregate] => match aggregate.expressions().as_slice() {
            [argument] => Some(Some(Rc::clone(argument))),
            _ => None,
        },
        _ => None,
    };
    let limit = usize::try_from(top.limit).ok().filter(|&limit| limit > 0);
    // Faulty variant (lane R7), only in the build of that variant: the partial half keeps one candidate group fewer
    // than the limit; the simulator's `sql-exchange` workload catches the group the final half then misses.
    #[cfg(teseladb_bug = "sql_partial_topk_drops_candidate")]
    let limit = limit.map(|limit| if limit > 1 { limit - 1 } else { limit });
    let bounded = match (parts.group_by.as_slice(), value, limit) {
        ([(key, _)], Some(value), Some(limit))
            if parts.filters.iter().all(Option::is_none)
                && states.fields().len() == 1 + parts.aggregates.len() =>
        {
            let options = SortOptions { descending: top.descending, nulls_first: top.nulls_first };
            Some(TopKAggregate::try_new(
                Rc::clone(key),
                value,
                options,
                &parts.input_schema,
                Rc::clone(&states),
                limit,
            )?)
        }
        _ => None,
    };
    if let Some(bounded) = bounded {
        return Ok(Box::new(bounded));
    }
    Ok(Box::new(
        HashAggregate::try_new(
            AggregateMode::Partial,
            parts.group_by,
            parts.aggregates,
            parts.input_schema,
        )?
        .with_filters(parts.filters),
    ))
}

/// The aggregation of `group_by` and `aggregates` over the rows of `schema`, as the physical plan holds it, in its
/// partial mode: what the partial half of a fragment and the final half of a keyed stage are both built from.
///
/// # Errors
///
/// An expression that does not lower; `CommandNotSupported` for an aggregate function the node does not know.
pub(crate) fn aggregation_of(
    group_by: &[(String, ExprSpec)],
    aggregates: &[AggregateSpec],
    schema: &SchemaRef,
    functions: &NodeFunctions,
    config: &Rc<ConfigOptions>,
) -> Result<crate::physical_planner::AggregateSpec> {
    let keys = group_by
        .iter()
        .map(|(name, key)| Ok((physical_of(key, schema, functions, config)?, name.clone())))
        .collect::<Result<Vec<_>>>()?;
    let mut built = Vec::with_capacity(aggregates.len());
    let mut filters = Vec::with_capacity(aggregates.len());
    for aggregate in aggregates {
        let function = functions.aggregate(&aggregate.function).ok_or_else(|| {
            error::not_supported(format!(
                "the aggregate function {} of a fragment is not known here",
                aggregate.function
            ))
        })?;
        let args = aggregate
            .args
            .iter()
            .map(|arg| physical_of(arg, schema, functions, config))
            .collect::<Result<Vec<_>>>()?;
        let expr = AggregateExprBuilder::new(Rc::clone(function), args)
            .schema(Rc::clone(schema))
            .alias(aggregate.name.clone())
            .order_by(sort_exprs(&aggregate.order, schema, functions, config)?)
            .with_distinct(aggregate.distinct)
            .with_ignore_nulls(aggregate.ignore_nulls)
            .build()?;
        built.push(Rc::new(expr));
        filters.push(
            aggregate
                .filter
                .as_ref()
                .map(|filter| physical_of(filter, schema, functions, config))
                .transpose()?,
        );
    }
    Ok(crate::physical_planner::AggregateSpec {
        mode: AggregateMode::Partial,
        group_by: keys,
        aggregates: built,
        filters,
        input_schema: Rc::clone(schema),
        limit: None,
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_fragment_reads_only_columns_whose_type_name_reads_back_as_the_same_type() {
        assert_eq!(type_name(&DataType::Int64).expect("a name"), "Int64");
        // The name of a type does not carry the metadata of its fields.
        let tagged = Field::new("i", DataType::Int32, true).with_metadata(
            [("tag".to_owned(), "x".to_owned())]
                .into_iter()
                .collect::<teseladb_columns::datatypes::Metadata>(),
        );
        let error =
            type_name(&DataType::Struct(vec![Rc::new(tagged)].into())).expect_err("no name");
        assert!(error.to_string().contains("cannot read a column of type"), "{error}");
        // A name that reads back, but as another type: the quote in a field's name comes back escaped.
        let quoted =
            DataType::Struct(vec![Rc::new(Field::new("a\"b", DataType::Int64, true))].into());
        assert!(DataType::from_str(&quoted.to_string()).is_ok_and(|back| back != quoted));
        let error = type_name(&quoted).expect_err("no name");
        assert!(error.to_string().contains("cannot read a column of type"), "{error}");
    }
}
