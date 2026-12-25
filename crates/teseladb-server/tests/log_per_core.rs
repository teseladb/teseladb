//! A node whose cores each keep their own device log on their shard (012 FR-038): what it wrote
//! is there after a stop and a start over the same data directory, each core's log is under its
//! own directory and the node's one log holds nothing. A data directory that keeps its log one
//! way does not start the other way, where what the log holds would not be read.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/ranges.rs"]
mod ranges;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::fs;
use std::path::PathBuf;

use common::{READY, config, local};
use rel_client::Client;
use teseladb_io::device_log::format;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::log_place::PER_CORE_DIR;
use teseladb_server::node::{Node, NodeConfig, NodeError, lock_dir};

const CORES: u16 = 4;
/// Where the table is cut: a range for each core.
const CUTS: [&str; 3] = ["(100)", "(200)", "(300)"];
const ROWS: usize = 400;

/// A data directory removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir()
            .join(format!("teseladb-log-per-core-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Dir(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn try_start(dir: &Dir, per_core: bool) -> Result<Node, NodeError> {
    let cfg = NodeConfig {
        data_dir: Some(dir.0.clone()),
        cores: Some(CORES),
        log_per_core: Some(per_core),
        admin_listen: Some(local()),
        ..config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock))
}

fn start(dir: &Dir, per_core: bool) -> Node {
    let node = try_start(dir, per_core).expect("starts");
    assert!(node.wait_ready(READY));
    node
}

/// Whether `dir` holds a file or a directory.
fn holds(dir: &std::path::Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Makes the table, with a range on each core: every one writes.
fn table(node: &Node, c: &mut Client) {
    c.run("create table c (id int primary key, v int)");
    let at = node.admin_addr().unwrap().to_string();
    ranges::cut(&at, "c", &CUTS);
    ranges::spread(&at, "c", CORES);
}

fn count(c: &mut Client) -> usize {
    c.one("select count(*) from c").parse().unwrap()
}

#[test]
fn a_node_with_a_log_for_each_core_keeps_what_it_wrote_over_a_restart() {
    let dir = Dir::new("restart");
    let node = start(&dir, true);
    let mut c = Client::of(&node);
    table(&node, &mut c);
    c.run(&format!("insert into c select i, i from generate_series(0, {}) i", ROWS - 1));
    assert_eq!(count(&mut c), ROWS);
    drop(c);
    node.stop();

    // Each core's log is under its own directory, and the node's one log holds nothing.
    for core in 0..CORES {
        let log = dir.0.join(PER_CORE_DIR).join(core.to_string()).join(format::DIR);
        assert!(holds(&log), "core {core} has no log of its own at {}", log.display());
    }
    assert!(!holds(&dir.0.join(format::DIR)), "the node's one log holds files");

    let node = start(&dir, true);
    let mut c = Client::of(&node);
    assert_eq!(count(&mut c), ROWS, "the rows written before");
    assert_eq!(c.rows("select id, v from c where id % 80 = 0").len(), 5);
    drop(c);
    node.stop();

    // The same directory with the node's one log would read nothing of what the cores wrote.
    let refused = try_start(&dir, false).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains("a Raft log for each core"), "started, or failed with: {refused}");
}

#[test]
fn a_data_directory_with_the_node_s_one_log_does_not_start_with_a_log_for_each_core() {
    let dir = Dir::new("one-log");
    let node = start(&dir, false);
    let mut c = Client::of(&node);
    c.run("create table c (id int primary key)");
    c.run("insert into c select generate_series(1, 10)");
    drop(c);
    node.stop();
    assert!(holds(&dir.0.join(format::DIR)));
    let refused = try_start(&dir, true).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains("needs a new data directory"), "started, or failed with: {refused}");
    // As it was, it starts and has what it wrote.
    let node = start(&dir, false);
    let mut c = Client::of(&node);
    assert_eq!(count(&mut c), 10);
    drop(c);
    node.stop();
}
