//! 025 T076 (FR-025, FR-078): a statement of the `sql` command is an operation like any other for `currentOp`, the
//! profiler and the slow query log; with `redactClientLogData` on, all three show its text with each literal as `?` and
//! none of its parameters' values. (`maxTimeMS` and `killOp` of a statement: `guarded.rs` and the server's
//! `sql_driver`; its cursor's `getMore`, `killCursors` and lifetime: `sql_command.rs`.)

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_wire::ops::{Op, op_type};

/// A statement with a secret in a literal and in a parameter.
const TEXT: &str = "SELECT n FROM orders WHERE country = 'ES' AND total > 4.5 AND _id = $1";
/// What the three show of it under `redactClientLogData`.
const REDACTED_TEXT: &str = "SELECT n FROM orders WHERE country = ? AND total > ? AND _id = $1";

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn ok(m: &mut Mem, db: &str, cmd: Document) -> Document {
    let r = m.run(db, cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

/// Runs `cmd` on `db` through the dispatcher, as a client's command: the profiler and the slow
/// query log see only what the dispatcher ends (`Mem::run` calls the command alone).
fn dispatched(m: &mut Mem, db: &str, cmd: Document) -> Document {
    use teseladb_wire::connection::Connection;
    use teseladb_wire::dispatch::{Action, ClusterTime, NodeInfo, Topology, dispatch_with};
    let info = NodeInfo {
        topology: Topology { process_id: [1; 12], counter: 0 },
        cluster_time: ClusterTime { time: 1, increment: 1 },
        now_ms: 0,
        keys: None,
        replica_set: None,
    };
    let bytes =
        teseladb_wire::msg::OpMsg::encode(1, 0, 0, &cmd.with("$db", db).to_bytes().unwrap());
    let mut client = Connection::new(9);
    client.receive(&bytes);
    let request = client.next_request().unwrap().unwrap();
    let shared = std::mem::take(&mut m.shared);
    let mut conn = Connection::new(1);
    let r = match dispatch_with(&mut conn, &request, &info, Some((m, &shared))) {
        Action::Reply(d) => d,
        other => panic!("{other:?}"),
    };
    m.shared = shared;
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    r
}

fn statement() -> Document {
    doc(&[("sql", Value::from(TEXT)), ("parameters", Value::Array(vec![Value::from("card-4111")]))])
}

/// A node with orders, every command of `shop` profiled and logged as slow, and `redactClientLogData` as `redact`.
fn node(redact: bool) -> Mem {
    let mut m = Mem::new();
    ok(
        &mut m,
        "shop",
        json(
            r#"{"insert":"orders","documents":[{"_id":"card-4111","n":1,"country":"ES","total":5.0}]}"#,
        ),
    );
    ok(&mut m, "shop", json(r#"{"profile":2,"slowms":-1}"#));
    ok(&mut m, "admin", doc(&[("setParameter", 1.into()), ("redactClientLogData", redact.into())]));
    m
}

/// The text and the parameters of the last `sql` command in `system.profile` and in the slow query log.
fn shown(m: &mut Mem) -> [(Value, Value); 2] {
    let r = ok(
        m,
        "shop",
        json(r#"{"find":"system.profile","filter":{"command.sql":{"$exists":true}}}"#),
    );
    let Value::Array(profiled) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    let Some(Value::Document(last)) = profiled.last() else { panic!("not profiled: {r:?}") };
    let Value::Document(command) = field(last, "command") else { panic!("{last:?}") };
    let profiled = (field(command, "sql").clone(), field(command, "parameters").clone());
    let logged = m
        .logged
        .iter()
        .rev()
        .find_map(|(_, msg, attr)| match attr.get("command") {
            Some(Value::Document(c)) if msg == "Slow query" && c.get("sql").is_some() => Some(c),
            _ => None,
        })
        .unwrap_or_else(|| panic!("not logged: {:?}", m.logged));
    let logged = (field(logged, "sql").clone(), field(logged, "parameters").clone());
    [profiled, logged]
}

#[test]
fn the_profiler_and_the_slow_query_log_show_a_statement_without_its_literals_under_redaction() {
    let mut m = node(true);
    dispatched(&mut m, "shop", statement());
    for (text, parameters) in shown(&mut m) {
        assert_eq!(text, Value::from(REDACTED_TEXT));
        assert_eq!(parameters, Value::Array(vec![Value::from("?")]), "no parameter's value");
    }
}

#[test]
fn without_redaction_a_statement_shows_as_it_came() {
    let mut m = node(false);
    dispatched(&mut m, "shop", statement());
    for (text, parameters) in shown(&mut m) {
        assert_eq!(text, Value::from(TEXT));
        assert_eq!(parameters, Value::Array(vec![Value::from("card-4111")]));
    }
}

#[test]
fn current_op_shows_a_running_statement_without_its_literals_under_redaction() {
    for (redact, want) in [(true, REDACTED_TEXT), (false, TEXT)] {
        let m = node(redact);
        let running = Op {
            conn: 1,
            client: None,
            metadata: None,
            app_name: None,
            op: op_type("command"),
            ns: "shop.$cmd".to_owned(),
            command: statement(),
            started_ms: 0,
            deadline_ms: None,
            killed: false,
            interrupt: None,
            user: None,
            tenant: 0,
            privileges: None,
            roles: None,
            desc: None,
            progress: None,
            metrics: None,
        };
        let id = teseladb_wire::commands::hot::of(&m.shared).ops.begin(running);
        let ops = teseladb_wire::commands::admin::node_operations(&m.shared, 0, "host:1", 10);
        let mine = ops
            .iter()
            .find(|d| d.get("opid") == Some(&Value::from(format!("shard0:{id}"))))
            .or_else(|| ops.iter().find(|d| d.get("ns") == Some(&Value::from("shop.$cmd"))))
            .unwrap_or_else(|| panic!("the statement is not in currentOp: {ops:?}"));
        let Value::Document(command) = field(mine, "command") else { panic!("{mine:?}") };
        assert_eq!(field(command, "sql"), &Value::from(want), "redact {redact}");
        let parameters = field(command, "parameters");
        assert_eq!(
            parameters == &Value::Array(vec![Value::from("card-4111")]),
            !redact,
            "{parameters:?}"
        );
    }
}
