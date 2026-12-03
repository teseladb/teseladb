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

use teseladb_sqlplan::common::SqlError;
use teseladb_sqlplan::common::tree_node::{Transformed, TransformedResult, TreeNode};

use crate::physical_expr::expressions::Column;

use crate::driver::{Node, PlanStats};
use crate::dynamic_targets::{
    Target, Want, fan_out, keyed_targets, leaf_targets, top_k_column, unique_name, wants_of_inputs,
};
use crate::fragment::{
    AggregateSpec as FragmentAggregate, ExprSpec, FragmentSpec, OrderSpec, PartialSpec, PartialTop,
};
use crate::fragment_expr::spec_of;
use crate::fragment_plan::scan_fragment;
use crate::join::{BoundsSink, drops_unmatched_probe_rows};
use crate::keyed::{KeyedCut, keyed_cut};
use crate::operator::Operator;
use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_expr::{PhysicalExpr, conjunction};
use crate::physical_planner::TOP_K_MAX_ROWS;
use crate::physical_planner::{
    AggregateLimit, AggregateSpec, HashJoinSpec, OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec,
};
use crate::stage::split_aggregate;
use crate::topk::TopK;

/// The tag of a top-k's threshold among the filters [`spread_wanting`] follows: nothing above a top-k passes it, so
/// below one its threshold is the only filter of a top-k.
const TOP_K_TAG: usize = 0;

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
    /// What each fragment runs, as the plan's operators in the order a fragment builds them
    /// ([`crate::fragment_plan::fragment_operators`]): the scan, its filter, its projection, its partial half and its
    /// limit, each when it has one. `EXPLAIN` shows them as the leaf's stage, and the counters a fragment sends for
    /// `EXPLAIN ANALYZE` go by these numbers (FR-039).
    pub operators: Vec<OperatorSpec>,
}

/// The operators a fragment of `spec` runs over the scan `scan` (the reader, then what `spec` carries), as the plan's
/// operators in the order [`crate::fragment_plan::fragment_operators`] builds them: the reader of `scan`, the filter
/// of its own filters and `filters` when `spec` has one, the projection `project` when `spec` has one, `partial` and
/// the limit of `spec`.
#[expect(
    clippy::type_complexity,
    reason = "the three parts of a leaf's pipeline, named at their one caller"
)]
fn fragment_operator_specs(
    scan: &ScanSpec,
    spec: &FragmentSpec,
    (filters, project, partial): (
        &[&Rc<dyn PhysicalExpr>],
        Option<&[(Rc<dyn PhysicalExpr>, String)]>,
        Option<OperatorSpec>,
    ),
) -> Vec<OperatorSpec> {
    let mut reader = scan.clone();
    // The reader of a fragment does not filter: its filter is the next operator.
    reader.filters.clear();
    let mut out = vec![OperatorSpec::Scan(reader)];
    if spec.filter.is_some() {
        let all = scan.filters.iter().cloned().chain(filters.iter().map(|f| Rc::clone(*f)));
        out.push(OperatorSpec::Filter { predicate: conjunction(all) });
    }
    if let Some(exprs) = project.filter(|_| !spec.project.is_empty()) {
        out.push(OperatorSpec::Projection { exprs: exprs.to_vec() });
    }
    if let Some(partial) = partial.filter(|_| spec.partial.is_some()) {
        out.push(partial);
    }
    if let Some(limit) = spec.scan.limit {
        out.push(OperatorSpec::Limit { skip: 0, fetch: usize::try_from(limit).ok() });
    }
    out
}

/// The operators the fragments of `scan` run when the coordinator's scan reads them through the scan seam with
/// `spec` ([`crate::fragment_plan::scan_fragment`]): the reader, and the filter of the scan's filters when the
/// fragment carries it. The coordinator applies the scan's filters again over what they send.
pub fn scan_operators(scan: &ScanSpec, spec: &FragmentSpec) -> Vec<OperatorSpec> {
    fragment_operator_specs(scan, spec, (&[], None, None))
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

    /// Whether keyed stages may chain ([`crate::keyed::CHAINED_SPEC_VERSION`]): a stage fed by another stage, a stage
    /// with a chain of filters, projections and a partial reduction over its operator, a stage that sends to another
    /// stage. Only once every node that may run a stage reads them; by default not, and the cut opens only stages over
    /// leaves that send to the coordinator.
    fn stage_chains(&self) -> bool {
        false
    }

    /// Opens the keyed stage `cut` on its partitions, the stages that feed it ([`crate::keyed::KeyedInput::Stage`]),
    /// each on the same partitions and sending to it, and the fragments of every leaf under them: the operator that
    /// receives what the partitions of `cut` send. Called only when [`LeafFactory::partitions`] gave partitions.
    ///
    /// # Errors
    ///
    /// What opening the stage or its fragments fails with.
    fn gather_keyed(&mut self, _cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        Err(crate::error::not_supported("keyed stages are not opened here"))
    }

    /// Where a hash join over the leaf the last [`LeafFactory::gather`] opened, its probe side, sends the bounds of
    /// its build side's keys: to the fragments of that leaf, as dynamic filters on the columns the bounds name (025
    /// FR-052). `None` (the default): the fragments get none.
    fn last_gather_filters(&mut self) -> Option<BoundsSink> {
        None
    }

    /// [`LeafFactory::last_gather_filters`] for a hash join, which reads its probe side only once its build side is
    /// whole and then calls the sink once: the factory may hold the probe side's fragments back until that call, so
    /// that what they still read is read with the bounds (025 FR-052). By default the same as
    /// [`LeafFactory::last_gather_filters`].
    fn last_join_filters(&mut self) -> Option<BoundsSink> {
        self.last_gather_filters()
    }

    /// Where an operator above the keyed stage the last [`LeafFactory::gather_keyed`] opened sends a dynamic filter
    /// for the fragments of the stage's input `input` (the threshold of a top-k by a column that comes from it), on
    /// the column of what they send the bounds name (025 FR-052). `None` (the default): they get none.
    fn last_keyed_filters(&mut self, _input: usize) -> Option<BoundsSink> {
        None
    }
}

/// A chain of a filter and a projection over a scan, as a fragment reads it.
struct Chain<'a> {
    scan: &'a ScanSpec,
    /// The filters over the scan's columns, above its own.
    filters: Vec<&'a Rc<dyn PhysicalExpr>>,
    /// The projection over the scan's columns: a projection over another one names the scan's columns through it.
    project: Option<Vec<(Rc<dyn PhysicalExpr>, String)>>,
    /// The schema the chain gives.
    schema: SchemaRef,
}

/// `expr`, over the columns `below` gives, as an expression over the columns `below` reads: each column it names
/// becomes the expression of `below` that gives it. `None` when it names a column `below` does not give.
fn through(
    expr: &Rc<dyn PhysicalExpr>,
    below: &[(Rc<dyn PhysicalExpr>, String)],
) -> Option<Rc<dyn PhysicalExpr>> {
    Rc::clone(expr)
        .transform_up(|node| match node.downcast_ref::<Column>() {
            Some(column) => match below.get(column.index()) {
                Some((given, _)) => Ok(Transformed::yes(Rc::clone(given))),
                None => Err(SqlError::Plan("a column a projection below does not give".into())),
            },
            None => Ok(Transformed::no(node)),
        })
        .data()
        .ok()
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
            // A projection over another one (the planner puts the expressions a join's keys are under the join, over
            // what the side gives) is one projection of the scan's columns: a fragment carries it whole.
            let exprs = match below.project.take() {
                None => exprs.clone(),
                Some(lower) => exprs
                    .iter()
                    .map(|(expr, name)| Some((through(expr, &lower)?, name.clone())))
                    .collect::<Option<Vec<_>>>()?,
            };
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
    if let Some(exprs) = &chain.project {
        spec.project = exprs
            .iter()
            .map(|(expr, name)| Ok((name.clone(), spec_of(expr, schema)?)))
            .collect::<Result<Vec<_>>>()
            .ok()?;
    }
    Some(spec)
}

/// `expr` as a fragment names it over `schema`: each column by the name of its place in `schema`. The plan's
/// expressions name their columns as the plan does; over a schema whose names were made unique (the columns a keyed
/// stage gives), the place decides.
fn spec_at(expr: &Rc<dyn PhysicalExpr>, schema: &Schema) -> Result<ExprSpec> {
    let named = Rc::new(schema.clone());
    let placed = crate::physical_expr::expressions::with_new_schema(Rc::clone(expr), &named)?;
    spec_of(&placed, schema)
}

fn order_specs(
    exprs: &[teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr],
    schema: &Schema,
) -> Result<Vec<OrderSpec>> {
    exprs
        .iter()
        .map(|sort| {
            Ok(OrderSpec {
                expr: spec_at(&sort.expr, schema)?,
                descending: sort.options.descending,
                nulls_first: sort.options.nulls_first,
            })
        })
        .collect()
}

/// An aggregate as a fragment carries it, with its `FILTER (WHERE ...)`.
pub(crate) fn aggregate_spec(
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
            .map(|arg| spec_at(arg, schema))
            .collect::<Result<Vec<_>>>()?,
        name: aggregate.name().to_owned(),
        distinct: aggregate.is_distinct(),
        ignore_nulls: aggregate.ignore_nulls(),
        order: order_specs(aggregate.order_bys(), schema)?,
        filter: filter.map(|filter| spec_at(filter, schema)).transpose()?,
    })
}

/// The partial half of `aggregate` over the rows of `schema`, as a fragment carries it.
pub(crate) fn partial_spec(aggregate: &AggregateSpec, schema: &Schema) -> Result<PartialSpec> {
    let group_by = aggregate
        .group_by
        .iter()
        .map(|(expr, name)| Ok((name.clone(), spec_at(expr, schema)?)))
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
    // The partial half a fragment runs, as the plan's operator.
    let mut partial = None;
    let above = match (&plan.op, reduce) {
        (_, false) => None,
        (OperatorSpec::Aggregate(aggregate), true) => {
            let (first, last) = split_aggregate(aggregate).ok()?;
            spec.partial = Some(partial_spec(aggregate, &chained.schema).ok()?);
            schema = Rc::clone(&last.input_schema);
            partial = Some(OperatorSpec::Aggregate(first));
            Some(OperatorSpec::Aggregate(last))
        }
        (OperatorSpec::Sort { exprs, fetch: Some(fetch) }, true) => {
            // A fragment keeps its first rows in a heap, which pays while they are few: past what the plan itself
            // gives a heap, a fragment would hold in its own every row it reads and cut none, and the coordinator
            // sorts them all the same. Its rows then go up as they are.
            if *fetch <= TOP_K_MAX_ROWS {
                let order = order_specs(exprs, &chained.schema).ok()?;
                let limit = i64::try_from(*fetch).ok()?;
                spec.partial = Some(PartialSpec::TopK { order, limit });
                partial = Some(plan.op.clone());
            }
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
    let operators = fragment_operator_specs(
        chained.scan,
        &spec,
        (&chained.filters, chained.project.as_deref(), partial),
    );
    Some(LeafCut { scan: chained.scan.clone(), spec, schema, above, operators })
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
    spread(plan, leaves, batch_rows, &mut None)
}

/// What [`instantiate_spread_counted`] builds.
#[derive(Debug)]
pub struct CountedSpread {
    /// The root of the coordinator's operators.
    pub root: Node,
    /// What each operator the coordinator runs does, by its number in [`CountedSpread::operators`].
    pub stats: Rc<PlanStats>,
    /// The operators the coordinator runs, each after those of its inputs: the coordinator's stage. The receivers of
    /// what leaves and keyed stages send are not among them; an operator over one counts its steps.
    pub operators: Vec<OperatorSpec>,
}

/// [`instantiate_spread`] with what each operator the coordinator runs does counted (`EXPLAIN ANALYZE`, FR-039): the
/// same cut, so the stages `EXPLAIN` shows are those the statement runs. What the leaves and the keyed stages do,
/// their fragments count where they run.
///
/// # Errors
///
/// What building an operator fails with.
pub fn instantiate_spread_counted(
    plan: &PhysicalPlan,
    leaves: &mut dyn LeafFactory,
    batch_rows: u32,
) -> Result<CountedSpread> {
    let stats = Rc::new(PlanStats::default());
    let mut counting = Some(Counting { stats: Rc::clone(&stats), operators: Vec::new() });
    let root = spread(plan, leaves, batch_rows, &mut counting)?;
    let operators = counting.map(|counting| counting.operators).unwrap_or_default();
    Ok(CountedSpread { root, stats, operators })
}

/// The coordinator's operators as [`instantiate_spread_counted`] numbers them.
struct Counting {
    stats: Rc<PlanStats>,
    operators: Vec<OperatorSpec>,
}

/// `node`, the operator `op` of the coordinator, counted as its next operator when counting.
fn counted(node: Node, op: &OperatorSpec, counting: &mut Option<Counting>) -> Node {
    match counting {
        Some(counting) => {
            let number = counting.operators.len();
            counting.operators.push(op.clone());
            node.counted(&counting.stats, number)
        }
        None => node,
    }
}

/// The operator `above` of the coordinator, in the place of `plan`, over `gathered`, the rows of `schema` a leaf's
/// fragments or a keyed stage's partitions send.
fn over_gathered(
    plan: &PhysicalPlan,
    (above, schema): (OperatorSpec, &SchemaRef),
    gathered: Node,
    leaves: &mut dyn LeafFactory,
    counting: &mut Option<Counting>,
) -> Result<Node> {
    let input = PhysicalPlan {
        op: OperatorSpec::Values { schema: Rc::clone(schema), batches: Vec::new() },
        inputs: Vec::new(),
        schema: Rc::clone(schema),
        rows: plan.rows,
    };
    let top = PhysicalPlan {
        op: above,
        inputs: vec![input],
        schema: Rc::clone(&plan.schema),
        rows: plan.rows,
    };
    let node = top.instantiate_over(vec![gathered], leaves)?;
    Ok(counted(node, &top.op, counting))
}

fn spread(
    plan: &PhysicalPlan,
    leaves: &mut dyn LeafFactory,
    batch_rows: u32,
    counting: &mut Option<Counting>,
) -> Result<Node> {
    Ok(spread_wanting(plan, leaves, batch_rows, counting, &[])?.0)
}

/// The top-k of `op`, a sort with a limit over rows of `schema`, that sends its threshold to `sink` (025 FR-052), when
/// its first key is a column a filter can name and puts nulls last; `None` otherwise, and the plan builds it.
fn top_k_with_threshold(
    op: &OperatorSpec,
    schema: &SchemaRef,
    sink: Option<BoundsSink>,
) -> Result<Option<Box<dyn Operator>>> {
    let (OperatorSpec::Sort { exprs, fetch: Some(fetch) }, Some(sink)) = (op, sink) else {
        return Ok(None);
    };
    if *fetch == 0 || *fetch > TOP_K_MAX_ROWS {
        return Ok(None);
    }
    let Some((column, descending)) = top_k_column(exprs) else { return Ok(None) };
    if unique_name(schema, column).is_none() {
        return Ok(None);
    }
    let top = TopK::try_new(exprs.clone(), Rc::clone(schema), *fetch)?;
    Ok(Some(Box::new(top.with_threshold(column, descending, sink))))
}

/// [`spread`] of `plan` when the operators above it want dynamic filters on the columns `wants` of its output (025
/// FR-052, [`crate::dynamic_targets`]): the node, and where each of those filters reaches the fragments of a leaf or
/// a keyed stage below.
fn spread_wanting(
    plan: &PhysicalPlan,
    leaves: &mut dyn LeafFactory,
    batch_rows: u32,
    counting: &mut Option<Counting>,
    wants: &[Want],
) -> Result<(Node, Vec<Target>)> {
    if let Some(cut) = keyed_cut(plan, &*leaves, batch_rows) {
        let gathered = Node::leaf(leaves.gather_keyed(&cut)?);
        // The filters wanted name the columns of the stage's own output; with operators above it they name those of
        // the operators' output, and none goes down.
        let named = if cut.above.is_none() { keyed_targets(&cut, wants) } else { Vec::new() };
        let targets = named
            .into_iter()
            .filter_map(|(input, tag, column)| {
                Some(Target { tag, column, sink: leaves.last_keyed_filters(input)? })
            })
            .collect();
        let Some(above) = cut.above else { return Ok((gathered, targets)) };
        let node = over_gathered(plan, (above, &cut.schema), gathered, leaves, counting)?;
        return Ok((node, targets));
    }
    if let Some(cut) = leaf_cut(plan, leaves, batch_rows) {
        let gathered = Node::leaf(leaves.gather(&cut)?);
        let named = leaf_targets(&cut, wants);
        // A top-k over the gathered rows sends its threshold to the same fragments.
        let top_k = matches!(&cut.above, Some(OperatorSpec::Sort { fetch: Some(_), .. }));
        let sink = if named.is_empty() && !top_k { None } else { leaves.last_gather_filters() };
        let targets = match &sink {
            Some(sink) => named
                .into_iter()
                .map(|(tag, column)| Target { tag, column, sink: sink.clone() })
                .collect(),
            None => Vec::new(),
        };
        let Some(above) = cut.above else { return Ok((gathered, targets)) };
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
        let node = match top_k_with_threshold(&top.op, &cut.schema, sink)? {
            Some(op) => Node::new(op, vec![gathered]),
            None => top.instantiate_over(vec![gathered], leaves)?,
        };
        return Ok((counted(node, &top.op, counting), targets));
    }
    if let OperatorSpec::HashJoin(join) = &plan.op
        && drops_unmatched_probe_rows(join.kind, join.build, join.null_equal, join.null_aware)
    {
        return spread_join(plan, join, leaves, batch_rows, counting, wants);
    }
    if let OperatorSpec::Sort { exprs, fetch: Some(_) } = &plan.op
        && let (Some((column, _)), Some(input)) = (top_k_column(exprs), plan.inputs.first())
    {
        // A top-k over rows the coordinator makes (a join, an aggregation): its threshold follows its first key down
        // to the leaves it comes from. Nothing above passes a top-k.
        let tag = TOP_K_TAG;
        let (child, reached) =
            spread_wanting(input, leaves, batch_rows, counting, &[Want { tag, column }])?;
        let mine: Vec<(usize, Target)> = reached
            .into_iter()
            .filter(|target| target.tag == tag)
            .map(|target| (0, target))
            .collect();
        let sink = (!mine.is_empty()).then(|| fan_out(mine));
        let node = match top_k_with_threshold(&plan.op, &input.schema, sink)? {
            Some(op) => Node::new(op, vec![child]),
            None => plan.instantiate_over(vec![child], leaves)?,
        };
        return Ok((counted(node, &plan.op, counting), Vec::new()));
    }
    let below = wants_of_inputs(plan, wants);
    let mut children = Vec::with_capacity(plan.inputs.len());
    let mut targets = Vec::new();
    for (input, wants) in plan.inputs.iter().zip(&below) {
        let (child, reached) = spread_wanting(input, leaves, batch_rows, counting, wants)?;
        children.push(child);
        targets.extend(reached);
    }
    let node = plan.instantiate_over(children, leaves)?;
    Ok((counted(node, &plan.op, counting), targets))
}

/// [`spread`] of a hash join `join` (the operator of `plan`) that the coordinator runs and whose unmatched probe rows
/// may be dropped: when its probe side is a leaf whose fragments send their rows as they read them (no partial half
/// above them at the coordinator), the join sends the bounds of its build side's keys to those fragments once the
/// build side is whole (025 FR-052), through [`LeafFactory::last_gather_filters`].
fn spread_join(
    plan: &PhysicalPlan,
    join: &HashJoinSpec,
    leaves: &mut dyn LeafFactory,
    batch_rows: u32,
    counting: &mut Option<Counting>,
    wants: &[Want],
) -> Result<(Node, Vec<Target>)> {
    let probe = match join.build {
        crate::join::BuildSide::Left => 1,
        crate::join::BuildSide::Right => 0,
    };
    // The filters an operator above wants go on to the side their columns come from.
    let below = wants_of_inputs(plan, wants);
    let mut children = Vec::with_capacity(plan.inputs.len());
    let mut targets = Vec::new();
    let mut sink = None;
    for ((index, input), wants) in plan.inputs.iter().enumerate().zip(&below) {
        // The leaf `spread` gathers for this input, if any: no keyed stage is tried first and its cut has nothing
        // above it, so the join reads the fragments' rows themselves, with the column names they send.
        // A join without keys sends no bounds (`HashJoin::with_build_bounds` drops the sink): its probe side is not
        // held for them.
        let gathered = index == probe
            && !join.left_keys.is_empty()
            && keyed_cut(input, &*leaves, batch_rows).is_none()
            && leaf_cut(input, &*leaves, batch_rows).is_some_and(|cut| cut.above.is_none());
        let (child, reached) = spread_wanting(input, leaves, batch_rows, counting, wants)?;
        children.push(child);
        targets.extend(reached);
        if gathered {
            sink = leaves.last_join_filters();
        }
    }
    let Some(sink) = sink else {
        let node = plan.instantiate_over(children, leaves)?;
        return Ok((counted(node, &plan.op, counting), targets));
    };
    let joined = PhysicalPlan {
        op: OperatorSpec::HashJoin(HashJoinSpec { bounds: Some(sink), ..join.clone() }),
        inputs: plan.inputs.clone(),
        schema: Rc::clone(&plan.schema),
        rows: plan.rows,
    };
    let node = joined.instantiate_over(children, leaves)?;
    Ok((counted(node, &plan.op, counting), targets))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlfn::aggregate::sum::sum_udaf;

    use super::*;
    use crate::physical_expr::aggregate::AggregateExprBuilder;

    #[test]
    fn a_reversed_aggregate_is_refused_as_not_supported_and_a_plain_one_travels() -> Result<()> {
        let schema: SchemaRef = Rc::new(Schema::new(vec![Field::new("v", DataType::Int64, true)]));
        let value: Rc<dyn PhysicalExpr> = Rc::new(Column::new("v", 0));
        let build = |reversed: bool| {
            let builder = AggregateExprBuilder::new(sum_udaf(), vec![Rc::clone(&value)])
                .schema(Rc::clone(&schema))
                .alias("s");
            let builder = if reversed { builder.reversed() } else { builder };
            builder.build()
        };
        let error = aggregate_spec(&build(true)?, None, &schema).expect_err("reversed");
        assert_eq!(crate::error::code_of(&error), Some(crate::error::COMMAND_NOT_SUPPORTED));
        let plain = aggregate_spec(&build(false)?, None, &schema)?;
        assert_eq!((plain.function.as_str(), plain.name.as_str()), ("sum", "s"));
        assert_eq!(plain.args, vec![ExprSpec::Column("v".into())]);
        Ok(())
    }

    #[test]
    fn a_column_a_projection_below_does_not_give_cannot_go_through_it() {
        let below: Vec<(Rc<dyn PhysicalExpr>, String)> =
            vec![(Rc::new(Column::new("a", 0)), "x".to_owned())];
        let given: Rc<dyn PhysicalExpr> = Rc::new(Column::new("x", 0));
        let missing: Rc<dyn PhysicalExpr> = Rc::new(Column::new("y", 1));
        let through_given = through(&given, &below).expect("x is given");
        assert_eq!(through_given.to_string(), "a@0");
        assert!(through(&missing, &below).is_none());
    }
}
