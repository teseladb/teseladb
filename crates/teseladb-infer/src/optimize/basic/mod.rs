//! The basic optimizers of the original (026 FR-126): they remove, fold and fuse nodes with no regard to the CPU.
//!
//! - [`constant_folding`], the folding of nodes whose inputs are constants into weights.
//! - [`elimination`], the optimizers that remove nodes that change nothing, and equal weights and subexpressions.

pub mod constant_folding;
pub mod elimination;
mod inline_if;

#[cfg(test)]
mod constant_folding_tests;
#[cfg(test)]
mod elimination_tests;
#[cfg(test)]
mod test_kernels;
