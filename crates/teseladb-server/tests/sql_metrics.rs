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
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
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

/// The sample `name` (with its labels, if any) of `text`.
fn sample(text: &str, name: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
        .unwrap_or_else(|| panic!("{name} in {text}"))
}

/// Documents of about 8 KiB each, so that what a statement gives passes the least credit many times over.
fn wide(range: std::ops::Range<i32>) -> teseladb_bson::Value {
    let pad = "x".repeat(8 << 10);
    teseladb_bson::Value::Array(
        range
            .map(|i| {
                teseladb_bson::Value::Document(
                    Document::new().with("_id", i).with("v", i).with("pad", pad.as_str()),
                )
            })
            .collect(),
    )
}

/// 025 FR-047, FR-086: a statement whose leaf fragments run on the cores of a node and send more rows than the least
/// credit moves, in `/metrics`, the bytes of the exchange between cores, the waits of its senders for credit and the
/// leaf fragments that ended well; the series of the exchange between nodes is there beside them.
#[test]
fn the_exchange_between_cores_its_credit_waits_and_the_fragments_ended_show_in_the_metrics() {
    use teseladb_server::sql::metrics::{FragmentResult, credit_waits, fragments_ended};
    let cfg = NodeConfig {
        cores: Some(4),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..config(Vec::new())
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    for from in (0..4000).step_by(250) {
        let insert =
            Document::new().with("insert", "wide").with("documents", wide(from..from + 250));
        assert!(ok(&c.run(DB, insert)));
    }
    // The least credit the parameter takes: 1 MiB, while the statement gives about 32 MiB.
    let least = teseladb_wire::commands::server_params::SQL_EXCHANGE_CREDIT_LEAST;
    let set = Document::new().with("setParameter", 1_i32).with("sqlExchangeCreditBytes", least);
    assert!(ok(&c.run("admin", set)));
    let admin = node.admin_addr().expect("the admin port").to_string();
    let before = metrics(&admin);
    let (fragments, waits) = (fragments_ended(FragmentResult::Ok), credit_waits());
    let r =
        c.run(DB, Document::new().with("sql", "SELECT _id, pad FROM wide").with("batchSize", 100));
    assert!(ok(&r), "{r:?}");
    let Some(teseladb_bson::Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let mut id = cursor.get("id").cloned().expect("a cursor id");
    let mut rows = common::batch(&r, "firstBatch").len();
    while id != teseladb_bson::Value::Int64(0) {
        let more = Document::new()
            .with("getMore", id.clone())
            .with("collection", "$cmd.sql")
            .with("batchSize", 100);
        let r = c.run(DB, more);
        assert!(ok(&r), "{r:?}");
        rows += common::batch(&r, "nextBatch").len();
        let Some(teseladb_bson::Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
        id = cursor.get("id").cloned().expect("a cursor id");
    }
    assert_eq!(rows, 4000);
    assert!(fragments_ended(FragmentResult::Ok) > fragments, "no leaf fragment ended well");
    assert!(
        credit_waits() > waits,
        "no sender waited for credit with 1 MiB of it and 32 MiB to send"
    );
    let after = metrics(&admin);
    for name in [
        "teseladb_sql_exchange_bytes_total{scope=\"core\"}",
        "teseladb_sql_exchange_credit_waits_total",
        "teseladb_sql_fragments_total{result=\"ok\"}",
    ] {
        assert!(sample(&after, name) > sample(&before, name), "{name} did not grow: {after}");
    }
    for name in [
        "teseladb_sql_exchange_bytes_total{scope=\"node\"}",
        "teseladb_sql_fragments_total{result=\"cancelled\"}",
        "teseladb_sql_fragments_total{result=\"error\"}",
        "teseladb_sql_fragment_retries_total",
    ] {
        assert!(sample(&after, name) >= 0.0, "{name} in {after}");
    }
    node.stop();
}

/// `serverStatus.sql.<field>` of the node `c` talks to.
fn sql_status(c: &mut Client, field: &str) -> i64 {
    let r = c.run("admin", Document::new().with("serverStatus", 1_i32));
    let Some(teseladb_bson::Value::Document(sql)) = r.get("sql") else { panic!("no sql in {r:?}") };
    match sql.get(field) {
        Some(teseladb_bson::Value::Int64(n)) => *n,
        Some(teseladb_bson::Value::Int32(n)) => i64::from(*n),
        other => panic!("sql.{field} is {other:?}"),
    }
}

/// 025 FR-086 (`contracts/options-metrics.md`): a value that does not fit the type its schema gives its column counts
/// once in `teseladb_sql_schema_mismatches_total{db,collection}` of its table and in `serverStatus.sql`, on a node of
/// one core (the command's scan) and on one of four (the leaf fragments of its cores); the kinds of
/// `teseladb_sql_blocks_total` are there beside them, and `serverStatus.sql` gives its memory and spill files.
#[test]
fn the_values_that_do_not_fit_their_column_count_under_their_table_in_the_metrics() {
    for cores in [1, 4] {
        let cfg = NodeConfig {
            cores: Some(cores),
            admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            ..config(Vec::new())
        };
        let node = Node::start(cfg, DiskPlace::Memory, None).expect("a node");
        assert!(node.wait_ready(READY));
        assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
        let mut c = Client::new(&node);
        // One document in ten holds a string where the schema says a 32-bit integer.
        let documents = teseladb_bson::Value::Array(
            (0..2_000)
                .map(|i| {
                    let doc = Document::new().with("_id", i);
                    teseladb_bson::Value::Document(match i % 10 {
                        0 => doc.with("v", "not a number"),
                        _ => doc.with("v", i),
                    })
                })
                .collect(),
        );
        assert!(ok(&c.run(DB, Document::new().with("insert", "odd").with("documents", documents))));
        let schema = Document::new().with("version", 1_i32).with(
            "jsonSchema",
            Document::new().with("bsonType", "object").with(
                "properties",
                Document::new().with("v", Document::new().with("bsonType", "int")),
            ),
        );
        let r = c.run(DB, Document::new().with("sqlSetSchema", "odd").with("schema", schema));
        assert!(ok(&r), "{r:?}");
        let admin = node.admin_addr().expect("the admin port").to_string();
        let series =
            format!("teseladb_sql_schema_mismatches_total{{db=\"{DB}\",collection=\"odd\"}}");
        let before = metrics(&admin);
        let had = before
            .lines()
            .find_map(|l| l.strip_prefix(&series)?.strip_prefix(' ')?.parse::<f64>().ok());
        let status_before = sql_status(&mut c, "schemaMismatches");
        let r = c.run(DB, Document::new().with("sql", "SELECT count(v) AS n FROM odd"));
        assert!(ok(&r), "{r:?}");
        let first = common::batch(&r, "firstBatch");
        let Some(teseladb_bson::Value::Document(row)) = first.first() else { panic!("{r:?}") };
        let n = match row.get("n") {
            Some(teseladb_bson::Value::Int64(n)) => *n,
            Some(teseladb_bson::Value::Int32(n)) => i64::from(*n),
            other => panic!("n is {other:?}"),
        };
        assert_eq!(n, 1_800, "{cores} cores: a value that does not fit reads as NULL");
        let after = metrics(&admin);
        let grew = sample(&after, &series) - had.unwrap_or(0.0);
        assert!(grew >= 200.0, "{cores} cores: {grew} values counted of 200: {after}");
        assert!(sql_status(&mut c, "schemaMismatches") - status_before >= 200, "{cores} cores");
        for kind in ["columns", "rows", "pruned", "core_pruned"] {
            let line = format!("teseladb_sql_blocks_total{{kind=\"{kind}\"}}");
            assert!(sample(&after, &line) >= 0.0, "{line} in {after}");
        }
        assert!(sql_status(&mut c, "memoryBytes") >= 0);
        assert!(sql_status(&mut c, "spillFiles") >= 0);
        node.stop();
    }
}

/// 025 FR-034, FR-086: with a step budget of one microsecond and a memory limit of 4 KiB, a sort of 2,000 documents
/// takes steps over its budget and spills; `/metrics` names them by shard and operator and by operator, beside the
/// gauges of the statements running and queued, of the spill files and of the shards' memory.
#[test]
fn the_steps_over_budget_and_what_a_statement_spills_show_in_the_metrics_by_operator() {
    let cfg = NodeConfig {
        cores: Some(1),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        ..config(Vec::new())
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "heavy").with("documents", docs(0..2000));
    assert!(ok(&c.run(DB, insert)));
    for (name, value) in [("sqlStepBudgetMicros", 1_i64), ("sqlStatementMemoryLimitBytes", 4 << 10)]
    {
        assert!(
            ok(&c.run("admin", Document::new().with("setParameter", 1_i32).with(name, value))),
            "{name}"
        );
    }
    let admin = node.admin_addr().expect("the admin port").to_string();
    let over = |text: &str| -> f64 {
        text.lines()
            .filter(|l| l.starts_with("teseladb_sql_steps_over_budget_total{shard=\""))
            .map(value)
            .sum()
    };
    let spilled = |text: &str| -> f64 {
        text.lines()
            .filter(|l| l.starts_with("teseladb_sql_spill_bytes_total{operator=\""))
            .map(value)
            .sum()
    };
    let before = metrics(&admin);
    let r = c.run(
        DB,
        Document::new()
            .with("sql", "SELECT _id, v FROM heavy ORDER BY v DESC")
            .with("batchSize", 2000),
    );
    assert!(ok(&r), "{r:?}");
    assert_eq!(common::batch(&r, "firstBatch").len(), 2000);
    let after = metrics(&admin);
    assert!(over(&after) > over(&before), "no step passed a budget of 1 µs: {after}");
    let line = after
        .lines()
        .find(|l| l.starts_with("teseladb_sql_steps_over_budget_total{shard=\""))
        .expect("a step over its budget");
    assert!(!label(line, "shard").is_empty() && !label(line, "operator").is_empty(), "{line}");
    assert!(spilled(&after) > spilled(&before), "the sort over 4 KiB did not spill: {after}");
    // The process's other tests may run statements now: the gauges are read for their form, not their rest.
    for gauge in [
        "teseladb_sql_statements_running",
        "teseladb_sql_statements_queued",
        "teseladb_sql_spill_files",
    ] {
        assert!(after.lines().any(|l| l == format!("# TYPE {gauge} gauge")), "{gauge} in {after}");
        assert!(sample(&after, gauge) >= 0.0, "{gauge} in {after}");
    }
    assert!(after.lines().any(|l| l == "# TYPE teseladb_sql_memory_bytes gauge"), "{after}");
    node.stop();
}
