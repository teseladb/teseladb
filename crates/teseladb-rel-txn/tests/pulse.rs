//! A transaction goes on while its session waits for a range, however long that takes, and what one that fell left is in
//! nobody's way (033 FR-004).

mod cluster;

use std::cell::RefCell;
use std::rc::Rc;

use cluster::{BORDER, TestCluster};
use teseladb_range::intents::{ABANDONED_AFTER_MS, TxnStatus};
use teseladb_range::rows::LockMode;
use teseladb_rel_core::error::SqlResult;
use teseladb_rel_txn::client::{Client, Mark, Put, Waits, Wants, Written};
use teseladb_rel_txn::port::Cluster;

/// Two keys of the first range and one of the second.
const A: &[u8] = b"\x01a";
const C: &[u8] = b"\x01c";
const B: &[u8] = b"\x01x";
const NOWAIT: Waits =
    Waits { block: false, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };
/// How long the range takes, and when somebody else comes meanwhile.
const LONG_MS: u64 = ABANDONED_AFTER_MS + 1_000;
const MEANWHILE_MS: u64 = ABANDONED_AFTER_MS + 500;

fn put(key: &[u8], v: &str) -> Put {
    let value = Some(v.as_bytes().to_vec());
    Put { key: key.to_vec(), value, wants: Wants::Any, mode: LockMode::Update }
}

fn write(t: &mut Client, puts: &[Put]) -> SqlResult<()> {
    match t.write(puts, &[], NOWAIT)? {
        Written::Done(_) => Ok(()),
        other => panic!("{other:?}"),
    }
}

/// What another session finds in a key.
fn seen(c: &Rc<TestCluster>, key: &[u8]) -> Option<String> {
    let mark = Mark::now(&**c, true).unwrap();
    let v = Client::new(c.seat()).get(&mark, None, &[key.to_vec()]).unwrap().remove(0)?;
    Some(String::from_utf8(v.bytes.to_vec()).unwrap())
}

/// Another session writes a key once the transactions that say nothing may be undone. Gives whether it was in its way.
fn rival(c: &Rc<TestCluster>, key: &'static [u8]) -> Rc<RefCell<Option<bool>>> {
    let blocked = Rc::new(RefCell::new(None));
    let (seat, found) = (c.seat(), blocked.clone());
    c.later(MEANWHILE_MS, move || {
        let mut rival = Client::new(seat);
        let written = rival.write(&[put(key, "rival")], &[], NOWAIT).unwrap();
        *found.borrow_mut() = Some(matches!(written, Written::Blocked { .. }));
        rival.abort().unwrap();
    });
    blocked
}

#[test]
fn a_transaction_goes_on_while_a_range_takes_long_to_answer_its_write() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &[put(A, "a")]).unwrap();
    let blocked = rival(&c, A);
    c.slow("write", LONG_MS);
    write(&mut t, &[put(B, "b")]).unwrap();
    assert_eq!(*blocked.borrow(), Some(true), "it goes on");
    t.commit(None, false).unwrap();
    assert_eq!((seen(&c, A), seen(&c, B)), (Some("a".into()), Some("b".into())));
}

#[test]
fn a_transaction_goes_on_while_a_range_takes_long_to_answer_its_read_or_its_commit() {
    let c = TestCluster::new();
    let mark = Mark::now(&*c, true).unwrap();
    for kind in ["get", "commit"] {
        let mut t = Client::new(c.seat());
        write(&mut t, &[put(A, kind)]).unwrap();
        let blocked = rival(&c, A);
        c.slow(kind, LONG_MS);
        t.get(&mark, None, &[B.to_vec()]).unwrap();
        t.commit(None, false).unwrap();
        assert_eq!(*blocked.borrow(), Some(true), "{kind}");
        assert_eq!(seen(&c, A), Some(kind.into()));
    }
}

/// Its record puts what it hears in the place of what it had: one that said what the session knew before would bring back
/// what was undone.
#[test]
fn what_was_undone_stays_so_while_a_range_takes_long_to_take_it_away() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &[put(A, "a")]).unwrap();
    t.orders.open();
    write(&mut t, &[put(A, "undone"), put(C, "undone")]).unwrap();
    c.slow("release", LONG_MS);
    c.heard();
    t.undo().unwrap();
    let beats = c.heard().iter().filter(|(kind, _)| *kind == "beat").count();
    assert!(beats > 1, "it said that it goes on while it waited: {beats}");
    let record = t.xid().unwrap();
    let id = teseladb_rel_txn::client::ids::txn_id(record);
    let undone = c.record(id).sql.unwrap().undone;
    assert_eq!(undone, *t.orders.undone());
    t.commit(None, false).unwrap();
    assert_eq!((seen(&c, A), seen(&c, C)), (Some("a".into()), None));
}

/// What says that it goes on was on its way when the client went back to its savepoint, and comes after it.
#[test]
fn what_says_late_that_it_goes_on_does_not_bring_back_what_was_undone() {
    let c = TestCluster::new();
    let seat = c.seat();
    let mut t = Client::new(seat.clone());
    write(&mut t, &[put(A, "a")]).unwrap();
    t.orders.open();
    write(&mut t, &[put(A, "undone"), put(C, "undone")]).unwrap();
    let late = seat.beat_late(ABANDONED_AFTER_MS);
    c.later(700, late);
    t.undo().unwrap();
    c.pass(1_000);
    let id = teseladb_rel_txn::client::ids::txn_id(t.xid().unwrap());
    assert_eq!(c.record(id).sql.unwrap().undone, *t.orders.undone());
}

/// What makes the record of one that has none was on its way when it committed: after a commit of one entry it would leave
/// a record of a transaction that never ends.
#[test]
fn a_commit_waits_for_the_record_that_is_on_its_way() {
    let c = TestCluster::new();
    let seat = c.seat();
    let mut t = Client::new(seat.clone());
    write(&mut t, &[put(A, "a")]).unwrap();
    let id = teseladb_rel_txn::client::ids::txn_id(t.xid().unwrap());
    let late = seat.beat_late(ABANDONED_AFTER_MS);
    c.later(700, late);
    t.commit(None, false).unwrap();
    c.pass(1_000);
    assert_eq!(c.record(id).status, TxnStatus::Committed);
    assert_eq!(seen(&c, A), Some("a".into()));
}

/// One request for each millisecond of silence would load the ranges that are already slow.
#[test]
fn it_says_so_once_a_second() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &[put(A, "a")]).unwrap();
    c.heard();
    c.slow("write", LONG_MS);
    write(&mut t, &[put(B, "b")]).unwrap();
    let beats = c.heard().iter().filter(|(kind, _)| *kind == "beat").count();
    assert!((4..=7).contains(&beats), "{beats}");
}

#[test]
fn an_interval_nobody_reads_is_cleared_of_what_one_that_fell_left() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &[put(A, "old"), put(B, "old")]).unwrap();
    t.commit(None, false).unwrap();
    let mut fell = Client::new(c.seat());
    let keys: Vec<Vec<u8>> = (0..500u32).map(|n| [A, &n.to_be_bytes()].concat()).collect();
    let puts: Vec<Put> = keys.iter().map(|k| put(k, "left")).chain([put(B, "left")]).collect();
    write(&mut fell, &puts).unwrap();
    c.leap(ABANDONED_AFTER_MS + 1);
    c.heard();
    c.clear((b"\x01", b"\x02")).unwrap();
    let asked = c.heard().len();
    assert!(asked < 30, "it does not ask for each key: {asked}");
    assert_eq!((seen(&c, A), seen(&c, &keys[7]), seen(&c, B)), (None, None, None));
    for range in [(&b"\x01"[..], BORDER), (BORDER, b"\x02")] {
        assert_eq!(c.keys(range), Vec::<Vec<u8>>::new());
    }
}

#[test]
fn an_interval_nobody_reads_is_not_cleared_under_one_that_goes_on() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, &[put(A, "a")]).unwrap();
    // What it wrote waits a second at most in the memory of the leader, where only who writes there finds it.
    c.pass(1_500);
    let ends = Rc::new(RefCell::new(t));
    let (other, beating) = (ends.clone(), c.clone());
    // It says that it goes on, and commits later.
    c.later(900, move || {
        other.borrow_mut().beat().unwrap();
        beating.later(900, move || other.borrow_mut().commit(None, false).unwrap());
    });
    c.clear((b"\x01", b"\x02")).unwrap();
    assert!(ends.borrow().xid_if_any().is_none(), "it waited for it");
    assert_eq!(seen(&c, A), None);
}
