//! A `NOT` as the right operand of `LIKE` (025 FR-092): the syntax fuzzing of the introspection rewrites drew
//! `UPDATE shop.people SET a = CAST(518 AS INT) WHERE (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))`
//! (seed 1398361684) and the analyser refused it: not for its `LIKE NOT`, which reads as `264 LIKE (NOT (...))`, but
//! because the node runs no `UPDATE` (FR-022, D-200). Its filter and the shrunk forms each parse in a query and
//! their text, written back, parses to the same text again.

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

/// The text `sql` gives written back, after checking it parses and the written text parses to itself.
fn round_trip(sql: &str) -> String {
    let statements =
        Parser::parse_sql(&Dialect, sql).unwrap_or_else(|e| panic!("`{sql}` parses: {e}"));
    assert_eq!(statements.len(), 1, "{sql}");
    let written = statements[0].to_string();
    let again = Parser::parse_sql(&Dialect, &written)
        .unwrap_or_else(|e| panic!("`{written}`, written back from `{sql}`, parses: {e}"));
    assert_eq!(again.len(), 1, "{written}");
    assert_eq!(again[0].to_string(), written, "{sql}");
    written
}

#[test]
fn a_not_after_like_parses_alone() {
    round_trip("SELECT 264 LIKE NOT (lower('x'))");
}

#[test]
fn a_not_after_like_parses_around_a_call_of_two_arguments() {
    round_trip("SELECT 264 LIKE NOT (lower('x', a))");
}

#[test]
fn a_not_after_like_parses_inside_an_or() {
    round_trip("SELECT (264 LIKE NOT (lower('x')) OR x)");
    round_trip("SELECT (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))");
}

#[test]
fn a_not_after_like_parses_in_the_filter_of_a_query() {
    round_trip("SELECT a FROM t WHERE 264 LIKE NOT (lower('x'))");
    round_trip("SELECT a FROM t WHERE (264 LIKE NOT (lower('x')) OR x)");
}

#[test]
fn the_filter_the_fuzzing_drew_parses_in_a_query_and_its_update_is_refused_as_not_run() {
    // The node runs no UPDATE (025 FR-022, D-200): the analyser refuses it by its first keyword. Its filter parses
    // in a query.
    round_trip(
        "SELECT a FROM shop.people \
         WHERE (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))",
    );
    let update = "UPDATE shop.people SET a = CAST(518 AS INT) \
                  WHERE (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))";
    let refused =
        Parser::parse_sql(&Dialect, update).expect_err("an UPDATE is refused").to_string();
    assert!(refused.contains("not supported: UPDATE"), "{refused}");
}

#[test]
fn a_not_after_another_comparison_parses() {
    for sql in ["SELECT 1 = NOT (a)", "SELECT 1 <> NOT (a) OR b", "SELECT a ILIKE NOT (b)"] {
        round_trip(sql);
    }
}
