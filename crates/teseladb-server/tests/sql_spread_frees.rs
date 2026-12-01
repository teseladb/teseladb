//! 025 FR-036, SC-015, T116: a batch is freed on the shard that reserved it, also when SQL statements send batches
//! between the cores of a node (leaf fragments on the cores of their ranges, keyed stages on the cores of the cut,
//! the gather at the coordinator): the engine's counter of frees of memory no shard owns does not grow past what the
//! test's own reads of the counters cost.
#![cfg(target_os = "linux")]

mod common;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use common::{Client, READY, batch, config, docs, ok};
use teseladb_bson::Document;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "frees";

/// How long the node's ranges stay where they are, with no cut and no move between cores, before the count starts.
const QUIET: Duration = Duration::from_secs(2);

/// Windows of two reads of `/metrics` with no command between them, which measure what one read costs.
const IDLE_WINDOWS: usize = 3;

/// Per shard, from one read of the node's `/metrics`: `teseladb_engine_memory_foreign_frees` (frees of memory no shard
/// owns) and `teseladb_engine_memory_system_allocations` (allocations a shard's pool could not serve, from libc).
type Snapshot = (Vec<(String, f64)>, Vec<(String, f64)>);

fn snapshot(admin: &str) -> Snapshot {
    let (status, body) = request(admin, Method::Get, "/metrics", b"").expect("the metrics");
    assert_eq!(status, 200);
    let text = String::from_utf8(body).expect("text");
    (
        shard_series(&text, "teseladb_engine_memory_foreign_frees"),
        shard_series(&text, "teseladb_engine_memory_system_allocations"),
    )
}

/// The series `metric` of each shard in the text `text` of `/metrics`, as (labels, count).
fn shard_series(text: &str, metric: &str) -> Vec<(String, f64)> {
    let series: Vec<(String, f64)> = text
        .lines()
        .filter_map(|line| line.strip_prefix(metric))
        .filter(|rest| rest.starts_with('{'))
        .filter_map(|rest| {
            let (labels, count) = rest.rsplit_once(' ')?;
            Some((labels.to_owned(), count.parse().ok()?))
        })
        .collect();
    assert!(!series.is_empty(), "no shard counts {metric}: {text}");
    series
}

/// The sum of `series`.
fn sum(series: &[(String, f64)]) -> f64 {
    series.iter().map(|(_, count)| count).sum()
}

/// What the node did to its ranges since it started: steps of core changes begun and ended, steps of splits.
fn range_work() -> ((u64, u64), u64) {
    (teseladb_server::relocations::range_moves(), teseladb_server::ranges::split_steps())
}

/// Waits until no range of the node is being cut or moved between its cores: every core change that began ended, and
/// nothing changed for [`QUIET`]. The node cuts a collection's ranges by partition and moves them over its cores a
/// moment after its load; their exports and imports are the node's own work, not the statements'.
fn wait_quiet() {
    let deadline = Instant::now() + READY;
    let mut seen = range_work();
    let mut since = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = range_work();
        let ((begun, ended), _) = now;
        if now != seen || begun != ended {
            seen = now;
            since = Instant::now();
        } else if since.elapsed() >= QUIET {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the node's ranges never stayed still for {QUIET:?}: moves (begun, ended) and split steps {now:?}"
        );
    }
}

#[test]
fn statements_spread_over_the_cores_of_a_node_free_no_memory_another_shard_owns() {
    let cfg = NodeConfig {
        cores: Some(4),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..config(Vec::new())
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    assert!(ok(&c.run(DB, Document::new().with("create", "events"))));
    for from in (0..4000).step_by(500) {
        let insert =
            Document::new().with("insert", "events").with("documents", docs(from..from + 500));
        assert!(ok(&c.run(DB, insert)));
    }
    // The collection's ranges are cut by partition and moved over the cores a moment after the load, not as it is
    // created: until then a statement reads one range on one core. A keyed stage opens once two cores hold them.
    common::until("the collection's ranges spread over the cores", || {
        let keyed = teseladb_server::sql_dist::keyed_stages();
        let sql = "SELECT _id % 97 AS g, count(*) AS n FROM events GROUP BY _id % 97";
        let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
        assert!(ok(&r), "{sql}: {r:?}");
        (teseladb_server::sql_dist::keyed_stages() > keyed).then_some(())
    });
    let admin = node.admin_addr().expect("the admin port").to_string();
    let statements = [
        "SELECT count(*) AS n, sum(v) AS s FROM events",
        "SELECT _id % 97 AS g, count(*) AS n FROM events GROUP BY _id % 97",
        "SELECT count(*) AS n FROM events AS a JOIN events AS b ON a._id = b._id",
        "SELECT _id FROM events WHERE v > 100 ORDER BY v DESC LIMIT 10",
    ];
    // A first round warms the node's pools; the count is taken around the next ones, once the ranges stay still.
    for sql in statements {
        let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
        assert!(ok(&r), "{sql}: {r:?}");
    }
    wait_quiet();
    let (fragments, _) = teseladb_server::sql_host::fragments_run();
    let work_before = range_work();
    // A read of `/metrics` frees memory no shard owns by itself, whatever ran before it: the test's thread hands the
    // request to shard 0 (`admin_http::request` waits on the process's engine through `shard_client::block_on`), and
    // the closure, its strings and the engine's work item, made with libc on this thread, are freed there; the port's
    // handler measures the machine off the shard (`wait::off_shard`), whose answer comes back from an offload thread
    // the same way. At e43dabc45 one window of 20 statements counted 5 such frees, at bf3c84e0e each window of 5
    // statements counted 5: the cost of the read between two windows, not of the statements. Windows with no command
    // between two reads measure it first.
    let mut seen = snapshot(&admin);
    let mut idle = Vec::new();
    for _ in 0..IDLE_WINDOWS {
        let now = snapshot(&admin);
        idle.push(delta(&seen.0, &now.0));
        seen = now;
    }
    let read_cost = idle.iter().map(|freed| sum(freed)).fold(f64::INFINITY, f64::min);
    // Each statement in its own window of five runs, so a free tells which statement made it; with the shards'
    // allocations the engine's pool could not serve beside it (taken from libc on the shard itself, freed there: a
    // foreign free without any thread off the shards). One read of `/metrics` closes each window, as in the idle ones.
    let mut windows = Vec::new();
    for sql in statements {
        for _ in 0..5 {
            let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
            assert!(ok(&r), "{sql}: {r:?}");
            assert!(!batch(&r, "firstBatch").is_empty(), "{sql}");
        }
        let now = snapshot(&admin);
        windows.push((sql, delta(&seen.0, &now.0), delta(&seen.1, &now.1)));
        seen = now;
    }
    let work_after = range_work();
    let (ran, cores) = teseladb_server::sql_host::fragments_run();
    assert!(ran > fragments, "no fragment ran");
    assert!(cores.count_ones() >= 2, "the fragments ran on the cores {cores:#b} only");
    // What the statements freed of no shard's memory: each window's frees past the cost of its read.
    let total: f64 = windows.iter().map(|(_, freed, _)| (sum(freed) - read_cost).max(0.0)).sum();
    // On a failure: what a read cost in each idle window, for each statement what each shard freed of no shard's
    // memory and what each shard took from libc meanwhile; and whether ranges were cut or moved (frees during a move
    // are the move's).
    assert!(
        total.abs() < f64::EPSILON,
        "{total} frees of memory no shard owns while SQL ran, past the {read_cost} of each read of `/metrics` \
         (idle windows, frees by shard: {idle:#?}); by statement (frees by shard, libc allocations by shard): \
         {windows:#?}; range work (moves begun and ended, split steps) before {work_before:?} and after {work_after:?}"
    );
    node.stop();
}

/// The per-shard change from `before` to `after`, the shards that changed only.
fn delta(before: &[(String, f64)], after: &[(String, f64)]) -> Vec<(String, f64)> {
    after
        .iter()
        .filter_map(|(labels, count)| {
            let was = before.iter().find(|(l, _)| l == labels).map_or(0.0, |(_, c)| *c);
            (count - was > f64::EPSILON).then(|| (labels.clone(), count - was))
        })
        .collect()
}
