// Origin: b2efdcb23438fb5102f036b32f33c7e387dad7bdcd447d1fec386e71d7aa4416
// Origin: 366ddaa1b06f6d2bf96c074eba2da6cd8ec1ccbeee0a6e307f5daa49a7dcf5ca
//! The plan of memory of a batch (026 FR-123, `contracts/graph-runtime.md`, «Ejecución»), from the original's memory
//! pattern (`mem_pattern.h`) and its planner (`mem_pattern_planner.h`).
//!
//! The values of a run live in one buffer reserved from the memory of the thread before the first node runs. With the
//! shapes of the inputs of a batch, the plan replays the plan of execution ([`ExecutionPlan`]): each value that gets a
//! buffer of its own takes the best gap of the buffer that fits it, or the end of it, and gives its place back when
//! its buffer is released. The buffer of the run is the highest byte placed. A value whose size the shapes of the
//! inputs do not give (a dimension known only from the data) has no place and is reserved when it is computed.
//!
//! The original traces the allocations of the first run with a shape and keeps the pattern for the next runs with that
//! shape; here the pattern is worked out before the run, so that a batch that does not fit fails before any node runs.
//! A thread keeps the plans of the last [`PLAN_CACHE_ENTRIES`] shapes of each model ([`PlanCache`]).

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use super::sequence::{AllocKind, ExecutionPlan};
use crate::model::Graph;
use crate::tensor::{Dim, TensorShape};

/// Plans of memory a cache keeps per model and per thread.
pub const PLAN_CACHE_ENTRIES: usize = 64;

/// The place of a value in the buffer of a run (the original's `MemoryBlock`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBlock {
    /// Its first byte.
    pub offset: usize,
    /// Its bytes.
    pub size: usize,
}

impl MemoryBlock {
    fn end(self) -> usize {
        self.offset + self.size
    }
}

/// The places of the values of a run and the bytes they take together (the original's `MemoryPattern`).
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

/// Places values in one buffer as they are allocated and freed (the original's `MemPatternPlanner`, without the
/// program counters of its training build).
#[derive(Default)]
pub struct MemPatternPlanner {
    /// Every allocation traced, by value.
    allocs: Vec<(u32, MemoryBlock)>,
    /// The allocations still placed, by their index in `allocs`, in the order of their offset.
    blocks: Vec<usize>,
    buffer_size: usize,
}

impl MemPatternPlanner {
    /// A planner with nothing placed.
    #[must_use]
    pub fn new() -> MemPatternPlanner {
        MemPatternPlanner::default()
    }

    /// Places value `value` of `size` bytes in the gap that leaves the fewest bytes over, or at the end of the buffer.
    pub fn trace_allocation(&mut self, value: u32, size: usize) {
        if size == 0 {
            self.allocs.push((value, MemoryBlock { offset: 0, size: 0 }));
            return;
        }
        let mut current = 0;
        let mut waste = usize::MAX;
        let mut best = None;
        // The blocks in use are in the order of their offsets and do not overlap, so each starts at or after the end
        // of the ones before it; a block that did not would leave no gap (`size` is not 0 here).
        for &i in &self.blocks {
            let block = self.allocs[i].1;
            let gap = block.offset.saturating_sub(current);
            if gap >= size && gap - size < waste {
                waste = gap - size;
                best = Some(current);
            }
            current = current.max(block.end());
        }
        if current < self.buffer_size {
            let gap = self.buffer_size - current;
            if gap >= size && gap - size < waste {
                best = Some(current);
            }
        }
        let offset = best.unwrap_or(current);
        self.buffer_size = self.buffer_size.max(offset.saturating_add(size));
        self.allocs.push((value, MemoryBlock { offset, size }));
        // No block in use starts where the new one does: it took a gap or the end of the buffer.
        let at = self
            .blocks
            .iter()
            .position(|&i| self.allocs[i].1.offset > offset)
            .unwrap_or(self.blocks.len());
        self.blocks.insert(at, self.allocs.len() - 1);
    }

    /// Gives back the place of value `value`.
    pub fn trace_free(&mut self, value: u32) {
        if let Some(at) = self.blocks.iter().position(|&i| self.allocs[i].0 == value) {
            self.blocks.remove(at);
        }
    }

    /// The places traced and the bytes of the buffer.
    #[must_use]
    pub fn generate(&self) -> MemoryPattern {
        MemoryPattern { blocks: self.allocs.iter().copied().collect(), peak: self.buffer_size }
    }
}

/// Why a batch has no plan of memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// Not as many shapes as the graph has inputs.
    Inputs {
        /// Inputs of the graph.
        expected: usize,
        /// Shapes given.
        given: usize,
    },
    /// An input whose shape does not match the one the graph declares.
    Shape {
        /// The input, by its position among the inputs of the graph.
        input: usize,
        /// The shape the graph declares.
        declared: String,
        /// The shape of the batch.
        given: TensorShape,
    },
    /// A named dimension two inputs give different sizes.
    Dim {
        /// The name.
        name: String,
        /// The size it took first.
        first: usize,
        /// The other.
        second: usize,
    },
    /// A value whose bytes do not fit in a machine word.
    Overflow {
        /// The value.
        value: u32,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::Inputs { expected, given } => {
                write!(f, "the graph has {expected} inputs and the batch {given}")
            }
            PlanError::Shape { input, declared, given } => {
                write!(f, "input {input} has shape {given:?} and the graph declares {declared}")
            }
            PlanError::Dim { name, first, second } => {
                write!(f, "dimension '{name}' is {first} in one input and {second} in another")
            }
            PlanError::Overflow { value } => write!(f, "the bytes of value {value} overflow"),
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

    /// The values whose size is known only when they are computed, in the order they are computed.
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

/// The sizes the named dimensions take from the shapes of the inputs, which must match what the graph declares.
fn bind_dims(graph: &Graph, shapes: &[TensorShape]) -> Result<HashMap<String, usize>, PlanError> {
    if shapes.len() != graph.inputs.len() {
        return Err(PlanError::Inputs { expected: graph.inputs.len(), given: shapes.len() });
    }
    let mut bound: HashMap<String, usize> = HashMap::new();
    for (input, (&v, given)) in graph.inputs.iter().zip(shapes).enumerate() {
        let Some(declared) =
            graph.value(v).and_then(|x| x.ty.as_ref()).and_then(|t| t.shape.as_ref())
        else {
            continue;
        };
        let mismatch =
            || PlanError::Shape { input, declared: format!("{declared:?}"), given: *given };
        if declared.rank() != given.rank() {
            return Err(mismatch());
        }
        for (dim, &size) in declared.dims().iter().zip(given.dims()) {
            match dim {
                Dim::Value(d) if *d != size => return Err(mismatch()),
                Dim::Param(name) => match bound.get(name) {
                    Some(&first) if first != size => {
                        return Err(PlanError::Dim { name: name.clone(), first, second: size });
                    }
                    Some(_) => {}
                    None => {
                        bound.insert(name.clone(), size);
                    }
                },
                Dim::Value(_) | Dim::Unknown => {}
            }
        }
    }
    Ok(bound)
}

/// The bytes of value `v` once the named dimensions are bound; `None` when a dimension is known only from the data.
fn value_bytes(
    graph: &Graph,
    bound: &HashMap<String, usize>,
    v: u32,
) -> Result<Option<usize>, PlanError> {
    let Some(ty) = graph.value(v).and_then(|x| x.ty.as_ref()) else { return Ok(None) };
    let Some(shape) = &ty.shape else { return Ok(None) };
    let mut bytes = ty.dtype.size();
    for dim in shape.dims() {
        let size = match dim {
            Dim::Value(d) => *d,
            Dim::Param(name) => match bound.get(name) {
                Some(&d) => d,
                None => return Ok(None),
            },
            Dim::Unknown => return Ok(None),
        };
        bytes = bytes.checked_mul(size).ok_or(PlanError::Overflow { value: v })?;
    }
    Ok(Some(bytes))
}

/// The plan of memory of a batch whose inputs have `shapes`, for `graph` run with `plan`.
///
/// # Errors
///
/// [`PlanError`] for shapes that do not match the inputs of the graph, and for a value whose bytes overflow.
pub fn plan_memory(
    graph: &Graph,
    plan: &ExecutionPlan,
    shapes: &[TensorShape],
) -> Result<FramePlan, PlanError> {
    let bound = bind_dims(graph, shapes)?;
    let mut planner = MemPatternPlanner::new();
    let mut dynamic = Vec::new();
    let mut placed = Vec::new();
    for (step, &n) in plan.order().iter().enumerate() {
        for &v in graph.nodes[n].outputs.iter().flatten() {
            let bytes = value_bytes(graph, &bound, v)?;
            match (plan.value(v).kind, bytes) {
                (AllocKind::Allocate | AllocKind::AllocateOutput, Some(size)) => {
                    planner.trace_allocation(v, size);
                    placed.push(v);
                }
                (AllocKind::Reuse, Some(_)) if placed.contains(&plan.buffer(v)) => {}
                (AllocKind::PreExisting, _) => {}
                _ => dynamic.push(v),
            }
        }
        for &buffer in plan.released_after(step) {
            planner.trace_free(buffer);
        }
    }
    Ok(FramePlan { pattern: planner.generate(), dynamic })
}

/// The plans of the batches a thread ran a model with, the one used last first. Each thread keeps one per model and
/// shares it with no other.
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

    /// The plan of `shapes`, made with `plan` when the cache does not keep it; with [`PLAN_CACHE_ENTRIES`] plans kept,
    /// a new one takes the place of the one used longest ago.
    ///
    /// # Errors
    ///
    /// Those of `plan`; the cache keeps nothing then.
    pub fn get_or_plan<E>(
        &mut self,
        shapes: &[TensorShape],
        plan: impl FnOnce() -> Result<FramePlan, E>,
    ) -> Result<&FramePlan, E> {
        let entry = match self.entries.iter().position(|(k, _)| k == shapes) {
            Some(at) => self.entries.remove(at),
            None => (shapes.to_vec(), plan()?),
        };
        self.entries.insert(0, entry);
        self.entries.truncate(PLAN_CACHE_ENTRIES);
        Ok(&self.entries[0].1)
    }
}
