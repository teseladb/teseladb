//! The optimizers of quantization (026 FR-126), from the original's `core/optimizer` and
//! `core/optimizer/qdq_transformer`.
//!
//! - [`DoubleQdqPairsRemover`] removes a DQ and Q pair between two Q and DQ pairs.
//! - [`EnsureUniqueDqForNodeUnit`] gives each input that a DQ node feeds a DQ node of its own.
//! - [`QdqPropagationTransformer`] copies Q nodes backward and DQ nodes forward over the operators that only move
//!   data.
//! - [`QdqS8ToU8Transformer`] turns Q and DQ pairs of signed 8-bit integers, and the weights of lone DQ nodes, into
//!   unsigned ones.
//! - [`WeightBiasQuantization`] quantizes the float weight and bias of a quantized Conv, ConvTranspose or Gemm.
//! - [`WhereDummyDq`] gives the scalar branch of a Where a DQ node.
//! - [`ClipQuantFusion`] and [`ReluQuantFusion`] remove a Clip or a Relu that the Q after it makes useless.
//! - [`MatMulIntegerToFloatFusion`] and [`DynamicQuantizeMatMulFusion`] fuse an integer matrix product with the nodes
//!   around it.
//! - [`QdqSelectorActionTransformer`] replaces Q/DQ groups by the operators of quantized values that compute them,
//!   with the selectors of groups ([`NodeGroupSelector`], [`SelectorManager`]) and their actions
//!   ([`QdqReplaceAction`]).
//! - [`QdqFinalCleanup`] removes the Q and DQ nodes left that undo each other.

mod actions;
mod double_qdq;
mod ensure_unique_dq;
mod final_cleanup;
mod integer_matmul;
mod propagation;
mod quant_fusion;
mod s8_to_u8;
mod selector_action;
mod selector_kinds;
mod selector_manager;
mod selectors;
mod util;
mod weight_bias;
mod where_dummy_dq;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

pub use actions::QdqReplaceAction;
pub use double_qdq::DoubleQdqPairsRemover;
pub use ensure_unique_dq::EnsureUniqueDqForNodeUnit;
pub use final_cleanup::QdqFinalCleanup;
pub use integer_matmul::{DynamicQuantizeMatMulFusion, MatMulIntegerToFloatFusion};
pub use propagation::QdqPropagationTransformer;
pub use quant_fusion::{ClipQuantFusion, ReluQuantFusion};
pub use s8_to_u8::QdqS8ToU8Transformer;
pub use selector_action::QdqSelectorActionTransformer;
pub use selector_kinds::{
    BatchNormalizationNodeGroupSelector, ClipNodeGroupSelector, CumSumNodeGroupSelector,
    EinsumNodeGroupSelector, InstanceAndLayerNormalizationNodeGroupSelector,
    LogicalComparisonNodeGroupSelector, PadNodeGroupSelector, ReciprocalNodeGroupSelector,
    RmsNormalizationNodeGroupSelector, ScatterElementsNodeGroupSelector, TopKNodeGroupSelector,
};
pub use selector_manager::{SelectorManager, all_node_units};
pub use selectors::{
    BaseSelector, BinaryNodeGroupSelector, BuilderUpdate, ConvNodeGroupSelector,
    DropDqNodeGroupSelector, DropQdqNodeGroupSelector, GemmNodeGroupSelector,
    MatMulNodeGroupSelector, NodeGroupSelector, Selection, SplitNodeGroupSelector,
    UnaryNodeGroupSelector, VariadicNodeGroupSelector, WhereNodeGroupSelector, get_qdq_selection,
    is_clip_made_redundant_by_q,
};
pub use weight_bias::WeightBiasQuantization;
pub use where_dummy_dq::WhereDummyDq;
