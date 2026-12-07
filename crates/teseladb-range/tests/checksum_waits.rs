//! A replica's checksum of its range (FR-014) waits for the blocks it reads without moving, then finishes with the
//! entry that asked for it. One replica that leads on its own, with an LSM whose flushes leave their blocks out of
//! the cache.

mod txn_node;

use teseladb_lsm::LsmConfig;
use teseladb_range::command::Command;
use txn_node::*;

#[test]
fn a_checksum_waits_for_its_blocks_without_moving_and_then_finishes() {
    let lcfg = LsmConfig { dir: "core-00/lsm".into(), keep_written: false, ..LsmConfig::default() };
    let mut n = Node::with_lsm(lcfg);
    n.write(A, b"a");
    n.write(B, b"b");
    n.host.lsm().borrow_mut().flush();
    n.settle();
    let at = n.write(b"\x01c", b"c");
    let now = n.now;
    n.core.propose(G, &Command::ComputeChecksum { at }.encode(), now).expect("proposed");
    n.settle();
    assert!(n.host.follow_state(&n.core), "the sum starts");
    assert!(!n.host.follow_state(&n.core), "it waits for its block and moves nothing");
    let mut reports = Vec::new();
    for _ in 0..100 {
        n.settle();
        n.host.follow_state(&n.core);
        reports = n.host.take_checksum_reports();
        if !reports.is_empty() {
            break;
        }
    }
    assert_eq!(reports.len(), 1, "one sum");
    assert_eq!((reports[0].range, reports[0].at), (G, at));
    assert!(reports[0].sum.is_some(), "the data read whole");
}
