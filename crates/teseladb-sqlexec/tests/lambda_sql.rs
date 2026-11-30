//! The functions over lambdas written in SQL (`array_transform`, `array_filter`, `array_any_match`,
//! `array_first` and their `list_*` and `any_match` names): parsed, planned, made physical and run as the node runs
//! a statement. The cases are the original's sqllogictest records of `array/array_transform.slt`,
//! `array/array_filter.slt`, `array/array_first.slt` and `array/array_any_match.slt`, over the same rows; the tables
//! the records create are written here as `VALUES`.

mod sql;

use sql::{Catalogue, sorted};

/// The rows of the original's table `t`: a list and a number.
const T: &str =
    "(VALUES ('a', [1, 50], 10), ('b', [4, 50], 40), ('c', [7, 50], 60)) AS t(text, list, number)";

/// The rows of the original's table `with_null_list`.
const WITH_NULL_LIST: &str = "(VALUES ([1, 2]), (NULL)) AS with_null_list(list)";

/// The rows of `sql` with `{t}` and `{with_null_list}` replaced by the original's tables.
fn rows(sql: &str) -> Vec<String> {
    let sql = sql.replace("{t}", T).replace("{with_null_list}", WITH_NULL_LIST);
    Catalogue::new().rows(&sql)
}

/// The error of `sql`, as its text.
fn error(sql: &str) -> String {
    match Catalogue::new().run_with(sql, None) {
        Ok(_) => panic!("{sql} gave rows"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn array_transform_applies_its_lambda_to_each_element() {
    assert_eq!(rows("SELECT array_transform([1,2,3,4,5], v -> v*2)"), ["[2, 4, 6, 8, 10]"]);
    assert_eq!(
        rows("SELECT array_transform([1,2,3,4,5], v -> repeat('a', v))"),
        ["[a, aa, aaa, aaaa, aaaaa]"]
    );
    assert_eq!(
        rows("SELECT list_transform([1,2,3], v -> list_repeat('a', v))"),
        ["[[a], [a, a], [a, a, a]]"]
    );
}

#[test]
fn a_lambda_may_ignore_its_parameter_and_give_a_constant() {
    assert_eq!(
        sorted(rows("SELECT t.number, array_transform([1, 2], e1 -> 24) FROM {t}")),
        ["10|[24, 24]", "40|[24, 24]", "60|[24, 24]"]
    );
}

#[test]
fn an_inner_lambda_parameter_shadows_the_outer_one_and_the_column_of_its_name() {
    assert_eq!(
        rows("SELECT array_transform([[1, 2]], a -> array_transform(a, a -> a+1))"),
        ["[[2, 3]]"]
    );
    assert_eq!(
        rows(
            "SELECT array_transform([[[1], [2], [3]]], a -> array_transform(a, b -> array_transform(b, c -> c*2)))"
        ),
        ["[[[2], [4], [6]]]"]
    );
    assert_eq!(
        sorted(rows("SELECT number, array_transform([1, 2], number -> number+1) FROM {t}")),
        ["10|[2, 3]", "40|[2, 3]", "60|[2, 3]"]
    );
}

#[test]
fn the_body_of_a_lambda_is_coerced_and_may_read_the_columns_of_its_row() {
    assert_eq!(
        sorted(rows("SELECT array_transform([t.number], v -> v + 3.0) FROM {t}")),
        ["[13.0]", "[43.0]", "[63.0]"]
    );
    assert_eq!(
        sorted(rows(
            "SELECT array_transform([1, 5, 9], v -> CASE WHEN v = 1 THEN t.number WHEN v = 5 THEN 6 ELSE 8 END) FROM {t}"
        )),
        ["[10, 6, 8]", "[40, 6, 8]", "[60, 6, 8]"]
    );
    assert_eq!(rows("SELECT array_transform([[10, 20]], v -> v[1])"), ["[10]"]);
}

#[test]
fn lambdas_inside_case_branches_run_on_the_rows_of_their_branch() {
    assert_eq!(
        sorted(rows(
            "SELECT t.number, CASE WHEN t.number > 30 THEN array_transform(t.list, v -> v+1) \
             ELSE array_transform(t.list, v -> v*2) END FROM {t}"
        )),
        ["10|[2, 100]", "40|[5, 51]", "60|[8, 51]"]
    );
    assert_eq!(
        sorted(rows(
            "SELECT t.list, CASE \
             WHEN array_any_match(t.list, v -> v == 1) THEN array_transform(t.list, v -> v + 1) \
             WHEN array_any_match(t.list, v -> v == 4) THEN array_transform(t.list, v -> v + 2) \
             WHEN array_any_match(t.list, v -> v == 7) THEN array_transform(t.list, v -> v + 3) END FROM {t}"
        )),
        ["[1, 50]|[2, 51]", "[4, 50]|[6, 52]", "[7, 50]|[10, 53]"]
    );
}

#[test]
fn null_and_empty_lists_keep_their_shape() {
    assert_eq!(
        rows("SELECT array_transform(list, a -> a+1) FROM {with_null_list}"),
        ["[2, 3]", "NULL"]
    );
    assert_eq!(rows("SELECT array_transform([], v -> v+1)"), ["[]"]);
    assert_eq!(rows("SELECT array_transform(NULL, x -> x * 2)"), ["NULL"]);
}

#[test]
fn array_filter_keeps_the_elements_its_lambda_holds_true_for() {
    assert_eq!(rows("SELECT array_filter([1, 2, 3, 4, 5], v -> v > 2)"), ["[3, 4, 5]"]);
    assert_eq!(rows("SELECT list_filter([1, 2, 3, 4, 5], v -> v > 2)"), ["[3, 4, 5]"]);
    assert_eq!(
        sorted(rows("SELECT array_filter(list, v -> v > t.number) FROM {t}")),
        ["[50]", "[50]", "[]"]
    );
    assert_eq!(
        rows("SELECT array_filter(list, v -> v > 1) FROM {with_null_list}"),
        ["[2]", "NULL"]
    );
    assert_eq!(rows("SELECT array_filter([1, 2, 3], v -> true)"), ["[1, 2, 3]"]);
    assert_eq!(rows("SELECT array_filter([1, 2, 3], v -> false)"), ["[]"]);
    assert_eq!(
        rows("SELECT array_filter([1, 2, 3], v -> CASE WHEN v = 2 THEN NULL ELSE v > 1 END)"),
        ["[3]"]
    );
    assert_eq!(rows("SELECT array_filter([1, 2, 3], v -> CAST(NULL AS BOOLEAN))"), ["[]"]);
    // The record says `[NULL, 3]`: its runner writes a null element as `NULL`. The text of a list value, here as in
    // the original (its plan shows `List([, 3])`), leaves a null element empty.
    assert_eq!(rows("SELECT array_filter([NULL, 1, 3], v -> v IS NULL OR v > 2)"), ["[, 3]"]);
    assert_eq!(rows("SELECT array_filter(NULL, x -> x > 2)"), ["NULL"]);
}

#[test]
fn filters_and_transforms_compose() {
    assert_eq!(
        rows("SELECT array_transform(array_filter([1, 2, 3, 4, 5], v -> v > 2), v -> v * 10)"),
        ["[30, 40, 50]"]
    );
    assert_eq!(
        rows("SELECT array_filter(array_transform([1, 2, 3, 4, 5], v -> v * 2), v -> v > 4)"),
        ["[6, 8, 10]"]
    );
    assert_eq!(
        rows(
            "SELECT array_filter(array_filter([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], v -> v % 2 = 0), v -> v > 5)"
        ),
        ["[6, 8, 10]"]
    );
    assert_eq!(
        rows(
            "SELECT array_transform(array_filter(list, v -> v > 1), v -> v * 3) FROM {with_null_list}"
        ),
        ["[6]", "NULL"]
    );
}

#[test]
fn array_first_gives_the_first_element_its_lambda_holds_true_for() {
    assert_eq!(rows("SELECT array_first([1, 2, 3, 4], x -> x > 2)"), ["3"]);
    assert_eq!(rows("SELECT list_first([1, 2, 3, 4], x -> x > 2)"), ["3"]);
    assert_eq!(rows("SELECT array_first([1, 2, 3], x -> x > 5)"), ["NULL"]);
    assert_eq!(rows("SELECT array_first([1, 2, NULL, 4], x -> x > 2)"), ["4"]);
    assert_eq!(rows("SELECT array_first([10, 20, 30], x -> true)"), ["10"]);
    assert_eq!(rows("SELECT array_first(['a', 'bb', 'ccc'], x -> length(x) > 1)"), ["bb"]);
    assert_eq!(
        sorted(rows("SELECT array_first(list, x -> x > number) FROM {t}")),
        ["50", "50", "NULL"]
    );
}

#[test]
fn array_any_match_tells_whether_an_element_holds_its_lambda() {
    assert_eq!(rows("SELECT array_any_match([1, 2, 3], x -> x > 2)"), ["true"]);
    assert_eq!(rows("SELECT any_match([1, 2, 3], x -> x > 5)"), ["false"]);
    assert_eq!(rows("SELECT list_any_match([], x -> x > 5)"), ["false"]);
}

#[test]
fn wrong_calls_are_refused_in_the_words_of_the_original() {
    assert_eq!(
        error("SELECT array_transform()"),
        "Error during planning: The function 'array_transform' expected 2 argument(s) but received 0"
    );
    assert!(
        error("SELECT array_transform(1, v -> v*2)")
            .contains("array_transform expected a list as first argument, got Int64")
    );
    assert!(error("SELECT array_transform(v -> v*2, [1, 2])").contains(
        "The function 'array_transform' expected a value at position 0 but received a lambda"
    ));
    assert!(
        error("SELECT array_transform([1, 2], (e, i, j) -> i)")
            .contains("lambda defined 3 params but UDF support only 1")
    );
    assert!(
        error("SELECT array_transform([1], (v, v) -> v*2)")
            .contains("lambda parameters names must be unique, got (v, v)")
    );
    assert!(
        error("SELECT array_filter(1, v -> v > 0)")
            .contains("array_filter expected a list as first argument, got Int64")
    );
    assert!(error("SELECT array_filter(v -> v > 0, [1, 2, 3])").contains(
        "The function 'array_filter' expected a value at position 0 but received a lambda"
    ));
}

#[test]
fn a_lambda_where_no_function_over_lambdas_takes_it_is_an_unsupported_node() {
    let abs = error("SELECT abs(v -> v)");
    assert!(abs.starts_with("This feature is not implemented: Unsupported ast node in sqltorel: Lambda(LambdaFunction { params: One(LambdaFunctionParameter { name: Ident { value: \"v\""), "{abs}");
    assert!(abs.ends_with("syntax: Arrow })"), "{abs}");
    let nested = error("SELECT array_transform([1], v -> v -> v+1)");
    assert!(nested.contains("Unsupported ast node in sqltorel: Lambda(LambdaFunction"), "{nested}");
    assert!(nested.contains("op: Plus"), "{nested}");
}

#[test]
fn a_typed_lambda_parameter_is_not_supported() {
    assert!(
        error("SELECT array_transform([1], v INT -> v)")
            .contains("Lambda parameters with explicit data types are not supported")
    );
}
