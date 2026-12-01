//! The plan of a SQL statement (025 FR-009): the common types, the expressions, the logical plan, the planner that
//! goes from the syntax tree to the plan and the rules that rewrite it.
//!
//! Its nodes are shared within one thread: a statement is planned by the thread that received it.
#![deny(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

// The helpers of the tests live under `tests/` and name the crate by its name, so that the unit tests and the
// integration tests can both take them.
#[cfg(test)]
extern crate self as teseladb_sqlplan;

/// What the plan, the expressions and the rules share: values, names, schemas, errors, trees and statistics.
pub mod common;
/// The documentation of a function: what it does, how it is written and what its arguments are.
pub mod doc;
pub mod expr;
pub mod expr_common;
pub mod function_args;
/// The rules that rewrite a logical plan: the analyzer, which makes it valid, and the optimizer, which makes it
/// cheaper without changing what it gives.
pub mod optimizer;
pub mod physical_common;
/// From the syntax tree of a statement to its logical plan.
pub mod sql;
pub mod stats;
