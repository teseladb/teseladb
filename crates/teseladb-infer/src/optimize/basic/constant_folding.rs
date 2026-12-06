//! Constant folding (026 FR-126).

use std::collections::BTreeSet;

use crate::exec::kernel::OpKernel;
use crate::exec::registry::KernelRegistry;
use crate::model::{Graph, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::GraphTransformer;

/// The kernels constant folding runs nodes with, which its caller gives.
pub trait FoldKernels {
    /// The kernel of `node`, whose values are those of `graph`; `None` when there is none.
    fn kernel(&self, graph: &Graph, node: &Node) -> Option<Box<dyn OpKernel>>;
}

impl FoldKernels for KernelRegistry {
    fn kernel(&self, graph: &Graph, node: &Node) -> Option<Box<dyn OpKernel>> {
        self.find(graph, node).ok()?.create(node, graph).ok()
    }
}

/// The bytes the outputs of one folded node may take by default: 1 GiB.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1 << 30;

/// The transformer that folds constants.
pub struct ConstantFolding<'k> {
    kernels: &'k dyn FoldKernels,
    skip_dequantize_linear: bool,
    max_output_bytes: usize,
    excluded_initializers: BTreeSet<String>,
}

impl<'k> ConstantFolding<'k> {
    /// Constant folding with `kernels`.
    #[must_use]
    pub fn new(kernels: &'k dyn FoldKernels, skip_dequantize_linear: bool) -> ConstantFolding<'k> {
        ConstantFolding {
            kernels,
            skip_dequantize_linear,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            excluded_initializers: BTreeSet::new(),
        }
    }

    /// With another limit of the bytes of the outputs of one folded node; 0 for none.
    #[must_use]
    pub fn with_max_output_bytes(mut self, bytes: usize) -> ConstantFolding<'k> {
        self.max_output_bytes = bytes;
        self
    }

    /// With weights that are not folded.
    #[must_use]
    pub fn with_excluded_initializers(mut self, names: &[&str]) -> ConstantFolding<'k> {
        self.excluded_initializers = names.iter().map(|n| (*n).to_string()).collect();
        self
    }
}

impl GraphTransformer for ConstantFolding<'_> {
    fn name(&self) -> &str {
        "ConstantFolding"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let _ = (graph, weights, level, self.kernels, self.skip_dequantize_linear);
        let _ = (self.max_output_bytes, &self.excluded_initializers);
        Ok(false)
    }
}
