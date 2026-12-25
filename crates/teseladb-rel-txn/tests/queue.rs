//! What it costs to wait for a row that many others wait for.

mod cluster;

use cluster::TestCluster;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::TxnOp;
use teseladb_range::rows::{LockMode, RowOp};
use teseladb_rel_core::states;
use teseladb_rel_txn::client::ids::txn_id;
use teseladb_rel_txn::client::{Client, Put, Waits, Wants};
use teseladb_rel_txn::deadlock::{Blocker, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::port::Ask;

const ROW: &[u8] = b"\x01a";
/// It gives up as soon as it has to wait.
const WAIT: Waits =
    Waits { block: true, lock_timeout_ms: 1, deadlock_timeout_ms: 1_000, what: None, more: false };

fn put(key: &[u8]) -> Put {
    Put { key: key.to_vec(), value: Some(b"v".to_vec()), wants: Wants::Any, mode: LockMode::Update }
}

/// The requests of one that asks for a free row which others stand in line for.
fn asked_behind(others: usize) -> Vec<&'static str> {
    let c = TestCluster::new();
    let (mut line, mut waits): (Vec<Client>, Vec<Ask>) = Default::default();
    for n in 0..others {
        let mut t = Client::new(c.seat());
        t.write(&[put(format!("\x01b{n}").as_bytes())], &[], WAIT).unwrap();
        let txn = txn_id(t.xid_if_any().unwrap());
        let wait = RowOp::Wait {
            txn,
            key: ROW.to_vec(),
            mode: LockMode::Update,
            for_ms: 60_000,
            in_turn: false,
        };
        waits.push(Ask { at: ROW.to_vec(), op: TxnOp::Rows(Box::new(wait)) });
        line.push(t);
    }
    c.submit(waits, WriteConcern { w: W::Majority, j: true });
    c.pass(20);
    let mut last = Client::new(c.seat());
    last.xid().unwrap();
    c.heard();
    let written = last.write(&[put(ROW)], &[], WAIT);
    assert_eq!(written.unwrap_err().code, states::LOCK_NOT_AVAILABLE);
    c.heard().into_iter().map(|(kind, _)| kind).collect()
}

#[test]
fn who_stands_in_line_asks_the_same_however_many_are_before() {
    let few = asked_behind(4);
    let many = asked_behind(64);
    assert_eq!(few.len(), many.len(), "{few:?}");
}

/// Two that stand in line for one row, which nobody has. The first one said that it waited for the second when it was
/// behind it, and has not looked again since.
#[test]
fn who_only_stands_in_line_for_the_same_row_is_in_no_circle() {
    let c = TestCluster::new();
    let mut first = Client::new(c.seat());
    let mut second = Client::new(c.seat());
    let (one, two) = (first.xid().unwrap(), second.xid().unwrap());
    let txn = txn_id(one);
    let wait = RowOp::Wait {
        txn,
        key: ROW.to_vec(),
        mode: LockMode::Update,
        for_ms: 60_000,
        in_turn: false,
    };
    c.submit(
        vec![Ask { at: ROW.to_vec(), op: TxnOp::Rows(Box::new(wait)) }],
        WriteConcern { w: W::Majority, j: true },
    );
    c.pass(20);
    let on = vec![(Blocker::Xid(two), false)];
    let object = Object::Transaction { xid: two };
    let said = Wait { object, mode: 5, on, since_ms: c.wall(), dying: false, older: None };
    c.view(2, |v| (v.xid, v.wait) = (Some(one), Some(said)));
    c.view(3, |v| v.xid = Some(two));
    let waits = Waits { lock_timeout_ms: 500, deadlock_timeout_ms: 10, ..WAIT };
    let ended = second.write(&[put(ROW)], &[], waits).unwrap_err();
    assert_eq!(ended.code, states::LOCK_NOT_AVAILABLE, "{ended:?}");
}
