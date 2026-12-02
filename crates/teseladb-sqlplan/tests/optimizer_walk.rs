//! The optimizer walks into every node that holds plans of its own (025 T043, T212): the two terms of a recursive
//! query, the body and continuation of a materialized CTE and the input of a prepared statement are optimized as
//! the original optimizes them, and a rule that rewrites nothing it says it rewrites is refused.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{
    LogicalPlan, LogicalPlanBuilder, MaterializedCte, MaterializedCteId, MaterializedCtePlan,
    MaterializedCteScan, col, lit, table_scan,
};
use teseladb_sqlplan::optimizer::{
    ApplyOrder, Optimizer, OptimizerConfig, OptimizerContext, OptimizerRule,
};

fn scan(name: &str) -> Result<LogicalPlanBuilder> {
    let schema = Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Int32, true),
    ]);
    table_scan(Some(name), &schema, None)
}

/// A plan whose filter the optimizer can simplify: `a > 1 AND true`.
fn filtered(name: &str) -> Result<LogicalPlan> {
    scan(name)?.filter(col("a").gt(lit(1)).and(lit(true)))?.build()
}

fn optimize(plan: LogicalPlan) -> Result<LogicalPlan> {
    let config = OptimizerContext::default().filter_null_keys(true);
    Optimizer::default().optimize(plan, &config, |_, _| {})
}

#[test]
fn the_terms_of_a_recursive_query_and_a_cte_are_optimized() -> Result<()> {
    let recursive = LogicalPlanBuilder::from(filtered("t")?)
        .to_recursive_query("r".into(), filtered("u")?, false)?
        .build()?;
    let optimized = optimize(recursive)?.display_indent().to_string();
    assert!(!optimized.contains("AND Boolean(true)"), "{optimized}");

    let body = filtered("t")?;
    let id = MaterializedCteId::next();
    let continuation = LogicalPlan::MaterializedCte(MaterializedCtePlan::Scan(
        MaterializedCteScan::new(id, "c", Rc::clone(body.schema())),
    ));
    let cte = MaterializedCte::try_new(id, "c", Rc::new(body), Rc::new(continuation))?;
    let optimized = optimize(LogicalPlan::MaterializedCte(MaterializedCtePlan::Cte(cte)))?
        .display_indent()
        .to_string();
    assert!(!optimized.contains("AND Boolean(true)"), "{optimized}");

    let field = Rc::new(Field::new("$1", DataType::Int32, true));
    let prepared =
        LogicalPlanBuilder::from(filtered("t")?).prepare("q".into(), vec![field])?.build()?;
    let optimized = optimize(prepared)?.display_indent().to_string();
    assert!(!optimized.contains("AND Boolean(true)"), "{optimized}");
    Ok(())
}

#[test]
fn an_optimizer_context_shows_its_settings() {
    let context = OptimizerContext::default().with_max_passes(2);
    let shown = format!("{context:?}");
    assert!(shown.starts_with("OptimizerContext"), "{shown}");
    assert!(context.function_registry().is_none());
}

/// A rule that asks to be applied but rewrites nothing.
#[derive(Debug)]
struct Idle;

impl OptimizerRule for Idle {
    fn name(&self) -> &str {
        "idle"
    }

    fn apply_order(&self) -> Option<ApplyOrder> {
        Some(ApplyOrder::TopDown)
    }
}

#[test]
fn a_rule_without_a_rewrite_is_refused_by_name() -> Result<()> {
    let config = OptimizerContext::new().with_skip_failing_rules(false);
    let error = Optimizer::with_rules(vec![Rc::new(Idle)])
        .optimize(filtered("t")?, &config, |_, _| {})
        .expect_err("no rewrite");
    assert!(error.to_string().contains("rewrite is not implemented for idle"), "{error}");
    Ok(())
}
