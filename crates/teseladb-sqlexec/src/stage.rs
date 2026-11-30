//! The cut of a physical plan into stages (025 FR-039, FR-043).
//!
//! Each frontier between stages is an exchange of one of three kinds. The exchange by the hash of a key feeds the
//! final aggregation, the hash join and the windows with a partition, each spread over every core of the cluster, so
//! no keyed stage runs whole on one core. The broadcast sends the right side of a join without equality to every
//! partition of its left side. The gather brings to the coordinator what has no key any more: the result, the sorted
//! runs of the final order, the aggregates without `GROUP BY` and the windows without partition. The coordinator only
//! joins what reaches it, merges the sorted runs with their limit and delivers.
//!
//! The leaves are the fragments of the scans, one per range, which run on the node that holds the range. The stages
//! hold the operators of the physical plan ([`OperatorSpec`]): the aggregation split into its partial and final
//! halves, the order into the sort of each fragment and the merge of the coordinator.

use std::fmt::Write as _;
use std::rc::Rc;

use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::aggregate::AggregateMode;
use crate::join::BuildSide;
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::Column;
use crate::physical_planner::{AggregateLimit, AggregateSpec, OperatorSpec, PhysicalPlan};

/// The number of a stage in its plan.
pub type StageId = usize;

/// A range of a collection: its number, the node that holds it and the rows its statistics give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeInfo {
    /// The number of the range.
    pub id: u64,
    /// The node that leads it.
    pub node: u32,
    /// The rows of the range, from its statistics.
    pub rows: u64,
}

/// The cores of the nodes of the cluster that run the statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    cores: Vec<u32>,
}

impl Cluster {
    /// A cluster whose node `i` has `cores[i]` cores.
    pub fn new(cores: Vec<u32>) -> Self {
        Self { cores }
    }

    /// The cores of all its nodes.
    pub fn cores(&self) -> usize {
        self.cores.iter().map(|&cores| cores as usize).sum()
    }

    /// Every core of the cluster, as (node, core): the partitions of a keyed stage.
    pub fn partitions(&self) -> Vec<(u32, u32)> {
        self.cores
            .iter()
            .enumerate()
            .flat_map(|(node, &cores)| (0..cores).map(move |core| (node as u32, core)))
            .collect()
    }
}

/// Where a stage runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageKind {
    /// The fragments of a scan, one per range, on the node of the range.
    Leaf {
        /// The collection.
        collection: String,
        /// The ranges.
        fragments: Vec<RangeInfo>,
        /// Whether its coordinator lets its fragments answer from the statistics of their ranges
        /// (`FragmentSpec::statistics`, [`crate::statistics`]): `EXPLAIN` says they do only then.
        statistics: bool,
    },
    /// A keyed stage over the partitions (node, core) of the hash of its key.
    Partitioned {
        /// The partitions.
        partitions: Vec<(u32, u32)>,
    },
    /// The coordinator of the statement.
    Coordinator,
}

/// A stage: where it runs and its operators, from its input to its output.
#[derive(Debug, Clone)]
pub struct Stage {
    /// Its number.
    pub id: StageId,
    /// Where it runs.
    pub kind: StageKind,
    /// Its operators, the first reads its inputs.
    pub operators: Vec<OperatorSpec>,
}

/// The kind of an exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeKind {
    /// To the partition of the hash of the columns `columns`, named `keys`.
    Hash {
        /// The names of the key columns.
        keys: Vec<String>,
        /// The key columns, by their place in the batches the exchange sends.
        columns: Vec<usize>,
    },
    /// To every partition.
    Broadcast,
    /// To the coordinator.
    Gather,
    /// Each fragment to the partition on its own core: the probe side of a join whose build side is broadcast,
    /// which is not repartitioned.
    Local,
}

/// An exchange between two stages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    /// Its number, as the frames of the exchange carry it.
    pub id: u32,
    /// Its kind.
    pub kind: ExchangeKind,
    /// The stage that sends.
    pub from: StageId,
    /// The stage that receives.
    pub to: StageId,
}

/// A plan cut into stages.
#[derive(Debug, Clone)]
pub struct StagedPlan {
    /// The stages, the coordinator last.
    pub stages: Vec<Stage>,
    /// The exchanges.
    pub exchanges: Vec<Exchange>,
}

/// The stage a subtree ends in and the schema of its batches.
#[derive(Debug, Clone)]
struct Part {
    stage: StageId,
    schema: SchemaRef,
}

/// The key of an exchange by hash: the names and the places of its columns.
type Key = (Vec<String>, Vec<usize>);

fn key_of(schema: &Schema, columns: &[usize]) -> Key {
    (columns.iter().map(|&column| schema.field(column).name().clone()).collect(), columns.to_vec())
}

/// The key of the expressions `exprs` when each is a column; a key that is an expression is computed under the
/// operator by the planner, so a column is what a frontier sees.
fn key_of_exprs(schema: &Schema, exprs: &[Rc<dyn PhysicalExpr>]) -> Result<Key> {
    let columns = exprs
        .iter()
        .map(|expr| {
            expr.downcast_ref::<Column>().map(Column::index).ok_or_else(|| {
                SqlError::NotImplemented(format!("a partition key that is not a column: {expr}"))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(key_of(schema, &columns))
}

/// The two halves of an aggregation: the partial one over the rows and the final one over its states, whose keys
/// are the first columns of the states.
pub(crate) fn split_aggregate(spec: &AggregateSpec) -> Result<(AggregateSpec, AggregateSpec)> {
    let input = &spec.input_schema;
    let mut fields: Vec<FieldRef> = spec
        .group_by
        .iter()
        .map(|(expr, name)| {
            let field = expr.return_field(input)?;
            Ok(Rc::new(Field::new(name, field.data_type().clone(), field.is_nullable())))
        })
        .collect::<Result<Vec<_>>>()?;
    for aggregate in &spec.aggregates {
        fields.extend(aggregate.state_fields()?);
    }
    let states: SchemaRef = Rc::new(Schema::new(fields));
    let distinct = spec.limit.filter(|limit| matches!(limit, AggregateLimit::Distinct(_)));
    // The partial half keeps both bounds: a top-k keeps each fragment's first groups, which hold every group of the
    // first ones of all with its best value.
    let partial = AggregateSpec { mode: AggregateMode::Partial, ..spec.clone() };
    let group_by = spec
        .group_by
        .iter()
        .enumerate()
        .map(|(index, (_, name))| {
            let expr: Rc<dyn PhysicalExpr> = Rc::new(Column::new(name, index));
            (expr, name.clone())
        })
        .collect();
    let last = AggregateSpec {
        mode: AggregateMode::Final,
        group_by,
        aggregates: spec.aggregates.clone(),
        filters: vec![None; spec.aggregates.len()],
        input_schema: states,
        // Any `n` groups of either half answer a limit without order; the final half of a top-k merges every
        // fragment's candidates whole.
        limit: distinct,
    };
    Ok((partial, last))
}

struct Cutter<'a> {
    cluster: &'a Cluster,
    stages: Vec<Stage>,
    exchanges: Vec<Exchange>,
}

impl Cutter<'_> {
    fn stage(&mut self, kind: StageKind, operators: Vec<OperatorSpec>) -> StageId {
        let id = self.stages.len();
        self.stages.push(Stage { id, kind, operators });
        id
    }

    fn exchange(&mut self, kind: ExchangeKind, from: StageId, to: StageId) {
        let id = self.exchanges.len() as u32;
        self.exchanges.push(Exchange { id, kind, from, to });
    }

    fn push(&mut self, stage: StageId, op: OperatorSpec) {
        self.stages[stage].operators.push(op);
    }

    fn is_coordinator(&self, stage: StageId) -> bool {
        self.stages[stage].kind == StageKind::Coordinator
    }

    /// A keyed stage fed by the hash of a key from each of `from`, with `ops`.
    fn keyed(&mut self, from: &[(StageId, Key)], ops: Vec<OperatorSpec>) -> StageId {
        let to = self.stage(StageKind::Partitioned { partitions: self.cluster.partitions() }, ops);
        for (stage, (keys, columns)) in from {
            let kind = ExchangeKind::Hash { keys: keys.clone(), columns: columns.clone() };
            self.exchange(kind, *stage, to);
        }
        to
    }

    /// The coordinator, fed by a gather from `from`, with `op` first.
    fn gathered(&mut self, from: StageId, op: OperatorSpec) -> StageId {
        if self.is_coordinator(from) {
            self.push(from, op);
            return from;
        }
        let to = self.stage(StageKind::Coordinator, vec![OperatorSpec::Gather, op]);
        self.exchange(ExchangeKind::Gather, from, to);
        to
    }

    /// The part of `part` moved out of the coordinator, when it is there, to a stage spread by no key.
    fn spread(&mut self, part: &Part) -> StageId {
        if self.is_coordinator(part.stage) {
            self.keyed(&[(part.stage, (Vec::new(), Vec::new()))], vec![OperatorSpec::Repartition])
        } else {
            part.stage
        }
    }

    fn input(&mut self, plan: &PhysicalPlan, index: usize) -> Result<Part> {
        let input = plan.inputs.get(index).ok_or_else(|| {
            SqlError::Internal(format!("{} lacks its input {index}", plan.op.name()))
        })?;
        self.cut(input)
    }

    fn cut(&mut self, plan: &PhysicalPlan) -> Result<Part> {
        let schema = Rc::clone(&plan.schema);
        let op = plan.op.clone();
        Ok(match &plan.op {
            OperatorSpec::Scan(spec) => {
                let kind = StageKind::Leaf {
                    collection: spec.table.table().to_owned(),
                    fragments: spec.ranges.clone(),
                    // Without a placement every range may give its statistics.
                    statistics: true,
                };
                let stage = self.stage(kind, vec![op]);
                Part { stage, schema }
            }
            OperatorSpec::Values { .. } => {
                let stage = self.stage(StageKind::Coordinator, vec![op]);
                Part { stage, schema }
            }
            OperatorSpec::Filter { .. }
            | OperatorSpec::Projection { .. }
            | OperatorSpec::Unnest(_)
            | OperatorSpec::Expand { .. } => {
                let part = self.input(plan, 0)?;
                self.push(part.stage, op);
                Part { schema, ..part }
            }
            OperatorSpec::Aggregate(spec) => {
                let part = self.input(plan, 0)?;
                let (partial, last) = split_aggregate(spec)?;
                if spec.group_by.is_empty() {
                    if self.is_coordinator(part.stage) {
                        self.push(part.stage, op);
                        return Ok(Part { stage: part.stage, schema });
                    }
                    self.push(part.stage, OperatorSpec::Aggregate(partial));
                    let stage = self.gathered(part.stage, OperatorSpec::Aggregate(last));
                    Part { stage, schema }
                } else {
                    let columns: Vec<usize> = (0..spec.group_by.len()).collect();
                    let key = key_of(&last.input_schema, &columns);
                    self.push(part.stage, OperatorSpec::Aggregate(partial));
                    let stage =
                        self.keyed(&[(part.stage, key)], vec![OperatorSpec::Aggregate(last)]);
                    Part { stage, schema }
                }
            }
            OperatorSpec::HashJoin(spec) => {
                let left = self.input(plan, 0)?;
                let right = self.input(plan, 1)?;
                let left_key = key_of(&left.schema, &spec.left_keys);
                let right_key = key_of(&right.schema, &spec.right_keys);
                if !spec.broadcast {
                    let stage =
                        self.keyed(&[(left.stage, left_key), (right.stage, right_key)], vec![op]);
                    return Ok(Part { stage, schema });
                }
                // A small build side goes whole to every partition of the other, which is not repartitioned: each
                // of its fragments sends to the partition on its own core. The inputs keep their order, left then
                // right.
                let partitions = self.cluster.partitions();
                let to = self.stage(StageKind::Partitioned { partitions }, vec![op]);
                match spec.build {
                    BuildSide::Left => {
                        self.exchange(ExchangeKind::Broadcast, left.stage, to);
                        self.exchange(ExchangeKind::Local, right.stage, to);
                    }
                    BuildSide::Right => {
                        self.exchange(ExchangeKind::Local, left.stage, to);
                        self.exchange(ExchangeKind::Broadcast, right.stage, to);
                    }
                }
                Part { stage: to, schema }
            }
            OperatorSpec::NestedLoopJoin { .. } => {
                // The right side, kept whole by the operator, goes to every partition of the left one.
                let left = self.input(plan, 0)?;
                let right = self.input(plan, 1)?;
                let stage = self.spread(&left);
                self.exchange(ExchangeKind::Broadcast, right.stage, stage);
                self.push(stage, op);
                Part { stage, schema }
            }
            OperatorSpec::Window(spec) => {
                // The sort the planner put under the window runs in the stage of the window, with the rows a limit
                // above the window let it keep (`LimitPushPastWindows`): with partitions, each keyed partition keeps
                // its first rows, which hold every one of the first rows of all that fall in it. A window with
                // partitions always has the planner's sort under it, so a sort with a limit of the statement's own
                // never lands here.
                let sorted = plan
                    .inputs
                    .first()
                    .filter(|input| matches!(input.op, OperatorSpec::Sort { .. }));
                let (part, mut ops) = match sorted {
                    Some(sort) => (self.input(sort, 0)?, vec![sort.op.clone()]),
                    None => (self.input(plan, 0)?, Vec::new()),
                };
                if spec.partition_by.is_empty() {
                    // One partition: each fragment sorts its rows and the coordinator merges them into the window.
                    let mut stage = part.stage;
                    if let Some(OperatorSpec::Sort { exprs, fetch }) = ops.first() {
                        let merge =
                            OperatorSpec::SortedMerge { exprs: exprs.clone(), fetch: *fetch };
                        stage = self.spread(&part);
                        self.push(stage, ops.remove(0));
                        stage = self.gathered(stage, merge);
                    }
                    let stage = self.gathered(stage, op);
                    Part { stage, schema }
                } else {
                    ops.push(op);
                    let key = key_of_exprs(&part.schema, &spec.partition_by)?;
                    let stage = self.keyed(&[(part.stage, key)], ops);
                    Part { stage, schema }
                }
            }
            OperatorSpec::Sort { exprs, fetch } => {
                let part = self.input(plan, 0)?;
                let merge = OperatorSpec::SortedMerge { exprs: exprs.clone(), fetch: *fetch };
                // Rows already gathered are sorted where they are, by the external sort, then merged.
                let stage = self.spread(&part);
                self.push(stage, op);
                let stage = self.gathered(stage, merge);
                Part { stage, schema }
            }
            OperatorSpec::Limit { skip, fetch } => {
                let part = self.input(plan, 0)?;
                if !self.is_coordinator(part.stage) {
                    let local = fetch.map(|fetch| fetch + skip);
                    self.push(part.stage, OperatorSpec::Limit { skip: 0, fetch: local });
                }
                let stage = self.gathered(part.stage, op);
                Part { stage, schema }
            }
            OperatorSpec::Union => {
                if plan.inputs.is_empty() {
                    return Err(SqlError::Plan("a union without inputs".into()));
                }
                let parts =
                    plan.inputs.iter().map(|input| self.cut(input)).collect::<Result<Vec<_>>>()?;
                let coordinator = self.stage(StageKind::Coordinator, vec![OperatorSpec::Gather]);
                for part in &parts {
                    self.exchange(ExchangeKind::Gather, part.stage, coordinator);
                }
                Part { stage: coordinator, schema }
            }
            OperatorSpec::ScalarSubqueries { .. } => {
                // Each subquery is gathered at a coordinator stage that ends by filling its slot; the plan that
                // reads the slots goes on.
                let (main, subqueries) = plan
                    .inputs
                    .split_last()
                    .ok_or_else(|| SqlError::Internal("scalar subqueries without a plan".into()))?;
                for subquery in subqueries {
                    let part = self.cut(subquery)?;
                    self.gathered(part.stage, op.clone());
                }
                self.cut(main)?
            }
            OperatorSpec::SortedMerge { .. }
            | OperatorSpec::Gather
            | OperatorSpec::Repartition
            | OperatorSpec::Deliver => {
                return Err(SqlError::Internal(format!(
                    "{} is put by the cut, not by the planner",
                    plan.op.name()
                )));
            }
        })
    }
}

/// Cuts `plan` into stages over `cluster`.
pub fn cut(plan: &PhysicalPlan, cluster: &Cluster) -> Result<StagedPlan> {
    if cluster.cores() == 0 {
        return Err(SqlError::Plan("a cluster without cores".into()));
    }
    let mut cutter = Cutter { cluster, stages: Vec::new(), exchanges: Vec::new() };
    let root = cutter.cut(plan)?;
    let coordinator = cutter.gathered(root.stage, OperatorSpec::Deliver);
    // The coordinator goes last, after the stages that feed it.
    let mut order: Vec<StageId> =
        (0..cutter.stages.len()).filter(|&id| id != coordinator).collect();
    order.push(coordinator);
    let renumber = |id: StageId| order.iter().position(|&old| old == id).unwrap_or(id);
    let stages = order
        .iter()
        .map(|&old| Stage { id: renumber(old), ..cutter.stages[old].clone() })
        .collect();
    let exchanges = cutter
        .exchanges
        .into_iter()
        .map(|exchange| Exchange {
            from: renumber(exchange.from),
            to: renumber(exchange.to),
            ..exchange
        })
        .collect();
    Ok(StagedPlan { stages, exchanges })
}

/// The text `EXPLAIN` gives of the stages: each with where it runs, its fragments by range, its operators, and the
/// exchanges that feed it.
pub fn explain(plan: &StagedPlan) -> String {
    explain_with(plan, &|_| false)
}

/// The line [`explain_with`] gives a leaf stage over a table whose collection released windows to the cold tier
/// (025 FR-064).
pub const EXPLAIN_ARCHIVE_LINE: &str =
    "archive: each fragment reads its range, then the released files its mark takes for its keys";

/// [`explain`] where `archived` says which tables (by the name a leaf stage gives) read the files of windows their
/// collection released to the cold tier beside their ranges: their leaf stages say so.
pub fn explain_with(plan: &StagedPlan, archived: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::new();
    for stage in &plan.stages {
        let place = match &stage.kind {
            StageKind::Leaf { collection, fragments, .. } => {
                format!("leaf {collection}, {} fragments", fragments.len())
            }
            StageKind::Partitioned { partitions } => {
                format!("partitioned over {} cores", partitions.len())
            }
            StageKind::Coordinator => "coordinator".to_owned(),
        };
        let _ = writeln!(out, "Stage {}: {place}", stage.id);
        if let StageKind::Leaf { fragments, .. } = &stage.kind {
            for range in fragments {
                let _ = writeln!(
                    out,
                    "  fragment: range {} on node {} ({} rows)",
                    range.id, range.node, range.rows
                );
            }
            if let Some((_, line)) = crate::statistics::stage_statistics(stage) {
                let _ = writeln!(out, "  {line}");
            }
            if let StageKind::Leaf { collection, .. } = &stage.kind
                && archived(collection)
            {
                let _ = writeln!(out, "  {EXPLAIN_ARCHIVE_LINE}");
            }
        }
        if let StageKind::Partitioned { partitions } = &stage.kind {
            for (node, core) in partitions {
                let _ = writeln!(out, "  partition: node {node} core {core}");
            }
        }
        for exchange in plan.exchanges.iter().filter(|exchange| exchange.to == stage.id) {
            let kind = match &exchange.kind {
                ExchangeKind::Hash { keys, .. } => format!("hash [{}]", keys.join(", ")),
                ExchangeKind::Broadcast => "broadcast".to_owned(),
                ExchangeKind::Gather => "gather".to_owned(),
                ExchangeKind::Local => "local".to_owned(),
            };
            let _ =
                writeln!(out, "  <- exchange {kind} {} from stage {}", exchange.id, exchange.from);
        }
        for op in &stage.operators {
            let _ = writeln!(out, "  {op}");
        }
    }
    out
}
