//! A node whose device log writes on a thread of its own, off the shards (012 FR-041): what it
//! wrote is there after a stop and a start over the same data directory, with the writer on its
//! thread again and with the writer on shard 0, because the log's files are the same either way.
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
use teseladb_server::node::{Node, NodeConfig, lock_dir};

const CORES: u16 = 4;
/// Where the table is cut: a range for each core.
const CUTS: [&str; 3] = ["(100)", "(200)", "(300)"];
const ROWS: usize = 400;

/// A data directory removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let p = std::env::temp_dir()
            .join(format!("teseladb-log-on-thread-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Dir(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start(dir: &Dir, on_thread: bool) -> Node {
    let cfg = NodeConfig {
        data_dir: Some(dir.0.clone()),
        cores: Some(CORES),
        log_on_thread: Some(on_thread),
        admin_listen: Some(local()),
        ..config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).expect("starts");
    assert!(node.wait_ready(READY));
    node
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

/// The threads of this process named `name`.
fn threads_named(name: &str) -> usize {
    let Ok(tasks) = fs::read_dir("/proc/self/task") else { return 0 };
    tasks
        .filter_map(Result::ok)
        .filter(|t| fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == name))
        .count()
}

/// Inserts `ROWS` rows from `from` on, across the ranges of the node's cores.
fn insert(c: &mut Client, from: usize) {
    c.run(&format!(
        "insert into c select i, i from generate_series({from}, {}) i",
        from + ROWS - 1
    ));
}

#[test]
fn a_node_with_its_log_on_a_thread_keeps_what_it_wrote_whichever_writer_starts_next() {
    let dir = Dir::new("restart");
    let node = start(&dir, true);
    assert_eq!(threads_named("teseladb-log"), 1, "the log's writer has its thread");
    let mut c = Client::of(&node);
    table(&node, &mut c);
    insert(&mut c, 0);
    assert_eq!(count(&mut c), ROWS);
    drop(c);
    node.stop();
    assert_eq!(threads_named("teseladb-log"), 0, "the thread ends with the node");
    let log = dir.0.join(format::DIR);
    assert!(fs::read_dir(&log).is_ok_and(|mut files| files.next().is_some()), "the node's log");

    // The writer on shard 0 reads what the thread wrote, and writes more.
    let node = start(&dir, false);
    assert_eq!(threads_named("teseladb-log"), 0);
    let mut c = Client::of(&node);
    assert_eq!(count(&mut c), ROWS, "the rows written before");
    insert(&mut c, ROWS);
    assert_eq!(count(&mut c), 2 * ROWS);
    drop(c);
    node.stop();

    // And the thread reads what both wrote.
    let node = start(&dir, true);
    let mut c = Client::of(&node);
    assert_eq!(count(&mut c), 2 * ROWS);
    assert_eq!(c.rows("select id, v from c where id % 80 = 0").len(), 10);
    drop(c);
    node.stop();
}
