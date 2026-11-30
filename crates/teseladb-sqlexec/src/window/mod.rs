//! The window functions (025 FR-051): their expressions and the operator that evaluates them over the partitions of
//! a sorted input.

pub mod expr;
mod frame;
mod operator;
mod pick;
mod spilled;
mod stream;

pub use expr::{create_udwf_window_expr, create_window_expr};
pub use operator::WindowOperator;
