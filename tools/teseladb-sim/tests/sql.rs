//! The `sql` workload (025 T082, FR-040, FR-088): each drawn statement gives the rows of its equivalent aggregation
//! at the same mark, under any budget, with `now()` and `random()` reproduced by the seed, with and without faults.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::sql::Sql;
use teseladb_sim::{SimConfig, Verdict, run_workload};

fn cfg(faults: FaultPlan) -> SimConfig {
    SimConfig { workload: "sql".into(), faults, ..SimConfig::default() }
}

#[test]
fn statements_give_what_their_aggregations_give_at_the_mark() {
    for seed in 1..=5 {
        let r = run_workload(&cfg(FaultPlan::Default), seed, Sql::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "sql seed {seed}");
    }
    let r = run_workload(&cfg(FaultPlan::None), 9, Sql::boxed(3, 1));
    assert_eq!(r.verdict, Verdict::Pass);
}
