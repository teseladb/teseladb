//! A `NOT` as the right operand of `LIKE` (025 FR-092): the syntax fuzzing of the introspection rewrites drew
//! `UPDATE shop.people SET a = CAST(518 AS INT) WHERE (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))`
//! (seed 1398361684) and the analyser refused it, where a prefix `NOT` has no precedence check and the statement
//! reads as `264 LIKE (NOT (...))`. The statement and its shrunk forms each parse and their text, written back,
//! parses to the same text again.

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
fn a_not_after_like_parses_in_the_filter_of_an_update() {
    round_trip("UPDATE t SET a = 1 WHERE 264 LIKE NOT (lower('x'))");
    round_trip("UPDATE t SET a = 1 WHERE (264 LIKE NOT (lower('x')) OR x)");
}

#[test]
fn the_statement_the_fuzzing_drew_parses() {
    round_trip(
        "UPDATE shop.people SET a = CAST(518 AS INT) \
         WHERE (264 LIKE NOT (lower('{0}', a, i.b)) OR CAST(189 AS BIGINT))",
    );
}

#[test]
fn a_not_after_another_comparison_parses() {
    for sql in ["SELECT 1 = NOT (a)", "SELECT 1 <> NOT (a) OR b", "SELECT a ILIKE NOT (b)"] {
        round_trip(sql);
    }
}
