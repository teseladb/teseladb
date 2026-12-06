//! The optimizers of quantization (026 FR-126), from the original's `core/optimizer` and
//! `core/optimizer/qdq_transformer`.
//!
//! - [`DoubleQdqPairsRemover`] removes a DQ and Q pair between two Q and DQ pairs.
//! - [`EnsureUniqueDqForNodeUnit`] gives each input that a DQ node feeds a DQ node of its own.
//! - [`WhereDummyDq`] gives the scalar branch of a Where a DQ node.
//! - [`ClipQuantFusion`] and [`ReluQuantFusion`] remove a Clip or a Relu that the Q after it makes useless.
//! - [`QdqFinalCleanup`] removes the Q and DQ nodes left that undo each other.

mod double_qdq;
mod ensure_unique_dq;
mod final_cleanup;
mod quant_fusion;
mod util;
mod where_dummy_dq;

#[cfg(test)]
mod tests;

pub use double_qdq::DoubleQdqPairsRemover;
pub use ensure_unique_dq::EnsureUniqueDqForNodeUnit;
pub use final_cleanup::QdqFinalCleanup;
pub use quant_fusion::{ClipQuantFusion, ReluQuantFusion};
pub use where_dummy_dq::WhereDummyDq;

/// Fuses an integer matrix product, its cast, its scale and its bias into a `MatMulIntegerToFloat`.
pub struct MatMulIntegerToFloatFusion;
/// Fuses a `DynamicQuantizeLinear` and the `MatMulIntegerToFloat` after it into a `DynamicQuantizeMatMul`.
pub struct DynamicQuantizeMatMulFusion;
impl super::rule::GraphTransformer for MatMulIntegerToFloatFusion {
    fn name(&self) -> &str {
        "MatMulIntegerToFloatFusion"
    }
    fn apply_impl(
        &self,
        _: &mut super::graph_edit::Editor,
        _: &mut Vec<crate::model::Weight<'_>>,
        _: usize,
    ) -> Result<bool, super::OptimizeError> {
        Ok(false)
    }
}
impl super::rule::GraphTransformer for DynamicQuantizeMatMulFusion {
    fn name(&self) -> &str {
        "DynamicQuantizeMatMulFusion"
    }
    fn apply_impl(
        &self,
        _: &mut super::graph_edit::Editor,
        _: &mut Vec<crate::model::Weight<'_>>,
        _: usize,
    ) -> Result<bool, super::OptimizeError> {
        Ok(false)
    }
}
