//! The port of the SQL sessions of a running node (036 T010; FR-001, FR-002, FR-009, FR-011, FR-012): a session makes a
//! table and reads it, another one sees it, a password is asked for unless the node is insecure, a cancellation stops a
//! statement, a client too many is told so, a port that another program has stops the start, and a node that stops tells
//! its clients.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use common::{DataDir, READY, config};
use rel_client::{Client, MADE, first_values, state};
use teseladb_hlc::Says;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::node::{Node, NodeConfig, lock_dir};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_server::service_config::ServiceConfig;
use teseladb_sqlwire::messages::{Backend, Initial};
use teseladb_types::Nanos;

fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn open(access: Access, max: usize, port: u16) -> NodeConfig {
    let base = config(Vec::new());
    let service = ServiceConfig { max_connections: max, ..ServiceConfig::default() };
    let rel = Some(RelPortConfig { addrs: vec![local(port)], tls: None, access });
    NodeConfig { rel, service, ..base }
}

fn start(access: Access, max: usize) -> Node {
    let node = Node::start(open(access, max, 0), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    node
}

fn insecure() -> Access {
    Access { insecure: true, ..Access::default() }
}

/// Asks to cancel the statement of a session from a connection of its own, which gets no answer.
fn cancel(node: &Node, (process_id, secret_key): (i32, i32)) {
    let mut socket = TcpStream::connect(node.rel_addrs()[0]).unwrap();
    let mut bytes = Vec::new();
    Initial::Cancel { process_id, secret_key }.write(&mut bytes);
    socket.write_all(&bytes).unwrap();
    assert_eq!(socket.read(&mut [0; 16]).unwrap_or(0), 0, "it gets no answer");
}

#[test]
fn a_session_makes_a_table_that_another_one_reads() {
    let node = start(insecure(), 100);
    let mut one = Client::new(node.rel_addrs()[0]);
    for text in ["create table t (a int primary key)", "insert into t values (1), (2)"] {
        let answer = one.query(text);
        assert_eq!(state(&answer), None, "{answer:?}");
    }
    let mut other = Client::new(node.rel_addrs()[0]);
    assert_eq!(first_values(&other.query("select a from t order by a")), ["1", "2"]);
    assert_eq!(state(&other.query("insert into t values (1)")).as_deref(), Some("23505"));
    node.stop();
}

#[test]
fn a_password_is_asked_for_unless_the_node_is_insecure() {
    let node = start(Access { password: Some("s3cret".into()), ..Access::default() }, 100);
    let until = Instant::now() + MADE;
    let offered = loop {
        let (_, answer) = Client::enter(node.rel_addrs()[0], PRODUCT_LOWER);
        if let Some(Backend::AuthenticationSasl(offered)) = answer.last() {
            break offered.clone();
        }
        assert!(Instant::now() < until, "{answer:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(offered, ["SCRAM-SHA-256"]);
    node.stop();
}

#[test]
fn a_cancellation_stops_the_statement_of_its_key_alone() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    client.send("select pg_sleep(60)");
    std::thread::sleep(Duration::from_millis(300));
    let (process_id, secret) = client.key;
    for secret_key in [secret ^ 1, secret] {
        cancel(&node, (process_id, secret_key));
    }
    assert_eq!(state(&client.answer()).as_deref(), Some("57014"));
    assert_eq!(first_values(&client.query("select 1")), ["1"]);
    node.stop();
}

/// A statement that waits because the clock of its node may not give marks ends by its time or by a cancellation (033
/// FR-001a).
#[test]
fn a_statement_that_waits_for_the_clock_can_be_stopped() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    for text in ["create table t (a int)", "insert into t values (1)"] {
        assert_eq!(state(&client.query(text)), None, "{text}");
    }
    let read = "select count(*) from t";
    assert_eq!(first_values(&client.query(read)), ["1"]);
    let mut hurried = Client::new(node.rel_addrs()[0]);
    hurried.query("set statement_timeout = '300ms'");
    assert_eq!(first_values(&hurried.query(read)), ["1"]);
    // A core that the node does not have says that the clock is out, and no other one takes it back.
    let place = u16::from(u8::MAX);
    node.clock().0.say(place, Says::Out, Nanos::ZERO, 0);
    assert_eq!(state(&hurried.query(read)).as_deref(), Some("57014"));
    client.send(read);
    std::thread::sleep(Duration::from_millis(300));
    cancel(&node, client.key);
    assert_eq!(state(&client.answer()).as_deref(), Some("57014"));
    node.stop();
}

#[test]
fn a_cancellation_that_comes_between_two_statements_stops_neither() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    assert_eq!(first_values(&client.query("select 1")), ["1"]);
    cancel(&node, client.key);
    // It goes from the shard of its connection to that of the session.
    std::thread::sleep(Duration::from_millis(300));
    let answer = client.query("select pg_sleep(0.1), 2");
    assert_eq!(state(&answer), None, "{answer:?}");
    assert_eq!(first_values(&answer).len(), 1);
    node.stop();
}

#[test]
fn a_client_too_many_is_told_so() {
    let node = start(insecure(), 1);
    let _one = Client::new(node.rel_addrs()[0]);
    let (_, answer) = Client::enter(node.rel_addrs()[0], PRODUCT_LOWER);
    assert_eq!(state(&answer).as_deref(), Some("53300"), "{answer:?}");
    node.stop();
}

#[test]
fn a_port_in_use_stops_the_start_with_its_name() {
    let taken = TcpListener::bind(local(0)).unwrap();
    let at = taken.local_addr().unwrap();
    let cfg = open(insecure(), 100, at.port());
    let error = Node::start(cfg, DiskPlace::Memory, None).unwrap_err().to_string();
    assert!(error.contains(&format!("SQL port {at}")), "{error}");
}

/// Writes a row and takes long.
const WRITES: &str =
    "with w as (insert into cut values (1) returning a) select a, pg_sleep(60) from w";

fn wait_for(client: &mut Client, text: &str, wanted: &str) {
    let until = Instant::now() + MADE;
    while first_values(&client.query(text)) != [wanted] {
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_session_that_ends_in_a_statement_commits_nothing_with_the_sync_that_came_already() {
    let node = start(insecure(), 100);
    let mut other = Client::new(node.rel_addrs()[0]);
    other.query("create table cut (a int)");
    let writing =
        "select count(*) from pg_stat_activity where query like 'with w%' and state = 'active'";

    // Of its own.
    let mut client = Client::new(node.rel_addrs()[0]);
    client.query("set transaction_timeout = '300ms'");
    client.send_at_once(WRITES);
    assert_eq!(client.last_words().as_deref(), Some("25P04"));
    assert_eq!(first_values(&other.query("select count(*) from cut")), ["0"]);

    // By another one.
    let mut client = Client::new(node.rel_addrs()[0]);
    client.send_at_once(WRITES);
    wait_for(&mut other, writing, "1");
    let ends = "select pg_terminate_backend(pid) from pg_stat_activity where query like 'with w%'";
    assert_eq!(first_values(&other.query(ends)), ["t"]);
    assert_eq!(client.last_words().as_deref(), Some("57P01"));
    assert_eq!(first_values(&other.query("select count(*) from cut")), ["0"]);

    // Its client leaves.
    let mut client = Client::new(node.rel_addrs()[0]);
    client.query("set client_connection_check_interval = '100ms'");
    client.send_at_once(WRITES);
    wait_for(&mut other, writing, "1");
    drop(client);
    wait_for(&mut other, writing, "0");
    assert_eq!(first_values(&other.query("select count(*) from cut")), ["0"]);

    // In a block that waits too long for its client, whose `Sync` was answered.
    let mut client = Client::new(node.rel_addrs()[0]);
    client.query("set idle_in_transaction_session_timeout = '300ms'");
    client.query("begin");
    client.send_at_once("insert into cut values (1)");
    assert_eq!(state(&client.answer()), None);
    assert_eq!(client.last_words().as_deref(), Some("25P03"));
    assert_eq!(first_values(&other.query("select count(*) from cut")), ["0"]);
    node.stop();
}

#[test]
fn a_node_that_stops_undoes_the_statement_whose_sync_came_already() {
    let dir = DataDir::new("rel-stop");
    let run = || {
        let base = open(insecure(), 100, 0);
        let config = NodeConfig { data_dir: Some(dir.0.clone()), ..base };
        let lock = lock_dir(&dir.0).unwrap();
        let node = Node::start(config, DiskPlace::Files(dir.0.clone()), Some(lock)).unwrap();
        assert!(node.wait_ready(READY));
        node
    };
    let node = run();
    let mut other = Client::new(node.rel_addrs()[0]);
    other.query("create table cut (a int)");
    other.query("insert into cut values (7)");
    let mut client = Client::new(node.rel_addrs()[0]);
    client.send_at_once(WRITES);
    wait_for(&mut other, "select count(*) from pg_stat_activity where query like 'with w%'", "1");
    let stopped = std::thread::spawn(move || node.stop());
    assert_eq!(client.last_words().as_deref(), Some("57P01"));
    stopped.join().unwrap();
    let node = run();
    assert_eq!(first_values(&Client::new(node.rel_addrs()[0]).query("select a from cut")), ["7"]);
    node.stop();
}

#[test]
fn a_node_that_stops_tells_its_clients() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    let stopped = std::thread::spawn(move || node.stop());
    assert_eq!(state(&client.answer()).as_deref(), Some("57P01"));
    stopped.join().unwrap();
}

#[test]
fn a_connection_that_waits_hears_what_another_one_notifies() {
    let node = start(insecure(), 100);
    let mut hears = Client::new(node.rel_addrs()[0]);
    let mut tells = Client::new(node.rel_addrs()[0]);
    let answer = hears.query("listen orders");
    assert_eq!(state(&answer), None, "{answer:?}");
    for text in ["notify orders, 'one'", "select pg_notify('orders', 'two')"] {
        let answer = tells.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }
    for payload in ["one", "two"] {
        assert_eq!(hears.notification(), ("orders".to_owned(), payload.to_owned()));
    }
    node.stop();
}

/// A session that ends in a statement lets go of the version of the schema it worked with: those that change the shared
/// catalogs later wait for nobody (033 FR-005).
#[test]
fn the_shared_catalogs_change_after_a_session_that_ended_in_a_statement() {
    let node = start(insecure(), 100);
    let mut other = Client::new(node.rel_addrs()[0]);
    let asleep = "select count(*) from pg_stat_activity where query like 'select pg_sleep%' and state = 'active'";
    let mut client = Client::new(node.rel_addrs()[0]);
    client.send_at_once("select pg_sleep(60)");
    wait_for(&mut other, asleep, "1");
    let ends = "select pg_terminate_backend(pid) from pg_stat_activity where query like 'select pg_sleep%'";
    assert_eq!(first_values(&other.query(ends)), ["t"]);
    assert_eq!(client.last_words().as_deref(), Some("57P01"));
    other.query("set statement_timeout = '30s'");
    for text in
        ["create role one", "create role two", "create database three", "drop database three"]
    {
        let answer = other.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }
    node.stop();
}

/// The memory of `EXPLAIN (MEMORY)` is that of the engine, which only a node on Linux has (034 T013). The engine counts it
/// by pages, so a plan of any size takes none when it fits in what was given back before (DP-047): the test asks for the line
/// and for its two figures to be the same one.
#[test]
fn an_explain_has_the_line_of_the_memory_the_planner_took() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    client.query("create table m (a int primary key, b int)");
    let lines = first_values(&client.query("explain (memory, costs off) select a + 1 from m"));
    let memory = lines.iter().find_map(|l| l.trim().strip_prefix("Memory: used="));
    let (used, allocated) = memory.and_then(|m| m.split_once("kB  allocated=")).expect("its line");
    let used: u64 = used.parse().expect("a number");
    assert_eq!(allocated.strip_suffix("kB").and_then(|n| n.parse().ok()), Some(used));
    node.stop();
}
