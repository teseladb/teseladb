//! The analyser rule that applies rewrites of expressions to functions (025 T043, T212): every expression of every
//! node, those of subqueries included, is rewritten from its leaves up, and each keeps the name it had, as the
//! original's rule does.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::common::{DFSchema, Result};
use teseladb_sqlplan::expr::expr_rewriter::FunctionRewrite;
use teseladb_sqlplan::expr::{
    BinaryExpr, Expr, LogicalPlan, Operator, col, in_subquery, lit, table_scan,
};
use teseladb_sqlplan::optimizer::analyzer::AnalyzerRule;
use teseladb_sqlplan::optimizer::analyzer::function_rewrite::ApplyFunctionRewrites;

/// Rewrites each sum into a product of the same operands.
#[derive(Debug)]
struct SumToProduct;

impl FunctionRewrite for SumToProduct {
    fn name(&self) -> &str {
        "sum_to_product"
    }

    fn rewrite(&self, expr: Expr, _: &DFSchema, _: &ConfigOptions) -> Result<Transformed<Expr>> {
        Ok(match expr {
            Expr::BinaryExpr(BinaryExpr { left, op: Operator::Plus, right }) => {
                Transformed::yes(Expr::BinaryExpr(BinaryExpr {
                    left,
                    op: Operator::Multiply,
                    right,
                }))
            }
            other => Transformed::no(other),
        })
    }
}

fn two_ints() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Int32, true),
    ])
}

/// The operators of every expression of the plan, subqueries included.
fn operators(plan: &LogicalPlan) -> Vec<Operator> {
    let mut found = vec![];
    plan.apply_with_subqueries(|node| {
        node.apply_expressions(|expr| {
            expr.apply(|e| {
                if let Expr::BinaryExpr(b) = e {
                    found.push(b.op);
                }
                Ok(TreeNodeRecursion::Continue)
            })
        })?;
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("walked");
    found
}

#[test]
fn every_expression_is_rewritten_and_keeps_its_name() -> Result<()> {
    let inner = Rc::new(
        table_scan(Some("u"), &two_ints(), None)?.project(vec![col("a") + lit(1)])?.build()?,
    );
    let plan = table_scan(Some("t"), &two_ints(), None)?
        .filter(in_subquery(col("a"), inner))?
        .project(vec![col("a") + lit(1), col("b")])?
        .build()?;
    let names: Vec<String> = plan.schema().fields().iter().map(|f| f.name().clone()).collect();

    let rule = ApplyFunctionRewrites::new(vec![Rc::new(SumToProduct)]);
    assert_eq!(rule.name(), "apply_function_rewrites");
    let rewritten = rule.analyze(plan, &ConfigOptions::default())?;

    let after: Vec<String> = rewritten.schema().fields().iter().map(|f| f.name().clone()).collect();
    assert_eq!(after, names, "the names of the columns stay");
    let ops = operators(&rewritten);
    assert!(!ops.contains(&Operator::Plus), "{ops:?}");
    assert_eq!(ops.iter().filter(|op| **op == Operator::Multiply).count(), 2, "{ops:?}");
    Ok(())
}

#[test]
fn without_rewrites_the_plan_stays_as_it_was() -> Result<()> {
    let plan =
        table_scan(Some("t"), &two_ints(), None)?.project(vec![col("a") + lit(1)])?.build()?;
    let analysed =
        ApplyFunctionRewrites::default().analyze(plan.clone(), &ConfigOptions::default())?;
    assert_eq!(analysed, plan);
    Ok(())
}
