//! The transactions over the leaders of the ranges (033 FR-001 to FR-004, FR-009).

mod cluster;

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
    Some(String::from_utf8(v.bytes).unwrap())
}

fn now(c: &Rc<TestCluster>) -> Rc<Mark> {
    Mark::now(&**c, true)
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
    assert_eq!(history(&c, to, last), (vec![], false));
    open.commit(None, false).unwrap();
    let last = c.now();
    let both = vec![(A.to_vec(), some("a3")), (b, some("b3"))];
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
    assert_eq!(seen(&mut t), b"a0");
    t.orders.advance();
    assert_eq!(seen(&mut t), b"one");
}

#[test]
fn a_batch_refused_in_one_range_leaves_nothing_in_the_other() {
    let c = seeded();
    let mut t = client(&c);
    write(&mut t, &[put(A, "mine")]);
    let puts = [put(A, "x"), Put { wants: Wants::Absent, ..put(B, "x") }];
    let Written::Exists { at, value } = t.write(&puts, &[], WAIT).unwrap() else { panic!() };
    assert_eq!((at, value.bytes.as_slice()), (1, &b"b0"[..]));
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut t, &mark, k)), [some("mine"), some("b0")]);
    t.commit(None, false).unwrap();
    let mark = now(&c);
    assert_eq!([A, B].map(|k| read(&mut t, &mark, k)), [some("mine"), some("b0")]);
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
    assert_eq!((value.bytes.as_slice(), value.name, own), (&b"a1"[..], new, false));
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
        assert_eq!((value.bytes.as_slice(), value.name), (&b"a1"[..], new));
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
        rows.into_iter().map(|(_, v)| (v.bytes, v.pending)).collect::<Vec<_>>()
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
    let (moves, fails, stays) = (now(&c), now(&c), Mark::now(&*c, false));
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
