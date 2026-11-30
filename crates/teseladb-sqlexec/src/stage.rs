//! The cut of a physical plan into stages (025 FR-039, FR-043).
//!
//! Each frontier between stages is an exchange of one of three kinds. The exchange by the hash of a key feeds the
//! final aggregation, the hash join and the windows with a partition, each spread over every core of the cluster, so
//! no keyed stage runs whole on one core. The broadcast sends the small side of a join without equality, or of a
//! cross join, to every partition of the large side. The gather brings to the coordinator what has no key any more:
//! the result, the sorted runs of the final order, the aggregates without `GROUP BY` and the windows without
//! partition. The coordinator only joins what reaches it, merges the sorted runs with their limit and delivers.
//!
//! The leaves are the fragments of the scans, one per range, which run on the node that holds the range.

use std::fmt::Write as _;

use teseladb_sqlplan::common::{Result, SqlError};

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

/// The kind of a join (FR-050).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    /// Inner.
    Inner,
    /// Left outer.
    Left,
    /// Right outer.
    Right,
    /// Full outer.
    Full,
    /// Left semi.
    Semi,
    /// Left anti.
    Anti,
    /// Cross.
    Cross,
}

/// The shape of a physical plan the cut reads: the operators and their keys. The expressions are their text; the
/// planner gives the physical expressions to each operator of each stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanNode {
    /// A scan of a collection over its ranges.
    Scan {
        /// The collection.
        collection: String,
        /// The columns read.
        columns: Vec<String>,
        /// Its ranges.
        ranges: Vec<RangeInfo>,
    },
    /// A filter.
    Filter {
        /// The input.
        input: Box<PlanNode>,
        /// The predicate.
        predicate: String,
    },
    /// A projection.
    Project {
        /// The input.
        input: Box<PlanNode>,
        /// The expressions.
        exprs: Vec<String>,
    },
    /// An aggregation.
    Aggregate {
        /// The input.
        input: Box<PlanNode>,
        /// The keys of the groups.
        group_by: Vec<String>,
        /// The aggregates.
        aggregates: Vec<String>,
    },
    /// A join.
    Join {
        /// The left side.
        left: Box<PlanNode>,
        /// The right side.
        right: Box<PlanNode>,
        /// The kind.
        kind: JoinKind,
        /// The pairs of equal keys, left and right.
        on: Vec<(String, String)>,
        /// The condition that is not an equality.
        filter: Option<String>,
    },
    /// Window functions.
    Window {
        /// The input.
        input: Box<PlanNode>,
        /// The keys of the partitions.
        partition_by: Vec<String>,
        /// The order within a partition.
        order_by: Vec<String>,
        /// The functions.
        functions: Vec<String>,
    },
    /// A sort, with the rows it keeps if it has a limit.
    Sort {
        /// The input.
        input: Box<PlanNode>,
        /// The keys.
        keys: Vec<String>,
        /// The rows of the limit.
        fetch: Option<usize>,
    },
    /// A limit without order.
    Limit {
        /// The input.
        input: Box<PlanNode>,
        /// The rows it keeps.
        fetch: usize,
    },
    /// `UNION ALL` of its inputs.
    Union {
        /// The inputs.
        inputs: Vec<PlanNode>,
    },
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    /// Its number.
    pub id: StageId,
    /// Where it runs.
    pub kind: StageKind,
    /// Its operators, the first reads its inputs.
    pub operators: Vec<String>,
}

/// The kind of an exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeKind {
    /// To the partition of the hash of `keys`.
    Hash {
        /// The keys.
        keys: Vec<String>,
    },
    /// To every partition.
    Broadcast,
    /// To the coordinator.
    Gather,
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedPlan {
    /// The stages, the coordinator last.
    pub stages: Vec<Stage>,
    /// The exchanges.
    pub exchanges: Vec<Exchange>,
}

/// The stage a subtree ends in, and whether it is keyed by the hash of some keys.
#[derive(Debug, Clone, Copy)]
struct Part {
    stage: StageId,
    rows: u64,
}

struct Cutter<'a> {
    cluster: &'a Cluster,
    stages: Vec<Stage>,
    exchanges: Vec<Exchange>,
}

impl Cutter<'_> {
    fn stage(&mut self, kind: StageKind, operators: Vec<String>) -> StageId {
        let id = self.stages.len();
        self.stages.push(Stage { id, kind, operators });
        id
    }

    fn exchange(&mut self, kind: ExchangeKind, from: StageId, to: StageId) {
        let id = self.exchanges.len() as u32;
        self.exchanges.push(Exchange { id, kind, from, to });
    }

    fn push(&mut self, stage: StageId, op: String) {
        self.stages[stage].operators.push(op);
    }

    fn is_coordinator(&self, stage: StageId) -> bool {
        self.stages[stage].kind == StageKind::Coordinator
    }

    /// A keyed stage fed by the hash of `keys` from each of `from`.
    fn keyed(&mut self, from: &[(StageId, Vec<String>)], op: String) -> StageId {
        let to =
            self.stage(StageKind::Partitioned { partitions: self.cluster.partitions() }, vec![op]);
        for (stage, keys) in from {
            self.exchange(ExchangeKind::Hash { keys: keys.clone() }, *stage, to);
        }
        to
    }

    /// The coordinator, fed by a gather from `from`, with `op` first.
    fn gathered(&mut self, from: StageId, op: String) -> StageId {
        if self.is_coordinator(from) {
            self.push(from, op);
            return from;
        }
        let to = self.stage(StageKind::Coordinator, vec!["Gather".to_owned(), op]);
        self.exchange(ExchangeKind::Gather, from, to);
        to
    }

    fn cut(&mut self, node: &PlanNode) -> Result<Part> {
        Ok(match node {
            PlanNode::Scan { collection, columns, ranges } => {
                let stage = self.stage(
                    StageKind::Leaf { collection: collection.clone(), fragments: ranges.clone() },
                    vec![format!("Scan({collection}: {})", columns.join(", "))],
                );
                Part { stage, rows: ranges.iter().map(|range| range.rows).sum() }
            }
            PlanNode::Filter { input, predicate } => {
                let part = self.cut(input)?;
                self.push(part.stage, format!("Filter({predicate})"));
                part
            }
            PlanNode::Project { input, exprs } => {
                let part = self.cut(input)?;
                self.push(part.stage, format!("Projection({})", exprs.join(", ")));
                part
            }
            PlanNode::Aggregate { input, group_by, aggregates } => {
                let part = self.cut(input)?;
                let list = aggregates.join(", ");
                if group_by.is_empty() {
                    if !self.is_coordinator(part.stage) {
                        self.push(part.stage, format!("PartialAggregate({list})"));
                    }
                    let stage = self.gathered(part.stage, format!("FinalAggregate({list})"));
                    Part { stage, rows: 1 }
                } else {
                    let keys = group_by.join(", ");
                    self.push(part.stage, format!("PartialAggregate([{keys}]: {list})"));
                    let stage = self.keyed(
                        &[(part.stage, group_by.clone())],
                        format!("FinalAggregate([{keys}]: {list})"),
                    );
                    Part { stage, rows: part.rows }
                }
            }
            PlanNode::Join { left, right, kind, on, filter } => {
                let left_part = self.cut(left)?;
                let right_part = self.cut(right)?;
                let condition =
                    filter.as_deref().map(|filter| format!(" if {filter}")).unwrap_or_default();
                if on.is_empty() {
                    // The small side goes to every partition of the large one, which keeps its stage.
                    let (big, small) = if left_part.rows >= right_part.rows {
                        (left_part, right_part)
                    } else {
                        (right_part, left_part)
                    };
                    let big_stage = if self.is_coordinator(big.stage) {
                        self.keyed(&[(big.stage, Vec::new())], "Repartition".to_owned())
                    } else {
                        big.stage
                    };
                    self.exchange(ExchangeKind::Broadcast, small.stage, big_stage);
                    self.push(big_stage, format!("NestedLoopJoin({kind:?}{condition})"));
                    Part { stage: big_stage, rows: big.rows.saturating_mul(small.rows.max(1)) }
                } else {
                    let left_keys: Vec<String> = on.iter().map(|(left, _)| left.clone()).collect();
                    let right_keys: Vec<String> =
                        on.iter().map(|(_, right)| right.clone()).collect();
                    let pairs = on
                        .iter()
                        .map(|(left, right)| format!("{left} = {right}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let stage = self.keyed(
                        &[(left_part.stage, left_keys), (right_part.stage, right_keys)],
                        format!("HashJoin({kind:?} on {pairs}{condition})"),
                    );
                    Part { stage, rows: left_part.rows.max(right_part.rows) }
                }
            }
            PlanNode::Window { input, partition_by, order_by, functions } => {
                let part = self.cut(input)?;
                let op =
                    format!("Window({} order by {})", functions.join(", "), order_by.join(", "));
                if partition_by.is_empty() {
                    let stage = self.gathered(part.stage, op);
                    Part { stage, rows: part.rows }
                } else {
                    let stage =
                        self.keyed(&[(part.stage, partition_by.clone())], format!("Sort+{op}"));
                    Part { stage, rows: part.rows }
                }
            }
            PlanNode::Sort { input, keys, fetch } => {
                let part = self.cut(input)?;
                let keys = keys.join(", ");
                let (local, merge) = match fetch {
                    Some(fetch) => (
                        format!("TopK({keys} limit {fetch})"),
                        format!("SortedMerge({keys} limit {fetch})"),
                    ),
                    None => (format!("Sort({keys})"), format!("SortedMerge({keys})")),
                };
                if self.is_coordinator(part.stage) {
                    // Rows already gathered are sorted where they are, by the external sort.
                    let stage = self.keyed(&[(part.stage, Vec::new())], local);
                    let stage = self.gathered(stage, merge);
                    return Ok(Part { stage, rows: part.rows });
                }
                self.push(part.stage, local);
                let stage = self.gathered(part.stage, merge);
                Part { stage, rows: fetch.map_or(part.rows, |fetch| fetch as u64) }
            }
            PlanNode::Limit { input, fetch } => {
                let part = self.cut(input)?;
                if !self.is_coordinator(part.stage) {
                    self.push(part.stage, format!("Limit({fetch})"));
                }
                let stage = self.gathered(part.stage, format!("Limit({fetch})"));
                Part { stage, rows: *fetch as u64 }
            }
            PlanNode::Union { inputs } => {
                if inputs.is_empty() {
                    return Err(SqlError::Plan("a union without inputs".into()));
                }
                let parts =
                    inputs.iter().map(|input| self.cut(input)).collect::<Result<Vec<_>>>()?;
                let coordinator = self.stage(StageKind::Coordinator, vec!["Gather".to_owned()]);
                for part in &parts {
                    self.exchange(ExchangeKind::Gather, part.stage, coordinator);
                }
                Part { stage: coordinator, rows: parts.iter().map(|part| part.rows).sum() }
            }
        })
    }
}

/// Cuts `plan` into stages over `cluster`.
pub fn cut(plan: &PlanNode, cluster: &Cluster) -> Result<StagedPlan> {
    if cluster.cores() == 0 {
        return Err(SqlError::Plan("a cluster without cores".into()));
    }
    let mut cutter = Cutter { cluster, stages: Vec::new(), exchanges: Vec::new() };
    let root = cutter.cut(plan)?;
    let coordinator = cutter.gathered(root.stage, "Deliver".to_owned());
    if cutter.stages[coordinator].operators.last().map(String::as_str) != Some("Deliver") {
        cutter.push(coordinator, "Deliver".to_owned());
    }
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
    let mut out = String::new();
    for stage in &plan.stages {
        let place = match &stage.kind {
            StageKind::Leaf { collection, fragments } => {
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
        }
        for exchange in plan.exchanges.iter().filter(|exchange| exchange.to == stage.id) {
            let kind = match &exchange.kind {
                ExchangeKind::Hash { keys } => format!("hash [{}]", keys.join(", ")),
                ExchangeKind::Broadcast => "broadcast".to_owned(),
                ExchangeKind::Gather => "gather".to_owned(),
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
