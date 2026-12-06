//! `embed` (026 T113, FR-110, SC-003): writers put, change and delete documents of a collection
//! with two indexes of level 2 while the ranges split, merge, change leaders, restart and lose the
//! network; every replica keeps the oracle's vectors and every text search answers at its mark what
//! the committed documents give.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::registry::Registry;
use teseladb_sim::{SimConfig, Verdict, run_seed};

fn cfg(faults: FaultPlan) -> SimConfig {
    SimConfig { workload: "embed".into(), faults, ..SimConfig::default() }
}

#[test]
fn the_workload_is_registered() {
    assert!(Registry::builtin().workload_names().contains(&"embed"));
}

fn passes(plan: FaultPlan, seed: u64) {
    let r = run_seed(&cfg(plan), seed);
    assert_eq!(r.verdict, Verdict::Pass, "seed {seed} with {plan:?}");
}

#[test]
fn without_faults_every_replica_keeps_the_oracles_vectors_and_every_search_its_documents() {
    passes(FaultPlan::None, 1);
}

/// Seed 2 restored a replica from a snapshot whose data waited for derived writes the replica's
/// own list did not hold, and the simulator's snapshots did not carry the derived writes.
#[test]
fn with_faults_every_replica_keeps_the_oracles_vectors_seed_2() {
    passes(FaultPlan::Default, 2);
}

#[test]
fn with_faults_every_replica_keeps_the_oracles_vectors_seed_4() {
    passes(FaultPlan::Default, 4);
}
