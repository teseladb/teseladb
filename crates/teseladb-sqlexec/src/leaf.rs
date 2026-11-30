//! What the leaf fragments of a plan carry besides the scan (025 FR-043, FR-047, FR-048, T224): the filters and the
//! projection over the scan, then the partial half of an aggregation, the top-k of an order with a limit, or the rows
//! of a limit. The coordinator gathers what they send and runs only the rest: the final half of the aggregation over
//! the states, the top-k over the fragments' top-k, the limit over their first rows.
//!
//! [`leaf_cut`] finds, at a node of a physical plan, the leaf its fragments run and what stays above it;
//! [`instantiate_spread`] builds the operators of a plan with each such leaf given by a [`LeafFactory`] (the
//! coordinator's receiver of what the fragments send) and the rest as [`PhysicalPlan::instantiate`] builds it. An
//! operator a fragment cannot carry (a volatile expression, a function the spec cannot name) leaves the cut at a node
//! below, down to the scan, where the coordinator's scan seam reads it. A keyed operator over such leaves (an
//! aggregation with groups, a hash join) runs spread over the partitions the factory gives ([`crate::keyed`]).

use std::rc::Rc;

use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_sqlplan::common::Result;

use crate::driver::Node;
use teseladb_sqlplan::common::SqlError;

use crate::fragment::{
    AggregateSpec as FragmentAggregate, ExprSpec, FragmentSpec, OrderSpec, PartialSpec, PartialTop,
};
use crate::fragment_expr::spec_of;
use crate::fragment_plan::scan_fragment;
use crate::keyed::{KeyedCut, keyed_cut};
use crate::operator::Operator;
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_planner::{
    AggregateLimit, AggregateSpec, OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec,
};
use crate::stage::split_aggregate;

/// A leaf of a plan as its fragments run it.
#[derive(Debug, Clone)]
pub struct LeafCut {
    /// The scan its fragments read: the table and its ranges.
    pub scan: ScanSpec,
    /// What each fragment runs; the caller fills its keys, destinations and statement.
    pub spec: FragmentSpec,
    /// The schema of what each fragment sends.
    pub schema: SchemaRef,
    /// What the coordinator runs over the gathered rows, if anything.
    pub above: Option<OperatorSpec>,
}

/// Where the tables of a plan are, and what reads what the fragments of a leaf send; as a [`ScanFactory`], what reads
/// a table the coordinator reads.
pub trait LeafFactory: ScanFactory {
    /// The collection (`db.collection`) of `scan` and the version of its schema the statement was planned with, when
    /// its ranges are read by fragments; `None` when the coordinator reads it.
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)>;

    /// The rows of the batches of each fragment of `cut`, gathered: the operator that receives them.
    ///
    /// # Errors
    ///
    /// What opening the fragments fails with.
    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>>;

    /// The partitions, as (node, core), a keyed stage fed by the leaves of `scans` runs on (T225); empty when the
    /// coordinator runs the keyed operators itself, over what the leaves gather.
    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        Vec::new()
    }

    /// Opens the keyed stage `cut` on its partitions and the fragments of the leaves that feed it: the operator that
    /// receives what the partitions send. Called only when [`LeafFactory::partitions`] gave partitions.
    ///
    /// # Errors
    ///
    /// What opening the stage or its fragments fails with.
    fn gather_keyed(&mut self, _cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        Err(crate::error::not_supported("keyed stages are not opened here"))
    }
}

/// A chain of a filter and a projection over a scan, as a fragment reads it.
struct Chain<'a> {
    scan: &'a ScanSpec,
    /// The filters over the scan's columns, above its own.
    filters: Vec<&'a Rc<dyn PhysicalExpr>>,
    /// The projection over the scan's columns.
    project: Option<&'a [(Rc<dyn PhysicalExpr>, String)]>,
    /// The schema the chain gives.
    schema: SchemaRef,
}

fn chain(plan: &PhysicalPlan) -> Option<Chain<'_>> {
    match &plan.op {
        OperatorSpec::Scan(scan) if !scan.ranges.is_empty() => Some(Chain {
            scan,
            filters: Vec::new(),
            project: None,
            schema: Rc::clone(&plan.schema),
        }),
        OperatorSpec::Filter { predicate } => {
            let mut below = chain(plan.inputs.first()?)?;
            // A filter over a projection would be over other columns than the scan's.
            if below.project.is_some() {
                return None;
            }
            below.filters.push(predicate);
            below.schema = Rc::clone(&plan.schema);
            Some(below)
        }
        OperatorSpec::Projection { exprs } => {
            let mut below = chain(plan.inputs.first()?)?;
            if below.project.is_some() {
                return None;
            }
            below.project = Some(exprs);
            below.schema = Rc::clone(&plan.schema);
            Some(below)
        }
        _ => None,
    }
}

/// The specification of `chain`'s fragments, or `None` when a fragment cannot carry all of it.
fn chain_spec(chain: &Chain<'_>, place: (&str, i64), batch_rows: u32) -> Option<FragmentSpec> {
    let (collection, version) = place;
    let mut spec = scan_fragment(chain.scan, collection, version, batch_rows).ok()?;
    // The coordinator does not filter again what a fragment gives: every filter goes, or the cut is lower.
    if !chain.scan.filters.is_empty() && spec.filter.is_none() {
        return None;
    }
    let schema = &chain.scan.schema;
    for predicate in &chain.filters {
        let more = spec_of(predicate, schema).ok()?;
        spec.filter = Some(match spec.filter.take() {
            Some(first) => ExprSpec::Call { name: "$AND".into(), args: vec![first, more] },
            None => more,
        });
    }
    if let Some(exprs) = chain.project {
        spec.project = exprs
            .iter()
            .map(|(expr, name)| Ok((name.clone(), spec_of(expr, schema)?)))
            .collect::<Result<Vec<_>>>()
            .ok()?;
    }
    Some(spec)
}

fn order_specs(
    exprs: &[teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr],
    schema: &Schema,
) -> Result<Vec<OrderSpec>> {
    exprs
        .iter()
        .map(|sort| {
            Ok(OrderSpec {
                expr: spec_of(&sort.expr, schema)?,
                descending: sort.options.descending,
                nulls_first: sort.options.nulls_first,
            })
        })
        .collect()
}

/// An aggregate as a fragment carries it, with its `FILTER (WHERE ...)`.
fn aggregate_spec(
    aggregate: &AggregateFunctionExpr,
    filter: Option<&Rc<dyn PhysicalExpr>>,
    schema: &Schema,
) -> Result<FragmentAggregate> {
    if aggregate.is_reversed() {
        return Err(crate::error::not_supported("a fragment cannot carry a reversed aggregate"));
    }
    Ok(FragmentAggregate {
        function: aggregate.fun().name().to_owned(),
        args: aggregate
            .expressions()
            .iter()
            .map(|arg| spec_of(arg, schema))
            .collect::<Result<Vec<_>>>()?,
        name: aggregate.name().to_owned(),
        distinct: aggregate.is_distinct(),
        ignore_nulls: aggregate.ignore_nulls(),
        order: order_specs(aggregate.order_bys(), schema)?,
        filter: filter.map(|filter| spec_of(filter, schema)).transpose()?,
    })
}

/// The partial half of `aggregate` over the rows of `schema`, as a fragment carries it.
fn partial_spec(aggregate: &AggregateSpec, schema: &Schema) -> Result<PartialSpec> {
    let group_by = aggregate
        .group_by
        .iter()
        .map(|(expr, name)| Ok((name.clone(), spec_of(expr, schema)?)))
        .collect::<Result<Vec<_>>>()?;
    let aggregates = aggregate
        .aggregates
        .iter()
        .enumerate()
        .map(|(index, each)| {
            let filter = aggregate.filters.get(index).and_then(Option::as_ref);
            aggregate_spec(each, filter, schema)
        })
        .collect::<Result<Vec<_>>>()?;
    // A top-k above the aggregation bounds its partial half too (the original's `TopKAggregation`).
    let top = match aggregate.limit {
        Some(AggregateLimit::TopK { limit, options }) => Some(PartialTop {
            limit: i64::try_from(limit)
                .map_err(|_| SqlError::Plan("a top-k aggregation over too many groups".into()))?,
            descending: options.descending,
            nulls_first: options.nulls_first,
        }),
        _ => None,
    };
    Ok(PartialSpec::Aggregate { group_by, aggregates, top })
}

/// The leaf the fragments of `plan` run when `plan` is a chain over a scan whose ranges they read, or such a chain
/// under an aggregation, an order with a limit or a limit; with what the coordinator runs over what they send.
/// `None` when `plan` is none of those, or when a fragment cannot carry it.
pub fn leaf_cut(plan: &PhysicalPlan, leaves: &dyn LeafFactory, batch_rows: u32) -> Option<LeafCut> {
    let input = plan.inputs.first();
    let (chained, reduce) = match &plan.op {
        OperatorSpec::Aggregate(aggregate)
            if aggregate.mode == crate::aggregate::AggregateMode::Single =>
        {
            (chain(input?)?, true)
        }
        OperatorSpec::Sort { fetch: Some(_), .. } | OperatorSpec::Limit { .. } => {
            (chain(input?)?, true)
        }
        _ => (chain(plan)?, false),
    };
    let (collection, version) = leaves.place(chained.scan)?;
    let mut spec = chain_spec(&chained, (&collection, version), batch_rows)?;
    let mut schema = Rc::clone(&chained.schema);
    let above = match (&plan.op, reduce) {
        (_, false) => None,
        (OperatorSpec::Aggregate(aggregate), true) => {
            let (_, last) = split_aggregate(aggregate).ok()?;
            spec.partial = Some(partial_spec(aggregate, &chained.schema).ok()?);
            schema = Rc::clone(&last.input_schema);
            Some(OperatorSpec::Aggregate(last))
        }
        (OperatorSpec::Sort { exprs, fetch: Some(fetch) }, true) => {
            let order = order_specs(exprs, &chained.schema).ok()?;
            let limit = i64::try_from(*fetch).ok()?;
            spec.partial = Some(PartialSpec::TopK { order, limit });
            Some(plan.op.clone())
        }
        (OperatorSpec::Limit { skip, fetch }, true) => {
            spec.scan.limit = match fetch {
                Some(fetch) => Some(i64::try_from(skip.checked_add(*fetch)?).ok()?),
                None => None,
            };
            Some(plan.op.clone())
        }
        _ => return None,
    };
    Some(LeafCut { scan: chained.scan.clone(), spec, schema, above })
}

/// The operators of `plan`, as [`PhysicalPlan::instantiate`] builds them with `leaves` as its scans, except each leaf
/// [`leaf_cut`] finds, whose rows `leaves` gathers, under what the coordinator runs over them.
///
/// # Errors
///
/// What building an operator fails with.
pub fn instantiate_spread(
    plan: &PhysicalPlan,
    leaves: &mut dyn LeafFactory,
    batch_rows: u32,
) -> Result<Node> {
    if let Some(cut) = keyed_cut(plan, &*leaves, batch_rows) {
        return Ok(Node::leaf(leaves.gather_keyed(&cut)?));
    }
    if let Some(cut) = leaf_cut(plan, leaves, batch_rows) {
        let gathered = Node::leaf(leaves.gather(&cut)?);
        let Some(above) = cut.above else { return Ok(gathered) };
        let input = PhysicalPlan {
            op: OperatorSpec::Values { schema: Rc::clone(&cut.schema), batches: Vec::new() },
            inputs: Vec::new(),
            schema: Rc::clone(&cut.schema),
            rows: plan.rows,
        };
        let top = PhysicalPlan {
            op: above,
            inputs: vec![input],
            schema: Rc::clone(&plan.schema),
            rows: plan.rows,
        };
        return top.instantiate_over(vec![gathered], leaves);
    }
    let children = plan
        .inputs
        .iter()
        .map(|input| instantiate_spread(input, leaves, batch_rows))
        .collect::<Result<Vec<_>>>()?;
    plan.instantiate_over(children, leaves)
}
