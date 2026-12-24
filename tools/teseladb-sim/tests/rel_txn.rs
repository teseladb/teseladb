//! The transactions of SQL in the simulator (033 SC-003): a few seeds of each plan. The long runs are of the last phase.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::rel_txn::RelTxn;
use teseladb_sim::{SimConfig, Verdict, run_workload};

fn passes(faults: FaultPlan, seeds: std::ops::RangeInclusive<u64>) {
    for seed in seeds {
        let cfg = SimConfig { workload: "rel-txn".into(), faults, ..SimConfig::default() };
        let r = run_workload(&cfg, seed, RelTxn::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "{faults:?} seed {seed}");
    }
}

#[test]
fn every_level_gives_what_it_says_with_faults() {
    passes(FaultPlan::Default, 1..=8);
}

#[test]
fn and_with_heavy_ones() {
    passes(FaultPlan::Heavy, 1..=4);
}
