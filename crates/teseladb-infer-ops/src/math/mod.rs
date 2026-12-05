//! Elementwise and linear algebra operators.
//!
//! - [`unary`], the element-wise operators of one input.
//! - [`binary`], the element-wise operators of two and of several inputs, with broadcasting.
//! - [`linalg`], the products of matrices and tensors and the determinant.

pub mod binary;
pub mod linalg;
pub mod unary;
