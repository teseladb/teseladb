//! The port of the BI tools on a cluster of three nodes (025 FR-070, FR-077, T209): a client reaches any node, as the
//! balancer in front of a shared cluster sends it, and each node answers the statements of the connection's session
//! the same way. A statement's rows past its first batch come with `getMore`s in the connection's logical session, by
//! the simple protocol and by the extended one (a portal read in parts), and an error of syntax answers `42601` with
//! its place on every node.

#[cfg(target_os = "linux")]
#[path = "common/bi_client.rs"]
mod bi_client;
#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::net::{SocketAddr, TcpListener};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use bi_client::{Bi, signed_in, sqlstate};
#[cfg(target_os = "linux")]
use common::{Client, READY, config, ok};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_server::sql::listener::SqlPortConfig;
#[cfg(target_os = "linux")]
use teseladb_sqlwire::messages::{Backend, Frontend};

#[cfg(target_os = "linux")]
const DB: &str = "bi";
#[cfg(target_os = "linux")]
const USER: &str = "analyst";
#[cfg(target_os = "linux")]
const PASSWORD: &str = "analyst-pw";
/// More orders than the first batch of the `sql` command (101) and than a `getMore` of the port (1,024) together.
#[cfg(target_os = "linux")]
const ORDERS: i32 = 1_500;
/// The parameter of a node's recipe that names the address of its port of the BI tools.
#[cfg(target_os = "linux")]
const SQL_ADDR: &str = "sqlAddr";

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "every_node_reads_a_statement_past_its_first_batch_in_the_session_and_places_an_error_of_syntax",
            every_node_reads_a_statement_past_its_first_batch_in_the_session_and_places_an_error_of_syntax,
        )],
        &[("bi", bi_node)],
    );
}

/// A node with the port of the BI tools in clear at the address of its parameter [`SQL_ADDR`].
#[cfg(target_os = "linux")]
fn bi_node(a: &NodeArgs) -> NodeConfig {
    let at: SocketAddr = a.param(SQL_ADDR).and_then(|p| p.parse().ok()).expect("sqlAddr=");
    NodeConfig { sql: Some(SqlPortConfig { addrs: vec![at], tls: None }), ..config(a.join.clone()) }
}

/// An address nobody listens on now.
#[cfg(target_os = "linux")]
fn free_addr() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("a free port")
}

/// A node process of recipe `bi` joining `seed`, its BI port at `at`.
#[cfg(target_os = "linux")]
fn start(seed: &[String], at: SocketAddr) -> NodeProc {
    let p = start_self("bi", seed, None, &[&format!("{SQL_ADDR}={at}")]);
    assert!(p.wait_ready(READY), "a node did not start");
    p
}

/// The rows of `messages` as their first column's text.
#[cfg(target_os = "linux")]
fn first_column(messages: &[Backend]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Backend::DataRow(values) => {
                values.first().cloned().flatten().map(|b| String::from_utf8_lossy(&b).into_owned())
            }
            _ => None,
        })
        .collect()
}

/// The ids `0..n` as text.
#[cfg(target_os = "linux")]
fn ids(n: i32) -> Vec<String> {
    (0..n).map(|i| i.to_string()).collect()
}

/// The field `field` of the first error of `messages`.
#[cfg(target_os = "linux")]
fn error_field(messages: &[Backend], field: u8) -> Option<String> {
    messages.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == field).map(|(_, v)| v.clone()),
        _ => None,
    })
}

/// A connection signed in to the BI port at `at`: a node that joined late may not know the user for a moment.
#[cfg(target_os = "linux")]
fn signed_in_at(at: SocketAddr) -> Bi {
    let end = Instant::now() + READY;
    loop {
        let mut bi = Bi::connect(at);
        let answer = bi.login(USER, PASSWORD, DB);
        if signed_in(&answer) {
            return bi;
        }
        assert!(Instant::now() < end, "{at}: {answer:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The answer of simple query `sql`, asked again while the node does not know the table yet (`42P01`).
#[cfg(target_os = "linux")]
fn query_known(bi: &mut Bi, sql: &str) -> Vec<Backend> {
    let end = Instant::now() + READY;
    loop {
        let answer = bi.query(sql);
        if sqlstate(&answer).as_deref() != Some("42P01") || Instant::now() >= end {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The extended protocol's portal of `sql`, read `part` rows at a time: the rows, and the messages of the last part.
#[cfg(target_os = "linux")]
fn portal_in_parts(bi: &mut Bi, sql: &str, part: i32) -> (Vec<String>, Vec<Backend>) {
    bi.send(&[
        Frontend::Parse { name: String::new(), query: sql.to_owned(), param_types: Vec::new() },
        Frontend::Bind {
            portal: String::new(),
            statement: String::new(),
            param_formats: Vec::new(),
            params: Vec::new(),
            result_formats: Vec::new(),
        },
        Frontend::Describe {
            target: teseladb_sqlwire::messages::Target::Portal,
            name: String::new(),
        },
        Frontend::Execute { portal: String::new(), max_rows: part },
        Frontend::Flush,
    ]);
    let mut rows = Vec::new();
    loop {
        let mut messages = Vec::new();
        let mut suspended = false;
        while let Some(m) = bi.next() {
            let end = matches!(
                m,
                Backend::PortalSuspended
                    | Backend::CommandComplete(_)
                    | Backend::ErrorResponse(_)
                    | Backend::ReadyForQuery(_)
            );
            suspended = m == Backend::PortalSuspended;
            messages.push(m);
            if end {
                break;
            }
        }
        rows.extend(first_column(&messages));
        if !suspended {
            bi.send(&[Frontend::Sync]);
            messages.extend(bi.until_ready());
            return (rows, messages);
        }
        bi.send(&[Frontend::Execute { portal: String::new(), max_rows: part }, Frontend::Flush]);
    }
}

#[cfg(target_os = "linux")]
fn every_node_reads_a_statement_past_its_first_batch_in_the_session_and_places_an_error_of_syntax()
{
    let addrs = [free_addr(), free_addr(), free_addr()];
    let first = start(&[], addrs[0]);
    let seed = vec![first.peer_addr().to_string()];
    let nodes = [first, start(&seed, addrs[1]), start(&seed, addrs[2])];
    common::wait_sql_ready_all(&nodes);
    let mut c = Client::new(&nodes[0]);
    let role = Document::new().with("role", "readWriteAnyDatabase").with("db", "admin");
    let create = Document::new()
        .with("createUser", USER)
        .with("pwd", PASSWORD)
        .with("roles", Value::Array(vec![Value::Document(role)]));
    let r = c.run("admin", create);
    assert!(ok(&r), "{r:?}");
    let orders: Vec<Value> = (0..ORDERS)
        .map(|i| Value::Document(Document::new().with("_id", i).with("country", "ES")))
        .collect();
    let r = c.run(DB, Document::new().with("insert", "orders").with("documents", orders));
    assert!(ok(&r), "{r:?}");
    let all = "SELECT _id FROM orders ORDER BY _id";
    for at in addrs {
        let mut bi = signed_in_at(at);
        // The simple protocol: the rows past the first batch come from `getMore`s in the connection's session.
        let answer = query_known(&mut bi, all);
        assert_eq!(sqlstate(&answer), None, "{at}: {:?}", error_field(&answer, b'M'));
        assert_eq!(first_column(&answer), ids(ORDERS), "{at}");
        // A comma before `FROM` ends the list of the projection, as in the grammar brought (the statement the e2e of
        // psql took for an error of syntax): it reads every row.
        let trailing = bi.query("SELECT _id,\nFROM orders ORDER BY _id");
        assert_eq!(sqlstate(&trailing), None, "{at}: {:?}", error_field(&trailing, b'M'));
        assert_eq!(first_column(&trailing).len(), ids(ORDERS).len(), "{at}");
        // The extended protocol, a portal read 700 rows at a time: its later parts come from `getMore`s too.
        let (rows, last) = portal_in_parts(&mut bi, all, 700);
        assert_eq!(sqlstate(&last), None, "{at}: {:?}", error_field(&last, b'M'));
        assert_eq!(rows, ids(ORDERS), "{at}");
        // An error of syntax on the second line: 42601 at its character, counted from 1 over the lines.
        let broken = bi.query("SELECT _id\nFROM orders WHERE )");
        assert_eq!(sqlstate(&broken).as_deref(), Some("42601"), "{at}: {broken:?}");
        assert_eq!(error_field(&broken, b'P').as_deref(), Some("30"), "{at}: {broken:?}");
        // The connection goes on.
        assert_eq!(first_column(&bi.query("SELECT 1 AS a")), vec!["1".to_owned()], "{at}");
    }
    assert!(nodes.into_iter().map(NodeProc::stop).all(|s| s.success()));
}

#[cfg(not(target_os = "linux"))]
fn main() {}
