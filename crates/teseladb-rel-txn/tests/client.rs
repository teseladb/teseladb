//! The transactions over the leaders of the ranges (033 FR-001 to FR-004, FR-009).

mod cluster;

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use cluster::TestCluster;
use teseladb_hlc::Hlc;
use teseladb_range::rows::LockMode;
use teseladb_rel_core::states;
use teseladb_rel_txn::client::{Client, Mark, Name, Put, Waits, Wants, Written};
use teseladb_rel_txn::port::Cluster;

/// One key in each range.
const A: &[u8] = b"\x01a";
const B: &[u8] = b"\x01x";
const WAIT: Waits =
    Waits { block: true, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };
const NOWAIT: Waits = Waits { block: false, ..WAIT };

fn put(key: &[u8], v: &str) -> Put {
    let value = Some(v.as_bytes().to_vec());
    Put { key: key.to_vec(), value, wants: Wants::Any, mode: LockMode::Update }
}

fn client(c: &Rc<TestCluster>) -> Client {
    Client::new(c.seat())
}

fn write(t: &mut Client, puts: &[Put]) -> Name {
    match t.write(puts, &[], WAIT).unwrap() {
        Written::Done(name) => name,
        other => panic!("{other:?}"),
    }
}

/// What a transaction sees at a mark, with its own writes.
fn read(t: &mut Client, mark: &Mark, key: &[u8]) -> Option<String> {
    let v = t.get(mark, None, &[key.to_vec()]).unwrap().remove(0)?;
    Some(String::from_utf8(v.bytes.to_vec()).unwrap())
}

fn now(c: &Rc<TestCluster>) -> Rc<Mark> {
    Mark::now(&**c, true).unwrap()
}

fn some(v: &str) -> Option<String> {
    Some(v.to_string())
}

fn seeded() -> Rc<TestCluster> {
    let c = TestCluster::new();
    let mut t = client(&c);
    write(&mut t, &[put(A, "a0"), put(B, "b0")]);
    t.commit(None, false).unwrap();
    c
}

/// The versions of both ranges above a mark, each with its value, and whether they go up to the other one.
fn history(c: &Rc<TestCluster>, from: Hlc, to: Hlc) -> (Vec<(Vec<u8>, Option<String>)>, bool) {
    let history = c.history((A, b"\x01z"), from, to).unwrap();
    let value = |v: (u8, Vec<u8>)| String::from_utf8(v.1[Name::LEN..].to_vec()).unwrap();
    (
        history.rows.into_iter().map(|r| (r.key, r.value.map(value))).collect(),
        history.resolved == to,
    )
}

#[test]
fn the_history_has_every_version_and_stops_below_who_may_still_commit() {
    let c = seeded();
    let from = c.now();
    let mut t = client(&c);
    write(&mut t, &[put(A, "a1"), put(B, "b1")]);
    t.commit(None, false).unwrap();
    let mut t = client(&c);
    write(&mut t, &[put(A, "a2"), Put { value: None, ..put(B, "") }]);
    t.commit(None, false).unwrap();
    let to = c.now();
    let (a, b) = (A.to_vec(), B.to_vec());
    let all =
        vec![(a.clone(), some("a2")), (a, some("a1")), (b.clone(), None), (b.clone(), some("b1"))];
    assert_eq!(history(&c, from, to), (all, true));

    let mut open = client(&c);
    write(&mut open, &[put(B, "b3")]);
    let mut t = client(&c);
    write(&mut t, &[put(A, "a3")]);
    t.commit(None, false).unwrap();
    let last = c.now();
    // What is only in the memory of a leader commits above whoever read the history.
    assert_eq!(history(&c, to, last), (vec![(A.to_vec(), some("a3"))], true));
    open.commit(None, false).unwrap();
    let to = last;
    let last = c.now();
    assert_eq!(history(&c, to, last), (vec![(b.clone(), some("b3"))], true));
    // What is in the log may commit at its mark or above.
    let mut open = client(&c);
    write(&mut open, &[put(B, "b4")]);
    open.land_for_others().unwrap();
    let mut t = client(&c);
    write(&mut t, &[put(A, "a4")]);
    t.commit(None, false).unwrap();
    let (to, last) = (last, c.now());
    assert_eq!(history(&c, to, last), (vec![], false));
    open.commit(None, false).unwrap();
    let last = c.now();
    let both = vec![(A.to_vec(), some("a4")), (b, some("b4"))];
    assert_eq!(history(&c, to, last), (both, true));
}

#[test]
fn a_commit_over_two_ranges_is_seen_whole() {
    let c = seeded();
    let before = now(&c);
    let (mut writer, mut reader) = (client(&c), client(&c));
    write(&mut writer, &[put(B, "b1"), put(A, "a1")]);
    let during = now(&c);
    assert_eq!(read(&mut reader, &during, A), some("a0"));
    assert_eq!(read(&mut writer, &during, B), some("b1"));
    writer.commit(None, false).unwrap();
    // The marks of before go on seeing what they saw.
    for mark in [&before, &during] {
        let seen = [A, B].map(|k| read(&mut reader, mark, k));
        assert_eq!(seen, [some("a0"), some("b0")]);
    }
    let after = now(&c);
    assert_eq!([A, B].map(|k| read(&mut reader, &after, k)), [some("a1"), some("b1")]);
}

#[test]
fn going_back_to_a_savepoint_finds_what_was_there() {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(A, "one")]);
    t.orders.open();
    write(&mut t, &[put(A, "two"), put(B, "two")]);
    t.undo().unwrap();
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut t, &mark, k)), [some("one"), some("b0")]);
    // The lock of the other key went with it.
    let mut other = client(&c);
    assert_eq!(
        other.lock(&[A.to_vec(), B.to_vec()], LockMode::Update, NOWAIT).unwrap(),
        [false, true]
    );
    other.abort().unwrap();
    t.commit(None, false).unwrap();
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut other, &mark, k)), [some("one"), some("b0")]);
}

#[test]
fn a_command_does_not_see_its_own_writes() {
    let c = seeded();
    let mut t = client(&c);
    let mark = now(&c);
    write(&mut t, &[put(A, "one")]);
    let seen = |t: &mut Client| {
        let below = Some(t.orders.seen());
        t.get(&mark, below, &[A.to_vec()]).unwrap().remove(0).unwrap().bytes
    };
    assert_eq!(*seen(&mut t), *b"a0");
    t.orders.advance();
    assert_eq!(*seen(&mut t), *b"one");
}

#[test]
fn a_batch_refused_in_one_range_leaves_nothing_in_the_other() {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(A, "mine")]);
    let puts = [put(A, "x"), Put { wants: Wants::Absent, ..put(B, "x") }];
    let Written::Exists { at, value } = t.write(&puts, &[], WAIT).unwrap() else { panic!() };
    assert_eq!((at, &*value.bytes), (1, &b"b0"[..]));
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut t, &mark, k)), [some("mine"), some("b0")]);
    t.commit(None, false).unwrap();
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut t, &mark, k)), [some("mine"), some("b0")]);
}

#[test]
fn a_batch_refused_in_two_ranges_says_the_first_of_whoever_wrote_it() {
    let c = seeded();
    let absent = |key| Put { wants: Wants::Absent, ..put(key, "x") };
    for (keys, found) in [([A, B], "a0"), ([B, A], "b0")] {
        let mut t = client(&c);
        let Written::Exists { at, value } = t.write(&keys.map(absent), &[], WAIT).unwrap() else {
            panic!()
        };
        assert_eq!((at, &value.bytes[..]), (0, found.as_bytes()));
        t.abort().unwrap();
    }
}

#[test]
fn a_write_over_a_row_that_changed_says_so() {
    let c = seeded();
    let (mut first, mut second) = (client(&c), client(&c));
    let mark = now(&c);
    let name = second.get(&mark, None, &[A.to_vec()]).unwrap().remove(0).unwrap().name;
    let new = write(&mut first, &[put(A, "a1")]);
    assert_eq!(new.xid(), first.xid().unwrap());
    let update = [Put { wants: Wants::Name(name), ..put(A, "a2") }];
    assert_eq!(second.write(&update, &[], NOWAIT).unwrap(), Written::Blocked { at: 0 });
    first.commit(None, false).unwrap();
    let Written::Changed { value, own, .. } = second.write(&update, &[], WAIT).unwrap() else {
        panic!()
    };
    let value = value.unwrap();
    assert_eq!((&*value.bytes, value.name, own), (&b"a1"[..], new, false));
    let update = Put { wants: Wants::Name(new), ..put(A, "a2") };
    write(&mut second, &[update]);
    second.commit(None, false).unwrap();
}

#[test]
fn a_weak_write_leaves_the_value_of_who_committed_and_was_not_released() {
    for waits in [WAIT, NOWAIT] {
        let c = seeded();
        let (mut first, mut second) = (client(&c), client(&c));
        let name = second.get(&now(&c), None, &[A.to_vec()]).unwrap().remove(0).unwrap().name;
        let new = write(&mut first, &[Put { mode: LockMode::NoKeyUpdate, ..put(A, "a1") }]);
        c.keep_posts();
        first.commit(None, false).unwrap();
        let weak = Put { mode: LockMode::KeyShare, wants: Wants::Name(name), ..put(A, "lost") };
        let written = second.write(&[weak], &[], waits).unwrap();
        let Written::Changed { value: Some(value), own: false, .. } = written else {
            panic!("{written:?}")
        };
        assert_eq!((&*value.bytes, value.name), (&b"a1"[..], new));
        second.abort().unwrap();
        c.let_go();
        assert_eq!(read(&mut client(&c), &now(&c), A), some("a1"));
    }
}

/// While the one that writes the key goes on, a weak write waits for it too, and does not spin.
#[test]
fn a_weak_write_waits_for_who_is_writing() {
    let c = seeded();
    let (mut first, mut second) = (client(&c), client(&c));
    write(&mut first, &[Put { mode: LockMode::NoKeyUpdate, ..put(A, "a1") }]);
    let weak = [Put { mode: LockMode::KeyShare, ..put(A, "a2") }];
    assert_eq!(second.write(&weak, &[], NOWAIT).unwrap(), Written::Blocked { at: 0 });
    c.later(200, move || first.commit(None, false).unwrap());
    let written = second.write(&weak, &[], WAIT).unwrap();
    assert!(matches!(written, Written::Done(_)), "{written:?}");
    second.commit(None, false).unwrap();
    assert_eq!(read(&mut client(&c), &now(&c), A), some("a2"));
}

#[test]
fn a_wait_ends_at_lock_timeout() {
    let c = seeded();
    let (mut first, mut second) = (client(&c), client(&c));
    write(&mut first, &[put(A, "a1")]);
    let began = c.now().physical;
    let waits = Waits { lock_timeout_ms: 300, ..WAIT };
    let e = second.write(&[put(A, "a2")], &[], waits).unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (states::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout")
    );
    let waited = c.now().physical - began;
    assert!((300..600).contains(&waited), "{waited}");
    // The one that gave up is no longer before those that come later.
    first.abort().unwrap();
    let mut third = client(&c);
    let written = third.write(&[put(A, "a3")], &[], NOWAIT).unwrap();
    assert!(matches!(written, Written::Done(_)), "{written:?}");
}

#[test]
fn a_transaction_that_says_nothing_is_undone_by_who_waits_for_it() {
    let c = seeded();
    let (mut gone, mut next) = (client(&c), client(&c));
    write(&mut gone, &[put(A, "lost"), put(B, "lost")]);
    write(&mut next, &[put(A, "a1")]);
    next.commit(None, false).unwrap();
    let e = gone.commit(None, false).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
    gone.abort().unwrap();
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut next, &mark, k)), [some("a1"), some("b0")]);
}

/// `simple-write-skew`: each one reads what the other writes.
#[test]
fn of_two_that_read_what_the_other_writes_only_one_commits() {
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    let (m1, m2) = (now(&c), now(&c));
    read(&mut one, &m1, A);
    read(&mut two, &m2, B);
    write(&mut one, &[put(B, "one")]);
    write(&mut two, &[put(A, "two")]);
    one.commit(Some(&m1), false).unwrap();
    let e = two.commit(Some(&m2), false).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
    assert_eq!(
        e.message,
        "could not serialize access due to read/write dependencies among transactions"
    );
    two.abort().unwrap();
    // On its own it can.
    let mark = now(&c);
    read(&mut two, &mark, B);
    write(&mut two, &[put(A, "two")]);
    two.commit(Some(&mark), false).unwrap();
}

/// The keys of a load, those of a batch after those of another one.
fn load() -> Vec<Vec<Vec<u8>>> {
    let key = |at: &[u8], batch: u8, i: u8| [at, &[batch, i]].concat();
    let batch = |b: u8| (0..100).flat_map(|i| [key(A, b, i), key(B, b, i)]).collect();
    (0..4).map(batch).collect()
}

fn puts(keys: &[Vec<u8>], v: &str) -> Vec<Put> {
    keys.iter().map(|k| put(k, v)).collect()
}

/// A load whose node fell before its end, which nobody undid yet, and its transaction.
fn fallen_load(c: &Rc<TestCluster>) -> Client {
    let mut fallen = client(c);
    for keys in load() {
        write(&mut fallen, &puts(&keys, "fallen"));
    }
    c.pass(6_000);
    fallen
}

/// What an operation may ask of the ranges for each batch: far less than one request for each of its 200 keys.
const FEW: usize = 12;

/// The rows of a small table that many are writing: `SHARED` keys of the first range, one of each writer, all of them open.
const SHARED: usize = 40;

fn shared(c: &Rc<TestCluster>) -> (Vec<Vec<u8>>, Vec<Client>) {
    let keys: Vec<Vec<u8>> = (0..SHARED).map(|i| format!("\x01k{i:02}").into_bytes()).collect();
    let mut t = client(c);
    write(&mut t, &puts(&keys, "old"));
    t.commit(None, false).unwrap();
    let written = keys.iter().map(|key| {
        let mut t = client(c);
        write(&mut t, &puts(std::slice::from_ref(key), "new"));
        // A reader only finds what is in the log.
        t.land_for_others().unwrap();
        t
    });
    let writers = written.collect();
    (keys, writers)
}

/// A reader that finds what many are writing asks about all of them at once and reads again once. It read from the start
/// for each one of them: 256 sessions over a table of 16 rows took 350,000 entries of the store for each transaction.
#[test]
fn a_reader_asks_at_once_about_all_who_are_writing_what_it_reads() {
    let c = seeded();
    let (keys, _writers) = shared(&c);
    for backward in [false, true] {
        let (mut t, mark) = (client(&c), now(&c));
        c.reads();
        let (rows, _) = t.scan(&mark, None, (b"\x01k", b"\x01l"), 1_000, backward).unwrap();
        assert_eq!(rows.len(), SHARED);
        assert!(rows.iter().all(|(_, v)| *v.bytes == *b"old"));
        let reads = c.reads().len();
        assert!(reads <= 3, "{reads} reads, backward: {backward}");
        // It knows them all for this mark.
        let asked = c.asked();
        assert!(t.get(&mark, None, &keys).unwrap().iter().all(Option::is_some));
        assert_eq!((c.asked() - asked, c.reads().len()), (0, 1));
    }
    let (mut t, mark) = (client(&c), now(&c));
    c.reads();
    assert!(t.get(&mark, None, &keys).unwrap().iter().all(Option::is_some));
    assert_eq!(c.reads().len(), 2, "by its keys too");
}

/// Those a reader finds together ended each in its way: with its record, undone, or not yet, and one more while the reader
/// was at it, with one entry and no record. Each row is what its own writer left.
#[test]
fn those_a_reader_finds_together_ended_each_in_its_way() {
    let c = seeded();
    let (keys, mut writers) = shared(&c);
    let [made, undone, open, there] = [3, 11, 19, 27];
    // What the last one writes stays in the memory of the leader.
    writers[there].abort().unwrap();
    writers[there] = client(&c);
    write(&mut writers[there], &puts(&keys[there..=there], "new"));
    let numbers = [made, undone, open, there].map(|i| writers[i].xid().unwrap());
    let before = now(&c);
    // What the others left stays in their keys, whatever became of them.
    c.keep_posts();
    writers[made].commit(None, false).unwrap();
    writers[undone].abort().unwrap();
    let entries = c.entries();
    writers[there].commit(None, false).unwrap();
    assert_eq!(c.entries() - entries, 1);

    let (mut t, mark) = (client(&c), now(&c));
    c.reads();
    let (rows, _) = t.scan(&mark, None, (b"\x01k", b"\x01l"), 1_000, false).unwrap();
    assert!(c.reads().len() <= 3);
    let new: Vec<usize> = (0..SHARED).filter(|i| *rows[*i].1.bytes == *b"new").collect();
    assert_eq!((rows.len(), new), (SHARED, vec![made, there]));
    let found = t.get(&mark, None, &keys).unwrap();
    let new: Vec<usize> =
        (0..SHARED).filter(|i| *found[*i].as_ref().unwrap().bytes == *b"new").collect();
    assert_eq!(new, [made, there]);
    let ends = numbers.map(|xid| t.outcome(xid).unwrap());
    assert_eq!(ends, [Some(true), Some(false), None, Some(true)]);

    // Who took its snapshot before all that sees none of it.
    let (rows, _) = client(&c).scan(&before, None, (b"\x01k", b"\x01l"), 1_000, false).unwrap();
    assert!(rows.len() == SHARED && rows.iter().all(|(_, v)| *v.bytes == *b"old"));
    c.let_go();
}

/// Of those a reader asks about, one had committed at or below its mark and another one above it, but maybe before the
/// read began: the mark moves up, and what it reads is of the new one alone, also of those it had asked about before.
#[test]
fn a_mark_that_moves_while_a_reader_asks_leaves_nothing_of_the_one_before() {
    let c = seeded();
    let (keys, mut writers) = shared(&c);
    let (mut t, mark) = (client(&c), now(&c));
    let read = |t: &mut Client| {
        let (rows, _) = t.scan(&mark, None, (b"\x01k", b"\x01l"), 1_000, false).unwrap();
        let new = rows.iter().zip(&keys).filter(|((key, v), k)| {
            assert_eq!(key, *k);
            *v.bytes == *b"new"
        });
        new.count()
    };
    assert_eq!(read(&mut t), 0);
    // It ends after the first read, and the mark goes above it.
    let before = mark.ts();
    writers[7].commit(None, false).unwrap();
    writers[30].commit(None, false).unwrap();
    let up = now(&c);
    let (rows, _) = t.scan(&up, None, (b"\x01k", b"\x01l"), 1_000, false).unwrap();
    assert!(up.ts() > before);
    let new: Vec<usize> = (0..SHARED).filter(|i| *rows[*i].1.bytes == *b"new").collect();
    assert_eq!(new, [7, 30]);
    // One that was only pushed above the first mark commits below the second one if nobody pushes it again.
    writers[8].commit(None, false).unwrap();
    let (rows, _) = t.scan(&up, None, (b"\x01k", b"\x01l"), 1_000, false).unwrap();
    let new: Vec<usize> = (0..SHARED).filter(|i| *rows[*i].1.bytes == *b"new").collect();
    assert_eq!(new, [7, 30], "it was pushed above the second mark");
}

/// A load done again over the same keys as one that fell: what that one left in a batch goes at once, and not a key each
/// time that the whole batch is sent.
#[test]
fn a_load_over_what_one_that_fell_left_asks_a_few_times_for_each_batch() {
    for waits in [WAIT, NOWAIT] {
        let c = seeded();
        let mut fallen = fallen_load(&c);
        let mut t = client(&c);
        for keys in load() {
            let before = c.asked();
            let done = t.write(&puts(&keys, "whole"), &[], waits).unwrap();
            assert!(matches!(done, Written::Done(_)), "{done:?}");
            assert!(c.asked() - before <= FEW, "{} requests", c.asked() - before);
        }
        t.commit(None, false).unwrap();
        let (mut reader, mark) = (client(&c), now(&c));
        assert!(load().concat().iter().all(|k| read(&mut reader, &mark, k) == some("whole")));
        assert!(fallen.commit(None, false).is_err());
    }
}

/// Who locks rows over what one that fell left holds them all, also without waiting.
#[test]
fn locks_over_what_one_that_fell_left_ask_a_few_times_for_each_batch() {
    for waits in [WAIT, NOWAIT] {
        let c = seeded();
        let _fallen = fallen_load(&c);
        let mut t = client(&c);
        for keys in load() {
            let before = c.asked();
            let got = t.lock(&keys, LockMode::Update, waits).unwrap();
            assert!(got.iter().all(|held| *held));
            assert!(c.asked() - before <= FEW, "{} requests", c.asked() - before);
        }
    }
}

/// A reader asks once what became of the one that fell, and goes past all that it left.
#[test]
fn a_reader_asks_once_about_one_that_fell() {
    let c = seeded();
    let _fallen = fallen_load(&c);
    let (mut t, mark, before) = (client(&c), now(&c), c.asked());
    let (rows, _) = t.scan(&mark, None, (b"\x01", b"\x01z"), 1_000, false).unwrap();
    assert_eq!(rows.len(), 1);
    for keys in load() {
        assert!(t.get(&mark, None, &keys).unwrap().iter().all(Option::is_none));
    }
    assert!(c.asked() - before <= FEW, "{} requests", c.asked() - before);
}

/// The entries of a row in two unique indexes, each in a range: the one of the first index is in the last range.
fn entries(v: &str) -> [Put; 2] {
    [b"\x01x1", b"\x01b1"].map(|k| Put { wants: Wants::Absent, ..put(k, v) })
}

/// Two sessions put the same row, and the second got to the range of the first index before. The other one waits there
/// without anything of what comes after in its row, so nobody waits for it, and then finds the row.
#[test]
fn who_waits_for_a_key_has_nothing_of_what_comes_after_it() {
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    let [first, second] = entries("two");
    assert!(matches!(two.write(&[first], &[], WAIT).unwrap(), Written::Done(_)));
    c.later(50, move || {
        assert!(matches!(two.write(&[second], &[], WAIT).unwrap(), Written::Done(_)));
        two.commit(None, false).unwrap();
    });
    let got = one.write(&entries("one"), &[], WAIT).unwrap();
    assert!(matches!(got, Written::Exists { at: 0, .. }), "{got:?}");
    one.commit(None, false).unwrap();
    let (mut reader, mark) = (client(&c), now(&c));
    assert!(entries("").iter().all(|p| read(&mut reader, &mark, &p.key) == some("two")));
}

/// Who waits for a key goes on holding what comes before it in its row.
#[test]
fn who_waits_for_a_key_keeps_what_comes_before_it() {
    let c = seeded();
    let (mut one, mut two, mut three) = (client(&c), client(&c), client(&c));
    let [first, second] = entries("two");
    let last = put(b"\x01c1", "one");
    write(&mut two, &[second]);
    let looked = Rc::new(Cell::new(0));
    let seen = looked.clone();
    c.later(50, move || {
        let got = three.write(&[first, put(b"\x01c1", "three")], &[], NOWAIT).unwrap();
        assert!(matches!(got, Written::Blocked { at: 0 }), "{got:?}");
        seen.set(1);
        two.abort().unwrap();
    });
    let puts = [&entries("one")[..], &[last]].concat();
    write(&mut one, &puts);
    assert_eq!(looked.get(), 1);
    one.commit(None, false).unwrap();
    let (mut reader, mark) = (client(&c), now(&c));
    assert!(puts.iter().all(|p| read(&mut reader, &mark, &p.key) == some("one")));
}

/// A row that was there, in the first range, and what a session that has to wait writes: the key of another one, in the
/// last range, and then others that it can write.
const OLD: &[u8] = b"\x01c1";

fn seeded_row() -> (Rc<TestCluster>, Vec<Put>) {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(OLD, "old")]);
    t.commit(None, false).unwrap();
    (c, [&entries("one")[..], &[put(OLD, "one")]].concat())
}

/// Nobody takes for good what a batch undid and is still in its keys: a reader sees what was there, and who writes finds
/// the keys held. Once it is taken away they are free for others while the batch waits.
#[test]
fn what_a_batch_undid_does_not_count_before_it_is_taken_away() {
    let (c, puts) = seeded_row();
    let (mut one, mut two, mut three) = (client(&c), client(&c), client(&c));
    let [first, second] = entries("two");
    write(&mut two, &[first]);
    let looked = Rc::new(Cell::new(0));
    let (seen, node) = (looked.clone(), c.clone());
    c.at_undo(move || {
        let (mut reader, mark) = (client(&node), now(&node));
        assert_eq!(read(&mut reader, &mark, &second.key), None);
        assert_eq!(read(&mut reader, &mark, OLD), some("old"));
        for p in [second, put(OLD, "other")] {
            let got = client(&node).write(&[p], &[], NOWAIT).unwrap();
            assert!(matches!(got, Written::Blocked { at: 0 }), "{got:?}");
        }
        seen.set(seen.get() + 1);
    });
    let seen = looked.clone();
    c.later(50, move || {
        let got = three.write(&[put(OLD, "three")], &[], NOWAIT).unwrap();
        assert!(matches!(got, Written::Done(_)), "{got:?}");
        three.commit(None, false).unwrap();
        seen.set(seen.get() + 1);
        two.abort().unwrap();
    });
    write(&mut one, &puts);
    assert_eq!(looked.get(), 2);
    let (mut reader, mark) = (client(&c), now(&c));
    assert_eq!(read(&mut reader, &mark, OLD), some("three"));
    one.commit(None, false).unwrap();
    let mark = now(&c);
    assert!(puts.iter().all(|p| read(&mut reader, &mark, &p.key) == some("one")));
}

/// A node that falls with what its batch undid still in the keys leaves nothing that counts nor that holds them for ever.
#[test]
fn a_node_that_falls_before_it_takes_away_what_it_undid_leaves_nothing() {
    let (c, puts) = seeded_row();
    let (mut one, mut two) = (client(&c), client(&c));
    let [first, _] = entries("two");
    write(&mut two, &[first]);
    c.at_undo(|| resume_unwind(Box::new("the node falls")));
    let fell = catch_unwind(AssertUnwindSafe(|| one.write(&puts, &[], WAIT)));
    assert!(fell.is_err());
    two.abort().unwrap();
    let (mut reader, mark) = (client(&c), now(&c));
    assert_eq!(read(&mut reader, &mark, OLD), some("old"));
    c.pass(6_000);
    let (mut three, mark) = (client(&c), now(&c));
    assert_eq!(read(&mut reader, &mark, OLD), some("old"));
    let again = [&entries("three")[..], &[put(OLD, "three")]].concat();
    write(&mut three, &again);
    three.commit(None, false).unwrap();
    assert!(one.commit(None, false).is_err());
    let mark = now(&c);
    assert!(again.iter().all(|p| read(&mut reader, &mark, &p.key) == some("three")));
}

/// To let go of what it wrote and send it again costs the same whatever the size of the batch.
#[test]
fn a_large_batch_that_waits_is_sent_again_a_few_times() {
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    let [first, _] = entries("two");
    write(&mut two, std::slice::from_ref(&first));
    c.later(50, move || two.abort().unwrap());
    let before = c.asked();
    let puts = [&[first][..], &puts(&load().concat(), "one")].concat();
    write(&mut one, &puts);
    assert!(c.asked() - before < 30, "{} requests", c.asked() - before);
}

/// A batch that nobody is in the way of asks once in each range.
#[test]
fn a_batch_without_others_asks_once_in_each_range() {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(A, "first")]);
    let before = c.asked();
    write(&mut t, &puts(&load().concat(), "one"));
    assert_eq!(c.asked() - before, 2);
}

/// A write that was there before the mark and had not ended is not looked for among the changes after it.
#[test]
fn a_write_from_before_the_mark_that_commits_after_it_counts_as_a_change() {
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    write(&mut two, &[put(A, "two")]);
    c.pass(20);
    let mark = now(&c);
    assert_eq!(read(&mut one, &mark, A), some("a0"));
    write(&mut one, &[put(B, "from a0")]);
    two.commit(None, false).unwrap();
    assert!(one.commit(Some(&mark), false).is_err());
}

#[test]
fn an_interval_is_read_over_its_ranges_in_both_directions() {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(b"\x01b", "own"), put(b"\x01y", "own"), Put { value: None, ..put(A, "") }]);
    let mark = now(&c);
    for limit in [1, 2, 10] {
        for backward in [false, true] {
            let (mut from, mut to) = (b"\x01".to_vec(), b"\x02".to_vec());
            let mut keys = Vec::new();
            loop {
                let (rows, next) = t.scan(&mark, None, (&from, &to), limit, backward).unwrap();
                keys.extend(rows.into_iter().map(|(k, _)| k[1]));
                match next {
                    None => break,
                    Some(k) if backward => to = k,
                    Some(k) => from = k,
                }
            }
            if backward {
                keys.reverse();
            }
            assert_eq!(keys, b"bxy", "{limit} {backward}");
        }
    }
}

#[test]
fn the_last_state_shows_who_is_writing() {
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    write(&mut one, &[put(A, "a1")]);
    let xid = one.xid().unwrap();
    let last = |t: &mut Client, dirty| {
        let (rows, _) = t.latest((A, b"\x01b"), 10, dirty).unwrap();
        rows.into_iter().map(|(_, v)| (v.bytes.to_vec(), v.pending)).collect::<Vec<_>>()
    };
    assert_eq!(last(&mut two, false), [(b"a0".to_vec(), None)]);
    assert_eq!(last(&mut two, true), [(b"a1".to_vec(), Some(xid))]);
    assert_eq!(last(&mut one, false), [(b"a1".to_vec(), None)]);
    one.commit(None, false).unwrap();
    assert_eq!(last(&mut two, false), [(b"a1".to_vec(), None)]);
}

#[test]
fn a_snapshot_says_which_transactions_had_ended() {
    let c = seeded();
    let mut t = client(&c);
    let xid = t.xid().unwrap();
    let mut next = client(&c);
    write(&mut next, &[put(A, "a1")]);
    let after = next.xid().unwrap();
    next.commit(None, false).unwrap();
    let s = c.running_at(c.now()).unwrap();
    assert!(!s.sees(xid) && s.sees(after));
    t.abort().unwrap();
    assert!(c.running_at(c.now()).unwrap().sees(xid));
}

/// Who has a snapshot does not see what commits after it, also when it was all written before.
#[test]
fn what_commits_after_a_snapshot_is_not_in_it() {
    for clocks in [1, 3] {
        let c = seeded();
        if clocks > 1 {
            c.many_clocks();
        }
        let (mut writer, mut reader) = (client(&c), client(&c));
        write(&mut writer, &[put(A, "a1"), put(B, "b1")]);
        let mark = Mark::fixed(&*c).unwrap();
        let taken = mark.ts();
        writer.commit(None, false).unwrap();
        assert_eq!([A, B].map(|k| read(&mut reader, &mark, k)), [some("a0"), some("b0")]);
        assert_eq!(mark.ts(), taken, "{clocks}");
        // One of now has it.
        assert_eq!(read(&mut reader, &Mark::fixed(&*c).unwrap(), A), some("a1"));
    }
}

/// 008 FR-008: with more than one clock, a commit a little above the mark may be from before it.
#[test]
fn an_uncertain_version_moves_the_mark_unless_what_was_read_changed() {
    let c = seeded();
    c.many_clocks();
    let (mut writer, mut reader) = (client(&c), client(&c));
    let (moves, fails, stays) = (now(&c), now(&c), Mark::now(&*c, false).unwrap());
    for mark in [&fails, &stays] {
        assert_eq!(read(&mut reader, mark, A), some("a0"));
    }
    write(&mut writer, &[put(A, "a1"), put(B, "b1")]);
    writer.commit(None, false).unwrap();
    let began = moves.ts();
    assert_eq!([B, A].map(|k| read(&mut reader, &moves, k)), [some("b1"), some("a1")]);
    assert!(moves.ts() > began);
    // READ COMMITTED goes on at the mark it had.
    assert_eq!([A, B].map(|k| read(&mut reader, &stays, k)), [some("a0"), some("b0")]);
    let e = reader.get(&fails, None, &[B.to_vec()]).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
}

/// One that was writing what was read when the mark moved may still commit, and that counts as a change.
#[test]
fn a_mark_that_moved_goes_on_looking_at_who_was_writing_what_was_read() {
    let c = seeded();
    c.many_clocks();
    let (mut writer, mut reader) = (client(&c), client(&c));
    let mark = now(&c);
    assert_eq!(read(&mut reader, &mark, A), some("a0"));
    write(&mut writer, &[put(A, "a1")]);
    assert!(reader.make_certain(&mark).unwrap());
    // A read at another mark, as those of the catalogs are, forgets what was known of the others.
    assert_eq!(read(&mut reader, &now(&c), B), some("b0"));
    c.keep_posts();
    writer.commit(None, false).unwrap();
    write(&mut reader, &[put(B, "b1")]);
    let e = reader.commit(Some(&mark), false).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
}

/// Whoever locks a row that it read finds out in the same request whether it changed, also when it waits for whoever changes
/// it, and what it has then.
#[test]
fn a_lock_says_what_a_row_that_changed_has() {
    use teseladb_rel_txn::client::{Locked, Wants};
    let c = seeded();
    let (mut one, mut two) = (client(&c), client(&c));
    let mark = Mark::now(&*c, true).unwrap();
    let keys = [A.to_vec(), B.to_vec()];
    let read = one.get(&mark, None, &keys).unwrap();
    let wants: Vec<Wants> = read.iter().map(|v| Wants::Name(v.as_ref().unwrap().name)).collect();
    write(&mut two, &[put(A, "a1")]);
    two.commit(None, false).unwrap();
    c.reads();
    let got = one.lock_seeing(&keys, (&wants, false), LockMode::Update, NOWAIT).unwrap();
    let Locked::Has { value: Some(v), own: false, expected: false } = &got[0] else {
        panic!("{got:?}")
    };
    assert_eq!((&v.bytes[..], &got[1]), (&b"a1"[..], &Locked::Done));
    assert_eq!(c.reads(), Vec::<Vec<u8>>::new(), "the lock is all that it asks for");
    // What another holds is not locked, and nothing is said of it.
    let got = two.lock_seeing(&keys[..1], (&[], true), LockMode::Update, NOWAIT).unwrap();
    assert_eq!(got, [Locked::Blocked]);
    // With every value asked for, those that are as expected come too.
    let got = one.lock_seeing(&keys, (&wants, true), LockMode::Update, NOWAIT).unwrap();
    assert!(
        matches!(&got[1], Locked::Has { value: Some(v), own: false, expected: true } if v.bytes[..] == *b"b0")
    );
}
