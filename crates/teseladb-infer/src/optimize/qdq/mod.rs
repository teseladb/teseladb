//! The optimizers of quantization (026 FR-126), from the original's `core/optimizer` and
//! `core/optimizer/qdq_transformer`.

#[cfg(test)]
mod tests;

use super::OptimizeError;
use super::graph_edit::Editor;
use super::rule::{GraphTransformer, RewriteRule, RuleEffect};
use crate::model::Weight;

macro_rules! transformer_stub {
    ($name:ident, $label:literal) => {
        impl GraphTransformer for $name {
            fn name(&self) -> &str {
                $label
            }
            fn apply_impl(
                &self,
                _: &mut Editor,
                _: &mut Vec<Weight<'_>>,
                _: usize,
            ) -> Result<bool, OptimizeError> {
                Ok(false)
            }
        }
    };
}

macro_rules! rule_stub {
    ($name:ident, $label:literal) => {
        impl RewriteRule for $name {
            fn name(&self) -> &str {
                $label
            }
            fn target_op_types(&self) -> &[&str] {
                &[]
            }
            fn satisfy_condition(&self, _: &Editor, _: &[Weight<'_>], _: usize) -> bool {
                false
            }
            fn apply(
                &self,
                _: &mut Editor,
                _: &mut Vec<Weight<'_>>,
                _: usize,
            ) -> Result<RuleEffect, OptimizeError> {
                Ok(RuleEffect::None)
            }
        }
    };
}

/// Removes a DQ and Q pair between two Q and DQ pairs.
pub struct DoubleQdqPairsRemover;
transformer_stub!(DoubleQdqPairsRemover, "DoubleQDQPairsRemover");

/// Gives each input of a node read from a DQ node a DQ node of its own.
pub struct EnsureUniqueDqForNodeUnit;
transformer_stub!(EnsureUniqueDqForNodeUnit, "EnsureUniqueDQForNodeUnit");

/// Removes the DQ and Q pairs, and the Q and DQ pairs when asked, that undo each other.
pub struct QdqFinalCleanup {
    /// Also the Q and DQ pairs.
    pub enable_q_dq_cleanup: bool,
}
transformer_stub!(QdqFinalCleanup, "QDQFinalCleanupTransformer");

/// Gives a Where read by a Q a DQ node on its branch of a scalar weight.
pub struct WhereDummyDq;
transformer_stub!(WhereDummyDq, "WhereDummyDq");

/// Removes a Clip whose range the Q after it already covers.
pub struct ClipQuantFusion;
rule_stub!(ClipQuantFusion, "ClipQuantRewrite");

/// Removes a Relu whose range the Q after it already covers.
pub struct ReluQuantFusion;
rule_stub!(ReluQuantFusion, "ReluQuantRewrite");
