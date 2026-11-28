//! A node whose cores each keep their own device log on their shard (012 FR-038): what it wrote
//! is there after a stop and a start over the same data directory, each core's log is under its
//! own directory and the node's one log holds nothing. A data directory that keeps its log one
//! way does not start the other way, where what the log holds would not be read.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Client, READY, batch, config, docs, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_io::device_log::format;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::log_place::PER_CORE_DIR;
use teseladb_server::node::{Node, NodeConfig, NodeError, lock_dir};

const DB: &str = "logs";
const CORES: u16 = 4;
const DOCS: i32 = 400;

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

fn count(c: &mut Client, coll: &str) -> Option<Value> {
    let r = c.run(DB, Document::new().with("count", coll));
    ok(&r).then(|| r.get("n").cloned()).flatten()
}

#[test]
fn a_node_with_a_log_for_each_core_keeps_what_it_wrote_over_a_restart() {
    let dir = Dir::new("restart");
    let node = start(&dir, true);
    let mut c = Client::new(&node);
    // A collection over the partitions of the node's cores (D-186): every core writes.
    let r = c.run(DB, Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    for at in (0..DOCS).step_by(100) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 100));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    // The count reaches what was written: right after an insert across partitions, and while the
    // partitions of a new collection go to their cores, it may still be short of it (two
    // defects of the counts read from the views, whatever the log, 007 FR-039).
    until("the count of what was written", || {
        (count(&mut c, "c") == Some(Value::Int32(DOCS))).then_some(())
    });
    drop(c);
    node.stop();

    // Each core's log is under its own directory, and the node's one log holds nothing.
    for core in 0..CORES {
        let log = dir.0.join(PER_CORE_DIR).join(core.to_string()).join(format::DIR);
        assert!(holds(&log), "core {core} has no log of its own at {}", log.display());
    }
    assert!(!holds(&dir.0.join(format::DIR)), "the node's one log holds files");

    let node = start(&dir, true);
    let mut c = Client::new(&node);
    // The ranges elect their leaders again after the start.
    until("a count after the restart", || count(&mut c, "c"));
    assert_eq!(count(&mut c, "c"), Some(Value::Int32(DOCS)), "the documents written before");
    let r = c.run(DB, Document::new().with("find", "c").with("limit", 5));
    assert!(ok(&r), "{r:?}");
    assert_eq!(batch(&r, "firstBatch").len(), 5);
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
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("insert", "c").with("documents", docs(0..10)));
    assert!(ok(&r), "{r:?}");
    drop(c);
    node.stop();
    assert!(holds(&dir.0.join(format::DIR)));
    let refused = try_start(&dir, true).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains("needs a new data directory"), "started, or failed with: {refused}");
    // As it was, it starts and has what it wrote.
    let node = start(&dir, false);
    let mut c = Client::new(&node);
    until("a count after the restart", || count(&mut c, "c"));
    assert_eq!(count(&mut c, "c"), Some(Value::Int32(10)));
    drop(c);
    node.stop();
}
