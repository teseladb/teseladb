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

use common::{READY, config};
use rel_client::{Client, MADE, first_values, state};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_sqlwire::messages::{Backend, Initial};

fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn open(access: Access, max: usize, port: u16) -> NodeConfig {
    let base = config(Vec::new());
    let client = base.client.clone().map(|c| ClientConfig { max_connections: max, ..c });
    let rel = Some(RelPortConfig { addrs: vec![local(port)], tls: None, access });
    NodeConfig { rel, client, ..base }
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

#[test]
fn a_node_that_stops_tells_its_clients() {
    let node = start(insecure(), 100);
    let mut client = Client::new(node.rel_addrs()[0]);
    let stopped = std::thread::spawn(move || node.stop());
    assert_eq!(state(&client.answer()).as_deref(), Some("57P01"));
    stopped.join().unwrap();
}
