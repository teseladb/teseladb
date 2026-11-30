//! A thread that plans SQL is given what the rules of the plan evaluate constants with (025 FR-009): the physical
//! expressions of the execution. Each test runs in a thread of its own.

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::{Result, ToDFSchema};
use teseladb_sqlplan::expr::simplify::SimplifyContext;
use teseladb_sqlplan::expr::{col, lit};
use teseladb_sqlplan::optimizer::evaluator::can_evaluate;
use teseladb_sqlplan::optimizer::simplify_expressions::ExprSimplifier;

#[test]
fn a_planning_thread_folds_constants_with_the_physical_expressions_of_the_execution() -> Result<()>
{
    let schema = Schema::new(vec![Field::new("a", DataType::Int64, true)]).to_dfschema_ref()?;
    let simplifier =
        || ExprSimplifier::new(SimplifyContext::builder().with_schema(schema.clone()).build());
    let expr = col("a").eq(lit(1_i64) + lit(2_i64));

    assert!(!can_evaluate(), "a new thread has nothing to evaluate with");
    assert_eq!(
        simplifier().simplify(expr.clone())?,
        expr,
        "the constant is kept for the execution"
    );

    teseladb_sql::planning::prepare_thread();
    assert!(can_evaluate());
    assert_eq!(simplifier().simplify(expr)?, col("a").eq(lit(3_i64)));
    Ok(())
}
