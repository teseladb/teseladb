//! A node whose device log writes on a thread of its own, off the shards (012 FR-041): what it
//! wrote is there after a stop and a start over the same data directory, with the writer on its
//! thread again and with the writer on shard 0, because the log's files are the same either way.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Client, READY, batch, config, docs, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_io::device_log::format;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig, lock_dir};

const DB: &str = "logs";
const CORES: u16 = 4;
const DOCS: i32 = 400;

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
        ..config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).expect("starts");
    assert!(node.wait_ready(READY));
    node
}

fn count(c: &mut Client, coll: &str) -> Option<Value> {
    let r = c.run(DB, Document::new().with("count", coll));
    ok(&r).then(|| r.get("n").cloned()).flatten()
}

/// The threads of this process named `name`.
fn threads_named(name: &str) -> usize {
    let Ok(tasks) = fs::read_dir("/proc/self/task") else { return 0 };
    tasks
        .filter_map(Result::ok)
        .filter(|t| fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == name))
        .count()
}

/// Inserts `DOCS` documents from `from` on, across the partitions of the node's cores.
fn insert(c: &mut Client, from: i32) {
    for at in (from..from + DOCS).step_by(100) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 100));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
}

#[test]
fn a_node_with_its_log_on_a_thread_keeps_what_it_wrote_whichever_writer_starts_next() {
    let dir = Dir::new("restart");
    let node = start(&dir, true);
    assert_eq!(threads_named("teseladb-log"), 1, "the log's writer has its thread");
    let mut c = Client::new(&node);
    // A collection over the partitions of the node's cores (D-186): every core writes.
    let r = c.run(DB, Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    insert(&mut c, 0);
    until("the count of what was written", || {
        (count(&mut c, "c") == Some(Value::Int32(DOCS))).then_some(())
    });
    drop(c);
    node.stop();
    assert_eq!(threads_named("teseladb-log"), 0, "the thread ends with the node");
    let log = dir.0.join(format::DIR);
    assert!(fs::read_dir(&log).is_ok_and(|mut files| files.next().is_some()), "the node's log");

    // The writer on shard 0 reads what the thread wrote, and writes more.
    let node = start(&dir, false);
    assert_eq!(threads_named("teseladb-log"), 0);
    let mut c = Client::new(&node);
    until("a count after the restart", || count(&mut c, "c"));
    assert_eq!(count(&mut c, "c"), Some(Value::Int32(DOCS)), "the documents written before");
    insert(&mut c, DOCS);
    until("the count of both writes", || {
        (count(&mut c, "c") == Some(Value::Int32(2 * DOCS))).then_some(())
    });
    drop(c);
    node.stop();

    // And the thread reads what both wrote.
    let node = start(&dir, true);
    let mut c = Client::new(&node);
    until("a count after the second restart", || count(&mut c, "c"));
    assert_eq!(count(&mut c, "c"), Some(Value::Int32(2 * DOCS)));
    let r = c.run(DB, Document::new().with("find", "c").with("limit", 5));
    assert!(ok(&r), "{r:?}");
    assert_eq!(batch(&r, "firstBatch").len(), 5);
    drop(c);
    node.stop();
}
