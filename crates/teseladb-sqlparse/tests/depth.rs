//! Tests of the limit of nesting: a statement nested past it is refused with an error, whatever it nests, on the
//! stack the analyser says it needs; a statement at the limit is read.

use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::depth::{MAX_DEPTH, STACK_BYTES};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::{Parser, ParserError};

mod analysis_stack;
use analysis_stack::on_analysis_stack;

/// Far past the limit: what an attacker would send.
const FAR: usize = 10_000;

fn analyse(sql: String) -> Result<Vec<Statement>, ParserError> {
    on_analysis_stack(move || Parser::parse_sql(&Dialect, &sql))
}

/// Each construct that nests, as the text of `levels` levels of it.
fn nestings(levels: usize) -> Vec<(&'static str, String)> {
    let wrap = |open: &str, inner: &str, close: &str| {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    };
    vec![
        ("parentheses", format!("SELECT {}", wrap("(", "1", ")"))),
        ("statement parentheses", wrap("(", "SELECT 1", ")")),
        ("subquery in FROM", wrap("SELECT * FROM (", "SELECT 1", ") AS t")),
        ("subquery as a value", format!("SELECT {}", wrap("(SELECT ", "1", ")"))),
        (
            "IN subquery",
            format!("SELECT 1 WHERE 1 IN {}", wrap("(SELECT 1 WHERE 1 IN ", "(SELECT 1)", ")")),
        ),
        ("function call", format!("SELECT {}", wrap("f(", "1", ")"))),
        ("CASE", format!("SELECT {}", wrap("CASE WHEN true THEN ", "1", " END"))),
        ("NOT", format!("SELECT {}true", "NOT ".repeat(levels))),
        ("unary minus", format!("SELECT {}1", "- ".repeat(levels))),
        ("array", format!("SELECT {}", wrap("[", "1", "]"))),
        ("cast", format!("SELECT {}", wrap("CAST(", "1", " AS INT)"))),
        ("array type", format!("SELECT CAST(x AS {})", wrap("ARRAY<", "INT", ">"))),
        ("common table expression", wrap("WITH t AS (", "SELECT 1", ") SELECT * FROM t")),
        ("set operation", wrap("(SELECT 1 UNION ", "SELECT 1", ")")),
        ("join in parentheses", format!("SELECT * FROM {}", wrap("(a JOIN ", "b", " ON true)"))),
        ("EXISTS", format!("SELECT 1 WHERE {}", wrap("EXISTS (SELECT 1 WHERE ", "true", ")"))),
        ("interval", format!("SELECT {}", wrap("INTERVAL (", "1", ") DAY"))),
    ]
}

#[test]
fn ten_thousand_parentheses_are_an_error_of_depth() {
    let sql = format!("SELECT {}1{}", "(".repeat(FAR), ")".repeat(FAR));
    assert_eq!(analyse(sql), Err(ParserError::RecursionLimitExceeded));
}

#[test]
fn whatever_nests_past_the_limit_is_an_error_of_depth_and_never_an_overflow() {
    for (construct, sql) in nestings(FAR) {
        assert_eq!(analyse(sql), Err(ParserError::RecursionLimitExceeded), "{construct}");
    }
}

#[test]
fn a_few_levels_of_everything_are_read() {
    for (construct, sql) in nestings(8) {
        assert!(analyse(sql.clone()).is_ok(), "{construct}: {sql}");
    }
}

#[test]
fn the_limit_is_128_levels_and_no_caller_raises_it() {
    assert_eq!(MAX_DEPTH, 128);
    // A statement takes four levels before its first parenthesis: the statement, its query and its expression.
    const OF_THE_STATEMENT: usize = 4;
    let nested = |levels: usize| format!("SELECT {}1{}", "(".repeat(levels), ")".repeat(levels));
    assert!(analyse(nested(MAX_DEPTH - OF_THE_STATEMENT)).is_ok());
    assert_eq!(
        analyse(nested(MAX_DEPTH - OF_THE_STATEMENT + 1)),
        Err(ParserError::RecursionLimitExceeded)
    );
    let raised = on_analysis_stack(move || {
        Parser::new(&Dialect)
            .with_recursion_limit(100 * MAX_DEPTH)
            .try_with_sql(&nested(MAX_DEPTH + 1))?
            .parse_statements()
    });
    assert_eq!(raised, Err(ParserError::RecursionLimitExceeded));
}

#[test]
fn a_caller_may_lower_the_limit() {
    let lowered = on_analysis_stack(|| {
        Parser::new(&Dialect)
            .with_recursion_limit(3)
            .try_with_sql("SELECT ((((1))))")?
            .parse_statements()
    });
    assert_eq!(lowered, Err(ParserError::RecursionLimitExceeded));
}

#[test]
fn the_stack_of_an_analysis_is_a_few_mebibytes() {
    // Who runs the analyser reserves this much for it: a figure to keep an eye on.
    assert!((2 << 20..=8 << 20).contains(&STACK_BYTES), "{STACK_BYTES}");
}
