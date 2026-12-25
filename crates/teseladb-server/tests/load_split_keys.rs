//! Every key keeps answering through splits by load (007 FR-040, 002 FR-032): eight clients insert, change and read their
//! own rows in two tables, each with a secondary index, while the load splits their range and moves its new halves to other
//! cores; afterwards each row they wrote reads back at once with its last confirmed value. The sustained load of 002 found
//! keys that no read or write could reach any more after such a split (11-11-2026). The cut does not go through the writes
//! of a row and of its index entry (007 FR-006).
#![cfg(target_os = "linux")]

mod common;
#[path = "common/ranges.rs"]
mod ranges;
#[path = "common/rel_client.rs"]
mod rel_client;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{READY, local, until};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};

const WRITERS: usize = 8;
const LOAD: Duration = Duration::from_secs(20);
/// What an operation of the load may take: far below the requests' deadline of 30 s.
const SLOW: Duration = Duration::from_secs(5);
/// Operations per second of a range that split it (the default is 2500).
const SPLIT_OPS: &str = r#"{"opsPerSecond": 200}"#;

fn config() -> NodeConfig {
    NodeConfig { cores: Some(4), admin_listen: Some(local()), ..common::config(Vec::new()) }
}

/// The table of writer `w`: half the writers write to each.
fn table(w: usize) -> &'static str {
    if w.is_multiple_of(2) { "c" } else { "d" }
}

fn find(w: usize, n: usize) -> String {
    format!("select v from {} where id = 'w{w}-{n:06}'", table(w))
}

/// One writer: inserts a row, changes it and reads it back until `stop`; how many it wrote, and the statements that failed
/// or took longer than `SLOW`.
fn writer(
    node: &Node,
    w: usize,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<(usize, Vec<String>)> {
    let mut c = Client::of(node);
    thread::spawn(move || {
        let (mut written, mut bad) = (0, Vec::new());
        while !stop.load(Ordering::Acquire) {
            let (t, id) = (table(w), format!("w{w}-{written:06}"));
            let insert = format!("insert into {t} values ('{id}', {w}, {written}, 0)");
            let update = format!("update {t} set v = v + 1 where id = '{id}'");
            for text in [insert, update, find(w, written)] {
                let started = Instant::now();
                let r = c.attempt(&text);
                if r.is_err() || started.elapsed() > SLOW {
                    bad.push(format!("{text} in {:?}: {r:?}", started.elapsed()));
                }
            }
            written += 1;
        }
        (written, bad)
    })
}

#[test]
fn every_key_answers_after_splits_by_load() {
    let node = Node::start(config(), DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let at = node.admin_addr().unwrap().to_string();
    let mut c = Client::of(&node);
    until("the split parameter", || {
        let r = ranges::admin(&at, &["config", "set", "teselaLoadSplitOpsPerSecond", SPLIT_OPS]);
        (r.0 == 0).then_some(())
    });
    for t in ["c", "d"] {
        c.run(&format!("create table {t} (id text primary key, c int, n int, v int)"));
        // A secondary index: each write also writes its entry.
        c.run(&format!("create index {t}_c_n on {t} (c, n)"));
    }
    let before = node.ranges().len();
    let stop = Arc::new(AtomicBool::new(false));
    let writers: Vec<_> = (0..WRITERS).map(|w| writer(&node, w, stop.clone())).collect();
    thread::sleep(LOAD);
    stop.store(true, Ordering::Release);
    let (mut bad, mut written) = (Vec::new(), Vec::new());
    for h in writers {
        let (count, b) = h.join().unwrap();
        bad.extend(b);
        written.push(count);
    }
    let after = node.ranges().len();
    assert!(after > before, "the load split no range: {after} ranges");
    for (w, count) in written.iter().enumerate() {
        for n in 0..*count {
            let r = c.attempt(&find(w, n));
            if r != Ok(vec![vec!["1".into()]]) {
                bad.push(format!("{} after the load: {r:?}", find(w, n)));
            }
        }
        // By its index too.
        let by_index = format!("select count(*) from {} where c = {w} and n >= 0", table(w));
        assert_eq!(c.one(&by_index), count.to_string(), "{by_index}");
    }
    assert!(
        bad.is_empty(),
        "{} statements failed or stalled, the first: {:?}",
        bad.len(),
        bad.first()
    );
    drop(c);
    node.stop();
}
