//! The extended optimizers of the original (026 FR-126): they fuse the subgraphs of an encoder into the operators of
//! the original's own domain.
//!
//! - [`gelu_fusion`], the Gelu subgraph of the error function into `Gelu`.
//! - [`bias_gelu_fusion`], an `Add` of a bias and its `Gelu` into `BiasGelu` or `FastGelu`.
//! - [`fast_gelu_fusion`], the Gelu subgraph of the hyperbolic tangent into `FastGelu`.
//! - [`quick_gelu_fusion`], `x * Sigmoid(alpha * x)` into `QuickGelu`.
//! - [`gelu_approximation`], `Gelu` and `BiasGelu` into `FastGelu` when the session asks for it.
//! - [`layer_norm_fusion`], the layer normalization into `LayerNormalization` and the root mean square normalization
//!   into `SimplifiedLayerNormalization`.
//! - [`skip_layer_norm_fusion`], an `Add` and its `LayerNormalization` into `SkipLayerNormalization`.
//! - [`bias_skip_layer_norm_fusion`], the `Add` of a bias into the `SkipLayerNormalization` that reads it.
//! - [`bias_softmax_fusion`], `Softmax(input + bias)` into `BiasSoftmax` on a GPU device.
//! - [`matmul_scale_fusion`], the scales by a constant around a `MatMul` into the `alpha` of `FusedMatMul`.
//! - [`gemm_activation_fusion`], a `Gemm` and its activation into `FusedGemm`.
//! - [`conv_activation_fusion`], a `Conv` and its activation into `FusedConv`.
//! - [`conv_add_act_fusion`], a `Conv`, the `Add` of a residual and its activation into `FusedConv`.
//! - [`attention_fusion`], the attention of an encoder or of a GPT model into `Attention`, and a packed attention
//!   with its projection into `MultiHeadAttention`.
//! - [`embed_layer_norm_fusion`], the embeddings of an encoder and their layer normalization into
//!   `EmbedLayerNormalization`.
//! - [`utils`], the helpers they share.

pub mod attention_fusion;
mod attention_fusion_helper;
pub mod bias_gelu_fusion;
pub mod bias_skip_layer_norm_fusion;
pub mod bias_softmax_fusion;
pub mod conv_activation_fusion;
pub mod conv_add_act_fusion;
pub mod embed_layer_norm_fusion;
pub mod fast_gelu_fusion;
pub mod gelu_approximation;
pub mod gelu_fusion;
pub mod gemm_activation_fusion;
pub mod layer_norm_fusion;
pub mod matmul_scale_fusion;
pub mod quick_gelu_fusion;
pub mod skip_layer_norm_fusion;
pub mod utils;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

pub use attention_fusion::AttentionFusion;
pub use bias_gelu_fusion::BiasGeluFusion;
pub use bias_skip_layer_norm_fusion::BiasSkipLayerNormFusion;
pub use bias_softmax_fusion::BiasSoftmaxFusion;
pub use conv_activation_fusion::ConvActivationFusion;
pub use conv_add_act_fusion::ConvAddActivationFusion;
pub use embed_layer_norm_fusion::EmbedLayerNormFusion;
pub use fast_gelu_fusion::FastGeluFusion;
pub use gelu_approximation::GeluApproximation;
pub use gelu_fusion::GeluFusion;
pub use gemm_activation_fusion::GemmActivationFusion;
pub use layer_norm_fusion::{LayerNormFusion, SimplifiedLayerNormFusion};
pub use matmul_scale_fusion::MatMulScaleFusion;
pub use quick_gelu_fusion::QuickGeluFusion;
pub use skip_layer_norm_fusion::SkipLayerNormFusion;

/// The level a transformer is registered at, as the original's `TransformerLevel`: level 1 holds the rewrites to
/// standard operators, level 2 those to the operators of the original's own domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Level 1, the basic one.
    L1,
    /// Level 2, the extended one.
    L2,
}
