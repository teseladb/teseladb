//! The state of the machine in `/metrics` (007 FR-038), which TeselaDB Cloud watches on a
//! dedicated cluster (021 FR-048): the disk of the data directory, the process's resident memory,
//! the statements of each database and how long they took (039 FR-006), and how long each stage of
//! an operation took (012 FR-015); and the engine's memory and metrics (023 FR-030,
//! `contracts/metrics.md`).
#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;

use teseladb_io::engine::disk::DiskPlace;

use common::{READY, config, local, until};
use rel_client::Client;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::pki::FIRST_ROLE;

/// The values of the samples of the family `name` whose labels have `label`.
fn labelled(text: &str, name: &str, label: &str) -> Vec<f64> {
    text.lines()
        .filter(|l| {
            l.strip_prefix(name).is_some_and(|rest| rest.starts_with('{')) && l.contains(label)
        })
        .filter_map(|l| l.rsplit(' ').next()?.parse().ok())
        .collect()
}

/// The value of the sample `name` (without labels) in `text`.
fn sample(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
}

#[test]
fn the_node_gives_its_disk_its_memory_and_how_long_statements_take() {
    let dir = std::env::temp_dir().join(format!("teseladb-node-metrics-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = NodeConfig {
        admin_listen: Some(local()),
        data_dir: Some(dir.clone()),
        ..config(Vec::new())
    };
    let n = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(n.wait_ready(READY));
    let mut c = Client::of(&n);
    c.run("create table c (id int primary key)");
    c.run("insert into c select generate_series(1, 5)");
    for _ in 0..4 {
        assert_eq!(c.rows("select id from c").len(), 5);
    }
    c.run("update c set id = 6 where id = 5");
    c.run("delete from c where id = 6");
    const STATEMENTS: &str = "teseladb_sql_statements_total";
    const TIMES: &str = "teseladb_sql_statement_seconds";
    // The database of the sessions of the tests has the name of the initial role.
    let database = format!("database=\"{FIRST_ROLE}\"");
    let of = |text: &str, command: &str| -> f64 {
        labelled(text, STATEMENTS, &format!("{{{database},command=\"{command}\"}}")).iter().sum()
    };
    let at = n.admin_addr().unwrap().to_string();
    let text = until("the statements counted", || {
        let (status, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
        let text = String::from_utf8(body).unwrap();
        (status == 200 && of(&text, "SELECT") >= 4.0 && of(&text, "DELETE") >= 1.0).then_some(text)
    });
    let used = sample(&text, "teseladb_disk_used_bytes").expect("disk used");
    let total = sample(&text, "teseladb_disk_total_bytes").expect("disk total");
    assert!(total > 0.0 && used <= total, "{used} of {total}");
    assert!(sample(&text, "teseladb_process_resident_memory_bytes").expect("memory") > 0.0);
    // Each statement by its command, and the time of them all in every bucket that reaches it.
    assert!(text.contains(&format!("# TYPE {STATEMENTS} counter")), "{text}");
    assert!(text.contains(&format!("# TYPE {TIMES} histogram")), "{text}");
    for command in ["CREATE TABLE", "INSERT", "UPDATE", "DELETE"] {
        assert!((of(&text, command) - 1.0).abs() < f64::EPSILON, "{command} in {text}");
    }
    let one = |name: &str, label: &str| -> f64 {
        let found = labelled(&text, &format!("{TIMES}_{name}"), label);
        assert_eq!(found.len(), 1, "{name} of {label} in {text}");
        found[0]
    };
    let count = one("count", &database);
    assert!(
        (labelled(&text, STATEMENTS, &database).iter().sum::<f64>() - count).abs() < f64::EPSILON
    );
    assert!(one("sum", &database) > 0.0, "{text}");
    let mut before = 0.0;
    for le in ["0.0001", "0.001", "0.01", "0.1", "1", "10", "60", "+Inf"] {
        let reached = one("bucket", &format!("{database},le=\"{le}\""));
        assert!(reached >= before && reached <= count, "{le} in {text}");
        before = reached;
    }
    assert!((before - count).abs() < f64::EPSILON, "every statement falls in +Inf");
    // Each stage of an operation (012 FR-015): the insert above went through its range.
    assert!(text.contains("# TYPE teseladb_stage_seconds histogram"), "{text}");
    for stage in [
        "write_latch_wait",
        "write_range",
        "core_step",
        "core_data_done",
        "core_lsm_work",
        "txn_statement",
        "txn_total",
        "view_wait",
    ] {
        let count = format!("teseladb_stage_seconds_count{{stage=\"{stage}\"}}");
        assert!(text.contains(&count), "{count} in {text}");
    }
    // The blocks scans passed over by their zones (004 FR-039).
    let skipped = "teseladb_lsm_scan_skipped_blocks_total";
    assert!(sample(&text, skipped).is_some(), "{skipped} in {text}");
    // The memory by component (012 FR-016).
    let frozen = "teseladb_memory_frozen_memtables_bytes";
    assert!(sample(&text, frozen).is_some(), "{frozen} in {text}");
    // The Raft log of a core that wrote: a segment on disk, and its entries in memory.
    let of_cores = |name: &str| -> f64 {
        text.lines()
            .filter(|l| l.starts_with(&format!("{name}{{core=")))
            .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
            .sum()
    };
    assert!(of_cores("teseladb_raft_log_disk_bytes") > 0.0, "{text}");
    assert!(of_cores("teseladb_raft_log_memory_bytes") > 0.0, "{text}");
    assert!(text.contains("teseladb_lsm_write_amplification{core="), "{text}");
    assert!(text.contains("teseladb_lsm_history_bytes{core="), "{text}");
    // What the engine's allocator holds for the shards, and the engine's own metrics with the
    // label of each shard (023 FR-030, contracts/metrics.md).
    assert!(sample(&text, "teseladb_memory_allocated_bytes").expect("allocated") > 0.0);
    for family in [
        "teseladb_engine_reactor_utilization gauge",
        "teseladb_engine_reactor_tasks_processed counter",
        "teseladb_engine_memory_malloc_operations counter",
        "teseladb_engine_memory_foreign_frees counter",
        "teseladb_engine_memory_system_allocations counter",
    ] {
        let help = format!("# TYPE {family}");
        assert_eq!(text.matches(&help).count(), 1, "{help} once in {text}");
    }
    for series in [
        "teseladb_engine_reactor_utilization{shard=\"0\"",
        "teseladb_engine_memory_malloc_operations{shard=\"0\"",
        "teseladb_engine_memory_foreign_frees{shard=\"0\"} ",
        "teseladb_engine_memory_system_allocations{shard=\"0\"} ",
    ] {
        assert!(text.contains(series), "{series} in {text}");
    }
    assert!(!text.contains("teseladb_engine_http_"), "only the groups of the contract: {text}");
    // The embeddings' metrics (026 T110, contracts/options-metrics.md), named before anything
    // embeds: the process's series and one per level.
    for family in [
        "teseladb_embed_tokens_total counter",
        "teseladb_embed_text_seconds histogram",
        "teseladb_embed_model_bytes gauge",
    ] {
        let help = format!("# TYPE {family}");
        assert_eq!(text.matches(&help).count(), 1, "{help} once in {text}");
    }
    assert!(sample(&text, "teseladb_embed_model_bytes").is_some(), "{text}");
    assert!(text.contains("teseladb_embed_text_seconds_count{level=\"1\"} "), "{text}");
    let writes = "teseladb_stage_seconds_count{stage=\"write_range\"}";
    assert!(sample(&text, writes).expect("write_range") >= 1.0, "{text}");
    // The parts of a core's turn (012 FR-015): the insert arrived as a request, its entry came
    // back from the log, and the core ticked and stepped its data meanwhile.
    for part in ["core_request", "core_log_done", "core_tick", "core_data_step"] {
        let count = format!("teseladb_stage_seconds_count{{stage=\"{part}\"}}");
        assert!(sample(&text, &count).expect(part) >= 1.0, "{part} in {text}");
    }
    n.stop();
    let _ = std::fs::remove_dir_all(dir);
}
