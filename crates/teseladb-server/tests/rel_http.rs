//! The statements of the HTTP port of a running node, `POST /v1/sql` and the `sql` tool of MCP (036 FR-013): a role signs in
//! with its password and a refusal does not say why, the statement has the rights of its role, its values never are text of
//! it, it stops when it takes too long or its client leaves, and nothing of its session is left for the next one.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/statements.rs"]
mod statements;

use std::net::{Shutdown, SocketAddr};

use common::{READY, config};
use statements::{OWNER, ROOT, Statements, Who, body, quoted, with};
use teseladb_bson::Value;
use teseladb_http::http1::{Limits, Response};
use teseladb_http::server::Settings;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::http_listener::HttpPortConfig;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::rel::{Access, RelPortConfig};

/// The password of the roles that are not the initial one.
const SECRET: &str = "s3cret: with a colon";
/// The most bytes of a request.
const BODY: usize = 16 << 10;

const ANA: Who<'static> = Who("ana", SECRET);

struct Port {
    asks: Statements,
    _node: Node,
}

impl std::ops::Deref for Port {
    type Target = Statements;

    fn deref(&self) -> &Statements {
        &self.asks
    }
}

fn start() -> Port {
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let base = config(Vec::new());
    let client = base.client.clone().map(|c| ClientConfig { auth: true, ..c });
    let access = Access { password: Some(OWNER.into()), ..Access::default() };
    let settings = Settings {
        http1: Limits { max_body: BODY, ..Settings::default().http1 },
        ..Settings::default()
    };
    let http = HttpPortConfig { addrs: vec![local], tls: None, settings };
    let rel = RelPortConfig { addrs: vec![local], tls: None, access };
    let config = NodeConfig { client, http: Some(http), rel: Some(rel), ..base };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let asks = Statements { at: node.http_addrs()[0], node: node.node_id().0 };
    asks.wait_made();
    Port { asks, _node: node }
}

/// Makes the role of the tests.
fn with_ana(port: &Port) {
    port.rows(ROOT, &format!("create role ana login password '{SECRET}'"), "");
}

/// What a refusal shows but for the time it has.
fn shown(r: Response) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut headers = r.headers;
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("date"));
    (r.status, headers, r.body)
}

#[test]
fn a_refusal_does_not_say_why() {
    let port = start();
    with_ana(&port);
    for text in [
        format!("create role shut nologin password '{SECRET}'"),
        format!("create role late login password '{SECRET}' valid until '2001-01-01'"),
        "create role bare login".to_owned(),
    ] {
        port.rows(ROOT, &text, "");
    }
    assert_eq!(port.rows(ANA, "select current_user::text", ""), ["ana"]);
    for (target, sent) in [("/v1/sql", body("select 1", "")), ("/mcp", port.call("select 1", ""))] {
        let refused = |who| shown(port.send(with(who, target, &sent)));
        let wrong = refused(Some(Who("ana", "another")));
        assert_eq!(wrong.0, 401, "{target}");
        for who in
            [Who("shut", SECRET), Who("late", SECRET), Who("bare", ""), Who("nobody", SECRET)]
        {
            assert_eq!(refused(Some(who)), wrong, "{target} {}", who.0);
        }
        // Without a credential there is nothing wrong with it: only the challenge changes.
        let none = refused(None);
        assert_eq!((none.0, none.2), (401, wrong.2), "{target}");
    }
}

#[test]
fn a_statement_has_the_rights_of_its_role() {
    let port = start();
    with_ana(&port);
    for text in [
        "create table hers (id int primary key, whose text)",
        "insert into hers values (1, 'ana'), (2, 'eva')",
        "create table closed (id int)",
        "alter table hers enable row level security",
        "create policy own on hers using (whose = current_user)",
        "grant select, insert on hers to ana",
    ] {
        port.rows(ROOT, text, "");
    }
    assert_eq!(port.fails(ANA, "select * from closed", ""), (403, "42501".into()));
    assert_eq!(port.fails(ANA, "drop table hers", ""), (403, "42501".into()));
    assert_eq!(port.fails(ANA, &format!("set role {PRODUCT_LOWER}"), ""), (403, "42501".into()));
    assert_eq!(port.rows(ANA, "select id, whose from hers", ""), ["1|ana"]);
    assert_eq!(port.fails(ANA, "insert into hers values (3, 'eva')", ""), (403, "42501".into()));
    assert_eq!(port.rows(ROOT, "select count(*) from hers", ""), ["2"]);

    let (failed, answer) = port.tool(ANA, "select * from closed", "");
    assert!(failed && answer.contains("permission denied for table closed"), "{answer}");
    let (failed, answer) = port.tool(ANA, "select id, whose from hers", "");
    assert!(!failed && answer.contains("ana") && !answer.contains("eva"), "{answer}");
}

#[test]
fn a_value_is_never_text_of_the_statement() {
    let port = start();
    port.rows(ROOT, "create table kept (v text)", "");
    let evil = "'); drop table kept; --";
    let given = format!(", \"parameters\": [{}]", quoted(evil));
    assert_eq!(port.rows(ROOT, "select $1::text", &given), [evil]);
    port.rows(ROOT, "insert into kept values ($1)", &given);
    assert_eq!(port.rows(ROOT, "select v from kept where v = $1", &given), [evil]);
    let (failed, answer) = port.tool(ROOT, "select v from kept where v = $1", &given);
    assert!(!failed && answer.contains("drop table kept"), "{answer}");
    // One that is missing, and one too many.
    assert_eq!(port.fails(ROOT, "select $1::text", "").1, "08P01");
    assert_eq!(port.fails(ROOT, "select 1", &given).1, "08P01");
    // Only one statement, and none of two runs.
    let two = "insert into kept values ('a'); insert into kept values ('b')";
    assert_eq!(port.fails(ROOT, two, ""), (400, "42601".into()));
    let (failed, answer) = port.tool(ROOT, "select 1; select 2", "");
    assert!(failed && answer.contains("cannot insert multiple commands"), "{answer}");
    assert_eq!(port.rows(ROOT, "select count(*) from kept", ""), ["1"]);
}

#[test]
fn the_tool_only_reads() {
    let port = start();
    port.rows(ROOT, "create table kept (v text)", "");
    port.rows(
        ROOT,
        "create function sneaks() returns int language sql volatile as $$ insert into kept values ('x'); select 1 $$",
        "",
    );
    for text in [
        "insert into kept values ('x')",
        "select sneaks()",
        "with w as (insert into kept values ('x') returning v) select v from w",
        "select set_config('transaction_read_only', 'off', true), sneaks()",
    ] {
        let (failed, answer) = port.tool(ROOT, text, "");
        assert!(failed, "{text}: {answer}");
    }
    assert_eq!(port.rows(ROOT, "select count(*) from kept", ""), ["0"]);
    assert_eq!(port.rows(ROOT, "select sneaks()", ""), ["1"]);
}

#[test]
fn a_request_has_limits_of_size_and_of_time() {
    let port = start();
    with_ana(&port);
    let long = format!("select '{}'", "x".repeat(BODY));
    for target in ["/v1/sql", "/mcp"] {
        assert_eq!(port.send(with(Some(ROOT), target, &body(&long, ""))).status, 413, "{target}");
    }
    let slow = "select pg_sleep(60)";
    assert_eq!(port.fails(ROOT, slow, ", \"maxTimeMS\": 200"), (504, "57014".into()));
    // Without one in the request, that of the role.
    port.rows(ROOT, "alter role ana set statement_timeout = '200ms'", "");
    assert_eq!(port.fails(ANA, slow, ""), (504, "57014".into()));
    let (failed, answer) = port.tool(ANA, slow, "");
    assert!(failed && answer.contains("statement timeout"), "{answer}");
}

#[test]
fn a_statement_stops_when_its_client_leaves() {
    let port = start();
    port.rows(ROOT, "create table cut (id int)", "");
    let slow =
        "with w as (insert into cut values (1) returning id) select id, pg_sleep(120) from w";
    let s = port.open(with(Some(ROOT), "/v1/sql", &body(slow, "")));
    port.waits_start("insert into cut");
    s.shutdown(Shutdown::Both).unwrap();
    port.waits_end("insert into cut");
    // Its transaction is undone, and holds nothing.
    assert_eq!(port.rows(ROOT, "select count(*) from cut", ""), ["0"]);
    port.rows(ROOT, "drop table cut", ", \"maxTimeMS\": 20000");

    let s =
        port.open(with(Some(ROOT), "/mcp", &port.call("select 'by the tool', pg_sleep(120)", "")));
    port.waits_start("by the tool");
    drop(s);
    port.waits_end("by the tool");
}

#[test]
fn nothing_of_a_session_is_left_for_the_next_one() {
    let port = start();
    with_ana(&port);
    port.rows(ROOT, "create table kept (v text)", "");
    port.rows(ROOT, "set work_mem = '77MB'", "");
    port.rows(ROOT, "set role ana", "");
    let now = "select current_setting('work_mem'), current_user::text";
    assert_eq!(port.rows(ROOT, now, ""), [format!("4MB|{PRODUCT_LOWER}")]);
    port.rows(ROOT, "create temp table mine (v text)", "");
    assert_eq!(port.fails(ROOT, "select * from mine", ""), (404, "42P01".into()));
    // A transaction that nobody ends is undone with its session, and the next statement commits by itself.
    port.rows(ROOT, "begin", "");
    port.rows(ROOT, "insert into kept values ('a')", "");
    port.rows(ROOT, "rollback", "");
    assert_eq!(port.rows(ROOT, "select v from kept", ""), ["a"]);
    // The same after the tool.
    let (failed, answer) = port.tool(ROOT, "select set_config('work_mem', '66MB', false)", "");
    assert!(!failed, "{answer}");
    let (failed, answer) = port.tool(ROOT, "select 'it is ' || current_setting('work_mem')", "");
    assert!(!failed && answer.contains("it is 4MB"), "{answer}");
}

#[test]
fn a_cursor_is_only_of_who_opened_it() {
    let port = start();
    with_ana(&port);
    let many = "select n from generate_series(1, 5) n";
    let (status, first) = port.sql(ROOT, many, ", \"batchSize\": 2");
    assert_eq!(status, 200);
    let Some(Value::String(id)) = first.get("cursor") else { panic!("{first:?}") };
    assert_eq!(port.cursor(ANA, "GET", id).0, 404);
    let (_, text) = port.cursor(ANA, "DELETE", id);
    assert!(text.contains("\"cursorsKilled\":[]"), "{text}");
    assert_eq!(port.cursor(Who(PRODUCT_LOWER, "another"), "GET", id).0, 401);
    let (status, text) = port.cursor(ROOT, "GET", id);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("[[3],[4],[5]]") && text.contains("\"cursor\":null"), "{text}");
}

#[test]
fn a_password_is_only_for_statements() {
    let port = start();
    let c = "/v1/databases/app/collections/c";
    let routes = [
        ("GET", "/v1/databases".to_owned(), ""),
        ("GET", "/v1/databases/app/collections".to_owned(), ""),
        ("GET", "/v1/status".to_owned(), ""),
        ("GET", "/v1/apiKeys".to_owned(), ""),
        ("POST", "/v1/apiKeys".to_owned(), "{}"),
        ("POST", "/v1/databases/admin/command".to_owned(), r#"{"listDatabases":1}"#),
        ("POST", format!("{c}/find"), r#"{"filter":{}}"#),
        ("POST", format!("{c}/insertOne"), r#"{"document":{"a":1}}"#),
        ("DELETE", c.to_owned(), ""),
        ("POST", "/v1/embeddings".to_owned(), r#"{"model":"m","input":"x"}"#),
    ];
    for (method, target, body) in &routes {
        let mut request = with(Some(ROOT), target, body);
        request.method = (*method).into();
        let r = port.send(request);
        assert_eq!(r.status, 401, "{method} {target}: {}", String::from_utf8_lossy(&r.body));
    }
    // The other tools of MCP neither.
    let of_sql = format!(",\"database\":\"{PRODUCT_LOWER}\",\"sql\":\"select 1\"");
    let call = port.call("select 1", "").replace(&of_sql, "");
    let call = call.replace("\"name\":\"sql\"", "\"name\":\"list-databases\"");
    let r = port.send(with(Some(ROOT), "/mcp", &call));
    let shown = String::from_utf8(r.body).unwrap();
    assert_eq!(r.status, 200, "{shown}");
    assert!(shown.contains("\"isError\":true"), "{shown}");
}

#[test]
fn the_arrow_stream_takes_a_password_too() {
    let port = start();
    with_ana(&port);
    port.rows(ROOT, "create table closed (id int)", "");
    let ask = |text| {
        let mut request = with(Some(ANA), "/v1/sql", &body(text, ""));
        request.headers.retain(|(name, _)| name != "Accept");
        port.send(request.header("Accept", "application/vnd.apache.arrow.stream"))
    };
    let r = ask("select n from generate_series(1, 5000) n");
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert!(r.body.ends_with(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]), "the end of the stream");
    assert_eq!(ask("select id from closed").status, 403);
}
