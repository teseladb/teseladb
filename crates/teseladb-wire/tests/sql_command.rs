//! 025 T070 (FR-022, FR-037, FR-042, FR-079): the `sql` command of the drivers' port answers a cursor of documents
//! with a key for each column, followed with `getMore` and closed with `killCursors`, with its `columns`, repeated
//! names made unique, parameters, the BSON types of the result and the table of errors.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn ok(m: &mut Mem, cmd: &str) -> Document {
    let r = m.run("shop", json(cmd));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
    r
}

/// What the node's dispatcher answers `cmd` on database `db`: its generic arguments and the checks it makes before the
/// command (a `linearizable` read on a secondary, lane R8), then the command.
fn dispatched(m: &mut Mem, db: &str, cmd: Document) -> Document {
    use teseladb_wire::connection::{Connection, Request};
    use teseladb_wire::dispatch::{Action, ClusterTime, NodeInfo, Topology, dispatch_with};
    let info = NodeInfo {
        topology: Topology { process_id: [1; 12], counter: 0 },
        cluster_time: ClusterTime { time: 1, increment: 1 },
        now_ms: 0,
        keys: None,
        replica_set: None,
    };
    let bytes = teseladb_wire::msg::OpMsg::encode(
        1,
        0,
        0,
        &cmd.with("$db", db).to_bytes().expect("the command's bytes"),
    );
    let mut conn = Connection::new(9);
    conn.receive(&bytes);
    let req: Request = conn.next_request().expect("a request").expect("a whole request");
    let shared = std::mem::take(&mut m.shared);
    let r = dispatch_with(&mut conn, &req, &info, Some((&mut *m, &shared)));
    m.shared = shared;
    match r {
        Action::Reply(d) => d,
        other => panic!("{other:?}"),
    }
}

fn code(m: &mut Mem, cmd: Document) -> i32 {
    let r = m.run("shop", cmd.clone());
    match r.get("code") {
        Some(Value::Int32(c)) => *c,
        _ => panic!("{cmd:?} gave no error: {r:?}"),
    }
}

fn sql(text: &str) -> Document {
    doc(&[("sql", Value::from(text))])
}

fn with_orders() -> Mem {
    let mut m = Mem::new();
    ok(
        &mut m,
        r#"{"insert":"orders","documents":[
            {"_id":1,"n":{"$numberLong":"5"},"country":"ES","total":10.5,"paid":true,"at":{"$date":"2026-11-30T10:00:00Z"}},
            {"_id":2,"n":{"$numberLong":"3"},"country":"FR","total":7.25,"paid":false,"at":{"$date":"2026-11-29T10:00:00Z"}},
            {"_id":3,"n":{"$numberLong":"9"},"country":"ES","total":1.0,"paid":true,"at":{"$date":"2026-11-28T10:00:00Z"}},
            {"_id":4,"n":{"$numberLong":"1"},"country":null,"total":2.0,"paid":true,"at":{"$date":"2026-11-27T10:00:00Z"}},
            {"_id":5,"n":{"$numberLong":"7"},"country":"PT","total":4.0,"paid":false,"at":{"$date":"2026-11-26T10:00:00Z"}}]}"#,
    );
    m
}

fn cursor(r: &Document) -> &Document {
    match field(r, "cursor") {
        Value::Document(c) => c,
        other => panic!("no cursor: {other:?}"),
    }
}

fn batch<'a>(c: &'a Document, name: &str) -> Vec<&'a Document> {
    match field(c, name) {
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::Document(d) => d,
                other => panic!("a row that is not a document: {other:?}"),
            })
            .collect(),
        other => panic!("no {name}: {other:?}"),
    }
}

fn id_of(c: &Document) -> i64 {
    match field(c, "id") {
        Value::Int64(id) => *id,
        other => panic!("no cursor id: {other:?}"),
    }
}

#[test]
fn a_statement_answers_a_cursor_that_get_more_follows_to_its_end() {
    let mut m = with_orders();
    let r = m.run("shop", sql("SELECT n FROM orders ORDER BY n").with("batchSize", 2_i32));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let c = cursor(&r);
    assert_eq!(field(c, "ns"), &Value::from("shop.$cmd.sql"));
    let first: Vec<_> = batch(c, "firstBatch").iter().map(|d| field(d, "n").clone()).collect();
    assert_eq!(first, vec![Value::Int64(1), Value::Int64(3)]);
    let columns = match field(&r, "columns") {
        Value::Array(a) => a.clone(),
        other => panic!("no columns: {other:?}"),
    };
    assert_eq!(
        columns,
        vec![Value::Document(Document::new().with("name", "n").with("type", "Int64"))]
    );
    let id = id_of(c);
    assert_ne!(id, 0, "rows are left");
    let more =
        Document::new().with("getMore", id).with("collection", "$cmd.sql").with("batchSize", 2_i32);
    let r = m.run("shop", more.clone());
    let next: Vec<_> =
        batch(cursor(&r), "nextBatch").iter().map(|d| field(d, "n").clone()).collect();
    assert_eq!(next, vec![Value::Int64(5), Value::Int64(7)], "{r:?}");
    let r = m.run("shop", more);
    let c = cursor(&r);
    assert_eq!(batch(c, "nextBatch").len(), 1);
    assert_eq!(id_of(c), 0, "the cursor ends with its last row");
}

/// The bytes of a batch, as a find cuts it (`maxBsonObjectSize`).
const BATCH_BYTES: usize = 16 * 1024 * 1024;

#[test]
fn each_batch_of_a_statement_holds_at_most_sixteen_mib_whatever_its_batch_size() {
    // Forty rows of 1 MiB: a batchSize of 1,000 would put them all in one reply of 40 MiB.
    const ROWS: i32 = 40;
    let mut m = Mem::new();
    for id in 1..=ROWS {
        let row = Document::new()
            .with("_id", i64::from(id))
            .with("s", Value::String("x".repeat(1 << 20)));
        let insert =
            Document::new().with("insert", "big").with("documents", vec![Value::Document(row)]);
        let r = m.run("shop", insert);
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    }
    let weight = |rows: &[&Document]| rows.iter().map(|d| d.encoded_len()).sum::<usize>();
    let ids = |rows: &[&Document]| -> Vec<Value> {
        rows.iter().map(|d| field(d, "_id").clone()).collect()
    };
    let r = m.run("shop", sql("SELECT _id, s FROM big ORDER BY _id").with("batchSize", 1000_i32));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0));
    let c = cursor(&r);
    let first = batch(c, "firstBatch");
    assert!(
        !first.is_empty() && weight(&first) <= BATCH_BYTES,
        "first batch of {} bytes",
        weight(&first)
    );
    assert!(
        first.len() < usize::try_from(ROWS).unwrap_or(usize::MAX),
        "the batch was cut by its bytes, not by its rows"
    );
    let mut seen = ids(&first);
    let mut id = id_of(c);
    while id != 0 {
        let more = Document::new()
            .with("getMore", id)
            .with("collection", "$cmd.sql")
            .with("batchSize", 1000_i32);
        let r = m.run("shop", more);
        let c = cursor(&r);
        let next = batch(c, "nextBatch");
        assert!(
            !next.is_empty() && weight(&next) <= BATCH_BYTES,
            "a batch of {} bytes",
            weight(&next)
        );
        seen.extend(ids(&next));
        id = id_of(c);
    }
    let all: Vec<Value> = (1..=ROWS).map(|n| Value::Int64(i64::from(n))).collect();
    assert_eq!(seen, all, "every row comes, once and in order");
}

#[test]
fn kill_cursors_closes_a_statement_s_cursor() {
    let mut m = with_orders();
    let r = ok(&mut m, r#"{"sql":"SELECT _id FROM orders","batchSize":1}"#);
    let id = id_of(cursor(&r));
    let kill =
        Document::new().with("killCursors", "$cmd.sql").with("cursors", vec![Value::Int64(id)]);
    let r = m.run("shop", kill);
    assert_eq!(field(&r, "cursorsKilled"), &Value::Array(vec![Value::Int64(id)]), "{r:?}");
    let more = Document::new().with("getMore", id).with("collection", "$cmd.sql");
    assert_eq!(code(&mut m, more), 43, "CursorNotFound");
}

#[test]
fn each_row_has_a_key_per_column_and_repeated_names_get_a_suffix() {
    let mut m = with_orders();
    let r = ok(
        &mut m,
        r#"{"sql":"SELECT o.country, o.n, p.n, q.n FROM orders o JOIN orders p ON p._id = o._id JOIN orders q ON q._id = o._id WHERE o._id = 1"}"#,
    );
    let rows = batch(cursor(&r), "firstBatch");
    let keys: Vec<&str> = rows[0].iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["country", "n", "n_2", "n_3"]);
    let names: Vec<Value> = match field(&r, "columns") {
        Value::Array(a) => a
            .iter()
            .map(|c| match c {
                Value::Document(d) => field(d, "name").clone(),
                other => other.clone(),
            })
            .collect(),
        other => panic!("no columns: {other:?}"),
    };
    assert_eq!(
        names,
        vec![Value::from("country"), Value::from("n"), Value::from("n_2"), Value::from("n_3")]
    );
}

#[test]
fn parameters_take_the_place_of_their_numbers() {
    let mut m = with_orders();
    let cmd = sql("SELECT _id FROM orders WHERE n > $1 AND country = $2 ORDER BY _id")
        .with("parameters", vec![Value::Int32(4), Value::from("ES")]);
    let r = m.run("shop", cmd);
    let ids: Vec<_> =
        batch(cursor(&r), "firstBatch").iter().map(|d| field(d, "_id").clone()).collect();
    assert_eq!(ids, vec![Value::Int64(1), Value::Int64(3)], "{r:?}");
}

#[test]
fn the_result_carries_the_bson_type_of_each_column() {
    let mut m = with_orders();
    let r = ok(
        &mut m,
        r#"{"sql":"SELECT n, total, country, paid, at, CAST(NULL AS BIGINT) AS nothing FROM orders WHERE _id = 4"}"#,
    );
    let row = batch(cursor(&r), "firstBatch")[0].clone();
    assert_eq!(field(&row, "n"), &Value::Int64(1));
    assert_eq!(field(&row, "total"), &Value::Double(2.0));
    assert_eq!(field(&row, "country"), &Value::Null);
    assert_eq!(field(&row, "paid"), &Value::Boolean(true));
    assert!(matches!(field(&row, "at"), Value::DateTime(_)), "{row:?}");
    assert_eq!(field(&row, "nothing"), &Value::Null);
    let r = ok(
        &mut m,
        r#"{"sql":"SELECT country, count(*) AS c FROM orders WHERE country IS NOT NULL GROUP BY country ORDER BY country"}"#,
    );
    let rows: Vec<(Value, Value)> = batch(cursor(&r), "firstBatch")
        .iter()
        .map(|d| (field(d, "country").clone(), field(d, "c").clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (Value::from("ES"), Value::Int64(2)),
            (Value::from("FR"), Value::Int64(1)),
            (Value::from("PT"), Value::Int64(1)),
        ]
    );
}

#[test]
fn the_text_of_a_statement_is_parsed_once() {
    let mut m = with_orders();
    let before = teseladb_wire::commands::sql::statements_parsed();
    ok(
        &mut m,
        r#"{"sql":"SELECT o.n FROM orders o JOIN shop.orders p ON o._id = p._id WHERE o.n > 2"}"#,
    );
    assert_eq!(teseladb_wire::commands::sql::statements_parsed() - before, 1);
}

#[test]
fn a_statement_over_a_collection_without_schema_records_the_sampled_one_once() {
    let mut m = with_orders();
    let ns = teseladb_meta::catalog::Namespace { db: "shop".into(), coll: "orders".into() };
    let id = m.catalog.get(&ns).expect("orders").id;
    assert!(m.catalog.sql_schema(id).is_none());
    ok(&mut m, r#"{"sql":"SELECT n FROM orders"}"#);
    let entry = m.catalog.sql_schema(id).cloned().expect("a schema record");
    let record = entry.schema.clone().expect("a schema");
    assert_eq!(record.source, teseladb_meta::sql_schema::SqlSchemaSource::Sampled);
    assert!(record.sampled_at.is_some());
    // The next statement reads it as it is: no second proposal.
    ok(&mut m, r#"{"sql":"SELECT country FROM orders"}"#);
    assert_eq!(m.catalog.sql_schema(id), Some(&entry));
}

#[test]
fn a_statement_after_a_rename_whose_schema_changes_before_it_runs_plans_again_once() {
    // F013: the first statement on the new name proposes its record and is planned with version 1; the record changes
    // before its fragments run, and they find a newer version.
    let mut m = with_orders();
    ok(&mut m, r#"{"collMod":"orders","validator":{"n":{"$gte":0}}}"#);
    let r = m.run("admin", json(r#"{"renameCollection":"shop.orders","to":"shop.orders2"}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.sql_schema_changes_at_open = true;
    let r = ok(&mut m, r#"{"sql":"SELECT count(*) AS n FROM orders2"}"#);
    assert_eq!(batch(cursor(&r), "firstBatch"), vec![&doc(&[("n", Value::Int64(5))])]);
    // Planned at version 1, then again at version 3: the record taken away (2) and proposed once more.
    assert_eq!(m.sql_open_versions, vec![vec![1], vec![3]]);
}

#[test]
fn distinct_on_keeps_the_first_row_of_each_key_in_the_order_given() {
    let mut m = with_orders();
    let r = ok(
        &mut m,
        r#"{"sql":"SELECT DISTINCT ON (country) country, n FROM orders WHERE country IS NOT NULL ORDER BY country, n DESC"}"#,
    );
    let rows: Vec<(Value, Value)> = batch(cursor(&r), "firstBatch")
        .into_iter()
        .map(|d| (field(d, "country").clone(), field(d, "n").clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (Value::from("ES"), Value::Int64(9)),
            (Value::from("FR"), Value::Int64(3)),
            (Value::from("PT"), Value::Int64(7)),
        ]
    );
}

#[test]
fn a_statement_the_sql_does_not_run_answers_115_with_its_sqlstate() {
    let mut m = with_orders();
    let r = m.run("shop", sql("SELECT n INTO copy FROM orders"));
    assert_eq!(r.get("code"), Some(&Value::Int32(115)), "{r:?}");
    // The SQLSTATE the port of the BI tools gives for it (contracts/sql-command.md).
    assert_eq!(r.get("sqlState"), Some(&Value::from("0A000")), "{r:?}");
    let r = m.run(
        "shop",
        sql("WITH RECURSIVE t(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM t) SELECT x FROM t"),
    );
    assert_eq!(r.get("code"), Some(&Value::Int32(115)), "{r:?}");
}

#[test]
fn the_proposal_of_a_schema_has_the_same_request_on_every_node() {
    use teseladb_wire::commands::sql::schema_request;
    assert_eq!(schema_request(7, 0), schema_request(7, 0));
    assert_ne!(schema_request(7, 0), schema_request(7, 1));
    assert_ne!(schema_request(7, 0), schema_request(8, 0));
}

#[test]
fn a_statement_answers_115_while_a_node_lacks_the_sql_frames() {
    let mut m = with_orders();
    m.old_sql_node = true;
    assert_eq!(code(&mut m, sql("SELECT n FROM orders")), 115);
    m.old_sql_node = false;
    ok(&mut m, r#"{"sql":"SELECT n FROM orders"}"#);
}

/// Lane E2: `serverStatus.sql.ready` says whether the node runs statements now, so that a client that just started or
/// joined a node waits for it instead of reading 115: false while a gate of the cluster is shut or the node's switch
/// is off, true once both let statements run.
#[test]
fn server_status_says_when_the_sql_is_ready() {
    let mut m = with_orders();
    m.sql_section = true;
    let ready = |m: &mut Mem| {
        let r = m.run("admin", json(r#"{"serverStatus":1}"#));
        match r.get("sql") {
            Some(Value::Document(s)) => s.get("ready").cloned(),
            other => panic!("no sql section: {other:?} in {r:?}"),
        }
    };
    m.old_sql_node = true;
    assert_eq!(ready(&mut m), Some(Value::Boolean(false)), "a gate is shut");
    assert_eq!(code(&mut m, sql("SELECT n FROM orders")), 115);
    m.old_sql_node = false;
    assert_eq!(ready(&mut m), Some(Value::Boolean(true)), "every gate is open");
    ok(&mut m, r#"{"sql":"SELECT n FROM orders"}"#);
    let r = m.run("admin", json(r#"{"setParameter":1,"sqlEnabled":false}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(ready(&mut m), Some(Value::Boolean(false)), "the node's switch is off");
}

#[test]
fn show_functions_lists_the_functions_of_the_node_with_their_kind() {
    let mut m = with_orders();
    let r = ok(&mut m, r#"{"sql":"SHOW FUNCTIONS","batchSize":100000}"#);
    let rows: Vec<(Value, Value)> = batch(cursor(&r), "firstBatch")
        .into_iter()
        .map(|d| (field(d, "function_name").clone(), field(d, "function_type").clone()))
        .collect();
    for (name, kind) in [("upper", "scalar"), ("count", "aggregate"), ("row_number", "window")] {
        assert!(rows.contains(&(Value::from(name), Value::from(kind))), "{name}: {rows:?}");
    }
    let r = ok(&mut m, r#"{"sql":"SHOW FUNCTIONS LIKE 'uppe_'"}"#);
    let names: Vec<&Value> =
        batch(cursor(&r), "firstBatch").into_iter().map(|d| field(d, "function_name")).collect();
    assert_eq!(names, vec![&Value::from("upper")]);
}

#[test]
fn pg_settings_shows_the_variables_the_session_set() {
    let mut m = with_orders();
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![9; 16] });
    let set = sql("SET TIME ZONE 'Europe/Madrid'").with("lsid", lsid.clone());
    let r = m.run("shop", set);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let read = "SELECT setting FROM pg_catalog.pg_settings WHERE name = 'timezone'";
    let setting = |m: &mut Mem, cmd: Document| {
        let r = m.run("shop", cmd);
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
        batch(cursor(&r), "firstBatch").first().map(|d| field(d, "setting").clone())
    };
    assert_eq!(
        setting(&mut m, sql(read).with("lsid", lsid)),
        Some(Value::from("Europe/Madrid")),
        "the session's own value"
    );
    assert_ne!(
        setting(&mut m, sql(read)),
        Some(Value::from("Europe/Madrid")),
        "another statement has the defaults"
    );
}

#[test]
fn a_cast_to_a_zoned_timestamp_folded_while_planning_is_the_instant_the_run_computes() {
    let mut m = with_orders();
    let at = Document::new().with("_id", 1).with("s", "2026-01-01 00:00:00");
    let documents = Value::Array(vec![Value::Document(at)]);
    let r = m.run("shop", Document::new().with("insert", "times").with("documents", documents));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    // The literal is folded by the optimizer; the column's text is cast while the statement runs.
    let read = "SELECT CAST('2026-01-01 00:00:00' AS TIMESTAMPTZ) AS folded, \
                CAST(s AS TIMESTAMPTZ) AS executed FROM times";
    let instants = |m: &mut Mem, cmd: Document| {
        let r = m.run("shop", cmd);
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
        let rows = batch(cursor(&r), "firstBatch");
        let row = rows.first().expect("one row");
        (field(row, "folded").clone(), field(row, "executed").clone())
    };
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![5; 16] });
    let r = m.run("shop", sql("SET TIME ZONE 'Europe/Madrid'").with("lsid", lsid.clone()));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let (folded, executed) = instants(&mut m, sql(read).with("lsid", lsid));
    assert_eq!(folded, executed, "planned and run in the session's zone");
    // In another session's zone (the default) the same text is another instant.
    let (in_utc, _) = instants(&mut m, sql(read));
    assert_ne!(folded, in_utc, "midnight in Madrid is not midnight in UTC");
}

#[test]
fn set_answers_an_empty_cursor_and_show_reads_the_variable() {
    let mut m = with_orders();
    let r = ok(&mut m, r#"{"sql":"SET TIME ZONE 'Europe/Madrid'"}"#);
    assert!(batch(cursor(&r), "firstBatch").is_empty());
    assert_eq!(id_of(cursor(&r)), 0);
}

#[test]
fn the_errors_carry_the_codes_of_the_contract() {
    let mut m = with_orders();
    assert_eq!(code(&mut m, sql("SELEC 1")), 9, "syntax");
    assert_eq!(code(&mut m, sql("SELECT * FROM missing")), 26, "unknown table");
    assert_eq!(code(&mut m, sql("CREATE TABLE t (a INT)")), 115, "out of scope");
    let long = format!("SELECT '{}'", "x".repeat(16 * 1024 * 1024));
    assert_eq!(code(&mut m, sql(&long)), 10334, "text over 16 MiB");
    let in_txn = sql("SELECT 1")
        .with("lsid", Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![7; 16] }))
        .with("txnNumber", 1_i64)
        .with("startTransaction", true)
        .with("autocommit", false);
    assert_eq!(code(&mut m, in_txn), 263, "inside a transaction");
    let r = m.run("admin", json(r#"{"setParameter":1,"sqlEnabled":false}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(code(&mut m, sql("SELECT 1")), 59, "the command does not exist");
}

/// The `sql` command's own check, reached without the dispatcher's refusal of statements a
/// transaction cannot run: `autocommit: false` answers 263 with the contract's message
/// (`contracts/sql-command.md`), as the transaction's backend does.
#[test]
fn the_sql_command_refuses_autocommit_false_with_263_on_its_own() {
    use teseladb_wire::commands::{Ctx, run};
    let mut m = with_orders();
    let shared = std::mem::take(&mut m.shared);
    let cmd = sql("SELECT 1").with("autocommit", false);
    let r = run(&mut Ctx { backend: &mut m, shared: &shared, db: "shop", cmd: &cmd });
    m.shared = shared;
    let e = r.expect("the sql command").expect_err("refused inside a transaction");
    assert_eq!(e.code.code, 263, "{e:?}");
    assert_eq!(e.errmsg, "Cannot run 'sql' in a multi-document transaction.");
    assert!(m.sql_interrupts.is_empty(), "no statement ran");
}

/// Lane R8: through the dispatcher, a `find` read `linearizable` on a secondary answers `NotWritablePrimary` (10107)
/// after its authorization; the `sql` command with the same arguments runs (its statement reads the leaders, FR-081).
#[test]
fn a_linearizable_find_on_a_secondary_is_refused_and_the_sql_command_reads_the_leaders() {
    let mut m = with_orders();
    let r = dispatched(
        &mut m,
        "shop",
        json(
            r#"{"find":"orders","readConcern":{"level":"linearizable"},
                "$readPreference":{"mode":"secondary"}}"#,
        ),
    );
    assert_eq!(r.get("code"), Some(&Value::Int32(10107)), "{r:?}");
    assert_eq!(r.get("codeName"), Some(&Value::from("NotWritablePrimary")), "{r:?}");
    assert_eq!(
        r.get("errmsg"),
        Some(&Value::from("cannot satisfy linearizable read concern on non-primary node")),
        "{r:?}"
    );
    ok(
        &mut m,
        r#"{"find":"orders","readConcern":{"level":"linearizable"},"$readPreference":{"mode":"primary"}}"#,
    );
    // The `sql` command takes `linearizable` (its generic arguments' check too) and reads the leaders.
    let r = dispatched(
        &mut m,
        "shop",
        json(
            r#"{"sql":"SELECT count(*) AS n FROM orders","readConcern":{"level":"linearizable"},
                "$readPreference":{"mode":"secondary"}}"#,
        ),
    );
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
}

/// FR-023 (lane R8): the measurements of a time series, which the command reads before the statement runs, are read
/// at a mark fixed then, which the statement's other tables are read at too: not at the latest of each read.
#[test]
fn the_measurements_of_a_time_series_are_read_at_the_statements_fixed_mark() {
    let mut m = Mem::new();
    ok(&mut m, r#"{"create":"ts","timeseries":{"timeField":"t"}}"#);
    ok(
        &mut m,
        r#"{"insert":"ts","documents":[
            {"t":{"$date":"2026-11-30T10:00:00Z"},"v":{"$numberLong":"1"}},
            {"t":{"$date":"2026-11-30T10:00:01Z"},"v":{"$numberLong":"2"}}]}"#,
    );
    m.scanned_at = None;
    let r = ok(&mut m, r#"{"sql":"SELECT count(*) AS n FROM ts"}"#);
    assert_eq!(batch(cursor(&r), "firstBatch")[0].get("n"), Some(&Value::Int64(2)), "{r:?}");
    assert!(matches!(m.scanned_at, Some(Some(_))), "read at the latest: {:?}", m.scanned_at);
}
