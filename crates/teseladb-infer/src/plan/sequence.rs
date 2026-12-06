//! The plan of execution of a graph (026 FR-123): the order of its nodes, the life of each value and the buffers
//! values share.

use crate::model::Graph;

/// How a value gets its buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocKind {
    /// The caller's or the model's: an input of the graph, a weight or a value of the graph around it.
    PreExisting,
    /// A buffer of its own.
    Allocate,
    /// A buffer of its own that outlives the run: an output of the graph.
    AllocateOutput,
    /// The buffer of a value that is dead when it is computed.
    Reuse,
}

/// The plan of one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValuePlan {
    /// How it gets its buffer.
    pub kind: AllocKind,
    /// The value whose buffer it uses: itself unless it reuses another's.
    pub reused_buffer: u32,
    /// The step that computes it; `None` for a value no node computes.
    pub produced_at: Option<usize>,
    /// The last step that reads it; `None` for a value no node reads.
    pub last_read: Option<usize>,
}

/// The plan of execution of a graph.
pub struct ExecutionPlan {
    order: Vec<usize>,
    values: Vec<ValuePlan>,
    releases: Vec<Vec<u32>>,
}

impl ExecutionPlan {
    /// The plan of `graph`.
    #[must_use]
    pub fn new(graph: &Graph) -> ExecutionPlan {
        let _ = graph;
        ExecutionPlan { order: Vec::new(), values: Vec::new(), releases: Vec::new() }
    }

    /// The nodes by index, in the order they run.
    #[must_use]
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// The plan of value `v`.
    ///
    /// # Panics
    ///
    /// For a value that is not one of the graph's.
    #[must_use]
    pub fn value(&self, v: u32) -> &ValuePlan {
        &self.values[v as usize]
    }

    /// The value whose buffer `v` uses.
    #[must_use]
    pub fn buffer(&self, v: u32) -> u32 {
        self.values.get(v as usize).map_or(v, |p| p.reused_buffer)
    }

    /// The buffers, by the value that owns them, released after step `step`.
    #[must_use]
    pub fn released_after(&self, step: usize) -> &[u32] {
        self.releases.get(step).map_or(&[], Vec::as_slice)
    }
}
