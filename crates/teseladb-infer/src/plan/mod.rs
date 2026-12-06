//! Validation, preparation, the order of execution and the memory plan of a model.
//!
//! - [`validate`], the check of a model file at load: structure, schemas, inference redone and the descriptor.

pub mod validate;

#[cfg(test)]
mod validate_tests;
