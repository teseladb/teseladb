//! Tests of statements the read-only grammar keeps and the tests brought with the code do not reach: each is
//! analysed and written back as the same text, or refused with the error that says where.

use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::{Parser, ParserError};

fn one(sql: &str) -> Result<Statement, ParserError> {
    let mut statements = Parser::parse_sql(&Dialect, sql)?;
    assert_eq!(statements.len(), 1, "{sql}");
    Ok(statements.remove(0))
}

fn written_back(sql: &str) {
    assert_eq!(one(sql).map(|statement| statement.to_string()), Ok(sql.to_string()));
}

fn refused(sql: &str, message: &str) {
    assert_eq!(one(sql), Err(ParserError::ParserError(message.to_string())), "{sql}");
}

#[test]
fn end_closes_a_transaction_as_commit_does() {
    written_back("END");
    written_back("END AND CHAIN");
    assert_eq!(
        one("END AND NO CHAIN").map(|statement| statement.to_string()),
        Ok("END".to_string())
    );
    assert!(matches!(one("END"), Ok(Statement::Commit { end: true, chain: false, .. })));
}

#[test]
fn a_query_is_not_a_table_by_its_name() {
    refused(
        "SELECT a FROM u UNION TABLE t",
        "Expected: SELECT, VALUES, or a subquery in the query body, found: TABLE at Line: 1, Column: 23",
    );
}

#[test]
fn explain_takes_the_format_of_its_plan() {
    for format in ["TEXT", "GRAPHVIZ", "JSON", "TREE"] {
        written_back(&format!("EXPLAIN FORMAT {format} SELECT 1"));
        written_back(&format!("EXPLAIN ANALYZE VERBOSE FORMAT={format} SELECT 1"));
    }
}

#[test]
fn explain_refuses_a_format_it_does_not_know() {
    refused(
        "EXPLAIN FORMAT HTML SELECT 1",
        "Expected: fileformat, found: HTML at Line: 1, Column: 16",
    );
    refused("EXPLAIN FORMAT 1 SELECT 1", "Expected: fileformat, found: 1 at Line: 1, Column: 16");
}
