//! The ready line of a node and of a development cluster: whoever reads it enters by SQL right then, and until then the
//! log says what the node waits for.
#![cfg(target_os = "linux")]

#[path = "common/rel_client.rs"]
mod rel_client;

use std::cell::Cell;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rel_client::{Client, MADE};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::log::{Format, Level, Logger};
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_server::serve;
use teseladb_sqlwire::messages::Backend;
use teseladb_sys::process::{Stop, send_stop};

/// What a node writes, and what is done when it does.
struct Out<F>(Vec<u8>, F);

impl<F: FnMut()> std::io::Write for Out<F> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(bytes);
        (self.1)();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log of a node, which the test reads while it runs.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn has(&self, text: &str) -> bool {
        String::from_utf8_lossy(&self.0.lock().unwrap()).contains(text)
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A node with a port of SQL, in memory.
fn node_with_sql(wait_for_restore: bool) -> Node {
    let access = Access { insecure: true, ..Access::default() };
    let addrs = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))];
    let config = NodeConfig {
        cores: Some(1),
        rel: Some(RelPortConfig { addrs, tls: None, access }),
        wait_for_restore,
        ..NodeConfig::default()
    };
    Node::start(config, DiskPlace::Memory, None).unwrap()
}

/// `teseladb dev` with `nodes` nodes, on ports the system chooses.
fn dev(nodes: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_teseladb"))
        .args(["dev", "--nodes", nodes, "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// A session of the node at `at` comes in at the first try.
fn enters(at: SocketAddr) {
    let (_, answer) = Client::enter(at, PRODUCT_LOWER);
    assert!(matches!(answer.last(), Some(Backend::ReadyForQuery(_))), "{at}: {answer:?}");
}

/// The ready lines of a development cluster come when each of its nodes takes sessions.
#[test]
fn a_development_cluster_takes_sessions_once_it_says_it_is_ready() {
    const NODES: usize = 3;
    let mut dev = dev(&NODES.to_string());
    let mut log = BufReader::new(dev.stderr.take().unwrap()).lines().map(Result::unwrap);
    let mut out = BufReader::new(dev.stdout.take().unwrap()).lines().map(Result::unwrap);
    // The log goes on being read, so that the nodes do not wait to write it.
    let (ports, found) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in log.by_ref().filter(|l| l.contains("port of SQL node_id=")) {
            let addr = line.split("addr=").nth(1).expect("an address").trim();
            let _ = ports.send(addr.parse::<SocketAddr>().expect("an address"));
        }
    });
    for k in 1..=NODES {
        let line = out.next().expect("a ready line");
        assert!(line.starts_with(&format!("ready node_id={k} ")), "{line}");
    }
    found.iter().take(NODES).for_each(enters);
    send_stop(dev.id(), Stop::Terminate).unwrap();
    assert_eq!(dev.wait().unwrap().code(), Some(0));
    reader.join().unwrap();
}

/// A development cluster that is still making its databases says so, ends when it is asked and writes no ready line.
#[test]
fn a_development_cluster_stops_before_its_sql_is_there() {
    let mut dev = dev("1");
    let mut lines = BufReader::new(dev.stderr.take().unwrap()).lines().map(Result::unwrap);
    assert!(lines.any(|l| l.contains("SQL does not take sessions yet node_id=1")));
    // The rest is read, so that nobody waits to write it.
    let rest = std::thread::spawn(move || lines.count());
    send_stop(dev.id(), Stop::Terminate).unwrap();
    let out = dev.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "");
    rest.join().unwrap();
}

/// Whoever reads the ready line enters by SQL right then, and the log said meanwhile what the node waited for.
#[test]
fn the_ready_line_says_that_sql_takes_sessions() {
    let node = node_with_sql(false);
    let (at, entered) = (node.rel_addrs()[0], Rc::new(Cell::new(false)));
    let (told, written) = (entered.clone(), Log::default());
    let mut out = Out(Vec::new(), move || {
        enters(at);
        told.set(true);
    });
    let log = Logger::new(Level::Info, Format::Text, Box::new(written.clone()));
    let code = serve(node, Format::Text, &log, &mut out, &|| entered.get(), MADE);
    assert_eq!(code, 0);
    drop(log);
    assert!(out.0.starts_with(b"ready node_id=1 "), "{:?}", String::from_utf8_lossy(&out.0));
    assert!(written.has("SQL does not take sessions yet waiting_for="), "it waited for SQL");
}

/// A node that waits for a backup takes no sessions, so it is not ready: the log says why, and it stops when it is told.
#[test]
fn a_node_that_waits_for_a_backup_is_not_ready() {
    let (node, written) = (node_with_sql(true), Log::default());
    let log = Logger::new(Level::Info, Format::Text, Box::new(written.clone()));
    let waits =
        || written.has("SQL does not take sessions yet waiting_for=\"a backup to be restored\"");
    let mut out = Vec::new();
    assert_eq!(serve(node, Format::Text, &log, &mut out, &waits, MADE), 0);
    assert!(out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
}
