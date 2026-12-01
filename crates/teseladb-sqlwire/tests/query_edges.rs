//! The query flows in the cases the common tools rarely reach (025 FR-069): statements the connection answers
//! itself through a prepared statement, portals run again after their end, rows that fail half way, formats of
//! the result shorter than its columns, and the splitting of texts whose quotes or comments never end.

mod support;

use support::{FakeEngine, Harness, USER, int_column, sqlstate_of};
use teseladb_sqlwire::errors::{SqlError, sqlstate};
use teseladb_sqlwire::messages::{Backend, Frontend, Target, TxStatus};
use teseladb_sqlwire::simple::{Kind, classify, is_blank, split};
use teseladb_sqlwire::types::Value;

fn ready() -> Harness {
    Harness::ready(FakeEngine::with_user(USER, "admin"))
}

fn parse(name: &str, query: &str) -> Frontend {
    Frontend::Parse { name: name.into(), query: query.into(), param_types: vec![] }
}

fn bind(portal: &str, statement: &str) -> Frontend {
    Frontend::Bind {
        portal: portal.into(),
        statement: statement.into(),
        param_formats: vec![],
        params: vec![],
        result_formats: vec![],
    }
}

fn execute(portal: &str, max_rows: i32) -> Frontend {
    Frontend::Execute { portal: portal.into(), max_rows }
}

#[test]
fn every_statement_kind_is_told_apart_by_its_first_words() {
    assert_eq!(classify("END"), Kind::End("COMMIT"));
    assert_eq!(classify("abort"), Kind::End("ROLLBACK"));
    assert_eq!(classify("deallocate"), Kind::Deallocate(None));
    assert_eq!(classify("DEALLOCATE ALL"), Kind::Deallocate(None));
    assert_eq!(classify("deallocate prepare all"), Kind::Deallocate(None));
    assert_eq!(classify("deallocate s1"), Kind::Deallocate(Some("s1".into())));
    assert_eq!(classify("START"), Kind::Run, "start without transaction is the engine's");
    assert_eq!(classify("DISCARD PLANS"), Kind::Run);
    assert_eq!(classify("discard all"), Kind::DiscardAll);
    assert_eq!(classify("-- only a comment"), Kind::Empty);
    assert_eq!(classify("/* never closed SELECT 1"), Kind::Empty);
    assert_eq!(classify("-- a note\nSELECT 1"), Kind::Run);
    assert_eq!(classify("vacuum t"), Kind::Refused("VACUUM".into()));
    assert!(is_blank("  /* a */ -- b"));
    assert!(!is_blank("x"));
}

#[test]
fn quotes_dollar_tags_and_comments_that_never_end_keep_the_rest_in_one_statement() {
    assert_eq!(split("SELECT 'open; x"), ["SELECT 'open; x"]);
    assert_eq!(split("SELECT \"open; x"), ["SELECT \"open; x"]);
    assert_eq!(split("SELECT $a$ never; closed"), ["SELECT $a$ never; closed"]);
    assert_eq!(split("SELECT /* open; x"), ["SELECT /* open; x"]);
    assert_eq!(split("SELECT 1 -- note; x"), ["SELECT 1 -- note; x"]);
    // A dollar that starts no tag is an ordinary character.
    assert_eq!(split("SELECT $1$; x"), ["SELECT $1$", " x"]);
    assert_eq!(split("SELECT $a; x"), ["SELECT $a", " x"]);
    // A last statement of symbols alone is not blank: it stays, for the engine to refuse.
    assert_eq!(split("SELECT 1; $"), ["SELECT 1", " $"]);
    assert_eq!(split("SELECT 1;  "), ["SELECT 1"], "a blank last statement is dropped");
}

/// An engine that does not say which reported parameters changed reports none: no `ParameterStatus` follows its
/// statements.
#[test]
fn an_engine_reports_no_changed_parameters_by_default() {
    use teseladb_sqlwire::engine::{Description, Engine, Outcome, SessionInfo};
    use teseladb_sqlwire::types::Context;
    struct Fixed;
    impl Engine for Fixed {
        fn credentials(
            &mut self,
            _user: &str,
            _auth_source: &str,
        ) -> Option<teseladb_auth::scram::Credentials> {
            None
        }
        fn describe(
            &mut self,
            _session: &SessionInfo,
            _sql: &str,
            _param_types: &[u32],
        ) -> Result<Description, SqlError> {
            Ok(Description { param_types: Vec::new(), columns: None })
        }
        fn execute(
            &mut self,
            _session: &SessionInfo,
            _sql: &str,
            _params: &[Value],
        ) -> Result<Outcome, SqlError> {
            Ok(Outcome::Command("SET".into()))
        }
        fn context(&self, _session: &SessionInfo) -> Context {
            Context::default()
        }
    }
    assert!(Fixed.reported_changes().is_empty());
}

/// A slash that opens no comment is division, and inside a comment a lone slash or star neither nests nor closes
/// it: the `;` there stays in the comment.
#[test]
fn a_lone_slash_or_star_neither_opens_nor_closes_a_comment() {
    assert_eq!(split("SELECT 4 / 2; x"), ["SELECT 4 / 2", " x"]);
    assert_eq!(split("SELECT 1 /* a / b * c; */ ; x"), ["SELECT 1 /* a / b * c; */ ", " x"]);
}

#[test]
fn a_statement_of_symbols_alone_is_an_error_of_syntax_not_an_empty_one() {
    assert!(!is_blank(" $ "));
    assert_eq!(classify(" $ "), Kind::Run);
    let mut h = ready();
    let answer = h.send(&[Frontend::Query("SELECT n FROM t; $".into())]);
    let n = answer.len();
    assert_eq!(answer[n - 3], Backend::CommandComplete("SELECT 5".into()));
    assert_eq!(sqlstate_of(&answer[n - 2]), Some(sqlstate::SYNTAX_ERROR), "{answer:?}");
    assert_eq!(answer[n - 1], Backend::ReadyForQuery(TxStatus::Idle));
    let answer = h.send(&[Frontend::Query(";".into())]);
    assert_eq!(answer[0], Backend::EmptyQueryResponse, "a lone `;` is still empty");
    let answer = h.send(&[parse("", "$"), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::SYNTAX_ERROR), "{answer:?}");
}

#[test]
fn a_prepared_transaction_statement_is_answered_by_the_connection() {
    let mut h = ready();
    let answer = h.send(&[
        parse("b", "BEGIN"),
        Frontend::Describe { target: Target::Statement, name: "b".into() },
        bind("p", "b"),
        Frontend::Describe { target: Target::Portal, name: "p".into() },
        execute("p", 0),
        Frontend::Sync,
    ]);
    assert_eq!(
        answer,
        [
            Backend::ParseComplete,
            Backend::ParameterDescription(vec![]),
            Backend::NoData,
            Backend::BindComplete,
            Backend::NoData,
            Backend::CommandComplete("BEGIN".into()),
            Backend::ReadyForQuery(TxStatus::InTransaction),
        ]
    );
    assert!(h.engine.executed.is_empty(), "the engine never saw it");
}

#[test]
fn a_prepared_empty_statement_answers_empty_and_a_prepared_setting_completes_with_its_tag() {
    let mut h = ready();
    let answer = h.send(&[parse("", ""), bind("", ""), execute("", 0), Frontend::Sync]);
    assert_eq!(answer[2], Backend::EmptyQueryResponse);
    let answer =
        h.send(&[parse("", "SET work_mem = 1"), bind("", ""), execute("", 0), Frontend::Sync]);
    assert_eq!(answer[2], Backend::CommandComplete("SET".into()));
}

#[test]
fn a_portal_that_ended_completes_again_with_no_rows() {
    let mut h = ready();
    let answer = h.send(&[
        parse("s", "SELECT n FROM t"),
        bind("p", "s"),
        execute("p", -1),
        execute("p", 0),
        Frontend::Sync,
    ]);
    let rows = answer.iter().filter(|m| matches!(m, Backend::DataRow(_))).count();
    assert_eq!(rows, 5, "a negative limit sends every row");
    let n = answer.len();
    assert_eq!(answer[n - 3], Backend::CommandComplete("SELECT 5".into()));
    assert_eq!(answer[n - 2], Backend::CommandComplete("SELECT 0".into()));
}

#[test]
fn a_statement_prepared_twice_by_name_or_a_bind_of_an_unknown_one_is_an_error() {
    let mut h = ready();
    let answer =
        h.send(&[parse("s", "SELECT n FROM t"), parse("s", "SELECT n FROM t"), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[1]), Some(sqlstate::INVALID_STATEMENT_NAME));
    let answer = h.send(&[bind("", "nope"), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::INVALID_STATEMENT_NAME));
    let answer = h.send(&[
        Frontend::Describe { target: Target::Portal, name: "nope".into() },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::INVALID_CURSOR_NAME));
}

#[test]
fn formats_of_the_parameters_that_do_not_match_them_are_a_protocol_violation() {
    let mut h = ready();
    h.send(&[parse("s", "SELECT $1"), Frontend::Sync]);
    let answer = h.send(&[
        Frontend::Bind {
            portal: String::new(),
            statement: "s".into(),
            param_formats: vec![0, 0],
            params: vec![Some(b"1".to_vec())],
            result_formats: vec![],
        },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::PROTOCOL_VIOLATION));
}

#[test]
fn copies_and_function_calls_are_refused_and_flush_answers_nothing() {
    let mut h = ready();
    assert!(h.send(&[Frontend::Flush]).is_empty());
    for message in [
        Frontend::CopyDone,
        Frontend::CopyFail("stop".into()),
        Frontend::FunctionCall(vec![0, 0, 0, 1]),
    ] {
        let answer = h.send(&[
            message,
            Frontend::Close { target: Target::Statement, name: "x".into() },
            Frontend::Sync,
        ]);
        assert_eq!(sqlstate_of(&answer[0]), Some(sqlstate::FEATURE_NOT_SUPPORTED));
        assert_eq!(
            answer[1..],
            [Backend::ReadyForQuery(TxStatus::Idle)],
            "the close after the error is dropped"
        );
    }
}

fn failing_engine() -> FakeEngine {
    let mut engine = FakeEngine::with_user(USER, "admin");
    engine
        .results
        .insert("SELECT bad FROM t".into(), (vec![int_column("bad")], vec![vec![Value::Int64(1)]]));
    engine.failing_rows.insert(
        "SELECT bad FROM t".into(),
        SqlError::error(sqlstate::INVALID_PARAMETER_VALUE, "a row that cannot be read"),
    );
    engine
}

#[test]
fn a_row_that_fails_ends_the_simple_query_with_its_error() {
    let mut h = Harness::ready(failing_engine());
    let answer = h.send(&[Frontend::Query("SELECT bad FROM t; SELECT n FROM t".into())]);
    assert!(matches!(answer[0], Backend::RowDescription(_)));
    assert!(matches!(answer[1], Backend::DataRow(_)));
    assert_eq!(sqlstate_of(&answer[2]), Some(sqlstate::INVALID_PARAMETER_VALUE));
    assert_eq!(answer[3..], [Backend::ReadyForQuery(TxStatus::Idle)]);
}

#[test]
fn a_row_that_fails_ends_its_portal_and_the_portal_is_gone() {
    let mut h = Harness::ready(failing_engine());
    let answer =
        h.send(&[parse("s", "SELECT bad FROM t"), bind("p", "s"), execute("p", 0), Frontend::Sync]);
    assert!(matches!(answer[2], Backend::DataRow(_)));
    assert_eq!(sqlstate_of(&answer[3]), Some(sqlstate::INVALID_PARAMETER_VALUE));
    let again = h.send(&[execute("p", 0), Frontend::Sync]);
    assert_eq!(sqlstate_of(&again[0]), Some(sqlstate::INVALID_CURSOR_NAME));
}

#[test]
fn a_short_list_of_formats_is_refused_when_the_columns_are_known_only_as_the_statement_runs() {
    // Before, a statement `describe` gave no columns for was bound with any count of formats, and the columns past
    // them went in text although the client asked for others.
    let mut engine = FakeEngine::with_user(USER, "admin");
    let sql = "SELECT a, b, c FROM w";
    engine.results.insert(
        sql.into(),
        (
            vec![int_column("a"), int_column("b"), int_column("c")],
            vec![vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)]],
        ),
    );
    engine.undescribed.push(sql.into());
    let mut h = Harness::ready(engine);
    let bind = |result_formats: Vec<i16>| Frontend::Bind {
        portal: String::new(),
        statement: String::new(),
        param_formats: vec![],
        params: vec![],
        result_formats,
    };
    let answer = h.send(&[parse("", sql), bind(vec![1, 0]), execute("", 0), Frontend::Sync]);
    assert_eq!(answer[..2], [Backend::ParseComplete, Backend::BindComplete], "{answer:?}");
    assert_eq!(sqlstate_of(&answer[2]), Some(sqlstate::PROTOCOL_VIOLATION), "{answer:?}");
    assert_eq!(answer[3..], [Backend::ReadyForQuery(TxStatus::Idle)]);
    // One per column binds and runs.
    let answer = h.send(&[parse("", sql), bind(vec![1, 0, 0]), execute("", 0), Frontend::Sync]);
    assert!(answer.iter().all(|m| sqlstate_of(m).is_none()), "{answer:?}");
}

#[test]
fn each_column_is_sent_in_its_own_format_and_a_short_list_is_refused() {
    let mut engine = FakeEngine::with_user(USER, "admin");
    engine.results.insert(
        "SELECT a, b, c FROM w".into(),
        (
            vec![int_column("a"), int_column("b"), int_column("c")],
            vec![vec![Value::Int64(1), Value::Int64(2), Value::Int64(3)]],
        ),
    );
    let mut h = Harness::ready(engine);
    let bind = |result_formats: Vec<i16>| Frontend::Bind {
        portal: String::new(),
        statement: String::new(),
        param_formats: vec![],
        params: vec![],
        result_formats,
    };
    // Two formats for three columns: the protocol refuses the Bind and drops the rest until Sync.
    let answer = h.send(&[
        parse("", "SELECT a, b, c FROM w"),
        bind(vec![1, 0]),
        execute("", 0),
        Frontend::Sync,
    ]);
    assert_eq!(answer[0], Backend::ParseComplete);
    assert_eq!(sqlstate_of(&answer[1]), Some(sqlstate::PROTOCOL_VIOLATION), "{answer:?}");
    assert_eq!(answer[2..], [Backend::ReadyForQuery(TxStatus::Idle)]);
    // One format per column: the first in binary, the others in text.
    let answer = h.send(&[
        parse("", "SELECT a, b, c FROM w"),
        bind(vec![1, 0, 0]),
        execute("", 0),
        Frontend::Sync,
    ]);
    assert_eq!(
        answer[2],
        Backend::DataRow(vec![
            Some(1i64.to_be_bytes().to_vec()),
            Some(b"2".to_vec()),
            Some(b"3".to_vec()),
        ])
    );
}
