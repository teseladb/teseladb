// Origin: d40959c8c961ab2bfdcd4c98f0df97964ab61d6d008be6177134a8323288a651
// Origin: b2750b11fee2e1ff42078f9e57fd3969ee1ef917da4f7cbd214b389d776e7455
//! The transpose optimizer (026 FR-126), from the original's `TransposeOptimizer` and its transpose optimization: it
//! pushes transposes down the graph through the operators that allow it until they meet another transpose and cancel
//! or merge, or are absorbed into an operator, and it estimates before each push whether the graph gets cheaper.
//!
//! - [`api`], the graph the optimizer edits, over the [`Editor`].
//! - [`util`], permutations and axes.
//! - [`quant`], the nodes it adds and the quantization nodes it looks past.
//! - [`core`], its context, the transposing of inputs and outputs and the estimates of cost.
//! - [`handlers`], [`handlers_more`] and [`reshape`], the handlers of the standard operators.
//! - [`ort`], the extended handlers: the quantized operators of the original's own domain and those of the CPU.
//! - [`optimize`], the handler table, the pass and the repairs after it.

pub mod api;
pub mod core;
pub mod handlers;
pub mod handlers_more;
pub mod optimize;
pub mod ort;
pub mod quant;
pub mod reshape;
pub mod util;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use super::OptimizeError;
use super::graph_edit::Editor;
use super::rule::{GraphTransformer, recurse};
use crate::model::Weight;
use crate::onnx::normalize_domain;

/// The transformer of the transpose optimizer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransposeOptimizer {
    /// Whether it is the run on the nodes the CPU runs, as the original's instance of level 2; it changes the name
    /// alone, since the original's handlers and cost check of its CPU are for operators this executor lacks.
    pub cpu: bool,
    /// The version of the standard domain the model imports, which the original reads from the model
    /// (`ApiGraph::Opset("")`): a graph of contributed nodes alone still has it. `None` takes the highest version of
    /// the graph's standard nodes.
    pub opset: Option<i64>,
}

impl TransposeOptimizer {
    /// The transformer of the run before nodes are assigned to a device.
    #[must_use]
    pub fn basic() -> TransposeOptimizer {
        TransposeOptimizer { cpu: false, opset: None }
    }

    /// The transformer of the run on the nodes of the CPU.
    #[must_use]
    pub fn for_cpu() -> TransposeOptimizer {
        TransposeOptimizer { cpu: true, opset: None }
    }

    /// The same transformer for a model that imports version `opset` of the standard domain.
    #[must_use]
    pub fn with_opset(self, opset: Option<i64>) -> TransposeOptimizer {
        TransposeOptimizer { opset, ..self }
    }
}

/// The standard opset the nodes of a graph were written for; `None` when it has no node of the standard domain.
fn standard_opset(graph: &Editor) -> Option<i64> {
    graph
        .node_indices()
        .into_iter()
        .filter_map(|n| graph.node(n))
        .filter(|n| normalize_domain(&n.domain) == normalize_domain(""))
        .map(|n| n.version)
        .max()
}

impl GraphTransformer for TransposeOptimizer {
    /// The original's name: that of the instance of a device ends in the device's name.
    fn name(&self) -> &str {
        if self.cpu { "TransposeOptimizer_CPUExecutionProvider" } else { "TransposeOptimizer" }
    }

    /// The original runs it once a level: its second pass would undo what the first did on some graphs.
    fn should_only_apply_once(&self) -> bool {
        true
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        if let Some(opset) = self.opset.or_else(|| standard_opset(graph)) {
            modified = optimize::optimize(api::Api::new(graph, weights, opset), opset);
        }
        for node in graph.topological_order() {
            modified |= recurse(self, graph, weights, node, level)?;
        }
        Ok(modified)
    }
}
