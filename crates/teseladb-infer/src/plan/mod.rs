//! Validation, preparation, the order of execution and the memory plan of a model.
//!
//! - [`validate`], the check of a model file at load: structure, schemas, inference redone and the descriptor.
//! - [`cpu_adjust`], the CPU a model is prepared for and the turn of `i8` weights into `u8` where it needs it.
//! - [`prepare`], the preparation: a kernel per node, constant weights packed once and released when no kernel reads
//!   them, and the memory of the prepared model checked against its bound.
//! - [`memory_bound`], the bound of that memory, worked out at import for the math kernel that takes the most.
//! - [`sequence`], the plan of execution of a graph: the order of its nodes, the life of each value and the buffers
//!   values share.
//! - [`memory_plan`], the plan of memory of a batch: the place of each value in one buffer, worked out from the shapes
//!   of its inputs, and the cache of those plans.

pub mod cpu_adjust;
pub mod memory_bound;
pub mod memory_plan;
mod prepack;
pub mod prepare;
pub mod sequence;
pub mod validate;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod constant_inputs_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod memory_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod prepare_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod validate_tests;
