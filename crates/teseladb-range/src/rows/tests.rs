use super::record::{ATTEMPT_ORDERS, Attempt, Prepared, RecordChange, Refused, SqlRecord, change};
use super::sequence::{Options, State, next};
use super::wait_queue::{TURN_MS, WaitQueue};
use super::*;
use crate::command::{Command, RowsKind};
use crate::intents::{ABANDONED_AFTER_MS, TxnRecord, TxnStatus};

const A: TxnId = TxnId(1);
const B: TxnId = TxnId(2);

fn ts(n: u64) -> Hlc {
    Hlc { physical: n, logical: 0 }
}

fn put(v: &str) -> IntentOp {
    IntentOp::Put { value_type: 1, value: v.as_bytes().to_vec() }
}

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new(), in_memory: false, had: Vec::new() }
}

fn row(op: IntentOp, expect: Expect, mode: LockMode) -> RowWrite {
    RowWrite { key: b"k".to_vec(), op, expect, mode }
}

fn committed(v: &str) -> Current {
    Current { intent: None, committed: Some((1, v.as_bytes().to_vec())) }
}

/// What the key holds after a change at a mark.
fn after(before: &Current, c: &Change, mark: Hlc) -> Current {
    let at = c.replaces.filter(|_| c.stays).unwrap_or(mark);
    let committed = match &c.commit {
        None => before.committed.clone(),
        Some((_, IntentOp::Put { value_type, value })) => Some((*value_type, value.clone())),
        Some((_, IntentOp::Delete)) => None,
    };
    Current { intent: c.intent.clone().map(|i| (at, i)), committed }
}

fn value(c: &Current, below: Option<u32>, undone: &[(u32, u32)]) -> Option<IntentOp> {
    c.intent.as_ref()?.1.rows.as_ref()?.value(below, undone).cloned()
}

#[test]
fn the_modes_conflict_as_in_the_reference() {
    use LockMode::{KeyShare, NoKeyUpdate, Share, Update};
    let modes = [KeyShare, Share, NoKeyUpdate, Update];
    let table = modes.map(|a| modes.map(|b| a.conflicts(b)));
    assert_eq!(
        table,
        [
            [false, false, false, true],
            [false, false, true, true],
            [false, true, true, true],
            [true, true, true, true],
        ]
    );
}

#[test]
fn a_write_needs_what_it_expects() {
    let c = committed("n1-a");
    let mode = LockMode::Update;
    let to = |expect| write(&c, &by(A, 1), &row(put("n2-b"), expect, mode));
    assert!(to(Expect::Any).is_ok());
    assert!(to(Expect::Write(b"n1".to_vec())).is_ok());
    assert_eq!(to(Expect::Absent), Err(Refusal::Exists(b"n1-a".to_vec())));
    let changed = Refusal::Changed { value: Some(b"n1-a".to_vec()), own: false };
    assert_eq!(to(Expect::Write(b"n0".to_vec())), Err(changed));
    let none =
        write(&Current::default(), &by(A, 1), &row(put("x"), Expect::Write(b"n".to_vec()), mode));
    assert_eq!(none, Err(Refusal::Changed { value: None, own: false }));
}

#[test]
fn a_transaction_goes_back_to_what_it_had() {
    let c = committed("old");
    let w = |c: &Current, by: &Writer, v: &str| {
        after(c, &write(c, by, &row(put(v), Expect::Any, LockMode::Update)).unwrap(), ts(9))
    };
    let mut writer = by(A, 1);
    let c = w(&c, &writer, "one");
    // A savepoint at 2, a write after it, and back.
    writer.keep = vec![2];
    writer.order = 3;
    let c = w(&c, &writer, "two");
    assert_eq!(value(&c, None, &[]), Some(put("two")));
    assert_eq!(value(&c, Some(3), &[]), Some(put("one")));
    let undone = vec![(2, 4)];
    assert_eq!(value(&c, None, &undone), Some(put("one")));
    let c = after(&c, &release(&c, A, &RowEnd::Undone(undone.clone()), b"k").unwrap(), ts(10));
    assert_eq!(value(&c, None, &[]), Some(put("one")));
    let end = RowEnd::Committed(ts(20), undone);
    let last = release(&c, A, &end, b"k").unwrap();
    assert_eq!((last.commit, last.intent), (Some((ts(20), put("one"))), None));
}

#[test]
fn a_write_sent_twice_is_made_once() {
    let c = committed("n1");
    let w = row(put("n2"), Expect::Write(b"n1".to_vec()), LockMode::Update);
    let once = after(&c, &write(&c, &by(A, 4), &w).unwrap(), ts(3));
    let twice = after(&once, &write(&once, &by(A, 4), &w).unwrap(), ts(3));
    assert_eq!(once, twice);
    let later = write(&once, &by(A, 5), &w);
    assert_eq!(later, Err(Refusal::Changed { value: Some(b"n2".to_vec()), own: true }));
}

#[test]
fn a_commit_whose_undone_values_are_still_there_leaves_them_out() {
    let c = after(
        &Current::default(),
        &write(&Current::default(), &by(A, 5), &row(put("x"), Expect::Absent, LockMode::Update))
            .unwrap(),
        ts(3),
    );
    let last = release(&c, A, &RowEnd::Committed(ts(9), vec![(4, 6)]), b"k").unwrap();
    assert_eq!((last.commit, last.intent), (None, None));
}

#[test]
fn values_nobody_reads_are_dropped() {
    let mut c = Current::default();
    let mut writer = by(A, 0);
    writer.keep = vec![3, 6];
    for order in 1..=8 {
        writer.order = order;
        let w = row(put(&order.to_string()), Expect::Any, LockMode::Update);
        c = after(&c, &write(&c, &writer, &w).unwrap(), ts(u64::from(order)));
    }
    let values = &c.intent.as_ref().unwrap().1.rows.as_ref().unwrap().values;
    assert_eq!(values.iter().map(|v| v.0).collect::<Vec<_>>(), [2, 5, 8]);
}

#[test]
fn locks_are_shared_and_released() {
    let c = committed("v");
    let share = |c: &Current, t, order| lock(c, &by(t, order), b"k", LockMode::Share);
    let c = after(&c, &share(&c, A, 1).unwrap().unwrap(), ts(1));
    let c = after(&c, &share(&c, B, 4).unwrap().unwrap(), ts(2));
    // Again is nothing new.
    assert_eq!(share(&c, A, 3), Ok(None));
    let held = vec![Holder { txn: A, mode: LockMode::Share, ts: ts(2), ahead: false }];
    assert_eq!(lock(&c, &by(B, 5), b"k", LockMode::NoKeyUpdate), Err(held.clone()));
    let w = write(&c, &by(B, 5), &row(put("w"), Expect::Any, LockMode::NoKeyUpdate));
    assert_eq!(w, Err(Refusal::Held(held)));
    let c = after(&c, &release(&c, A, &RowEnd::Aborted, b"k").unwrap(), ts(6));
    assert!(lock(&c, &by(B, 5), b"k", LockMode::Update).is_ok());
    // A stronger lock taken after a savepoint goes with it, and the one before stays.
    let c = after(&c, &lock(&c, &by(B, 5), b"k", LockMode::Update).unwrap().unwrap(), ts(7));
    let c = after(&c, &release(&c, B, &RowEnd::Undone(vec![(5, 6)]), b"k").unwrap(), ts(8));
    assert!(lock(&c, &by(A, 1), b"k", LockMode::KeyShare).is_ok());
    assert!(lock(&c, &by(A, 1), b"k", LockMode::Update).is_err());
}

#[test]
fn no_write_goes_over_the_value_of_another() {
    let c = committed("n1");
    let first = row(put("n2"), Expect::Write(b"n1".to_vec()), LockMode::NoKeyUpdate);
    let c = after(&c, &write(&c, &by(A, 1), &first).unwrap(), ts(5));
    // It may have committed already: its value is all there is of that.
    let held = Refusal::Held(vec![Holder {
        txn: A,
        mode: LockMode::NoKeyUpdate,
        ts: ts(5),
        ahead: false,
    }]);
    for expect in [Expect::Any, Expect::Write(b"n1".to_vec())] {
        let weak = row(IntentOp::Delete, expect, LockMode::KeyShare);
        assert_eq!(write(&c, &by(B, 1), &weak), Err(held.clone()));
    }
    // What does not fit whatever becomes of that one is said at once.
    let changed = Refusal::Changed { value: Some(b"n1".to_vec()), own: false };
    let weak = row(IntentOp::Delete, Expect::Write(b"n0".to_vec()), LockMode::KeyShare);
    assert_eq!(write(&c, &by(B, 1), &weak), Err(changed));
}

#[test]
fn the_lock_of_another_leaves_a_value_where_it_was() {
    let c = committed("v");
    let w = row(put("w"), Expect::Any, LockMode::NoKeyUpdate);
    let c = after(&c, &write(&c, &by(A, 1), &w).unwrap(), ts(5));
    let locked = lock(&c, &by(B, 1), b"k", LockMode::KeyShare).unwrap().unwrap();
    assert!(locked.stays);
    let c = after(&c, &locked, ts(9));
    assert_eq!(c.intent.as_ref().unwrap().0, ts(5));
    let last = release(&c, A, &RowEnd::Committed(ts(6), Vec::new()), b"k").unwrap();
    assert_eq!(last.commit, Some((ts(6), put("w"))));
    // What is left is only the lock of the other, at the mark of the entry.
    assert_eq!(last.intent.as_ref().unwrap().txn, NOBODY);
    assert!(!last.stays);
}

#[test]
fn the_record_keeps_what_was_undone_and_refuses_above_the_validated_mark() {
    let begun = change(None, A, RecordChange::Begin { read_ts: ts(1) }, ts(2), ts(0)).unwrap();
    let stored = begun.encode();
    assert_eq!(TxnRecord::decode(&stored).unwrap(), begun);
    assert_eq!(TxnRecord::decode_row(&stored[1..]).unwrap(), begun);
    let commit = |validated| RecordChange::Commit {
        ts: ts(5),
        spans: Vec::new(),
        undone: vec![(1, 3)],
        validated,
    };
    let r = change(Some(&stored), A, commit(Some(ts(5))), ts(6), ts(0)).unwrap();
    assert_eq!((r.status, r.commit_ts), (TxnStatus::Committed, ts(5)));
    assert_eq!(r.sql, Some(Box::new(SqlRecord { undone: vec![(1, 3)], ..SqlRecord::default() })));
    // Sent again: the answer is the same.
    let again = change(Some(&r.encode()), A, commit(Some(ts(4))), ts(8), ts(0)).unwrap();
    assert_eq!(again, r);
    // A reader pushed it above the mark its reads were validated to.
    let above = change(Some(&stored), A, commit(Some(ts(5))), ts(8), ts(7));
    assert_eq!(above, Err(Refused::Above(Hlc { physical: 7, logical: 1 })));
    assert_eq!(change(None, A, commit(None), ts(8), ts(0)), Err(Refused::Gone));
}

/// A transaction that is prepared, whose next order is 9.
fn prepared(spans: Vec<Span>) -> TxnRecord {
    let begun = change(None, A, RecordChange::Begin { read_ts: ts(1) }, ts(2), ts(0)).unwrap();
    let (gid, state) = ("foo1".into(), vec![1, 2]);
    let prepared = Prepared { gid, owner: 10, database: 5, at: 7, state, next: 9 };
    let undone = vec![(2, 4)];
    let op = RecordChange::Prepare { spans, undone, validated: None, ts: ts(3), prepared };
    change(Some(&begun.encode()), A, op, ts(4), ts(0)).unwrap()
}

/// The first of two attempts is slow: what the second one began stands (`spec/tla/PreparedSchema.tla`).
#[test]
fn an_attempt_to_end_a_prepared_one_that_was_undone_does_not_commit() {
    const FIRST: (u32, u32) = (9, 9 + ATTEMPT_ORDERS);
    const SECOND: (u32, u32) = (FIRST.1, FIRST.1 + ATTEMPT_ORDERS);
    let of = |r: &TxnRecord, op, at| change(Some(&r.encode()), A, op, ts(at), ts(0));
    let commit = |attempt| RecordChange::CommitPrepared { ts: ts(9), attempt };
    let sql = |r: &TxnRecord| (**r.sql.as_ref().unwrap()).clone();
    let was = (b"a".to_vec(), b"b".to_vec());
    let key = (b"v".to_vec(), b"v\0".to_vec());
    let r = prepared(vec![was.clone()]);
    let one = of(&r, RecordChange::Resume { by: 1, over: None }, 100).unwrap();
    assert_eq!(sql(&one).trying(), Some(Attempt { number: 1, by: 1, open: true }));
    assert_eq!(sql(&one).orders_of(1), Some(FIRST));
    assert_eq!(TxnRecord::decode(&one.encode()).unwrap(), one);
    // Sent twice it is one attempt, and another session does not take its place while it goes on.
    assert_eq!(of(&one, RecordChange::Resume { by: 1, over: None }, 101).unwrap(), one);
    assert_eq!(of(&one, RecordChange::Resume { by: 2, over: None }, 101).unwrap(), one);
    // What it is about to write is in the record, once.
    let op = RecordChange::Attempting { number: 1, spans: vec![key.clone()] };
    let one = of(&of(&one, op.clone(), 200).unwrap(), op, 300).unwrap();
    assert_eq!((one.spans.clone(), one.heartbeat_ts), (vec![was, key], ts(300)));
    assert_eq!(one.abandoned_attempt_at(ts(300 + ABANDONED_AFTER_MS)), None);
    assert_eq!(one.abandoned_attempt_at(ts(301 + ABANDONED_AFTER_MS)), Some(1));
    assert!(!one.abandoned_at(ts(1_000_000)));
    // It does not say its attempt, or says another.
    assert_eq!(of(&one, commit(None), 400), Err(Refused::Gone));
    assert_eq!(of(&one, commit(Some(2)), 400), Err(Refused::Gone));

    let two = of(&one, RecordChange::Resume { by: 2, over: Some(1) }, 400).unwrap();
    assert_eq!(sql(&two).trying(), Some(Attempt { number: 2, by: 2, open: true }));
    assert_eq!((sql(&two).undone, sql(&two).orders_of(2)), (vec![(2, 4), FIRST], Some(SECOND)));
    assert_eq!(of(&two, commit(Some(1)), 401), Err(Refused::Gone));
    // What the first one says and what is asked for it no longer change anything.
    let late = RecordChange::Attempting { number: 1, spans: Vec::new() };
    assert_eq!(of(&two, late, 500).unwrap(), two);
    assert_eq!(of(&two, RecordChange::UndoAttempt { number: 1 }, 500).unwrap(), two);
    assert_eq!(of(&two, RecordChange::Resume { by: 3, over: Some(1) }, 500).unwrap(), two);

    // The first of the commit and of who undoes the attempt stands.
    let done = of(&two, commit(Some(2)), 600).unwrap();
    assert_eq!((done.status, done.spans.len()), (TxnStatus::Committed, 2));
    assert_eq!(sql(&done).undone, [(2, 4), FIRST]);
    assert_eq!(of(&done, RecordChange::UndoAttempt { number: 2 }, 601).unwrap(), done);
    assert_eq!(of(&done, RecordChange::Resume { by: 3, over: Some(2) }, 601).unwrap(), done);
    assert_eq!(of(&done, commit(Some(2)), 601).unwrap(), done);
    let left = of(&two, RecordChange::UndoAttempt { number: 2 }, 600).unwrap();
    assert_eq!((sql(&left).trying(), sql(&left).undone), (None, vec![(2, 4), (9, SECOND.1)]));
    assert_eq!(of(&left, commit(Some(2)), 601), Err(Refused::Gone));
    // Its session, told late, does not begin it again, and it waits for its end as before.
    assert_eq!(of(&left, RecordChange::Resume { by: 2, over: Some(2) }, 602).unwrap(), left);
    let three = of(&left, RecordChange::Resume { by: 3, over: None }, 602).unwrap();
    assert_eq!(sql(&three).trying().unwrap().number, 3);
    let gone = of(&three, RecordChange::Abort { spans: Vec::new() }, 603).unwrap();
    assert_eq!((gone.status, gone.spans.len()), (TxnStatus::Aborted, 2));
    let begun = change(None, A, RecordChange::Begin { read_ts: ts(1) }, ts(2), ts(0)).unwrap();
    assert_eq!(of(&begun, RecordChange::Resume { by: 1, over: None }, 3), Err(Refused::Gone));
}

#[test]
fn a_prepared_transaction_waits_for_its_end() {
    let spans = vec![(b"a".to_vec(), b"b".to_vec())];
    let r = prepared(spans.clone());
    assert_eq!(TxnRecord::decode(&r.encode()).unwrap(), r);
    assert!(!r.abandoned_at(ts(1_000_000)));
    let stored = r.encode();
    // Its session has no more to do with it.
    let commit =
        RecordChange::Commit { ts: ts(9), spans: Vec::new(), undone: Vec::new(), validated: None };
    assert_eq!(change(Some(&stored), A, commit, ts(9), ts(0)), Err(Refused::Gone));
    let end = RecordChange::CommitPrepared { ts: ts(9), attempt: None };
    let done = change(Some(&stored), A, end, ts(9), ts(0)).unwrap();
    assert_eq!((done.status, done.commit_ts, done.spans), (TxnStatus::Committed, ts(9), spans));
}

#[test]
fn the_queue_calls_in_order_of_arrival() {
    let mut q = WaitQueue::default();
    let (c, u, s) = (TxnId(3), LockMode::Update, LockMode::Share);
    q.join(b"k", (A, u, false), 100);
    q.join(b"k", (B, s, false), 100);
    q.join(b"k", (c, s, false), 100);
    assert_eq!(q.before(b"k", A, u, 0, |_, _| false), []);
    assert_eq!(q.before(b"k", B, s, 0, |_, _| false), [A]);
    // Two that share do not stop each other.
    assert_eq!(q.before(b"k", c, s, 0, |_, _| false), [A]);
    // Asking again keeps the place.
    q.join(b"k", (A, u, false), 200);
    assert_eq!(q.before(b"k", TxnId(4), u, 0, |_, _| false), [A, B, c]);
    q.leave(b"k", A);
    assert_eq!(q.before(b"k", c, s, 0, |_, _| false), []);
    // One that said no more loses its turn.
    assert_eq!(q.before(b"k", TxnId(4), u, 100 + TURN_MS, |_, _| false), []);
    q.expire(100 + TURN_MS);
    assert!(q.is_empty());
}

fn options(increment: i64, min: i64, max: i64, cycle: bool) -> Options {
    let start = if increment > 0 { min } else { max };
    Options { start, increment, min, max, cycle }
}

/// The numbers a sequence gives from its start, one by one, and how many times it went to the log.
fn numbers(o: Options, n: usize) -> (Vec<i64>, usize) {
    let (mut state, mut left) = (State { value: o.start, called: false }, 0);
    let (mut out, mut logged) = (Vec::new(), 0);
    while out.len() < n {
        let Some(g) = next(&o, state, left, 1) else { break };
        out.push(g.first);
        logged += usize::from(g.logged.is_some());
        (state, left) = (g.state, g.left);
    }
    (out, logged)
}

#[test]
fn a_sequence_counts_cycles_and_ends() {
    let (all, logged) = numbers(options(1, 1, i64::MAX, false), 100);
    assert_eq!((all.first(), all.last(), logged), (Some(&1), Some(&100), 4));
    // `sequence_test2`: INCREMENT BY 4 MINVALUE 5 MAXVALUE 36 CYCLE, from 32 in the battery.
    let o = Options { start: 32, ..options(4, 5, 36, true) };
    assert_eq!(numbers(o, 5).0, [32, 36, 5, 9, 13]);
    assert_eq!(numbers(options(1, 1, 3, false), 9).0, [1, 2, 3]);
    assert_eq!(numbers(options(-2, -5, -1, false), 9).0, [-1, -3, -5]);
    assert_eq!(numbers(options(1, i64::MAX - 1, i64::MAX, false), 9).0, [i64::MAX - 1, i64::MAX]);
}

#[test]
fn a_session_keeps_numbers_and_the_log_goes_ahead() {
    let o = options(10, 10, 100, false);
    let g = next(&o, State { value: 10, called: false }, 0, 4).unwrap();
    assert_eq!((g.first, g.last, g.logged), (10, 40, Some(100)));
    let g = next(&o, State { value: 90, called: true }, 0, 4).unwrap();
    assert_eq!((g.first, g.last), (100, 100));
    assert!(next(&o, g.state, g.left, 1).is_none());
}

#[test]
fn everything_goes_and_comes_back() {
    let writer = Writer {
        txn: A,
        order: 7,
        undone: vec![(2, 4)],
        keep: vec![1, 5],
        in_memory: true,
        had: vec![Left { key: b"k".to_vec(), mode: LockMode::Share, order: Some(3) }],
    };
    let span = (b"a".to_vec(), b"z".to_vec());
    let o = options(-1, -9, 9, true);
    let k = b"k".to_vec();
    let mode = LockMode::Share;
    let ops = [
        RowOp::Write {
            by: writer.clone(),
            writes: vec![row(put("v"), Expect::Write(k.clone()), mode)],
        },
        RowOp::Lock {
            by: writer,
            mode,
            keys: vec![k.clone()],
            expect: vec![Expect::Absent, Expect::Write(k.clone()), Expect::Any],
            give: true,
        },
        RowOp::Release { txn: A, end: RowEnd::Handed(B, 3), keys: vec![k.clone()] },
        RowOp::Release {
            txn: A,
            end: RowEnd::Committed(ts(4), vec![(1, 2)]),
            keys: vec![k.clone()],
        },
        RowOp::Record { txn: A, op: RecordChange::Abort { spans: vec![span.clone()] } },
        RowOp::Record { txn: A, op: RecordChange::Resume { by: 5, over: Some(2) } },
        RowOp::Record {
            txn: A,
            op: RecordChange::Attempting { number: 2, spans: vec![span.clone()] },
        },
        RowOp::Record { txn: A, op: RecordChange::UndoAttempt { number: 2 } },
        RowOp::Record { txn: A, op: RecordChange::CommitPrepared { ts: ts(4), attempt: Some(2) } },
        RowOp::Refresh {
            txn: A,
            spans: vec![span.clone()],
            from: ts(1),
            to: ts(2),
            above: vec![B],
            ever: true,
        },
        RowOp::Peek { span: span.clone(), limit: 3 },
        RowOp::Wait { txn: A, key: k.clone(), mode, for_ms: 9, in_turn: true },
        RowOp::Ahead { key: k.clone(), first: A, second: B },
        RowOp::Prove {
            txn: A,
            left: vec![
                Left { key: k.clone(), mode: LockMode::Update, order: Some(7) },
                Left { key: k.clone(), mode: LockMode::KeyShare, order: None },
            ],
        },
        RowOp::Commit {
            txn: A,
            left: vec![Left { key: k.clone(), mode: LockMode::Update, order: Some(7) }],
            undone: vec![(2, 5)],
            floor: ts(4),
        },
        RowOp::Decided { txn: B, key: k.clone() },
        RowOp::Waiting { span },
        RowOp::Next { key: k.clone(), options: o, cache: 2 },
        RowOp::Last { key: k.clone() },
        RowOp::Set { key: k.clone(), value: -3, called: true },
    ];
    for op in ops {
        let bytes = encode_op(&op);
        assert_eq!(decode_op(&bytes).unwrap(), op);
        for cut in 0..bytes.len() {
            assert!(decode_op(&bytes[..cut]).is_err(), "{op:?} cut at {cut}");
        }
    }
    let holder = Holder { txn: B, mode, ts: ts(3), ahead: false };
    let peeked = Peeked {
        key: k.clone(),
        committed: Some((ts(1), None)),
        writing: Some((A, vec![(1, Some(k.clone())), (2, None)])),
        locks: vec![Lock { txn: A, mode, order: 1 }],
        ts: ts(5),
    };
    let waiting = Waiting { key: k.clone(), txn: A, mode, ticket: 4, on: vec![B] };
    let replies = [
        RowReply::Written(ts(1)),
        RowReply::Refused(2, Refusal::Held(vec![holder])),
        RowReply::Refused(2, Refusal::Changed { value: None, own: true }),
        RowReply::Locked(
            ts(1),
            vec![(1, vec![holder])],
            vec![
                (0, Sight::Unsure),
                (2, Sight::Value { value: Some(k.clone()), own: true, expected: false }),
            ],
        ),
        RowReply::Meets(vec![holder]),
        RowReply::Peeked(vec![peeked], Some(k.clone())),
        RowReply::Turn(true),
        RowReply::Waiting(vec![waiting]),
        RowReply::Numbers { first: 1, last: -2 },
        RowReply::At(Some(State { value: 1, called: true }), 31),
        RowReply::Exhausted(true),
        RowReply::Proved(Some(ts(4))),
        RowReply::Proved(None),
        RowReply::Committed(Some(ts(4))),
        RowReply::Committed(None),
    ];
    for r in replies {
        assert_eq!(decode_reply(&encode_reply(&r)).unwrap(), r);
    }
    let c = committed("v");
    let first = write(&c, &by(A, 1), &row(put("w"), Expect::Any, LockMode::NoKeyUpdate)).unwrap();
    let c = after(&c, &first, ts(3));
    let last = release(&c, A, &RowEnd::Committed(ts(4), Vec::new()), b"k").unwrap();
    let done = Done { txn: B, reach: b"k".to_vec() };
    let kinds = [RowsKind::Lock, RowsKind::Release, RowsKind::Put, RowsKind::Commit(done)];
    for kind in kinds {
        let changes = vec![first.clone(), last.clone()];
        let command = Command::Rows { kind, changes, live_delta: -5 };
        assert_eq!(command.format(), crate::command::FORMAT_ROWS);
        assert_eq!(Command::decode(&command.encode()).unwrap(), command);
    }
}

#[test]
fn the_locks_of_a_transaction_go_to_another_at_once() {
    let mut c = Current::default();
    for (txn, order) in [(A, 1), (B, 2)] {
        let by = Writer {
            txn,
            order,
            undone: Vec::new(),
            keep: Vec::new(),
            in_memory: false,
            had: Vec::new(),
        };
        c = after(&c, &lock(&c, &by, b"k", LockMode::Share).unwrap().unwrap(), ts(3));
    }
    let to = TxnId(9);
    let c = after(&c, &release(&c, A, &RowEnd::Handed(to, 7), b"k").unwrap(), ts(4));
    let held: Vec<TxnId> = holders(&c, B, LockMode::Update).iter().map(|h| h.txn).collect();
    assert_eq!(held, [to]);
    assert!(release(&c, A, &RowEnd::Handed(to, 7), b"k").is_none());
    let left = after(&c, &release(&c, B, &RowEnd::Aborted, b"k").unwrap(), ts(5));
    let last = release(&left, to, &RowEnd::Undone(vec![(7, 8)]), b"k").unwrap();
    assert_eq!(last.intent, None);
}

#[test]
fn who_only_stands_in_line_is_told_from_who_holds() {
    for ahead in [false, true] {
        let holder = Holder { txn: A, mode: LockMode::Update, ts: ts(2), ahead };
        let reply = RowReply::Refused(0, Refusal::Held(vec![holder]));
        assert_eq!(decode_reply(&encode_reply(&reply)).unwrap(), reply);
    }
}

#[test]
fn a_lock_says_what_the_key_has_when_it_is_not_what_was_expected() {
    let (name, other) = (Expect::Write(b"n1".to_vec()), Expect::Write(b"n0".to_vec()));
    let has = |v: &str, own, expected| {
        Some(Sight::Value { value: Some(v.as_bytes().to_vec()), own, expected })
    };
    let c = committed("n1-a");
    let of = |c: &Current, txn, expect: &Expect, give| sight(c, &by(txn, 5), expect, give);
    assert_eq!(of(&c, A, &Expect::Any, false), None);
    assert_eq!(of(&c, A, &name, false), None);
    assert_eq!(of(&c, A, &name, true), has("n1-a", false, true));
    assert_eq!(of(&c, A, &other, false), has("n1-a", false, false));
    assert_eq!(of(&c, A, &Expect::Absent, false), has("n1-a", false, false));
    let gone = Some(Sight::Value { value: None, own: false, expected: false });
    assert_eq!(of(&Current::default(), A, &name, false), gone);
    // Its own value counts, also over the committed one, and that of another may be committed already.
    let w = write(&c, &by(A, 1), &row(put("n2"), Expect::Any, LockMode::NoKeyUpdate)).unwrap();
    let c = after(&c, &w, ts(5));
    assert_eq!(of(&c, A, &name, false), has("n2", true, false));
    assert_eq!(of(&c, B, &name, false), Some(Sight::Unsure));
    assert_eq!(of(&c, B, &Expect::Any, false), None);
}

#[test]
fn the_first_of_each_exclusive_mode_and_all_who_share_are_next_in_a_row() {
    use super::wait_queue::WaitQueue;
    let mut q = WaitQueue::default();
    let modes = [
        LockMode::Share,
        LockMode::Share,
        LockMode::NoKeyUpdate,
        LockMode::KeyShare,
        LockMode::Share,
        LockMode::Update,
        LockMode::Update,
        LockMode::NoKeyUpdate,
        LockMode::Update,
    ];
    for (txn, mode) in (1..).zip(modes) {
        q.join(b"k", (TxnId(txn), mode, false), if txn == 6 { 0 } else { 60_000 });
    }
    assert_eq!(q.next(b"k", 5_000), [1, 2, 3, 4, 5, 7].map(TxnId));
    assert!(q.next(b"other", 5_000).is_empty());
    q.leave(b"k", TxnId(3));
    q.leave(b"k", TxnId(7));
    assert_eq!(q.next(b"k", 5_000), [1, 2, 4, 5, 8, 9].map(TxnId));
    // Taken in turn: each one looks for itself.
    q.join(b"k", (TxnId(10), LockMode::Update, true), 60_000);
    assert_eq!(q.next(b"k", 5_000).len(), 8);
}
