//! The preparation of a loaded model (026 FR-121).

use std::fmt;

use super::cpu_adjust::CpuTarget;
use crate::exec::kernel::{KernelError, OpKernel};
use crate::exec::registry::{KernelLookupError, KernelRegistry};
use crate::model::{Graph, Model, Weight};
use crate::tensor::{Tensor, TensorError};

/// Why a model cannot be prepared.
#[derive(Clone, Debug, PartialEq)]
pub enum PrepareError {
    /// A node without a kernel.
    Kernel(KernelLookupError),
    /// A kernel that refuses its node.
    Create {
        /// The node.
        node: String,
        /// Why.
        error: KernelError,
    },
    /// A kernel that refuses a weight it packs.
    PrePack {
        /// The node.
        node: String,
        /// The input of the weight.
        input: usize,
        /// Why.
        error: KernelError,
    },
    /// A weight the model cannot hold.
    Weight {
        /// The tensor's index in the table.
        index: u32,
        /// Why.
        error: TensorError,
    },
    /// The prepared model takes more memory than its bound.
    OverBound {
        /// The bound the descriptor declares.
        bound: usize,
        /// What the prepared model takes.
        needed: usize,
    },
}

impl fmt::Display for PrepareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for PrepareError {}

/// A model prepared for the CPU of the node.
pub struct PreparedModel<'w> {
    model: Model,
    cpu: CpuTarget,
    kernels: Vec<Box<dyn OpKernel>>,
    constants: Vec<Option<Tensor<'w>>>,
}

impl fmt::Debug for PreparedModel<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedModel")
            .field("graph", &self.model.graph.name)
            .field("cpu", &self.cpu)
            .field("kernels", &self.kernels.len())
            .finish_non_exhaustive()
    }
}

impl<'w> PreparedModel<'w> {
    /// The graph, after the adjustments to the CPU.
    #[must_use]
    pub fn graph(&self) -> &Graph {
        &self.model.graph
    }

    /// The CPU the model is prepared for.
    #[must_use]
    pub fn cpu(&self) -> CpuTarget {
        self.cpu
    }

    /// The kernel of node `index` of the main graph.
    #[must_use]
    pub fn kernel(&self, index: usize) -> Option<&dyn OpKernel> {
        self.kernels.get(index).map(AsRef::as_ref)
    }

    /// Number of kernels.
    #[must_use]
    pub fn kernel_count(&self) -> usize {
        self.kernels.len()
    }

    /// The constant of value `value` of the main graph, while a kernel reads it.
    #[must_use]
    pub fn constant(&self, value: u32) -> Option<&Tensor<'w>> {
        self.constants.get(value as usize)?.as_ref()
    }

    /// Number of weights packed.
    #[must_use]
    pub fn prepack_count(&self) -> usize {
        0
    }

    /// The tensors of the table no kernel reads any more.
    #[must_use]
    pub fn released_weights(&self) -> &[u32] {
        &[]
    }

    /// The memory the prepared model takes.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        0
    }
}

/// Prepares `model` for `cpu`.
///
/// # Errors
///
/// [`PrepareError`].
pub fn prepare<'w>(
    model: Model,
    weights: &'w [Weight<'w>],
    registry: &KernelRegistry,
    cpu: CpuTarget,
    bound: usize,
) -> Result<PreparedModel<'w>, PrepareError> {
    let _ = (weights, registry, bound);
    Ok(PreparedModel { model, cpu, kernels: Vec::new(), constants: Vec::new() })
}
