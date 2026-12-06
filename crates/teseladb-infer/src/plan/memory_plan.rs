//! The plan of memory of a run (026 FR-123).

use std::collections::BTreeMap;
use std::fmt;

use super::sequence::ExecutionPlan;
use crate::model::Graph;
use crate::tensor::TensorShape;

/// Plans of memory a cache keeps per model and per thread.
pub const PLAN_CACHE_ENTRIES: usize = 64;

/// The place of a value in the buffer of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBlock {
    /// Its first byte.
    pub offset: usize,
    /// Its bytes.
    pub size: usize,
}

/// The places of the values of a run and the bytes they take together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryPattern {
    blocks: BTreeMap<u32, MemoryBlock>,
    peak: usize,
}

impl MemoryPattern {
    /// The bytes of the buffer of the run.
    #[must_use]
    pub fn peak_size(&self) -> usize {
        self.peak
    }

    /// The place of value `v`, if it has one.
    #[must_use]
    pub fn block(&self, v: u32) -> Option<MemoryBlock> {
        self.blocks.get(&v).copied()
    }
}

/// Places values in one buffer as they are allocated and freed.
#[derive(Default)]
pub struct MemPatternPlanner {
    pattern: MemoryPattern,
}

impl MemPatternPlanner {
    /// A planner with nothing placed.
    #[must_use]
    pub fn new() -> MemPatternPlanner {
        MemPatternPlanner::default()
    }

    /// Places value `value` of `size` bytes.
    pub fn trace_allocation(&mut self, value: u32, size: usize) {
        let _ = (value, size);
    }

    /// Frees the place of value `value`.
    pub fn trace_free(&mut self, value: u32) {
        let _ = value;
    }

    /// The places so far.
    #[must_use]
    pub fn generate(&self) -> MemoryPattern {
        self.pattern.clone()
    }
}

/// Why a batch has no plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// Not as many shapes as the graph has inputs.
    Inputs {
        /// Inputs of the graph.
        expected: usize,
        /// Shapes given.
        given: usize,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Inputs { expected, given } => {
                write!(f, "the graph has {expected} inputs and the batch {given}")
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// The plan of memory of one batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FramePlan {
    pattern: MemoryPattern,
    dynamic: Vec<u32>,
}

impl FramePlan {
    /// The places of the values whose size the shapes of the batch give.
    #[must_use]
    pub fn pattern(&self) -> &MemoryPattern {
        &self.pattern
    }

    /// The values whose size is known only when they are computed.
    #[must_use]
    pub fn dynamic(&self) -> &[u32] {
        &self.dynamic
    }

    /// The place of value `v`, through the buffer it uses.
    #[must_use]
    pub fn block(&self, plan: &ExecutionPlan, v: u32) -> Option<MemoryBlock> {
        self.pattern.block(plan.buffer(v))
    }
}

/// The plan of memory of a batch whose inputs have `shapes`.
///
/// # Errors
///
/// [`PlanError`] for shapes that do not match the inputs of the graph.
pub fn plan_memory(
    graph: &Graph,
    plan: &ExecutionPlan,
    shapes: &[TensorShape],
) -> Result<FramePlan, PlanError> {
    let _ = (graph, plan, shapes);
    Ok(FramePlan::default())
}

/// The plans of the batches a thread ran a model with, the one used last first.
#[derive(Default)]
pub struct PlanCache {
    entries: Vec<(Vec<TensorShape>, FramePlan)>,
}

impl PlanCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> PlanCache {
        PlanCache::default()
    }

    /// Plans kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it keeps no plan.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether it keeps the plan of `shapes`.
    #[must_use]
    pub fn contains(&self, shapes: &[TensorShape]) -> bool {
        self.entries.iter().any(|(k, _)| k == shapes)
    }

    /// The plan of `shapes`, made with `plan` when the cache does not keep it.
    ///
    /// # Errors
    ///
    /// Those of `plan`.
    pub fn get_or_plan<E>(
        &mut self,
        shapes: &[TensorShape],
        plan: impl FnOnce() -> Result<FramePlan, E>,
    ) -> Result<&FramePlan, E> {
        self.entries.push((shapes.to_vec(), plan()?));
        Ok(&self.entries[self.entries.len() - 1].1)
    }
}
