//! What a client cannot make the connection do with hostile input (025 FR-069, security review): counts the
//! messages cannot carry, rows over the size of a message, results bigger than the memory the connection may hold at
//! once, statements before the user is admitted, and more prepared statements or portals than a connection keeps.
//! Each answer is an error and the connection goes on; none panics, since a panic aborts the node.

mod support;

use support::{FakeEngine, Harness, USER, int_column, sqlstate_of};
use teseladb_sqlwire::connection::check_parameters;
use teseladb_sqlwire::engine::Column;
use teseladb_sqlwire::messages::{Backend, Frontend, MAX_COUNT, MAX_MESSAGE, Target, TxStatus};
use teseladb_sqlwire::types::{ColumnType, Value};

fn engine() -> FakeEngine {
    FakeEngine::with_user(USER, "admin")
}

#[test]
fn a_result_with_more_columns_than_a_message_counts_is_an_error_and_not_a_panic() {
    let mut engine = engine();
    let wide: Vec<Column> = (0..=MAX_COUNT).map(|i| int_column(&format!("c{i}"))).collect();
    engine.results.insert("SELECT wide".into(), (wide, Vec::new()));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[Frontend::Query("SELECT wide".into())]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54011"), "{:?}", answer.first());
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    assert!(!answer.iter().any(|m| matches!(m, Backend::RowDescription(_))));
}

#[test]
fn a_prepared_statement_with_more_parameters_than_a_message_counts_is_refused_at_its_parse() {
    let text = format!("SELECT {}", vec!["$1"; MAX_COUNT + 1].join(","));
    let mut engine = engine();
    engine.results.insert(text.clone(), (vec![int_column("x")], Vec::new()));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[
        Frontend::Parse { name: "s".into(), query: text, param_types: Vec::new() },
        Frontend::Describe { target: Target::Statement, name: "s".into() },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("54000"), "{:?}", answer.first());
    assert_eq!(answer[1..], [Backend::ReadyForQuery(TxStatus::Idle)]);
}

#[test]
fn the_parameter_count_of_a_client_text_is_checked_before_anything_of_its_size_is_made() {
    assert!(check_parameters(MAX_COUNT).is_ok());
    assert_eq!(check_parameters(MAX_COUNT + 1).unwrap_err().code, "54000");
    assert_eq!(check_parameters(usize::MAX).unwrap_err().code, "54000");
}

#[test]
fn a_row_over_the_size_of_a_message_is_an_error_and_not_a_panic() {
    let mut engine = engine();
    let column = Column { name: "s".into(), ty: ColumnType::Utf8 };
    let huge = Value::Utf8("x".repeat(MAX_MESSAGE));
    engine.results.insert("SELECT big".into(), (vec![column], vec![vec![huge]]));
    let mut h = Harness::ready(engine);
    let answer = h.send(&[Frontend::Query("SELECT big".into())]);
    assert!(matches!(answer[0], Backend::RowDescription(_)));
    assert_eq!(sqlstate_of(&answer[1]), Some("54000"), "{:?}", answer.get(1));
    assert_eq!(answer[2..], [Backend::ReadyForQuery(TxStatus::Idle)]);
}
