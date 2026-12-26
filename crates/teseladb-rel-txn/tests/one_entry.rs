//! A transaction that has all it did in one range is one entry of its log (033 FR-004, `spec/tla/KeptWrites.tla`): what it
//! writes and locks waits in the memory of the leader, where everyone finds it as what is in the log.

mod cluster;

use std::rc::Rc;

use cluster::conn::{self, Conn};
use cluster::{BORDER, TestCluster};
use teseladb_range::rows::LockMode;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::states;
use teseladb_rel_store::kv::{Expect, KvSource, KvWrite, Span, WriteBatch};
use teseladb_rel_txn::client::{Client, Mark, Put, Waits, Wants, Written};

const NOWAIT: Waits =
    Waits { block: false, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };
const A: &[u8] = b"\x01a";
const B: &[u8] = b"\x01b";

fn far() -> Vec<u8> {
    [BORDER, b"far"].concat()
}

fn put(key: &[u8], v: &str) -> Put {
    let value = Some(v.as_bytes().to_vec());
    Put { key: key.to_vec(), value, wants: Wants::Any, mode: LockMode::NoKeyUpdate }
}

fn write(t: &mut Client, key: &[u8], v: &str) {
    assert!(matches!(t.write(&[put(key, v)], &[], NOWAIT).unwrap(), Written::Done(_)));
}

fn lock(t: &mut Client, key: &[u8]) -> bool {
    t.lock(&[key.to_vec()], LockMode::Update, NOWAIT).unwrap() == [true]
}

fn read(c: &Rc<TestCluster>, t: &mut Client, key: &[u8]) -> Option<String> {
    let found = t.get(&Mark::now(&**c, true).unwrap(), None, &[key.to_vec()]).unwrap().remove(0);
    found.map(|v| String::from_utf8(v.bytes.to_vec()).unwrap())
}

fn seen(c: &Rc<TestCluster>, key: &[u8]) -> Option<String> {
    read(c, &mut Client::new(c.seat()), key)
}

fn some(v: &str) -> Option<String> {
    Some(v.to_owned())
}

/// The entries that something costs, with those that nobody waits for.
fn entries(c: &Rc<TestCluster>, run: impl FnOnce()) -> u64 {
    let before = c.entries();
    run();
    c.pass(500);
    c.entries() - before
}

#[test]
fn what_is_of_one_range_is_one_entry() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    let cost = entries(&c, || {
        assert!(lock(&mut t, A));
        write(&mut t, A, "one");
        write(&mut t, B, "two");
        write(&mut t, A, "three");
        assert_eq!(read(&c, &mut t, A), some("three"));
        t.commit(None, false).unwrap();
    });
    assert_eq!(cost, 1);
    assert_eq!([A, B].map(|k| seen(&c, k)), [some("three"), some("two")]);
    // One that only locked, and one that does not wait for its commit.
    assert_eq!(entries(&c, || assert!(lock(&mut t, A) && t.commit(None, false).is_ok())), 1);
    write(&mut t, A, "four");
    assert_eq!(entries(&c, || t.commit(None, true).unwrap()), 1);
    assert_eq!(seen(&c, A), some("four"));
}

/// What is left of it in a range goes to its log at once, however many statements wrote it.
#[test]
fn what_is_of_two_ranges_is_two_entries_in_each_and_two_of_its_record() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    let cost = entries(&c, || {
        for v in ["one", "two"] {
            write(&mut t, A, v);
            write(&mut t, B, v);
            write(&mut t, &far(), v);
        }
        t.commit(None, false).unwrap();
    });
    assert_eq!(cost, 6);
    assert_eq!([A, &far()].map(|k| seen(&c, k)), [some("two"), some("two")]);
}

/// A node that is the only replica of its ranges commits what is of two of them with an entry in each one, all at one mark
/// (FR-022): nothing goes to their logs before, and the transaction has no record.
#[test]
fn what_is_of_two_ranges_of_one_node_is_an_entry_in_each() {
    let c = TestCluster::new();
    c.joins_commits();
    let mut t = Client::new(c.seat());
    let cost = entries(&c, || {
        for v in ["one", "two"] {
            write(&mut t, A, v);
            write(&mut t, B, v);
            write(&mut t, &far(), v);
        }
        t.commit(None, false).unwrap();
    });
    assert_eq!(cost, 2);
    assert_eq!([A, B, &far()].map(|k| seen(&c, k)), [some("two"), some("two"), some("two")]);
    // One that does not wait for its commit.
    write(&mut t, A, "three");
    write(&mut t, &far(), "three");
    assert_eq!(entries(&c, || t.commit(None, true).unwrap()), 2);
    assert_eq!([A, &far()].map(|k| seen(&c, k)), [some("three"), some("three")]);
    // Where it only locked a row, the range writes nothing, and the row is free afterwards.
    write(&mut t, A, "four");
    assert!(lock(&mut t, &far()));
    assert_eq!(entries(&c, || t.commit(None, false).unwrap()), 1);
    assert_eq!(seen(&c, A), some("four"));
    assert!(lock(&mut Client::new(c.seat()), &far()), "its lock went with the commit");
}

/// The answer to a commit of two ranges is lost: the transaction asks a range where it wrote what became of it.
#[test]
fn a_commit_of_two_ranges_without_an_answer_is_looked_for() {
    let c = TestCluster::new();
    c.joins_commits();
    let mut t = Client::new(c.seat());
    write(&mut t, A, "made");
    write(&mut t, &far(), "made");
    c.lose_commits((1, 0));
    t.commit(None, false).unwrap();
    assert_eq!([A, &far()].map(|k| seen(&c, k)), [some("made"), some("made")]);

    write(&mut t, A, "never sent");
    write(&mut t, &far(), "never sent");
    c.lose_commits((0, 1));
    assert_eq!(t.commit(None, false).unwrap_err().code, states::QUERY_CANCELED);
    t.abort().unwrap();
    assert_eq!([A, &far()].map(|k| seen(&c, k)), [some("made"), some("made")]);
}

#[test]
fn a_savepoint_undone_leaves_what_was_there() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    let cost = entries(&c, || {
        write(&mut t, A, "one");
        t.orders.open();
        write(&mut t, A, "two");
        t.orders.open();
        write(&mut t, A, "three");
        write(&mut t, B, "three");
        t.undo().unwrap();
        assert_eq!(read(&c, &mut t, A), some("two"));
        assert_eq!(read(&c, &mut t, B), None);
        t.undo().unwrap();
        assert_eq!(read(&c, &mut t, A), some("one"));
        assert!(lock(&mut Client::new(c.seat()), B), "its lock went with it");
        write(&mut t, A, "four");
        t.commit(None, false).unwrap();
    });
    // The other lock is the second one, from when it is long there.
    assert!(cost <= 2, "{cost}");
    assert_eq!(seen(&c, A), some("four"));
}

/// All the rows of an interval, `limit` at a time.
fn pages(t: &mut Client, mark: &Mark, seen: Option<u32>, limit: usize, back: bool) -> Vec<String> {
    let (mut from, mut to) = (b"\x01".to_vec(), b"\x01z".to_vec());
    let mut out = Vec::new();
    loop {
        let (rows, next) = t.scan(mark, seen, (&from, &to), limit, back).unwrap();
        assert!(rows.len() <= limit, "{}", rows.len());
        out.extend(rows.into_iter().map(|(_, v)| String::from_utf8(v.bytes.to_vec()).unwrap()));
        match next {
            Some(next) if back => to = next,
            Some(next) => from = next,
            None => return out,
        }
    }
}

#[test]
fn a_read_in_the_order_of_the_keys_finds_what_it_wrote() {
    let c = TestCluster::new();
    let mut old = Client::new(c.seat());
    for k in ["b", "d", "e", "g"] {
        write(&mut old, format!("\x01{k}").as_bytes(), k);
    }
    old.commit(None, false).unwrap();
    let mut t = Client::new(c.seat());
    let below = t.orders.last();
    t.orders.open();
    for (k, v) in [("a", "a new"), ("c", "c new"), ("e", "e new"), ("h", "h new"), ("i", "i new")] {
        write(&mut t, format!("\x01{k}").as_bytes(), v);
    }
    let gone = Put { value: None, ..put(b"\x01d", "") };
    assert!(matches!(t.write(&[gone], &[], NOWAIT).unwrap(), Written::Done(_)));
    let mark = Mark::now(&*c, true).unwrap();
    let before = c.entries();
    let mut all = ["a new", "b", "c new", "e new", "g", "h new", "i new"];
    for limit in [1, 2, 3, 100] {
        assert_eq!(pages(&mut t, &mark, None, limit, false), all, "{limit}");
        assert_eq!(pages(&mut t, &mark, Some(below), limit, false), ["b", "d", "e", "g"]);
    }
    all.reverse();
    for limit in [1, 2, 3, 100] {
        assert_eq!(pages(&mut t, &mark, None, limit, true), all, "{limit}");
    }
    let (rows, _) = t.latest((A, b"\x01d"), 10, false).unwrap();
    assert_eq!(
        rows.iter().map(|(_, v)| &v.bytes[..]).collect::<Vec<_>>(),
        [&b"a new"[..], b"b", b"c new"]
    );
    assert_eq!(c.entries(), before, "it is read where it is");
    t.commit(None, false).unwrap();
    assert_eq!(c.entries(), before + 1);
    all.reverse();
    assert_eq!(pages(&mut old, &Mark::now(&*c, true).unwrap(), None, 2, false), all);
}

#[test]
fn whoever_waits_finds_that_it_ended() {
    let c = TestCluster::new();
    for commit in [true, false] {
        let mut t = Client::new(c.seat());
        let xid = t.xid().unwrap();
        write(&mut t, A, "one");
        let mut other = Client::new(c.seat());
        assert!(!lock(&mut other, A));
        assert!(!other.wait_for(xid, NOWAIT).unwrap());
        assert_eq!(other.outcome(xid).unwrap(), None);
        match commit {
            true => t.commit(None, false).unwrap(),
            false => t.abort().unwrap(),
        }
        assert!(other.wait_for(xid, NOWAIT).unwrap());
        assert_eq!(other.outcome(xid).unwrap(), Some(commit));
        assert!(lock(&mut other, A), "nothing of it is left");
        other.abort().unwrap();
    }
}

/// Whoever finds a key taken looks at who has it, and only undoes one that has been silent for too long.
#[test]
fn a_key_that_another_has_costs_no_entry() {
    let c = TestCluster::new();
    let (mut t, mut other) = (Client::new(c.seat()), Client::new(c.seat()));
    write(&mut t, A, "one");
    let before = c.entries();
    for _ in 0..3 {
        assert!(!lock(&mut other, A));
    }
    assert_eq!(c.entries(), before);
    t.commit(None, false).unwrap();
    assert_eq!(c.entries(), before + 1);
}

/// The keys of the first range as a plan counts them, or as who has to be right does.
fn size(c: &mut Conn, exactly: bool) -> u64 {
    let span = Span { start: A.to_vec(), end: BORDER.to_vec() };
    c.statement(|txns, s, _| {
        let kv = txns.kv(s).unwrap();
        let mut kv = kv.borrow_mut();
        if exactly { kv.stats(&span) } else { kv.about(&span) }.unwrap().keys
    })
}

fn change(c: &mut Conn, key: &[u8], value: Option<&str>, expect: Expect) {
    let done = c.statement(|txns, s, at| {
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(key.to_vec(), value.map(|v| v.as_bytes().to_vec()), expect);
        txns.kv(s).unwrap().borrow_mut().write(batch).unwrap()
    });
    assert!(matches!(done, KvWrite::Done(_)), "{done:?}");
}

/// The nodes that lead a table are known without asking its ranges anything: a statement asks for them each time it is planned.
#[test]
fn who_leads_a_table_costs_no_request() {
    let (mut one, _, cluster) = conn::two();
    one.begin(Isolation::ReadCommitted);
    change(&mut one, B, Some("new"), Expect::Any);
    cluster.take_requests();
    let span = Span { start: A.to_vec(), end: BORDER.to_vec() };
    let (leaders, held) = one.statement(|txns, s, _| {
        let kv = txns.kv(s).unwrap();
        let leaders = kv.borrow_mut().leaders(&span).unwrap();
        assert!(cluster.take_requests().is_empty());
        (leaders, kv.borrow_mut().about(&span).unwrap().leaders)
    });
    assert_eq!(leaders, held);
    assert!(!cluster.take_requests().is_empty());
}

/// The size of a table that a plan is made with has what the transaction did, which is not a reason to write it.
#[test]
fn the_size_for_a_plan_counts_what_is_in_memory() {
    let (mut one, _, cluster) = conn::two();
    one.begin(Isolation::ReadCommitted);
    change(&mut one, B, Some("old"), Expect::Any);
    one.commit().unwrap();
    one.begin(Isolation::ReadCommitted);
    cluster.pass(500);
    let before = cluster.entries();
    let there = size(&mut one, false);
    change(&mut one, B, Some("again"), Expect::Any);
    change(&mut one, b"\x01c", Some("new"), Expect::Absent);
    change(&mut one, b"\x01d", Some("new"), Expect::Absent);
    assert_eq!(size(&mut one, false), there + 2);
    change(&mut one, B, None, Expect::Any);
    assert_eq!(size(&mut one, false), there + 1);
    assert_eq!(cluster.entries(), before);
    // One that has to be right looks at what is there.
    assert_eq!(size(&mut one, true), there + 1);
    assert_eq!(size(&mut one, false), there + 1);
    one.commit().unwrap();
    one.begin(Isolation::ReadCommitted);
    assert_eq!(size(&mut one, false), there + 1);
}

/// The answer to the commit is lost: the transaction says what became of it, and never that it was undone when it was not.
#[test]
fn a_commit_without_an_answer_is_looked_for() {
    let c = TestCluster::new();
    let mut t = Client::new(c.seat());
    write(&mut t, A, "made");
    c.lose_commits((1, 0));
    t.commit(None, false).unwrap();
    assert_eq!(seen(&c, A), some("made"));

    write(&mut t, A, "never sent");
    c.lose_commits((0, 1));
    assert_eq!(t.commit(None, false).unwrap_err().code, states::QUERY_CANCELED);
    t.abort().unwrap();
    assert_eq!(seen(&c, A), some("made"));

    // Nobody can tell: neither of the two is said.
    write(&mut t, A, "unknown");
    c.go_deaf();
    let e = t.commit(None, false).unwrap_err();
    assert_eq!(e.code, states::TRANSACTION_RESOLUTION_UNKNOWN);
}

/// Who changes something that others must see before it commits, whoever leads its range, puts it in the log first: the
/// others see it in the memory of the leader too, but it goes with him.
#[test]
fn what_others_must_see_before_the_commit_goes_to_the_log_when_asked() {
    let c = TestCluster::new();
    let (mut t, mut other) = (Client::new(c.seat()), Client::new(c.seat()));
    let mut writing = |t: &Client| {
        let (rows, _) = other.latest((A, &[A, &[0]].concat()), 1, true).unwrap();
        let by: Vec<_> = rows.into_iter().map(|(_, v)| v.pending).collect();
        assert_eq!(by, [t.xid_if_any()]);
    };
    assert_eq!(entries(&c, || write(&mut t, A, "new")), 0);
    writing(&t);
    assert_eq!(entries(&c, || t.land_for_others().unwrap()), 2, "what it wrote and its record");
    writing(&t);
    t.commit(None, false).unwrap();
    assert_eq!(seen(&c, A), some("new"));
}
