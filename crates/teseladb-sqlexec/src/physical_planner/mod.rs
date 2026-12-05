//! The physical planner (025 FR-027, FR-043): from the optimized logical plan to the operators of the node.
//!
//! The algorithm is the original's: the plan is walked from its leaves up, each node becomes its operator with its
//! expressions made physical against the schema of its input, the keys of a join that are expressions are computed
//! by a projection under it, and the uncorrelated scalar subqueries are planned apart and run before the plan that
//! reads them. The result is the node's: a tree of [`OperatorSpec`], each a description of an operator that can be
//! built as many times as the plan runs, on one shard ([`PhysicalPlan::instantiate`]) or cut into the stages of a
//! cluster ([`crate::stage::cut`]), which splits the aggregation into its partial and final halves, the order into
//! the sort of each fragment and the merge of the coordinator, and puts the exchanges at the frontiers.
//!
//! The tables are read by the caller: a scan is a [`ScanSpec`] that names the table, the columns it reads, the
//! filters every row it gives must satisfy and the ranges that hold it, and the caller's [`ScanFactory`] gives the
//! operator that reads those rows.

mod instantiate;
mod lower;
mod vector;

use std::fmt;
use std::rc::Rc;

use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_sqlplan::common::{Result, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::expr::physical_planning_context::ScalarSubqueryResults;

pub use instantiate::{ScanFactory, TOP_K_MAX_ROWS};
pub use lower::{Ranges, create_physical_plan};
pub use vector::{VectorScan, query_vector};

use crate::aggregate::AggregateMode;
use crate::join::{BuildSide, JoinType};
use crate::operator::Batch;
use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_expr::window::WindowExpr;
use crate::physical_expr::{PhysicalExpr, PhysicalSortExpr};
use crate::stage::RangeInfo;

/// A scan of a table: the caller gives the operator that reads it.
#[derive(Debug, Clone)]
pub struct ScanSpec {
    /// The table.
    pub table: TableReference,
    /// The columns of the table it reads, by their place in the table; all of them when `None`.
    pub projection: Option<Vec<usize>>,
    /// The schema of the batches the reader gives: the columns read, in that order.
    pub schema: SchemaRef,
    /// What every row it gives must satisfy, over [`ScanSpec::schema`]. The planner applies them over the reader's
    /// batches; a reader may use them to skip what cannot match.
    pub filters: Vec<Rc<dyn PhysicalExpr>>,
    /// The rows the statement needs at most, after the filters, if it has a limit: a hint, the planner limits too.
    pub fetch: Option<usize>,
    /// The ranges that hold the table.
    pub ranges: Vec<RangeInfo>,
    /// The search of a vector index each range is read by, when an order by a distance asks for it (026 FR-053).
    pub vector: Option<VectorScan>,
}

/// The aggregation of a plan, in one of its halves.
#[derive(Debug, Clone)]
pub struct AggregateSpec {
    /// The half it runs.
    pub mode: AggregateMode,
    /// The keys of the groups and their names.
    pub group_by: Vec<(Rc<dyn PhysicalExpr>, String)>,
    /// The aggregates.
    pub aggregates: Vec<Rc<AggregateFunctionExpr>>,
    /// The condition of each aggregate, its `FILTER (WHERE ...)`.
    pub filters: Vec<Option<Rc<dyn PhysicalExpr>>>,
    /// The schema of its input.
    pub input_schema: SchemaRef,
    /// What a limit above it lets it skip, as the original's `LimitedDistinctAggregation` and `TopKAggregation` let
    /// it.
    pub limit: Option<AggregateLimit>,
}

/// What a limit above an aggregation lets it skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateLimit {
    /// Groups without aggregates under a limit of this many rows, with no order: any that many groups answer, and
    /// the aggregation stops reading once it has them.
    Distinct(usize),
    /// The first `limit` groups of one key in the order `options` of their single `min` or `max`, or of their key
    /// when there is no aggregate: the aggregation keeps only that many groups.
    TopK {
        /// The groups it keeps.
        limit: usize,
        /// The order of the value.
        options: SortOptions,
    },
}

/// The hash join of a plan.
#[derive(Debug, Clone)]
pub struct HashJoinSpec {
    /// The kind.
    pub kind: JoinType,
    /// The columns of the keys on the left side.
    pub left_keys: Vec<usize>,
    /// The columns of the keys on the right side.
    pub right_keys: Vec<usize>,
    /// The condition a pair must also meet, over the left columns followed by the right ones.
    pub filter: Option<Rc<dyn PhysicalExpr>>,
    /// Whether a null key matches a null key, as set operations want.
    pub null_equal: bool,
    /// Whether an anti join keeps the semantics of `NOT IN`: no row when the right side has a null key, and no left
    /// row with a null key unless the right side is empty.
    pub null_aware: bool,
    /// The side that builds, chosen with the rows the plan expects of each side, as the original's join selection
    /// chooses it ([`crate::join::choose_build_side`]).
    pub build: BuildSide,
    /// Whether the side that builds is small enough to go whole to every partition of the other, which is not
    /// repartitioned by its keys, as the original collects a small build side
    /// ([`crate::join::broadcasts_build`]).
    pub broadcast: bool,
    /// Where the join sends the bounds of its build side's keys once it is whole (025 FR-052): the coordinator's
    /// sender of dynamic filters to the leaf fragments of its probe side, set where the plan is cut; `None` from the
    /// planner.
    pub bounds: Option<crate::join::BoundsSink>,
}

/// The window functions of a plan over its input, sorted by the keys of their partitions and their order.
#[derive(Debug, Clone)]
pub struct WindowSpec {
    /// The functions, with the same partition and order.
    pub exprs: Vec<Rc<dyn WindowExpr>>,
    /// The keys of the partitions.
    pub partition_by: Vec<Rc<dyn PhysicalExpr>>,
    /// The order within a partition.
    pub order_by: Vec<PhysicalSortExpr>,
}

/// An `UNNEST` of a plan.
#[derive(Debug, Clone)]
pub struct UnnestSpec {
    /// The list columns it unnests, by their place in the input, with the depth of each.
    pub lists: Vec<(usize, usize)>,
    /// The struct columns it unnests into their fields.
    pub structs: Vec<usize>,
    /// Whether a null list keeps its row, with a null.
    pub preserve_nulls: bool,
    /// Whether an empty list keeps its row, with a null.
    pub expand_empty: bool,
    /// The schema it gives.
    pub schema: SchemaRef,
}

/// An operator of a plan, as a description that can be built each time the plan runs.
#[derive(Debug, Clone)]
pub enum OperatorSpec {
    /// Reads a table through the caller's reader.
    Scan(ScanSpec),
    /// Gives batches it holds: the rows of a `VALUES`, or the one row without columns of a `SELECT` without `FROM`.
    Values {
        /// The schema.
        schema: SchemaRef,
        /// The batches.
        batches: Vec<Batch>,
    },
    /// Keeps the rows that satisfy a predicate.
    Filter {
        /// The predicate.
        predicate: Rc<dyn PhysicalExpr>,
    },
    /// Gives expressions of each row.
    Projection {
        /// The expressions and the names of their columns.
        exprs: Vec<(Rc<dyn PhysicalExpr>, String)>,
    },
    /// An aggregation by hash.
    Aggregate(AggregateSpec),
    /// Each row once per grouping set, with the keys of the set and its number (`GROUPING SETS`, `ROLLUP`,
    /// `CUBE`), for the aggregation above it.
    Expand {
        /// The keys of the grouping and the names of their columns.
        keys: Vec<(Rc<dyn PhysicalExpr>, String)>,
        /// For each set, whether each key is left out of it.
        sets: Vec<Vec<bool>>,
        /// The type of the number of the set.
        id_type: DataType,
        /// The name of the column of the number of the set.
        id_name: String,
    },
    /// A sort, of the whole input or of its first `fetch` rows.
    Sort {
        /// The keys.
        exprs: Vec<PhysicalSortExpr>,
        /// The rows it keeps.
        fetch: Option<usize>,
    },
    /// The merge of inputs already sorted by the same keys.
    SortedMerge {
        /// The keys.
        exprs: Vec<PhysicalSortExpr>,
        /// The rows it keeps.
        fetch: Option<usize>,
    },
    /// Skips rows and keeps some.
    Limit {
        /// The rows it skips.
        skip: usize,
        /// The rows it keeps after them.
        fetch: Option<usize>,
    },
    /// A hash join.
    HashJoin(HashJoinSpec),
    /// A nested loop join.
    NestedLoopJoin {
        /// The kind.
        kind: JoinType,
        /// The condition, over the left columns followed by the right ones.
        filter: Option<Rc<dyn PhysicalExpr>>,
    },
    /// `UNION ALL` of its inputs.
    Union,
    /// Window functions.
    Window(WindowSpec),
    /// `UNNEST`.
    Unnest(UnnestSpec),
    /// Runs the uncorrelated scalar subqueries, its first inputs, into `results`, then gives its last input.
    ScalarSubqueries {
        /// Where the values of the subqueries go, read by the expressions of the last input.
        results: ScalarSubqueryResults,
        /// The type of the value of each subquery.
        types: Vec<DataType>,
    },
    /// In a stage, the receiver of the exchanges that gather into the coordinator.
    Gather,
    /// In a stage, the receiver of an exchange by hash of rows that had already reached the coordinator.
    Repartition,
    /// In the coordinator, the delivery of the result to the client.
    Deliver,
}

impl OperatorSpec {
    /// The name of the operator, as `EXPLAIN` and the metrics show it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Scan(_) => "Scan",
            Self::Values { .. } => "Values",
            Self::Filter { .. } => "Filter",
            Self::Projection { .. } => "Projection",
            Self::Aggregate(spec) => match spec.mode {
                AggregateMode::Partial => "PartialAggregate",
                AggregateMode::Final => "FinalAggregate",
                AggregateMode::Single => "Aggregate",
            },
            Self::Expand { .. } => "Expand",
            Self::Sort { .. } => "Sort",
            Self::SortedMerge { .. } => "SortedMerge",
            Self::Limit { .. } => "Limit",
            Self::HashJoin(_) => "HashJoin",
            Self::NestedLoopJoin { .. } => "NestedLoopJoin",
            Self::Union => "Union",
            Self::Window(_) => "Window",
            Self::Unnest(_) => "Unnest",
            Self::ScalarSubqueries { .. } => "ScalarSubqueries",
            Self::Gather => "Gather",
            Self::Repartition => "Repartition",
            Self::Deliver => "Deliver",
        }
    }
}

fn list<T>(items: &[T], each: impl Fn(&T) -> String) -> String {
    items.iter().map(each).collect::<Vec<_>>().join(", ")
}

fn sort_text(exprs: &[PhysicalSortExpr]) -> String {
    list(exprs, |sort| {
        let order = if sort.options.descending { " DESC" } else { "" };
        format!("{}{order}", sort.expr)
    })
}

impl fmt::Display for OperatorSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.name();
        match self {
            Self::Scan(scan) => {
                let columns = list(scan.schema.fields(), |field| field.name().to_string());
                write!(f, "{name}({}: {columns}", scan.table)?;
                if !scan.filters.is_empty() {
                    write!(f, " where {}", list(&scan.filters, ToString::to_string))?;
                }
                if let Some(vector) = &scan.vector {
                    write!(f, " by {vector}")?;
                }
                write!(f, ")")
            }
            Self::Values { batches, .. } => {
                let rows: usize = batches.iter().map(Batch::num_rows).sum();
                write!(f, "{name}({rows} rows)")
            }
            Self::Filter { predicate } => write!(f, "{name}({predicate})"),
            Self::Projection { exprs } => {
                write!(f, "{name}({})", list(exprs, |(expr, alias)| format!("{expr} AS {alias}")))
            }
            Self::Aggregate(spec) => {
                let keys = list(&spec.group_by, |(_, alias)| alias.clone());
                let aggregates = list(&spec.aggregates, |aggregate| aggregate.name().to_owned());
                write!(f, "{name}([{keys}]: {aggregates}")?;
                match spec.limit {
                    Some(AggregateLimit::Distinct(limit)) => write!(f, " distinct limit {limit}")?,
                    Some(AggregateLimit::TopK { limit, options }) => {
                        let order = if options.descending { " DESC" } else { "" };
                        write!(f, " top {limit}{order}")?;
                    }
                    None => {}
                }
                write!(f, ")")
            }
            Self::Expand { keys, sets, .. } => write!(
                f,
                "{name}([{}] in {} sets)",
                list(keys, |(_, alias)| alias.clone()),
                sets.len()
            ),
            Self::Sort { exprs, fetch: Some(fetch) } => {
                write!(f, "{name}({} limit {fetch})", sort_text(exprs))
            }
            Self::Sort { exprs, fetch: None } => write!(f, "{name}({})", sort_text(exprs)),
            Self::SortedMerge { exprs, fetch } => {
                write!(f, "{name}({}", sort_text(exprs))?;
                if let Some(fetch) = fetch {
                    write!(f, " limit {fetch}")?;
                }
                write!(f, ")")
            }
            Self::Limit { skip, fetch } => match fetch {
                Some(fetch) => write!(f, "{name}(skip {skip}, fetch {fetch})"),
                None => write!(f, "{name}(skip {skip})"),
            },
            Self::HashJoin(spec) => {
                let keys = spec
                    .left_keys
                    .iter()
                    .zip(&spec.right_keys)
                    .map(|(left, right)| format!("#{left} = #{right}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "{name}({:?} on {keys}", spec.kind)?;
                if spec.null_equal {
                    write!(f, " null-safe")?;
                }
                if let Some(filter) = &spec.filter {
                    write!(f, " if {filter}")?;
                }
                if spec.build == BuildSide::Left {
                    write!(f, " build left")?;
                }
                if spec.broadcast {
                    write!(f, " broadcast")?;
                }
                write!(f, ")")
            }
            Self::NestedLoopJoin { kind, filter } => match filter {
                Some(filter) => write!(f, "{name}({kind:?} if {filter})"),
                None => write!(f, "{name}({kind:?})"),
            },
            Self::Union
            | Self::ScalarSubqueries { .. }
            | Self::Gather
            | Self::Repartition
            | Self::Deliver => write!(f, "{name}"),
            Self::Window(spec) => write!(
                f,
                "{name}({} partition by [{}] order by [{}])",
                list(&spec.exprs, |expr| expr.name().to_owned()),
                list(&spec.partition_by, ToString::to_string),
                sort_text(&spec.order_by)
            ),
            Self::Unnest(spec) => write!(
                f,
                "{name}(lists {:?}, structs {:?})",
                spec.lists.iter().map(|(column, _)| *column).collect::<Vec<_>>(),
                spec.structs
            ),
        }
    }
}

/// A physical plan: an operator, the plans that feed its inputs, the schema it gives and the rows it is expected to
/// give, from the statistics of the ranges.
#[derive(Debug, Clone)]
pub struct PhysicalPlan {
    /// The operator.
    pub op: OperatorSpec,
    /// The plans of its inputs, in order.
    pub inputs: Vec<PhysicalPlan>,
    /// The schema of its batches.
    pub schema: SchemaRef,
    /// The rows it is expected to give.
    pub rows: u64,
}

impl PhysicalPlan {
    fn fmt_indent(&self, f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
        writeln!(f, "{:width$}{}", "", self.op, width = depth * 2)?;
        self.inputs.iter().try_for_each(|input| input.fmt_indent(f, depth + 1))
    }
}

impl fmt::Display for PhysicalPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_indent(f, 0)
    }
}

/// Plans `plan` with no ranges: for plans that read no table of the node, and for tests.
pub fn create_physical_plan_without_ranges(plan: &LogicalPlan) -> Result<PhysicalPlan> {
    create_physical_plan(plan, &|_: &TableReference| Vec::<RangeInfo>::new())
}
