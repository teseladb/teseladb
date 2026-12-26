//! The bytes of the intents, the records, the requests and the answers of the rows.

use teseladb_hlc::Hlc;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::record::{Attempt, Prepared, RecordChange, SqlRecord};
use super::sequence::{Options, State};
use super::*;
use crate::intents::{get_op, put_op};

type Decoded<T> = Result<T, DecodeError>;

fn put_hlc(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Decoded<Hlc> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

fn put_all<T>(e: &mut Encoder, items: &[T], mut put: impl FnMut(&mut Encoder, &T)) {
    e.var(items.len() as u64);
    for i in items {
        put(e, i);
    }
}

fn get_all<T>(
    d: &mut Decoder<'_>,
    mut get: impl FnMut(&mut Decoder<'_>) -> Decoded<T>,
) -> Decoded<Vec<T>> {
    let n = d.var()?;
    // Every item takes a byte at least, so a count past the bytes left ends at the first that is missing.
    let mut out = Vec::new();
    for _ in 0..n {
        out.push(get(d)?);
    }
    Ok(out)
}

fn put_opt<T>(e: &mut Encoder, item: Option<&T>, put: impl FnOnce(&mut Encoder, &T)) {
    e.bool(item.is_some());
    if let Some(i) = item {
        put(e, i);
    }
}

fn get_opt<T>(
    d: &mut Decoder<'_>,
    get: impl FnOnce(&mut Decoder<'_>) -> Decoded<T>,
) -> Decoded<Option<T>> {
    if d.bool()? { get(d).map(Some) } else { Ok(None) }
}

fn put_txn(e: &mut Encoder, txn: &TxnId) {
    e.u128(txn.0);
}

fn get_txn(d: &mut Decoder<'_>) -> Decoded<TxnId> {
    d.u128().map(TxnId)
}

fn get_vec(d: &mut Decoder<'_>) -> Decoded<Vec<u8>> {
    d.bytes().map(<[u8]>::to_vec)
}

fn put_vec(e: &mut Encoder, v: &impl AsRef<[u8]>) {
    e.bytes(v.as_ref());
}

fn get_mode(d: &mut Decoder<'_>) -> Decoded<LockMode> {
    let offset = d.position();
    LockMode::from_code(d.u8()?).ok_or(DecodeError::InvalidValue { offset })
}

fn put_undone(e: &mut Encoder, undone: &Undone) {
    put_all(e, undone, |e, (from, to)| {
        e.var(u64::from(*from)).var(u64::from(*to));
    });
}

fn get_order(d: &mut Decoder<'_>) -> Decoded<u32> {
    let offset = d.position();
    u32::try_from(d.var()?).map_err(|_| DecodeError::InvalidValue { offset })
}

fn get_undone(d: &mut Decoder<'_>) -> Decoded<Undone> {
    get_all(d, |d| Ok((get_order(d)?, get_order(d)?)))
}

fn put_spans(e: &mut Encoder, spans: &[Span]) {
    put_all(e, spans, |e, (start, end)| {
        e.bytes(start).bytes(end);
    });
}

fn get_span(d: &mut Decoder<'_>) -> Decoded<Span> {
    Ok((get_vec(d)?, get_vec(d)?))
}

fn put_lock(e: &mut Encoder, l: &Lock) {
    e.u128(l.txn.0).u8(l.mode as u8).var(u64::from(l.order));
}

fn get_lock(d: &mut Decoder<'_>) -> Decoded<Lock> {
    Ok(Lock { txn: get_txn(d)?, mode: get_mode(d)?, order: get_order(d)? })
}

impl RowIntent {
    pub(crate) fn encode_into(&self, e: &mut Encoder) {
        put_all(e, &self.values, |e, (order, op)| {
            e.var(u64::from(*order));
            put_op(e, op);
        });
        put_all(e, &self.locks, put_lock);
    }

    pub(crate) fn decode_from(d: &mut Decoder<'_>) -> Decoded<RowIntent> {
        let values = get_all(d, |d| Ok((get_order(d)?, get_op(d)?)))?;
        Ok(RowIntent { values, locks: get_all(d, get_lock)? })
    }
}

fn put_prepared(e: &mut Encoder, p: &Prepared) {
    e.str(&p.gid).u32(p.owner).u32(p.database).i64(p.at).bytes(&p.state).u32(p.next);
}

fn get_prepared(d: &mut Decoder<'_>) -> Decoded<Prepared> {
    Ok(Prepared {
        gid: d.str()?.to_owned(),
        owner: d.u32()?,
        database: d.u32()?,
        at: d.i64()?,
        state: get_vec(d)?,
        next: d.u32()?,
    })
}

fn put_attempt(e: &mut Encoder, a: &Attempt) {
    e.u32(a.number).u128(a.by).bool(a.open);
}

fn get_attempt(d: &mut Decoder<'_>) -> Decoded<Attempt> {
    Ok(Attempt { number: d.u32()?, by: d.u128()?, open: d.bool()? })
}

impl SqlRecord {
    pub(crate) fn encode_into(&self, e: &mut Encoder) {
        put_undone(e, &self.undone);
        put_opt(e, self.prepared.as_ref(), put_prepared);
        put_opt(e, self.attempt.as_ref(), put_attempt);
    }

    pub(crate) fn decode_from(d: &mut Decoder<'_>) -> Decoded<SqlRecord> {
        Ok(SqlRecord {
            undone: get_undone(d)?,
            prepared: get_opt(d, get_prepared)?,
            attempt: get_opt(d, get_attempt)?,
        })
    }
}

/// Writes the changes of a command.
pub(crate) fn put_changes(e: &mut Encoder, changes: &[Change]) {
    put_all(e, changes, |e, c| {
        e.bytes(&c.key);
        put_opt(e, c.replaces.as_ref(), |e, ts| put_hlc(e, *ts));
        put_opt(e, c.commit.as_ref(), |e, (ts, op)| {
            put_hlc(e, *ts);
            put_op(e, op);
        });
        put_opt(e, c.intent.as_ref(), |e, i| {
            e.bytes(&i.encode());
        });
        e.bool(c.stays);
    });
}

/// Writes that a transaction committed in its entry, with the greatest key it had.
pub(crate) fn put_done(e: &mut Encoder, done: &Done) {
    e.u128(done.txn.0).bytes(&done.reach);
}

/// Reads what [`put_done`] wrote.
pub(crate) fn get_done(d: &mut Decoder<'_>) -> Decoded<Done> {
    Ok(Done { txn: get_txn(d)?, reach: get_vec(d)? })
}

/// Reads what [`put_changes`] wrote.
pub(crate) fn get_changes(d: &mut Decoder<'_>) -> Decoded<Vec<Change>> {
    get_all(d, |d| {
        Ok(Change {
            key: get_vec(d)?,
            replaces: get_opt(d, get_hlc)?,
            commit: get_opt(d, |d| Ok((get_hlc(d)?, get_op(d)?)))?,
            intent: get_opt(d, |d| Intent::decode(d.bytes()?))?,
            stays: d.bool()?,
        })
    })
}

fn put_left(e: &mut Encoder, l: &Left) {
    put_opt(e.bytes(&l.key).u8(l.mode as u8), l.order.as_ref(), |e, order| {
        e.u32(*order);
    });
}

fn get_left(d: &mut Decoder<'_>) -> Decoded<Left> {
    Ok(Left { key: get_vec(d)?, mode: get_mode(d)?, order: get_opt(d, |d| d.u32())? })
}

fn put_writer(e: &mut Encoder, w: &Writer) {
    e.u128(w.txn.0).u32(w.order);
    put_undone(e, &w.undone);
    put_all(e, &w.keep, |e, k| {
        e.u32(*k);
    });
    put_all(e.bool(w.in_memory), &w.had, put_left);
}

fn get_writer(d: &mut Decoder<'_>) -> Decoded<Writer> {
    Ok(Writer {
        txn: get_txn(d)?,
        order: d.u32()?,
        undone: get_undone(d)?,
        keep: get_all(d, |d| d.u32())?,
        in_memory: d.bool()?,
        had: get_all(d, get_left)?,
    })
}

fn put_write(e: &mut Encoder, w: &RowWrite) {
    e.bytes(&w.key).u8(w.mode as u8);
    put_op(e, &w.op);
    put_expect(e, &w.expect);
}

fn put_expect(e: &mut Encoder, expect: &Expect) {
    match expect {
        Expect::Any => e.u8(0),
        Expect::Absent => e.u8(1),
        Expect::Write(name) => e.u8(2).bytes(name),
    };
}

fn get_expect(d: &mut Decoder<'_>) -> Decoded<Expect> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => Expect::Any,
        1 => Expect::Absent,
        2 => Expect::Write(get_vec(d)?),
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

fn put_sight(e: &mut Encoder, sight: &Sight) {
    match sight {
        Sight::Unsure => {
            e.u8(0);
        }
        Sight::Value { value, own, expected } => {
            put_opt(e.u8(1).bool(*own).bool(*expected), value.as_ref(), put_vec);
        }
    }
}

fn get_sight(d: &mut Decoder<'_>) -> Decoded<Sight> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => Sight::Unsure,
        1 => {
            let (own, expected) = (d.bool()?, d.bool()?);
            Sight::Value { value: get_opt(d, get_vec)?, own, expected }
        }
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

fn get_write(d: &mut Decoder<'_>) -> Decoded<RowWrite> {
    let (key, mode, op) = (get_vec(d)?, get_mode(d)?, get_op(d)?);
    Ok(RowWrite { key, op, expect: get_expect(d)?, mode })
}

fn put_end(e: &mut Encoder, end: &RowEnd) {
    match end {
        RowEnd::Committed(ts, undone) => {
            e.u8(0);
            put_hlc(e, *ts);
            put_undone(e, undone);
        }
        RowEnd::Aborted => {
            e.u8(1);
        }
        RowEnd::Undone(undone) => {
            e.u8(2);
            put_undone(e, undone);
        }
        RowEnd::Handed(to, order) => {
            e.u8(3).u128(to.0).var(u64::from(*order));
        }
    }
}

fn get_end(d: &mut Decoder<'_>) -> Decoded<RowEnd> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => RowEnd::Committed(get_hlc(d)?, get_undone(d)?),
        1 => RowEnd::Aborted,
        2 => RowEnd::Undone(get_undone(d)?),
        3 => RowEnd::Handed(get_txn(d)?, get_order(d)?),
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

fn put_change(e: &mut Encoder, c: &RecordChange) {
    match c {
        RecordChange::Begin { read_ts } => {
            e.u8(0);
            put_hlc(e, *read_ts);
        }
        RecordChange::Heartbeat { spans, undone } => {
            e.u8(1);
            put_spans(e, spans);
            put_undone(e, undone);
        }
        RecordChange::Commit { ts, spans, undone, validated } => {
            e.u8(2);
            put_hlc(e, *ts);
            put_spans(e, spans);
            put_undone(e, undone);
            put_opt(e, validated.as_ref(), |e, ts| put_hlc(e, *ts));
        }
        RecordChange::Prepare { spans, undone, validated, ts, prepared } => {
            e.u8(3);
            put_spans(e, spans);
            put_undone(e, undone);
            put_opt(e, validated.as_ref(), |e, ts| put_hlc(e, *ts));
            put_hlc(e, *ts);
            put_prepared(e, prepared);
        }
        RecordChange::CommitPrepared { ts, attempt } => {
            e.u8(4);
            put_hlc(e, *ts);
            put_opt(e, attempt.as_ref(), |e, n| {
                e.u32(*n);
            });
        }
        RecordChange::Resume { by, over } => {
            e.u8(6).u128(*by);
            put_opt(e, over.as_ref(), |e, n| {
                e.u32(*n);
            });
        }
        RecordChange::Attempting { number, spans } => {
            put_spans(e.u8(7).u32(*number), spans);
        }
        RecordChange::UndoAttempt { number } => {
            e.u8(8).u32(*number);
        }
        RecordChange::Abort { spans } => {
            e.u8(5);
            put_spans(e, spans);
        }
    }
}

fn get_change(d: &mut Decoder<'_>) -> Decoded<RecordChange> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => RecordChange::Begin { read_ts: get_hlc(d)? },
        1 => RecordChange::Heartbeat { spans: get_all(d, get_span)?, undone: get_undone(d)? },
        2 => RecordChange::Commit {
            ts: get_hlc(d)?,
            spans: get_all(d, get_span)?,
            undone: get_undone(d)?,
            validated: get_opt(d, get_hlc)?,
        },
        3 => RecordChange::Prepare {
            spans: get_all(d, get_span)?,
            undone: get_undone(d)?,
            validated: get_opt(d, get_hlc)?,
            ts: get_hlc(d)?,
            prepared: get_prepared(d)?,
        },
        4 => {
            let ts = get_hlc(d)?;
            RecordChange::CommitPrepared { ts, attempt: get_opt(d, |d| d.u32())? }
        }
        5 => RecordChange::Abort { spans: get_all(d, get_span)? },
        6 => RecordChange::Resume { by: d.u128()?, over: get_opt(d, |d| d.u32())? },
        7 => RecordChange::Attempting { number: d.u32()?, spans: get_all(d, get_span)? },
        8 => RecordChange::UndoAttempt { number: d.u32()? },
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

/// The bytes of a request, to send it to another node.
#[must_use]
pub fn encode_op(op: &RowOp) -> Vec<u8> {
    let mut e = Encoder::new();
    match op {
        RowOp::Write { by, writes } => {
            put_writer(e.u8(0), by);
            put_all(&mut e, writes, put_write);
        }
        RowOp::Lock { by, mode, keys, expect, give } => {
            put_writer(e.u8(1), by);
            put_all(e.u8(*mode as u8).bool(*give), keys, put_vec);
            put_all(&mut e, expect, put_expect);
        }
        RowOp::Release { txn, end, keys } => {
            put_end(e.u8(2).u128(txn.0), end);
            put_all(&mut e, keys, put_vec);
        }
        RowOp::Record { txn, op } => put_change(e.u8(3).u128(txn.0), op),
        RowOp::Refresh { txn, spans, from, to, above, ever } => {
            put_spans(e.u8(4).u128(txn.0), spans);
            put_hlc(&mut e, *from);
            put_hlc(&mut e, *to);
            put_all(&mut e, above, put_txn);
            e.bool(*ever);
        }
        RowOp::Peek { span, limit } => {
            e.u8(5).bytes(&span.0).bytes(&span.1).u32(*limit);
        }
        RowOp::Wait { txn, key, mode, for_ms, in_turn } => {
            e.u8(6).u128(txn.0).bytes(key).u8(*mode as u8).u64(*for_ms).bool(*in_turn);
        }
        RowOp::Waiting { span } => {
            e.u8(7).bytes(&span.0).bytes(&span.1);
        }
        RowOp::Next { key, options: o, cache } => {
            e.u8(8).bytes(key).i64(o.start).i64(o.increment).i64(o.min).i64(o.max);
            e.bool(o.cycle).u32(*cache);
        }
        RowOp::Last { key } => {
            e.u8(9).bytes(key);
        }
        RowOp::Set { key, value, called } => {
            e.u8(10).bytes(key).i64(*value).bool(*called);
        }
        RowOp::Ahead { key, first, second } => {
            e.u8(11).bytes(key).u128(first.0).u128(second.0);
        }
        RowOp::Prove { txn, left } => put_all(e.u8(12).u128(txn.0), left, put_left),
        RowOp::Commit { txn, left, undone, floor } => {
            put_all(e.u8(13).u128(txn.0), left, put_left);
            put_undone(&mut e, undone);
            put_hlc(&mut e, *floor);
        }
        RowOp::Decided { txn, key } => {
            e.u8(14).u128(txn.0).bytes(key);
        }
    }
    e.finish()
}

/// Reads what [`encode_op`] wrote.
///
/// # Errors
///
/// When the bytes are not a request.
pub fn decode_op(bytes: &[u8]) -> Decoded<RowOp> {
    let mut d = Decoder::new(bytes);
    let d = &mut d;
    let op = match d.u8()? {
        0 => RowOp::Write { by: get_writer(d)?, writes: get_all(d, get_write)? },
        1 => {
            let (by, mode, give) = (get_writer(d)?, get_mode(d)?, d.bool()?);
            RowOp::Lock {
                by,
                mode,
                keys: get_all(d, get_vec)?,
                expect: get_all(d, get_expect)?,
                give,
            }
        }
        2 => RowOp::Release { txn: get_txn(d)?, end: get_end(d)?, keys: get_all(d, get_vec)? },
        3 => RowOp::Record { txn: get_txn(d)?, op: get_change(d)? },
        4 => RowOp::Refresh {
            txn: get_txn(d)?,
            spans: get_all(d, get_span)?,
            from: get_hlc(d)?,
            to: get_hlc(d)?,
            above: get_all(d, get_txn)?,
            ever: d.bool()?,
        },
        5 => RowOp::Peek { span: get_span(d)?, limit: d.u32()? },
        6 => RowOp::Wait {
            txn: get_txn(d)?,
            key: get_vec(d)?,
            mode: get_mode(d)?,
            for_ms: d.u64()?,
            in_turn: d.bool()?,
        },
        7 => RowOp::Waiting { span: get_span(d)? },
        8 => RowOp::Next {
            key: get_vec(d)?,
            options: Options {
                start: d.i64()?,
                increment: d.i64()?,
                min: d.i64()?,
                max: d.i64()?,
                cycle: d.bool()?,
            },
            cache: d.u32()?,
        },
        9 => RowOp::Last { key: get_vec(d)? },
        10 => RowOp::Set { key: get_vec(d)?, value: d.i64()?, called: d.bool()? },
        11 => RowOp::Ahead { key: get_vec(d)?, first: get_txn(d)?, second: get_txn(d)? },
        12 => RowOp::Prove { txn: get_txn(d)?, left: get_all(d, get_left)? },
        13 => RowOp::Commit {
            txn: get_txn(d)?,
            left: get_all(d, get_left)?,
            undone: get_undone(d)?,
            floor: get_hlc(d)?,
        },
        14 => RowOp::Decided { txn: get_txn(d)?, key: get_vec(d)? },
        _ => return Err(DecodeError::InvalidValue { offset: 0 }),
    };
    d.finish()?;
    Ok(op)
}

fn put_holder(e: &mut Encoder, h: &Holder) {
    e.u128(h.txn.0).u8(h.mode as u8);
    put_hlc(e, h.ts);
    e.bool(h.ahead);
}

fn get_holder(d: &mut Decoder<'_>) -> Decoded<Holder> {
    Ok(Holder { txn: get_txn(d)?, mode: get_mode(d)?, ts: get_hlc(d)?, ahead: d.bool()? })
}

fn put_refusal(e: &mut Encoder, r: &Refusal) {
    match r {
        Refusal::Held(holders) => put_all(e.u8(0), holders, put_holder),
        Refusal::Exists(value) => {
            e.u8(1).bytes(value);
        }
        Refusal::Changed { value, own } => {
            put_opt(e.u8(2), value.as_ref(), put_vec);
            e.bool(*own);
        }
    }
}

fn get_refusal(d: &mut Decoder<'_>) -> Decoded<Refusal> {
    let offset = d.position();
    Ok(match d.u8()? {
        0 => Refusal::Held(get_all(d, get_holder)?),
        1 => Refusal::Exists(get_vec(d)?),
        2 => Refusal::Changed { value: get_opt(d, get_vec)?, own: d.bool()? },
        _ => return Err(DecodeError::InvalidValue { offset }),
    })
}

fn put_peeked(e: &mut Encoder, p: &Peeked) {
    e.bytes(&p.key);
    put_opt(e, p.committed.as_ref(), |e, (ts, value)| {
        put_hlc(e, *ts);
        put_opt(e, value.as_ref(), put_vec);
    });
    put_opt(e, p.writing.as_ref(), |e, (txn, values)| {
        put_all(e.u128(txn.0), values, |e, (order, value)| {
            put_opt(e.u32(*order), value.as_ref(), put_vec);
        });
    });
    put_all(e, &p.locks, put_lock);
    put_hlc(e, p.ts);
}

fn get_peeked(d: &mut Decoder<'_>) -> Decoded<Peeked> {
    Ok(Peeked {
        key: get_vec(d)?,
        committed: get_opt(d, |d| Ok((get_hlc(d)?, get_opt(d, get_vec)?)))?,
        writing: get_opt(d, |d| {
            Ok((get_txn(d)?, get_all(d, |d| Ok((d.u32()?, get_opt(d, get_vec)?)))?))
        })?,
        locks: get_all(d, get_lock)?,
        ts: get_hlc(d)?,
    })
}

/// The bytes of an answer.
#[must_use]
pub fn encode_reply(reply: &RowReply) -> Vec<u8> {
    let mut e = Encoder::new();
    match reply {
        RowReply::Written(ts) => put_hlc(e.u8(0), *ts),
        RowReply::Refused(at, why) => put_refusal(e.u8(1).u32(*at), why),
        RowReply::Locked(ts, held, sights) => {
            put_hlc(e.u8(2), *ts);
            put_all(&mut e, held, |e, (at, holders)| put_all(e.u32(*at), holders, put_holder));
            put_all(&mut e, sights, |e, (at, sight)| put_sight(e.u32(*at), sight));
        }
        RowReply::Released => {
            e.u8(3);
        }
        RowReply::Fresh => {
            e.u8(4);
        }
        RowReply::Stale => {
            e.u8(5);
        }
        RowReply::Meets(holders) => put_all(e.u8(6), holders, put_holder),
        RowReply::Peeked(keys, next) => {
            put_all(e.u8(7), keys, put_peeked);
            put_opt(&mut e, next.as_ref(), put_vec);
        }
        RowReply::Turn(come) => {
            e.u8(8).bool(*come);
        }
        RowReply::Waiting(waits) => put_all(e.u8(9), waits, |e, w| {
            e.bytes(&w.key).u128(w.txn.0).u8(w.mode as u8).u64(w.ticket);
            put_all(e, &w.on, put_txn);
        }),
        RowReply::Numbers { first, last } => {
            e.u8(10).i64(*first).i64(*last);
        }
        RowReply::At(state, left) => {
            put_opt(e.u8(11), state.as_ref(), |e, s| {
                e.i64(s.value).bool(s.called);
            });
            e.i64(*left);
        }
        RowReply::Exhausted(descending) => {
            e.u8(12).bool(*descending);
        }
        RowReply::Proved(ts) => put_opt(e.u8(13), ts.as_ref(), |e, ts| put_hlc(e, *ts)),
        RowReply::Committed(ts) => put_opt(e.u8(14), ts.as_ref(), |e, ts| put_hlc(e, *ts)),
    }
    e.finish()
}

/// Reads what [`encode_reply`] wrote.
///
/// # Errors
///
/// When the bytes are not an answer.
pub fn decode_reply(bytes: &[u8]) -> Decoded<RowReply> {
    let mut d = Decoder::new(bytes);
    let d = &mut d;
    let reply = match d.u8()? {
        0 => RowReply::Written(get_hlc(d)?),
        1 => RowReply::Refused(d.u32()?, get_refusal(d)?),
        2 => {
            let ts = get_hlc(d)?;
            let held = get_all(d, |d| Ok((d.u32()?, get_all(d, get_holder)?)))?;
            RowReply::Locked(ts, held, get_all(d, |d| Ok((d.u32()?, get_sight(d)?)))?)
        }
        3 => RowReply::Released,
        4 => RowReply::Fresh,
        5 => RowReply::Stale,
        6 => RowReply::Meets(get_all(d, get_holder)?),
        7 => RowReply::Peeked(get_all(d, get_peeked)?, get_opt(d, get_vec)?),
        8 => RowReply::Turn(d.bool()?),
        9 => RowReply::Waiting(get_all(d, |d| {
            Ok(Waiting {
                key: get_vec(d)?,
                txn: get_txn(d)?,
                mode: get_mode(d)?,
                ticket: d.u64()?,
                on: get_all(d, get_txn)?,
            })
        })?),
        10 => RowReply::Numbers { first: d.i64()?, last: d.i64()? },
        11 => {
            let state = get_opt(d, |d| Ok(State { value: d.i64()?, called: d.bool()? }))?;
            RowReply::At(state, d.i64()?)
        }
        12 => RowReply::Exhausted(d.bool()?),
        13 => RowReply::Proved(get_opt(d, get_hlc)?),
        14 => RowReply::Committed(get_opt(d, get_hlc)?),
        _ => return Err(DecodeError::InvalidValue { offset: 0 }),
    };
    d.finish()?;
    Ok(reply)
}
