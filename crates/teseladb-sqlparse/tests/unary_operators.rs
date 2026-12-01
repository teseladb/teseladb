//! A prefix operator is written back so that the statement reads again as the same tree: a minus before an operand
//! that starts with an operator character never makes `--`, which would open a comment.

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

fn written_back(sql: &str) -> String {
    let statements = Parser::parse_sql(&Dialect, sql).unwrap();
    assert_eq!(statements.len(), 1);
    statements[0].to_string()
}

#[test]
fn a_minus_before_a_signed_operand_is_written_apart_and_reads_back_as_the_same_statement() {
    for (sql, expected) in [
        ("SELECT - - 56", "SELECT - -56"),
        ("SELECT - + cor0.col1 FROM tab0 AS cor0", "SELECT - +cor0.col1 FROM tab0 AS cor0"),
        ("SELECT -COALESCE(- + 69, 1)", "SELECT -COALESCE(- +69, 1)"),
        ("SELECT - ~ 1", "SELECT - ~ 1"),
    ] {
        let first = written_back(sql);
        assert_eq!(first, expected);
        assert_eq!(written_back(&first), first);
    }
}

#[test]
fn a_minus_before_a_word_or_a_number_stays_next_to_it_and_a_plus_never_takes_a_space() {
    assert_eq!(written_back("SELECT - a, - 1, + - 2"), "SELECT -a, -1, +-2");
}

#[test]
fn a_bitwise_not_is_written_apart_from_its_operand() {
    assert_eq!(written_back("SELECT ~a, ~ ~1"), "SELECT ~ a, ~ ~ 1");
}
