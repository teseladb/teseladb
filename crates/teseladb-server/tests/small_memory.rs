//! A node whose shard has little memory keeps serving when what it is asked does not fit in it
//! (023 FR-030). A shard's memory is one fixed pool: a request the pool could not serve failed,
//! and the failed allocation ended the process, however much memory the machine had. The pool
//! of a small node filled, or was left without a run of free pages as long as one buffer, within
//! seconds of a light load. The node's engine now takes from the system's allocator what the
//! pool cannot serve, and counts it.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;

use common::{READY, config, local, until};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};

/// The memory of the node's only shard.
const MEMORY: u64 = 64 << 20;
/// Rows of each insert, and their text: about 200 KiB a batch.
const BATCH: usize = 100;
const TEXT: usize = 2_000;
/// Batches: about 80 MiB of rows, more than the shard's memory, kept by a disk in memory.
const BATCHES: usize = 400;

fn sample(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
}

#[test]
fn a_node_takes_from_the_system_what_its_shard_s_memory_cannot_serve() {
    let cfg = NodeConfig {
        cores: Some(1),
        memory_limit: Some(MEMORY),
        admin_listen: Some(local()),
        ..config(Vec::new())
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::of(&node);
    // Kept as they come: compressed, they would fit.
    c.run("create table c (id int primary key, t text)");
    c.run("alter table c alter column t set storage plain");
    let text = "x".repeat(TEXT);
    for b in 0..BATCHES {
        let rows: Vec<String> =
            (0..BATCH).map(|i| format!("({}, '{text}')", b * BATCH + i)).collect();
        c.run(&format!("insert into c values {}", rows.join(", ")));
    }
    // Every row is there, and a read of the whole table goes through the same memory.
    let all = c.rows("select count(*), sum(length(t)) from c");
    let count = BATCHES * BATCH;
    assert_eq!(all, [[count.to_string(), (count * TEXT).to_string()]]);
    // The shard's memory could not hold all of it: the system's allocator served the rest.
    let at = node.admin_addr().unwrap().to_string();
    let served = until("the allocations served by the system", || {
        let (status, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
        let text = String::from_utf8(body).unwrap();
        let limit = sample(&text, "teseladb_memory_limit_bytes")?;
        assert_eq!(limit, MEMORY as f64, "the shard's memory");
        (status == 200)
            .then(|| sample(&text, "teseladb_engine_memory_system_allocations{shard=\"0\"}"))
            .flatten()
    });
    assert!(served > 0.0, "the shard's own memory served everything");
    drop(c);
    node.stop();
}
