// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Simplifier for Physical Expressions

use std::rc::Rc;
use teseladb_columns::datatypes::Schema;
use teseladb_sqlplan::common::{Result, tree_node::TreeNode};

use crate::physical_expr::{
    PhysicalExpr,
    simplifier::{const_evaluator::create_dummy_batch, unwrap_cast::unwrap_cast_in_comparison},
};

pub mod const_evaluator;
pub mod not;
pub mod unwrap_cast;

const MAX_LOOP_COUNT: usize = 5;

/// Simplifies physical expressions by applying various optimizations
///
/// This can be useful after adapting expressions from a table schema
/// to a file schema. For example, casts added to match the types may
/// potentially be unwrapped.
pub struct PhysicalExprSimplifier<'a> {
    schema: &'a Schema,
}

impl<'a> PhysicalExprSimplifier<'a> {
    /// Create a new physical expression simplifier
    pub fn new(schema: &'a Schema) -> Self {
        Self { schema }
    }

    /// Simplify a physical expression
    pub fn simplify(&self, expr: Rc<dyn PhysicalExpr>) -> Result<Rc<dyn PhysicalExpr>> {
        let mut current_expr = expr;
        let mut count = 0;
        let schema = self.schema;

        let batch = &create_dummy_batch()?;

        while count < MAX_LOOP_COUNT {
            count += 1;
            let result = current_expr.transform(|node| {
                #[cfg(debug_assertions)]
                let original_type = node.data_type(schema).unwrap();

                // Apply NOT expression simplification first, then unwrap cast optimization,
                // then constant expression evaluation
                #[expect(
                    deprecated,
                    reason = "`simplify_not_expr` is marked as deprecated until it's made private."
                )]
                let rewritten = not::simplify_not_expr(node, schema)?
                    .transform_data(|node| unwrap_cast_in_comparison(node, schema))?
                    .transform_data(|node| {
                        const_evaluator::simplify_const_expr_immediate(node, batch)
                    })?;

                #[cfg(debug_assertions)]
                assert_eq!(
                    rewritten.data.data_type(schema).unwrap(),
                    original_type,
                    "Simplified expression should have the same data type as the original"
                );

                Ok(rewritten)
            })?;

            if !result.transformed {
                return Ok(result.data);
            }
            current_expr = result.data;
        }
        Ok(current_expr)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use crate::physical_expr::ScalarFunctionExpr;
    use crate::physical_expr::expressions::{
        BinaryExpr, CastExpr, Literal, NotExpr, TryCastExpr, col, in_list, lit,
    };
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlfn::scalar::regex::regexp_like;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::{
        Operator, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    };
    use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;

    fn test_schema() -> Schema {
        Schema::new(vec![
            Field::new("c1", DataType::Int32, false),
            Field::new("c2", DataType::Int64, false),
            Field::new("c3", DataType::Utf8, false),
        ])
    }

    fn not_test_schema() -> Schema {
        Schema::new(vec![
            Field::new("a", DataType::Boolean, false),
            Field::new("b", DataType::Boolean, false),
            Field::new("c", DataType::Int32, false),
        ])
    }

    /// Helper function to extract a Literal from a PhysicalExpr
    fn as_literal(expr: &Rc<dyn PhysicalExpr>) -> &Literal {
        expr.downcast_ref::<Literal>().unwrap_or_else(|| panic!("Expected Literal, got: {expr}"))
    }

    /// Helper function to extract a BinaryExpr from a PhysicalExpr
    fn as_binary(expr: &Rc<dyn PhysicalExpr>) -> &BinaryExpr {
        expr.downcast_ref::<BinaryExpr>()
            .unwrap_or_else(|| panic!("Expected BinaryExpr, got: {expr}"))
    }

    /// Assert that simplifying `input` produces `expected`
    fn assert_not_simplify(
        simplifier: &PhysicalExprSimplifier,
        input: Rc<dyn PhysicalExpr>,
        expected: Rc<dyn PhysicalExpr>,
    ) {
        let result = simplifier.simplify(Rc::clone(&input)).unwrap();
        assert_eq!(
            &result, &expected,
            "Simplification should transform:\n  input: {input}\n  to:    {expected}\n  got:   {result}"
        );
    }

    #[test]
    fn test_simplify() {
        let schema = test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // Create: cast(c2 as INT32) != INT32(99)
        // c2 is Int64 → Int64→Int32 is narrowing → blocked by family gate.
        // The cast should stay.
        let column_expr = col("c2", &schema).unwrap();
        let cast_expr = Rc::new(CastExpr::new(column_expr, DataType::Int32, None));
        let literal_expr = lit(ScalarValue::Int32(Some(99)));
        let binary_expr = Rc::new(BinaryExpr::new(cast_expr, Operator::NotEq, literal_expr));

        // Apply full simplification (uses TreeNodeRewriter)
        let optimized = simplifier.simplify(binary_expr).unwrap();

        // With the family gate, Int64→Int32 is blocked and the cast remains.
        let result_binary = as_binary(&optimized);
        let result_left = result_binary.left();
        assert!(
            result_left.downcast_ref::<CastExpr>().is_some()
                || result_left.downcast_ref::<TryCastExpr>().is_some(),
            "CAST(c2 AS Int32) should remain as Int64→Int32 is narrowing"
        );
    }

    #[test]
    fn test_nested_expression_simplification() {
        let schema = test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // Create nested expression: (cast(c1 as INT64) > INT64(5)) OR (cast(c2 as INT32) <= INT32(10))
        let c1_expr = col("c1", &schema).unwrap();
        let c1_cast = Rc::new(CastExpr::new(c1_expr, DataType::Int64, None));
        let c1_literal = lit(ScalarValue::Int64(Some(5)));
        let c1_binary = Rc::new(BinaryExpr::new(c1_cast, Operator::Gt, c1_literal));

        let c2_expr = col("c2", &schema).unwrap();
        let c2_cast = Rc::new(CastExpr::new(c2_expr, DataType::Int32, None));
        let c2_literal = lit(ScalarValue::Int32(Some(10)));
        let c2_binary = Rc::new(BinaryExpr::new(c2_cast, Operator::LtEq, c2_literal));

        let or_expr = Rc::new(BinaryExpr::new(c1_binary, Operator::Or, c2_binary));

        // Apply simplification
        let optimized = simplifier.simplify(or_expr).unwrap();

        let or_binary = as_binary(&optimized);

        // Verify left side: c1 > INT32(5)  (Int32→Int64 widening, unwrapped)
        let left_binary = as_binary(or_binary.left());
        let left_left_expr = left_binary.left();
        assert!(
            left_left_expr.downcast_ref::<CastExpr>().is_none()
                && left_left_expr.downcast_ref::<TryCastExpr>().is_none()
        );
        let left_literal = as_literal(left_binary.right());
        assert_eq!(left_literal.value(), &ScalarValue::Int32(Some(5)));

        // Verify right side: CAST(c2 AS Int32) <= 10  — Int64→Int32 is
        // narrowing, blocked by the family gate, so the cast stays.
        let right_binary = as_binary(or_binary.right());
        let right_left_expr = right_binary.left();
        assert!(
            right_left_expr.downcast_ref::<CastExpr>().is_some()
                || right_left_expr.downcast_ref::<TryCastExpr>().is_some(),
            "CAST(c2 AS Int32) should remain as Int64→Int32 is narrowing"
        );
    }

    #[test]
    fn test_double_negation_elimination() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(NOT(c > 5)) -> c > 5
        let inner_expr: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::Gt,
            lit(ScalarValue::Int32(Some(5))),
        ));
        let inner_not = Rc::new(NotExpr::new(Rc::clone(&inner_expr)));
        let double_not: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(inner_not));

        let expected = inner_expr;
        assert_not_simplify(&simplifier, double_not, expected);
        Ok(())
    }

    #[test]
    fn test_not_literal() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(TRUE) -> FALSE
        let not_true = Rc::new(NotExpr::new(lit(ScalarValue::Boolean(Some(true)))));
        let expected = lit(ScalarValue::Boolean(Some(false)));
        assert_not_simplify(&simplifier, not_true, expected);

        // NOT(FALSE) -> TRUE
        let not_false = Rc::new(NotExpr::new(lit(ScalarValue::Boolean(Some(false)))));
        let expected = lit(ScalarValue::Boolean(Some(true)));
        assert_not_simplify(&simplifier, not_false, expected);

        Ok(())
    }

    #[test]
    fn test_negate_comparison() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(c = 5) -> c != 5
        let not_eq = Rc::new(NotExpr::new(Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::Eq,
            lit(ScalarValue::Int32(Some(5))),
        ))));
        let expected = Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::NotEq,
            lit(ScalarValue::Int32(Some(5))),
        ));
        assert_not_simplify(&simplifier, not_eq, expected);

        Ok(())
    }

    #[test]
    fn test_demorgans_law_and() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(a AND b) -> NOT a OR NOT b
        let and_expr =
            Rc::new(BinaryExpr::new(col("a", &schema)?, Operator::And, col("b", &schema)?));
        let not_and: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(and_expr));

        let expected: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            Rc::new(NotExpr::new(col("a", &schema)?)),
            Operator::Or,
            Rc::new(NotExpr::new(col("b", &schema)?)),
        ));
        assert_not_simplify(&simplifier, not_and, expected);

        Ok(())
    }

    #[test]
    fn test_demorgans_law_or() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(a OR b) -> NOT a AND NOT b
        let or_expr =
            Rc::new(BinaryExpr::new(col("a", &schema)?, Operator::Or, col("b", &schema)?));
        let not_or: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(or_expr));

        let expected: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            Rc::new(NotExpr::new(col("a", &schema)?)),
            Operator::And,
            Rc::new(NotExpr::new(col("b", &schema)?)),
        ));
        assert_not_simplify(&simplifier, not_or, expected);

        Ok(())
    }

    #[test]
    fn test_demorgans_with_comparison_simplification() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(c = 1 AND c = 2) -> c != 1 OR c != 2
        let eq1 = Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::Eq,
            lit(ScalarValue::Int32(Some(1))),
        ));
        let eq2 = Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::Eq,
            lit(ScalarValue::Int32(Some(2))),
        ));
        let and_expr = Rc::new(BinaryExpr::new(eq1, Operator::And, eq2));
        let not_and: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(and_expr));

        let expected: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            Rc::new(BinaryExpr::new(
                col("c", &schema)?,
                Operator::NotEq,
                lit(ScalarValue::Int32(Some(1))),
            )),
            Operator::Or,
            Rc::new(BinaryExpr::new(
                col("c", &schema)?,
                Operator::NotEq,
                lit(ScalarValue::Int32(Some(2))),
            )),
        ));
        assert_not_simplify(&simplifier, not_and, expected);

        Ok(())
    }

    #[test]
    fn test_not_of_not_and_not() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(NOT(a) AND NOT(b)) -> a OR b
        let not_a = Rc::new(NotExpr::new(col("a", &schema)?));
        let not_b = Rc::new(NotExpr::new(col("b", &schema)?));
        let and_expr = Rc::new(BinaryExpr::new(not_a, Operator::And, not_b));
        let not_and: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(and_expr));

        let expected: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(col("a", &schema)?, Operator::Or, col("b", &schema)?));
        assert_not_simplify(&simplifier, not_and, expected);

        Ok(())
    }

    #[test]
    fn test_not_in_list() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(c IN (1, 2, 3)) -> c NOT IN (1, 2, 3)
        let list = vec![
            lit(ScalarValue::Int32(Some(1))),
            lit(ScalarValue::Int32(Some(2))),
            lit(ScalarValue::Int32(Some(3))),
        ];
        let in_list_expr = in_list(col("c", &schema)?, list.clone(), &false, &schema)?;
        let not_in: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(in_list_expr));

        let expected = in_list(col("c", &schema)?, list, &true, &schema)?;
        assert_not_simplify(&simplifier, not_in, expected);

        Ok(())
    }

    #[test]
    fn test_not_not_in_list() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(c NOT IN (1, 2, 3)) -> c IN (1, 2, 3)
        let list = vec![
            lit(ScalarValue::Int32(Some(1))),
            lit(ScalarValue::Int32(Some(2))),
            lit(ScalarValue::Int32(Some(3))),
        ];
        let not_in_list_expr = in_list(col("c", &schema)?, list.clone(), &true, &schema)?;
        let not_not_in: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(not_in_list_expr));

        let expected = in_list(col("c", &schema)?, list, &false, &schema)?;
        assert_not_simplify(&simplifier, not_not_in, expected);

        Ok(())
    }

    #[test]
    fn test_double_not_in_list() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // NOT(NOT(c IN (1, 2, 3))) -> c IN (1, 2, 3)
        let list = vec![
            lit(ScalarValue::Int32(Some(1))),
            lit(ScalarValue::Int32(Some(2))),
            lit(ScalarValue::Int32(Some(3))),
        ];
        let in_list_expr = in_list(col("c", &schema)?, list.clone(), &false, &schema)?;
        let not_in = Rc::new(NotExpr::new(in_list_expr));
        let double_not: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(not_in));

        let expected = in_list(col("c", &schema)?, list, &false, &schema)?;
        assert_not_simplify(&simplifier, double_not, expected);

        Ok(())
    }

    #[test]
    fn test_deeply_nested_not() -> Result<()> {
        let schema = not_test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // Create a deeply nested NOT expression: NOT(NOT(NOT(...NOT(c > 5)...)))
        // This tests that we don't get stack overflow with many nested NOTs.
        // automatically growing the stack as needed.
        let inner_expr: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            col("c", &schema)?,
            Operator::Gt,
            lit(ScalarValue::Int32(Some(5))),
        ));

        let mut expr = Rc::clone(&inner_expr);
        // Create 200 layers of NOT to test deep recursion handling
        for _ in 0..200 {
            expr = Rc::new(NotExpr::new(expr));
        }

        // With 200 NOTs (even number), should simplify back to the original expression
        let expected = inner_expr;
        assert_not_simplify(&simplifier, Rc::clone(&expr), expected);

        // Manually dismantle the deep input expression to avoid Stack Overflow on Drop
        // If we just let `expr` go out of scope, Rust's recursive Drop will blow the stack
        // We peel off layers one by one to avoid deep recursion in Drop.
        while let Some(not_expr) = expr.downcast_ref::<NotExpr>() {
            // Clone the child (Rc increment).
            // Now child has 2 refs: one in parent, one in `child`.
            let child = Rc::clone(not_expr.arg());

            // Reassign `expr` to `child`.
            // This drops the old `expr` (Parent).
            // Parent refcount -> 0, Parent is dropped.
            // Parent drops its reference to Child.
            // Child refcount decrements 2 -> 1.
            // Child is NOT dropped recursively because we still hold it in `expr`
            expr = child;
        }

        Ok(())
    }

    #[test]
    fn test_simplify_literal_binary_expr() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // 1 + 2 -> 3
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit(1i32), Operator::Plus, lit(2i32)));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Int32(Some(3)));
    }

    #[test]
    fn test_simplify_literal_comparison() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // 5 > 3 -> true
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit(5i32), Operator::Gt, lit(3i32)));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Boolean(Some(true)));

        // 2 > 3 -> false
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit(2i32), Operator::Gt, lit(3i32)));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Boolean(Some(false)));
    }

    #[test]
    fn test_simplify_nested_literal_expr() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // (1 + 2) * 3 -> 9
        let inner: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit(1i32), Operator::Plus, lit(2i32)));
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(inner, Operator::Multiply, lit(3i32)));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Int32(Some(9)));
    }

    #[test]
    fn test_simplify_deeply_nested_literals() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // ((1 + 2) * 3) + ((4 - 1) * 2) -> 9 + 6 -> 15
        let left: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            Rc::new(BinaryExpr::new(lit(1i32), Operator::Plus, lit(2i32))),
            Operator::Multiply,
            lit(3i32),
        ));
        let right: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            Rc::new(BinaryExpr::new(lit(4i32), Operator::Minus, lit(1i32))),
            Operator::Multiply,
            lit(2i32),
        ));
        let expr: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(left, Operator::Plus, right));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Int32(Some(15)));
    }

    #[test]
    fn test_no_simplify_with_column() {
        let schema = test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // c1 + 2 should NOT be simplified (has column reference)
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(col("c1", &schema).unwrap(), Operator::Plus, lit(2i32)));
        let result = simplifier.simplify(expr).unwrap();
        // Should remain a BinaryExpr, not become a Literal
        assert!(result.downcast_ref::<BinaryExpr>().is_some());
    }

    #[test]
    fn test_partial_simplify_with_column() {
        let schema = test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // (1 + 2) + c1 should simplify the literal part: 3 + c1
        let literal_part: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit(1i32), Operator::Plus, lit(2i32)));
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(literal_part, Operator::Plus, col("c1", &schema).unwrap()));
        let result = simplifier.simplify(expr).unwrap();

        // Should be a BinaryExpr with a Literal(3) on the left
        let binary = as_binary(&result);
        let left_literal = as_literal(binary.left());
        assert_eq!(left_literal.value(), &ScalarValue::Int32(Some(3)));
    }

    /// A leaf `PhysicalExpr` that is neither a `Literal` nor a `Column`
    /// (nor volatile) must not be const-folded: it has no children to
    /// derive constness from, and evaluating it against the dummy batch
    /// produces a value unrelated to its real runtime semantics. Without
    /// the zero-children guard, `all(empty)` would vacuously hold and the
    /// node would be replaced with whatever scalar fell out of the dummy
    /// evaluation. Verify the node is left untouched.
    #[test]
    fn test_no_simplify_opaque_leaf_expr() {
        use std::fmt;
        use teseladb_columns::array::ArrayRef;
        use teseladb_columns::array::Int32Array;
        use teseladb_columns::record_batch::RecordBatch;
        use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
        use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr as PhysicalExprTrait;

        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        struct OpaqueLeaf;

        impl fmt::Display for OpaqueLeaf {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "OpaqueLeaf")
            }
        }

        impl PhysicalExprTrait for OpaqueLeaf {
            fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
                Ok(DataType::Int32)
            }
            fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
                Ok(true)
            }
            fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
                // Simulate the broken FFI Column path: when handed a dummy
                // batch, return whatever scalar happens to materialize. If
                // the simplifier ever reaches this branch for a leaf node,
                // the predicate has already been silently corrupted.
                let arr: ArrayRef = Rc::new(Int32Array::from(vec![0; batch.num_rows()]));
                Ok(ColumnarValue::Array(arr))
            }
            fn children(&self) -> Vec<&Rc<dyn PhysicalExprTrait>> {
                vec![]
            }
            fn with_new_children(
                self: Rc<Self>,
                _children: Vec<Rc<dyn PhysicalExprTrait>>,
            ) -> Result<Rc<dyn PhysicalExprTrait>> {
                Ok(self)
            }
            fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "OpaqueLeaf")
            }
        }

        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        let opaque: Rc<dyn PhysicalExpr> = Rc::new(OpaqueLeaf);
        let result = simplifier.simplify(Rc::clone(&opaque)).unwrap();

        assert!(
            result.downcast_ref::<Literal>().is_none(),
            "opaque leaf must not be rewritten to a Literal, got: {result}"
        );
        assert_eq!(&result, &opaque);
    }

    #[test]
    fn test_simplify_literal_string_concat() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        // 'hello' || ' world' -> 'hello world'
        let expr: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit("hello"), Operator::StringConcat, lit(" world")));
        let result = simplifier.simplify(expr).unwrap();
        let literal = as_literal(&result);
        assert_eq!(literal.value(), &ScalarValue::Utf8(Some("hello world".to_string())));
    }

    #[test]
    fn constants_of_other_shapes_fold_and_what_is_not_constant_stays() {
        use crate::physical_expr::expressions::IsNullExpr;

        let schema = test_schema();
        let simplifier = PhysicalExprSimplifier::new(&schema);
        // An expression of literals that is neither a function nor a binary one folds.
        let is_null: Rc<dyn PhysicalExpr> = Rc::new(IsNullExpr::new(lit(1i32)));
        let folded = simplifier.simplify(is_null).unwrap();
        assert_eq!(as_literal(&folded).value(), &ScalarValue::Boolean(Some(false)));
        // A regex against a NULL pattern folds to NULL; against a column it stays.
        let null_pattern: Rc<dyn PhysicalExpr> = Rc::new(BinaryExpr::new(
            lit("abc"),
            Operator::RegexMatch,
            lit(ScalarValue::Utf8(None)),
        ));
        let folded = simplifier.simplify(null_pattern).unwrap();
        assert!(as_literal(&folded).value().is_null(), "{folded}");
        let column_pattern: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit("abc"), Operator::RegexMatch, col("c3", &schema).unwrap()));
        let kept = simplifier.simplify(Rc::clone(&column_pattern)).unwrap();
        assert_eq!(&kept, &column_pattern);
        // NOT of a NULL boolean is left to the evaluation, which gives NULL.
        let not_null: Rc<dyn PhysicalExpr> = Rc::new(NotExpr::new(lit(ScalarValue::Boolean(None))));
        let folded = simplifier.simplify(not_null).unwrap();
        assert!(folded.downcast_ref::<Literal>().is_none_or(|l| l.value().is_null()), "{folded}");
        // A volatile function is never folded.
        #[derive(Debug, PartialEq, Eq, Hash)]
        struct Draw {
            signature: Signature,
        }
        impl ScalarUDFImpl for Draw {
            fn name(&self) -> &str {
                "draw"
            }
            fn signature(&self) -> &Signature {
                &self.signature
            }
            fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
                Ok(DataType::Int64)
            }
            fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
                Ok(ColumnarValue::Scalar(ScalarValue::Int64(Some(4))))
            }
        }
        let draw = Rc::new(
            ScalarFunctionExpr::try_new(
                Rc::new(ScalarUDF::new_from_impl(Draw {
                    signature: Signature::exact(vec![DataType::Int64], Volatility::Volatile),
                })),
                vec![lit(1i64)],
                &schema,
                Rc::new(ConfigOptions::default()),
            )
            .unwrap(),
        ) as Rc<dyn PhysicalExpr>;
        let kept = simplifier.simplify(Rc::clone(&draw)).unwrap();
        assert_eq!(&kept, &draw);
    }

    #[test]
    fn test_constant_regex_respects_planning_budget() {
        let schema = Schema::empty();
        let simplifier = PhysicalExprSimplifier::new(&schema);

        let ordinary: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit("aaaaa"), Operator::RegexMatch, lit("^a+$")));
        let result = simplifier.simplify(ordinary).unwrap();
        assert_eq!(as_literal(&result).value(), &ScalarValue::Boolean(Some(true)));

        // The node's engine does not unroll repetitions: a counted repetition compiles small and is folded.
        let counted: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit("aaaaa"), Operator::RegexMatch, lit("^a{5}$")));
        let result = simplifier.simplify(counted).unwrap();
        assert_eq!(as_literal(&result).value(), &ScalarValue::Boolean(Some(true)));

        // A pattern longer than the engine takes is left for the execution.
        let pattern = "a".repeat(teseladb_mql::regex::MAX_PATTERN_LEN + 1);
        let pattern = pattern.as_str();
        let binary: Rc<dyn PhysicalExpr> =
            Rc::new(BinaryExpr::new(lit("aaaaa"), Operator::RegexMatch, lit(pattern)));
        let result = simplifier.simplify(Rc::clone(&binary)).unwrap();
        assert_eq!(&result, &binary);

        // A regexp_like call with non-operator flags exercises the physical
        // scalar-UDF path used after literal substitution.
        let function = Rc::new(
            ScalarFunctionExpr::try_new(
                regexp_like(),
                vec![lit("aaaaa"), lit(pattern), lit("m")],
                &schema,
                Rc::new(ConfigOptions::default()),
            )
            .unwrap(),
        ) as Rc<dyn PhysicalExpr>;
        let result = simplifier.simplify(Rc::clone(&function)).unwrap();
        assert_eq!(&result, &function);

        #[derive(Debug, PartialEq, Eq, Hash)]
        struct PanickingConstHook {
            signature: Signature,
        }

        impl ScalarUDFImpl for PanickingConstHook {
            fn name(&self) -> &str {
                "panicking_const_hook"
            }

            fn signature(&self) -> &Signature {
                &self.signature
            }

            fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
                Ok(DataType::Boolean)
            }

            fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
                panic!("non-constant UDF must not be evaluated during planning")
            }

            fn should_evaluate_const(&self, _args: &[&ScalarValue]) -> bool {
                panic!("constant-evaluation hook must only inspect literal arguments")
            }
        }

        // Non-constant expressions must skip the UDF hook entirely. In
        // particular, regexp_like(column, pattern) must not compile its
        // pattern just to discover that the expression cannot be folded.
        let input_schema = test_schema();
        let non_constant = Rc::new(
            ScalarFunctionExpr::try_new(
                Rc::new(ScalarUDF::new_from_impl(PanickingConstHook {
                    signature: Signature::exact(
                        vec![DataType::Utf8, DataType::Utf8],
                        Volatility::Immutable,
                    ),
                })),
                vec![col("c3", &input_schema).unwrap(), lit(pattern)],
                &input_schema,
                Rc::new(ConfigOptions::default()),
            )
            .unwrap(),
        ) as Rc<dyn PhysicalExpr>;
        let result =
            PhysicalExprSimplifier::new(&input_schema).simplify(Rc::clone(&non_constant)).unwrap();
        assert_eq!(&result, &non_constant);
    }
}
