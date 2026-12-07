//! Graph optimizers: basic, extended and those of quantization (026 FR-126).
//!
//! - [`graph_edit`], the editing of a graph: removing, replacing and fusing nodes, and the weights of the graph.
//! - [`rule`], graph transformers, rewrite rules and the transformer that runs rules node by node.
//! - [`selector_action`], selectors of groups of nodes and the actions that rewrite them.
//! - [`node_unit`], a node or a group of a node with its quantize and dequantize nodes, seen as one operation.
//! - [`qdq`], the optimizers of quantization.
//! - [`pipeline`], the levels of optimizers in the original's order and the manager that runs them.

pub mod basic;
pub mod extended;
pub mod graph_edit;
pub mod node_unit;
pub mod pipeline;
pub mod qdq;
pub mod rule;
pub mod selector_action;
pub mod transpose;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod mutation_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod pipeline_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;

use std::fmt;

/// A rewrite of a graph that cannot be done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptimizeError {
    /// The optimizer or the step.
    pub what: String,
    /// Why.
    pub message: String,
}

impl OptimizeError {
    /// The error of `what` and why.
    #[must_use]
    pub fn new(what: &str, message: &str) -> OptimizeError {
        OptimizeError { what: what.to_string(), message: message.to_string() }
    }
}

impl fmt::Display for OptimizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.what, self.message)
    }
}

impl std::error::Error for OptimizeError {}
