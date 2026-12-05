// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]
// The functions the tests write to stand for one of a user leave what no test calls unwritten.
#![cfg_attr(test, allow(clippy::unimplemented))]

//! Contains rules for rewriting [`LogicalPlan`]s
//!
//! 2. [`Optimizer`] applies [`OptimizerRule`]s to transform `LogicalPlan`s
//!    into equivalent, but more efficient plans.
//!
//! [`LogicalPlan`]: teseladb_sqlplan::expr::LogicalPlan
//! [`TypeCoercion`]: analyzer::type_coercion::TypeCoercion
pub mod analyzer;
pub mod common_subexpr_eliminate;
pub mod decorrelate;
pub mod decorrelate_lateral_join;
pub mod decorrelate_predicate_subquery;
pub mod eliminate_aggregate_distinct;
pub mod eliminate_cross_join;
pub mod eliminate_duplicated_expr;
pub mod eliminate_filter;
pub mod eliminate_group_by_constant;
pub mod eliminate_join;
pub mod eliminate_limit;
pub mod eliminate_outer_join;
pub mod evaluator;
pub mod extract_equijoin_predicate;
pub mod extract_leaf_expressions;
pub mod filter_null_join_keys;
pub mod optimize_projections;
pub mod optimize_unions;
#[expect(
    clippy::module_inception,
    reason = "the file of the optimizer keeps the name it has in the original, inside the module of the same name"
)]
pub mod optimizer;
pub mod propagate_empty_relation;
pub mod push_down_filter;
pub mod push_down_limit;
pub mod replace_distinct_aggregate;
pub mod rewrite_set_comparison;
pub mod scalar_subquery_to_join;
pub mod simplify_expressions;
pub mod single_distinct_to_groupby;
pub mod unions_to_filter;
pub mod utils;
pub mod vector_top_k;

/// What the tests of the rules share. Test code, kept under `tests/`.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "../../tests/support/optimizer/mod.rs"]
mod test;

pub use analyzer::{Analyzer, AnalyzerRule};
pub use optimizer::{ApplyOrder, Optimizer, OptimizerConfig, OptimizerContext, OptimizerRule};

pub(crate) mod join_key_set;
mod plan_signature;
