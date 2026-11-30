// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

// Backward compatibility
/// The aggregate expressions: an aggregate function over its arguments, its order and its filters.
pub mod aggregate;
pub mod expressions;
pub mod higher_order_function;
pub mod intervals;
#[expect(
    clippy::module_inception,
    reason = "the file of the physical expressions keeps the name it has in the original, inside the module of the same name"
)]
mod physical_expr;
/// From a logical expression to a physical one.
pub mod planner;
mod scalar_function;
pub mod scalar_subquery;
pub mod simplifier;
/// Splitting and joining predicates, and the guarantees a predicate gives about the literals of a column.
pub mod utils;
/// The window expressions: aggregates and window functions over a frame of the rows of a partition.
pub mod window;

// backwards compatibility
/// What a statement is run with, as the physical expressions read it.
pub mod execution_props {
    pub use teseladb_sqlplan::expr::execution_props::ExecutionProps;
    pub use teseladb_sqlplan::expr::var_provider::{VarProvider, VarType};
}

pub use aggregate::groups_accumulator::{GroupsAccumulatorAdapter, NullState};
pub use physical_expr::{
    add_offset_to_expr, add_offset_to_physical_sort_exprs, create_lex_ordering, create_ordering,
    create_physical_sort_expr, create_physical_sort_exprs, physical_exprs_bag_equal,
    physical_exprs_contains, physical_exprs_equal,
};
pub use teseladb_sqlplan::common::SplitPoint;

pub use teseladb_sqlplan::physical_common::physical_expr::{PhysicalExpr, PhysicalExprRef};
pub use teseladb_sqlplan::physical_common::sort_expr::{
    LexOrdering, LexRequirement, OrderingRequirements, PhysicalSortExpr, PhysicalSortRequirement,
};

pub use higher_order_function::HigherOrderFunctionExpr;
pub use planner::{create_physical_expr, create_physical_exprs};
pub use scalar_function::ScalarFunctionExpr;
pub use simplifier::PhysicalExprSimplifier;
pub use utils::{conjunction, conjunction_opt, split_conjunction};

// For backwards compatibility
/// A physical expression with the data a walk over its tree attaches to it.
pub mod tree_node {
    pub use teseladb_sqlplan::physical_common::tree_node::ExprContext;
}
