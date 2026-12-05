//! The distance operators of the BI port (026 FR-052, contracts/sql-vector.md, D-225): `a <-> b` is
//! `vec_l2_distance(a, b)`, `a <#> b` is `-vec_inner_product(a, b)`, and `a <=> b` is `vec_cosine_distance(a, b)` when
//! both sides are vectors; between other types `<=>` keeps its meaning, `IS NOT DISTINCT FROM`.
//!
//! The planner is asked for every binary operator of a statement: its first check is the operator, so an operator
//! other than these three goes on unchanged after one comparison, and only `<=>` asks for the types of its sides.

use teseladb_sqlparse::ast::BinaryOperator;
use teseladb_sqlplan::common::{DFSchema, Result};
use teseladb_sqlplan::expr::planner::{ExprPlanner, PlannerResult, RawBinaryExpr};
use teseladb_sqlplan::expr::{Expr, ExprSchemable};

use super::{vec_cosine_distance, vec_inner_product, vec_l2_distance, vector_dimensions};

/// Plans `<->`, `<=>` and `<#>` between vectors as the distance functions.
#[derive(Debug, Default)]
pub struct VectorOperatorPlanner;

impl ExprPlanner for VectorOperatorPlanner {
    fn plan_binary_op(
        &self,
        expr: RawBinaryExpr,
        schema: &DFSchema,
    ) -> Result<PlannerResult<RawBinaryExpr>> {
        let RawBinaryExpr { op, left, right } = expr;
        let planned = match op {
            BinaryOperator::LtDashGt => vec_l2_distance().call(vec![left, right]),
            BinaryOperator::LtSharpGt => {
                Expr::Negative(Box::new(vec_inner_product().call(vec![left, right])))
            }
            BinaryOperator::Spaceship if is_vector(&left, schema) && is_vector(&right, schema) => {
                vec_cosine_distance().call(vec![left, right])
            }
            _ => return Ok(PlannerResult::Original(RawBinaryExpr { op, left, right })),
        };
        Ok(PlannerResult::Planned(planned))
    }
}

/// Whether `expr` is a `VECTOR(n)` or a `VECTOR` over `schema`. An expression whose type the planner cannot tell yet,
/// such as a parameter without a type, is not one: `<=>` then keeps its meaning.
fn is_vector(expr: &Expr, schema: &DFSchema) -> bool {
    expr.get_type(schema).is_ok_and(|data_type| vector_dimensions(&data_type).is_some())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlplan::expr::col;

    use super::super::{variable_vector_type, vector_type};
    use super::*;

    fn schema() -> DFSchema {
        DFSchema::try_from(Schema::new(vec![
            Field::new("a", vector_type(2), true),
            Field::new("b", vector_type(2), true),
            Field::new("w", variable_vector_type(), true),
            Field::new("n", DataType::Int64, true),
            Field::new(
                "l",
                DataType::List(Rc::new(Field::new_list_field(DataType::Int64, true))),
                true,
            ),
        ]))
        .expect("a schema")
    }

    fn plan(op: BinaryOperator, left: &str, right: &str) -> PlannerResult<RawBinaryExpr> {
        let expr = RawBinaryExpr { op, left: col(left), right: col(right) };
        VectorOperatorPlanner.plan_binary_op(expr, &schema()).expect("planned")
    }

    fn planned(op: BinaryOperator, left: &str, right: &str) -> Expr {
        match plan(op.clone(), left, right) {
            PlannerResult::Planned(expr) => expr,
            PlannerResult::Original(_) => panic!("{left} {op} {right} was not planned"),
        }
    }

    fn kept(op: BinaryOperator, left: &str, right: &str) -> bool {
        matches!(plan(op, left, right), PlannerResult::Original(raw) if raw.left == col(left) && raw.right == col(right))
    }

    #[test]
    fn the_euclidean_operator_is_vec_l2_distance() {
        assert_eq!(
            planned(BinaryOperator::LtDashGt, "a", "b"),
            vec_l2_distance().call(vec![col("a"), col("b")])
        );
    }

    #[test]
    fn the_inner_product_operator_is_the_negated_vec_inner_product() {
        let want = Expr::Negative(Box::new(vec_inner_product().call(vec![col("a"), col("w")])));
        assert_eq!(planned(BinaryOperator::LtSharpGt, "a", "w"), want);
    }

    #[test]
    fn the_cosine_operator_between_two_vectors_is_vec_cosine_distance() {
        let want = vec_cosine_distance().call(vec![col("w"), col("b")]);
        assert_eq!(planned(BinaryOperator::Spaceship, "w", "b"), want);
    }

    #[test]
    fn the_spaceship_between_other_types_keeps_its_meaning() {
        assert!(kept(BinaryOperator::Spaceship, "n", "n"));
        assert!(kept(BinaryOperator::Spaceship, "a", "n"));
        assert!(kept(BinaryOperator::Spaceship, "l", "l"));
        // A name the schema lacks has no type: the operator goes on unchanged and the planner reports the name.
        assert!(kept(BinaryOperator::Spaceship, "a", "missing"));
    }

    #[test]
    fn any_other_operator_goes_on_unchanged() {
        assert!(kept(BinaryOperator::Plus, "n", "n"));
        assert!(kept(BinaryOperator::Eq, "a", "b"));
    }
}
