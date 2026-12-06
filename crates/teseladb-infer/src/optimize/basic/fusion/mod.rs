//! The basic fusions (026 FR-126): rewrite rules and transformers that merge a few nodes into one.

mod conv_add;
mod conv_bn;
mod conv_mul;
mod div_mul;
mod float_weight;
mod gather;
mod gemm_sum;
mod gemm_transpose;
mod matmul_add;
mod matmul_bn;
mod matmul_transpose;
mod not_where;
mod pad;
mod relu_clip;
mod reshape;
mod utils;

pub use conv_add::ConvAddFusion;
pub use conv_bn::ConvBNFusion;
pub use conv_mul::ConvMulFusion;
pub use div_mul::DivMulFusion;
pub use gather::{GatherSliceToSplitFusion, GatherToSliceFusion};
pub use gemm_sum::GemmSumFusion;
pub use gemm_transpose::GemmTransposeFusion;
pub use matmul_add::MatMulAddFusion;
pub use matmul_bn::MatmulBNFusion;
pub use matmul_transpose::MatmulTransposeFusion;
pub use not_where::NotWhereFusion;
pub use pad::PadFusion;
pub use relu_clip::FuseReluClip;
pub use reshape::ReshapeFusion;

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
