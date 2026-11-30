//! The nodes of an expression answer for themselves (025 T043): the name of each kind, which ones may leave their
//! operands unread, the name a column of the result takes, the columns it reads and how often, and the pieces a
//! rule rebuilds an expression from (an alias over another expression, a sort turned around, an unnest of each
//! kind, a literal with its metadata, the definition of a window function).

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlfn::aggregate::count::count_udaf;
use teseladb_sqlfn::window::row_number::row_number_udwf;
use teseladb_sqlplan::common::metadata::ScalarAndMetadata;
use teseladb_sqlplan::common::{Column, Result, ScalarValue};
use teseladb_sqlplan::expr::expr::{Alias, ExprListDisplay, Unnest, physical_name};
use teseladb_sqlplan::expr::{
    Expr, LogicalPlan, LogicalPlanBuilder, SortExpr, Subquery, WindowFunctionDefinition, cast, col,
    exists, in_list, lit, placeholder, scalar_subquery, try_cast, when,
};

fn one_row() -> Result<Rc<LogicalPlan>> {
    Ok(Rc::new(LogicalPlanBuilder::empty(true).project(vec![lit(1)])?.build()?))
}

#[test]
fn every_kind_of_expression_says_its_name() -> Result<()> {
    let a = || col("a");
    let cases: Vec<(Expr, &str)> = vec![
        (a(), "Column"),
        (lit(1), "Literal"),
        (a().alias("x"), "Alias"),
        (a().between(lit(1), lit(2)), "Between"),
        (a() + lit(1), "BinaryExpr"),
        (when(a().gt(lit(1)), lit(2)).end()?, "Case"),
        (cast(a(), DataType::Int64), "Cast"),
        (try_cast(a(), DataType::Int64), "TryCast"),
        (Expr::Not(Box::new(a())), "Not"),
        (Expr::Negative(Box::new(a())), "Negative"),
        (Expr::IsNull(Box::new(a())), "IsNull"),
        (Expr::IsNotNull(Box::new(a())), "IsNotNull"),
        (Expr::IsTrue(Box::new(a())), "IsTrue"),
        (Expr::IsFalse(Box::new(a())), "IsFalse"),
        (Expr::IsUnknown(Box::new(a())), "IsUnknown"),
        (Expr::IsNotTrue(Box::new(a())), "IsNotTrue"),
        (Expr::IsNotFalse(Box::new(a())), "IsNotFalse"),
        (Expr::IsNotUnknown(Box::new(a())), "IsNotUnknown"),
        (in_list(a(), vec![lit(1)], false), "InList"),
        (a().like(lit("x%")), "Like"),
        (placeholder("$1"), "Placeholder"),
        (Expr::Unnest(Unnest::new(a())), "Unnest"),
        (exists(one_row()?), "Exists"),
        (scalar_subquery(one_row()?), "ScalarSubquery"),
    ];
    for (expr, name) in cases {
        assert_eq!(expr.variant_name(), name, "{expr}");
    }
    Ok(())
}

#[test]
fn only_the_connectives_and_a_case_may_leave_operands_unread() -> Result<()> {
    assert!(col("a").and(col("b")).short_circuits());
    assert!(col("a").or(col("b")).short_circuits());
    assert!(when(col("a"), lit(1)).end()?.short_circuits());
    assert!(!(col("a") + col("b")).short_circuits());
    assert!(!col("a").short_circuits());
    assert!(!lit(1).short_circuits());
    assert!(!cast(col("a"), DataType::Int64).short_circuits());
    Ok(())
}

#[test]
fn the_physical_name_is_the_column_the_alias_or_the_schema_name() -> Result<()> {
    assert_eq!(physical_name(&col("a"))?, "a");
    assert_eq!(physical_name(&col("t.a"))?, "a", "the name without its table");
    assert_eq!(physical_name(&(col("a") + lit(1)).alias("x"))?, "x");
    let sum = col("a") + col("b");
    assert_eq!(physical_name(&sum)?, sum.schema_name().to_string());
    Ok(())
}

#[test]
fn the_columns_an_expression_reads_are_counted() {
    let expr = col("a") + (col("b") * col("a"));
    let counts = expr.column_refs_counts();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts[&Column::new_unqualified("a")], 2);
    assert_eq!(counts[&Column::new_unqualified("b")], 1);
    assert!(lit(1).column_refs_counts().is_empty());
}

#[test]
fn a_list_of_expressions_is_shown_with_its_separator() {
    let exprs = [col("a"), col("b"), col("c")];
    assert_eq!(ExprListDisplay::comma_separated(&exprs).to_string(), "a, b, c");
    assert_eq!(ExprListDisplay::new(&exprs, " | ").to_string(), "a | b | c");
    assert_eq!(ExprListDisplay::comma_separated(&[]).to_string(), "");
}

#[test]
fn an_alias_takes_another_expression_and_keeps_its_name() -> Result<()> {
    let alias = Alias::new(col("a"), Some("t"), "x").with_expr(col("b"));
    assert_eq!(*alias.expr, col("b"));
    assert_eq!(alias.name, "x");
    let Expr::Alias(mapped) = alias.try_map_expr(|e| Ok(e + lit(1)))? else {
        panic!("the result is an alias");
    };
    assert_eq!(*mapped.expr, col("b") + lit(1));
    assert_eq!(
        (mapped.name.as_str(), mapped.relation.map(|r| r.to_string())),
        ("x", Some("t".into()))
    );
    let failed = Alias::new(col("a"), None::<&str>, "y")
        .try_map_expr(|_| teseladb_sqlplan::common::error::_plan_err!("no"));
    assert!(failed.is_err(), "the error of the function is the error of the alias");
    Ok(())
}

#[test]
fn a_sort_turned_around_flips_direction_and_nulls() {
    let sort = SortExpr::new(col("a"), true, false);
    let reversed = sort.reverse();
    assert_eq!((reversed.asc, reversed.nulls_first), (false, true));
    assert_eq!(reversed.expr, col("a"));
    assert_eq!(reversed.reverse(), sort, "twice is the same sort");
}

#[test]
fn an_unnest_is_inner_or_outer() {
    let boxed = Unnest::new_boxed(Box::new(col("l")));
    assert!(!boxed.outer);
    assert_eq!(*boxed.expr, col("l"));
    let outer = Unnest::new_outer(col("l"));
    assert!(outer.outer);
    assert_ne!(Expr::Unnest(outer), Expr::Unnest(boxed));
}

#[test]
fn a_literal_keeps_the_metadata_it_came_with() {
    let expr = Expr::from(ScalarAndMetadata::new(ScalarValue::Int32(Some(7)), None));
    assert_eq!(expr, Expr::Literal(ScalarValue::Int32(Some(7)), None));
}

#[test]
fn a_window_function_definition_answers_for_either_kind() -> Result<()> {
    let window = WindowFunctionDefinition::from(row_number_udwf());
    let field = window.return_field(&[], "rn")?;
    assert_eq!((field.name().as_str(), field.data_type()), ("rn", &DataType::UInt64));
    assert!(!field.is_nullable());
    assert_eq!(window.signature(), row_number_udwf().signature().clone());
    assert_eq!(window.name(), "row_number");

    let aggregate = WindowFunctionDefinition::from(count_udaf());
    let input: Vec<FieldRef> = vec![Rc::new(Field::new("a", DataType::Int64, true))];
    let field = aggregate.return_field(&input, "c")?;
    assert_eq!(field.data_type(), &DataType::Int64);
    assert!(!field.is_nullable(), "a count is never null");
    assert_eq!(aggregate.signature(), count_udaf().signature().clone());
    Ok(())
}

#[test]
fn a_scalar_subquery_is_found_through_a_cast_and_takes_another_plan() -> Result<()> {
    let subquery = scalar_subquery(one_row()?);
    assert!(Subquery::try_from_expr(&subquery).is_ok());
    let cast_around = cast(subquery.clone(), DataType::Int64);
    let found = Subquery::try_from_expr(&cast_around)?;
    let other = one_row()?;
    let moved = found.with_plan(Rc::clone(&other));
    assert!(Rc::ptr_eq(&moved.subquery, &other));
    assert_eq!(moved.outer_ref_columns, found.outer_ref_columns);
    assert!(Subquery::try_from_expr(&col("a")).is_err(), "a column is no subquery");
    Ok(())
}
