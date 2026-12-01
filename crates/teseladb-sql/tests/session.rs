//! The sessions of the native SQL (025 FR-041, T061): a statement becomes what the node runs or is answered by the
//! session; its parameters are BSON values; a prepared statement runs many times with other parameters without being
//! analysed again; cursors give their rows in pieces and close; variables change with `SET`, show with `SHOW` and go
//! back to their start values when the session is cleaned.

use std::rc::Rc;

use teseladb_bson::Value;
use teseladb_columns::array::{Array, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, TimeUnit};
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sql::cursor::Cursor;
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::statement::{Analysed, scalar_of};
use teseladb_sql::vars::Vars;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::sql::scope::StatementKind;

fn orders() -> Schema {
    Schema::new(vec![
        Field::new("_id", DataType::FixedSizeBinary(12), false),
        Field::new("total", DataType::Int64, true),
        Field::new("country", DataType::Utf8, true),
    ])
}

fn catalog() -> StatementCatalog {
    StatementCatalog::new("shop").with_table(TableName::new("shop", "orders"), &orders())
}

fn session() -> Session {
    Session::new(Vars::new(Vec::new()).expect("no start values"))
}

fn plan_of(answer: Answer) -> LogicalPlan {
    match answer {
        Answer::Plan(plan) => plan,
        other => panic!("a plan expected, got {other:?}"),
    }
}

fn one(session: &mut Session, sql: &str) -> Analysed {
    let mut statements = session.analyse(sql).expect("analysed");
    assert_eq!(statements.len(), 1, "{sql}");
    statements.remove(0)
}

#[test]
fn an_alias_the_outer_select_repeats_takes_the_suffix_of_the_results_repeated_names() {
    // `contracts/sql-command.md`: two columns with the same name get `_2`, `_3`…; the original refuses this projection.
    let mut session = session();
    let names = |session: &mut Session, sql: &str| -> Vec<String> {
        let statement = one(session, sql);
        let plan = plan_of(session.run(&statement, &catalog(), &[]).expect(sql));
        plan.schema().fields().iter().map(|f| f.name().clone()).collect()
    };
    // A statement that reads no table of the catalogue keeps the case of its names: `n` and `N` are two names.
    assert_eq!(
        names(&mut session, "SELECT 1 AS n, 2 AS n, 3 AS N, 4 AS m"),
        ["n", "n_2", "N", "m"]
    );
    assert_eq!(names(&mut session, r#"SELECT 1 AS "N", 2 AS "N", 3 AS n"#), ["N", "N_2", "n"]);
    assert_eq!(names(&mut session, "SELECT total AS t, country AS t FROM orders"), ["t", "t_2"]);
    // A `SELECT *` that only passes the rows on shows the names of its query, as the ports' description reads them.
    assert_eq!(
        names(&mut session, "SELECT * FROM (\nSELECT 1 AS n, 2 AS n\n) AS described LIMIT 0"),
        ["n", "n_2"]
    );
    // Inside a subquery read otherwise the names stay as the original requires them.
    for sql in [
        "SELECT s.n FROM (SELECT 1 AS n, 2 AS n) AS s",
        "SELECT * FROM (SELECT 1 AS n, 2 AS n) AS s WHERE true",
    ] {
        let inner = one(&mut session, sql);
        assert!(session.run(&inner, &catalog(), &[]).is_err(), "{sql}");
    }
}

#[test]
fn a_column_without_alias_the_outer_select_repeats_takes_the_same_suffix_in_every_branch() {
    // psql's `\d` lists publications with `SELECT pubname, NULL, NULL ... UNION ...`: one rule for every repeated
    // name of the result, with or without an alias, in each branch of a set operation.
    let mut session = session();
    let names = |session: &mut Session, sql: &str| -> Vec<String> {
        let statement = one(session, sql);
        let plan = plan_of(session.run(&statement, &catalog(), &[]).expect(sql));
        plan.schema().fields().iter().map(|f| f.name().clone()).collect()
    };
    assert_eq!(
        names(
            &mut session,
            "SELECT country, NULL, NULL FROM orders UNION SELECT country, NULL, NULL FROM orders"
        ),
        ["country", "NULL", "NULL_2"]
    );
    // A statement over collections keeps the case of its names (FR-018): `Total` would be another column, which
    // `orders` lacks. The second `total` takes the next free suffix past the alias `total_2`.
    assert_eq!(
        names(&mut session, "SELECT total, total, total AS total_2 FROM orders"),
        ["total", "total_3", "total_2"]
    );
    // Inside a subquery a repeated column is refused as the original refuses it.
    let inner =
        one(&mut session, "SELECT s.country FROM (SELECT country, country FROM orders) AS s");
    assert!(session.run(&inner, &catalog(), &[]).is_err());
}

#[test]
fn now_is_a_timestamp_in_the_sessions_time_zone_and_a_timestamp_literal_has_none() {
    let mut session = session();
    let types = |session: &mut Session, sql: &str| -> Vec<DataType> {
        let statement = one(session, sql);
        let plan = plan_of(session.run(&statement, &catalog(), &[]).expect(sql));
        plan.schema().fields().iter().map(|f| f.data_type().clone()).collect()
    };
    let sql = "SELECT now() AS t, TIMESTAMP '2026-12-01 10:00:00' AS l";
    assert_eq!(
        types(&mut session, sql),
        [
            DataType::Timestamp(TimeUnit::Nanosecond, Some(session.vars().time_zone().into())),
            DataType::Timestamp(TimeUnit::Nanosecond, None),
        ]
    );
    let set = one(&mut session, "SET TIME ZONE 'Europe/Madrid'");
    session.run(&set, &catalog(), &[]).expect("set");
    assert_eq!(
        types(&mut session, sql),
        [
            DataType::Timestamp(TimeUnit::Nanosecond, Some("Europe/Madrid".into())),
            DataType::Timestamp(TimeUnit::Nanosecond, None),
        ]
    );
}

/// The names of the result of `sql` planned over `catalog`.
fn result_names(session: &mut Session, catalog: &StatementCatalog, sql: &str) -> Vec<String> {
    let statement = one(session, sql);
    let plan = plan_of(session.run(&statement, catalog, &[]).expect(sql));
    plan.schema().fields().iter().map(|f| f.name().clone()).collect()
}

#[test]
fn over_collections_names_that_differ_in_case_are_two_names() {
    let mut session = session();
    assert_eq!(
        result_names(&mut session, &catalog(), "SELECT total AS n, country AS N FROM orders"),
        ["n", "N"]
    );
    assert_eq!(
        result_names(
            &mut session,
            &catalog(),
            "SELECT total AS n, country AS N, _id AS n FROM orders"
        ),
        ["n", "N", "n_2"]
    );
}

#[test]
fn over_the_catalogue_alone_unquoted_names_repeat_in_lower_case() {
    // A statement whose tables are all the protocol's catalogue folds its unquoted names, as the protocol does: `N`
    // and `AMNAME` are `n` and `amname`, a quoted name keeps its case.
    let am = Schema::new(vec![Field::new("amname", DataType::Utf8, true)]);
    let catalogue = catalog().with_table(TableName::new("pg_catalog", "pg_am"), &am);
    let mut session = session();
    assert_eq!(
        result_names(&mut session, &catalogue, "SELECT 1 AS n, 2 AS N FROM pg_am"),
        ["n", "n_2"]
    );
    assert_eq!(
        result_names(
            &mut session,
            &catalogue,
            r#"SELECT amname, AMNAME, amname AS "Amname" FROM pg_catalog.pg_am"#
        ),
        ["amname", "amname_2", "Amname"]
    );
    // Beside a collection the statement keeps the case of its names.
    assert_eq!(
        result_names(&mut session, &catalogue, "SELECT 1 AS n, 2 AS N FROM pg_am, orders"),
        ["n", "N"]
    );
}

#[test]
fn explain_and_a_prepared_statement_show_the_names_the_rows_of_repeated_aliases_take() {
    let mut session = session();
    for sql in [
        "EXPLAIN SELECT 1 AS n, 2 AS n",
        "EXPLAIN ANALYZE SELECT total AS t, country AS t FROM orders",
    ] {
        let statement = one(&mut session, sql);
        let plan = plan_of(session.run(&statement, &catalog(), &[]).expect(sql));
        let text = plan.display_indent().to_string();
        assert!(text.contains("_2"), "{sql}: {text}");
    }
    // A prepared statement declares the names its rows come with (the BI port's `Describe`, Flight SQL's schema).
    let prepared = session
        .prepare("p", "SELECT total AS t, country AS t FROM orders WHERE total > $1", &catalog())
        .expect("prepared");
    let plan = prepared.plan().expect("a planned query");
    let names: Vec<String> = plan.schema().fields().iter().map(|f| f.name().clone()).collect();
    assert_eq!(names, ["t", "t_2"]);
}

#[test]
fn a_query_becomes_the_plan_the_node_runs_with_the_tables_it_names() {
    let mut session = session();
    let statement = one(&mut session, "SELECT country, total FROM orders WHERE total > 5");
    assert_eq!(statement.kind(), StatementKind::Query);
    assert_eq!(statement.tables("shop").unwrap(), vec![TableName::new("shop", "orders")]);
    let plan = plan_of(session.run(&statement, &catalog(), &[]).unwrap());
    let text = plan.display_indent().to_string();
    assert!(text.contains("TableScan: orders"), "{text}");
    assert!(text.contains("orders.total > Int64(5)"), "{text}");
}

#[test]
fn several_statements_are_analysed_in_their_order_and_an_empty_text_has_none() {
    let mut session = session();
    let statements = session.analyse("SET a = 1; SELECT 1; SHOW a").unwrap();
    let kinds: Vec<_> = statements.iter().map(Analysed::kind).collect();
    assert_eq!(kinds, vec![StatementKind::Set, StatementKind::Query, StatementKind::Show]);
    assert!(session.analyse("  ").unwrap().is_empty());
}

#[test]
fn the_parameters_of_a_statement_are_bson_values() {
    let mut session = session();
    let statement = one(&mut session, "SELECT total FROM orders WHERE total > $1 AND country = $2");
    let params = [Value::Int32(100), Value::String("ES".into())];
    let plan = plan_of(session.run(&statement, &catalog(), &params).unwrap());
    let text = plan.display_indent().to_string();
    assert!(text.contains("orders.total > Int64(100)"), "{text}");
    assert!(text.contains("orders.country = Utf8(\"ES\")"), "{text}");
}

#[test]
fn each_bson_value_is_the_scalar_of_its_column_type() {
    assert_eq!(scalar_of(&Value::Int32(7)).unwrap(), ScalarValue::Int64(Some(7)));
    assert_eq!(scalar_of(&Value::Int64(7)).unwrap(), ScalarValue::Int64(Some(7)));
    assert_eq!(scalar_of(&Value::Double(0.5)).unwrap(), ScalarValue::Float64(Some(0.5)));
    assert_eq!(scalar_of(&Value::Boolean(true)).unwrap(), ScalarValue::Boolean(Some(true)));
    assert_eq!(scalar_of(&Value::Null).unwrap(), ScalarValue::Null);
    assert_eq!(
        scalar_of(&Value::DateTime(1_000)).unwrap(),
        ScalarValue::TimestampMillisecond(Some(1_000), Some("UTC".into()))
    );
    assert_eq!(
        scalar_of(&Value::ObjectId([3; 12])).unwrap(),
        ScalarValue::FixedSizeBinary(12, Some(vec![3; 12]))
    );
    assert_eq!(
        scalar_of(&Value::Binary { subtype: 0, bytes: vec![1, 2] }).unwrap(),
        ScalarValue::Binary(Some(vec![1, 2]))
    );
    let decimal = Value::Decimal128("12.50".parse().expect("a decimal"));
    assert_eq!(scalar_of(&decimal).unwrap(), ScalarValue::Decimal128(Some(1250), 38, 2));
    assert!(scalar_of(&Value::Document(teseladb_bson::Document::new())).is_err());
}

#[test]
fn a_prepared_statement_runs_with_other_parameters_without_being_analysed_again() {
    let mut session = session();
    session.prepare("by_total", "SELECT total FROM orders WHERE total > $1", &catalog()).unwrap();
    let analysed = session.analyses();
    let first = plan_of(session.execute("by_total", &[Value::Int64(1)]).unwrap());
    let second = plan_of(session.execute("by_total", &[Value::Int64(2)]).unwrap());
    assert_eq!(session.analyses(), analysed, "executing does not analyse again");
    assert!(first.display_indent().to_string().contains("Int64(1)"));
    assert!(second.display_indent().to_string().contains("Int64(2)"));
    let prepared = session.prepared("by_total").expect("kept");
    assert_eq!(prepared.param_types(), vec![Some(DataType::Int64)]);
    assert!(session.execute("missing", &[]).is_err());
}

/// 025 FR-076: what Flight SQL announces of a prepared statement's parameters is what the plan infers, by number:
/// the type of the column a parameter is compared with, `None` where nothing tells it and for a number skipped.
#[test]
fn the_types_of_a_statements_parameters_are_inferred_by_its_plan() {
    use teseladb_sql::session::parameter_types;
    let mut session = session();
    let mut analysed = |sql: &str| session.analyse(sql).expect("analysed").remove(0);
    let types = parameter_types(
        &analysed("SELECT total FROM orders WHERE total > $1 AND country = $3"),
        &catalog(),
    )
    .expect("planned");
    assert_eq!(types, vec![Some(DataType::Int64), None, Some(DataType::Utf8)]);
    let none: Vec<Option<DataType>> = Vec::new();
    assert_eq!(parameter_types(&analysed("SELECT 1"), &catalog()).expect("planned"), none);
    assert_eq!(parameter_types(&analysed("SET a = 1"), &catalog()).expect("not planned"), none);
    assert_eq!(
        teseladb_sql::statement::by_number(vec![
            ("$2".to_owned(), Some(DataType::Int64)),
            ("name".to_owned(), None),
            ("$0".to_owned(), None),
        ]),
        vec![None, Some(DataType::Int64)]
    );
}

#[test]
fn a_prepared_statement_is_closed_by_deallocate_and_every_one_by_discard_all() {
    let mut session = session();
    session.prepare("a", "SELECT 1", &catalog()).unwrap();
    session.prepare("b", "SELECT 2", &catalog()).unwrap();
    let deallocate = one(&mut session, "DEALLOCATE a");
    assert!(matches!(session.run(&deallocate, &catalog(), &[]), Ok(Answer::Cleaned)));
    assert!(session.prepared("a").is_none());
    assert!(session.prepared("b").is_some());
    let discard = one(&mut session, "DISCARD ALL");
    session.run(&discard, &catalog(), &[]).unwrap();
    assert!(session.prepared("b").is_none());
}

fn numbers(from: i64, to: i64) -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    let column = Rc::new(Int64Array::from((from..to).collect::<Vec<_>>()));
    RecordBatch::try_new(schema, vec![column]).unwrap()
}

fn values(batches: &[RecordBatch]) -> Vec<i64> {
    batches
        .iter()
        .flat_map(|batch| {
            let column = batch.column(0).as_any().downcast_ref::<Int64Array>().unwrap();
            column.values().to_vec()
        })
        .collect()
}

#[test]
fn a_cursor_gives_its_rows_in_pieces_and_closes_when_it_has_no_more() {
    let mut session = session();
    let schema = numbers(0, 0).schema();
    session.open_cursor(Cursor::new(42, schema, vec![numbers(0, 3), numbers(3, 5)]));
    let (first, done) = session.get_more(42, 2).expect("open");
    assert_eq!(values(&first), vec![0, 1]);
    assert!(!done);
    let (second, done) = session.get_more(42, 2).expect("open");
    assert_eq!(values(&second), vec![2, 3]);
    assert!(!done);
    let (last, done) = session.get_more(42, 10).expect("open");
    assert_eq!(values(&last), vec![4]);
    assert!(done, "the last piece closes the cursor");
    assert!(session.get_more(42, 1).is_none());
}

#[test]
fn a_cursor_is_killed_and_discard_all_closes_every_one() {
    let mut session = session();
    let schema = numbers(0, 0).schema();
    session.open_cursor(Cursor::new(1, Rc::clone(&schema), vec![numbers(0, 3)]));
    session.open_cursor(Cursor::new(2, Rc::clone(&schema), vec![numbers(0, 3)]));
    assert!(session.kill_cursor(1));
    assert!(!session.kill_cursor(1));
    session.discard_all();
    assert!(session.get_more(2, 1).is_none());
}

fn shown(answer: Answer) -> Vec<(String, String)> {
    let Answer::Rows(batch) = answer else { panic!("rows expected, got {answer:?}") };
    let names = batch.column(0).as_any().downcast_ref::<StringArray>().unwrap();
    let values = batch.column(1).as_any().downcast_ref::<StringArray>().unwrap();
    (0..batch.num_rows())
        .map(|row| (names.value(row).to_owned(), values.value(row).to_owned()))
        .collect()
}

fn run(session: &mut Session, sql: &str) -> Answer {
    let statement = one(session, sql);
    session.run(&statement, &catalog(), &[]).expect(sql)
}

#[test]
fn set_changes_a_variable_show_gives_it_and_reset_takes_back_its_start_value() {
    let start = vec![("application_name".to_owned(), "psql".to_owned())];
    let mut session = Session::new(Vars::new(start).unwrap());
    assert!(matches!(run(&mut session, "SET TIME ZONE 'Europe/Madrid'"), Answer::Set));
    assert_eq!(
        shown(run(&mut session, "SHOW timezone")),
        vec![("timezone".to_owned(), "Europe/Madrid".to_owned())]
    );
    run(&mut session, "SET application_name = 'grafana'");
    let all = shown(run(&mut session, "SHOW ALL"));
    assert!(all.contains(&("application_name".to_owned(), "grafana".to_owned())), "{all:?}");
    assert!(all.contains(&("timezone".to_owned(), "Europe/Madrid".to_owned())), "{all:?}");
    run(&mut session, "RESET ALL");
    assert_eq!(session.vars().get("application_name"), Some("psql"));
    assert_eq!(session.vars().time_zone(), "UTC");
}

#[test]
fn the_statements_of_a_transaction_are_accepted_without_an_effect() {
    let mut session = session();
    for sql in ["BEGIN", "START TRANSACTION READ ONLY", "COMMIT", "ROLLBACK"] {
        assert!(
            matches!(run(&mut session, sql), Answer::Accepted(StatementKind::Transaction)),
            "{sql}"
        );
    }
}

#[test]
fn show_tables_and_explain_are_plans_the_node_runs() {
    let mut session = session();
    assert!(matches!(run(&mut session, "SHOW TABLES"), Answer::Plan(_)));
    assert!(matches!(run(&mut session, "EXPLAIN SELECT total FROM orders"), Answer::Plan(_)));
}

#[test]
fn a_cursor_over_empty_batches_only_is_exhausted_from_its_start() {
    let schema = numbers(0, 0).schema();
    let mut cursor = Cursor::new(7, Rc::clone(&schema), vec![numbers(0, 0), numbers(3, 3)]);
    assert_eq!(cursor.id(), 7);
    assert_eq!(cursor.schema(), &schema);
    assert!(cursor.is_exhausted());
    assert!(cursor.next_rows(10).is_empty());
}

#[test]
fn a_cursor_takes_no_empty_batch_pushed_later_and_keeps_the_others_in_order() {
    let schema = numbers(0, 0).schema();
    let mut cursor = Cursor::new(1, schema, Vec::new());
    cursor.push(numbers(0, 0));
    assert!(cursor.is_exhausted(), "an empty batch adds nothing");
    cursor.push(numbers(0, 2));
    cursor.push(numbers(2, 4));
    assert!(!cursor.is_exhausted());
    assert_eq!(values(&cursor.next_rows(3)), vec![0, 1, 2]);
    assert_eq!(values(&cursor.next_rows(3)), vec![3]);
    assert!(cursor.is_exhausted());
}

#[test]
fn asking_a_cursor_for_no_rows_gives_none_and_keeps_them_all() {
    let schema = numbers(0, 0).schema();
    let mut cursor = Cursor::new(1, schema, vec![numbers(0, 3)]);
    assert!(cursor.next_rows(0).is_empty());
    assert!(!cursor.is_exhausted());
    assert_eq!(values(&cursor.next_rows(usize::MAX)), vec![0, 1, 2]);
}

#[test]
fn a_piece_that_ends_where_a_batch_ends_gives_the_batch_whole() {
    let schema = numbers(0, 0).schema();
    let mut cursor = Cursor::new(1, schema, vec![numbers(0, 2), numbers(2, 5)]);
    let first = cursor.next_rows(2);
    assert_eq!(first.len(), 1, "one batch, not cut");
    assert_eq!(first[0].num_rows(), 2);
    let rest = cursor.next_rows(1);
    assert_eq!(values(&rest), vec![2]);
    assert_eq!(values(&cursor.next_rows(5)), vec![3, 4]);
}

#[test]
fn an_open_cursor_is_found_by_its_id_to_change() {
    let mut session = session();
    let schema = numbers(0, 0).schema();
    session.open_cursor(Cursor::new(9, schema, vec![numbers(0, 4)]));
    let cursor = session.cursor_mut(9).expect("open");
    assert_eq!(values(&cursor.next_rows(3)), vec![0, 1, 2]);
    assert_eq!(values(&session.get_more(9, 5).expect("open").0), vec![3]);
    assert!(session.cursor_mut(9).is_none());
    assert!(session.cursor_mut(10).is_none());
}

#[test]
fn a_prepared_text_must_hold_one_statement() {
    let mut session = session();
    let error = session.prepare("two", "SELECT 1; SELECT 2", &catalog()).unwrap_err();
    assert!(error.to_string().contains("one statement, not 2"), "{error}");
    assert!(session.prepared("two").is_none());
}

#[test]
fn a_prepared_set_runs_as_a_set_and_a_prepared_set_transaction_keeps_its_level() {
    let mut session = session();
    session.prepare("name", "SET application_name = 'grafana'", &catalog()).unwrap();
    assert!(session.prepared("name").unwrap().plan().is_none());
    assert!(matches!(session.execute("name", &[]), Ok(Answer::Set)));
    assert_eq!(session.vars().get("application_name"), Some("grafana"));

    let level = "SET TRANSACTION READ ONLY, ISOLATION LEVEL SERIALIZABLE";
    session.prepare("level", level, &catalog()).unwrap();
    assert!(matches!(session.execute("level", &[]), Ok(Answer::Set)));
    assert_eq!(
        shown(run(&mut session, "SHOW TRANSACTION ISOLATION LEVEL")),
        vec![("transaction_isolation".to_owned(), "serializable".to_owned())]
    );
    // A mode that is not a level changes nothing.
    assert!(matches!(run(&mut session, "SET TRANSACTION READ WRITE"), Answer::Set));
    assert_eq!(session.vars().get("transaction_isolation"), Some("serializable"));

    session.prepare("begin", "BEGIN", &catalog()).unwrap();
    assert!(matches!(
        session.execute("begin", &[]),
        Ok(Answer::Accepted(StatementKind::Transaction))
    ));
    let error = session.execute("missing", &[]).unwrap_err();
    assert!(error.to_string().contains("\"missing\" does not exist"), "{error}");
}

#[test]
fn deallocate_all_closes_every_prepared_statement_and_a_quoted_all_is_a_name() {
    let mut session = session();
    session.prepare("a", "SELECT 1", &catalog()).unwrap();
    session.prepare("b", "SELECT 2", &catalog()).unwrap();
    let quoted = one(&mut session, "DEALLOCATE \"all\"");
    let error = session.run(&quoted, &catalog(), &[]).unwrap_err();
    assert!(error.to_string().contains("prepared statement \"all\" does not exist"), "{error}");
    assert!(session.prepared("a").is_some());
    assert!(matches!(run(&mut session, "DEALLOCATE ALL"), Answer::Cleaned));
    assert!(session.prepared("a").is_none() && session.prepared("b").is_none());
    session.prepare("c", "SELECT 3", &catalog()).unwrap();
    assert!(matches!(run(&mut session, "DISCARD PLANS"), Answer::Cleaned));
    assert!(session.prepared("c").is_none());
}

#[test]
fn a_select_of_all_columns_with_a_filter_or_a_join_names_its_own_columns() {
    let mut session = session();
    let names = |session: &mut Session, sql: &str| result_names(session, &catalog(), sql);
    // Passed through: the inner query's repeated names take their suffix.
    assert_eq!(
        names(&mut session, "SELECT * FROM (SELECT 1 AS n, 2 AS n) AS t"),
        vec!["n".to_owned(), "n_2".to_owned()]
    );
    // A filter or a join: the outer SELECT's wildcard is not renamed, so the planner refuses the repeated names.
    let filtered = one(&mut session, "SELECT * FROM (SELECT 1 AS n, 2 AS n) AS t WHERE true");
    assert!(session.run(&filtered, &catalog(), &[]).is_err());
    let grouped = one(&mut session, "SELECT * FROM (SELECT 1 AS n, 2 AS n) AS t HAVING true");
    assert!(session.run(&grouped, &catalog(), &[]).is_err());
    let joined = one(
        &mut session,
        "SELECT * FROM (SELECT 1 AS n, 2 AS n) AS t CROSS JOIN (SELECT 3 AS m) AS u",
    );
    assert!(session.run(&joined, &catalog(), &[]).is_err());
}

#[test]
fn a_set_of_sessions_is_empty_until_one_starts() {
    let mut sessions = teseladb_sql::session::Sessions::default();
    assert!(sessions.is_empty());
    sessions.get_or_start(teseladb_sql::session::SessionKey::Connection(1), Vars::default);
    assert!(!sessions.is_empty());
    assert_eq!(sessions.len(), 1);
}
