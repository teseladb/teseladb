//! The registration of the functions and the expressions that call them (025 FR-012): every package registers all
//! its functions under their names, and each helper of `expr_fn` makes a call of the function it names.

use teseladb_sqlfn::{aggregate, scalar, window};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::registry::{FunctionRegistry, MemoryFunctionRegistry};
use teseladb_sqlplan::expr::{Expr, col, lit};

#[test]
fn every_package_registers_all_its_functions_under_their_names() -> Result<()> {
    let mut registry = MemoryFunctionRegistry::new();
    scalar::register_all(&mut registry)?;
    let scalars = scalar::all_default_functions();
    assert_eq!(registry.udfs().len(), scalars.len());
    for function in &scalars {
        assert_eq!(registry.udf(function.name())?.name(), function.name());
    }

    scalar::nested::register_all(&mut registry)?;
    let nested = scalar::nested::all_default_nested_functions();
    assert_eq!(registry.udfs().len(), scalars.len() + nested.len());
    let higher = scalar::nested::all_default_higher_order_functions();
    assert_eq!(registry.higher_order_function_names().len(), higher.len());
    for function in &higher {
        assert_eq!(registry.higher_order_function(function.name())?.name(), function.name());
        assert!(function.documentation().is_some(), "{} has no documentation", function.name());
    }

    aggregate::register_all(&mut registry)?;
    let aggregates = aggregate::all_default_aggregate_functions();
    assert_eq!(registry.udafs().len(), aggregates.len());
    assert_eq!(registry.udaf("count")?.name(), "count");

    window::register_all(&mut registry)?;
    let windows = window::all_default_window_functions();
    assert_eq!(registry.udwfs().len(), windows.len());
    assert_eq!(registry.udwf("ntile")?.name(), "ntile");
    Ok(())
}

fn shown(expr: &Expr) -> String {
    expr.to_string()
}

#[test]
fn the_helpers_of_the_scalar_packages_call_the_function_they_name() {
    use scalar::expr_fn;
    let cases = [
        (expr_fn::now(), "now()"),
        (expr_fn::from_unixtime(col("a")), "from_unixtime(a)"),
        (expr_fn::to_timestamp(vec![col("a")]), "to_timestamp(a)"),
        (expr_fn::to_local_time(vec![col("a")]), "to_local_time(a)"),
        (expr_fn::to_char(col("a"), col("f")), "to_char(a, f)"),
        (expr_fn::to_date(vec![col("a")]), "to_date(a)"),
        (expr_fn::char_length(col("a")), "character_length(a)"),
        (expr_fn::length(col("a")), "character_length(a)"),
        (expr_fn::instr(col("a"), col("b")), "strpos(a, b)"),
        (expr_fn::position(col("a"), col("b")), "strpos(a, b)"),
        (expr_fn::trim(vec![col("a")]), "btrim(a)"),
        (expr_fn::concat_ws(col("s"), vec![col("a"), col("b")]), "concat_ws(s, a, b)"),
        (expr_fn::get_field_path(col("s"), vec![col("x"), col("y")]), "get_field(s, x, y)"),
    ];
    for (expr, expected) in cases {
        assert_eq!(shown(&expr), expected);
    }
    assert!(shown(&expr_fn::union_extract(col("u"), "a")).starts_with("union_extract(u, "));
}

#[test]
fn the_helpers_of_regular_expressions_pass_only_the_arguments_given() {
    use scalar::regex::expr_fn;
    let c = |name: &str| Some(col(name));
    let cases = [
        (expr_fn::regexp_count(col("v"), col("r"), None, None), "regexp_count(v, r)"),
        (expr_fn::regexp_count(col("v"), col("r"), c("s"), c("f")), "regexp_count(v, r, s, f)"),
        (expr_fn::regexp_match(col("v"), col("r"), None), "regexp_match(v, r)"),
        (expr_fn::regexp_match(col("v"), col("r"), c("f")), "regexp_match(v, r, f)"),
        (expr_fn::regexp_like(col("v"), col("r"), None), "regexp_like(v, r)"),
        (expr_fn::regexp_like(col("v"), col("r"), c("f")), "regexp_like(v, r, f)"),
        (expr_fn::regexp_replace(col("v"), col("r"), col("t"), None), "regexp_replace(v, r, t)"),
        (
            expr_fn::regexp_replace(col("v"), col("r"), col("t"), c("f")),
            "regexp_replace(v, r, t, f)",
        ),
        (
            expr_fn::regexp_instr(col("v"), col("r"), None, None, None, None, None),
            "regexp_instr(v, r)",
        ),
        (
            expr_fn::regexp_instr(col("v"), col("r"), c("s"), c("n"), c("e"), c("f"), c("x")),
            "regexp_instr(v, r, s, n, e, f, x)",
        ),
    ];
    for (expr, expected) in cases {
        assert_eq!(shown(&expr), expected);
    }
}

#[test]
fn the_helpers_of_the_window_and_array_packages_call_the_function_they_name() {
    assert!(shown(&window::expr_fn::cume_dist()).starts_with("cume_dist()"));
    assert!(shown(&window::expr_fn::ntile(lit(4_i64))).starts_with("ntile("));
    let filter = scalar::nested::array_filter::array_filter(col("a"), col("f"));
    let Expr::HigherOrderFunction(call) = &filter else {
        panic!("a call of a higher order function")
    };
    assert_eq!(call.func.name(), "array_filter");
    let first = scalar::nested::array_first::array_first(col("a"), col("f"));
    let Expr::HigherOrderFunction(call) = &first else {
        panic!("a call of a higher order function")
    };
    assert_eq!(call.func.name(), "array_first");
}
