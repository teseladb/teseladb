//! The planners of the functions (025 FR-012): the rewrites of the parser's expressions into calls of the functions,
//! as the catalog registers them. `count()` and `count(*)` become `count(1)` under their own names, as an aggregate
//! and as a window function; `||`, `@>` and `<@` on lists become the functions of lists; a list, a map, a struct and
//! a dictionary literal, `overlay` and a compound identifier become their calls; an index, a slice and a field of an
//! expression become the access that fits its type.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Fields, Schema};
use teseladb_sqlfn::aggregate::planner::AggregateFunctionPlanner;
use teseladb_sqlfn::aggregate::{count::count_udaf, sum::sum_udaf};
use teseladb_sqlfn::scalar::core::planner::CoreFunctionPlanner;
use teseladb_sqlfn::scalar::nested::planner::{FieldAccessPlanner, NestedFunctionPlanner};
use teseladb_sqlfn::window::planner::WindowFunctionPlanner;
use teseladb_sqlfn::window::row_number::row_number_udwf;
use teseladb_sqlparse::ast::BinaryOperator;
use teseladb_sqlplan::common::{DFSchema, Result, TableReference};
use teseladb_sqlplan::expr::expr::{AggregateFunction, WindowFunctionDefinition};
use teseladb_sqlplan::expr::planner::{
    ExprPlanner, PlannerResult, RawAggregateExpr, RawBinaryExpr, RawDictionaryExpr,
    RawFieldAccessExpr, RawWindowExpr,
};
use teseladb_sqlplan::expr::{Expr, GetFieldAccess, WindowFrame, col, lit};

fn list(item: DataType) -> DataType {
    DataType::List(Rc::new(Field::new_list_field(item, true)))
}

/// A table with a list of numbers `l`, a list of lists `ll`, a number `n`, a text `t`, a map `m` and a struct `s`.
fn schema() -> DFSchema {
    let entries = Fields::from(vec![
        Field::new("keys", DataType::Utf8, false),
        Field::new("values", DataType::Int64, true),
    ]);
    let map =
        DataType::Map(Rc::new(Field::new("entries", DataType::Struct(entries), false)), false);
    let fields = Fields::from(vec![Field::new("a", DataType::Int64, true)]);
    DFSchema::try_from(Schema::new(vec![
        Field::new("l", list(DataType::Int64), true),
        Field::new("ll", list(list(DataType::Int64)), true),
        Field::new("n", DataType::Int64, true),
        Field::new("t", DataType::Utf8, true),
        Field::new("m", map, true),
        Field::new("s", DataType::Struct(fields), true),
    ]))
    .expect("a schema")
}

/// The name of the function a planned expression calls.
fn called(planned: PlannerResult<impl std::fmt::Debug>) -> String {
    match planned {
        PlannerResult::Planned(Expr::ScalarFunction(f)) => f.func.name().to_owned(),
        PlannerResult::Planned(Expr::AggregateFunction(f)) => f.func.name().to_owned(),
        PlannerResult::Planned(other) => format!("planned {other}"),
        PlannerResult::Original(original) => format!("original {original:?}"),
    }
}

fn binary(op: BinaryOperator, left: &str, right: &str) -> Result<String> {
    let raw = RawBinaryExpr { op, left: col(left), right: col(right) };
    Ok(called(NestedFunctionPlanner.plan_binary_op(raw, &schema())?))
}

#[test]
fn the_operators_on_lists_become_the_functions_of_lists() -> Result<()> {
    assert_eq!(binary(BinaryOperator::StringConcat, "l", "l")?, "array_concat");
    assert_eq!(binary(BinaryOperator::StringConcat, "l", "n")?, "array_append");
    assert_eq!(binary(BinaryOperator::StringConcat, "n", "l")?, "array_prepend");
    assert_eq!(binary(BinaryOperator::StringConcat, "ll", "l")?, "array_append");
    assert_eq!(binary(BinaryOperator::AtArrow, "l", "l")?, "array_has_all");
    assert_eq!(binary(BinaryOperator::ArrowAt, "l", "l")?, "array_has_all");
    // Texts, a list against a number, and other operators stay as written.
    for (op, left, right) in [
        (BinaryOperator::StringConcat, "t", "t"),
        (BinaryOperator::AtArrow, "l", "n"),
        (BinaryOperator::ArrowAt, "n", "l"),
        (BinaryOperator::Plus, "l", "l"),
    ] {
        assert!(binary(op.clone(), left, right)?.starts_with("original"), "{op:?}");
    }
    // `array1 <@ array2` asks whether the second holds the first.
    let raw = RawBinaryExpr { op: BinaryOperator::ArrowAt, left: col("l"), right: col("ll") };
    let PlannerResult::Planned(Expr::ScalarFunction(f)) =
        NestedFunctionPlanner.plan_binary_op(raw, &schema())?
    else {
        panic!("planned")
    };
    assert_eq!(f.args, vec![col("ll"), col("l")]);
    Ok(())
}

#[test]
fn the_literals_of_lists_maps_structs_and_dictionaries_become_their_calls() -> Result<()> {
    let s = schema();
    assert_eq!(
        called(NestedFunctionPlanner.plan_array_literal(vec![lit(1i64), lit(2i64)], &s)?),
        "make_array"
    );
    assert_eq!(called(NestedFunctionPlanner.plan_make_map(vec![lit("k"), lit(1i64)])?), "map");
    let odd = NestedFunctionPlanner.plan_make_map(vec![lit("k")]);
    assert!(odd.is_err_and(|e| e.to_string().contains("even number")));
    let core = CoreFunctionPlanner::default();
    assert_eq!(called(core.plan_struct_literal(vec![lit(1i64)], false)?), "struct");
    assert_eq!(called(core.plan_struct_literal(vec![lit("a"), lit(1i64)], true)?), "named_struct");
    let dict =
        RawDictionaryExpr { keys: vec![lit("a"), lit("b")], values: vec![lit(1i64), lit(2i64)] };
    let PlannerResult::Planned(Expr::ScalarFunction(f)) = core.plan_dictionary_literal(dict, &s)?
    else {
        panic!("planned")
    };
    assert_eq!((f.func.name(), f.args.len()), ("named_struct", 4));
    assert_eq!(f.args[0], lit("a"));
    assert_eq!(f.args[1], lit(1i64));
    assert_eq!(called(core.plan_overlay(vec![col("t"), lit("x"), lit(1i64)])?), "overlay");
    Ok(())
}

#[test]
fn a_compound_identifier_reaches_its_nested_fields() -> Result<()> {
    let field = Field::new("s", DataType::Int64, true);
    let table = TableReference::bare("tab");
    let core = CoreFunctionPlanner::default();
    let PlannerResult::Planned(plain) = core.plan_compound_identifier(&field, Some(&table), &[])?
    else {
        panic!("planned")
    };
    assert!(matches!(plain, Expr::Column(_)), "{plain}");
    let names = ["a".to_owned(), "b".to_owned()];
    let PlannerResult::Planned(Expr::ScalarFunction(outer)) =
        core.plan_compound_identifier(&field, None, &names)?
    else {
        panic!("planned")
    };
    assert_eq!(outer.func.name(), "get_field");
    assert_eq!(outer.args[1], lit("b"));
    assert!(matches!(&outer.args[0], Expr::ScalarFunction(inner) if inner.args[1] == lit("a")));
    Ok(())
}

fn access(expr: Expr, field_access: GetFieldAccess) -> Result<String> {
    Ok(called(
        FieldAccessPlanner
            .plan_field_access(RawFieldAccessExpr { field_access, expr }, &schema())?,
    ))
}

#[test]
fn an_access_into_an_expression_fits_its_type() -> Result<()> {
    let index = || GetFieldAccess::ListIndex { key: Box::new(lit(1i64)) };
    assert_eq!(access(col("l"), index())?, "array_element");
    assert_eq!(access(col("m"), index())?, "get_field");
    assert_eq!(
        access(col("s"), GetFieldAccess::NamedStructField { name: "a".into() })?,
        "get_field"
    );
    let slice = GetFieldAccess::ListRange {
        start: Box::new(lit(1i64)),
        stop: Box::new(lit(2i64)),
        stride: Box::new(lit(1i64)),
    };
    assert_eq!(access(col("l"), slice)?, "array_slice");
    // `array_agg(x)[i]` takes the i-th value: `nth_value(x, i)`.
    let agg = Expr::AggregateFunction(AggregateFunction::new_udf(
        teseladb_sqlfn::aggregate::array_agg::array_agg_udaf(),
        vec![col("n")],
        false,
        None,
        vec![],
        None,
    ));
    assert_eq!(access(agg, index())?, "nth_value");
    Ok(())
}

fn aggregate(
    func: Rc<teseladb_sqlplan::expr::AggregateUDF>,
    args: Vec<Expr>,
) -> Result<PlannerResult<RawAggregateExpr>> {
    AggregateFunctionPlanner.plan_aggregate(RawAggregateExpr {
        func,
        args,
        distinct: false,
        filter: None,
        order_by: vec![],
        null_treatment: None,
    })
}

fn window(
    func_def: WindowFunctionDefinition,
    args: Vec<Expr>,
) -> Result<PlannerResult<RawWindowExpr>> {
    WindowFunctionPlanner.plan_window(RawWindowExpr {
        func_def,
        args,
        partition_by: vec![col("t")],
        order_by: vec![],
        window_frame: WindowFrame::new(None),
        filter: None,
        null_treatment: None,
        distinct: false,
    })
}

/// The column name of a planned expression, and the call it holds.
fn named(planned: PlannerResult<impl std::fmt::Debug>) -> (String, String) {
    match planned {
        PlannerResult::Planned(Expr::Alias(alias)) => (alias.name.clone(), alias.expr.to_string()),
        PlannerResult::Planned(other) => (other.schema_name().to_string(), other.to_string()),
        PlannerResult::Original(original) => ("original".to_owned(), format!("{original:?}")),
    }
}

#[test]
#[allow(deprecated)]
fn count_of_all_rows_counts_a_constant_under_its_own_name() -> Result<()> {
    let wildcard = Expr::Wildcard { qualifier: None, options: Box::default() };
    let (name, call) = named(aggregate(count_udaf(), vec![])?);
    assert_eq!(name, "count()");
    assert!(call.starts_with("count(Int64(1))"), "{call}");
    let (name, _) = named(aggregate(count_udaf(), vec![wildcard.clone()])?);
    assert_eq!(name, "count(*)");
    assert_eq!(named(aggregate(count_udaf(), vec![col("n")])?).0, "original");
    assert_eq!(named(aggregate(sum_udaf(), vec![])?).0, "original");
    // The same as a window function; another window function stays as written.
    let count = || WindowFunctionDefinition::AggregateUDF(count_udaf());
    let (name, call) = named(window(count(), vec![])?);
    assert!(name.starts_with("count()"), "{name}");
    assert!(call.contains("count(Int64(1))"), "{call}");
    assert!(named(window(count(), vec![wildcard])?).0.starts_with("count(*)"));
    assert_eq!(named(window(count(), vec![col("n")])?).0, "original");
    let rows = WindowFunctionDefinition::WindowUDF(row_number_udwf());
    assert_eq!(named(window(rows, vec![])?).0, "original");
    Ok(())
}
