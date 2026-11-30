//! The kernels that compute over arrays (025 FR-010). Each module is one crate of the original, but `numfmt`, which is the node's.

pub mod arith;
pub mod cast;
pub mod cmp;
pub mod numfmt;
pub mod ord;
pub mod select;
pub mod string;
