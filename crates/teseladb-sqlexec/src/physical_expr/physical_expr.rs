// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use crate::physical_expr::expressions::{self, Column};
use crate::physical_expr::{LexOrdering, PhysicalSortExpr, create_physical_expr};

use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::tree_node::{Transformed, TransformedResult, TreeNode};
use teseladb_sqlplan::common::{DFSchema, HashMap};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
use teseladb_sqlplan::expr::{Expr, SortExpr};
use teseladb_sqlplan::plan_err;

// Exports:
pub(crate) use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;

/// Adds the `offset` value to `Column` indices inside `expr`. This function is
/// generally used during the update of the right table schema in join operations.
pub fn add_offset_to_expr(
    expr: Rc<dyn PhysicalExpr>,
    offset: isize,
) -> Result<Rc<dyn PhysicalExpr>> {
    expr.transform_down(|e| match e.downcast_ref::<Column>() {
        Some(col) => {
            let Some(idx) = col.index().checked_add_signed(offset) else {
                return plan_err!("Column index overflow");
            };
            Ok(Transformed::yes(Rc::new(Column::new(col.name(), idx))))
        }
        None => Ok(Transformed::no(e)),
    })
    .data()
}

/// This function is similar to the `contains` method of `Vec`. It finds
/// whether `expr` is among `physical_exprs`.
pub fn physical_exprs_contains(
    physical_exprs: &[Rc<dyn PhysicalExpr>],
    expr: &Rc<dyn PhysicalExpr>,
) -> bool {
    physical_exprs.iter().any(|physical_expr| physical_expr.as_ref().eq(expr.as_ref()))
}

/// Checks whether the given physical expression slices are equal.
pub fn physical_exprs_equal(lhs: &[Rc<dyn PhysicalExpr>], rhs: &[Rc<dyn PhysicalExpr>]) -> bool {
    lhs.len() == rhs.len()
        && std::iter::zip(lhs, rhs).all(|(lhs, rhs)| lhs.as_ref().eq(rhs.as_ref()))
}

/// Checks whether the given physical expression slices are equal in the sense
/// of bags (multi-sets), disregarding their orderings.
pub fn physical_exprs_bag_equal(
    lhs: &[Rc<dyn PhysicalExpr>],
    rhs: &[Rc<dyn PhysicalExpr>],
) -> bool {
    let mut multi_set_lhs: HashMap<_, usize> =
        HashMap::with_capacity_and_hasher(lhs.len(), Default::default());
    let mut multi_set_rhs: HashMap<_, usize> =
        HashMap::with_capacity_and_hasher(rhs.len(), Default::default());
    for expr in lhs {
        *multi_set_lhs.entry(expr).or_insert(0) += 1;
    }
    for expr in rhs {
        *multi_set_rhs.entry(expr).or_insert(0) += 1;
    }
    multi_set_lhs == multi_set_rhs
}

/// Converts logical sort expressions to physical sort expressions.
///
/// This function transforms a collection of logical sort expressions into their
/// physical representation that can be used during query execution.
///
/// # Arguments
///
/// * `schema` - The schema containing column definitions.
/// * `sort_order` - A collection of logical sort expressions grouped into
///   lexicographic orderings.
///
/// # Returns
///
/// A vector of lexicographic orderings for physical execution, or an error if
/// the transformation fails.
///
/// # Examples
///
/// ```
/// // Create orderings from columns "id" and "name"
/// # use teseladb_columns::datatypes::{Schema, Field, DataType};
/// # use teseladb_sqlexec::physical_expr::create_ordering;
/// # use teseladb_sqlplan::common::Column;
/// # use teseladb_sqlplan::expr::{Expr, SortExpr};
/// #
/// // Create a schema with two fields
/// let schema = Schema::new(vec![
///     Field::new("id", DataType::Int32, false),
///     Field::new("name", DataType::Utf8, false),
/// ]);
///
/// let sort_exprs = vec![
///     vec![SortExpr {
///         expr: Expr::Column(Column::new(Some("t"), "id")),
///         asc: true,
///         nulls_first: false,
///     }],
///     vec![SortExpr {
///         expr: Expr::Column(Column::new(Some("t"), "name")),
///         asc: false,
///         nulls_first: true,
///     }],
/// ];
/// let result = create_ordering(&schema, &sort_exprs).unwrap();
/// ```
pub fn create_ordering(schema: &Schema, sort_order: &[Vec<SortExpr>]) -> Result<Vec<LexOrdering>> {
    let mut all_sort_orders = Vec::with_capacity(sort_order.len());

    for (group_idx, exprs) in sort_order.iter().enumerate() {
        // Construct PhysicalSortExpr objects from Expr objects:
        let mut sort_exprs = Vec::with_capacity(exprs.len());
        for (expr_idx, sort) in exprs.iter().enumerate() {
            match &sort.expr {
                Expr::Column(col) => match expressions::col(&col.name, schema) {
                    Ok(expr) => {
                        let opts = SortOptions::new(!sort.asc, sort.nulls_first);
                        sort_exprs.push(PhysicalSortExpr::new(expr, opts));
                    }
                    // Cannot find expression in the projected_schema, stop iterating
                    // since rest of the orderings are violated
                    Err(_) => break,
                },
                expr => {
                    return plan_err!(
                        "Expected single column reference in sort_order[{}][{}], got {}",
                        group_idx,
                        expr_idx,
                        expr
                    );
                }
            }
        }
        all_sort_orders.extend(LexOrdering::new(sort_exprs));
    }
    Ok(all_sort_orders)
}

/// Creates a vector of [LexOrdering] from a vector of logical expression
pub fn create_lex_ordering(
    schema: &SchemaRef,
    sort_order: &[Vec<SortExpr>],
    execution_props: &ExecutionProps,
) -> Result<Vec<LexOrdering>> {
    // Try the fast path that only supports column references first
    // This avoids creating a DFSchema
    if let Ok(ordering) = create_ordering(schema, sort_order) {
        return Ok(ordering);
    }

    let df_schema = DFSchema::try_from(Rc::clone(schema))?;

    let mut all_sort_orders = Vec::with_capacity(sort_order.len());

    for exprs in sort_order.iter() {
        all_sort_orders.extend(LexOrdering::new(create_physical_sort_exprs(
            exprs,
            &df_schema,
            execution_props,
            &PhysicalPlanningContext::default(),
        )?));
    }
    Ok(all_sort_orders)
}

/// Create a physical sort expression from a logical expression
///
/// See [`create_physical_expr`] for details on the `planning_ctx` argument.
pub fn create_physical_sort_expr(
    e: &SortExpr,
    input_dfschema: &DFSchema,
    execution_props: &ExecutionProps,
    planning_ctx: &PhysicalPlanningContext,
) -> Result<PhysicalSortExpr> {
    create_physical_expr(&e.expr, input_dfschema, execution_props, planning_ctx).map(|expr| {
        let options = SortOptions::new(!e.asc, e.nulls_first);
        PhysicalSortExpr::new(expr, options)
    })
}

/// Create vector of physical sort expression from a vector of logical expression
///
/// See [`create_physical_expr`] for details on the `planning_ctx` argument.
pub fn create_physical_sort_exprs(
    exprs: &[SortExpr],
    input_dfschema: &DFSchema,
    execution_props: &ExecutionProps,
    planning_ctx: &PhysicalPlanningContext,
) -> Result<Vec<PhysicalSortExpr>> {
    exprs
        .iter()
        .map(|e| create_physical_sort_expr(e, input_dfschema, execution_props, planning_ctx))
        .collect()
}

/// The sort expressions with the index of each column they name moved by `offset`.
pub fn add_offset_to_physical_sort_exprs(
    sort_exprs: impl IntoIterator<Item = PhysicalSortExpr>,
    offset: isize,
) -> Result<Vec<PhysicalSortExpr>> {
    sort_exprs
        .into_iter()
        .map(|mut sort_expr| {
            sort_expr.expr = add_offset_to_expr(sort_expr.expr, offset)?;
            Ok(sort_expr)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::physical_expr::expressions::{BinaryExpr, Literal, UnKnownColumn};
    use crate::physical_expr::physical_expr::{
        physical_exprs_bag_equal, physical_exprs_contains, physical_exprs_equal,
    };
    use teseladb_sqlplan::physical_common::physical_expr::is_volatile;

    use std::fmt;
    use teseladb_columns::datatypes::DataType;
    use teseladb_columns::record_batch::RecordBatch;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::ColumnarValue;
    use teseladb_sqlplan::expr::Operator;

    #[test]
    fn test_physical_exprs_contains() {
        let lit_true =
            Rc::new(Literal::new(ScalarValue::Boolean(Some(true)))) as Rc<dyn PhysicalExpr>;
        let lit_false =
            Rc::new(Literal::new(ScalarValue::Boolean(Some(false)))) as Rc<dyn PhysicalExpr>;
        let lit4 = Rc::new(Literal::new(ScalarValue::Int32(Some(4)))) as Rc<dyn PhysicalExpr>;
        let lit2 = Rc::new(Literal::new(ScalarValue::Int32(Some(2)))) as Rc<dyn PhysicalExpr>;
        let lit1 = Rc::new(Literal::new(ScalarValue::Int32(Some(1)))) as Rc<dyn PhysicalExpr>;
        let col_a_expr = Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>;
        let col_b_expr = Rc::new(Column::new("b", 1)) as Rc<dyn PhysicalExpr>;
        let col_c_expr = Rc::new(Column::new("c", 2)) as Rc<dyn PhysicalExpr>;

        // lit(true), lit(false), lit(4), lit(2), Col(a), Col(b)
        let physical_exprs: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::clone(&lit_true),
            Rc::clone(&lit_false),
            Rc::clone(&lit4),
            Rc::clone(&lit2),
            Rc::clone(&col_a_expr),
            Rc::clone(&col_b_expr),
        ];
        // below expressions are inside physical_exprs
        assert!(physical_exprs_contains(&physical_exprs, &lit_true));
        assert!(physical_exprs_contains(&physical_exprs, &lit2));
        assert!(physical_exprs_contains(&physical_exprs, &col_b_expr));

        // below expressions are not inside physical_exprs
        assert!(!physical_exprs_contains(&physical_exprs, &col_c_expr));
        assert!(!physical_exprs_contains(&physical_exprs, &lit1));

        let unknown = Rc::new(UnKnownColumn::new("unknown")) as Rc<dyn PhysicalExpr>;
        assert!(!physical_exprs_contains(std::slice::from_ref(&unknown), &unknown));
    }

    #[test]
    fn test_physical_exprs_equal() {
        let lit_true =
            Rc::new(Literal::new(ScalarValue::Boolean(Some(true)))) as Rc<dyn PhysicalExpr>;
        let lit_false =
            Rc::new(Literal::new(ScalarValue::Boolean(Some(false)))) as Rc<dyn PhysicalExpr>;
        let lit1 = Rc::new(Literal::new(ScalarValue::Int32(Some(1)))) as Rc<dyn PhysicalExpr>;
        let lit2 = Rc::new(Literal::new(ScalarValue::Int32(Some(2)))) as Rc<dyn PhysicalExpr>;
        let col_b_expr = Rc::new(Column::new("b", 1)) as Rc<dyn PhysicalExpr>;

        let vec1 = vec![Rc::clone(&lit_true), Rc::clone(&lit_false)];
        let vec2 = vec![Rc::clone(&lit_true), Rc::clone(&col_b_expr)];
        let vec3 = vec![Rc::clone(&lit2), Rc::clone(&lit1)];
        let vec4 = vec![Rc::clone(&lit_true), Rc::clone(&lit_false)];

        // these vectors are same
        assert!(physical_exprs_equal(&vec1, &vec1));
        assert!(physical_exprs_equal(&vec1, &vec4));
        assert!(physical_exprs_bag_equal(&vec1, &vec1));
        assert!(physical_exprs_bag_equal(&vec1, &vec4));

        // these vectors are different
        assert!(!physical_exprs_equal(&vec1, &vec2));
        assert!(!physical_exprs_equal(&vec1, &vec3));
        assert!(!physical_exprs_bag_equal(&vec1, &vec2));
        assert!(!physical_exprs_bag_equal(&vec1, &vec3));

        let unknown = Rc::new(UnKnownColumn::new("unknown")) as Rc<dyn PhysicalExpr>;
        assert!(!physical_exprs_equal(
            std::slice::from_ref(&unknown),
            std::slice::from_ref(&unknown)
        ));
    }

    #[test]
    fn test_physical_exprs_set_equal() {
        let list1: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("b", 1)),
        ];
        let list2: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("a", 0)),
        ];
        assert!(!physical_exprs_bag_equal(list1.as_slice(), list2.as_slice()));
        assert!(!physical_exprs_bag_equal(list2.as_slice(), list1.as_slice()));
        assert!(!physical_exprs_equal(list1.as_slice(), list2.as_slice()));
        assert!(!physical_exprs_equal(list2.as_slice(), list1.as_slice()));

        let list3: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("c", 2)),
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("b", 1)),
        ];
        let list4: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("c", 2)),
            Rc::new(Column::new("a", 0)),
        ];
        assert!(physical_exprs_bag_equal(list3.as_slice(), list4.as_slice()));
        assert!(physical_exprs_bag_equal(list4.as_slice(), list3.as_slice()));
        assert!(physical_exprs_bag_equal(list3.as_slice(), list3.as_slice()));
        assert!(physical_exprs_bag_equal(list4.as_slice(), list4.as_slice()));
        assert!(!physical_exprs_equal(list3.as_slice(), list4.as_slice()));
        assert!(!physical_exprs_equal(list4.as_slice(), list3.as_slice()));
        assert!(physical_exprs_bag_equal(list3.as_slice(), list3.as_slice()));
        assert!(physical_exprs_bag_equal(list4.as_slice(), list4.as_slice()));
    }

    #[test]
    fn test_is_volatile_default_behavior() {
        // Test that default PhysicalExpr implementations are not volatile
        let literal = Rc::new(Literal::new(ScalarValue::Int32(Some(42)))) as Rc<dyn PhysicalExpr>;
        let column = Rc::new(Column::new("test", 0)) as Rc<dyn PhysicalExpr>;

        // Test is_volatile_node() - should return false by default
        assert!(!literal.is_volatile_node());
        assert!(!column.is_volatile_node());

        // Test is_volatile() - should return false for non-volatile expressions
        assert!(!is_volatile(&literal));
        assert!(!is_volatile(&column));
    }

    /// Mock volatile PhysicalExpr for testing purposes
    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct MockVolatileExpr {
        volatile: bool,
    }

    impl MockVolatileExpr {
        fn new(volatile: bool) -> Self {
            Self { volatile }
        }
    }

    impl fmt::Display for MockVolatileExpr {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "MockVolatile({})", self.volatile)
        }
    }

    impl PhysicalExpr for MockVolatileExpr {
        fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
            Ok(DataType::Boolean)
        }

        fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
            Ok(false)
        }

        fn evaluate(&self, _batch: &RecordBatch) -> Result<ColumnarValue> {
            Ok(ColumnarValue::Scalar(ScalarValue::Boolean(Some(self.volatile))))
        }

        fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
            vec![]
        }

        fn with_new_children(
            self: Rc<Self>,
            _children: Vec<Rc<dyn PhysicalExpr>>,
        ) -> Result<Rc<dyn PhysicalExpr>> {
            Ok(self)
        }

        fn is_volatile_node(&self) -> bool {
            self.volatile
        }

        fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "mock_volatile({})", self.volatile)
        }
    }

    #[test]
    fn test_nested_expression_volatility() {
        // Test that is_volatile() recursively detects volatility in expression trees

        // Create a volatile mock expression
        let volatile_expr = Rc::new(MockVolatileExpr::new(true)) as Rc<dyn PhysicalExpr>;
        assert!(volatile_expr.is_volatile_node());
        assert!(is_volatile(&volatile_expr));

        // Create a non-volatile mock expression
        let stable_expr = Rc::new(MockVolatileExpr::new(false)) as Rc<dyn PhysicalExpr>;
        assert!(!stable_expr.is_volatile_node());
        assert!(!is_volatile(&stable_expr));

        // Create a literal (non-volatile)
        let literal = Rc::new(Literal::new(ScalarValue::Int32(Some(42)))) as Rc<dyn PhysicalExpr>;
        assert!(!literal.is_volatile_node());
        assert!(!is_volatile(&literal));

        // Test composite expression: volatile_expr AND literal
        // The BinaryExpr itself is not volatile, but contains a volatile child
        let composite_expr =
            Rc::new(BinaryExpr::new(Rc::clone(&volatile_expr), Operator::And, Rc::clone(&literal)))
                as Rc<dyn PhysicalExpr>;

        assert!(!composite_expr.is_volatile_node()); // BinaryExpr itself is not volatile
        assert!(is_volatile(&composite_expr)); // But it contains a volatile child

        // Test composite expression with all non-volatile children
        let stable_composite =
            Rc::new(BinaryExpr::new(Rc::clone(&stable_expr), Operator::And, Rc::clone(&literal)))
                as Rc<dyn PhysicalExpr>;

        assert!(!stable_composite.is_volatile_node());
        assert!(!is_volatile(&stable_composite)); // No volatile children
    }
}
