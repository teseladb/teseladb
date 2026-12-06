//! Validation, preparation, the order of execution and the memory plan of a model.
//!
//! - [`validate`], the check of a model file at load: structure, schemas, inference redone and the descriptor.
//! - [`cpu_adjust`], the CPU a model is prepared for and the turn of `i8` weights into `u8` where it needs it.
//! - [`prepare`], the preparation: a kernel per node, constant weights packed once and released when no kernel reads
//!   them, and the memory of the prepared model checked against its bound.
//! - [`memory_bound`], the bound of that memory, worked out at import for the math kernel that takes the most.

pub mod cpu_adjust;
pub mod memory_bound;
mod prepack;
pub mod prepare;
pub mod validate;

#[cfg(test)]
mod prepare_tests;
#[cfg(test)]
mod validate_tests;
