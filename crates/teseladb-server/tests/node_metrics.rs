//! The state of the machine in `/metrics` (007 FR-038), which TeselaDB Cloud watches on a
//! dedicated cluster (021 FR-048): the disk of the data directory, the process's resident memory
//! the histogram of how long the clients' commands took on the node, and how long each stage of
//! an operation took (012 FR-015); and the engine's memory and metrics (023 FR-030,
//! `contracts/metrics.md`).
#![cfg(target_os = "linux")]

mod common;

use std::net::SocketAddr;
use teseladb_io::engine::disk::DiskPlace;

use common::{Client, READY, batch, config, docs, ok, until};
use teseladb_bson::Document;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig};

/// The value of the sample `name` (without labels) in `text`.
fn sample(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
}

#[test]
fn the_node_gives_its_disk_its_memory_and_how_long_commands_take() {
    let dir = std::env::temp_dir().join(format!("teseladb-node-metrics-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = NodeConfig {
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        data_dir: Some(dir.clone()),
        ..config(Vec::new())
    };
    let n = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(n.wait_ready(READY));
    let mut c = Client::new(&n);
    assert!(ok(&c.run("app", Document::new().with("insert", "c").with("documents", docs(0..5)))));
    for _ in 0..4 {
        let found = c.run("app", Document::new().with("find", "c"));
        assert_eq!(batch(&found, "firstBatch").len(), 5);
    }
    let at = n.admin_addr().unwrap().to_string();
    let text = until("the commands counted", || {
        let (status, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
        let text = String::from_utf8(body).unwrap();
        let count = sample(&text, "teseladb_command_duration_seconds_count").unwrap_or(0.0);
        (status == 200 && count >= 5.0).then_some(text)
    });
    let used = sample(&text, "teseladb_disk_used_bytes").expect("disk used");
    let total = sample(&text, "teseladb_disk_total_bytes").expect("disk total");
    assert!(total > 0.0 && used <= total, "{used} of {total}");
    assert!(sample(&text, "teseladb_process_resident_memory_bytes").expect("memory") > 0.0);
    assert!(text.contains("# TYPE teseladb_command_duration_seconds histogram"), "{text}");
    for le in ["0.001", "0.005", "0.01", "0.05", "0.1", "0.5", "1", "5", "+Inf"] {
        let bucket = format!("teseladb_command_duration_seconds_bucket{{le=\"{le}\"}} ");
        assert!(text.contains(&bucket), "{bucket} in {text}");
    }
    let all = "teseladb_command_duration_seconds_bucket{le=\"+Inf\"} ";
    let inf: f64 = text.lines().find_map(|l| l.strip_prefix(all)?.trim().parse().ok()).unwrap();
    let count = sample(&text, "teseladb_command_duration_seconds_count").unwrap();
    assert!((inf - count).abs() < f64::EPSILON, "every command falls in +Inf");
    assert!(sample(&text, "teseladb_command_duration_seconds_sum").unwrap() >= 0.0);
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
    // How the ranges evaluated their writes (005 FR-035).
    for how in ["prepared", "again", "core"] {
        let line = format!("teseladb_writes_evaluated_total{{how=\"{how}\"}} ");
        assert!(text.contains(&line), "{line} in {text}");
    }
    // The reads the cores took, by kind, and the documents they asked for at most (012 FR-015).
    for kind in teseladb_server::data::CoreRead::ALL {
        for name in ["teseladb_core_reads_total", "teseladb_core_read_documents_total"] {
            let line = format!("{name}{{kind=\"{}\"}} ", kind.label());
            assert!(text.contains(&line), "{line} in {text}");
        }
    }
    // The blocks scans passed over by their zones (004 FR-039), the documents of index scans
    // read with one scan of their span (010 FR-027) and those the cores read for aggregations.
    for name in [
        "teseladb_lsm_scan_skipped_blocks_total",
        "teseladb_pushed_lookup_keys_in_runs_total",
        "teseladb_core_fold_documents_total",
        "teseladb_core_fold_documents_passed_total",
    ] {
        assert!(sample(&text, name).is_some(), "{name} in {text}");
    }
    // The memory by component (012 FR-016).
    for name in ["teseladb_memory_frozen_memtables_bytes", "teseladb_memory_aggregations_bytes"] {
        assert!(sample(&text, name).is_some(), "{name} in {text}");
    }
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
    // embeds: the process's series, one per core of the cache of queries and one per level.
    for family in [
        "teseladb_embed_lag_seconds gauge",
        "teseladb_embed_tokens_total counter",
        "teseladb_embed_text_seconds histogram",
        "teseladb_embed_query_cache_hits_total counter",
        "teseladb_embed_jobs_bytes gauge",
        "teseladb_embed_model_bytes gauge",
    ] {
        let help = format!("# TYPE {family}");
        assert_eq!(text.matches(&help).count(), 1, "{help} once in {text}");
    }
    assert!(sample(&text, "teseladb_embed_model_bytes").is_some(), "{text}");
    assert!(text.contains("teseladb_embed_query_cache_hits_total{core=\"0\"} "), "{text}");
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
