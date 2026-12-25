//! The scenarios of the port of SQL end to end (002 FR-018, FR-019, FR-020), each against the local cluster or the node
//! it starts, and the errors of `--target`.
#![cfg(target_os = "linux")]

use std::process::{Command, Output};

fn bench(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_teseladb-bench")).args(args).output().expect("run")
}

/// The JSON report of a short run of `scenario` with `args`.
fn metrics(scenario: &str, args: &[&str]) -> String {
    let short = ["--duration", "300ms", "--warmup", "50ms", "--format", "json"];
    let out = bench(&[&["--scenario", scenario][..], &short[..], args].concat());
    assert_eq!(out.status.code(), Some(0), "{scenario}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The value of metric `name` in a JSON report.
fn value_of(out: &str, name: &str) -> f64 {
    let at = out.find(&format!("\"{name}\"")).unwrap_or_else(|| panic!("{name}: {out}"));
    let rest = &out[at..];
    let v = &rest[rest.find("\"value\":").unwrap_or_else(|| panic!("{name}: {out}")) + 8..];
    let end = v.find([',', '}']).unwrap_or(v.len());
    v[..end].parse().unwrap_or_else(|_| panic!("{name}: {out}"))
}

fn holds(out: &str, names: &[&str]) {
    for name in names {
        assert!(out.contains(name), "{name}: {out}");
    }
}

#[test]
fn ycsb_and_reference_run_against_a_local_cluster() {
    let ycsb = metrics("ycsb-f", &["--records", "50", "--concurrency", "2"]);
    holds(&ycsb, &["read.p50", "rmw.p99", "throughput"]);
    assert_eq!(value_of(&ycsb, "errors"), 0.0, "{ycsb}");
    let open = metrics("ycsb-e", &["--records", "50", "--rate", "200"]);
    holds(&open, &["scan.p50", "200 op/s"]);
    assert_eq!(value_of(&open, "errors"), 0.0, "{open}");
    let reference = metrics("reference", &["--rate", "100"]);
    holds(&reference, &["100 op/s", "write.p50", "write.p99", "read.p50", "read.p99", "query.p50"]);
    // Each read and query gave the row just written.
    assert_eq!(value_of(&reference, "errors"), 0.0, "{reference}");
}

#[test]
fn a_target_that_is_not_there_or_not_a_server_is_an_error() {
    for (target, want) in [
        ("http://x", "is host:port"),
        ("127.0.0.1:1", "127.0.0.1:1"),
        ("nohost.invalid:1", "nohost.invalid"),
    ] {
        let out = bench(&["--scenario", "ycsb-a", "--records", "1", "--target", target]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{target}");
        assert!(err.contains(want), "{target}: {err}");
    }
    assert_eq!(bench(&["--scenario", "ycsb-g"]).status.code(), Some(2));
}

/// `crud` (006 FR-029, SC-004): a prepared statement of each kind, the insert with its target.
#[test]
fn crud_runs_against_a_local_cluster() {
    let crud = metrics("crud", &[]);
    holds(&crud, &["insert.p50", "select.p50", "update.p99", "delete.p50", "1 KiB", "\"target\""]);
}

/// `aggregate`, `sort` and `group-large` (010 FR-021, SC-003, SC-004) over a few hundred rows.
#[test]
fn the_queries_run_against_a_local_cluster() {
    let small = ["--records", "200"];
    let aggregate = metrics("aggregate", &small);
    holds(&aggregate, &["equality_10.p50", "group.p50", "filtered_sum.p99", "200 rows"]);
    let sort = metrics("sort", &small);
    holds(&sort, &["indexed_top10.p50", "memory_top10.p50", "memory_top10_desc.p99"]);
    let large = metrics("group-large", &small);
    holds(&large, &["load_seconds", "group_seconds", "200 rows of 1 KiB"]);
    assert!(value_of(&large, "resident_per_core") > 0.0, "{large}");
}

/// `txn`, `txn-readers` and `contention` (008 FR-017, SC-004, SC-005): the transactions of one row and of two tables, the
/// readers before and while ten transactions hold a write on each row, and the hot rows with the share of conflicts and
/// of reads restarted for their uncertainty window (from the admin port).
#[test]
fn transaction_scenarios_run_against_a_local_cluster() {
    holds(&metrics("txn", &[]), &["one_row.p50", "two_tables.p50", "\"target\""]);
    let readers = metrics("txn-readers", &[]);
    holds(&readers, &["write.p50", "read_clean.p99", "read_held.p99", "read_held.p99_rise"]);
    let hot = metrics("contention", &["--concurrency", "4"]);
    let names =
        ["commit.p50", "conflict_aborts", "uncertainty_restarts", "throughput", "4 clients"];
    holds(&hot, &names);
}

/// `sql` and `sql-first` (025 FR-087): the statement planned, sent and prepared, and what the first one of a node costs
/// over the next ones, with its target.
#[test]
fn a_statement_is_measured_planned_sent_and_prepared() {
    let sql = metrics("sql", &["--records", "500"]);
    holds(&sql, &["sql.explain_filter_group.p50", "sql.filter_group.p50"]);
    holds(&sql, &["sql.prepared_filter_group.p99", "500 rows"]);
    let first = metrics("sql-first", &[]);
    holds(&first, &["sql.first_statement_extra", "sql.next_statement.p50", "\"target\""]);
}

/// `vector-sql` (011 SC-005, 026 SC-009) on a small table: both plans answer, and the index gives most of the exact order.
#[test]
fn vectors_are_searched_through_the_index_and_by_the_exact_order() {
    let out = metrics("vector-sql", &["--records", "600"]);
    for name in ["vector_sql.index.p50", "vector_sql.exact.p50", "vector_sql.exact_over_index_p50"]
    {
        assert!(value_of(&out, name) > 0.0, "{name}: {out}");
    }
    assert!(value_of(&out, "vector_sql.recall@10") > 0.5, "{out}");
    // Float32 puts some ties in another order.
    assert!(value_of(&out, "vector_sql.exact_agreement") > 0.9, "{out}");
}

/// The scenarios of a range in this process, `follower-read` (007 SC-004) and `group0-limits` (D-012), with their targets.
#[test]
fn follower_read_and_group0_limits_report_their_targets() {
    holds(
        &metrics("follower-read", &[]),
        &["follower-read.p50", "follower-read.staleness", "\"target\""],
    );
    holds(&metrics("group0-limits", &[]), &["group0", "\"target\""]);
}
