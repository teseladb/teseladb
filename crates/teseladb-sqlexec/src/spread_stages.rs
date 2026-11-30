//! The stages of a statement spread over ranges as its coordinator opens them (025 FR-039): `EXPLAIN` shows them and
//! `EXPLAIN ANALYZE` puts what each fragment counted under its stage. They come from the cut the statement runs
//! ([`crate::leaf::instantiate_spread`]: [`crate::keyed::keyed_cut`], then [`crate::leaf::leaf_cut`], then the
//! coordinator's scan seam), recorded by the factory of its leaves each time it opens a leaf or a keyed stage, not
//! from another cut of the plan.
//!
//! The leaves and keyed stages are numbered in the order the factory opens them, which is the order of the numbers
//! of their fragments: the leaves of a keyed stage before the stage, whose partitions are numbered after the
//! fragments of its leaves. The coordinator's stage comes last, with the operators the coordinator runs.

use std::ops::Range;

use crate::fragment::{ExprSpec, OutKind, OutSpec};
use crate::keyed::{KeyedCut, unique_names};
use crate::leaf::LeafCut;
use crate::physical_planner::OperatorSpec;
use crate::stage::{Exchange, ExchangeKind, RangeInfo, Stage, StageId, StageKind, StagedPlan};

/// The stage an exchange to the coordinator goes to, until the coordinator's number is known.
const TO_COORDINATOR: StageId = StageId::MAX;

/// A leaf as its fragments were opened.
#[derive(Debug, Clone)]
pub struct LeafStage {
    /// The collection its fragments read (`db.collection`).
    pub collection: String,
    /// The ranges, one fragment each.
    pub ranges: Vec<RangeInfo>,
    /// What each fragment runs ([`LeafCut::operators`], or [`crate::leaf::scan_operators`] at the scan seam).
    pub operators: Vec<OperatorSpec>,
    /// The number of its first fragment: the others follow it.
    pub first_fragment: u32,
    /// The exchange its fragments send through.
    pub exchange: u32,
    /// Whether its coordinator lets its fragments answer from the statistics of their ranges
    /// ([`crate::fragment::FragmentSpec::statistics`]).
    pub statistics: bool,
}

/// What feeds a keyed stage, as [`SpreadStages::keyed`] records it.
#[derive(Debug, Clone)]
pub enum StageFeed {
    /// A leaf whose fragments send to the stage, recorded with it.
    Leaf(LeafStage),
    /// A keyed stage recorded before, by its number, whose partitions send to the stage.
    Stage(StageId),
}

/// The stages of a statement spread over ranges, as its coordinator opened them.
#[derive(Debug, Clone, Default)]
pub struct SpreadStages {
    stages: Vec<Stage>,
    exchanges: Vec<Exchange>,
    /// The numbers of the fragments of each stage: its first and how many.
    fragments: Vec<(u32, u32)>,
}

impl SpreadStages {
    /// Records a leaf whose fragments send to the coordinator; its number.
    pub fn leaf(&mut self, leaf: LeafStage) -> StageId {
        self.push_leaf(leaf, ExchangeKind::Gather, TO_COORDINATOR)
    }

    fn push_leaf(&mut self, leaf: LeafStage, kind: ExchangeKind, to: StageId) -> StageId {
        let id = self.stages.len();
        let count = u32::try_from(leaf.ranges.len()).unwrap_or(u32::MAX);
        self.stages.push(Stage {
            id,
            kind: StageKind::Leaf {
                collection: leaf.collection,
                fragments: leaf.ranges,
                statistics: leaf.statistics,
            },
            operators: leaf.operators,
        });
        self.exchanges.push(Exchange { id: leaf.exchange, kind, from: id, to });
        self.fragments.push((leaf.first_fragment, count));
        id
    }

    /// Records a keyed stage: what feeds it, each with the exchange that brings it to the stage (a leaf recorded
    /// here, or a keyed stage recorded before, whose exchange to the coordinator becomes the one into this stage),
    /// then the stage over `partitions` (node, core) whose partitions are numbered from `first_partition` and send to
    /// the coordinator through `exchange`, each running `operator`. Its number.
    pub fn keyed(
        &mut self,
        inputs: Vec<(StageFeed, ExchangeKind)>,
        partitions: Vec<(u32, u32)>,
        (operator, first_partition, exchange): (OperatorSpec, u32, u32),
    ) -> StageId {
        let leaves = inputs.iter().filter(|(feed, _)| matches!(feed, StageFeed::Leaf(_))).count();
        let id = self.stages.len() + leaves;
        for (feed, kind) in inputs {
            match feed {
                StageFeed::Leaf(leaf) => {
                    self.push_leaf(leaf, kind, id);
                }
                StageFeed::Stage(from) => {
                    if let Some(out) =
                        self.exchanges.iter_mut().find(|exchange| exchange.from == from)
                    {
                        out.kind = kind;
                        out.to = id;
                    }
                }
            }
        }
        let count = u32::try_from(partitions.len()).unwrap_or(u32::MAX);
        self.stages.push(Stage {
            id,
            kind: StageKind::Partitioned { partitions },
            operators: vec![operator],
        });
        self.exchanges.push(Exchange {
            id: exchange,
            kind: ExchangeKind::Gather,
            from: id,
            to: TO_COORDINATOR,
        });
        self.fragments.push((first_partition, count));
        id
    }

    /// The number of the coordinator's stage: after every leaf and keyed stage.
    pub fn coordinator(&self) -> StageId {
        self.stages.len()
    }

    /// Each leaf and keyed stage with the numbers of its fragments or partitions.
    pub fn fragments(&self) -> impl Iterator<Item = (StageId, Range<u32>)> + '_ {
        self.fragments
            .iter()
            .enumerate()
            .map(|(stage, &(first, count))| (stage, first..first.saturating_add(count)))
    }

    /// The stage whose fragment or partition is numbered `fragment`.
    pub fn stage_of(&self, fragment: u32) -> Option<StageId> {
        self.fragments().find(|(_, numbers)| numbers.contains(&fragment)).map(|(stage, _)| stage)
    }

    /// The plan as `EXPLAIN` shows it: the stages recorded, then the coordinator's with `operators`, the operators the
    /// coordinator runs ([`crate::leaf::CountedSpread::operators`]).
    pub fn plan(&self, operators: Vec<OperatorSpec>) -> StagedPlan {
        let coordinator = self.coordinator();
        let mut stages = self.stages.clone();
        stages.push(Stage { id: coordinator, kind: StageKind::Coordinator, operators });
        let exchanges = self
            .exchanges
            .iter()
            .map(|exchange| {
                let mut exchange = exchange.clone();
                if exchange.to == TO_COORDINATOR {
                    exchange.to = coordinator;
                }
                exchange
            })
            .collect();
        StagedPlan { stages, exchanges }
    }
}

/// The exchange by which `leaf`'s fragments send to the partitions of a keyed stage: by the hash of the columns its
/// specification sends by.
pub fn hash_exchange(leaf: &LeafCut) -> ExchangeKind {
    let (keys, columns) = leaf
        .spec
        .out
        .keys
        .iter()
        .filter_map(|key| match key {
            ExprSpec::Column(name) => {
                leaf.schema.index_of(name).ok().map(|column| (name.clone(), column))
            }
            _ => None,
        })
        .unzip();
    ExchangeKind::Hash { keys, columns }
}

/// The exchange by which a leaf's fragments or a keyed stage's partitions, sending with `out` batches whose columns
/// are named `names`, send to the next stage.
fn exchange_of(out: &OutSpec, names: &[String]) -> ExchangeKind {
    match out.kind {
        // `EXPLAIN` shows the build side of a `NOT IN` spread by key as a hash exchange too.
        OutKind::Hash | OutKind::HashNullAware => {
            let (keys, columns) = out
                .keys
                .iter()
                .filter_map(|key| match key {
                    ExprSpec::Column(name) => names
                        .iter()
                        .position(|other| other == name)
                        .map(|column| (name.clone(), column)),
                    _ => None,
                })
                .unzip();
            ExchangeKind::Hash { keys, columns }
        }
        OutKind::Broadcast => ExchangeKind::Broadcast,
        OutKind::Gather => ExchangeKind::Gather,
        OutKind::Local(_) => ExchangeKind::Local,
    }
}

/// The exchange by which `leaf`'s fragments send to a keyed stage: by the hash of its keys, whole to every partition
/// (a small build side), or to the partition on their own core (the probe side of a join with a broadcast build
/// side).
pub fn leaf_exchange(leaf: &LeafCut) -> ExchangeKind {
    let names: Vec<String> =
        leaf.schema.fields().iter().map(|field| field.name().clone()).collect();
    exchange_of(&leaf.spec.out, &names)
}

/// The exchange by which the partitions of `stage` send to the next stage.
pub fn stage_exchange(stage: &KeyedCut) -> ExchangeKind {
    exchange_of(&stage.stage.out, &unique_names(&stage.schema))
}
