// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

mod guarantee;
pub use guarantee::{Guarantee, LiteralGuarantee};

use std::borrow::Borrow;
use std::rc::Rc;

use crate::physical_expr::expressions::{BinaryExpr, Column};
use crate::physical_expr::{PhysicalExpr, PhysicalSortExpr};

use teseladb_columns::datatypes::Schema;
use teseladb_sqlplan::common::tree_node::{
    Transformed, TransformedResult, TreeNode, TreeNodeRecursion,
};
use teseladb_sqlplan::common::{HashMap, HashSet, Result};
use teseladb_sqlplan::expr::Operator;

/// Assume the predicate is in the form of CNF, split the predicate to a Vec of PhysicalExprs.
///
/// For example, split "a1 = a2 AND b1 <= b2 AND c1 != c2" into ["a1 = a2", "b1 <= b2", "c1 != c2"]
pub fn split_conjunction(predicate: &Rc<dyn PhysicalExpr>) -> Vec<&Rc<dyn PhysicalExpr>> {
    split_impl(Operator::And, predicate, vec![])
}

/// Create a conjunction of the given predicates.
/// If the input is empty, return a literal true.
/// If the input contains a single predicate, return the predicate.
/// Otherwise, return a conjunction of the predicates (e.g. `a AND b AND c`).
pub fn conjunction(
    predicates: impl IntoIterator<Item = Rc<dyn PhysicalExpr>>,
) -> Rc<dyn PhysicalExpr> {
    conjunction_opt(predicates).unwrap_or_else(|| crate::physical_expr::expressions::lit(true))
}

/// Create a conjunction of the given predicates.
/// If the input is empty or the return None.
/// If the input contains a single predicate, return Some(predicate).
/// Otherwise, return a Some(..) of a conjunction of the predicates (e.g. `Some(a AND b AND c)`).
pub fn conjunction_opt(
    predicates: impl IntoIterator<Item = Rc<dyn PhysicalExpr>>,
) -> Option<Rc<dyn PhysicalExpr>> {
    predicates.into_iter().fold(None, |acc, predicate| match acc {
        None => Some(predicate),
        Some(acc) => Some(Rc::new(BinaryExpr::new(acc, Operator::And, predicate))),
    })
}

/// Assume the predicate is in the form of DNF, split the predicate to a Vec of PhysicalExprs.
///
/// For example, split "a1 = a2 OR b1 <= b2 OR c1 != c2" into ["a1 = a2", "b1 <= b2", "c1 != c2"]
pub fn split_disjunction(predicate: &Rc<dyn PhysicalExpr>) -> Vec<&Rc<dyn PhysicalExpr>> {
    split_impl(Operator::Or, predicate, vec![])
}

fn split_impl<'a>(
    operator: Operator,
    predicate: &'a Rc<dyn PhysicalExpr>,
    mut exprs: Vec<&'a Rc<dyn PhysicalExpr>>,
) -> Vec<&'a Rc<dyn PhysicalExpr>> {
    match predicate.downcast_ref::<BinaryExpr>() {
        Some(binary) if binary.op() == &operator => {
            let exprs = split_impl(operator, binary.left(), exprs);
            split_impl(operator, binary.right(), exprs)
        }
        Some(_) | None => {
            exprs.push(predicate);
            exprs
        }
    }
}

/// This function maps back requirement after ProjectionExec
/// to the Executor for its input.
// Specifically, `ProjectionExec` changes index of `Column`s in the schema of its input executor.
// This function changes requirement given according to ProjectionExec schema to the requirement
// according to schema of input executor to the ProjectionExec.
// For instance, Column{"a", 0} would turn to Column{"a", 1}. Please note that this function assumes that
// name of the Column is unique. If we have a requirement such that Column{"a", 0}, Column{"a", 1}.
// This function will produce incorrect result (It will only emit single Column as a result).
pub fn map_columns_before_projection(
    parent_required: &[Rc<dyn PhysicalExpr>],
    proj_exprs: &[(Rc<dyn PhysicalExpr>, String)],
) -> Vec<Rc<dyn PhysicalExpr>> {
    if parent_required.is_empty() {
        // No need to build mapping.
        return vec![];
    }
    let column_mapping = proj_exprs
        .iter()
        .filter_map(|(expr, name)| {
            expr.downcast_ref::<Column>().map(|column| (name.clone(), column.clone()))
        })
        .collect::<HashMap<_, _>>();
    parent_required
        .iter()
        .filter_map(|r| r.downcast_ref::<Column>().and_then(|c| column_mapping.get(c.name())))
        .map(|e| Rc::new(e.clone()) as _)
        .collect()
}

/// This function returns all `Rc<dyn PhysicalExpr>`s inside the given
/// `PhysicalSortExpr` sequence.
pub fn convert_to_expr<T: Borrow<PhysicalSortExpr>>(
    sequence: impl IntoIterator<Item = T>,
) -> Vec<Rc<dyn PhysicalExpr>> {
    sequence.into_iter().map(|elem| Rc::clone(&elem.borrow().expr)).collect()
}

/// This function finds the indices of `targets` within `items` using strict
/// equality.
pub fn get_indices_of_exprs_strict<T: Borrow<Rc<dyn PhysicalExpr>>>(
    targets: impl IntoIterator<Item = T>,
    items: &[Rc<dyn PhysicalExpr>],
) -> Vec<usize> {
    targets
        .into_iter()
        .filter_map(|target| items.iter().position(|e| e.eq(target.borrow())))
        .collect()
}

/// Recursively extract referenced [`Column`]s within a [`PhysicalExpr`].
pub fn collect_columns(expr: &Rc<dyn PhysicalExpr>) -> HashSet<Column> {
    let mut columns = HashSet::<Column>::default();
    expr.apply(|expr| {
        if let Some(column) = expr.downcast_ref::<Column>()
            && !columns.contains(column)
        {
            columns.insert(column.clone());
        }
        Ok(TreeNodeRecursion::Continue)
    })
    // pre_visit always returns OK, so this will always too
    .expect("no way to return error during recursion");
    columns
}

/// Re-assign indices of [`Column`]s within the given [`PhysicalExpr`] according to
/// the provided [`Schema`].
///
/// This can be useful when attempting to map an expression onto a different schema.
///
/// # Errors
///
/// This function will return an error if any column in the expression cannot be found
/// in the provided schema.
pub fn reassign_expr_columns(
    expr: Rc<dyn PhysicalExpr>,
    schema: &Schema,
) -> Result<Rc<dyn PhysicalExpr>> {
    expr.transform_down(|expr| {
        if let Some(column) = expr.downcast_ref::<Column>() {
            let index = schema.index_of(column.name())?;

            return Ok(Transformed::yes(Rc::new(Column::new(column.name(), index))));
        }
        Ok(Transformed::no(expr))
    })
    .data()
}

#[cfg(test)]
pub(crate) mod tests {

    use super::*;
    use crate::physical_expr::expressions::{col, in_list, lit};

    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::ScalarValue;

    #[test]
    fn test_convert_to_expr() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::UInt64, false)]);
        let sort_expr =
            vec![PhysicalSortExpr { expr: col("a", &schema)?, options: Default::default() }];
        assert!(convert_to_expr(&sort_expr)[0].eq(&sort_expr[0].expr));
        Ok(())
    }

    #[test]
    fn test_get_indices_of_exprs_strict() {
        let list1: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("a", 0)),
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("c", 2)),
            Rc::new(Column::new("d", 3)),
        ];
        let list2: Vec<Rc<dyn PhysicalExpr>> = vec![
            Rc::new(Column::new("b", 1)),
            Rc::new(Column::new("c", 2)),
            Rc::new(Column::new("a", 0)),
        ];
        assert_eq!(get_indices_of_exprs_strict(&list1, &list2), vec![2, 0, 1]);
        assert_eq!(get_indices_of_exprs_strict(&list2, &list1), vec![1, 2, 0]);
    }

    #[test]
    fn test_reassign_expr_columns_in_list() {
        let int_field = Field::new("should_not_matter", DataType::Int64, true);
        let dict_field = Field::new(
            "id",
            DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
            true,
        );
        let schema_small = Rc::new(Schema::new(vec![dict_field.clone()]));
        let schema_big = Rc::new(Schema::new(vec![int_field, dict_field]));
        let pred = in_list(
            Rc::new(Column::new_with_schema("id", &schema_big).unwrap()),
            vec![lit(ScalarValue::Dictionary(
                Box::new(DataType::Int32),
                Box::new(ScalarValue::from("2")),
            ))],
            &false,
            &schema_big,
        )
        .unwrap();

        let actual = reassign_expr_columns(pred, &schema_small).unwrap();

        let expected = in_list(
            Rc::new(Column::new_with_schema("id", &schema_small).unwrap()),
            vec![lit(ScalarValue::Dictionary(
                Box::new(DataType::Int32),
                Box::new(ScalarValue::from("2")),
            ))],
            &false,
            &schema_small,
        )
        .unwrap();

        assert_eq!(actual.as_ref(), expected.as_ref());
    }

    #[test]
    fn test_collect_columns() -> Result<()> {
        let expr1 = Rc::new(Column::new("col1", 2)) as _;
        let mut expected = HashSet::default();
        expected.insert(Column::new("col1", 2));
        assert_eq!(collect_columns(&expr1), expected);

        let expr2 = Rc::new(Column::new("col2", 5)) as _;
        let mut expected = HashSet::default();
        expected.insert(Column::new("col2", 5));
        assert_eq!(collect_columns(&expr2), expected);

        let expr3 = Rc::new(BinaryExpr::new(expr1, Operator::Plus, expr2)) as _;
        let mut expected = HashSet::default();
        expected.insert(Column::new("col1", 2));
        expected.insert(Column::new("col2", 5));
        assert_eq!(collect_columns(&expr3), expected);
        Ok(())
    }
}
