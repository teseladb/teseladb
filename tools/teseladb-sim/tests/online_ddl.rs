//! The indexes that are made while others write, in the simulator (032 SC-002): one short run with faults of every kind. The
//! other plans, whose runs last longer, go with the long ones.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::online_ddl::OnlineDdl;
use teseladb_sim::{SimConfig, Verdict, run_workload};
use teseladb_types::Nanos;

/// The catalogs of a cluster take more events than the default ones.
const STEPS: u64 = 5_000_000;
/// What is left after the last seconds, which have no faults, is enough to make an index with others writing.
const SIM_TIME: Nanos = Nanos::from_secs(8);

fn passes(nodes: u32) {
    let (workload, faults) = ("online-ddl".into(), FaultPlan::Heavy);
    let cfg = SimConfig {
        workload,
        faults,
        nodes,
        steps: STEPS,
        sim_time: SIM_TIME,
        ..SimConfig::default()
    };
    assert_eq!(run_workload(&cfg, 1, OnlineDdl::boxed(nodes, 2)).verdict, Verdict::Pass);
}

#[test]
fn an_index_made_while_others_write_and_nodes_fail_has_an_entry_for_each_row() {
    passes(3);
}

#[test]
fn and_so_has_one_made_on_a_node_alone() {
    passes(1);
}
