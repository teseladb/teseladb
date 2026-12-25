//! The start of a cluster in a node that is slow, that another one overtakes or that falls halfway (036 FR-007): whoever
//! waits for a transaction that says nothing for some seconds undoes it, and the cluster has to be made anyway, once.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::intents::{ABANDONED_AFTER_MS, Push, TxnStatus, record_key};
use teseladb_rel_catalog::bootstrap::{Initial, initial};
use teseladb_rel_catalog::lease::Host;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{CacheId, Oid, SqlResult};
use teseladb_rel_txn::client::ids::txn_id;
use teseladb_rel_txn::port::{Ask, Cluster};
use teseladb_rel_txn::xid::FIRST_GIVEN;

use crate::cluster::TestCluster;
use crate::core::{Mute, core};

/// More than what a transaction may go without saying anything.
const TOO_LONG_MS: u64 = ABANDONED_AFTER_MS + 1_000;
/// The step of the writing in which something happens: some rows are there and most are not.
const HALFWAY: u32 = 2;

/// How many steps of a slow start are slow.
const STEPS: u32 = 4;

/// Makes a cluster with something that happens at each step of the writing of its rows. They are worked out in memory
/// first: what the ranges were asked by then only looked at whether it was made.
fn found_with(
    cluster: &Rc<TestCluster>,
    initial: &Initial,
    what: impl Fn(&Mute, u32) + 'static,
) -> SqlResult<bool> {
    let (port, ranges, steps) = (Mute::new(), cluster.clone(), Cell::new(0));
    let looked = Cell::new(None);
    let run = move |port: &Mute| {
        let asked = ranges.asked();
        if asked > looked.get().unwrap_or(asked) {
            what(port, steps.replace(steps.get() + 1));
        } else {
            looked.set(Some(asked));
        }
    };
    port.at_turn.replace(Some(Rc::new(run)));
    core(cluster, initial).found(initial, cluster.clone(), port)
}

/// What a node does with the transactions that wait for nobody to end them: the first one is undone if it says nothing.
fn undo_if_abandoned(cluster: &TestCluster) -> TxnStatus {
    let txn = txn_id(FIRST_GIVEN);
    let push = Push::AbortIfAbandoned { intent_ts: cluster.now() };
    let ask = Ask { at: record_key(txn), op: TxnOp::PushTxn { txn, push } };
    match cluster.send(vec![ask]).expect("sent").remove(0).expect("an answer") {
        Reply::Record(record) => record.status,
        other => panic!("{other:?}"),
    }
}

/// The version of the shared catalogs is the first one, as in a cluster made once, and a session reads its rows.
fn assert_made_once(cluster: &Rc<TestCluster>, initial: &Initial) {
    let core = core(cluster, initial);
    let (mut s, _) = core.session(cluster.clone(), Mute::new());
    assert_eq!(core.leases().host.committed(&mut s, Oid::INVALID).expect("a version"), 1);
    let txn = s.txn();
    txn.begin(&mut s, Isolation::ReadCommitted, true, false).expect("a transaction");
    s.lookup(CacheId::Databaseoid, &[Oid(5).into()]).expect("a lookup").expect("the database");
    txn.rollback(&mut s).expect("its end");
    assert!(!core.found(initial, cluster.clone(), Mute::new()).expect("it is there"));
}

#[test]
fn a_start_whose_transaction_was_undone_begins_again() {
    let initial = initial().expect("the catalogs");
    let cluster = TestCluster::new();
    let ranges = cluster.clone();
    let made = found_with(&cluster, &initial, move |_, step| {
        if step == HALFWAY {
            assert_eq!(undo_if_abandoned(&ranges), TxnStatus::Pending);
            ranges.pass(TOO_LONG_MS);
            assert_eq!(undo_if_abandoned(&ranges), TxnStatus::Aborted);
        }
    });
    assert!(made.expect("made at the second attempt"));
    assert_made_once(&cluster, &initial);
}

#[test]
fn the_transaction_of_a_slow_start_says_that_it_goes_on() {
    let initial = initial().expect("the catalogs");
    let cluster = TestCluster::new();
    let (ranges, looked) = (cluster.clone(), Rc::new(Cell::new(0)));
    let looks = looked.clone();
    let made = found_with(&cluster, &initial, move |port, step| {
        if step > STEPS {
            return;
        }
        // Each step takes less than what it may be silent, and all of them take more.
        if step > 0 {
            assert_eq!(undo_if_abandoned(&ranges), TxnStatus::Pending, "at the step {step}");
            looks.set(looks.get() + 1);
        }
        ranges.pass(ABANDONED_AFTER_MS / 2);
        port.rest(ABANDONED_AFTER_MS.cast_signed() / 2 * 1_000);
    });
    assert!(made.expect("made"));
    assert_eq!(looked.get(), STEPS, "how many times it was looked at");
    assert_made_once(&cluster, &initial);
}

#[test]
fn a_node_that_is_overtaken_finds_the_cluster_made() {
    let initial = Rc::new(initial().expect("the catalogs"));
    let cluster = TestCluster::new();
    let (ranges, rows) = (cluster.seat(), initial.clone());
    let made = found_with(&cluster, &initial, move |_, step| {
        if step == HALFWAY {
            ranges.pass(TOO_LONG_MS);
            assert!(core(&ranges, &rows).found(&rows, ranges.clone(), Mute::new()).expect("made"));
        }
    });
    assert!(!made.expect("another one made it"));
    assert_made_once(&cluster, &initial);
}

/// A cluster whose start one node left in the middle of a step, so that it undid nothing, and whose nodes start again.
fn left_at(cut: u32, initial: &Initial) -> Rc<TestCluster> {
    let cluster = TestCluster::new();
    let fell = catch_unwind(AssertUnwindSafe(|| {
        found_with(&cluster, initial, move |_, step| {
            if step == cut {
                resume_unwind(Box::new(()));
            }
        })
    }));
    assert!(fell.is_err());
    cluster.restart();
    cluster
}

#[test]
fn a_cluster_left_before_its_first_rows_is_made() {
    let initial = initial().expect("the catalogs");
    let cluster = left_at(0, &initial);
    assert!(core(&cluster, &initial).found(&initial, cluster.clone(), Mute::new()).expect("made"));
    assert_made_once(&cluster, &initial);
}

#[test]
fn another_node_makes_the_cluster_that_one_left_halfway() {
    let initial = initial().expect("the catalogs");
    let cluster = left_at(HALFWAY, &initial);
    cluster.pass(TOO_LONG_MS);
    let other = cluster.seat();
    assert!(core(&other, &initial).found(&initial, other.clone(), Mute::new()).expect("made"));
    assert_made_once(&cluster, &initial);
}

#[test]
fn a_node_that_left_it_halfway_waits_for_its_own_transaction_to_be_abandoned() {
    let initial = initial().expect("the catalogs");
    let cluster = left_at(HALFWAY, &initial);
    assert!(core(&cluster, &initial).found(&initial, cluster.clone(), Mute::new()).expect("made"));
    assert_made_once(&cluster, &initial);
}
