//! What the client-port tests share: a node's configuration and a client that sends commands
//! as `OP_MSG` and reads the replies.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Limits, RawDoc, Value};
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_wire::msg::{HEADER_LEN, Header, MAX_COMMAND_SIZE, OpMsg};

pub const READY: Duration = Duration::from_secs(30);

pub fn config(join: Vec<String>) -> NodeConfig {
    NodeConfig {
        cores: Some(2),
        join,
        client: Some(ClientConfig {
            addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            ..ClientConfig::new(Vec::new())
        }),
        ..NodeConfig::default()
    }
}

pub struct Client {
    pub s: TcpStream,
    next: i32,
}

/// A node whose clients' port a [`Client`] connects to: in this process or in its own.
pub trait ClientPort {
    /// The first address of its clients' port.
    fn client_port(&self) -> SocketAddr;
}

impl ClientPort for Node {
    fn client_port(&self) -> SocketAddr {
        self.client_addrs()[0]
    }
}

impl<T: ClientPort> ClientPort for &T {
    fn client_port(&self) -> SocketAddr {
        (*self).client_port()
    }
}

impl ClientPort for SocketAddr {
    fn client_port(&self) -> SocketAddr {
        *self
    }
}

impl ClientPort for teseladb_server::procs::NodeProc {
    fn client_port(&self) -> SocketAddr {
        self.client_addrs()[0]
    }
}

impl Client {
    pub fn new(node: &impl ClientPort) -> Client {
        Client::waiting(node, Duration::from_secs(40))
    }

    /// A client of `node` that waits up to `wait` for each reply.
    pub fn waiting(node: &impl ClientPort, wait: Duration) -> Client {
        let s = TcpStream::connect(node.client_port()).unwrap();
        s.set_read_timeout(Some(wait)).unwrap();
        Client { s, next: 1 }
    }

    pub fn run(&mut self, db: &str, cmd: Document) -> Document {
        self.send(db, cmd);
        self.receive()
    }

    /// Sends `cmd` without reading its reply.
    pub fn send(&mut self, db: &str, cmd: Document) {
        let mut cmd = cmd;
        cmd.push("$db", db);
        self.next += 1;
        let msg = OpMsg::encode(self.next, 0, 0, &cmd.to_bytes().unwrap());
        self.s.write_all(&msg).unwrap();
    }

    /// Reads the next reply.
    pub fn receive(&mut self) -> Document {
        let mut h = [0u8; HEADER_LEN];
        self.s.read_exact(&mut h).unwrap();
        let header = Header::parse(&h);
        let mut rest = vec![0u8; header.length as usize - HEADER_LEN];
        self.s.read_exact(&mut rest).unwrap();
        // A reply may pass a stored document's 16 MiB by 16 KiB, as a driver accepts it: a full batch does.
        let limits = Limits { max_size: MAX_COMMAND_SIZE, ..Limits::default() };
        Document::from(RawDoc::from_bytes_with(&rest[5..], limits).unwrap())
    }
}

pub fn ok(d: &Document) -> bool {
    d.get("ok") == Some(&Value::Double(1.0))
}

pub fn batch(d: &Document, field: &str) -> Vec<Value> {
    let Some(Value::Document(c)) = d.get("cursor") else { panic!("no cursor in {d:?}") };
    match c.get(field) {
        Some(Value::Array(a)) => a.clone(),
        other => panic!("{other:?}"),
    }
}

pub fn docs(range: std::ops::Range<i32>) -> Value {
    Value::Array(
        range.map(|i| Value::Document(Document::new().with("_id", i).with("v", i * 10))).collect(),
    )
}

pub fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + READY;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether a node that answered `serverStatus` with `status` runs SQL statements now (`sql.ready`, 025 FR-086).
pub fn sql_ready_in(status: &Document) -> bool {
    matches!(
        status.get("sql"),
        Some(Value::Document(sql)) if sql.get("ready") == Some(&Value::Boolean(true))
    )
}

/// Waits until `c`'s node runs SQL statements: right after a node starts or joins, the gates of the SQL frames stay
/// shut, and the `sql` command answers `CommandNotSupported`, until every node of the cluster recorded its versions
/// on its first ticks with Group 0 (lane R56). It polls `serverStatus.sql.ready` for at most [`READY`] and panics
/// with the last answer if the node never says it is ready.
pub fn wait_sql_ready_with(c: &mut Client) {
    let end = Instant::now() + READY;
    loop {
        let status = c.run("admin", Document::new().with("serverStatus", 1));
        if sql_ready_in(&status) {
            return;
        }
        assert!(
            Instant::now() < end,
            "the node's SQL was not ready within {READY:?} (serverStatus.sql.ready): {:?}",
            status.get("sql").or_else(|| status.get("errmsg"))
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// [`wait_sql_ready_with`] on a connection of its own to `node`.
pub fn wait_sql_ready(node: &impl ClientPort) {
    wait_sql_ready_with(&mut Client::new(node));
}

/// [`wait_sql_ready`] on every node of a cluster: a statement may start on any of them.
pub fn wait_sql_ready_all<N: ClientPort>(nodes: &[N]) {
    for node in nodes {
        wait_sql_ready(node);
    }
}

/// The fragments [`teseladb_server::sql_host::hold_fragments`] holds, let go when this drops: a test that fails while
/// it holds them leaves no statement waiting for them (lane E2: the stop of the node then waited for that statement,
/// 50 minutes without a word).
pub struct HeldFragments;

impl HeldFragments {
    /// Holds the fragments that reach this process's node from now on.
    pub fn hold() -> HeldFragments {
        teseladb_server::sql_host::hold_fragments();
        HeldFragments
    }
}

impl Drop for HeldFragments {
    fn drop(&mut self) {
        teseladb_server::sql_host::release_fragments();
    }
}

/// A node's data directory under the system's temporary one, removed when the test ends.
pub struct DataDir(pub std::path::PathBuf);

impl DataDir {
    pub fn new(name: &str) -> DataDir {
        let p = std::env::temp_dir().join(format!("teseladb-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        DataDir(p)
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
