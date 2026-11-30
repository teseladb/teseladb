//! The `sql-archive` workload (025 T159, FR-064, FR-065, FR-088, SC-010): a range with `archive.release` writes,
//! freezes, archives and releases its windows to the simulator's object store, and every read at any mark gives each
//! document once from its local documents and its released files, with and without faults.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::sql_archive::SqlArchive;
use teseladb_sim::{SimConfig, Verdict, run_workload};

fn cfg(faults: FaultPlan) -> SimConfig {
    SimConfig { workload: "sql-archive".into(), faults, ..SimConfig::default() }
}

#[test]
fn reads_of_a_released_collection_give_what_the_cluster_gave_at_their_mark() {
    for seed in 1..=5 {
        let r = run_workload(&cfg(FaultPlan::Default), seed, SqlArchive::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "sql-archive seed {seed}");
    }
    let r = run_workload(&cfg(FaultPlan::None), 9, SqlArchive::boxed(3, 1));
    assert_eq!(r.verdict, Verdict::Pass);
}
