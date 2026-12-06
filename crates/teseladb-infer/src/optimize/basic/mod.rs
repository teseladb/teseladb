//! The basic optimizers of the original (026 FR-126): they remove, fold and fuse nodes with no regard to the CPU.
//!
//! - [`elimination`], the optimizers that remove nodes that change nothing, and equal weights and subexpressions.

pub mod elimination;

#[cfg(test)]
mod elimination_tests;
