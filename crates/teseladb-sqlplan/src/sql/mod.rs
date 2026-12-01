// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

//! The SQL query planner [`SqlToRel`], which creates [`LogicalPlan`]s from the [`Statement`]s of the node's parser.
//!
//! [`Statement`]: teseladb_sqlparse::ast::Statement
//! [`SqlToRel`]: planner::SqlToRel
//! [`LogicalPlan`]: crate::expr::logical_plan::LogicalPlan

mod cte;
mod expr;
pub mod height;
/// The planner: what it is given ([`planner::ContextProvider`]), its options and the context of a statement.
pub mod planner;
mod query;
mod relation;
/// The tables and views a statement names, to find them in the catalogue before it is planned.
pub mod resolve;
pub mod scope;
mod select;
mod set_expr;
mod statement;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod test_functions;
/// What the planner shares between its parts: names, values and the rewriting of `unnest`.
pub mod utils;
mod values;
