// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Constant expression evaluation for the physical expression simplifier

use std::rc::Rc;

use teseladb_columns::array::new_null_array;
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Operator, simplify::REGEX_PLANNING_SIZE_LIMIT_BYTES};
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::internal_error;

use crate::physical_expr::expressions::{BinaryExpr, Column, Literal};
use crate::physical_expr::{PhysicalExpr, ScalarFunctionExpr};

/// Simplify expressions that consist only of literals by evaluating them.
///
/// This function checks if all children of the given expression are literals.
/// If so, it evaluates the expression against a dummy RecordBatch and returns
/// the result as a new Literal.
///
/// # Example transformations
/// - `1 + 2` -> `3`
/// - `(1 + 2) * 3` -> `9` (with bottom-up traversal)
/// - `'hello' || ' world'` -> `'hello world'`
#[deprecated(
    since = "53.0.0",
    note = "This function will be removed in a future release in favor of a private implementation that depends on other implementation details. Please open an issue if you have a use case for keeping it."
)]
pub fn simplify_const_expr(
    expr: Rc<dyn PhysicalExpr>,
) -> Result<Transformed<Rc<dyn PhysicalExpr>>> {
    let batch = &create_dummy_batch()?;
    // If expr is already a const literal or can't be evaluated into one.
    if expr.is::<Literal>()
        || (!can_evaluate_as_constant(&expr))
        || (!should_evaluate_const_expr(&expr))
    {
        return Ok(Transformed::no(expr));
    }

    // Evaluate the expression
    match expr.evaluate(batch) {
        Ok(ColumnarValue::Scalar(scalar)) => Ok(Transformed::yes(Rc::new(Literal::new(scalar)))),
        Ok(ColumnarValue::Array(arr)) if arr.len() == 1 => {
            // Some operations return an array even for scalar inputs
            let scalar = ScalarValue::try_from_array(&arr, 0)?;
            Ok(Transformed::yes(Rc::new(Literal::new(scalar))))
        }
        Ok(_) => {
            // Unexpected result - keep original expression
            Ok(Transformed::no(expr))
        }
        Err(_) => {
            // On error, keep original expression
            // The expression might succeed at runtime due to short-circuit evaluation
            // or other runtime conditions
            Ok(Transformed::no(expr))
        }
    }
}

/// Simplify expressions whose immediate children are all literals.
///
/// This function only checks the direct children of the expression,
/// not the entire subtree. It is designed to be used with bottom-up tree
/// traversal, where children are simplified before parents.
///
/// # Example transformations
/// - `1 + 2` -> `3`
/// - `(1 + 2) * 3` -> `9` (with bottom-up traversal, inner expr simplified first)
/// - `'hello' || ' world'` -> `'hello world'`
pub(crate) fn simplify_const_expr_immediate(
    expr: Rc<dyn PhysicalExpr>,
    batch: &RecordBatch,
) -> Result<Transformed<Rc<dyn PhysicalExpr>>> {
    // Already a literal - nothing to do
    if expr.is::<Literal>() {
        return Ok(Transformed::no(expr));
    }

    // Column references cannot be evaluated at plan time
    if expr.is::<Column>() {
        return Ok(Transformed::no(expr));
    }

    // Volatile nodes cannot be evaluated at plan time
    if expr.is_volatile_node() {
        return Ok(Transformed::no(expr));
    }

    // Since transform visits bottom-up, children have already been simplified.
    // If all children are now Literals, this node can be const-evaluated.
    // This is O(k) where k = number of children, instead of O(subtree).
    //
    // Leaf nodes (zero children) are rejected here. Const-folding is only
    // sound for a node whose value is fully determined by its child literals;
    // a leaf has no children, so there is nothing to derive constness from.
    // The known leaves that are constant (`Literal`) or known-non-constant
    // (`Column`, volatile) are handled by the dedicated checks above. Any
    // other leaf is opaque to the simplifier and must be preserved as-is,
    // otherwise `all` over an empty child list would vacuously hold and the
    // node would be evaluated against the dummy batch, producing a value
    // unrelated to its real runtime semantics.
    let children = expr.children();
    if children.is_empty() || !children.iter().all(|c| c.is::<Literal>()) {
        return Ok(Transformed::no(expr));
    }

    if !should_evaluate_const_expr(&expr) {
        return Ok(Transformed::no(expr));
    }

    // Evaluate the expression
    match expr.evaluate(batch) {
        Ok(ColumnarValue::Scalar(scalar)) => Ok(Transformed::yes(Rc::new(Literal::new(scalar)))),
        Ok(ColumnarValue::Array(arr)) if arr.len() == 1 => {
            // Some operations return an array even for scalar inputs
            let scalar = ScalarValue::try_from_array(&arr, 0)?;
            Ok(Transformed::yes(Rc::new(Literal::new(scalar))))
        }
        Ok(_) => {
            // Unexpected result - keep original expression
            Ok(Transformed::no(expr))
        }
        Err(_) => {
            // On error, keep original expression
            // The expression might succeed at runtime due to short-circuit evaluation
            // or other runtime conditions
            Ok(Transformed::no(expr))
        }
    }
}

/// Create a 1-row dummy RecordBatch for evaluating constant expressions.
///
/// The batch is never actually accessed for data - it's just needed because
/// the PhysicalExpr::evaluate API requires a RecordBatch. For expressions
/// that only contain literals, the batch content is irrelevant.
///
/// This is the same approach used in the logical expression `ConstEvaluator`.
pub(crate) fn create_dummy_batch() -> Result<RecordBatch> {
    // RecordBatch requires at least one column. A batch is not shared between threads, so each folding makes
    // its own: one null column of one row.
    let dummy_schema = Rc::new(Schema::new(vec![Field::new("_", DataType::Null, true)]));
    let col = new_null_array(&DataType::Null, 1);
    RecordBatch::try_new(dummy_schema, vec![col]).map_err(|e| {
        internal_error!("Failed to create dummy batch for constant expression evaluation: {e}")
    })
}

fn can_evaluate_as_constant(expr: &Rc<dyn PhysicalExpr>) -> bool {
    let mut can_evaluate = true;

    expr.apply(|e| {
        if e.is::<Column>() || e.is_volatile_node() {
            can_evaluate = false;
            Ok(TreeNodeRecursion::Stop)
        } else {
            Ok(TreeNodeRecursion::Continue)
        }
    })
    .expect("apply should not fail");

    can_evaluate
}

fn should_evaluate_const_expr(expr: &Rc<dyn PhysicalExpr>) -> bool {
    if let Some(function) = expr.downcast_ref::<ScalarFunctionExpr>() {
        let Some(args) = function
            .args()
            .iter()
            .map(|arg| arg.downcast_ref::<Literal>().map(Literal::value))
            .collect::<Option<Vec<_>>>()
        else {
            return true;
        };
        return function.fun().should_evaluate_const(&args);
    }

    let Some(binary) = expr.downcast_ref::<BinaryExpr>() else {
        return true;
    };
    if !matches!(
        binary.op(),
        Operator::RegexMatch
            | Operator::RegexNotMatch
            | Operator::RegexIMatch
            | Operator::RegexNotIMatch
    ) {
        return true;
    }
    let Some(pattern) = binary.right().downcast_ref::<Literal>() else {
        return true;
    };
    let Some(pattern) = pattern.value().try_as_str().flatten() else {
        return true;
    };
    // The regular expressions are the node's engine (FR-012), which does not unroll counted repetitions: only a
    // pattern longer than the engine takes, or than the planning budget, is left for the execution, which reports
    // it.
    pattern.len() <= teseladb_mql::regex::MAX_PATTERN_LEN.min(REGEX_PLANNING_SIZE_LIMIT_BYTES)
}

/// Check if this expression has any column references.
#[deprecated(
    since = "53.0.0",
    note = "This function isn't used internally and is trivial to implement, therefore it will be removed in a future release."
)]
pub fn has_column_references(expr: &Rc<dyn PhysicalExpr>) -> bool {
    let mut has_columns = false;
    expr.apply(|expr| {
        if expr.downcast_ref::<Column>().is_some() {
            has_columns = true;
            Ok(TreeNodeRecursion::Stop)
        } else {
            Ok(TreeNodeRecursion::Continue)
        }
    })
    .expect("apply should not fail");
    has_columns
}
