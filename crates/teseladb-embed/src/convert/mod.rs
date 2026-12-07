//! Conversion of the published weights into the model file.
//!
//! - [`static_table`], from the floating-point table of a static model to its int8 table, token weights and
//!   vocabulary.
//! - [`tokenizer`], from the original's `tokenizer.json` to the tokenizer the static model file carries.

pub mod bpe;
pub mod static_table;
pub mod tokenizer;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
