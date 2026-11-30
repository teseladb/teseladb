//! The `sql-exchange` workload (025 T115, FR-088, SC-013): statements spread over ranges and keyed stages, their
//! batches carried by the exchange over the simulated network with losses, partitions and attempts that die, give
//! the rows of one core or end retryably, with and without faults.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::sql_exchange::SqlExchange;
use teseladb_sim::{SimConfig, Verdict, run_workload};
use teseladb_types::Nanos;

/// The simulated seconds of a run under heavy faults: three times the default.
const HEAVY_SECONDS: u64 = 60;

fn cfg(faults: FaultPlan) -> SimConfig {
    SimConfig { workload: "sql-exchange".into(), faults, ..SimConfig::default() }
}

#[test]
fn spread_statements_give_the_rows_of_one_core_over_a_faulty_network() {
    for seed in 1..=5 {
        let r = run_workload(&cfg(FaultPlan::Default), seed, SqlExchange::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "sql-exchange seed {seed}");
    }
    let r = run_workload(&cfg(FaultPlan::None), 9, SqlExchange::boxed(3, 1));
    assert_eq!(r.verdict, Verdict::Pass);
}

#[test]
fn spread_statements_give_the_rows_of_one_core_under_heavy_faults() {
    // Under heavy faults more statements end retryably or lose their coordinator, which is right: the run lasts
    // three times as long so that enough of them are still checked, with the same bar.
    let heavy = SimConfig { sim_time: Nanos::from_secs(HEAVY_SECONDS), ..cfg(FaultPlan::Heavy) };
    for seed in 11..=13 {
        let r = run_workload(&heavy, seed, SqlExchange::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "sql-exchange heavy seed {seed}");
    }
}
