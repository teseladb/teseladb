//! The basic fusions (026 FR-126): rewrite rules and transformers that merge a few nodes into one.

mod div_mul;
mod not_where;
mod relu_clip;

pub use div_mul::DivMulFusion;
pub use not_where::NotWhereFusion;
pub use relu_clip::FuseReluClip;

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
