//! `EXPLAIN (` opens a list of options, or a query in parentheses when what follows starts one: the grammar of
//! EXPLAIN the original's own reader has (025 FR-009), found by the planner's oracle.

use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

fn explained(sql: &str) -> (Option<usize>, String) {
    let mut statements = Parser::parse_sql(&Dialect, sql).expect(sql);
    match statements.remove(0) {
        Statement::Explain { options, statement, .. } => {
            (options.map(|o| o.len()), statement.to_string())
        }
        other => panic!("not an EXPLAIN: {other}"),
    }
}

#[test]
fn a_query_in_parentheses_after_explain_is_the_statement_explained() {
    let (options, statement) = explained("EXPLAIN (SELECT a FROM t ORDER BY a)");
    assert_eq!(options, None);
    assert_eq!(statement, "(SELECT a FROM t ORDER BY a)");

    let (options, statement) =
        explained("EXPLAIN (SELECT a FROM t EXCEPT SELECT a FROM u) UNION ALL (SELECT a FROM u)");
    assert_eq!(options, None);
    assert!(statement.contains("UNION ALL"), "{statement}");

    let (options, _) = explained("EXPLAIN ((SELECT 1))");
    assert_eq!(options, None);
    let (options, _) = explained("EXPLAIN (WITH x AS (SELECT 1) SELECT * FROM x)");
    assert_eq!(options, None);
    let (options, _) = explained("EXPLAIN (VALUES (1))");
    assert_eq!(options, None);
}

#[test]
fn options_in_parentheses_after_explain_stay_options() {
    let (options, statement) = explained("EXPLAIN (ANALYZE, VERBOSE true) SELECT 1");
    assert_eq!(options, Some(2));
    assert_eq!(statement, "SELECT 1");
}
