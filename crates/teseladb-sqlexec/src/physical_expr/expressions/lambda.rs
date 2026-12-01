// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Physical lambda expression: [`LambdaExpr`]

use std::hash::Hash;
use std::rc::Rc;

use crate::physical_expr::{
    expressions::{Column, LambdaVariable},
    physical_expr::PhysicalExpr,
};
use teseladb_columns::{
    datatypes::{DataType, Schema},
    record_batch::RecordBatch,
};
use teseladb_sqlplan::common::{
    HashMap,
    tree_node::{Transformed, TreeNode, TreeNodeRecursion, TreeNodeVisitor},
};
use teseladb_sqlplan::common::{HashSet, Result};
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::internal_err;
use teseladb_sqlplan::plan_err;

/// Represents a lambda with the given parameters names and body
#[derive(Debug, Eq, Clone)]
pub struct LambdaExpr {
    params: Vec<String>,
    body: Rc<dyn PhysicalExpr>,
    projected_body: Rc<dyn PhysicalExpr>,
    projection: Vec<usize>,
    used_param_indices: Vec<usize>,
}

impl PartialEq for LambdaExpr {
    fn eq(&self, other: &Self) -> bool {
        self.params.eq(&other.params) && self.body.eq(&other.body)
    }
}

impl Hash for LambdaExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.params.hash(state);
        self.body.hash(state);
    }
}

impl LambdaExpr {
    /// Create a new lambda expression with the given parameters and body.
    pub fn try_new(params: Vec<String>, body: Rc<dyn PhysicalExpr>) -> Result<Self> {
        if !all_unique(&params) {
            return plan_err!("lambda params must be unique, got ({})", params.join(", "));
        }

        Ok(Self::new(params, body))
    }

    fn new(params: Vec<String>, body: Rc<dyn PhysicalExpr>) -> Self {
        let own_params: HashSet<String> = params.iter().cloned().collect();

        let mut visitor = CollectUsedVisitor {
            own_params: &own_params,
            used_indices: HashSet::default(),
            used_param_names: HashSet::default(),
            shadow_stack: Vec::new(),
        };
        body.visit(&mut visitor).expect("visitor is infallible");
        let CollectUsedVisitor { used_indices, used_param_names, .. } = visitor;

        let mut projection = used_indices.into_iter().collect::<Vec<_>>();

        projection.sort_unstable();

        let column_index_map = projection
            .iter()
            .copied()
            .enumerate()
            .map(|(new_idx, original)| (original, new_idx))
            .collect::<HashMap<_, _>>();

        let projected_body = Rc::clone(&body)
            .transform_down(|e| {
                if let Some(column) = e.downcast_ref::<Column>() {
                    let original = column.index();
                    let projected = *column_index_map.get(&original).unwrap();
                    if projected != original {
                        return Ok(Transformed::yes(Rc::new(Column::new(
                            column.name(),
                            projected,
                        ))));
                    }
                } else if let Some(lambda_variable) = e.downcast_ref::<LambdaVariable>() {
                    let original = lambda_variable.index();
                    let projected = *column_index_map.get(&original).unwrap();
                    if projected != original {
                        return Ok(Transformed::yes(Rc::new(LambdaVariable::new(
                            projected,
                            Rc::clone(lambda_variable.field()),
                        ))));
                    }
                }
                Ok(Transformed::no(e))
            })
            .expect("closure should be infallible")
            .data;

        let used_param_indices = params
            .iter()
            .enumerate()
            .filter(|(_, name)| used_param_names.contains(*name))
            .map(|(i, _)| i)
            .collect();

        Self { params, body, projected_body, projection, used_param_indices }
    }

    /// Get the lambda's params names
    pub fn params(&self) -> &[String] {
        &self.params
    }

    /// Get the lambda's body
    pub fn body(&self) -> &Rc<dyn PhysicalExpr> {
        &self.body
    }

    pub(crate) fn projection(&self) -> &[usize] {
        &self.projection
    }

    pub(crate) fn projected_body(&self) -> &Rc<dyn PhysicalExpr> {
        &self.projected_body
    }

    /// Indices into [`params`](Self::params) of the parameters the body
    /// actually references, in declaration order. See `CollectUsedVisitor`
    /// in this module.
    ///
    /// Relies on the planner appending each lambda's own params after
    /// captures, matching the `captures ++ used_params` layout
    /// `LambdaArgument::new` builds.
    pub fn used_param_indices(&self) -> &[usize] {
        &self.used_param_indices
    }
}

/// Walks the body of a [`LambdaExpr`] and collects, on a single pass:
///
/// * `used_indices` — every `Column` / `LambdaVariable` index referenced
///   anywhere in the tree (including inside nested lambdas). This drives
///   the `projection` used to slice the outer batch.
/// * `used_param_names` — the subset of *this* lambda's `own_params` that
///   the body actually references.
///
///   A nested lambda can declare its own parameter with the same name as
///   one of `own_params` — a distinct variable that happens to reuse the
///   name (variable shadowing). E.g. in
///   `(k, v) -> func(col, (k, v2) -> k + v2 + v)`, the inner `k` is not
///   `own_params`' `k`; only `v` should flow up as used, not `k`.
///
///   `shadow_stack` holds one frame per nested `LambdaExpr` currently being
///   visited, each frame being that lambda's own parameter names. A
///   `LambdaVariable` only counts toward `used_param_names` if its name
///   isn't in any active frame (i.e. not shadowed).
///
/// The stack is maintained via `TreeNodeVisitor`'s `f_down` / `f_up`:
/// push a frame when entering a nested [`LambdaExpr`], pop it when leaving.
struct CollectUsedVisitor<'a> {
    own_params: &'a HashSet<String>,
    used_indices: HashSet<usize>,
    used_param_names: HashSet<String>,
    shadow_stack: Vec<HashSet<String>>,
}

impl TreeNodeVisitor<'_> for CollectUsedVisitor<'_> {
    type Node = Rc<dyn PhysicalExpr>;

    fn f_down(&mut self, node: &Self::Node) -> Result<TreeNodeRecursion> {
        if let Some(col) = node.downcast_ref::<Column>() {
            self.used_indices.insert(col.index());
        } else if let Some(var) = node.downcast_ref::<LambdaVariable>() {
            self.used_indices.insert(var.index());

            let name = var.name();
            let shadowed = self.shadow_stack.iter().any(|frame| frame.contains(name));
            if !shadowed && self.own_params.contains(name) {
                self.used_param_names.insert(name.to_string());
            }
        } else if let Some(nested) = node.downcast_ref::<LambdaExpr>() {
            self.shadow_stack.push(nested.params.iter().cloned().collect());
        }

        Ok(TreeNodeRecursion::Continue)
    }

    fn f_up(&mut self, node: &Self::Node) -> Result<TreeNodeRecursion> {
        if node.downcast_ref::<LambdaExpr>().is_some() {
            self.shadow_stack.pop();
        }
        Ok(TreeNodeRecursion::Continue)
    }
}

impl std::fmt::Display for LambdaExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "({}) -> {}", self.params.join(", "), self.body)
    }
}

impl PhysicalExpr for LambdaExpr {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(DataType::Null)
    }

    fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
        Ok(true)
    }

    fn evaluate(&self, _batch: &RecordBatch) -> Result<ColumnarValue> {
        internal_err!("LambdaExpr::evaluate() should not be called")
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.body]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        let [body] = children.as_slice() else {
            return internal_err!("LambdaExpr expects exactly 1 child, got {}", children.len());
        };

        Ok(Rc::new(Self::new(self.params.clone(), Rc::clone(body))))
    }

    fn fmt_sql(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({}) -> {}", self.params.join(", "), self.body)
    }
}

/// Create a lambda expression.
pub fn lambda(
    params: impl IntoIterator<Item = impl Into<String>>,
    body: Rc<dyn PhysicalExpr>,
) -> Result<Rc<dyn PhysicalExpr>> {
    Ok(Rc::new(LambdaExpr::try_new(params.into_iter().map(Into::into).collect(), body)?))
}

fn all_unique(params: &[String]) -> bool {
    match params.len() {
        0 | 1 => true,
        2 => params[0] != params[1],
        _ => {
            let mut set: HashSet<&str> =
                HashSet::with_capacity_and_hasher(params.len(), Default::default());

            params.iter().all(|p| set.insert(p.as_str()))
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::physical_expr::PhysicalExpr;
    use crate::physical_expr::expressions::{Column, LambdaVariable, lambda::lambda, lit};
    use std::rc::Rc;
    use teseladb_columns::{
        array::RecordBatch,
        datatypes::{DataType, Field, Schema},
    };

    use super::LambdaExpr;

    #[test]
    fn test_lambda_evaluate() {
        let lambda = lambda(["a"], lit(true)).unwrap();
        let batch = RecordBatch::new_empty(Rc::new(Schema::empty()));
        assert!(lambda.evaluate(&batch).is_err());
    }

    #[test]
    fn test_lambda_duplicate_name() {
        assert!(lambda(["a", "a"], lit(true)).is_err());
        assert!(lambda(["a", "b", "a"], lit(true)).is_err());
        assert!(lambda(["a", "b", "c"], lit(true)).is_ok());
    }

    #[test]
    fn lambdas_are_equal_with_the_same_parameters_and_body() {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);

        let lambda_of = |params: &[&str], body: Rc<dyn PhysicalExpr>| {
            LambdaExpr::try_new(params.iter().map(|p| p.to_string()).collect(), body).unwrap()
        };
        let one = lambda_of(&["a"], lit(1i32));
        assert!(one == lambda_of(&["a"], lit(1i32)));
        assert_eq!(hasher.hash_one(&one), hasher.hash_one(lambda_of(&["a"], lit(1i32))));
        assert!(one != lambda_of(&["b"], lit(1i32)));
        assert!(one != lambda_of(&["a"], lit(2i32)));
        assert_eq!(
            teseladb_sqlplan::physical_common::physical_expr::fmt_sql(&one).to_string(),
            "(a) -> 1"
        );
    }

    #[test]
    fn a_lambda_takes_exactly_one_new_body() {
        let lambda = lambda(["a"], lit(1i32)).unwrap();
        let err = Rc::clone(&lambda).with_new_children(vec![lit(1i32), lit(2i32)]).unwrap_err();
        assert!(err.to_string().contains("LambdaExpr expects exactly 1 child, got 2"), "{err}");
        let renewed = lambda.with_new_children(vec![lit(2i32)]).unwrap();
        assert_eq!(renewed.to_string(), "(a) -> 2");
    }

    /// A two-parameter lambda whose body only references the second
    /// parameter (`v`) must report only `v` as used. The higher-order
    /// function uses this set to push only `v` into the merged batch, so
    /// the body's compressed `LambdaVariable` index for `v` lines up with
    /// the batch layout.
    #[test]
    fn test_used_params_collects_only_referenced_param() {
        let v_field = Rc::new(Field::new("v", DataType::Int32, true));
        let body = Rc::new(LambdaVariable::new(1, Rc::clone(&v_field)));

        let lambda = LambdaExpr::try_new(vec!["k".to_string(), "v".to_string()], body).unwrap();

        assert_eq!(lambda.projection(), &[1]);
        assert_eq!(lambda.used_param_indices(), &[1]);
    }

    /// A body that references neither declared parameter reports no used params.
    #[test]
    fn test_used_params_all_unused() {
        let body = lit(true);

        let lambda = LambdaExpr::try_new(vec!["k".to_string(), "v".to_string()], body).unwrap();

        assert!(lambda.projection().is_empty());
        assert!(lambda.used_param_indices().is_empty());
    }

    /// A three-parameter lambda that skips the middle parameter reports only the ends as used.
    #[test]
    fn test_used_params_three_params_middle_unused() {
        let a_field = Rc::new(Field::new("a", DataType::Int32, true));
        let c_field = Rc::new(Field::new("c", DataType::Int32, true));
        let body = Rc::new(crate::physical_expr::expressions::BinaryExpr::new(
            Rc::new(LambdaVariable::new(0, Rc::clone(&a_field))),
            teseladb_sqlplan::expr::Operator::Plus,
            Rc::new(LambdaVariable::new(2, Rc::clone(&c_field))),
        ));

        let lambda =
            LambdaExpr::try_new(vec!["a".to_string(), "b".to_string(), "c".to_string()], body)
                .unwrap();

        assert_eq!(lambda.used_param_indices(), &[0, 2]);
    }

    /// Referencing params out of declaration order still reports both as used.
    #[test]
    fn test_used_params_both_used_in_reverse_reference_order() {
        let k_field = Rc::new(Field::new("k", DataType::Int32, true));
        let v_field = Rc::new(Field::new("v", DataType::Int32, true));
        let body = Rc::new(crate::physical_expr::expressions::BinaryExpr::new(
            Rc::new(LambdaVariable::new(1, Rc::clone(&v_field))),
            teseladb_sqlplan::expr::Operator::Plus,
            Rc::new(LambdaVariable::new(0, Rc::clone(&k_field))),
        ));

        let lambda = LambdaExpr::try_new(vec!["k".to_string(), "v".to_string()], body).unwrap();

        assert_eq!(lambda.projection(), &[0, 1]);
        assert_eq!(lambda.used_param_indices(), &[0, 1]);
    }

    /// Inside a nested lambda that re-declares one of the outer parameter
    /// names, only the non-shadowed outer references should be reported as
    /// used by the outer lambda. In
    /// `(k, v) -> func(col, (k, v2) -> k + v2 + v)` the inner `k` shadows
    /// the outer `k`, so the outer lambda must only see `v` as used.
    #[test]
    fn test_used_params_handles_shadowing_inside_nested_lambda() {
        let outer_k_field = Rc::new(Field::new("k", DataType::Int32, true));
        let outer_v_field = Rc::new(Field::new("v", DataType::Int32, true));
        let inner_v2_field = Rc::new(Field::new("v2", DataType::Int32, true));

        // Inner lambda body references "k" (inner's), "v2" (inner's), and
        // "v" (outer's). Build it directly with the dense compressed
        // indices the inner LambdaExpr::new would produce: sorted referenced
        // indices, so the names alone matter here — what matters for
        // shadow tracking is the names, not the indices.
        let inner_body: Rc<dyn crate::physical_expr::PhysicalExpr> =
            Rc::new(crate::physical_expr::expressions::BinaryExpr::new(
                Rc::new(crate::physical_expr::expressions::BinaryExpr::new(
                    Rc::new(LambdaVariable::new(1, Rc::clone(&outer_k_field))),
                    teseladb_sqlplan::expr::Operator::Plus,
                    Rc::new(LambdaVariable::new(2, Rc::clone(&inner_v2_field))),
                )),
                teseladb_sqlplan::expr::Operator::Plus,
                Rc::new(LambdaVariable::new(0, Rc::clone(&outer_v_field))),
            ));
        let inner_lambda = Rc::new(
            LambdaExpr::try_new(vec!["k".to_string(), "v2".to_string()], inner_body).unwrap(),
        );

        // Outer body wraps the inner lambda in a binary op next to a
        // regular column reference so the walk has something non-trivial
        // to descend through. The outer body references the inner lambda
        // via `inner_lambda`.
        let outer_body: Rc<dyn crate::physical_expr::PhysicalExpr> =
            Rc::new(crate::physical_expr::expressions::BinaryExpr::new(
                Rc::new(Column::new("col", 0)),
                teseladb_sqlplan::expr::Operator::Plus,
                inner_lambda,
            ));

        let outer_lambda =
            LambdaExpr::try_new(vec!["k".to_string(), "v".to_string()], outer_body).unwrap();

        assert_eq!(
            outer_lambda.used_param_indices(),
            &[1],
            "only outer's `v` (index 1) should be reported as used; `k` (index 0) is \
             shadowed inside the nested lambda"
        );
    }
}
