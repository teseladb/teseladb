//! The logical plan (025 FR-009): what a statement asks for, as a tree of steps over tables.

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::tree_node::{TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::common::{JoinType, Result};
use teseladb_sqlplan::expr::logical_plan::builder::table_scan;
use teseladb_sqlplan::expr::{LogicalPlan, LogicalPlanBuilder, col, lit};

fn orders() -> Schema {
    Schema::new(vec![
        Field::new("id", DataType::Int32, false),
        Field::new("total", DataType::Float64, true),
        Field::new("city", DataType::Utf8, true),
    ])
}

fn scan(table: &str) -> LogicalPlanBuilder {
    table_scan(Some(table), &orders(), None).expect("a table with a schema")
}

#[test]
fn a_plan_is_built_step_by_step_and_drawn_with_each_step_under_the_one_that_reads_it() -> Result<()>
{
    let plan = scan("orders")
        .filter(col("total").gt(lit(10.5)))?
        .project(vec![col("id"), col("city")])?
        .build()?;
    assert_eq!(
        plan.display_indent().to_string(),
        "Projection: orders.id, orders.city\n  Filter: orders.total > Float64(10.5)\n    TableScan: orders"
    );
    assert_eq!(plan.schema().field_names(), ["orders.id", "orders.city"]);
    Ok(())
}

#[test]
fn rows_are_sorted_and_cut() -> Result<()> {
    let plan =
        scan("orders").sort(vec![col("total").sort(false, true)])?.limit(5, Some(10))?.build()?;
    assert_eq!(
        plan.display_indent().to_string(),
        "Limit: skip=5, fetch=10\n  Sort: orders.total DESC NULLS FIRST\n    TableScan: orders"
    );
    Ok(())
}

#[test]
fn a_filter_must_be_a_condition_and_a_column_must_be_of_the_table() {
    let not_a_flag = scan("orders").filter(col("id")).and_then(LogicalPlanBuilder::build);
    assert!(
        not_a_flag
            .expect_err("a number is not a condition")
            .to_string()
            .contains("non-boolean predicate")
    );
    let unknown = scan("orders").project(vec![col("price")]).and_then(LogicalPlanBuilder::build);
    let text = unknown.expect_err("no such column").to_string();
    assert!(text.starts_with("Schema error: No field named price."), "{text}");
}

#[test]
fn two_tables_are_joined_by_the_columns_that_must_be_equal() -> Result<()> {
    let people = table_scan(Some("people"), &orders(), None)?.build()?;
    let plan =
        scan("orders").join(people, JoinType::Inner, (vec!["id"], vec!["id"]), None)?.build()?;
    assert_eq!(
        plan.display_indent().to_string(),
        "Inner Join: orders.id = people.id\n  TableScan: orders\n  TableScan: people"
    );
    assert_eq!(plan.schema().fields().len(), 6);
    Ok(())
}

#[test]
fn a_plan_is_walked_from_the_step_that_gives_the_rows_down_to_the_tables() -> Result<()> {
    let plan = scan("orders").filter(col("id").eq(lit(1)))?.limit(0, Some(1))?.build()?;
    let mut steps = Vec::new();
    plan.apply(|step| {
        steps.push(match step {
            LogicalPlan::Limit(_) => "limit",
            LogicalPlan::Filter(_) => "filter",
            LogicalPlan::TableScan(_) => "scan",
            _ => "other",
        });
        Ok(TreeNodeRecursion::Continue)
    })?;
    assert_eq!(steps, ["limit", "filter", "scan"]);
    assert_eq!(plan.inputs().len(), 1);
    Ok(())
}

#[test]
fn each_thread_counts_its_own_materialized_ctes_and_keeps_its_own_results_of_subqueries()
-> Result<()> {
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::logical_plan::MaterializedCteId;
    use teseladb_sqlplan::expr::physical_planning_context::{ScalarSubqueryResults, SubqueryIndex};

    // A plan is made by one thread (025 FR-040): the numbers only have to differ inside it.
    let first = MaterializedCteId::next();
    let second = MaterializedCteId::next();
    assert_eq!(second.as_u64(), first.as_u64() + 1);
    let elsewhere =
        std::thread::spawn(|| MaterializedCteId::next().as_u64()).join().expect("a thread");
    assert_eq!(elsewhere, 0, "another thread starts its own count");

    let results = ScalarSubqueryResults::new(2);
    let shared = results.clone();
    assert_eq!(results.get(SubqueryIndex::new(1)), None);
    shared.set(SubqueryIndex::new(1), ScalarValue::Int32(Some(7)))?;
    assert_eq!(results.get(SubqueryIndex::new(1)), Some(ScalarValue::Int32(Some(7))));
    assert!(
        shared.set(SubqueryIndex::new(1), ScalarValue::Int32(Some(8))).is_err(),
        "a result is set once"
    );
    assert!(
        shared.set(SubqueryIndex::new(2), ScalarValue::Int32(Some(8))).is_err(),
        "there is no third result"
    );
    results.clear();
    assert_eq!(shared.get(SubqueryIndex::new(1)), None);
    Ok(())
}
