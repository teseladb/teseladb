//! 025 FR-036, SC-015, T116: a batch is freed on the shard that reserved it, also when SQL statements send batches
//! between the cores of a node (leaf fragments on the cores of their ranges, keyed stages on the cores of the cut,
//! the gather at the coordinator): the engine's counter of frees of memory no shard owns does not grow.
#![cfg(target_os = "linux")]

mod common;

use std::net::SocketAddr;

use common::{Client, READY, batch, config, docs, ok};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "frees";

/// The sum over the shards of `teseladb_engine_memory_foreign_frees` in the node's `/metrics`.
fn foreign_frees(admin: &str) -> f64 {
    let (status, body) = request(admin, Method::Get, "/metrics", b"").expect("the metrics");
    assert_eq!(status, 200);
    let text = String::from_utf8(body).expect("text");
    let series: Vec<f64> = text
        .lines()
        .filter(|line| line.starts_with("teseladb_engine_memory_foreign_frees{"))
        .filter_map(|line| line.rsplit(' ').next()?.parse().ok())
        .collect();
    assert!(!series.is_empty(), "no shard counts its foreign frees: {text}");
    series.iter().sum()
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
    // A first round warms the node's pools; the count is taken around the next ones.
    for sql in statements {
        let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
        assert!(ok(&r), "{sql}: {r:?}");
    }
    // The same commands in MQL, with the same answers' sizes, as the baseline: the counter is the node's, so it also
    // counts what the node frees of no shard's memory whatever the command (a client's command and its answer, the
    // node's own work meanwhile: its ticks, the ranges it still cuts and moves over its cores after the load). Only
    // what SQL adds on top of that is the statements'.
    let finds = [
        Document::new().with("count", "events"),
        Document::new().with("find", "events").with("batchSize", 100_000),
        Document::new()
            .with("find", "events")
            .with("filter", Value::Document(field("v", Value::Document(field("$lt", 970)))))
            .with("batchSize", 100_000),
        Document::new()
            .with("find", "events")
            .with("filter", Value::Document(field("v", Value::Document(field("$gt", 100)))))
            .with("sort", Value::Document(field("v", -1)))
            .with("limit", 10),
    ];
    for find in &finds {
        assert!(ok(&c.run(DB, find.clone())), "{find:?}");
    }
    let before = foreign_frees(&admin);
    for _ in 0..ROUNDS {
        for find in &finds {
            assert!(ok(&c.run(DB, find.clone())), "{find:?}");
        }
    }
    let baseline = foreign_frees(&admin) - before;
    let (fragments, _) = teseladb_server::sql_host::fragments_run();
    let before = foreign_frees(&admin);
    for _ in 0..ROUNDS {
        for sql in statements {
            let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
            assert!(ok(&r), "{sql}: {r:?}");
            assert!(!batch(&r, "firstBatch").is_empty(), "{sql}");
        }
    }
    let with_sql = foreign_frees(&admin) - before;
    let (ran, cores) = teseladb_server::sql_host::fragments_run();
    assert!(ran > fragments, "no fragment ran");
    assert!(cores.count_ones() >= 2, "the fragments ran on the cores {cores:#b} only");
    assert!(
        with_sql <= baseline,
        "{with_sql} frees of memory no shard owns while SQL ran, against {baseline} for the same commands in MQL"
    );
    node.stop();
}

/// The rounds of the four statements, and of the four MQL commands of the baseline.
const ROUNDS: usize = 5;

/// A document of one field.
fn field(name: &str, value: impl Into<Value>) -> Document {
    Document::new().with(name, value)
}
