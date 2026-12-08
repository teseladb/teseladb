//! The basic optimizers of the original (026 FR-126): they remove, fold and fuse nodes with no regard to the CPU.
//!
//! - [`constant_folding`], the folding of nodes whose inputs are constants into weights.
//! - [`fusion`], the fusions of a few nodes into one: Div and Mul, Not and Where, Relu and Clip, a Gemm and the Sum or
//!   the Transposes around it, a Conv and the Add, Mul or BatchNormalization after it, a Pad and the Conv or pool
//!   after it, a MatMul and the BatchNormalization or Add after it, the subgraph that computes the shape of a
//!   Reshape, the Gather and Slice nodes that split a value, a Range and the Gather that reads it, and a MatMul and
//!   the Transposes before it.
//! - [`elimination`], the optimizers that remove nodes that change nothing, and equal weights and subexpressions.

pub mod constant_folding;
pub mod elimination;
pub mod fusion;
mod inline_if;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod constant_folding_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod elimination_refusals_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod elimination_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod fusion_refusals_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod gather_fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod inline_if_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod malformed_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod matmul_fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod matmul_transpose_fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pad_fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod reshape_fusion_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod test_kernels;
