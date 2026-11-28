//! The steps of an index build are timed as stages (012 FR-015): the creation of the index in
//! the catalog with its barriers, the read of each chunk of documents, the write of its entries
//! and the change to ready.
#![cfg(target_os = "linux")]

mod common;

use std::time::{Duration, Instant};

use common::{Client, READY, docs, ok};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::Node;
use teseladb_stages::{Stage, count};

const STEPS: [Stage; 4] =
    [Stage::IndexBuildStart, Stage::IndexBuildScan, Stage::IndexBuildWrite, Stage::IndexBuildReady];

#[test]
fn an_index_build_times_each_of_its_steps() {
    let node = Node::start(common::config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "c").with("documents", docs(0..300));
    assert!(ok(&c.run("app", insert)));
    let before = STEPS.map(count);
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let create = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    let r = c.run("app", create);
    assert!(ok(&r), "{r:?}");
    for (stage, before) in STEPS.into_iter().zip(before) {
        assert!(count(stage) > before, "{} was not timed", stage.label());
    }
    // An index that is there already builds nothing.
    let after = STEPS.map(count);
    let again = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let create = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![again.into()]));
    assert!(ok(&c.run("app", create)));
    assert_eq!(STEPS.map(count), after);
    node.stop();
}

/// 013 FR-012: a change of the indexes passes the fence in the step of core 0 that applied it,
/// so the three changes of an index build do not wait for the core's ticks. With the fence's
/// step at each tick of 10 ms and its index computed a tick later, no build took less than
/// 30 ms; with the index counted in the tick that acknowledged it, each change still waited for
/// a tick, 15 ms a build. Most builds of a few take less than one tick.
#[test]
fn an_index_build_does_not_wait_for_the_ticks_of_core_0() {
    const FIELDS: [&str; 9] = ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9"];
    const ONE_TICK: Duration = Duration::from_millis(10);
    let node = Node::start(common::config(Vec::new()), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "c").with("documents", docs(0..50));
    assert!(ok(&c.run("app", insert)));
    let mut took: Vec<Duration> = Vec::new();
    for field in FIELDS {
        let index = Document::new().with("key", Document::new().with(field, 1)).with("name", field);
        let create = Document::new()
            .with("createIndexes", "c")
            .with("indexes", Value::Array(vec![index.into()]));
        let began = Instant::now();
        let r = c.run("app", create);
        took.push(began.elapsed());
        assert!(ok(&r), "{r:?}");
    }
    let mut sorted = took.clone();
    sorted.sort();
    let median = sorted[sorted.len() / 2];
    assert!(median < ONE_TICK, "the builds waited for ticks of core 0: {took:?}");
    node.stop();
}
