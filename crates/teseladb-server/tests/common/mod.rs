//! What the tests of running nodes share: the configuration of a node, whose sessions `rel_client.rs` starts, and its data
//! directory.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use teseladb_server::node::NodeConfig;
use teseladb_server::rel::{Access, RelPortConfig};

pub const READY: Duration = Duration::from_secs(30);

/// A loopback port the system chooses.
pub fn local() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

/// The port of SQL of a node of a test: on a loopback port the system chooses, where anyone is any role.
pub fn open_port() -> RelPortConfig {
    let access = Access { insecure: true, ..Access::default() };
    RelPortConfig { addrs: vec![local()], tls: None, access }
}

/// A node of two cores that joins the nodes of `join`, or makes the cluster when there are none.
pub fn config(join: Vec<String>) -> NodeConfig {
    NodeConfig { cores: Some(2), join, rel: Some(open_port()), ..NodeConfig::default() }
}

pub fn until<T>(what: &str, f: impl FnMut() -> Option<T>) -> T {
    until_in(READY, what, f)
}

/// [`until`] with another limit.
pub fn until_in<T>(limit: Duration, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + limit;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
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
