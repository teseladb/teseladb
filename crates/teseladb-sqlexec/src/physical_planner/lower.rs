//! The walk of the logical plan: each node becomes its operator, with its expressions made physical against the
//! schema of its input, as the original's `map_logical_node_to_physical` does.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, RecordBatch};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatchOptions;
use teseladb_sqlplan::common::tree_node::{TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::common::{
    DFSchema, DefaultHashBuilder, HashMap, JoinType as LogicalJoinType, NullEquality, NullHandling,
    Result, ScalarValue, SqlError, TableReference,
};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::expr::{GroupingSet, NullTreatment, WindowFunction};
use teseladb_sqlplan::expr::physical_planning_context::{
    PhysicalPlanningContext, ScalarSubqueryResults, SubqueryIndex,
};
use teseladb_sqlplan::expr::utils::generate_sort_key;
use teseladb_sqlplan::expr::{
    Aggregate, EmptyRelation, Expr, FetchType, Filter, Join, Limit, LimitEffect, LogicalPlan,
    Projection, SkipType, Sort, Subquery, TableScan, Unnest, Values, Window, WindowFrame,
    WindowFrameBound, WindowFrameUnits,
};

use super::instantiate::TOP_K_MAX_ROWS;
use super::{
    AggregateLimit, AggregateSpec, HashJoinSpec, OperatorSpec, PhysicalPlan, ScanSpec, UnnestSpec,
    WindowSpec,
};
use crate::aggregate::AggregateMode;
use crate::join::{BuildSide, JoinType, broadcasts_build, choose_build_side};
use crate::operator::Batch;
use crate::physical_expr::aggregate::LoweredAggregateBuilder;
use crate::physical_expr::expressions::{Column, Literal};
use crate::physical_expr::window::{
    PlainAggregateWindowExpr, SlidingAggregateWindowExpr, StandardWindowExpr, WindowExpr,
};
use crate::physical_expr::{
    PhysicalExpr, PhysicalSortExpr, create_physical_expr, create_physical_sort_exprs,
};
use crate::stage::RangeInfo;
use crate::window::create_window_expr;

/// The ranges of a table, as the caller knows them.
pub type Ranges<'a> = &'a dyn Fn(&TableReference) -> Vec<RangeInfo>;

/// The physical plan of the optimized logical plan `plan`, whose tables are spread over the ranges `ranges` gives.
pub fn create_physical_plan(plan: &LogicalPlan, ranges: Ranges<'_>) -> Result<PhysicalPlan> {
    Lowering { ranges, props: ExecutionProps::new() }.plan(plan)
}

struct Lowering<'a> {
    ranges: Ranges<'a>,
    props: ExecutionProps,
}

/// The uncorrelated scalar subqueries in the expressions of `plan`, without going into the subqueries.
fn collect_scalar_subqueries(plan: &LogicalPlan) -> Result<Vec<Subquery>> {
    let mut subqueries: Vec<Subquery> = Vec::new();
    plan.apply(|node| {
        node.apply_expressions(|expr| {
            expr.apply(|e| {
                if let Expr::ScalarSubquery(subquery) = e
                    && subquery.outer_ref_columns.is_empty()
                    && !subqueries.contains(subquery)
                {
                    subqueries.push(subquery.clone());
                }
                Ok(TreeNodeRecursion::Continue)
            })
        })
    })?;
    Ok(subqueries)
}

/// Whether the start of a frame is not after its end, as the original checks it.
fn is_window_frame_bound_valid(window_frame: &WindowFrame) -> bool {
    match (&window_frame.start_bound, &window_frame.end_bound) {
        (WindowFrameBound::Following(_), WindowFrameBound::Preceding(_))
        | (WindowFrameBound::Following(_), WindowFrameBound::CurrentRow)
        | (WindowFrameBound::CurrentRow, WindowFrameBound::Preceding(_)) => false,
        (WindowFrameBound::Preceding(lhs), WindowFrameBound::Preceding(rhs)) => {
            !rhs.is_null() && (lhs.is_null() || (lhs >= rhs))
        }
        (WindowFrameBound::Following(lhs), WindowFrameBound::Following(rhs)) => {
            !lhs.is_null() && (rhs.is_null() || (lhs <= rhs))
        }
        _ => true,
    }
}

/// The percentage of its input rows a filter is expected to keep when nothing more is known of its columns: the
/// original's default selectivity (`FILTER_EXEC_DEFAULT_SELECTIVITY` of its filter, `default_filter_selectivity`).
const DEFAULT_FILTER_SELECTIVITY: u64 = 20;

/// The rows a filter over `rows` rows is expected to give.
fn selected(rows: u64) -> u64 {
    rows.saturating_mul(DEFAULT_FILTER_SELECTIVITY) / 100
}

/// The bytes a value of a column of variable width is expected to take.
const VARIABLE_VALUE_BYTES: u64 = 32;

/// The bytes a row of `schema` is expected to take, from the widths of its types: what the size of a build side is
/// estimated with when the original's thresholds of a collected build side are applied.
fn row_bytes(schema: &Schema) -> u64 {
    schema
        .fields()
        .iter()
        .map(|field| {
            field.data_type().primitive_width().map_or(VARIABLE_VALUE_BYTES, |width| width as u64)
        })
        .sum::<u64>()
        .max(1)
}

/// The first node under the projections from `plan`, which keep its rows.
fn under_projections(mut plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
    while matches!(plan.op, OperatorSpec::Projection { .. }) && plan.inputs.len() == 1 {
        plan = &mut plan.inputs[0];
    }
    plan
}

/// The original's `LimitedDistinctAggregation`: an aggregation with groups and no aggregate under a limit that reads
/// `rows` rows, with only projections between, gives any `rows` of its groups and stops.
fn limited_distinct(plan: &mut PhysicalPlan, rows: usize) {
    let plan = under_projections(plan);
    if let OperatorSpec::Aggregate(spec) = &mut plan.op
        && rows > 0
        && spec.aggregates.is_empty()
        && !spec.group_by.is_empty()
        && spec.mode == AggregateMode::Single
        && spec.limit.is_none()
    {
        spec.limit = Some(AggregateLimit::Distinct(rows));
        plan.rows = plan.rows.min(rows as u64);
    }
}

/// The original's `TopKAggregation`: a sort by one column that keeps `limit` rows, over projections that only rename
/// it, over an aggregation by one key whose single aggregate is that column, a `min` in ascending or a `max` in
/// descending order (or with no aggregate, a sort by the key), keeps `limit` groups. A `NULLS FIRST` order over an
/// argument with nulls is left alone: a group's first null would place it before the others.
fn topk_aggregation(plan: &mut PhysicalPlan, exprs: &[PhysicalSortExpr], limit: usize) {
    let [sort] = exprs else { return };
    if limit == 0 || limit > TOP_K_MAX_ROWS {
        return;
    }
    let Some(column) = sort.expr.downcast_ref::<Column>() else { return };
    let mut index = column.index();
    let mut plan = plan;
    while let OperatorSpec::Projection { exprs } = &plan.op {
        let Some(source) = exprs.get(index).and_then(|(expr, _)| expr.downcast_ref::<Column>())
        else {
            return;
        };
        index = source.index();
        if plan.inputs.len() != 1 {
            return;
        }
        plan = &mut plan.inputs[0];
    }
    let OperatorSpec::Aggregate(spec) = &mut plan.op else { return };
    if spec.mode != AggregateMode::Single
        || spec.limit.is_some()
        || spec.group_by.len() != 1
        || spec.filters.iter().any(Option::is_some)
    {
        return;
    }
    let ordered = match spec.aggregates.as_slice() {
        [] => index == 0,
        [aggregate] => {
            let arguments = aggregate.expressions();
            let [argument] = arguments.as_slice() else { return };
            let fits = aggregate.get_minmax_desc().is_some_and(|(field, descending)| {
                descending == sort.options.descending
                    && argument
                        .data_type(&spec.input_schema)
                        .is_ok_and(|data_type| &data_type == field.data_type())
            }) && aggregate.order_bys().is_empty()
                // The partial half keeps the value as its state: one field of the same type.
                && aggregate.state_fields().is_ok_and(|fields| {
                    matches!(fields.as_slice(), [state] if state.data_type() == aggregate.field().data_type())
                })
                && !(sort.options.nulls_first
                    && argument.nullable(&spec.input_schema).unwrap_or(true));
            index == 1 && fits
        }
        _ => false,
    };
    if ordered {
        spec.limit = Some(AggregateLimit::TopK { limit, options: sort.options });
        plan.rows = plan.rows.min(limit as u64);
    }
}

/// How far past a limit the windows `exprs` read their input, as the original's `window_lookahead`: the rows the
/// limit must at least read and the rows past them; `None` when a frame or a function does not bound it.
fn window_lookahead(exprs: &[Rc<dyn WindowExpr>]) -> Option<(usize, usize)> {
    let (mut min_rows, mut relative, mut frame_end) = (0usize, 0usize, 0usize);
    for expr in exprs {
        let any = expr.as_any();
        if !any.is::<PlainAggregateWindowExpr>() && !any.is::<SlidingAggregateWindowExpr>() {
            let standard = any.downcast_ref::<StandardWindowExpr>()?;
            match standard.get_standard_func_expr().limit_effect() {
                LimitEffect::None => {}
                LimitEffect::Unknown => return None,
                LimitEffect::Relative(rows) => relative = relative.max(rows),
                LimitEffect::Absolute(rows) => min_rows = min_rows.max(rows),
            }
        }
        // Only a `ROWS` frame with a literal end bounds what a row reads ahead.
        let frame = expr.get_window_frame();
        if frame.units != WindowFrameUnits::Rows {
            return None;
        }
        let end = match &frame.end_bound {
            WindowFrameBound::Preceding(_) | WindowFrameBound::CurrentRow => 0,
            WindowFrameBound::Following(ScalarValue::UInt64(Some(rows))) => {
                usize::try_from(*rows).ok()?
            }
            _ => return None,
        };
        frame_end = frame_end.max(end);
    }
    Some((min_rows, frame_end.saturating_add(relative)))
}

/// The original's `LimitPushPastWindows`: a limit that reads `rows` rows over windows (with projections between)
/// needs of the sort under them only its first rows, those plus the rows the windows read ahead, so that sort keeps
/// only them. The window's input is sorted by its partitions and its order, so each output row depends only on the
/// rows before it and the few its frame and functions read ahead.
fn limit_past_windows(plan: &mut PhysicalPlan, rows: usize) {
    let (mut limit, mut ahead, mut through_window) = (rows, 0usize, false);
    let mut plan = plan;
    loop {
        match &mut plan.op {
            OperatorSpec::Projection { .. } => {}
            OperatorSpec::Window(spec) => {
                let Some((min_rows, more)) = window_lookahead(&spec.exprs) else { return };
                limit = limit.max(min_rows);
                ahead = ahead.saturating_add(more);
                through_window = true;
            }
            OperatorSpec::Sort { fetch, .. } if through_window => {
                let wanted = limit.saturating_add(ahead);
                let kept = fetch.map_or(wanted, |existing| existing.min(wanted));
                *fetch = Some(kept);
                plan.rows = plan.rows.min(kept as u64);
                return;
            }
            _ => return,
        }
        if plan.inputs.len() != 1 {
            return;
        }
        plan = &mut plan.inputs[0];
    }
}

fn arrow(schema: &DFSchema) -> SchemaRef {
    Rc::clone(schema.inner())
}

fn node(op: OperatorSpec, inputs: Vec<PhysicalPlan>, schema: SchemaRef, rows: u64) -> PhysicalPlan {
    PhysicalPlan { op, inputs, schema, rows }
}

/// The columns `columns` of `plan`, with the names `names`.
fn pick(plan: PhysicalPlan, columns: &[usize], names: &[String]) -> PhysicalPlan {
    let input = Rc::clone(&plan.schema);
    let exprs: Vec<(Rc<dyn PhysicalExpr>, String)> = columns
        .iter()
        .zip(names)
        .map(|(&column, name)| {
            let expr: Rc<dyn PhysicalExpr> =
                Rc::new(Column::new(input.field(column).name(), column));
            (expr, name.clone())
        })
        .collect();
    let fields: Vec<FieldRef> = columns
        .iter()
        .zip(names)
        .map(|(&column, name)| {
            let field = input.field(column);
            Rc::new(Field::new(name, field.data_type().clone(), field.is_nullable()))
        })
        .collect();
    let rows = plan.rows;
    node(OperatorSpec::Projection { exprs }, vec![plan], Rc::new(Schema::new(fields)), rows)
}

/// The fields `exprs` give over `input`, with their names.
fn expr_fields(exprs: &[(Rc<dyn PhysicalExpr>, String)], input: &Schema) -> Result<Vec<FieldRef>> {
    exprs
        .iter()
        .map(|(expr, name)| {
            let field = expr.return_field(input)?;
            Ok(Rc::new(Field::new(name, field.data_type().clone(), field.is_nullable())))
        })
        .collect()
}

/// One side of a join with its keys as columns: the keys that are expressions are computed by a projection that
/// adds them after the columns of the side.
struct Side {
    plan: PhysicalPlan,
    schema: DFSchema,
    keys: Vec<usize>,
    width: usize,
}

/// What a join of the original's kinds is in the node's: its kind and whether its sides swap.
fn join_kind(kind: LogicalJoinType) -> Result<(JoinType, bool)> {
    Ok(match kind {
        LogicalJoinType::Inner => (JoinType::Inner, false),
        LogicalJoinType::Left => (JoinType::Left, false),
        LogicalJoinType::Right => (JoinType::Right, false),
        LogicalJoinType::Full => (JoinType::Full, false),
        LogicalJoinType::LeftSemi => (JoinType::Semi, false),
        LogicalJoinType::LeftAnti => (JoinType::Anti, false),
        LogicalJoinType::RightSemi => (JoinType::Semi, true),
        LogicalJoinType::RightAnti => (JoinType::Anti, true),
        other => {
            return Err(SqlError::NotImplemented(format!(
                "a join of kind {other} has no operator"
            )));
        }
    })
}

/// The schema of the join `kind` of `left` and `right`, as its operator gives it.
fn join_schema(kind: JoinType, left: &Schema, right: &Schema) -> SchemaRef {
    if matches!(kind, JoinType::Semi | JoinType::Anti) {
        return Rc::new(left.clone());
    }
    let left_null = matches!(kind, JoinType::Right | JoinType::Full);
    let right_null = matches!(kind, JoinType::Left | JoinType::Full);
    let side = |schema: &Schema, null: bool| -> Vec<FieldRef> {
        schema
            .fields()
            .iter()
            .map(|field| {
                Rc::new(Field::new(
                    field.name(),
                    field.data_type().clone(),
                    null || field.is_nullable(),
                ))
            })
            .collect()
    };
    let mut fields = side(left, left_null);
    fields.extend(side(right, right_null));
    Rc::new(Schema::new(fields))
}

/// The schema of a nested loop join of `left` and `right`: its right columns admit nulls in every kind.
fn nested_schema(left: &Schema, right: &Schema) -> SchemaRef {
    join_schema(JoinType::Left, left, right)
}

/// Whether an expression of `plan` or of its inputs gives other values each time it is read.
fn has_volatile(plan: &LogicalPlan) -> Result<bool> {
    plan.exists(|node| Ok(node.expressions().iter().any(Expr::is_volatile)))
}

/// The full join without equality of `left` and `right` on `filter` (over left ++ right; `swapped` is the same
/// condition over right ++ left): the left join of the two, and the right rows no left row matches with nulls for the
/// left columns, one after the other.
fn full_without_equality(
    left: PhysicalPlan,
    right: PhysicalPlan,
    filter: Option<Rc<dyn PhysicalExpr>>,
    swapped: Option<Rc<dyn PhysicalExpr>>,
    rows: u64,
) -> Result<PhysicalPlan> {
    let schema = join_schema(JoinType::Full, &left.schema, &right.schema);
    let (left_schema, right_rows) = (Rc::clone(&left.schema), right.rows);
    let matched = node(
        OperatorSpec::NestedLoopJoin { kind: JoinType::Left, filter },
        vec![left.clone(), right.clone()],
        Rc::clone(&schema),
        rows,
    );
    let right_schema = Rc::clone(&right.schema);
    let unmatched = node(
        OperatorSpec::NestedLoopJoin { kind: JoinType::Anti, filter: swapped },
        vec![right, left],
        Rc::clone(&right_schema),
        right_rows,
    );
    let mut exprs: Vec<(Rc<dyn PhysicalExpr>, String)> = Vec::with_capacity(schema.fields().len());
    for field in left_schema.fields() {
        let null = ScalarValue::try_from(field.data_type())?;
        exprs.push((Rc::new(Literal::new(null)), field.name().clone()));
    }
    for (index, field) in right_schema.fields().iter().enumerate() {
        exprs.push((Rc::new(Column::new(field.name(), index)), field.name().clone()));
    }
    let padded =
        node(OperatorSpec::Projection { exprs }, vec![unmatched], Rc::clone(&schema), right_rows);
    Ok(node(OperatorSpec::Union, vec![matched, padded], schema, rows.saturating_add(right_rows)))
}

impl Lowering<'_> {
    /// `plan` with its uncorrelated scalar subqueries planned apart and run before it.
    fn plan(&self, plan: &LogicalPlan) -> Result<PhysicalPlan> {
        let subqueries = collect_scalar_subqueries(plan)?;
        if subqueries.is_empty() {
            return self.lower(plan, &PhysicalPlanningContext::default());
        }
        let mut inputs = Vec::with_capacity(subqueries.len() + 1);
        let mut types = Vec::with_capacity(subqueries.len());
        let mut indexes = HashMap::with_hasher(DefaultHashBuilder::default());
        for (index, subquery) in subqueries.into_iter().enumerate() {
            let planned = self.plan(&subquery.subquery)?;
            if planned.schema.fields().len() != 1 {
                return Err(SqlError::Plan(format!(
                    "a scalar subquery gives one column, not {}",
                    planned.schema.fields().len()
                )));
            }
            types.push(planned.schema.field(0).data_type().clone());
            inputs.push(planned);
            indexes.insert(subquery, SubqueryIndex::new(index));
        }
        let results = ScalarSubqueryResults::new(inputs.len());
        let ctx = PhysicalPlanningContext::new(indexes, results.clone());
        let main = self.lower(plan, &ctx)?;
        let (schema, rows) = (Rc::clone(&main.schema), main.rows);
        inputs.push(main);
        Ok(node(OperatorSpec::ScalarSubqueries { results, types }, inputs, schema, rows))
    }

    fn expr(
        &self,
        expr: &Expr,
        schema: &DFSchema,
        ctx: &PhysicalPlanningContext,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        create_physical_expr(expr, schema, &self.props, ctx)
    }

    fn lower(&self, plan: &LogicalPlan, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        match plan {
            LogicalPlan::TableScan(scan) => self.scan(scan, ctx),
            LogicalPlan::Values(values) => self.values(values, ctx),
            LogicalPlan::EmptyRelation(empty) => Self::empty(empty),
            LogicalPlan::Projection(projection) => self.projection(projection, ctx),
            LogicalPlan::Filter(filter) => self.filter(filter, ctx),
            LogicalPlan::Window(window) => self.window(window, ctx),
            LogicalPlan::Aggregate(aggregate) => self.aggregate(aggregate, ctx),
            LogicalPlan::Sort(sort) => self.sort(sort, ctx),
            LogicalPlan::Limit(limit) => self.limit(limit, ctx),
            LogicalPlan::Join(join) => self.join(join, ctx),
            LogicalPlan::Union(union) => {
                let inputs = union
                    .inputs
                    .iter()
                    .map(|input| self.lower(input, ctx))
                    .collect::<Result<Vec<_>>>()?;
                let rows = inputs.iter().map(|input| input.rows).sum();
                Ok(node(OperatorSpec::Union, inputs, arrow(&union.schema), rows))
            }
            LogicalPlan::SubqueryAlias(alias) => self.lower(&alias.input, ctx),
            LogicalPlan::Unnest(unnest) => self.unnest(unnest, ctx),
            LogicalPlan::Subquery(_) => Err(SqlError::NotImplemented(
                "a correlated subquery the optimizer could not turn into a join".into(),
            )),
            LogicalPlan::RecursiveQuery(_) => {
                Err(SqlError::NotImplemented("recursive queries have no operator".into()))
            }
            LogicalPlan::Distinct(_) => Err(SqlError::Internal(
                "a DISTINCT reached the physical planner: the optimizer makes it an aggregation"
                    .into(),
            )),
            other => {
                let name = match other {
                    LogicalPlan::Explain(_) => "Explain",
                    LogicalPlan::Analyze(_) => "Analyze",
                    LogicalPlan::Statement(_) => "Statement",
                    LogicalPlan::Show(_) => "Show",
                    LogicalPlan::Extension(_) => "Extension",
                    LogicalPlan::Repartition(_) => "Repartition",
                    LogicalPlan::AsOfJoin(_) => "AsOfJoin",
                    LogicalPlan::MaterializedCte(_) => "MaterializedCte",
                    _ => "node",
                };
                Err(SqlError::NotImplemented(format!(
                    "{name} has no operator: the statement runs it, not a plan of operators"
                )))
            }
        }
    }

    /// A scan reads the columns of the plan and those its filters name, applies the filters and its limit, and
    /// gives the columns of the plan.
    fn scan(&self, scan: &TableScan, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let table = scan.source.schema();
        let wanted: Vec<usize> =
            scan.projection.clone().unwrap_or_else(|| (0..table.fields().len()).collect());
        let mut read = wanted.clone();
        for filter in &scan.filters {
            for column in filter.column_refs() {
                let index = table.index_of(&column.name)?;
                if !read.contains(&index) {
                    read.push(index);
                }
            }
        }
        let schema = Rc::new(table.project(&read)?);
        let df = DFSchema::try_from_qualified_schema(scan.table_name.clone(), &schema)?;
        let filters = scan
            .filters
            .iter()
            .map(|filter| self.expr(filter, &df, ctx))
            .collect::<Result<Vec<_>>>()?;
        let ranges = (self.ranges)(&scan.table_name);
        let rows: u64 = ranges.iter().map(|range| range.rows).sum();
        // The filters pushed to the scan select as the original's filter above its scan does.
        let rows = if filters.is_empty() { rows } else { selected(rows) };
        let spec = ScanSpec {
            table: scan.table_name.clone(),
            projection: Some(read),
            schema: Rc::clone(&schema),
            filters,
            fetch: scan.fetch,
            ranges,
        };
        let mut plan = node(OperatorSpec::Scan(spec), Vec::new(), schema, rows);
        if plan.schema.fields().len() != wanted.len() {
            let names: Vec<String> =
                scan.projected_schema.fields().iter().map(|field| field.name().clone()).collect();
            let columns: Vec<usize> = (0..wanted.len()).collect();
            plan = pick(plan, &columns, &names);
        }
        if let Some(fetch) = scan.fetch {
            let (schema, rows) = (Rc::clone(&plan.schema), plan.rows.min(fetch as u64));
            plan =
                node(OperatorSpec::Limit { skip: 0, fetch: Some(fetch) }, vec![plan], schema, rows);
        }
        Ok(plan)
    }

    fn values(&self, values: &Values, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let schema = arrow(&values.schema);
        let empty = DFSchema::empty();
        let one = RecordBatch::try_new_with_options(
            Rc::new(Schema::empty()),
            Vec::new(),
            &RecordBatchOptions::new().with_row_count(Some(1)),
        )?;
        let columns = schema
            .fields()
            .iter()
            .enumerate()
            .map(|(column, field)| {
                let scalars = values
                    .values
                    .iter()
                    .map(|row| {
                        let value = self.expr(&row[column], &empty, ctx)?.evaluate(&one)?;
                        ScalarValue::try_from_array(value.into_array(1)?.as_ref(), 0)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let array = ScalarValue::iter_to_array(scalars)?;
                let array: ArrayRef = if array.data_type() == field.data_type() {
                    array
                } else {
                    cast(array.as_ref(), field.data_type())?
                };
                Ok(array)
            })
            .collect::<Result<Vec<_>>>()?;
        let rows = values.values.len();
        let batch = RecordBatch::try_new_with_options(
            Rc::clone(&schema),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?;
        Ok(node(
            OperatorSpec::Values { schema: Rc::clone(&schema), batches: vec![batch] },
            Vec::new(),
            schema,
            rows as u64,
        ))
    }

    fn empty(empty: &EmptyRelation) -> Result<PhysicalPlan> {
        let schema = arrow(&empty.schema);
        let batches: Vec<Batch> = if empty.produce_one_row {
            let columns = schema
                .fields()
                .iter()
                .map(|field| teseladb_columns::array::new_null_array(field.data_type(), 1))
                .collect();
            vec![RecordBatch::try_new_with_options(
                Rc::clone(&schema),
                columns,
                &RecordBatchOptions::new().with_row_count(Some(1)),
            )?]
        } else {
            Vec::new()
        };
        let rows = batches.len() as u64;
        Ok(node(
            OperatorSpec::Values { schema: Rc::clone(&schema), batches },
            Vec::new(),
            schema,
            rows,
        ))
    }

    fn projection(
        &self,
        projection: &Projection,
        ctx: &PhysicalPlanningContext,
    ) -> Result<PhysicalPlan> {
        let input = self.lower(&projection.input, ctx)?;
        let in_df = projection.input.schema();
        let exprs = projection
            .expr
            .iter()
            .zip(projection.schema.fields())
            .map(|(expr, field)| Ok((self.expr(expr, in_df, ctx)?, field.name().clone())))
            .collect::<Result<Vec<_>>>()?;
        let schema = Rc::new(Schema::new(expr_fields(&exprs, &input.schema)?));
        let rows = input.rows;
        Ok(node(OperatorSpec::Projection { exprs }, vec![input], schema, rows))
    }

    fn filter(&self, filter: &Filter, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let input = self.lower(&filter.input, ctx)?;
        let predicate = self.expr(&filter.predicate, filter.input.schema(), ctx)?;
        let (schema, rows) = (Rc::clone(&input.schema), selected(input.rows));
        Ok(node(OperatorSpec::Filter { predicate }, vec![input], schema, rows))
    }

    /// The window functions over their input sorted by the keys of their partitions and their order, as the original
    /// sorts it before its window operator.
    fn window(&self, window: &Window, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let mut input = self.lower(&window.input, ctx)?;
        let in_df = window.input.schema();
        let Some(first) = window.window_expr.first() else {
            return Err(SqlError::Internal("a window node without functions".into()));
        };
        let params = |expr: &Expr| -> Result<WindowFunction> {
            match expr.clone().unalias_nested().data {
                Expr::WindowFunction(function) => Ok(*function),
                other => Err(SqlError::Plan(format!("not a window function: {other}"))),
            }
        };
        let first = params(first)?;
        let keys = generate_sort_key(&first.params.partition_by, &first.params.order_by)?;
        let sort: Vec<_> = keys.into_iter().map(|(sort, _)| sort).collect();
        let partition_by = first
            .params
            .partition_by
            .iter()
            .map(|expr| self.expr(expr, in_df, ctx))
            .collect::<Result<Vec<_>>>()?;
        let order_by = create_physical_sort_exprs(&first.params.order_by, in_df, &self.props, ctx)?;
        let exprs = window
            .window_expr
            .iter()
            .map(|expr| self.window_expr(expr, in_df, ctx))
            .collect::<Result<Vec<_>>>()?;
        if !sort.is_empty() {
            let exprs = create_physical_sort_exprs(&sort, in_df, &self.props, ctx)?;
            let (schema, rows) = (Rc::clone(&input.schema), input.rows);
            input = node(OperatorSpec::Sort { exprs, fetch: None }, vec![input], schema, rows);
        }
        let mut fields: Vec<FieldRef> = input.schema.fields().iter().cloned().collect();
        for (expr, field) in exprs.iter().zip(window.schema.fields().iter().skip(fields.len())) {
            let made = expr.field()?;
            fields.push(Rc::new(Field::new(
                field.name(),
                made.data_type().clone(),
                made.is_nullable(),
            )));
        }
        let rows = input.rows;
        let spec = WindowSpec { exprs, partition_by, order_by };
        Ok(node(OperatorSpec::Window(spec), vec![input], Rc::new(Schema::new(fields)), rows))
    }

    fn window_expr(
        &self,
        expr: &Expr,
        schema: &DFSchema,
        ctx: &PhysicalPlanningContext,
    ) -> Result<Rc<dyn crate::physical_expr::window::WindowExpr>> {
        let (name, expr) = match expr {
            Expr::Alias(alias) => {
                (alias.name.clone(), alias.expr.as_ref().clone().unalias_nested().data)
            }
            other => (other.schema_name().to_string(), other.clone()),
        };
        let Expr::WindowFunction(function) = &expr else {
            return Err(SqlError::Plan(format!("not a window function: {expr}")));
        };
        let params = &function.params;
        if !is_window_frame_bound_valid(&params.window_frame) {
            return Err(SqlError::Plan(format!(
                "Invalid window frame: start bound ({}) cannot be larger than end bound ({})",
                params.window_frame.start_bound, params.window_frame.end_bound
            )));
        }
        let args = params
            .args
            .iter()
            .map(|arg| self.expr(arg, schema, ctx))
            .collect::<Result<Vec<_>>>()?;
        let partition_by = params
            .partition_by
            .iter()
            .map(|expr| self.expr(expr, schema, ctx))
            .collect::<Result<Vec<_>>>()?;
        let order_by = create_physical_sort_exprs(&params.order_by, schema, &self.props, ctx)?;
        let filter =
            params.filter.as_ref().map(|filter| self.expr(filter, schema, ctx)).transpose()?;
        let ignore_nulls = params.null_treatment.unwrap_or(NullTreatment::RespectNulls)
            == NullTreatment::IgnoreNulls;
        create_window_expr(
            &function.fun,
            name,
            &args,
            &partition_by,
            &order_by,
            Rc::new(params.window_frame.clone()),
            arrow(schema),
            ignore_nulls,
            params.distinct,
            filter,
        )
    }

    fn aggregate(
        &self,
        aggregate: &Aggregate,
        ctx: &PhysicalPlanningContext,
    ) -> Result<PhysicalPlan> {
        let input = self.lower(&aggregate.input, ctx)?;
        let in_df = aggregate.input.schema();
        let out = &aggregate.schema;
        let (keys, grouping_sets) = match aggregate.group_expr.as_slice() {
            [Expr::GroupingSet(set)] => {
                let distinct = set.distinct_expr();
                let sets: Vec<Vec<bool>> = match set {
                    GroupingSet::Rollup(exprs) => (0..=exprs.len())
                        .rev()
                        .map(|kept| (0..exprs.len()).map(|key| key >= kept).collect())
                        .collect(),
                    GroupingSet::Cube(exprs) => {
                        let n = exprs.len();
                        (0..1usize << n)
                            .map(|mask| {
                                (0..n).map(|key| mask & (1 << (n - 1 - key)) != 0).collect()
                            })
                            .collect()
                    }
                    GroupingSet::GroupingSets(sets) => sets
                        .iter()
                        .map(|set| distinct.iter().map(|key| !set.contains(key)).collect())
                        .collect(),
                };
                (distinct.into_iter().cloned().collect::<Vec<_>>(), Some(sets))
            }
            exprs => (exprs.to_vec(), None),
        };
        let mut group_by = keys
            .iter()
            .zip(out.fields())
            .map(|(expr, field)| Ok((self.expr(expr, in_df, ctx)?, field.name().clone())))
            .collect::<Result<Vec<_>>>()?;
        let mut input = input;
        if let Some(sets) = grouping_sets {
            // The rows go out once per set with its keys and its number, and the aggregation groups by those.
            let width = input.schema.fields().len();
            let id = out.field(group_by.len());
            let op = OperatorSpec::Expand {
                keys: group_by.clone(),
                sets,
                id_type: id.data_type().clone(),
                id_name: id.name().clone(),
            };
            let mut fields: Vec<FieldRef> = input.schema.fields().iter().cloned().collect();
            for field in expr_fields(&group_by, &input.schema)? {
                fields.push(Rc::new(Field::new(field.name(), field.data_type().clone(), true)));
            }
            fields.push(Rc::new(Field::new(id.name(), id.data_type().clone(), false)));
            let rows = input.rows;
            input = node(op, vec![input], Rc::new(Schema::new(fields)), rows);
            group_by = (0..=group_by.len())
                .map(|key| {
                    let name = input.schema.field(width + key).name().clone();
                    let expr: Rc<dyn PhysicalExpr> = Rc::new(Column::new(&name, width + key));
                    (expr, name)
                })
                .collect();
        }
        let mut aggregates = Vec::with_capacity(aggregate.aggr_expr.len());
        let mut filters = Vec::with_capacity(aggregate.aggr_expr.len());
        for expr in &aggregate.aggr_expr {
            let lowered =
                LoweredAggregateBuilder::new(expr, in_df, &input.schema, &self.props, ctx)
                    .build()?;
            aggregates.push(lowered.aggregate);
            filters.push(lowered.filter);
        }
        let mut fields = expr_fields(&group_by, &input.schema)?;
        fields.extend(aggregates.iter().map(|aggregate| aggregate.field()));
        let rows = if group_by.is_empty() { 1 } else { input.rows };
        let spec = AggregateSpec {
            mode: AggregateMode::Single,
            group_by,
            aggregates,
            filters,
            input_schema: Rc::clone(&input.schema),
            limit: None,
        };
        Ok(node(OperatorSpec::Aggregate(spec), vec![input], Rc::new(Schema::new(fields)), rows))
    }

    fn sort(&self, sort: &Sort, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let mut input = self.lower(&sort.input, ctx)?;
        let exprs = create_physical_sort_exprs(&sort.expr, sort.input.schema(), &self.props, ctx)?;
        if exprs.is_empty() {
            return Err(SqlError::Internal("a sort without keys".into()));
        }
        if let Some(fetch) = sort.fetch {
            topk_aggregation(&mut input, &exprs, fetch);
        }
        let schema = Rc::clone(&input.schema);
        let rows = sort.fetch.map_or(input.rows, |fetch| input.rows.min(fetch as u64));
        Ok(node(OperatorSpec::Sort { exprs, fetch: sort.fetch }, vec![input], schema, rows))
    }

    fn limit(&self, limit: &Limit, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        // The original's words, with the expression the clause has.
        let SkipType::Literal(skip) = limit.get_skip_type()? else {
            let skip = limit.skip.as_deref().map(ToString::to_string).unwrap_or_default();
            return Err(SqlError::NotImplemented(format!("Unsupported OFFSET expression: {skip}")));
        };
        let FetchType::Literal(fetch) = limit.get_fetch_type()? else {
            let fetch = limit.fetch.as_deref().map(ToString::to_string).unwrap_or_default();
            return Err(SqlError::NotImplemented(format!("Unsupported LIMIT expression: {fetch}")));
        };
        let mut input = self.lower(&limit.input, ctx)?;
        if let Some(fetch) = fetch {
            // The rows the limit reads of its input: those it skips and those it gives.
            let wanted = skip.saturating_add(fetch);
            limited_distinct(&mut input, wanted);
            limit_past_windows(&mut input, wanted);
        }
        let schema = Rc::clone(&input.schema);
        let rows = fetch.map_or(input.rows, |fetch| input.rows.min(fetch as u64));
        Ok(node(OperatorSpec::Limit { skip, fetch }, vec![input], schema, rows))
    }

    /// A side of a join whose keys `keys` become columns.
    fn side(
        &self,
        plan: PhysicalPlan,
        schema: &DFSchema,
        keys: &[Expr],
        prefix: &str,
        ctx: &PhysicalPlanningContext,
    ) -> Result<Side> {
        let width = schema.fields().len();
        let exprs =
            keys.iter().map(|key| self.expr(key, schema, ctx)).collect::<Result<Vec<_>>>()?;
        let columns: Vec<Option<usize>> =
            exprs.iter().map(|expr| expr.downcast_ref::<Column>().map(Column::index)).collect();
        if columns.iter().all(Option::is_some) {
            let keys = columns.into_iter().flatten().collect();
            return Ok(Side { plan, schema: schema.clone(), keys, width });
        }
        // The keys that are expressions go after the columns of the side, as the original's projection under the
        // join puts them.
        let mut projected: Vec<(Rc<dyn PhysicalExpr>, String)> = (0..width)
            .map(|index| {
                let name = plan.schema.field(index).name().clone();
                let expr: Rc<dyn PhysicalExpr> = Rc::new(Column::new(&name, index));
                (expr, name)
            })
            .collect();
        let mut key_columns = Vec::with_capacity(exprs.len());
        for (position, (expr, column)) in exprs.into_iter().zip(columns).enumerate() {
            match column {
                Some(column) => key_columns.push(column),
                None => {
                    key_columns.push(projected.len());
                    projected.push((expr, format!("{prefix}{position}")));
                }
            }
        }
        let fields = expr_fields(&projected, &plan.schema)?;
        let mut qualified: Vec<(Option<TableReference>, FieldRef)> = schema
            .iter()
            .map(|(qualifier, field)| (qualifier.cloned(), Rc::clone(field)))
            .collect();
        qualified.extend(fields[width..].iter().map(|field| (None, Rc::clone(field))));
        let side_schema = DFSchema::new_with_metadata(qualified, schema.metadata().clone())?;
        let rows = plan.rows;
        let plan = node(
            OperatorSpec::Projection { exprs: projected },
            vec![plan],
            Rc::new(Schema::new(fields)),
            rows,
        );
        Ok(Side { plan, schema: side_schema, keys: key_columns, width })
    }

    fn join(&self, join: &Join, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let (kind, swap) = join_kind(join.join_type)?;
        let left = self.lower(&join.left, ctx)?;
        let right = self.lower(&join.right, ctx)?;
        let (left_keys, right_keys): (Vec<Expr>, Vec<Expr>) = join.on.iter().cloned().unzip();
        let left = self.side(left, join.left.schema(), &left_keys, "__left_key_", ctx)?;
        let right = self.side(right, join.right.schema(), &right_keys, "__right_key_", ctx)?;
        let (left, right) = if swap { (right, left) } else { (left, right) };
        let joined = left.schema.join(&right.schema)?;
        let filter =
            join.filter.as_ref().map(|filter| self.expr(filter, &joined, ctx)).transpose()?;
        let names: Vec<String> =
            join.schema.fields().iter().map(|field| field.name().clone()).collect();
        let (left_width, right_width) = (left.width, right.width);
        let left_all = left.plan.schema.fields().len();
        // A semi or anti join gives at most its left rows, which the original estimates it gives when it knows no
        // more of its keys.
        let rows = if matches!(kind, JoinType::Semi | JoinType::Anti) {
            left.plan.rows
        } else if left.keys.is_empty() {
            left.plan.rows.saturating_mul(right.plan.rows.max(1))
        } else {
            left.plan.rows.max(right.plan.rows)
        };
        // A full join without equality is the left join of its sides and the right rows that match no left row,
        // each a nested loop spread over the partitions of its first side with the other broadcast, so it is not
        // held on one partition. Each side is read twice, so a side with a volatile expression keeps the hash join
        // with no key on one partition, where it is read once.
        if kind == JoinType::Full
            && left.keys.is_empty()
            && !has_volatile(&join.left)?
            && !has_volatile(&join.right)?
        {
            let swapped = join
                .filter
                .as_ref()
                .map(|filter| self.expr(filter, &right.schema.join(&left.schema)?, ctx))
                .transpose()?;
            return full_without_equality(left.plan, right.plan, filter, swapped, rows);
        }
        // A semi or anti join without equality decides each left row with the whole right side: the nested loop,
        // spread over the left side's partitions with the right side broadcast.
        let nested = left.keys.is_empty()
            && matches!(
                kind,
                JoinType::Inner
                    | JoinType::Left
                    | JoinType::Right
                    | JoinType::Semi
                    | JoinType::Anti
            );
        // The columns the logical join gives, by their place in the output of the operator.
        let mut columns: Vec<usize> = (0..left_width).collect();
        if !matches!(kind, JoinType::Semi | JoinType::Anti) {
            columns.extend(left_all..left_all + right_width);
        }
        let plan = if nested {
            let (kind, flipped) = match (kind, filter.is_none()) {
                (JoinType::Inner, true) => (JoinType::Cross, false),
                (JoinType::Right, _) => (JoinType::Left, true),
                (kind, _) => (kind, false),
            };
            if flipped {
                // A right join without an equality is the left join of its sides swapped.
                let filter = join
                    .filter
                    .as_ref()
                    .map(|filter| self.expr(filter, &right.schema.join(&left.schema)?, ctx))
                    .transpose()?;
                let schema = nested_schema(&right.plan.schema, &left.plan.schema);
                let right_all = right.plan.schema.fields().len();
                columns = (right_all..right_all + left_width).chain(0..right_width).collect();
                node(
                    OperatorSpec::NestedLoopJoin { kind, filter },
                    vec![right.plan, left.plan],
                    schema,
                    rows,
                )
            } else {
                let schema = if matches!(kind, JoinType::Semi | JoinType::Anti) {
                    Rc::clone(&left.plan.schema)
                } else {
                    nested_schema(&left.plan.schema, &right.plan.schema)
                };
                node(
                    OperatorSpec::NestedLoopJoin { kind, filter },
                    vec![left.plan, right.plan],
                    schema,
                    rows,
                )
            }
        } else {
            let schema = join_schema(kind, &left.plan.schema, &right.plan.schema);
            let build = choose_build_side(kind, left.plan.rows, right.plan.rows, join.null_aware);
            let build_plan = match build {
                BuildSide::Left => &left.plan,
                BuildSide::Right => &right.plan,
            };
            let broadcast = broadcasts_build(
                kind,
                build,
                (build_plan.rows, build_plan.rows.saturating_mul(row_bytes(&build_plan.schema))),
                join.null_aware,
            );
            let spec = HashJoinSpec {
                kind,
                left_keys: left.keys,
                right_keys: right.keys,
                filter,
                null_equal: join.null_equality == NullEquality::NullEqualsNull,
                null_aware: join.null_aware,
                build,
                broadcast,
                bounds: None,
            };
            node(OperatorSpec::HashJoin(spec), vec![left.plan, right.plan], schema, rows)
        };
        if columns.len() == plan.schema.fields().len()
            && columns.iter().enumerate().all(|(i, &c)| i == c)
        {
            return Ok(plan);
        }
        Ok(pick(plan, &columns, &names))
    }

    fn unnest(&self, unnest: &Unnest, ctx: &PhysicalPlanningContext) -> Result<PhysicalPlan> {
        let input = self.lower(&unnest.input, ctx)?;
        let schema = arrow(&unnest.schema);
        let spec = UnnestSpec {
            lists: unnest
                .list_type_columns
                .iter()
                .map(|(index, list)| (*index, list.depth))
                .collect(),
            structs: unnest.struct_type_columns.clone(),
            preserve_nulls: unnest.options.null_handling != NullHandling::Drop,
            expand_empty: unnest.options.null_handling == NullHandling::PreserveAndExpandEmpty,
            schema: Rc::clone(&schema),
        };
        let rows = input.rows;
        Ok(node(OperatorSpec::Unnest(spec), vec![input], schema, rows))
    }
}
