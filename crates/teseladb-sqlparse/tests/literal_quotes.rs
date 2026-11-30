//! A hex, byte or raw string literal with its quote inside is written back as the same literal.

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

fn written_back(sql: &str) -> String {
    let statements = Parser::parse_sql(&Dialect, sql).unwrap();
    assert_eq!(statements.len(), 1);
    statements[0].to_string()
}

#[test]
fn a_literal_with_a_doubled_quote_reads_back_as_the_same_statement() {
    for sql in [
        "SELECT X'it''s'",
        "SELECT B'it''s'",
        "SELECT B\"it\"\"s\"",
        "SELECT R'it''s'",
        "SELECT R\"it\"\"s\"",
    ] {
        let first = written_back(sql);
        assert_eq!(first, sql);
        assert_eq!(written_back(&first), first);
    }
}
