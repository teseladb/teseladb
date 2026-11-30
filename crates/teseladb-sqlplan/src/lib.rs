//! The plan of a SQL statement (025 FR-009): the common types, the expressions, the logical plan, the planner that
//! goes from the syntax tree to the plan and the rules that rewrite it.
//!
//! Its nodes are shared within one thread: a statement is planned by the thread that received it.
#![deny(unsafe_code)]

/// What the plan, the expressions and the rules share: values, names, schemas, errors, trees and statistics.
pub mod common;
pub mod expr_common;
