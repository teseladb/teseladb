//! The variables of the sessions (025 FR-077, T189): every entry keeps its sessions in the same place, with their
//! cursors and their variables; `SET` and `SHOW` of the database, the time zone and the most time of a statement; a
//! variable the node does not use is kept without an effect.

use std::rc::Rc;

use teseladb_columns::array::{Array, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::StatementCatalog;
use teseladb_sql::cursor::Cursor;
use teseladb_sql::session::{Answer, Session, SessionKey, Sessions};
use teseladb_sql::vars::{Vars, parse_duration_ms};

fn run(session: &mut Session, sql: &str) -> Result<Answer, String> {
    let statement = session.analyse(sql).map_err(|e| e.to_string())?.remove(0);
    session.run(&statement, &StatementCatalog::new("shop"), &[]).map_err(|e| e.to_string())
}

fn show(session: &mut Session, name: &str) -> String {
    let Ok(Answer::Rows(batch)) = run(session, &format!("SHOW {name}")) else {
        panic!("rows expected for {name}");
    };
    let values = batch.column(1).as_any().downcast_ref::<StringArray>().unwrap();
    values.value(0).to_owned()
}

fn fresh() -> Session {
    Session::new(Vars::default())
}

#[test]
fn set_and_show_the_default_database() {
    let mut session = fresh();
    assert_eq!(session.vars().database(), None);
    run(&mut session, "SET database = 'sales'").unwrap();
    assert_eq!(session.vars().database(), Some("sales"));
    assert_eq!(show(&mut session, "database"), "sales");
}

#[test]
fn set_and_show_the_time_zone_in_each_of_its_forms() {
    let mut session = fresh();
    assert_eq!(show(&mut session, "timezone"), "UTC");
    run(&mut session, "SET TIME ZONE 'Europe/Madrid'").unwrap();
    assert_eq!(session.vars().time_zone(), "Europe/Madrid");
    run(&mut session, "SET timezone = '+02:00'").unwrap();
    assert_eq!(show(&mut session, "TimeZone"), "+02:00");
    let refused = run(&mut session, "SET TIME ZONE 'Nowhere/Atlantis'").unwrap_err();
    assert!(refused.contains("invalid value for parameter \"timezone\""), "{refused}");
    assert_eq!(session.vars().time_zone(), "+02:00", "a refused value changes nothing");
}

/// A NUL ends a string of the BI protocol: a variable that held one would be announced cut (`ParameterStatus`) or
/// would cut the message. It is refused at `SET` and at the start, and the refusal does not echo it.
#[test]
fn a_value_or_a_name_with_a_nul_character_is_refused_and_changes_nothing() {
    let mut vars = Vars::default();
    vars.set("application_name", "tool").unwrap();
    let refused = vars.set("application_name", "a\0b").unwrap_err().to_string();
    assert!(refused.contains("invalid value for parameter \"application_name\""), "{refused}");
    assert!(!refused.contains('\0') && refused.contains("a\\0b"), "{refused:?}");
    assert_eq!(vars.get("application_name"), Some("tool"), "a refused value changes nothing");
    let refused = vars.set("my\0name", "x").unwrap_err().to_string();
    assert!(!refused.contains('\0') && refused.contains("my\\0name"), "{refused:?}");
    assert_eq!(vars.get("my\0name"), None);
    assert!(Vars::new([("application_name".to_owned(), "\0".to_owned())]).is_err());
    // Through `SET` a value without NUL is still taken.
    let mut session = fresh();
    run(&mut session, "SET application_name = 'tool'").unwrap();
    assert_eq!(show(&mut session, "application_name"), "tool");
}

/// The name column of `SHOW name`.
fn shown_name(session: &mut Session, name: &str) -> String {
    let Ok(Answer::Rows(batch)) = run(session, &format!("SHOW {name}")) else {
        panic!("rows expected for {name}");
    };
    let names = batch.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    names.value(0).to_owned()
}

#[test]
fn show_answers_with_the_name_the_client_asked_for() {
    let mut session = fresh();
    run(&mut session, "SET TIME ZONE '+05:00'").unwrap();
    // The alias of the protocol and the planner's option, as the original's prefix becomes the node's: each is
    // answered under the name it was asked by, with the value of the one time zone. A name without quotes is folded
    // to lower case as every identifier is, as the original's planner folds it; a quoted one keeps its case.
    for (asked, named) in [
        ("TimeZone", "timezone"),
        ("\"TimeZone\"", "TimeZone"),
        ("timezone", "timezone"),
        ("teseladb.execution.time_zone", "teseladb.execution.time_zone"),
    ] {
        assert_eq!(shown_name(&mut session, asked), named, "{asked}");
        assert_eq!(show(&mut session, asked), "+05:00", "{asked}");
    }
    run(&mut session, "SET teseladb.execution.time_zone = 'Europe/Madrid'").unwrap();
    assert_eq!(session.vars().time_zone(), "Europe/Madrid");
    assert_eq!(shown_name(&mut session, "timezone"), "timezone");
    run(&mut session, "SET application_name = 'Metabase'").unwrap();
    assert_eq!(shown_name(&mut session, "Application_Name"), "application_name");
    assert_eq!(shown_name(&mut session, "\"Application_Name\""), "Application_Name");
}

#[test]
fn set_and_show_the_most_time_of_a_statement() {
    let mut session = fresh();
    assert_eq!(session.vars().statement_timeout_ms(), None);
    assert_eq!(show(&mut session, "statement_timeout"), "0");
    run(&mut session, "SET statement_timeout = '30s'").unwrap();
    assert_eq!(session.vars().statement_timeout_ms(), Some(30_000));
    run(&mut session, "SET statement_timeout = 1500").unwrap();
    assert_eq!(session.vars().statement_timeout_ms(), Some(1_500));
    assert!(run(&mut session, "SET statement_timeout = 'soon'").is_err());
    assert_eq!(parse_duration_ms("5min"), Some(300_000));
    assert_eq!(parse_duration_ms("1h"), Some(3_600_000));
    assert_eq!(parse_duration_ms("3days"), None);
}

#[test]
fn a_variable_the_node_does_not_use_is_kept_without_an_effect() {
    let mut session = fresh();
    for sql in [
        "SET extra_float_digits = 3",
        "SET application_name = 'Metabase'",
        "SET client_min_messages = warning",
    ] {
        assert!(matches!(run(&mut session, sql), Ok(Answer::Set)), "{sql}");
    }
    assert_eq!(show(&mut session, "extra_float_digits"), "3");
    assert_eq!(show(&mut session, "application_name"), "Metabase");
    assert_eq!(show(&mut session, "client_min_messages"), "warning");
    assert_eq!(session.vars().time_zone(), "UTC");
    let unknown = run(&mut session, "SHOW never_set").unwrap_err();
    assert!(unknown.contains("unrecognized configuration parameter"), "{unknown}");
}

#[test]
fn an_option_of_the_planner_takes_only_a_value_of_its_type_in_the_words_of_the_original() {
    let mut session = fresh();
    let bool_option =
        run(&mut session, "SET teseladb.sql_parser.parse_float_as_decimal = abc").unwrap_err();
    assert!(
        bool_option.starts_with(
            "Error setting config teseladb.sql_parser.parse_float_as_decimal\ncaused by\nError parsing 'abc' as bool"
        ),
        "{bool_option}"
    );
    let number = run(&mut session, "SET teseladb.optimizer.max_passes = -1").unwrap_err();
    assert!(
        number.starts_with(
            "Error setting config teseladb.optimizer.max_passes\ncaused by\nError parsing '-1' as usize"
        ),
        "{number}"
    );
    let choice = run(&mut session, "SET teseladb.explain.format = 'nope'").unwrap_err();
    assert!(
        choice.starts_with("Error setting config teseladb.explain.format\ncaused by\n"),
        "{choice}"
    );
    assert!(
        choice.contains(
            "Invalid explain format. Expected 'indent', 'tree', 'pgjson' or 'graphviz'. Got 'nope'"
        ),
        "{choice}"
    );
    assert_eq!(
        session.vars().get("teseladb.optimizer.max_passes"),
        None,
        "a refused value is not kept"
    );
}

#[test]
fn an_option_of_the_planner_keeps_a_value_of_its_type() {
    let mut session = fresh();
    for sql in [
        "SET teseladb.sql_parser.parse_float_as_decimal = true",
        "SET teseladb.optimizer.max_passes = 5",
        "SET teseladb.explain.format = 'tree'",
        "SET teseladb.sql_parser.default_null_ordering = 'nulls_max'",
    ] {
        assert!(matches!(run(&mut session, sql), Ok(Answer::Set)), "{sql}");
    }
    assert_eq!(session.vars().get("teseladb.optimizer.max_passes"), Some("5"));
    assert_eq!(session.vars().get("TESELADB.EXPLAIN.FORMAT"), Some("tree"));
}

#[test]
fn an_option_of_the_original_the_node_does_not_keep_is_kept_without_an_effect() {
    let mut session = fresh();
    run(&mut session, "SET teseladb.execution.batch_size = 1").unwrap();
    assert_eq!(session.vars().get("teseladb.execution.batch_size"), Some("1"));
}

#[test]
fn the_start_values_of_a_session_are_checked_as_a_set_is() {
    let refused = Vars::new([("teseladb.optimizer.max_passes".to_owned(), "many".to_owned())])
        .unwrap_err()
        .to_string();
    assert!(refused.contains("Error parsing 'many' as usize"), "{refused}");
    let refused = Vars::new([("timezone".to_owned(), "Nowhere/Atlantis".to_owned())])
        .unwrap_err()
        .to_string();
    assert_eq!(refused, "invalid value for parameter \"timezone\": \"Nowhere/Atlantis\"");
}

#[test]
fn show_gives_what_the_protocol_reports_before_any_set() {
    // What the connectors of the BI protocol read when they connect: an error there ends their connection.
    let mut session = fresh();
    for (name, value) in [
        ("standard_conforming_strings", "on"),
        ("integer_datetimes", "on"),
        ("client_encoding", "UTF8"),
        ("server_encoding", "UTF8"),
        ("DateStyle", "ISO, YMD"),
        ("IntervalStyle", teseladb_names::SQL_WIRE_INTERVAL_STYLE),
        ("server_version", teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION),
        ("transaction_read_only", "on"),
        ("max_identifier_length", "63"),
        ("application_name", ""),
    ] {
        assert_eq!(show(&mut session, name), value, "{name}");
    }
    // Kept without an effect when a session sets it, and back to the reported value after `RESET`.
    run(&mut session, "SET application_name = 'a tool'").unwrap();
    assert_eq!(show(&mut session, "application_name"), "a tool");
    run(&mut session, "RESET application_name").unwrap();
    assert_eq!(show(&mut session, "application_name"), "");
    // `SHOW ALL` lists every setting a `SHOW <name>` answers, the protocol's fixed values too, as the protocol does
    // (025 contracts/bi-wire.md): a connector reads `standard_conforming_strings` from it.
    let Ok(Answer::Rows(all)) = run(&mut session, "SHOW ALL") else { panic!("rows") };
    let names = all.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    let names: Vec<&str> = (0..all.num_rows()).map(|i| names.value(i)).collect();
    for name in ["statement_timeout", "timezone", "standard_conforming_strings", "server_version"] {
        assert!(names.contains(&name), "{name} missing from SHOW ALL: {names:?}");
    }
}

fn rows(from: i64, to: i64) -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    RecordBatch::try_new(schema, vec![Rc::new(Int64Array::from((from..to).collect::<Vec<_>>()))])
        .unwrap()
}

#[test]
fn every_entry_keeps_its_sessions_with_their_cursors_and_variables() {
    let mut sessions = Sessions::default();
    let keys = [SessionKey::Logical(vec![7; 16]), SessionKey::Connection(3), SessionKey::Cursor(9)];
    for (n, key) in keys.iter().enumerate() {
        let session =
            sessions.get_or_start(key.clone(), Vars::default).expect("no statement runs it");
        session.vars_mut().set("application_name", &format!("tool {n}")).unwrap();
        session.open_cursor(Cursor::new(100 + n as i64, rows(0, 0).schema(), vec![rows(0, 4)]));
    }
    assert_eq!(sessions.len(), 3);
    for (n, key) in keys.iter().enumerate() {
        // The next statement of the same entry finds its session as it left it.
        let session = sessions
            .get_or_start(key.clone(), || panic!("already started"))
            .expect("no statement runs it");
        assert_eq!(session.vars().get("application_name"), Some(format!("tool {n}").as_str()));
        let (batches, done) = session.get_more(100 + n as i64, 2).expect("its cursor");
        assert_eq!(batches[0].num_rows(), 2);
        assert!(!done);
    }
    assert!(sessions.end(&keys[1]));
    assert!(!sessions.end(&keys[1]));
    assert!(sessions.get_mut(&keys[1]).is_none());
    assert_eq!(sessions.len(), 2);
}

/// A statement takes its session out while it runs (probador F001): the session's variables read as they were, no
/// other statement takes it, and it comes back with what the statement left in it.
#[test]
fn a_statement_takes_its_session_out_while_it_runs() {
    let mut sessions = Sessions::default();
    let key = SessionKey::Logical(vec![5; 16]);
    sessions
        .get_or_start(key.clone(), Vars::default)
        .expect("no statement runs it")
        .vars_mut()
        .set("application_name", "before")
        .unwrap();
    let mut running = sessions.take(key.clone(), || panic!("already started")).expect("idle");
    running.vars_mut().set("application_name", "during").unwrap();
    assert_eq!(sessions.vars(&key).and_then(|v| v.get("application_name")), Some("before"));
    assert!(sessions.take(key.clone(), Vars::default).is_none(), "one statement at a time");
    assert!(sessions.get_or_start(key.clone(), Vars::default).is_none());
    assert!(sessions.get_mut(&key).is_none());
    assert_eq!(sessions.len(), 1);
    sessions.put_back(key.clone(), running);
    assert_eq!(sessions.vars(&key).and_then(|v| v.get("application_name")), Some("during"));
    assert!(sessions.get_mut(&key).is_some());
    // A session ended while its statement ran stays ended.
    let running = sessions.take(key.clone(), Vars::default).expect("idle");
    assert!(sessions.end(&key));
    sessions.put_back(key.clone(), running);
    assert!(sessions.vars(&key).is_none());
    assert!(sessions.is_empty());
}
