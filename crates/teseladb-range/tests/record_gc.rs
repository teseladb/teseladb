//! The removal of transaction records no one needs any more (008, record GC): a record goes only
//! once it is final, its intervals are forgotten because every intent is resolved, and its last
//! activity is old enough; the reaper finds the intents of an interval it cannot list key by key
//! (one of a key longer than the record keeps) with `FindIntents`, range by range.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_range::host::{CONTINUES, FIND_BATCH, FIND_STRETCH, RangeError, Reply, TxnOp};
use teseladb_range::intents::{RecordOp, TxnRecord, TxnStatus, record_key};
use teseladb_range::push::{IntentKeys, intent_keys};
use txn_node::*;

fn record(r: Result<Reply, RangeError>) -> TxnRecord {
    match r {
        Ok(Reply::Record(rec)) => rec,
        other => panic!("no record: {other:?}"),
    }
}

fn begin(n: &mut Node, read_ts: Hlc) {
    let op = RecordOp::Begin { lsid: 5, txn_number: 1, read_ts };
    record(n.txn(TxnOp::EndTxn { txn: T1, op }));
}

#[test]
fn a_record_goes_once_final_resolved_and_old_enough() {
    let mut n = Node::new();
    let read_ts = n.write(A, b"v");
    begin(&mut n, read_ts);
    let forget = |before| TxnOp::ForgetRecord { txn: T1, before };
    assert_eq!(n.txn(forget(far())), Err(RangeError::WriteConflict), "running");
    let spans = vec![(A.to_vec(), B.to_vec())];
    let commit = RecordOp::Commit { ts: far(), spans };
    let done = record(n.txn(TxnOp::EndTxn { txn: T1, op: commit }));
    assert_eq!(done.status, TxnStatus::Committed);
    let after = Hlc { physical: done.commit_ts.physical + 1, logical: 0 };
    assert_eq!(n.txn(forget(after)), Err(RangeError::WriteConflict), "intervals left");
    let resolved = record(n.txn(TxnOp::EndTxn { txn: T1, op: RecordOp::Resolved }));
    assert!(resolved.spans.is_empty());
    assert_eq!(n.txn(forget(done.commit_ts)), Err(RangeError::WriteConflict), "too recent");
    let live = n.live();
    assert!(matches!(n.txn(forget(after)), Ok(Reply::Intents { .. })));
    assert_eq!(n.get(&record_key(T1)), None);
    assert_eq!(n.live(), live, "a record counts in no document's bytes");
    assert_eq!(n.txn(forget(after)), Err(RangeError::NoSuchTransaction), "gone");
}

/// A record is read without writing anything (the reaper looks for a session's next
/// transaction, 008 record GC).
#[test]
fn a_record_is_read_without_writing() {
    let mut n = Node::new();
    let read = TxnOp::ReadRecord { txn: T1 };
    assert_eq!(n.txn(read.clone()), Err(RangeError::NoSuchTransaction));
    assert_eq!(n.get(&record_key(T1)), None, "nothing written");
    let read_ts = n.write(A, b"v");
    begin(&mut n, read_ts);
    let rec = record(n.txn(read));
    assert_eq!((rec.txn, rec.lsid, rec.status), (T1, 5, TxnStatus::Pending));
}

#[test]
fn the_intents_of_an_interval_are_found_range_by_range() {
    let mut n = Node::new();
    let long: Vec<u8> = [b"\x01l".as_slice(), &[b'x'; 2_000]].concat();
    let longer = [long.as_slice(), b"y"].concat();
    let read_ts = n.write(A, b"v");
    let writes = [(long.as_slice(), put(b"1")), (longer.as_slice(), put(b"2")), (A, put(b"3"))];
    intents_mark(n.txn(intents(T1, read_ts, &writes)));
    intents_mark(n.txn(intents(T2, read_ts, &[(B, put(b"4"))])));
    let find = |start: &[u8], end: &[u8]| TxnOp::FindIntents {
        txn: T1,
        start: start.to_vec(),
        end: end.to_vec(),
    };
    let rows = |r: Result<Reply, RangeError>| match r {
        Ok(Reply::Batch(rows)) => rows,
        other => panic!("{other:?}"),
    };
    let found = rows(n.txn(find(b"\x01l", b"\x01m")));
    let keys: Vec<Vec<u8>> = found.iter().map(|(k, _)| k.clone()).collect();
    assert_eq!(keys, vec![long.clone(), longer.clone()]);
    assert!(rows(n.txn(find(b"\x01b", b"\x01c"))).is_empty(), "another transaction's");
    n.delete(b"\x01c");
    assert!(rows(n.txn(find(b"\x01c", b"\x01d"))).is_empty(), "a deletion is no intent");
    // Past the range's end: where to go on, once nothing is left here.
    let past = rows(n.txn(find(b"\x01m", b"\x05")));
    assert_eq!(past, vec![(END.to_vec(), (0, CONTINUES.to_vec()))]);
    assert_eq!(rows(n.txn(find(b"\x01", b"\x05"))).len(), 3, "the keys come first");
    // An interval without an end goes past the range's end too.
    assert_eq!(rows(n.txn(find(b"\x01m", b""))), past);
    // A key the transaction wrote twice is found once; the search stops at its limit.
    intents_mark(n.txn(intents(T1, read_ts, &[(A, put(b"5"))])));
    let lsm = n.host.lsm();
    let search = |span, limit| {
        let found = intent_keys(lsm, span, T1, (limit, FIND_STRETCH));
        found.expect("in memory").unwrap()
    };
    assert_eq!(search((A, B), FIND_BATCH), IntentKeys { keys: vec![A.to_vec()], goes_on: None });
    assert_eq!(search((b"\x01", b"\x02"), 1).keys, vec![A.to_vec()]);
}

/// A search looks at a stretch of versions and says where it goes on. One over a table of hundreds of thousands of rows
/// with nothing of its transaction went over all of them at every step, and began again at each block that it missed: a
/// core was busy 200 ms at a time for five minutes of a load (26-12-2026).
#[test]
fn a_search_of_a_long_interval_goes_by_stretches() {
    let mut n = Node::new();
    let key = |i: u8| [A, &[i][..]].concat();
    let mut read_ts = n.write(A, b"v");
    for i in 0..10 {
        read_ts = n.write(&key(i), b"v");
    }
    // Its transaction, which read after all that, wrote at the end of the interval.
    intents_mark(n.txn(intents(T1, read_ts, &[(key(9).as_slice(), put(b"1"))])));
    let lsm = n.host.lsm();
    let search = |start: &[u8], stretch| {
        let found = intent_keys(lsm, (start, END), T1, (FIND_BATCH, stretch));
        found.expect("in memory").unwrap()
    };
    // In one stretch it finds it.
    assert_eq!(search(START, 100), IntentKeys { keys: vec![key(9)], goes_on: None });
    // By stretches of four versions it says where it goes on, each time further, until it finds it.
    let (mut at, mut stretches) = (START.to_vec(), 0);
    let found = loop {
        let found = search(&at, 4);
        let Some(on) = found.goes_on.clone() else { break found };
        assert!(found.keys.is_empty() && on > at, "it goes on at {on:?} after {at:?}");
        (at, stretches) = (on, stretches + 1);
    };
    assert_eq!(found.keys, vec![key(9)]);
    assert!((2..=4).contains(&stretches), "{stretches} stretches");
    // What the range has fits in the stretch that it looks at: it answers that nothing is there.
    let find = TxnOp::FindIntents { txn: T2, start: START.to_vec(), end: END.to_vec() };
    assert_eq!(n.txn(find), Ok(Reply::Batch(Vec::new())));
}

/// Who asks the range is told where the search goes on inside it too, as when the interval goes past its end.
#[test]
fn a_range_says_where_a_search_goes_on_after_a_stretch() {
    let mut n = Node::new();
    let key = |i: usize| [A, &i.to_be_bytes()[..]].concat();
    for i in 0..FIND_STRETCH + 8 {
        n.write(&key(i), b"v");
    }
    let find = |start: Vec<u8>| TxnOp::FindIntents { txn: T1, start, end: END.to_vec() };
    let Ok(Reply::Batch(rows)) = n.txn(find(START.to_vec())) else { panic!("no rows") };
    let [(on, (_, mark))] = &rows[..] else { panic!("{} rows", rows.len()) };
    assert_eq!(mark.as_slice(), CONTINUES);
    assert!(*on > key(FIND_STRETCH - 2) && *on < key(FIND_STRETCH + 8), "{on:?}");
    assert_eq!(n.txn(find(on.clone())), Ok(Reply::Batch(Vec::new())), "nothing of it is left");
}
