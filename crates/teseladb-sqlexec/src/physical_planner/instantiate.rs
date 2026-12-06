//! A physical plan built into its operators, one tree each time the plan runs on a shard.

use std::rc::Rc;

use teseladb_sqlplan::common::{Result, SqlError};

use teseladb_columns::datatypes::SchemaRef;

use super::{AggregateLimit, AggregateSpec, OperatorSpec, PhysicalPlan, ScanSpec};
use crate::aggregate::{AggregateMode, DistinctLimit, HashAggregate, TopKAggregate};
use crate::driver::{Node, PlanStats};
use crate::error::Invariant;
use crate::expand::Expand;
use crate::filter::Filter;
use crate::hold::{HoldRows, rows_per_statement};
use crate::join::{HashJoin, NestedLoopJoin};
use crate::limit::Limit;
use crate::operator::Operator;
use crate::physical_expr::expressions::Column;
use crate::physical_expr::{PhysicalExpr, conjunction};
use crate::project::Projection;
use crate::sort::{ExternalSort, SortedMerge};
use crate::source::BatchSource;
use crate::subquery::ScalarSubqueries;
use crate::topk::TopK;
use crate::union::Union;
use crate::unnest::{Unnest, plan_levels};
use crate::window::WindowOperator;

/// The most rows a sort with a limit keeps in the heap of the top-k; past them it is the external sort with a limit,
/// which can spill.
pub const TOP_K_MAX_ROWS: usize = 1 << 16;

/// The operator of an aggregation a limit above it bounds, giving `schema`; `None` when it has no bound or the bound
/// does not apply to its half (a top-k bounds the whole aggregation and its partial half; its final half merges the
/// candidates whole).
fn limited_aggregate(
    spec: &AggregateSpec,
    schema: &SchemaRef,
) -> Result<Option<Box<dyn Operator>>> {
    let op: Box<dyn Operator> = match spec.limit {
        Some(AggregateLimit::Distinct(limit)) if spec.aggregates.is_empty() => {
            let keys = spec.group_by.iter().map(|(expr, _)| Rc::clone(expr)).collect();
            Box::new(DistinctLimit::try_new(keys, &spec.input_schema, Rc::clone(schema), limit)?)
        }
        Some(AggregateLimit::TopK { limit, options })
            if spec.mode != AggregateMode::Final && spec.aggregates.len() <= 1 =>
        {
            let [(key, _)] = spec.group_by.as_slice() else { return Ok(None) };
            let value = match spec.aggregates.first() {
                Some(aggregate) => {
                    let Some(argument) = aggregate.expressions().into_iter().next() else {
                        return Ok(None);
                    };
                    Some(argument)
                }
                None => None,
            };
            Box::new(TopKAggregate::try_new(
                Rc::clone(key),
                value,
                options,
                &spec.input_schema,
                Rc::clone(schema),
                limit,
            )?)
        }
        _ => return Ok(None),
    };
    Ok(Some(op))
}

/// Gives the operators that read the tables: the seam between the execution and the store of the node.
pub trait ScanFactory {
    /// The operator that gives the rows of `spec.table` with the columns `spec.projection`, in batches with
    /// `spec.schema`. It may skip rows that cannot satisfy `spec.filters`; the plan applies them anyway.
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>>;
}

/// The numbering of the operators of a plan whose steps are counted.
struct Counting {
    stats: Rc<PlanStats>,
    next: usize,
}

impl PhysicalPlan {
    /// The operators of the plan, with the readers of its tables from `scans`.
    pub fn instantiate(&self, scans: &mut dyn ScanFactory) -> Result<Node> {
        self.build(scans, &mut None)
    }

    /// [`PhysicalPlan::instantiate`], with what each operator does counted in the [`PlanStats`] it gives
    /// (`EXPLAIN ANALYZE`), by the number of the operator in [`PhysicalPlan::operators`].
    pub fn instantiate_counted(
        &self,
        scans: &mut dyn ScanFactory,
    ) -> Result<(Node, Rc<PlanStats>)> {
        let stats = Rc::new(PlanStats::default());
        let mut counting = Some(Counting { stats: Rc::clone(&stats), next: 0 });
        let root = self.build(scans, &mut counting)?;
        Ok((root, stats))
    }

    /// The operators of the plan, each after the operators of its inputs, in their order: the numbering of
    /// [`PhysicalPlan::instantiate_counted`].
    pub fn operators(&self) -> Vec<&OperatorSpec> {
        let mut out = Vec::new();
        self.push_operators(&mut out);
        out
    }

    fn push_operators<'a>(&'a self, out: &mut Vec<&'a OperatorSpec>) {
        for input in &self.inputs {
            input.push_operators(out);
        }
        out.push(&self.op);
    }

    fn build(&self, scans: &mut dyn ScanFactory, counting: &mut Option<Counting>) -> Result<Node> {
        let node = self.build_one(scans, counting)?;
        Ok(match counting {
            Some(counting) => {
                let number = counting.next;
                counting.next += 1;
                node.counted(&counting.stats, number)
            }
            None => node,
        })
    }

    fn build_one(
        &self,
        scans: &mut dyn ScanFactory,
        counting: &mut Option<Counting>,
    ) -> Result<Node> {
        let children = self
            .inputs
            .iter()
            .map(|input| input.build(scans, counting))
            .collect::<Result<Vec<_>>>()?;
        self.instantiate_over(children, scans)
    }

    /// The operator of the plan over `children`, the operators already built of its inputs (whose schemas are those
    /// of [`PhysicalPlan::inputs`]); a scan's reader from `scans`.
    ///
    /// # Errors
    ///
    /// What building the operator fails with.
    pub fn instantiate_over(
        &self,
        mut children: Vec<Node>,
        scans: &mut dyn ScanFactory,
    ) -> Result<Node> {
        let input = |index: usize| -> Result<&PhysicalPlan> {
            self.inputs.get(index).ok_or_else(|| {
                SqlError::Internal(format!("{} lacks its input {index}", self.op.name()))
            })
        };
        // An expression that calls a function with a limit of rows a statement gets its rows whole, or none
        // (026 FR-056).
        let held = match &self.op {
            OperatorSpec::Filter { predicate } => rows_per_statement([predicate])?,
            OperatorSpec::Projection { exprs } => rows_per_statement(exprs.iter().map(|(e, _)| e))?,
            _ => None,
        };
        if let Some(limit) = held
            && children.len() == 1
        {
            let child = children.remove(0);
            let schema = child.op().schema();
            children.push(Node::new(Box::new(HoldRows::new(schema, limit)), vec![child]));
        }
        let op: Box<dyn Operator> = match &self.op {
            OperatorSpec::Scan(spec) => {
                let reader = Node::leaf(scans.scan(spec)?);
                if spec.filters.is_empty() {
                    return Ok(reader);
                }
                let predicate = conjunction(spec.filters.iter().cloned());
                let filter = Filter::new(predicate, Rc::clone(&spec.schema));
                return Ok(Node::new(Box::new(filter), vec![reader]));
            }
            OperatorSpec::Values { schema, batches } => {
                Box::new(BatchSource::new(Rc::clone(schema), batches.clone()))
            }
            OperatorSpec::Filter { predicate } => {
                Box::new(Filter::new(Rc::clone(predicate), Rc::clone(&input(0)?.schema)))
            }
            OperatorSpec::Projection { exprs } => {
                // A projection that only names columns asks its input for those alone: a join then gathers no
                // other, and the projection names them as they come. The keys of a join are often read by nothing
                // after it: gathered all the same, they were two of the three columns of the rows a join of ten
                // million gave (025 campaign, profiled pass `e5-all`).
                let columns: Option<Vec<usize>> = exprs
                    .iter()
                    .map(|(expr, _)| expr.downcast_ref::<Column>().map(Column::index))
                    .collect();
                let given = match (columns, children.first_mut()) {
                    (Some(columns), Some(child)) => {
                        child.give_only(&columns).then(|| child.op().schema())
                    }
                    _ => None,
                };
                match given {
                    Some(schema) => {
                        let named = exprs
                            .iter()
                            .enumerate()
                            .map(|(at, (_, name))| {
                                let column: Rc<dyn PhysicalExpr> =
                                    Rc::new(Column::new(schema.field(at).name(), at));
                                (column, name.clone())
                            })
                            .collect();
                        Box::new(Projection::try_new(named, &schema)?)
                    }
                    None => Box::new(Projection::try_new(exprs.clone(), &input(0)?.schema)?),
                }
            }
            OperatorSpec::Expand { keys, sets, id_type, id_name } => Box::new(Expand::try_new(
                keys.clone(),
                sets.clone(),
                id_type.clone(),
                id_name,
                &input(0)?.schema,
            )?),
            OperatorSpec::Aggregate(spec) => match limited_aggregate(spec, &self.schema)? {
                Some(op) => op,
                None => Box::new(
                    HashAggregate::try_new(
                        spec.mode,
                        spec.group_by.clone(),
                        spec.aggregates.clone(),
                        Rc::clone(&spec.input_schema),
                    )?
                    .with_filters(spec.filters.clone()),
                ),
            },
            OperatorSpec::Sort { exprs, fetch } => {
                let schema = Rc::clone(&input(0)?.schema);
                match fetch {
                    Some(fetch) if *fetch <= TOP_K_MAX_ROWS => {
                        Box::new(TopK::try_new(exprs.clone(), schema, *fetch)?)
                    }
                    _ => Box::new(ExternalSort::try_new(exprs.clone(), schema)?.with_fetch(*fetch)),
                }
            }
            OperatorSpec::SortedMerge { exprs, fetch } => Box::new(SortedMerge::try_new(
                exprs.clone(),
                Rc::clone(&self.schema),
                self.inputs.len(),
                *fetch,
            )?),
            OperatorSpec::Limit { skip, fetch } => {
                Box::new(Limit::new(Rc::clone(&self.schema), *skip, *fetch))
            }
            OperatorSpec::HashJoin(spec) => {
                let (left, right) = (input(0)?, input(1)?);
                Box::new(
                    HashJoin::try_new(
                        spec.kind,
                        Rc::clone(&left.schema),
                        Rc::clone(&right.schema),
                        spec.left_keys.clone(),
                        spec.right_keys.clone(),
                        spec.build,
                    )?
                    .with_filter(spec.filter.clone())
                    .with_null_equal(spec.null_equal)
                    .with_null_aware(spec.null_aware)
                    .with_build_bounds(spec.bounds.clone())?,
                )
            }
            OperatorSpec::NestedLoopJoin { kind, filter } => Box::new(NestedLoopJoin::try_new(
                *kind,
                Rc::clone(&input(0)?.schema),
                Rc::clone(&input(1)?.schema),
                filter.clone(),
            )?),
            OperatorSpec::Union => Box::new(Union::new(Rc::clone(&self.schema), self.inputs.len())),
            OperatorSpec::ScalarSubqueries { results, types } => Box::new(ScalarSubqueries::new(
                Rc::clone(&self.schema),
                results.clone(),
                types.clone(),
            )),
            OperatorSpec::Window(spec) => Box::new(WindowOperator::try_new(
                spec.exprs.clone(),
                spec.partition_by.clone(),
                Rc::clone(&input(0)?.schema),
            )?),
            OperatorSpec::Unnest(spec) => {
                if spec.lists.iter().any(|&(_, depth)| depth != 1) {
                    let child =
                        children.into_iter().next().invariant("an UNNEST lacks its input")?;
                    return plan_levels(spec, &input(0)?.schema, child);
                }
                Box::new(Unnest::new(
                    spec.lists.iter().map(|&(column, _)| column).collect(),
                    spec.structs.clone(),
                    spec.preserve_nulls,
                    spec.expand_empty,
                    Rc::clone(&spec.schema),
                ))
            }
            OperatorSpec::Gather | OperatorSpec::Repartition | OperatorSpec::Deliver => {
                return Err(SqlError::Internal(format!(
                    "{} runs only in a stage of a cluster",
                    self.op.name()
                )));
            }
        };
        Ok(Node::new(op, children))
    }
}
