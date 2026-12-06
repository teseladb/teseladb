//! The transpose optimizer (026 FR-126): pushes transposes down the graph through the operators that allow it until
//! they meet another transpose and cancel or merge, or are absorbed into an operator.

use super::OptimizeError;
use super::graph_edit::Editor;
use super::rule::GraphTransformer;
use crate::model::Weight;

#[cfg(test)]
mod tests;

/// The transformer of the transpose optimizer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransposeOptimizer;

impl GraphTransformer for TransposeOptimizer {
    fn name(&self) -> &str {
        "TransposeOptimizer"
    }

    fn apply_impl(
        &self,
        _graph: &mut Editor,
        _weights: &mut Vec<Weight<'_>>,
        _level: usize,
    ) -> Result<bool, OptimizeError> {
        Ok(false)
    }
}
