//! Tests of the limit of nesting: a statement nested past it is refused with an error, whatever it nests, on the
//! stack the analyser says it needs; a statement at the limit is read.

use std::hash::{Hash, Hasher};

use teseladb_sqlparse::ast::{BinaryOperator, Expr, SetExpr, Statement, visit_expressions};
use teseladb_sqlparse::depth::{BALANCED_FROM, MAX_DEPTH, MAX_HEIGHT, STACK_BYTES};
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

/// Each construct that chains without nesting, as the text of `links` links of it.
fn chains(links: usize) -> Vec<(&'static str, String)> {
    let pivot = " PIVOT(sum(a) FOR b IN ('x'))";
    vec![
        ("sum", format!("SELECT 1{}", " + 1".repeat(links))),
        ("concatenation", format!("SELECT 'a'{}", " || 'a'".repeat(links))),
        ("comparison", format!("SELECT 1{}", " = 1".repeat(links))),
        ("cast", format!("SELECT 1{}", "::INT".repeat(links))),
        ("IS NULL", format!("SELECT 1{}", " IS NULL".repeat(links))),
        ("time zone", format!("SELECT a{}", " AT TIME ZONE 'UTC'".repeat(links))),
        ("LIKE", format!("SELECT 'a'{}", " LIKE 'a'".repeat(links))),
        ("XOR", format!("SELECT true{}", " XOR true".repeat(links))),
        ("UNION", format!("SELECT 1{}", " UNION SELECT 1".repeat(links))),
        ("UNION ALL", format!("SELECT 1{}", " UNION ALL SELECT 1".repeat(links))),
        ("INTERSECT", format!("SELECT 1{}", " INTERSECT SELECT 1".repeat(links))),
        ("EXCEPT", format!("SELECT 1{}", " EXCEPT SELECT 1".repeat(links))),
        ("array type", format!("SELECT CAST(a AS INT{})", "[]".repeat(links))),
        ("PIVOT", format!("SELECT * FROM t{}", pivot.repeat(links))),
    ]
}

/// Every operation that walks a tree to its bottom, run where the analysis runs.
fn walked_on_the_analysis_stack(sql: String, what: &'static str) {
    on_analysis_stack(move || {
        let read = Parser::parse_sql(&Dialect, &sql).unwrap_or_else(|e| panic!("{what}: {e}"));
        let shown = read[0].to_string();
        assert_eq!(
            Parser::parse_sql(&Dialect, &shown).as_ref(),
            Ok(&read),
            "{what}: shown and read again"
        );
        assert!(format!("{read:?}").len() > shown.len(), "{what}");
        let copy = read.clone();
        assert!(copy == read, "{what}");
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        read.hash(&mut hasher);
        let mut other = std::collections::hash_map::DefaultHasher::new();
        copy.hash(&mut other);
        assert_eq!(hasher.finish(), other.finish(), "{what}");
        let mut expressions = 0usize;
        let _ = visit_expressions(&read, |_: &Expr| {
            expressions += 1;
            std::ops::ControlFlow::<()>::Continue(())
        });
        assert!(expressions > 0, "{what}");
        drop(copy);
        drop(read);
    });
}

fn filter(sql: &str) -> Expr {
    let mut read = Parser::parse_sql(&Dialect, sql).expect("a statement");
    let Statement::Query(query) = read.remove(0) else { panic!("a query") };
    let SetExpr::Select(select) = *query.body else { panic!("a SELECT") };
    select.selection.expect("a filter")
}

/// The levels of an expression made of binary operations, counted without recursion.
fn height(expr: &Expr) -> usize {
    let (mut tallest, mut left) = (0, vec![(expr, 1usize)]);
    while let Some((expr, level)) = left.pop() {
        tallest = tallest.max(level);
        if let Expr::BinaryOp { left: one, right: other, .. } = expr {
            left.push((one, level + 1));
            left.push((other, level + 1));
        }
    }
    tallest
}

#[test]
fn a_million_terms_chained_without_parentheses_are_an_error_of_depth() {
    let sql = format!("SELECT 1{}", " + 1".repeat(1_000_000));
    assert_eq!(analyse(sql), Err(ParserError::RecursionLimitExceeded));
}

#[test]
fn whatever_chains_past_the_limit_is_an_error_of_depth_and_never_an_overflow() {
    for (construct, sql) in chains(100_000) {
        assert_eq!(analyse(sql), Err(ParserError::RecursionLimitExceeded), "{construct}");
    }
}

#[test]
fn a_chain_up_to_the_limit_is_read_and_walked_on_the_stack_of_the_analysis() {
    for at in 0..chains(1).len() {
        let reads = |links: usize| analyse(chains(links).swap_remove(at).1).is_ok();
        // The longest chain of this construct that is read.
        let (mut most, mut over) = (1, MAX_HEIGHT + 1);
        assert!(reads(most) && !reads(over), "{}", chains(1)[at].0);
        while over - most > 1 {
            let middle = (most + over) / 2;
            if reads(middle) {
                most = middle;
            } else {
                over = middle;
            }
        }
        let (construct, sql) = chains(most).swap_remove(at);
        assert!(most >= MAX_HEIGHT - 16, "{construct}: only {most} links are read");
        walked_on_the_analysis_stack(sql, construct);
    }
}

#[test]
fn the_tree_is_never_taller_than_the_limit_however_nesting_and_chains_mix() {
    // Chains inside parentheses inside chains: each level of nesting holds a chain of its own.
    let nested = |levels: usize, links: usize| {
        let chain = " + 1".repeat(links);
        format!("SELECT {}1{chain}{}", "(".repeat(levels), format!("){chain}").repeat(levels))
    };
    assert!(analyse(nested(20, 40)).is_ok(), "860 levels");
    assert_eq!(analyse(nested(20, 60)), Err(ParserError::RecursionLimitExceeded), "1,280 levels");
    assert_eq!(analyse(nested(100, 12)), Err(ParserError::RecursionLimitExceeded), "1,300 levels");
    walked_on_the_analysis_stack(nested(100, 8), "chains in parentheses");
    // Chains side by side do not add up: each argument is a tree of its own.
    let side_by_side =
        format!("SELECT f({})", vec![format!("1{}", " + 1".repeat(900)); 50].join(", "));
    walked_on_the_analysis_stack(side_by_side, "chains side by side");
}

#[test]
fn a_long_run_of_the_same_and_or_or_is_kept_as_a_balanced_tree() {
    for word in ["OR", "AND"] {
        let sql = format!("SELECT 1 WHERE a = 0{}", format!(" {word} a = 1").repeat(100_000));
        let tree = on_analysis_stack({
            let sql = sql.clone();
            move || filter(&sql)
        });
        assert!(height(&tree) < 64, "{word}: {} levels", height(&tree));
        assert_eq!(
            format!("SELECT 1 WHERE {tree}"),
            sql,
            "{word}: the conditions keep their order"
        );
        drop(tree);
        walked_on_the_analysis_stack(sql, word);
    }
    // `AND` binds tighter: this is one long run of `OR` whose operands are short runs of `AND`.
    let in_turns = format!("SELECT 1 WHERE a{}", " AND b OR c".repeat(100_000));
    let tree = on_analysis_stack({
        let sql = in_turns.clone();
        move || filter(&sql)
    });
    assert!(height(&tree) < 64, "{} levels", height(&tree));
    drop(tree);
    walked_on_the_analysis_stack(in_turns, "AND and OR in turns");
}

#[test]
fn a_short_run_keeps_the_shape_it_always_had() {
    let left_deep = |tree: &Expr, operands: usize, op: &BinaryOperator| {
        let (mut at, mut seen) = (tree, 1);
        while let Expr::BinaryOp { left, op: found, right } = at {
            assert_eq!(found, op);
            assert!(!matches!(**right, Expr::BinaryOp { op: ref inner, .. } if inner == op));
            (at, seen) = (left, seen + 1);
        }
        seen == operands
    };
    let run = |operands: usize, word: &str| {
        filter(&format!("SELECT 1 WHERE a{}", format!(" {word} a").repeat(operands - 1)))
    };
    assert!(left_deep(&run(4, "AND"), 4, &BinaryOperator::And));
    assert!(left_deep(&run(BALANCED_FROM, "OR"), BALANCED_FROM, &BinaryOperator::Or));
    assert_eq!(height(&run(BALANCED_FROM, "OR")), BALANCED_FROM);
    // One operand more and the run is balanced: 33 operands take six levels over the operands.
    assert_eq!(height(&run(BALANCED_FROM + 1, "OR")), 7);
    assert_eq!(height(&run(BALANCED_FROM + 1, "AND")), 7);
    // A run ends where the operator changes: `AND` binds tighter and each run is balanced by itself.
    let mixed = filter("SELECT 1 WHERE a AND b OR c AND d OR e");
    assert_eq!(mixed.to_string(), "a AND b OR c AND d OR e");
    let Expr::BinaryOp { left, op: BinaryOperator::Or, right } = &mixed else {
        panic!("an OR at the top")
    };
    assert_eq!(right.to_string(), "e");
    assert_eq!(left.to_string(), "a AND b OR c AND d");
}

#[test]
fn an_and_before_a_quantifier_is_the_error_it_always_was() {
    let error =
        analyse("SELECT 1 WHERE a AND ANY(b)".to_owned()).expect_err("AND is no comparison");
    assert!(error.to_string().contains("as comparison operator"), "{error}");
}

#[test]
fn the_tree_may_be_a_thousand_levels_tall() {
    assert_eq!(MAX_HEIGHT, 1_024);
    // A chain of a thousand terms is read: what the tests of the analyser always asked of it.
    assert!(analyse(format!("SELECT 1{}", " + 1".repeat(999))).is_ok());
    assert_eq!(BALANCED_FROM, 32);
}
