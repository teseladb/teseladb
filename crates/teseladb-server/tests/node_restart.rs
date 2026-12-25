//! A node stopped and started again in the same process over its data directory serves reads as
//! it serves writes (005 FR-012, 007): before, every read after the restart timed out with "the
//! range did not answer in time", also over an empty table.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;

use common::{DataDir, READY, config, until};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig, lock_dir};

fn start(dir: &DataDir, cores: u16) -> Node {
    let cfg =
        NodeConfig { data_dir: Some(dir.0.clone()), cores: Some(cores), ..config(Vec::new()) };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).expect("starts");
    assert!(node.wait_ready(READY));
    node
}

fn restart_and_read(cores: u16) {
    let dir = DataDir::new(&format!("restart-cores-{cores}"));
    let node = start(&dir, cores);
    let mut c = Client::of(&node);
    c.run("create table filled (a int primary key, b int)");
    c.run("insert into filled select i, i * 10 from generate_series(0, 19) i");
    c.run("create table empty (a int primary key)");
    drop(c);
    node.stop();

    let node = start(&dir, cores);
    let mut c = Client::of(&node);
    // The ranges elect their leaders again after the start.
    until("a read after the restart", || c.attempt("select a from filled").ok());
    assert_eq!(c.rows("select a from filled").len(), 20, "the rows written before the stop");
    assert!(c.rows("select a from empty").is_empty());
    assert_eq!(c.rows("select count(*), sum(b) from filled"), [["20", "1900"]]);
    assert_eq!(c.one("select count(*) from empty"), "0");
    // And writes go on.
    c.run("insert into filled values (20, 200)");
    assert_eq!(c.rows("select a from filled").len(), 21);
    drop(c);
    node.stop();
}

#[test]
fn a_restarted_node_of_one_core_serves_reads() {
    restart_and_read(1);
}

#[test]
fn a_restarted_node_of_two_cores_serves_reads() {
    restart_and_read(2);
}
