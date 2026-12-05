//! The walk of the logical plan: each node becomes its operator, with its expressions made physical against the
//! schema of its input, as the original's `map_logical_node_to_physical` does.

mod join;
mod limits;
mod orderings;
mod vector_search;

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, RecordBatch};
use teseladb_columns::compute::cast;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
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
    Operator, Projection, SkipType, Sort, Subquery, TableScan, Unnest, Values, Window, WindowFrame,
    WindowFrameBound, WindowFrameUnits,
};

use teseladb_sqlplan::expr::logical_plan::vector_search::VectorSearch;

use super::instantiate::TOP_K_MAX_ROWS;
use super::{
    AggregateLimit, AggregateSpec, HashJoinSpec, OperatorSpec, PhysicalPlan, ScanSpec, UnnestSpec,
    WindowSpec,
};
use crate::aggregate::AggregateMode;
use crate::error::Invariant;
use crate::join::{BuildSide, JoinType, broadcasts_build, choose_build_side};
use crate::operator::Batch;
use crate::physical_expr::aggregate::LoweredAggregateBuilder;
use crate::physical_expr::expressions::{BinaryExpr, Column, Literal, NotExpr};
use crate::physical_expr::window::{
    PlainAggregateWindowExpr, SlidingAggregateWindowExpr, StandardWindowExpr, WindowExpr,
};
use crate::physical_expr::{
    PhysicalExpr, PhysicalSortExpr, create_physical_expr, create_physical_sort_exprs,
};
use crate::stage::RangeInfo;
use crate::window::create_window_expr;

use limits::{limit_past_windows, limited_distinct, topk_aggregation};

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

/// The column that tells the rows opening the groups of the empty grouping sets from the input's rows.
const EMPTY_SET_ROW: &str = "__empty_set_row";

/// The expanded rows of an aggregation by grouping sets (`expanded`, the set's number last) with, after them, one
/// row per empty set in `numbers`: nulls and that set's number. The empty set's group then exists without input rows,
/// as SQL wants it (one row, with the aggregates of no rows); a last column, true on those rows, keeps them out of
/// the aggregates. The input is read once.
fn with_empty_set_rows(expanded: PhysicalPlan, numbers: &[u64]) -> Result<PhysicalPlan> {
    let id = expanded.schema.fields().len() - 1;
    let mut fields: Vec<FieldRef> = expanded
        .schema
        .fields()
        .iter()
        .map(|field| Rc::new(Field::new(field.name(), field.data_type().clone(), true)))
        .collect();
    fields.push(Rc::new(Field::new(EMPTY_SET_ROW, DataType::Boolean, false)));
    let schema = Rc::new(Schema::new(fields));
    let mut exprs: Vec<(Rc<dyn PhysicalExpr>, String)> = expanded
        .schema
        .fields()
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let column: Rc<dyn PhysicalExpr> = Rc::new(Column::new(field.name(), index));
            (column, field.name().clone())
        })
        .collect();
    exprs
        .push((Rc::new(Literal::new(ScalarValue::Boolean(Some(false)))), EMPTY_SET_ROW.to_owned()));
    let rows = expanded.rows;
    let input = node(OperatorSpec::Projection { exprs }, vec![expanded], Rc::clone(&schema), rows);
    let count = numbers.len();
    let columns = schema
        .fields()
        .iter()
        .enumerate()
        .map(|(index, field)| {
            if index == id {
                let ids = numbers
                    .iter()
                    .map(|&number| ScalarValue::UInt64(Some(number)).cast_to(field.data_type()))
                    .collect::<Result<Vec<_>>>()?;
                ScalarValue::iter_to_array(ids)
            } else if index == id + 1 {
                ScalarValue::Boolean(Some(true)).to_array_of_size(count)
            } else {
                Ok(teseladb_columns::array::new_null_array(field.data_type(), count))
            }
        })
        .collect::<Result<Vec<ArrayRef>>>()?;
    let batch = RecordBatch::try_new_with_options(
        Rc::clone(&schema),
        columns,
        &RecordBatchOptions::new().with_row_count(Some(count)),
    )?;
    let opening = node(
        OperatorSpec::Values { schema: Rc::clone(&schema), batches: vec![batch] },
        Vec::new(),
        Rc::clone(&schema),
        count as u64,
    );
    Ok(node(OperatorSpec::Union, vec![input, opening], schema, rows.saturating_add(count as u64)))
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
///
/// The SQL planner already refuses a frame that starts at `UNBOUNDED FOLLOWING` and one that starts `PRECEDING` and
/// ends at `UNBOUNDED PRECEDING` (`WindowFrame::try_from`), so the end of two `PRECEDING` bounds and the start of two
/// `FOLLOWING` bounds are never unbounded here.
fn is_window_frame_bound_valid(window_frame: &WindowFrame) -> bool {
    match (&window_frame.start_bound, &window_frame.end_bound) {
        (WindowFrameBound::Following(_), WindowFrameBound::Preceding(_))
        | (WindowFrameBound::Following(_), WindowFrameBound::CurrentRow)
        | (WindowFrameBound::CurrentRow, WindowFrameBound::Preceding(_)) => false,
        (WindowFrameBound::Preceding(lhs), WindowFrameBound::Preceding(rhs)) => {
            lhs.is_null() || lhs >= rhs
        }
        (WindowFrameBound::Following(lhs), WindowFrameBound::Following(rhs)) => {
            rhs.is_null() || lhs <= rhs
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
            // A subquery the optimizer left correlated has no operator. Its input is planned first, as the
            // original plans the inputs of a node before the node, so an expression of it that has no physical
            // form (an outer reference) is the error, and the same error as the original's.
            LogicalPlan::Subquery(subquery) => {
                self.lower(&subquery.subquery, ctx)?;
                Err(SqlError::NotImplemented(
                    "Physical plan does not support undecorrelated Subquery".into(),
                ))
            }
            LogicalPlan::Extension(extension)
                if extension.node.as_any().downcast_ref::<VectorSearch>().is_some() =>
            {
                let search = extension.node.as_any().downcast_ref::<VectorSearch>();
                self.vector_search(search.invariant("a vector search")?, ctx)
            }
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
            vector: None,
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
        let order_by = create_physical_sort_exprs(&params.order_by, schema, &self.props, ctx)?;
        let filter =
            params.filter.as_ref().map(|filter| self.expr(filter, schema, ctx)).transpose()?;
        let ignore_nulls = params.null_treatment.unwrap_or(NullTreatment::RespectNulls)
            == NullTreatment::IgnoreNulls;
        create_window_expr(
            &function.fun,
            name,
            &args,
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
        let plain_grouping = grouping_sets.is_none();
        let mut group_by = keys
            .iter()
            .zip(out.fields())
            .map(|(expr, field)| Ok((self.expr(expr, in_df, ctx)?, field.name().clone())))
            .collect::<Result<Vec<_>>>()?;
        let mut input = input;
        let mut marker = None;
        if let Some(sets) = grouping_sets {
            // The numbers of the empty sets, whose group exists even without input rows.
            let empty_sets: Vec<u64> = sets
                .iter()
                .zip(crate::expand::set_numbers(&sets)?)
                .filter(|(set, _)| set.iter().all(|&left_out| left_out))
                .map(|(_, number)| number)
                .collect();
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
            if !empty_sets.is_empty() {
                input = with_empty_set_rows(input, &empty_sets)?;
                marker = Some(input.schema.fields().len() - 1);
            }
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
        let keys: Vec<Rc<dyn PhysicalExpr>> =
            group_by.iter().map(|(expr, _)| Rc::clone(expr)).collect();
        orderings::refuse_conflicting_orders(
            &aggregates,
            plain_grouping.then_some(keys.as_slice()),
        )?;
        if let Some(marker) = marker {
            // The rows that only open the groups of the empty sets reach no aggregate.
            let real: Rc<dyn PhysicalExpr> =
                Rc::new(NotExpr::new(Rc::new(Column::new(EMPTY_SET_ROW, marker))));
            filters = filters
                .into_iter()
                .map(|filter| {
                    Some(match filter {
                        Some(filter) => {
                            Rc::new(BinaryExpr::new(filter, Operator::And, Rc::clone(&real)))
                                as Rc<dyn PhysicalExpr>
                        }
                        None => Rc::clone(&real),
                    })
                })
                .collect();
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
