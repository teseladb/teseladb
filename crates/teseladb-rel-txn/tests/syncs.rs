//! What a transaction costs to the log and to its session (033 FR-015): how many syncs it causes and how many its client
//! waits for. A sync takes so much more than the rest that the time a client waited says how many it waited for.

mod cluster;

use std::rc::Rc;

use cluster::{BORDER, TestCluster};
use teseladb_range::host::TxnOp;
use teseladb_range::rows::{LockMode, RowEnd, RowOp};
use teseladb_rel_core::states;
use teseladb_rel_txn::client::ids::txn_id;
use teseladb_rel_txn::client::{Client, Mark, Put, Waits, Wants, Written};
use teseladb_rel_txn::port::{Ask, Cluster};

/// How long a sync takes: a turn of the nodes is a millisecond. No heartbeat is due in the time of the transaction.
const SYNC_MS: u64 = 100;
const NOWAIT: Waits =
    Waits { block: false, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };

/// The keys of the statements: two in a range and two in the other one.
fn keys() -> [Vec<u8>; 4] {
    let far = |k: &[u8]| [BORDER, k].concat();
    [b"\x01accounts".to_vec(), b"\x01tellers".to_vec(), far(b"branches"), far(b"history")]
}

fn put(key: &[u8], v: &str) -> Put {
    let value = Some(v.as_bytes().to_vec());
    Put { key: key.to_vec(), value, wants: Wants::Any, mode: LockMode::NoKeyUpdate }
}

/// Runs something and gives how many syncs its client waited for.
fn waited<T>(c: &Rc<TestCluster>, run: impl FnOnce() -> T) -> (T, u64) {
    let before = c.wall();
    let done = run();
    (done, (c.wall() - before + SYNC_MS / 2) / SYNC_MS)
}

/// The five statements: three changes of a row, a read of the first of them in between, and a new row.
fn five_statements(c: &Rc<TestCluster>, t: &mut Client) {
    let write = |t: &mut Client, key: &[u8]| {
        assert!(matches!(t.write(&[put(key, "new")], &[], NOWAIT).unwrap(), Written::Done(_)));
    };
    let [accounts, tellers, branches, history] = keys();
    write(t, &accounts);
    let mark = Mark::now(&**c, true).unwrap();
    let read = t.get(&mark, None, std::slice::from_ref(&accounts)).unwrap();
    assert_eq!(read[0].as_ref().map(|v| &v.bytes[..]), Some(&b"new"[..]));
    for key in [&tellers, &branches, &history] {
        write(t, key);
    }
}

/// What a transaction cost: the syncs of the first node, and those its client waited for in its statements and its commit.
#[derive(Debug, PartialEq, Eq)]
struct Cost {
    syncs: u64,
    statements: u64,
    commit: u64,
}

fn cost_with(nodes: u64) -> Cost {
    let c = TestCluster::of(nodes);
    c.syncs_take(SYNC_MS);
    c.post_apart();
    // The ranges of several nodes write in the log how far their followers can read, every two seconds: it is counted from
    // one of those to the next.
    if nodes > 1 {
        let before = c.syncs();
        while c.syncs() == before {
            c.pass(1);
        }
    }
    c.pass(3 * SYNC_MS);
    let (quiet, from) = (c.syncs(), c.wall());
    c.pass(2 * SYNC_MS);
    assert_eq!(c.syncs(), quiet, "{nodes} nodes write their log with nothing to do");
    let mut t = Client::new(c.seat());
    let ((), statements) = waited(&c, || five_statements(&c, &mut t));
    let (ended, commit) = waited(&c, || t.commit(None, false));
    ended.unwrap();
    c.pass(4 * SYNC_MS);
    let syncs = c.syncs() - quiet;
    assert!(c.wall() - from < 1_800, "the ranges wrote their marks meanwhile");
    // What it left is there for the next one.
    let mut next = Client::new(c.seat());
    let mark = Mark::now(&*c, true).unwrap();
    for found in next.get(&mark, None, &keys()).unwrap() {
        assert_eq!(found.unwrap().bytes[..], b"new"[..], "{nodes} nodes");
    }
    Cost { syncs, statements, commit }
}

/// Takes away what a transaction wrote in a key, as the leader of its range does when it falls before the others have it.
fn lose(c: &TestCluster, t: &Client, key: &[u8]) {
    let end = RowEnd::Undone(vec![(0, u32::MAX)]);
    let txn = txn_id(t.xid_if_any().unwrap());
    let op = RowOp::Release { txn, end, keys: vec![key.to_vec()] };
    let ask = Ask { at: key.to_vec(), op: TxnOp::Rows(Box::new(op)) };
    assert!(c.send(vec![ask]).unwrap().iter().all(Result::is_ok));
}

fn values(c: &Rc<TestCluster>) -> Vec<Option<Vec<u8>>> {
    let mark = Mark::now(&**c, true).unwrap();
    let found = Client::new(c.seat()).get(&mark, None, &keys()).unwrap();
    found.into_iter().map(|v| v.map(|v| v.bytes.to_vec())).collect()
}

#[test]
fn a_transaction_that_lost_a_write_with_its_leader_does_not_commit() {
    for lost in [0, 3] {
        let c = TestCluster::new();
        let mut t = Client::new(c.seat());
        five_statements(&c, &mut t);
        lose(&c, &t, &keys()[lost]);
        let e = t.commit(None, false).unwrap_err();
        assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
        t.abort().unwrap();
        assert_eq!(values(&c), [None, None, None, None]);
    }
}

#[test]
fn nor_one_that_lost_a_lock() {
    let c = TestCluster::new();
    let [accounts, tellers, ..] = keys();
    let mut t = Client::new(c.seat());
    t.write(&[put(&accounts, "new")], &[], NOWAIT).unwrap();
    assert_eq!(t.lock(std::slice::from_ref(&tellers), LockMode::Share, NOWAIT).unwrap(), [true]);
    lose(&c, &t, &tellers);
    let e = t.commit(None, false).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
}

#[test]
fn what_it_undid_does_not_have_to_be_there() {
    let c = TestCluster::new();
    let [accounts, tellers, ..] = keys();
    let mut t = Client::new(c.seat());
    t.write(&[put(&accounts, "new")], &[], NOWAIT).unwrap();
    t.orders.open();
    t.write(&[put(&tellers, "new")], &[], NOWAIT).unwrap();
    t.undo().unwrap();
    let mark = Mark::now(&*c, true).unwrap();
    assert_eq!(t.get(&mark, None, &[tellers]).unwrap(), [None]);
    t.commit(None, false).unwrap();
    assert_eq!(values(&c), [Some(b"new".to_vec()), None, None, None]);
}

/// A second change of a row goes over the first one, which has to be there.
#[test]
fn a_write_goes_over_one_that_is_there() {
    let c = TestCluster::new();
    let [accounts, ..] = keys();
    let mut t = Client::new(c.seat());
    t.write(&[put(&accounts, "old")], &[], NOWAIT).unwrap();
    lose(&c, &t, &accounts);
    let e = t.write(&[put(&accounts, "new")], &[], NOWAIT).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
}

/// A lock of a session has no commit that finds out whether it was lost.
#[test]
fn who_holds_a_lock_past_its_transactions_waits_for_it() {
    let c = TestCluster::new();
    c.syncs_take(SYNC_MS);
    let mut holder = Client::holder(c.seat());
    let lock = |t: &mut Client| t.lock(&keys()[..1], LockMode::Update, NOWAIT).unwrap();
    let (held, syncs) = waited(&c, || lock(&mut holder));
    assert_eq!(held, [true]);
    assert!(syncs >= 2, "its record and its lock: {syncs}");
}

#[test]
fn a_client_waits_for_the_log_in_its_commit_alone() {
    // What it left in each range and its record, and then its commit.
    let costs = [1, 3].map(cost_with);
    assert!(costs.iter().all(|c| c.statements == 0 && c.commit <= 2 && c.syncs <= 4), "{costs:?}");
}
