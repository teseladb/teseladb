//! The transactions of SQL in the simulator (033 SC-003): a few seeds of each plan. The long runs are of the last phase.

mod common;

use common::Around;
use teseladb_sim::faults::{FaultAction, FaultPlan};
use teseladb_sim::workloads::rel_txn::RelTxn;
use teseladb_sim::world::{Event, World};
use teseladb_sim::{SimConfig, Verdict, run_workload};
use teseladb_types::Nanos;

fn passes_with(nodes: u32, faults: FaultPlan, seeds: std::ops::RangeInclusive<u64>) {
    for seed in seeds {
        let cfg = SimConfig { workload: "rel-txn".into(), faults, nodes, ..SimConfig::default() };
        let r = run_workload(&cfg, seed, RelTxn::boxed(nodes, 2));
        assert_eq!(r.verdict, Verdict::Pass, "{faults:?} seed {seed} with {nodes} nodes");
    }
}

fn passes(faults: FaultPlan, seeds: std::ops::RangeInclusive<u64>) {
    passes_with(3, faults, seeds);
}

#[test]
fn every_level_gives_what_it_says_with_faults() {
    passes(FaultPlan::Default, 1..=8);
}

#[test]
fn and_with_heavy_ones() {
    passes(FaultPlan::Heavy, 1..=4);
}

/// On one node its sessions write most of their rows in the table of the range by themselves (033 FR-021).
#[test]
fn every_level_gives_what_it_says_on_a_node_alone() {
    passes_with(1, FaultPlan::Default, 1..=8);
    passes_with(1, FaultPlan::Heavy, 1..=4);
}

/// A transaction locked a key straight in the log, and another one that read an interval was told that nobody had it (26-12-2026).
#[test]
fn what_went_straight_to_the_log_is_seen_seed_18() {
    passes(FaultPlan::Default, 18..=18);
}

/// A node that had just handed its range over said that the record of a transaction was not there (26-12-2026).
#[test]
fn a_node_that_no_longer_leads_says_nothing_of_a_record_seed_755() {
    passes(FaultPlan::Default, 755..=755);
}

/// Two serializable transactions read the same two keys and each wrote one of them. One was being prepared, and the other did
/// not see its name while it went from the memory of the leader to the log (25-12-2026).
#[test]
fn a_name_on_its_way_to_the_log_is_seen_seeds_12_21_74() {
    for seed in [12, 21, 74] {
        passes(FaultPlan::Default, seed..=seed);
    }
}

/// The clock of a node goes back more than a second while a transaction is about to take its mark: it waits, and does not
/// miss what was committed before (005 FR-006).
#[test]
fn a_session_takes_no_mark_from_a_clock_that_jumped_seed_1_heavy() {
    passes(FaultPlan::Heavy, 1..=1);
}

/// A session is lost with a transaction that undid an append: nobody misses that append when the rest is there.
#[test]
fn what_a_lost_transaction_undid_is_not_missed_seed_7_heavy() {
    passes(FaultPlan::Heavy, 7..=7);
}

/// Seeds of a run where the clock of each node jumps in turn by `delta_ms`, for a while. The node that jumps hears nobody
/// for `alone`: what others say to it would put its marks right.
fn passes_with_jumps(delta_ms: i64, alone: Option<Nanos>) {
    for seed in 1..=JUMP_SEEDS {
        let mut wl = Around::new(RelTxn::boxed(3, 2));
        wl.before = Box::new(move |w: &mut World| {
            for turn in 0..6_u32 {
                let (node, at) = (turn % 3, Nanos::from_millis(1_507 + u64::from(turn) * 3_000));
                let jump = |by: i64| {
                    Event::Fault(FaultAction::ClockJump { node, delta_ns: by * 1_000_000 })
                };
                if let Some(dur) = alone {
                    w.schedule(at, Event::Fault(FaultAction::Partition { side: vec![node], dur }));
                }
                w.schedule(at + Nanos::from_millis(1), jump(delta_ms));
                w.schedule(at + JUMP_FOR, jump(-delta_ms));
            }
        });
        wl.after = Box::new(|w: &mut World| {
            let now = w.now();
            for n in &w.nodes {
                let (mark, wall) = (n.hlc.0.peek().physical, n.clock.wall_ms(now));
                assert!(mark <= wall + 1_000, "marks of {mark} at {wall}");
            }
        });
        let faults = FaultPlan::None;
        let cfg = SimConfig { workload: "rel-txn".into(), faults, ..SimConfig::default() };
        let r = run_workload(&cfg, seed, Box::new(wl));
        assert_eq!(r.verdict, Verdict::Pass, "{delta_ms} seed {seed}");
    }
}

const JUMP_SEEDS: u64 = 6;
/// How long a clock is wrong: under the second that a jump puts its node aside.
const JUMP_FOR: Nanos = Nanos::from_millis(900);

#[test]
fn clocks_that_jump_back_hide_nothing_that_was_committed() {
    passes_with_jumps(-1_056, Some(Nanos::from_millis(800)));
}

#[test]
fn clocks_that_jump_ahead_take_no_mark_with_them() {
    passes_with_jumps(3_600_000, None);
}
