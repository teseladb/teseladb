//! What types can be converted to others and what the polymorphic ones stand for, which the analysis of a statement and the
//! planner ask.

mod common;
mod generic;
mod pathway;
#[cfg(test)]
mod tests;

pub use common::*;
pub use generic::*;
pub use pathway::*;
