//! What the simulator hands from a session to the leader of a range in another node carries the clock of the session's node,
//! as the frames of the server do (005 FR-003). Its only test: the count of the stage is of the whole process.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::rel_txn::RelTxn;
use teseladb_sim::{SimConfig, Verdict, run_workload};
use teseladb_stages::{Stage, count};

/// The clocks of two nodes differ by up to 100 ms. Each read at a mark of the one ahead waited for the next heartbeat to
/// bring it to the leader, up to 48 ms: a session that read the catalogs of a schema anew took 7 s instead of the tenths of
/// a second of the server (seeds 3, 69 and 138 of `online-ddl`, 26-12-2026).
#[test]
fn a_read_at_the_mark_of_a_node_that_is_ahead_does_not_wait_for_the_clock_of_the_leader() {
    let (mut reads, mut waits) = (0, 0);
    for seed in 1..=6 {
        let before = (count(Stage::ReadConfirm), count(Stage::ReadClockWait));
        let cfg = SimConfig {
            workload: "rel-txn".into(),
            faults: FaultPlan::None,
            ..SimConfig::default()
        };
        let r = run_workload(&cfg, seed, RelTxn::boxed(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "seed {seed}");
        reads += count(Stage::ReadConfirm) - before.0;
        waits += count(Stage::ReadClockWait) - before.1;
    }
    println!("{waits} of {reads} reads waited for a clock");
    assert!(waits * 100 < reads, "{waits} of {reads} reads waited for a clock");
}
