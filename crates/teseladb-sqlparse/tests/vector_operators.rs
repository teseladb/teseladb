//! The distance operators of the BI port (026 FR-052, contracts/sql-vector.md): `<->`, `<=>` and `<#>` read as
//! binary operators with the precedence of the other operators of the port, and write back as they were written.

use teseladb_sqlparse::ast::{BinaryOperator, Expr, SelectItem, SetExpr, Statement};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlparse::tokenizer::{Token, Tokenizer};

fn tokens(sql: &str) -> Vec<Token> {
    Tokenizer::new(&Dialect, sql)
        .tokenize()
        .expect("tokens")
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect()
}

/// The first expression of the select list of `sql`.
fn first_item(sql: &str) -> Expr {
    let statements = Parser::parse_sql(&Dialect, sql).expect("parsed");
    let [Statement::Query(query)] = statements.as_slice() else { panic!("one query: {sql}") };
    let SetExpr::Select(select) = query.body.as_ref() else { panic!("a select: {sql}") };
    match &select.projection[0] {
        SelectItem::UnnamedExpr(expr) => expr.clone(),
        other => panic!("an expression, not {other:?}"),
    }
}

fn written_back(sql: &str) -> String {
    let statements = Parser::parse_sql(&Dialect, sql).expect("parsed");
    statements[0].to_string()
}

#[test]
fn the_three_operators_are_tokens_of_their_own_with_or_without_spaces() {
    assert_eq!(tokens("a <-> b")[1], Token::LtDashGt);
    assert_eq!(tokens("a<->b")[1], Token::LtDashGt);
    assert_eq!(tokens("a <#> b")[1], Token::LtSharpGt);
    assert_eq!(tokens("a<#>b")[1], Token::LtSharpGt);
    assert_eq!(tokens("a <=> b")[1], Token::Spaceship);
    assert_eq!(Token::LtDashGt.to_string(), "<->");
    assert_eq!(Token::LtSharpGt.to_string(), "<#>");
}

#[test]
fn a_less_than_before_a_minus_or_a_sharp_word_keeps_its_meaning() {
    assert_eq!(
        tokens("a<-1"),
        vec![
            Token::make_word("a", None),
            Token::Lt,
            Token::Minus,
            Token::Number("1".into(), false)
        ]
    );
    assert_eq!(tokens("a < -b")[1], Token::Lt);
    // `#x` is an identifier of the dialect: `a<#x` compares `a` with it.
    assert_eq!(
        tokens("a<#x"),
        vec![Token::make_word("a", None), Token::Lt, Token::make_word("#x", None)]
    );
}

#[test]
fn each_operator_is_a_binary_operator_that_writes_back_as_written() {
    for (sql, op) in [
        ("SELECT a <-> b", BinaryOperator::LtDashGt),
        ("SELECT a <=> b", BinaryOperator::Spaceship),
        ("SELECT a <#> b", BinaryOperator::LtSharpGt),
    ] {
        let Expr::BinaryOp { op: read, .. } = first_item(sql) else { panic!("{sql}") };
        assert_eq!(read, op, "{sql}");
        assert_eq!(written_back(sql), sql);
    }
}

#[test]
fn the_operators_bind_tighter_than_a_comparison_and_looser_than_arithmetic() {
    let Expr::BinaryOp { left, op, .. } = first_item("SELECT a <-> b < 1") else { panic!() };
    assert_eq!(op, BinaryOperator::Lt);
    assert!(matches!(*left, Expr::BinaryOp { op: BinaryOperator::LtDashGt, .. }));
    let Expr::BinaryOp { left, op, .. } = first_item("SELECT a + b <#> c") else { panic!() };
    assert_eq!(op, BinaryOperator::LtSharpGt);
    assert!(matches!(*left, Expr::BinaryOp { op: BinaryOperator::Plus, .. }));
    let Expr::BinaryOp { right, op, .. } = first_item("SELECT a <-> b * 2") else { panic!() };
    assert_eq!(op, BinaryOperator::LtDashGt);
    assert!(matches!(*right, Expr::BinaryOp { op: BinaryOperator::Multiply, .. }));
}

#[test]
fn an_order_by_a_distance_operator_with_a_limit_reads_back() {
    let sql = "SELECT id FROM t ORDER BY v <-> CAST('[1, 2]' AS VECTOR(2)) LIMIT 3";
    assert_eq!(written_back(sql), sql);
}
