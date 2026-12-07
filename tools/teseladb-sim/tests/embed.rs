//! `embed` (026 T113, FR-110, SC-003): writers put, change and delete documents of a collection
//! with two indexes of level 2 while the ranges split, merge, change leaders, restart and lose the
//! network; every replica keeps the oracle's vectors and every text search answers at its mark what
//! the committed documents give.
//!
//! Every answer also goes through the graph of the search indexes with quantized vectors and with
//! Matryoshka candidates, scored again with the whole vectors (026 T351): the same top-k.
//!
//! A third index runs a small graph model of level 2 on simulated inference threads that are slow
//! and fail, and its searches rerank what they found with a small cross encoder (026 T330): every
//! replica keeps the vectors the oracle computes on its own, and every `$rerank` gives the oracle's
//! scores in its order.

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

/// 026 T330: with the inference threads of level 2 slow, busy and failing whole jobs, texts the
/// graph model fails and nodes that go down while their jobs run, the graph index keeps the
/// oracle's vectors on every replica and every `$rerank` of its searches the oracle's order and
/// scores; without faults the graph index answers searches with `$rerank` (a liveness check of the
/// workload).
/// 026 T351: a `search` index with an `autoEmbedSparse` field over a small sparse model, whose
/// terms the leader expands on the inference threads and replicates as derived writes under the
/// faults: every replica keeps the oracle's terms and weights, every `sparse` search ranks the
/// committed documents at its mark as the oracle does, and its `$rankFusion` with the vector
/// search of another index gives the oracle's order and scores. Without faults the sparse index
/// answers searches (a liveness check of the workload).
#[test]
fn the_sparse_index_keeps_the_oracles_terms_and_answers_sparse_searches_and_their_fusion() {
    passes(FaultPlan::None, 3);
    for seed in [3, 8] {
        passes(FaultPlan::Default, seed);
    }
    passes(FaultPlan::Heavy, 3);
}

/// Seed 55: a replica restarted and then waiting for a snapshot's data has its range cleared in
/// the LSM while its state machine keeps the applied index and embedding marks of before. A node
/// serves nothing from it until the data is here (D-067), so the oracle does not look at it and no
/// search reads it either.
#[test]
fn a_replica_waiting_for_a_snapshots_data_is_not_looked_at_seed_55() {
    passes(FaultPlan::Default, 55);
}

/// Seeds 151, 196, 278, 521 and 598: a version under the GC threshold that puts again the text
/// of the one before it was ordered as a copy of it, but that one's successor is under the
/// threshold too, so its order was a «no vector» and the copy stored no vectors. The leader copies
/// only from a version whose successor is above the threshold (026 FR-066).
#[test]
fn a_version_under_the_gc_threshold_is_not_a_copy_of_the_one_before_it() {
    for seed in [151, 196, 278, 521, 598] {
        passes(FaultPlan::Default, seed);
    }
}

/// Seed 1200: a read of the workload ran the I/O of node 0's LSM, which finished the exports of
/// a snapshot's data node 1 waited for, and dropped their completions. The transfer waited for
/// good, node 1 kept the snapshot parked and answered no vote, and with node 2 down no leader was
/// elected after the heal. A read keeps what the I/O it runs completes for the node.
#[test]
fn the_io_a_read_runs_keeps_its_completions_for_the_node_seed_1200() {
    passes(FaultPlan::Default, 1200);
}

/// Seeds 599 and 1323: one node lost for good to a damaged log; another one restarted and
/// reopened only its first range. The opening of the next one read its local keys again from the
/// first one at each attempt, and the waiting derived writes took more blocks than the cache
/// kept: it never ended, four ranges kept one live replica, and no write was answered after the
/// heal. An opening goes on from the block it missed (`RangeOpening`).
/// Seed 21 of plan `heavy`: node 0 took a snapshot at entry 461 whose data reached entry 513,
/// where entries past 461 had retired the derived writes of old versions; its mark was still that
/// of entry 461. The replica that sent the data went down, so node 0 was no longer behind any live
/// replica and the oracle looked at it while it replayed. A replica whose LSM holds entries past
/// what it applied is looked at once it caught up.
#[test]
fn a_replica_replaying_past_a_snapshot_is_not_looked_at_seed_21_heavy() {
    passes(FaultPlan::Heavy, 21);
}

#[test]
fn a_restarted_node_reopens_every_range_whatever_its_local_keys_seeds_599_1323() {
    for seed in [599, 1323] {
        passes(FaultPlan::Default, seed);
    }
}

#[test]
fn with_the_inference_threads_slow_and_failing_the_graph_index_and_its_rerank_keep_the_oracle() {
    passes(FaultPlan::None, 2);
    for seed in [5, 7] {
        passes(FaultPlan::Default, seed);
    }
    passes(FaultPlan::Heavy, 2);
}
