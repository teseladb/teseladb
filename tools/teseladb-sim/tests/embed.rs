//! `embed` (026 T113, FR-110, SC-003): writers put, change and delete documents of a collection
//! with two indexes of level 2 while the ranges split, merge, change leaders, restart and lose the
//! network; every replica keeps the oracle's vectors and every text search answers at its mark what
//! the committed documents give.
//!
//! Every answer also goes through the graph of the search indexes with quantized vectors and with
//! Matryoshka candidates, scored again with the whole vectors (026 T351): the same top-k.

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

/// Seed 3 answered no write after the heal: a restore that met a block not in memory stopped the
/// group, and the node restarted over and over.
#[test]
fn with_faults_every_replica_keeps_the_oracles_vectors_seed_3() {
    passes(FaultPlan::Default, 3);
}

#[test]
fn with_faults_every_replica_keeps_the_oracles_vectors_seed_4() {
    passes(FaultPlan::Default, 4);
}

/// Seeds 6 and 12 restarted a node over and over for the same reason; seeds 1 and 10 starved
/// searches and passed versions without their derived
/// writes (the order of a version applied after its successor's retired its own vectors, and a
/// restored replica took the waiting list of data newer than its snapshot).
#[test]
fn with_faults_every_replica_keeps_the_oracles_vectors_seeds_1_6_10_12() {
    for seed in [1, 6, 10, 12] {
        passes(FaultPlan::Default, seed);
    }
}

/// 026 T200: with the provider of level 3 delayed, losing requests, answering 429, rejecting
/// texts, answering out of order and with vectors of another dimension, the first twelve seeds
/// keep the oracle's vectors on every replica and answer every search at its mark, also a mark
/// between two versions; and so does the heavy plan.
#[test]
fn with_the_provider_failing_seeds_1_to_12_keep_the_oracles_vectors() {
    for seed in 1..=12 {
        passes(FaultPlan::Default, seed);
    }
    passes(FaultPlan::Heavy, 1);
}
