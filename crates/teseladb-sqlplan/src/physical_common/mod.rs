// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

//! Physical Expr Common packages This package contains high level PhysicalExpr trait

/// Comparisons and arithmetic between two values, each a column or one value for every row.
pub mod datum;
/// The physical expression: what gives a value for each row of a batch.
pub mod physical_expr;
pub mod sort_expr;
pub mod tree_node;
pub mod utils;
