// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! The one utility of the physical expressions the functions call: the columns an expression reads.

use std::rc::Rc;

use teseladb_sqlplan::common::HashSet;
use teseladb_sqlplan::common::tree_node::{TreeNode, TreeNodeRecursion};

use crate::physical::PhysicalExpr;
use crate::physical::expressions::Column;

/// The columns of the input `expr` reads, each once.
pub fn collect_columns(expr: &Rc<dyn PhysicalExpr>) -> HashSet<Column> {
    let mut columns = HashSet::<Column>::default();
    expr.apply(|expr| {
        // The set keeps each column once however often the expression reads it.
        if let Some(column) = expr.downcast_ref::<Column>() {
            columns.insert(column.clone());
        }
        Ok(TreeNodeRecursion::Continue)
    })
    // pre_visit always returns OK, so this will always too
    .expect("no way to return error during recursion");
    columns
}
