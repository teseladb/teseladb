//! The two query flows of the BI protocol (025 FR-069): simple queries with several statements, extended queries
//! with suspended portals, errors that drop messages until `Sync`, the empty statement, the transaction and
//! cleaning statements, copies and writes refused with `0A000`, and the tools' default database taken as none.

mod support;

use support::{FakeEngine, Harness, PASSWORD, USER, sqlstate_of};
use teseladb_sqlwire::messages::{Backend, Frontend, Target, TxStatus};
use teseladb_sqlwire::simple::{Kind, classify, split};
use teseladb_sqlwire::types::{Value, oid};

fn ready() -> Harness {
    Harness::ready(FakeEngine::with_user(USER, "admin"))
}

fn rows(answer: &[Backend]) -> Vec<Vec<Option<Vec<u8>>>> {
    answer
        .iter()
        .filter_map(|m| match m {
            Backend::DataRow(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn text(v: &str) -> Option<Vec<u8>> {
    Some(v.as_bytes().to_vec())
}

#[test]
fn a_simple_query_runs_each_of_its_statements_in_order() {
    let mut h = ready();
    let answer = h.send(&[Frontend::Query("SET search_path = x; SELECT n FROM t;".into())]);
    assert_eq!(answer[0], Backend::CommandComplete("SET".into()));
    assert!(
        matches!(&answer[1], Backend::RowDescription(f) if f[0].name == "n" && f[0].type_oid == 20 && f[0].format == 0)
    );
    assert_eq!(rows(&answer), (1..=5).map(|n| vec![text(&n.to_string())]).collect::<Vec<_>>());
    assert_eq!(answer[answer.len() - 2], Backend::CommandComplete("SELECT 5".into()));
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    let ran: Vec<&str> = h.engine.executed.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(ran, ["SET search_path = x", "SELECT n FROM t"]);
}

#[test]
fn an_error_stops_the_simple_query_at_its_statement() {
    let mut h = ready();
    let answer =
        h.send(&[Frontend::Query("SELECT n FROM t; SELECT nonsense; SELECT n FROM t".into())]);
    let error = answer.iter().position(|m| sqlstate_of(m) == Some("42601")).expect("the error");
    assert_eq!(answer[error + 1], Backend::ReadyForQuery(TxStatus::Idle));
    assert_eq!(answer.len(), error + 2, "nothing after the failed statement ran");
    assert!(matches!(&answer[error], Backend::ErrorResponse(f) if f.contains(&(b'P', "1".into()))));
}

#[test]
fn an_empty_query_answers_empty() {
    let mut h = ready();
    for empty in ["", "  ;  ", "-- nothing\n", "/* nothing */ ;"] {
        let answer = h.send(&[Frontend::Query(empty.into())]);
        assert_eq!(
            answer,
            [Backend::EmptyQueryResponse, Backend::ReadyForQuery(TxStatus::Idle)],
            "{empty:?}"
        );
    }
}

#[test]
fn the_transaction_statements_are_taken_without_effect_and_announce_the_block() {
    let mut h = ready();
    let answer = h.send(&[Frontend::Query("BEGIN".into())]);
    assert_eq!(
        answer,
        [Backend::CommandComplete("BEGIN".into()), Backend::ReadyForQuery(TxStatus::InTransaction)]
    );
    let answer = h.send(&[Frontend::Query("SELECT n FROM t; COMMIT".into())]);
    assert_eq!(answer[answer.len() - 2], Backend::CommandComplete("COMMIT".into()));
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    let answer = h.send(&[Frontend::Query("START TRANSACTION READ ONLY; ROLLBACK".into())]);
    assert_eq!(answer[0], Backend::CommandComplete("START TRANSACTION".into()));
    assert_eq!(answer[1], Backend::CommandComplete("ROLLBACK".into()));
    assert!(h.engine.executed.iter().all(|(s, _)| !s.contains("BEGIN") && !s.contains("COMMIT")));
}

#[test]
fn a_set_of_a_reported_parameter_is_announced_before_its_completion() {
    let mut h = ready();
    h.engine.on_set = vec![("application_name".into(), "a tool".into())];
    let answer = h.send(&[Frontend::Query("SET application_name = 'a tool'".into())]);
    assert_eq!(
        answer,
        [
            Backend::ParameterStatus { name: "application_name".into(), value: "a tool".into() },
            Backend::CommandComplete("SET".into()),
            Backend::ReadyForQuery(TxStatus::Idle),
        ]
    );
    // A statement that changes nothing reported announces nothing.
    let answer = h.send(&[Frontend::Query("SET extra_float_digits = 3".into())]);
    assert_eq!(answer[0], Backend::CommandComplete("SET".into()));
}

/// A NUL ends a string of the protocol: a reported change whose name or value holds one is never announced (the
/// node's variables refuse such a value at `SET`; the connection does not trust its engine for it).
#[test]
fn a_reported_change_with_a_nul_character_is_never_announced() {
    let mut h = ready();
    h.engine.on_set = vec![
        ("application_name".into(), "a\0b".into()),
        ("Time\0Zone".into(), "UTC".into()),
        ("DateStyle".into(), "ISO, YMD".into()),
    ];
    let answer = h.send(&[Frontend::Query("SET application_name = 'x'".into())]);
    assert_eq!(
        answer,
        [
            Backend::ParameterStatus { name: "DateStyle".into(), value: "ISO, YMD".into() },
            Backend::CommandComplete("SET".into()),
            Backend::ReadyForQuery(TxStatus::Idle),
        ]
    );
}

fn warning_code(message: &Backend) -> Option<&str> {
    match message {
        Backend::NoticeResponse(f) => f.iter().find(|(k, _)| *k == b'C').map(|(_, v)| v.as_str()),
        _ => None,
    }
}

#[test]
fn savepoints_are_taken_without_effect_inside_a_block_and_rollback_to_keeps_it() {
    let mut h = ready();
    let answer = h.send(&[Frontend::Query(
        "BEGIN; SAVEPOINT s1; ROLLBACK TO SAVEPOINT s1; RELEASE SAVEPOINT s1; rollback work to s1"
            .into(),
    )]);
    assert_eq!(
        answer,
        [
            Backend::CommandComplete("BEGIN".into()),
            Backend::CommandComplete("SAVEPOINT".into()),
            Backend::CommandComplete("ROLLBACK".into()),
            Backend::CommandComplete("RELEASE".into()),
            Backend::CommandComplete("ROLLBACK".into()),
            // `ROLLBACK TO` undoes to the savepoint, not the block.
            Backend::ReadyForQuery(TxStatus::InTransaction),
        ]
    );
    let answer = h.send(&[Frontend::Query("COMMIT".into())]);
    assert_eq!(answer.last(), Some(&Backend::ReadyForQuery(TxStatus::Idle)));
    // Outside a block the protocol refuses them.
    for statement in ["SAVEPOINT s1", "RELEASE s1", "ROLLBACK TO s1"] {
        let answer = h.send(&[Frontend::Query(statement.into())]);
        assert_eq!(sqlstate_of(&answer[0]), Some("25P01"), "{statement}");
    }
    assert_eq!(classify("ROLLBACK TRANSACTION TO SAVEPOINT a"), Kind::Savepoint("ROLLBACK"));
    assert_eq!(classify("ROLLBACK"), Kind::End("ROLLBACK"));
}

#[test]
fn a_block_opened_twice_or_ended_outside_one_warns_and_goes_on() {
    let mut h = ready();
    let answer = h.send(&[Frontend::Query("COMMIT".into())]);
    assert_eq!(warning_code(&answer[0]), Some("25P01"), "{answer:?}");
    assert_eq!(answer[1], Backend::CommandComplete("COMMIT".into()));
    let answer = h.send(&[Frontend::Query("BEGIN; BEGIN".into())]);
    assert_eq!(answer[0], Backend::CommandComplete("BEGIN".into()));
    assert_eq!(warning_code(&answer[1]), Some("25001"), "{answer:?}");
    assert_eq!(answer[2], Backend::CommandComplete("BEGIN".into()));
    assert_eq!(answer[3], Backend::ReadyForQuery(TxStatus::InTransaction));
}

#[test]
fn copies_and_writes_are_refused_with_feature_not_supported() {
    let mut h = ready();
    for statement in [
        "COPY t TO STDOUT",
        "INSERT INTO t VALUES (1)",
        "update t set n = 1",
        "DELETE FROM t",
        "CREATE TABLE x (a int)",
        "DROP TABLE t",
        "  /* note */ TRUNCATE t",
    ] {
        let answer = h.send(&[Frontend::Query(statement.into())]);
        assert_eq!(sqlstate_of(&answer[0]), Some("0A000"), "{statement}");
    }
    assert!(h.engine.executed.is_empty(), "none reached the engine");
}

#[test]
fn the_cleaning_statements_close_the_statements_and_portals_and_reset_the_session() {
    let mut h = ready();
    h.send(&[
        Frontend::Parse { name: "s1".into(), query: "SELECT n FROM t".into(), param_types: vec![] },
        Frontend::Sync,
    ]);
    let answer = h.send(&[Frontend::Query("DISCARD ALL".into())]);
    assert_eq!(answer[0], Backend::CommandComplete("DISCARD ALL".into()));
    assert_eq!(h.engine.executed.last().unwrap().0, "RESET ALL");
    let answer = h.send(&[
        Frontend::Describe { target: Target::Statement, name: "s1".into() },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("26000"));
    h.send(&[
        Frontend::Parse { name: "s2".into(), query: "SELECT n FROM t".into(), param_types: vec![] },
        Frontend::Sync,
    ]);
    assert_eq!(
        h.send(&[Frontend::Query("DEALLOCATE s2".into())])[0],
        Backend::CommandComplete("DEALLOCATE".into())
    );
    assert_eq!(sqlstate_of(&h.send(&[Frontend::Query("DEALLOCATE s2".into())])[0]), Some("26000"));
    assert_eq!(
        h.send(&[Frontend::Query("DEALLOCATE ALL".into())])[0],
        Backend::CommandComplete("DEALLOCATE ALL".into())
    );
    assert_eq!(
        h.send(&[Frontend::Query("RESET ALL".into())])[0],
        Backend::CommandComplete("RESET".into())
    );
}

#[test]
fn an_extended_query_prepares_binds_describes_and_runs() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse { name: "s".into(), query: "SELECT $1".into(), param_types: vec![0] },
        Frontend::Describe { target: Target::Statement, name: "s".into() },
        Frontend::Bind {
            portal: "p".into(),
            statement: "s".into(),
            param_formats: vec![1],
            params: vec![Some(42i64.to_be_bytes().to_vec())],
            result_formats: vec![1],
        },
        Frontend::Describe { target: Target::Portal, name: "p".into() },
        Frontend::Execute { portal: "p".into(), max_rows: 0 },
        Frontend::Sync,
    ]);
    assert_eq!(answer[0], Backend::ParseComplete);
    assert_eq!(answer[1], Backend::ParameterDescription(vec![oid::INT8]));
    assert!(matches!(&answer[2], Backend::RowDescription(f) if f[0].format == 0));
    assert_eq!(answer[3], Backend::BindComplete);
    assert!(matches!(&answer[4], Backend::RowDescription(f) if f[0].format == 1));
    assert_eq!(answer[5], Backend::DataRow(vec![Some(42i64.to_be_bytes().to_vec())]));
    assert_eq!(answer[6], Backend::CommandComplete("SELECT 1".into()));
    assert_eq!(answer[7], Backend::ReadyForQuery(TxStatus::Idle));
    assert_eq!(
        h.engine.executed.last().unwrap(),
        &("SELECT $1".to_owned(), vec![Value::Int64(42)])
    );
}

#[test]
fn a_simple_query_after_an_extended_error_is_dropped_until_sync() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "SELECT nonsense".into(),
            param_types: vec![],
        },
        Frontend::Query("SELECT n FROM t".into()),
        Frontend::Sync,
    ]);
    assert!(sqlstate_of(&answer[0]).is_some(), "{answer:?}");
    // Neither the query's rows nor its `ReadyForQuery`: only the one of `Sync`.
    assert_eq!(answer[1..], [Backend::ReadyForQuery(TxStatus::Idle)], "{answer:?}");
    assert!(h.engine.executed.iter().all(|(s, _)| s != "SELECT n FROM t"));
    // After `Sync` a simple query runs.
    let answer = h.send(&[Frontend::Query("SELECT n FROM t".into())]);
    assert_eq!(rows(&answer).len(), 5);
}

#[test]
fn a_bind_with_formats_that_do_not_fit_the_columns_is_refused_until_sync() {
    let mut h = ready();
    let parse =
        Frontend::Parse { name: "s".into(), query: "SELECT n FROM t".into(), param_types: vec![] };
    let bind = |result_formats: Vec<i16>| Frontend::Bind {
        portal: String::new(),
        statement: "s".into(),
        param_formats: vec![],
        params: vec![],
        result_formats,
    };
    // One column, two formats.
    let answer = h.send(&[parse, bind(vec![1, 1]), Frontend::Sync]);
    assert_eq!(answer[0], Backend::ParseComplete);
    assert_eq!(sqlstate_of(&answer[1]), Some("08P01"), "{answer:?}");
    assert_eq!(answer[2], Backend::ReadyForQuery(TxStatus::Idle));
    // A format that is neither text nor binary.
    let answer = h.send(&[bind(vec![2]), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("22023"), "{answer:?}");
    // One for all, or one per column, binds.
    let answer = h.send(&[bind(vec![1]), Frontend::Sync]);
    assert_eq!(answer[0], Backend::BindComplete);
}

#[test]
fn a_portal_with_a_limit_of_rows_is_suspended_and_goes_on() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "SELECT n FROM t".into(),
            param_types: vec![],
        },
        Frontend::Bind {
            portal: "c".into(),
            statement: String::new(),
            param_formats: vec![],
            params: vec![],
            result_formats: vec![],
        },
        Frontend::Execute { portal: "c".into(), max_rows: 2 },
        Frontend::Execute { portal: "c".into(), max_rows: 2 },
        Frontend::Execute { portal: "c".into(), max_rows: 2 },
        Frontend::Sync,
    ]);
    let kinds: Vec<String> = answer
        .iter()
        .map(|m| match m {
            Backend::DataRow(_) => "row".to_owned(),
            Backend::PortalSuspended => "suspended".to_owned(),
            Backend::CommandComplete(t) => t.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "ParseComplete",
            "BindComplete",
            "row",
            "row",
            "suspended",
            "row",
            "row",
            "suspended",
            "row",
            "SELECT 5",
            "ReadyForQuery(Idle)"
        ]
    );
}

#[test]
fn after_an_error_the_extended_query_drops_messages_until_sync() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse {
            name: "bad".into(),
            query: "SELECT nonsense".into(),
            param_types: vec![],
        },
        Frontend::Bind {
            portal: String::new(),
            statement: "bad".into(),
            param_formats: vec![],
            params: vec![],
            result_formats: vec![],
        },
        Frontend::Execute { portal: String::new(), max_rows: 0 },
        Frontend::Sync,
        Frontend::Parse {
            name: "good".into(),
            query: "SELECT n FROM t".into(),
            param_types: vec![],
        },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("42601"));
    assert_eq!(answer[1], Backend::ReadyForQuery(TxStatus::Idle));
    assert_eq!(answer[2], Backend::ParseComplete);
    assert_eq!(answer[3], Backend::ReadyForQuery(TxStatus::Idle));
    assert_eq!(answer.len(), 4);
}

#[test]
fn a_bind_with_the_wrong_number_of_parameters_or_a_bad_value_is_an_error() {
    let mut h = ready();
    h.send(&[
        Frontend::Parse { name: "s".into(), query: "SELECT $1".into(), param_types: vec![] },
        Frontend::Sync,
    ]);
    let bind = |params: Vec<Option<Vec<u8>>>| Frontend::Bind {
        portal: String::new(),
        statement: "s".into(),
        param_formats: vec![],
        params,
        result_formats: vec![],
    };
    assert_eq!(sqlstate_of(&h.send(&[bind(vec![]), Frontend::Sync])[0]), Some("08P01"));
    assert_eq!(sqlstate_of(&h.send(&[bind(vec![text("x")]), Frontend::Sync])[0]), Some("22023"));
    let missing =
        h.send(&[Frontend::Execute { portal: "nope".into(), max_rows: 0 }, Frontend::Sync]);
    assert_eq!(sqlstate_of(&missing[0]), Some("34000"));
}

#[test]
fn a_prepared_statement_holds_one_statement_and_writes_are_refused_when_prepared() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "SELECT 1; SELECT 2".into(),
            param_types: vec![],
        },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("42601"));
    let answer = h.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "COPY t FROM STDIN".into(),
            param_types: vec![],
        },
        Frontend::Sync,
    ]);
    assert_eq!(sqlstate_of(&answer[0]), Some("0A000"));
    let answer = h.send(&[Frontend::CopyData(vec![1]), Frontend::Sync]);
    assert_eq!(sqlstate_of(&answer[0]), Some("0A000"));
}

#[test]
fn closing_a_statement_or_a_portal_completes() {
    let mut h = ready();
    let answer = h.send(&[
        Frontend::Parse { name: "s".into(), query: "SELECT n FROM t".into(), param_types: vec![] },
        Frontend::Close { target: Target::Statement, name: "s".into() },
        Frontend::Close { target: Target::Portal, name: "never".into() },
        Frontend::Sync,
    ]);
    assert_eq!(answer[1..3], [Backend::CloseComplete, Backend::CloseComplete]);
}

#[test]
fn the_tools_default_database_is_taken_as_none() {
    let tools_default = teseladb_names::SQL_WIRE_DEFAULT_DATABASE;
    for (database, expected) in
        [(Some(tools_default), None), (Some("shop"), Some("shop")), (None, None)]
    {
        let mut h = Harness::new(FakeEngine::with_user(USER, "admin"));
        let mut params = vec![("user", USER)];
        if let Some(d) = database {
            params.push(("database", d));
        }
        h.startup(&params);
        h.scram(PASSWORD, "SCRAM-SHA-256", None);
        h.send(&[Frontend::Query("SELECT n FROM t".into())]);
        assert_eq!(h.engine.sessions.last().unwrap().database.as_deref(), expected, "{database:?}");
    }
}

#[test]
fn statements_are_split_at_semicolons_outside_quotes_and_comments() {
    assert_eq!(split("SELECT 1; SELECT 2"), ["SELECT 1", " SELECT 2"]);
    assert_eq!(split("SELECT ';'; SELECT \"a;b\""), ["SELECT ';'", " SELECT \"a;b\""]);
    assert_eq!(
        split("SELECT 'it''s;' -- a ; comment\n; x"),
        ["SELECT 'it''s;' -- a ; comment\n", " x"]
    );
    assert_eq!(split("SELECT $$a;b$$; SELECT $t$;$t$"), ["SELECT $$a;b$$", " SELECT $t$;$t$"]);
    assert_eq!(
        split("SELECT $1; SELECT /* ; /* ; */ */ 2"),
        ["SELECT $1", " SELECT /* ; /* ; */ */ 2"]
    );
    assert_eq!(split(""), [""]);
    assert_eq!(classify("  begin isolation level serializable"), Kind::Begin("BEGIN"));
    assert_eq!(classify("DEALLOCATE PREPARE s1"), Kind::Deallocate(Some("s1".into())));
    assert_eq!(classify("SELECT * FROM inserts"), Kind::Run);
    assert_eq!(classify("WITH x AS (SELECT 1) SELECT * FROM x"), Kind::Run);
}

#[test]
fn terminate_closes_the_connection() {
    let mut h = ready();
    assert!(h.send(&[Frontend::Terminate]).is_empty());
    assert_eq!(h.last_step, teseladb_sqlwire::connection::Step::Close);
}
