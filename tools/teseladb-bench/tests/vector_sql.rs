//! 026 T163: a short run of the `vector-sql` scenario on a small data set, on the node of two cores it starts. Both
//! plans of the statement answer, the index is searched and the recall of the statement through it and that of
//! `$vectorSearch` against the exact order are reported. The million vectors of SC-009 are the measurement's.

#![cfg(target_os = "linux")]

use std::process::Command;

const RECORDS: &str = "600";

#[test]
fn a_short_run_reports_both_plans_and_the_recall_against_the_exact_order() {
    let dir =
        std::env::temp_dir().join(format!("teseladb-bench-vector-sql-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let json = dir.join("report.json");
    let out = Command::new(env!("CARGO_BIN_EXE_teseladb-bench"))
        .args([
            "--scenario",
            "vector-sql",
            "--records",
            RECORDS,
            "--warmup",
            "0s",
            "--duration",
            "0s",
        ])
        .arg("--json")
        .arg(&json)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    println!("{stdout}");
    assert!(out.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
    let text = std::fs::read_to_string(&json).unwrap();
    let report = teseladb_json::parse(text.as_bytes()).unwrap();
    let metrics = report.get("metrics").and_then(teseladb_json::Value::as_array).unwrap();
    let value = |name: &str| {
        metrics
            .iter()
            .find(|m| m.get("name").and_then(teseladb_json::Value::as_str) == Some(name))
            .and_then(|m| m.get("value").and_then(teseladb_json::Value::as_f64))
            .unwrap_or_else(|| panic!("{name}: {text}"))
    };
    for name in ["vector_sql.index.p50", "vector_sql.exact.p50"] {
        assert!(value(name) > 0.0, "{name}: {text}");
    }
    assert!(value("vector_sql.exact_over_index_p50") > 0.0, "{text}");
    assert!(value("vector_sql.recall@10") > 0.5, "{text}");
    assert!(value("vector_sql.vector_search_recall@10") > 0.5, "{text}");
    // The exact order of the statement holds the neighbours the bench computes in Float64, but for ties that Float32
    // puts in another order.
    assert!(value("vector_sql.exact_agreement") > 0.9, "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}
