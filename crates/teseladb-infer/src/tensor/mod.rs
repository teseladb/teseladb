//! Element types, shapes and dense tensors.
//!
//! - [`dtype`], the eleven element types of `contracts/graph-runtime.md` («Tipos») and their codes in the format.
//! - [`shape`], fixed shapes of up to eight dimensions and shapes with named or unknown dimensions.
//! - [`dense`] (file `tensor.rs`), a dense tensor over borrowed bytes (the weights of a model file, never copied) or
//!   over the memory of a job, which the job reserves and gives back.
//! - [`broadcast`], the broadcasting of shapes of the format.

pub mod broadcast;
#[path = "tensor.rs"]
pub mod dense;
pub mod dtype;
pub mod shape;

pub use dense::{JobMemory, Tensor, TensorError};
pub use dtype::{DataType, Element, UnsupportedType};
pub use shape::{Dim, MAX_RANK, ShapeError, SymbolicShape, TensorShape};

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
