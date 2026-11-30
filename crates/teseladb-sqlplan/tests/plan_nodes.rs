//! Nodes of the logical plan a builder makes and what a plan says of itself (025 T043): the options of an EXPLAIN
//! set one by one, the parameters a plan waits for, the plans of DESCRIBE and SHOW CREATE TABLE, a projection with
//! and without the check of its names, an unnest that drops nulls, and the projection a join adds under it when a
//! key is not a column.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::format::{
    ExplainAnalyzeCategories, ExplainFormat, MetricCategory, MetricType,
};
use teseladb_sqlplan::common::{Column, NullHandling, Result, TableReference, UnnestOptions};
use teseladb_sqlplan::expr::{
    ExplainOption, LogicalPlan, LogicalPlanBuilder, cast, col, lit, placeholder, table_scan,
    wrap_projection_for_join_if_necessary,
};

fn two_ints() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Int32, true),
    ])
}

fn scan() -> Result<LogicalPlanBuilder> {
    table_scan(Some("t"), &two_ints(), None)
}

#[test]
fn the_options_of_an_explain_are_set_one_by_one() {
    let options = ExplainOption::default()
        .with_verbose(true)
        .with_analyze(true)
        .with_format(ExplainFormat::Tree)
        .with_show_statistics(Some(true))
        .with_analyze_level(Some(MetricType::Dev))
        .with_analyze_categories(Some(ExplainAnalyzeCategories::Only(vec![MetricCategory::Rows])));
    assert!(options.verbose && options.analyze);
    assert_eq!(options.format, ExplainFormat::Tree);
    assert_eq!(options.show_statistics, Some(true));
    assert_eq!(options.analyze_level, Some(MetricType::Dev));
    assert_eq!(
        options.analyze_categories,
        Some(ExplainAnalyzeCategories::Only(vec![MetricCategory::Rows]))
    );
    let defaults = ExplainOption::default();
    assert!(!defaults.verbose && !defaults.analyze);
    assert_eq!((defaults.show_statistics, defaults.analyze_level), (None, None));
}

#[test]
fn a_plan_names_the_parameters_it_waits_for() -> Result<()> {
    let plan = scan()?
        .filter(col("a").eq(placeholder("$1")).and(col("b").gt(placeholder("$2"))))?
        .build()?;
    let mut names: Vec<String> = plan.get_parameter_names()?.into_iter().collect();
    names.sort();
    assert_eq!(names, ["$1", "$2"]);
    assert!(scan()?.build()?.get_parameter_names()?.is_empty());
    Ok(())
}

#[test]
fn a_describe_plan_has_the_columns_of_the_describe_schema() -> Result<()> {
    let plan = LogicalPlanBuilder::describe(Rc::new(two_ints()))?.build()?;
    let of_plan: Vec<String> = plan.schema().fields().iter().map(|f| f.name().clone()).collect();
    let fixed = LogicalPlan::describe_schema();
    let of_fixed: Vec<String> = fixed.fields().iter().map(|f| f.name().clone()).collect();
    assert_eq!(of_plan, of_fixed);
    assert!(!of_fixed.is_empty());
    Ok(())
}

#[test]
fn a_show_create_table_plan_is_built_for_a_table() -> Result<()> {
    let plan = LogicalPlanBuilder::show_create_table(TableReference::bare("t"))?.build()?;
    assert!(!plan.schema().fields().is_empty());
    assert!(plan.inputs().is_empty(), "it reads no other plan");
    Ok(())
}

#[test]
fn a_projection_is_checked_only_where_asked() -> Result<()> {
    let plan = scan()?
        .project_with_validation(vec![(col("a"), true), (col("b") + lit(1), false)])?
        .build()?;
    assert_eq!(plan.schema().fields().len(), 2);
    assert!(scan()?.project_with_validation(vec![(col("zz"), true)]).is_err(), "no column zz");
    Ok(())
}

#[test]
fn an_unnest_may_drop_the_null_lists() -> Result<()> {
    let schema =
        Schema::new(vec![Field::new("l", DataType::new_list(DataType::Int32, true), true)]);
    let options = UnnestOptions::new().with_preserve_nulls(false);
    let plan =
        table_scan(Some("t"), &schema, None)?.unnest_column_with_options("l", options)?.build()?;
    let LogicalPlan::Unnest(unnest) = &plan else { panic!("an unnest: {plan}") };
    assert_eq!(unnest.options.null_handling, NullHandling::Drop);
    assert_eq!(plan.schema().field(0).data_type(), &DataType::Int32);
    Ok(())
}

#[test]
fn a_join_key_that_is_not_a_column_gets_a_projection() -> Result<()> {
    let input = || scan().and_then(LogicalPlanBuilder::build);

    let (plan, on, projected) = wrap_projection_for_join_if_necessary(&[col("t.a")], input()?)?;
    assert!(!projected);
    assert_eq!(on, [Column::new(Some("t"), "a")]);
    assert_eq!(plan.schema().fields().len(), 2, "the input as it was");

    let sum = col("t.a") + lit(1);
    let (plan, on, projected) =
        wrap_projection_for_join_if_necessary(std::slice::from_ref(&sum), input()?)?;
    assert!(projected);
    assert_eq!(plan.schema().fields().len(), 3, "the columns and the key");
    assert_eq!(on, [Column::from_name(sum.schema_name().to_string())]);

    let widened = cast(col("t.a"), DataType::Int64);
    let (plan, on, projected) =
        wrap_projection_for_join_if_necessary(std::slice::from_ref(&widened), input()?)?;
    assert!(projected);
    assert_eq!(plan.schema().fields().len(), 3);
    assert_eq!(on, [Column::from_name(widened.to_string())], "a cast is named by its text");
    Ok(())
}
