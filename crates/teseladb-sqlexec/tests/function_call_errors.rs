//! Calls of functions that a statement cannot make (025 FR-012, FR-069): each is refused while planning, with a
//! message that names what is wrong.

mod sql;

use sql::Catalogue;

const T: &str = "(VALUES (1, 'a', 2.5), (2, 'b', 1.5)) AS t(x, s, f)";

/// The message of the error of `select` over `T`.
fn error(select: &str) -> String {
    let sql = format!("SELECT {select} FROM {T}");
    match Catalogue::new().run_with(&sql, None) {
        Ok(_) => panic!("{sql}: no error"),
        Err(error) => error.to_string(),
    }
}

fn assert_refused(select: &str, message: &str) {
    let found = error(select);
    assert!(found.contains(message), "{select}: {found}");
}

#[test]
fn clauses_of_other_dialects_inside_the_arguments_are_not_supported() {
    assert_refused("string_agg(s, ',' LIMIT 1)", "LIMIT not supported in function arguments: 1");
    assert_refused("string_agg(s, ',' HAVING MAX x)", "HAVING not supported in function arguments");
    assert_refused(
        "group_concat(s SEPARATOR ',')",
        "SEPARATOR not supported in function arguments",
    );
}

#[test]
fn within_group_takes_one_ordering_and_neither_over_nor_order_by() {
    assert_refused(
        "percentile_cont(0.5) WITHIN GROUP (ORDER BY f) OVER ()",
        "OVER and WITHIN GROUP clause cannot be used together",
    );
    assert_refused(
        "array_agg(x ORDER BY x) WITHIN GROUP (ORDER BY x)",
        "ORDER BY and WITHIN GROUP clauses cannot be used together",
    );
    assert_refused(
        "percentile_cont(0.5) WITHIN GROUP (ORDER BY f, x)",
        "Only a single ordering expression is permitted in a WITHIN GROUP clause",
    );
}

#[test]
fn named_arguments_and_qualified_stars_need_a_function_and_a_relation_that_take_them() {
    assert_refused("abs(x => 1)", "Function 'abs' does not support named arguments");
    assert_refused("count(a => *)", "Aggregate function 'count' does not support named arguments");
    assert_refused("count(u.*)", "Invalid qualifier u");
    // The star of the relation that is there counts its rows.
    let rows = Catalogue::new().rows(&format!("SELECT count(t.*) FROM {T}"));
    assert_eq!(rows, ["2"]);
}

#[test]
fn a_function_under_a_schema_is_unknown_and_a_close_name_is_suggested() {
    assert_refused("nope.abs(x)", "Invalid function 'nope.abs'");
    assert_refused("a.b.abs(x)", "Invalid function 'a.b.abs'.\nDid you mean 'abs'?");
}
