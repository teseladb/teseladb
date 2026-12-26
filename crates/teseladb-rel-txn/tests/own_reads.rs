//! What a transaction reads of its own writes (033 FR-002, FR-004): all of it wherever it is kept, and never without it
//! because another one undid the transaction meanwhile.

mod cluster;

use std::rc::Rc;

use cluster::TestCluster;
use teseladb_range::intents::ABANDONED_AFTER_MS;
use teseladb_range::rows::LockMode;
use teseladb_rel_core::error::SqlResult;
use teseladb_rel_core::{Oid, states};
use teseladb_rel_txn::client::{Client, Mark, Put, Taken, Waits, Wants, Written};
use teseladb_rel_txn::locks::Object;

/// A key of the first range, and the interval with it alone.
const A: &[u8] = b"\x01a";
const SPAN: (&[u8], &[u8]) = (A, b"\x01b");
/// How long a session says nothing until any other may undo its transaction. One without a record is heard of for the last
/// time when what it wrote goes from the memory of the leader to the log, a second or a bit more after it wrote it.
const SILENCE_MS: u64 = ABANDONED_AFTER_MS + 2_000;
const NOWAIT: Waits =
    Waits { block: false, lock_timeout_ms: 0, deadlock_timeout_ms: 1_000, what: None, more: false };

fn put(v: &str) -> Put {
    let value = Some(v.as_bytes().to_vec());
    Put { key: A.to_vec(), value, wants: Wants::Any, mode: LockMode::Update }
}

fn writer(c: &Rc<TestCluster>, v: &str) -> Client {
    let mut t = Client::new(c.seat());
    assert!(matches!(t.write(&[put(v)], &[], NOWAIT).unwrap(), Written::Done(_)));
    t
}

/// A way to read the key.
type Look = fn(&mut Client, &Mark) -> SqlResult<Vec<Vec<u8>>>;

const LOOKS: [(&str, Look); 4] = [
    ("a key", |t, mark| {
        let found = t.get(mark, None, &[A.to_vec()])?;
        Ok(found.into_iter().flatten().map(|v| v.bytes.to_vec()).collect())
    }),
    ("forward", |t, mark| {
        let (rows, _) = t.scan(mark, None, SPAN, 10, false)?;
        Ok(rows.into_iter().map(|(_, v)| v.bytes.to_vec()).collect())
    }),
    ("backward", |t, mark| {
        let (rows, _) = t.scan(mark, None, SPAN, 10, true)?;
        Ok(rows.into_iter().map(|(_, v)| v.bytes.to_vec()).collect())
    }),
    ("the last state", |t, _| {
        let (rows, _) = t.latest(SPAN, 10, false)?;
        Ok(rows.into_iter().map(|(_, v)| v.bytes.to_vec()).collect())
    }),
];

#[test]
fn what_it_wrote_is_there_while_it_goes_to_a_file() {
    for (how, look) in LOOKS {
        let c = TestCluster::new();
        let mut t = writer(&c, "mine");
        let before = Mark::now(&*c, true).unwrap();
        c.start_flush();
        assert!(c.is_flushing());
        for step in 0..200 {
            let mark = if step % 2 == 0 { before.clone() } else { Mark::now(&*c, true).unwrap() };
            assert_eq!(look(&mut t, &mark).unwrap(), [b"mine"], "{how}, step {step}");
        }
        assert!(!c.is_flushing(), "the file is there");
        t.commit(None, false).unwrap();
    }
}

/// Whoever undoes it takes its writes away: a read without them is no answer.
#[test]
fn a_read_of_one_that_was_undone_fails() {
    for (how, look) in LOOKS {
        let c = TestCluster::new();
        let mut t = writer(&c, "lost");
        c.pass(SILENCE_MS);
        let mut other = Client::new(c.seat());
        assert_eq!(other.lock(&[A.to_vec()], LockMode::Update, NOWAIT).unwrap(), [true], "{how}");
        let mark = Mark::now(&*c, true).unwrap();
        // It goes on failing: a block that takes the error does not go on without its writes.
        for _ in 0..2 {
            let e = look(&mut t, &mark).expect_err(how);
            assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE, "{how}");
        }
    }
}

/// One that reads for another transaction would leave out what that one wrote.
#[test]
fn a_read_for_one_that_was_undone_fails() {
    for (how, look) in LOOKS {
        let c = TestCluster::new();
        let mut t = writer(&c, "lost");
        let xid = t.xid().unwrap();
        t.land_for_others().unwrap();
        let mut reader = Client::reader(c.seat(), xid, t.orders.clone());
        let mark = Mark::now(&*c, true).unwrap();
        assert_eq!(look(&mut reader, &mark).unwrap(), [b"lost"], "{how}");
        c.pass(SILENCE_MS);
        let mut other = Client::new(c.seat());
        assert_eq!(other.lock(&[A.to_vec()], LockMode::Update, NOWAIT).unwrap(), [true], "{how}");
        let e = look(&mut reader, &mark).expect_err(how);
        assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE, "{how}");
    }
}

#[test]
fn one_that_only_reads_says_that_it_goes_on() {
    for (how, look) in LOOKS {
        let c = TestCluster::new();
        let mut t = writer(&c, "mine");
        for _ in 0..2 * ABANDONED_AFTER_MS / 500 {
            c.pass(500);
            let mark = Mark::now(&*c, true).unwrap();
            assert_eq!(look(&mut t, &mark).unwrap(), [b"mine"], "{how}");
        }
        let mut other = Client::new(c.seat());
        assert_eq!(other.lock(&[A.to_vec()], LockMode::Update, NOWAIT).unwrap(), [false], "{how}");
        t.commit(None, false).unwrap();
    }
}

/// The strongest lock of a table, which every node has to answer for.
const TABLE: (Object, u8) = (Object::Relation { database: Oid(5), relation: Oid(16_384) }, 8);

#[test]
fn one_that_waits_for_a_node_that_does_not_answer_goes_on() {
    let c = TestCluster::new();
    let mut t = writer(&c, "mine");
    let turn = |_| {
        let c = c.clone();
        Box::new(move || c.pass(500)) as Box<dyn FnOnce()>
    };
    c.answers_late((0..2 * ABANDONED_AFTER_MS / 500).map(turn).collect());
    assert!(matches!(t.take(TABLE.0, TABLE.1, true, NOWAIT), Ok(Taken::Yes)));
    let mut other = Client::new(c.seat());
    assert_eq!(other.lock(&[A.to_vec()], LockMode::Update, NOWAIT).unwrap(), [false]);
    t.commit(None, false).unwrap();
}

#[test]
fn who_is_undone_while_a_node_does_not_answer_stops_waiting_for_it() {
    let c = TestCluster::new();
    let mut t = writer(&c, "lost");
    let undoes = {
        let c = c.clone();
        move || {
            c.pass(SILENCE_MS);
            let mut other = Client::new(c.seat());
            assert_eq!(other.lock(&[A.to_vec()], LockMode::Update, NOWAIT).unwrap(), [true]);
        }
    };
    let never = || panic!("it goes on waiting");
    c.answers_late(vec![Box::new(undoes), Box::new(never)]);
    let e = t.take(TABLE.0, TABLE.1, true, NOWAIT).map(drop).unwrap_err();
    assert_eq!(e.code, states::T_R_SERIALIZATION_FAILURE);
    assert_eq!(e.message, "the transaction was undone because its node did not answer");
}
