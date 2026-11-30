//! 025 FR-086 (`contracts/options-metrics.md`): the node's `/metrics` gives the steps of the SQL's operators as a
//! histogram for each shard that took them (`teseladb_sql_step_micros`), with cumulative buckets that end in `+Inf`
//! at its count, beside the statements that ended, the queue's wait and the cursors open. The measures of the
//! budget of a step (025 T088, SC-006) read these buckets.
#![cfg(target_os = "linux")]

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;

use common::{Client, READY, config, docs, ok};
use teseladb_bson::Document;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};

const DB: &str = "steps";
const STEP: &str = "teseladb_sql_step_micros";

/// The node's `/metrics` as text.
fn metrics(admin: &str) -> String {
    let (status, body) = request(admin, Method::Get, "/metrics", b"").expect("the metrics");
    assert_eq!(status, 200);
    String::from_utf8(body).expect("text")
}

/// The value at the end of a sample's line.
fn value(line: &str) -> f64 {
    line.rsplit(' ')
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no value in {line}"))
}

/// The value of label `key` in a sample's line.
fn label<'a>(line: &'a str, key: &str) -> &'a str {
    let start = line.find(&format!("{key}=\"")).unwrap_or_else(|| panic!("no {key} in {line}"))
        + key.len()
        + 2;
    let end = line[start..].find('"').expect("the label's end") + start;
    &line[start..end]
}

/// The buckets of the step histogram of each shard, in the order the node wrote them, as (bound, cumulative count).
fn step_buckets(text: &str) -> BTreeMap<String, Vec<(String, f64)>> {
    let mut out: BTreeMap<String, Vec<(String, f64)>> = BTreeMap::new();
    for line in text.lines().filter(|l| l.starts_with(&format!("{STEP}_bucket{{"))) {
        out.entry(label(line, "shard").to_owned())
            .or_default()
            .push((label(line, "le").to_owned(), value(line)));
    }
    out
}

/// The sample `name{shard="<shard>"}`.
fn of_shard(text: &str, name: &str, shard: &str) -> f64 {
    let prefix = format!("{name}{{shard=\"{shard}\"}} ");
    text.lines()
        .find(|l| l.starts_with(&prefix))
        .map(value)
        .unwrap_or_else(|| panic!("{prefix} in {text}"))
}

#[test]
fn the_steps_of_the_statements_show_as_a_histogram_of_each_shard_in_the_metrics() {
    let cfg = NodeConfig {
        cores: Some(2),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..config(Vec::new())
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(
        &c.run(DB, Document::new().with("insert", "events").with("documents", docs(0..2000)))
    ));
    let admin = node.admin_addr().expect("the admin port").to_string();
    let before = metrics(&admin);
    assert!(before.lines().any(|l| l == format!("# TYPE {STEP} histogram")), "{before}");
    let statements = [
        "SELECT count(*) AS n, sum(v) AS s FROM events",
        "SELECT _id % 7 AS g, count(*) AS n FROM events GROUP BY _id % 7",
        "SELECT _id FROM events ORDER BY v DESC LIMIT 5",
    ];
    for sql in statements {
        let r = c.run(DB, Document::new().with("sql", sql));
        assert!(ok(&r), "{sql}: {r:?}");
    }
    let text = metrics(&admin);
    let shards = step_buckets(&text);
    assert!(!shards.is_empty(), "no shard wrote its steps: {text}");
    let mut steps = 0.0;
    for (shard, buckets) in &shards {
        let bounds: Vec<&str> = buckets.iter().map(|(le, _)| le.as_str()).collect();
        assert_eq!(bounds.last(), Some(&"+Inf"), "shard {shard}: {bounds:?}");
        assert!(bounds.len() >= 2, "shard {shard} has finite bounds: {bounds:?}");
        assert!(
            buckets.windows(2).all(|w| w[0].1 <= w[1].1),
            "shard {shard} is cumulative: {buckets:?}"
        );
        let count = of_shard(&text, &format!("{STEP}_count"), shard);
        assert!(
            (buckets.last().expect("+Inf").1 - count).abs() < f64::EPSILON,
            "shard {shard}: +Inf is the count"
        );
        assert!(of_shard(&text, &format!("{STEP}_sum"), shard) >= 0.0);
        steps += count;
    }
    assert!(steps > 0.0, "the statements took steps: {text}");
    // The statements that ended, the queue's wait and the cursors open are in the same text.
    let ended = text
        .lines()
        .find(|l| l.starts_with("teseladb_sql_statements_total{port=\"wire\",result=\"ok\"} "))
        .map(value)
        .expect("the statements of the drivers' port");
    assert!(ended >= statements.len() as f64, "{ended}");
    assert!(text.lines().any(|l| l == "# TYPE teseladb_sql_queue_wait_micros histogram"), "{text}");
    assert!(
        text.lines().any(|l| l.starts_with("teseladb_sql_queue_wait_micros_bucket{le=\"+Inf\"} ")),
        "{text}"
    );
    assert!(text.lines().any(|l| l == "# TYPE teseladb_sql_cursors_open gauge"), "{text}");
    assert!(text.lines().any(|l| l.starts_with("teseladb_sql_cursors_open ")), "{text}");
    node.stop();
}
