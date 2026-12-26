//! What a session asks of the leader of a range is on its way as soon as the leader takes it in, as in the server, whose core
//! sends what a request produced in the turn that took it. Its only test: the time of the stage is of the whole process.

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::Workload;
use teseladb_sim::workloads::rel_txn::RelTxn;
use teseladb_sim::workloads::txn_bank::Bank;
use teseladb_sim::{SimConfig, Verdict, run_workload};
use teseladb_stages::{Stage, count, total_nanos};

fn mean_us(workload: &str, build: fn(u32, u16) -> Box<dyn Workload>) -> u64 {
    let before = (count(Stage::ReadConfirm), total_nanos(Stage::ReadConfirm));
    for seed in 1..=4 {
        let cfg = SimConfig {
            workload: workload.into(),
            faults: FaultPlan::None,
            ..SimConfig::default()
        };
        let r = run_workload(&cfg, seed, build(3, 2));
        assert_eq!(r.verdict, Verdict::Pass, "{workload} seed {seed}");
    }
    let reads = count(Stage::ReadConfirm) - before.0;
    (total_nanos(Stage::ReadConfirm) - before.1) / reads / 1_000
}

#[test]
fn a_read_is_confirmed_as_it_arrives() {
    let rows = mean_us("rel-txn", RelTxn::boxed);
    let documents = mean_us("txn-bank", Bank::boxed);
    println!("{rows} us in rel-txn and {documents} us in txn-bank");
    assert!(rows < 1_000 && documents < 1_000, "{rows} us in rel-txn, {documents} us in txn-bank");
}
