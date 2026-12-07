//! 007 FR-011, H-025: a replica that applied `Relocate` to another core proposes nothing more, whoever proposed the
//! move: a write and a transaction give their latches back and are refused with `NotLeader` and no hint, which their
//! client tries again on the new core. One replica that leads on its own, on core 0.

mod txn_node;

use teseladb_range::command::Command;
use teseladb_range::host::{RangeError, TxnReq, WriteReq};
use teseladb_types::NodeId;
use txn_node::*;

#[test]
fn a_range_relocated_to_another_core_proposes_no_write_and_no_transaction() {
    let mut n = Node::new();
    n.write(A, b"v1");
    let now = n.now;
    let relocate = Command::Relocate { core: 3, intent: 40 };
    n.core.propose(G, &relocate.encode(), now).expect("proposed");
    n.settle();
    assert!(n.core.state_machine(G).expect("the range").halted(), "it stopped on this core");
    let refused = Err::<teseladb_range::host::Reply, _>(RangeError::NotLeader { hint: NodeId(0) });
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(Set(A.to_vec(), b"v2".to_vec()));
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    assert_eq!(format!("{:?}", n.answer(id)), format!("{refused:?}"));
    let op = intents(T1, far(), &[(B, put(b"x"))]);
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op, wc: MAJORITY }, now, wall);
    assert_eq!(format!("{:?}", n.answer(id)), format!("{refused:?}"));
}
