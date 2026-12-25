//! Allocations of the hot path (012 FR-008, T011; 023 FR-030, T071): the operations of the
//! `reference` scenario (an `insert` of a row, committed on its own, and a `select` of that row by its
//! key) make a bounded number of allocations each, counted by the engine's
//! allocator (every shard's and the test's thread's, `EngineProbe::allocations`), and that number
//! does not grow with the operations run.
//! The work the node does on its own as time passes (ticks, heartbeats, renewing the bound on disk)
//! allocates too, at a rate that does not depend on the operations: it is measured with the node
//! idle and taken out, so the count does not grow with how slow the host is.

#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::time::{Duration, Instant};
use teseladb_io::engine::disk::DiskPlace;

use common::{READY, until};
use rel_client::Client;
use teseladb_io::engine::EngineProbe;
use teseladb_server::node::Node;

/// Most allocations an operation of `reference` may make, without the work the node does on its own.
const MAX_PER_OP: u64 = 600;

/// How long the node stays idle to measure the allocations of its own work.
const IDLE: Duration = Duration::from_secs(2);

/// Allocations per second of the node's own work, with no operation running.
fn idle_rate(e: &EngineProbe) -> f64 {
    let before = e.allocations();
    let start = Instant::now();
    std::thread::sleep(IDLE);
    (e.allocations() - before) as f64 / start.elapsed().as_secs_f64()
}

/// Runs `n` pairs of a write and a read of its row; the allocations per operation.
fn per_op(e: &EngineProbe, c: &mut Client, first: u64, n: u64, idle: f64) -> u64 {
    let before = e.allocations();
    let start = Instant::now();
    for id in first..first + n {
        c.run(&format!("insert into docs values ({id}, 'row {id}')"));
        assert_eq!(c.one(&format!("select t from docs where id = {id}")), format!("row {id}"));
    }
    let own_work = (idle * start.elapsed().as_secs_f64()) as u64;
    (e.allocations() - before).saturating_sub(own_work) / (2 * n)
}

#[test]
fn an_operation_of_the_reference_scenario_makes_a_bounded_number_of_allocations() {
    let node = Node::start(common::config(Vec::new()), DiskPlace::Memory, None).unwrap();
    until("the node to be ready", || node.wait_ready(READY).then_some(()));
    let e = node.engine_probe().expect("a running node has its engine");
    let mut c = Client::of(&node);
    c.run("create table docs (id int primary key, t text)");
    per_op(&e, &mut c, 0, 200, 0.0);
    let idle = idle_rate(&e);
    let short = per_op(&e, &mut c, 1_000, 200, idle);
    let long = per_op(&e, &mut c, 10_000, 1_000, idle);
    assert!(short > 0 && long > 0, "the allocator counts ({short}, {long})");
    assert!(long <= MAX_PER_OP, "{long} allocations per operation");
    assert!(long <= short + short / 4 + 10, "it grows with the operations: {short} then {long}");
}
