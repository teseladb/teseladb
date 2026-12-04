//! Conversion of the published weights into the model file.
//!
//! - [`static_table`], from the floating-point table of a static model to its int8 table, token weights and
//!   vocabulary.

pub mod static_table;

#[cfg(test)]
mod tests;
