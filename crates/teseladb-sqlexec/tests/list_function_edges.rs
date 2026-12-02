//! Edges of the list functions and of the regular expressions written in SQL (025 T043, T212): lists of lists of
//! the large kind, null rows, replacements limited by a count, operators between lists and values, and the error
//! of a pattern that does not compile reported for the row that reached it, as the original answers each one.

mod sql;

use sql::Catalogue;

/// `sql` with `{cast}` replaced by the name of the function that casts to a type named by a text.
fn typed(sql: &str) -> String {
    sql.replace("{cast}", teseladb_names::SQL_FN_CAST_BY_TYPE_NAME)
}

fn rows(sql: &str) -> Vec<String> {
    Catalogue::new().rows(&typed(sql))
}

fn error(sql: &str) -> String {
    match Catalogue::new().run_with(&typed(sql), None) {
        Ok(_) => panic!("{sql} gave rows"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn removing_a_large_list_from_a_list_of_them_keeps_the_others() {
    assert_eq!(
        rows(
            "SELECT array_remove({cast}([[1], [2]], 'List(LargeList(Int64))'), {cast}([1], 'LargeList(Int64)'))"
        ),
        ["[[2]]"]
    );
}

#[test]
fn dimensions_and_lengths_of_null_rows_are_null() {
    assert_eq!(
        rows("SELECT array_dims(l), array_length(l) FROM (VALUES ([1, 2]), (NULL)) AS t(l)"),
        ["[2]|2", "NULL|NULL"]
    );
}

#[test]
fn replacements_stop_at_their_count_and_removals_may_end_a_row() {
    assert_eq!(rows("SELECT array_replace_n([1, 1, 1], 1, 9, 2)"), ["[9, 9, 1]"]);
    assert_eq!(rows("SELECT array_remove_all([1, 2, 1], 1)"), ["[2]"]);
    assert_eq!(rows("SELECT array_to_string([DATE '2020-01-02'], ',')"), ["2020-01-02"]);
}

#[test]
fn a_list_contains_operator_needs_lists_on_both_sides() {
    assert_eq!(rows("SELECT [1, 2] @> [1] AS a, [1] <@ [1, 2] AS b"), ["true|true"]);
    let refused = error("SELECT [1, 2] @> 1");
    assert!(!refused.is_empty());
}

#[test]
fn a_pattern_that_does_not_compile_is_reported_for_the_first_row_that_reaches_it() {
    // The row with a NULL value never compiles its pattern, nor does a row with a NULL pattern.
    let refused = error(
        "SELECT regexp_like(s, p) FROM (VALUES ('a', 'a'), (NULL, '('), ('c', NULL), ('b', '[')) AS t(s, p)",
    );
    // the error is that of '[' (an unclosed class), not of '(' (an unclosed group)
    assert!(refused.contains("missing terminating ] for character class"), "{refused}");
}
