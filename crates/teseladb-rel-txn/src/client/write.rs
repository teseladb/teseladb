//! The writes and the locks of a transaction, and how it waits for the others (033 FR-004, `spec/tla/RowLocks.tla`).

use std::collections::BTreeMap;

use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::intents::{IntentOp, Push, record_key};
use teseladb_range::rows::sequence::{Options, State};
use teseladb_range::rows::{
    Expect, Holder, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Writer,
};
use teseladb_rel_core::error::{SqlError, SqlResult};

use super::read::{Value, value};
use super::wait::Waits;
use super::{Client, TRIES, again, failed, unexpected};
use crate::port::Ask;

/// The type of the values of SQL.
const VALUE: u8 = 1;

/// The name of a write: the number of its transaction and its order, which no other write has. It goes before the bytes,
/// so it is the same before and after the commit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(pub [u8; Name::LEN]);

impl Name {
    /// Its bytes.
    pub const LEN: usize = 16;

    fn new(xid: u64, order: u32) -> Name {
        Name((u128::from(xid) << 64 | u128::from(order)).to_be_bytes())
    }

    /// The transaction that wrote it.
    pub fn xid(self) -> u64 {
        (u128::from_be_bytes(self.0) >> 64) as u64
    }

    /// The name and the bytes of a stored value.
    pub(super) fn split(stored: &[u8]) -> Option<(Name, &[u8])> {
        stored.split_first_chunk().map(|(name, bytes)| (Name(*name), bytes))
    }
}

/// What a write needs to find.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wants {
    /// Anything.
    #[default]
    Any,
    /// No value.
    Absent,
    /// What this write left.
    Name(Name),
}

/// A write of a key.
#[derive(Clone, Debug)]
pub struct Put {
    /// The key.
    pub key: Vec<u8>,
    /// Its value; `None` removes it.
    pub value: Option<Vec<u8>>,
    /// What it needs to find.
    pub wants: Wants,
    /// The lock it takes.
    pub mode: LockMode,
}

/// What came of a batch. `at` is the place of the write that stopped it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    /// All of it is written.
    Done(Name),
    /// The key had a value.
    Exists {
        /// The write.
        at: usize,
        /// The value.
        value: Value,
    },
    /// The key did not have what was expected.
    Changed {
        /// The write.
        at: usize,
        /// What it has.
        value: Option<Value>,
        /// Whether the transaction itself wrote it.
        own: bool,
    },
    /// Others hold the key and it does not wait.
    Blocked {
        /// The write.
        at: usize,
    },
}

/// What became of a part of a batch in its range.
enum Part {
    Done,
    /// It goes again.
    Again,
    /// None of it was written, for the write of this place.
    Refused(usize, Why),
}

/// Why a write could not be.
enum Why {
    /// Others hold its key.
    Held(Vec<Holder>),
    Stopped(Written),
}

impl Client {
    fn writer(&self, order: u32, snapshots: &[u32]) -> SqlResult<Writer> {
        let own = self.own.ok_or_else(|| SqlError::internal("a write without a transaction"))?;
        let undone = self.orders.undone().clone();
        // What was there before the batch itself too: it may be undone, or sent again.
        let keep = self.orders.keep(snapshots.iter().copied().chain([order]));
        Ok(Writer { txn: own.id, order, undone, keep })
    }

    /// Notes a key before anything is sent: an answer that is lost may have taken effect.
    pub(super) fn touch(&mut self, key: &[u8], order: u32) {
        self.spans.add(key);
        self.keys.insert(key.to_vec(), order);
    }

    /// Writes a batch, all or none, a key once at most. `snapshots` are the orders the open snapshots see up to.
    pub fn write(&mut self, puts: &[Put], snapshots: &[u32], waits: Waits) -> SqlResult<Written> {
        let written = self.write_all(puts, snapshots, waits);
        // Of one that failed nobody knows what it left.
        self.wrote |= written.is_err();
        self.unproved |= matches!(written, Ok(Written::Done(_)));
        self.settled(written)
    }

    fn write_all(&mut self, puts: &[Put], snapshots: &[u32], waits: Waits) -> SqlResult<Written> {
        let xid = self.xid()?;
        let order = self.orders.take()?;
        let name = Name::new(xid, order);
        puts.iter().for_each(|p| self.touch(&p.key, order));
        self.attempting()?;
        let mut left: Vec<usize> = (0..puts.len()).collect();
        let mut written = false;
        let mut since = BTreeMap::new();
        for _ in 0..TRIES {
            if left.is_empty() {
                return Ok(Written::Done(name));
            }
            left.sort_by(|a, b| puts[*a].key.cmp(&puts[*b].key));
            let keys: Vec<Vec<u8>> = left.iter().map(|i| puts[*i].key.clone()).collect();
            let parts = self.by_range(&keys)?;
            // Each range says which is the first that cannot be, in the order of the caller.
            parts.iter().for_each(|p| left[p.clone()].sort_unstable());
            let by = self.writer(order, snapshots)?;
            let asks = parts.iter().map(|p| {
                let writes = left[p.clone()].iter().map(|i| stored(&puts[*i], name)).collect();
                let op = RowOp::Write { by: by.clone(), writes };
                Ask { at: keys[p.start].clone(), op: TxnOp::Rows(Box::new(op)) }
            });
            let answers = self.cluster.send(asks.collect())?;
            let mut rest = Vec::new();
            // The first that cannot be, and the first of those nobody has answered for.
            let (mut first, mut unknown) = (None, usize::MAX);
            for (p, answer) in parts.into_iter().zip(answers) {
                match self.part(&left[p.clone()], &keys[p.start], answer)? {
                    Part::Done => {
                        written = true;
                        self.wrote = true;
                        continue;
                    }
                    Part::Again => unknown = unknown.min(left[p.start]),
                    Part::Refused(at, why) => {
                        if first.as_ref().is_none_or(|(before, _)| at < *before) {
                            first = Some((at, why));
                        }
                    }
                }
                rest.extend_from_slice(&left[p]);
            }
            left = rest;
            let why = match first.filter(|(at, _)| *at < unknown) {
                None => continue,
                Some((_, Why::Stopped(why))) => why,
                Some((at, Why::Held(holders))) => {
                    let key = &puts[at].key;
                    // It waits for whoever writes the key too, whose lock lets a weaker one through.
                    let mode = puts[at].mode.max(LockMode::NoKeyUpdate);
                    if waits.block {
                        self.wait_turn(key, mode, &holders, waits, &mut since)?;
                        continue;
                    }
                    // Whoever is in the way may have ended without anyone taking its locks away.
                    if self.freed(key, mode)? {
                        continue;
                    }
                    Written::Blocked { at }
                }
            };
            // The other ranges may have written their part.
            if let Some(gone) = self.orders.undo_from(order).filter(|_| written) {
                self.take_away(gone)?;
            }
            return Ok(why);
        }
        Err(failed(&teseladb_range::host::RangeError::Timeout))
    }

    /// Reads the answer of a range to a part of a batch, whose writes have these places.
    fn part(
        &mut self,
        places: &[usize],
        first: &[u8],
        answer: Result<Reply, teseladb_range::host::RangeError>,
    ) -> SqlResult<Part> {
        let reply = match answer {
            Ok(Reply::Rows(r)) => *r,
            Ok(other) => return Err(unexpected(&other)),
            Err(e) if again(&e) => {
                self.pause(first, &e)?;
                self.beat()?;
                return Ok(Part::Again);
            }
            Err(e) => return Err(failed(&e)),
        };
        let (at, why) = match reply {
            RowReply::Written(ts) => {
                self.floor = self.floor.max(ts);
                self.first = Some(self.first.map_or(ts, |first| first.min(ts)));
                return Ok(Part::Done);
            }
            RowReply::Refused(at, why) => (at, why),
            other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
        };
        let at = usize::try_from(at).ok().and_then(|at| places.get(at)).copied();
        let at = at.ok_or_else(|| SqlError::internal("a refusal of a write nobody sent"))?;
        let why = match why {
            Refusal::Held(holders) => Why::Held(holders),
            Refusal::Exists(v) => Why::Stopped(Written::Exists { at, value: value(&v, None)? }),
            Refusal::Changed { value: v, own } => {
                let value = v.map(|v| value(&v, None)).transpose()?;
                Why::Stopped(Written::Changed { at, value, own })
            }
        };
        Ok(Part::Refused(at, why))
    }

    /// Locks keys, each on its own: whether it holds each one. Only without waiting can one be left out.
    pub fn lock(&mut self, keys: &[Vec<u8>], mode: LockMode, waits: Waits) -> SqlResult<Vec<bool>> {
        let got = self.lock_all(keys, mode, waits);
        self.settled(got)
    }

    fn lock_all(&mut self, keys: &[Vec<u8>], mode: LockMode, waits: Waits) -> SqlResult<Vec<bool>> {
        self.own()?;
        let order = self.orders.take()?;
        let mut left: Vec<usize> = (0..keys.len()).collect();
        left.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
        keys.iter().for_each(|k| self.touch(k, order));
        let mut got = vec![true; keys.len()];
        let mut since = BTreeMap::new();
        for _ in 0..TRIES {
            if left.is_empty() {
                return Ok(got);
            }
            let sorted: Vec<Vec<u8>> = left.iter().map(|i| keys[*i].clone()).collect();
            let parts = self.by_range(&sorted)?;
            let by = self.writer(order, &[])?;
            let asks = parts.iter().map(|p| {
                let op = RowOp::Lock { by: by.clone(), mode, keys: sorted[p.clone()].to_vec() };
                Ask { at: sorted[p.start].clone(), op: TxnOp::Rows(Box::new(op)) }
            });
            let answers = self.cluster.send(asks.collect())?;
            let mut rest = Vec::new();
            let mut blocked: Option<(usize, Vec<Holder>)> = None;
            for (p, answer) in parts.into_iter().zip(answers) {
                let refused = match answer {
                    Ok(Reply::Rows(r)) => match *r {
                        RowReply::Locked(_, refused) => refused,
                        other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
                    },
                    Ok(other) => return Err(unexpected(&other)),
                    Err(e) if again(&e) => {
                        self.pause(&sorted[p.start], &e)?;
                        self.beat()?;
                        rest.extend_from_slice(&left[p]);
                        continue;
                    }
                    Err(e) => return Err(failed(&e)),
                };
                for (at, holders) in refused {
                    let at = usize::try_from(at).ok().and_then(|at| left[p.clone()].get(at));
                    let at = *at.ok_or_else(|| SqlError::internal("a lock nobody asked for"))?;
                    rest.push(at);
                    blocked = blocked.or(Some((at, holders)));
                }
            }
            if !waits.block && blocked.is_some() {
                // Those in the way may have ended without anyone taking their locks away.
                let mut freed = Vec::new();
                for at in rest {
                    match self.freed(&keys[at], mode)? {
                        true => freed.push(at),
                        false => got[at] = false,
                    }
                }
                left = freed;
                continue;
            }
            if let Some((at, holders)) = blocked {
                self.wait_turn(&keys[at], mode, &holders, waits, &mut since)?;
            }
            left = rest;
        }
        Err(failed(&teseladb_range::host::RangeError::Timeout))
    }

    /// Releases what it took of a key with one order and keeps the rest. With `then`, it goes on holding it so, without
    /// letting it go in between.
    pub fn unlock(&mut self, key: &[u8], order: u32, then: Option<LockMode>) -> SqlResult<()> {
        let id = self.own()?.id;
        self.orders.strike(order);
        if let Some(mode) = then {
            let held = self.lock(&[key.to_vec()], mode, Waits::default())?;
            if held == [true] {
                return Ok(());
            }
        }
        let end = RowEnd::Undone(vec![(order, order + 1)]);
        self.release_keys(id, &end, &[key.to_vec()])
    }

    /// Whether a key that others held is free once what those that ended left in it is taken away.
    fn freed(&mut self, key: &[u8], mode: LockMode) -> SqlResult<bool> {
        let id = self.own()?.id;
        let end = [key, &[0]].concat();
        let (keys, _) = self.peek((key, &end), 1)?;
        let Some(p) = keys.first() else { return Ok(false) };
        let others = p.locks.iter().filter(|l| l.txn != id && l.mode.conflicts(mode));
        let holders = others.map(|l| Holder { txn: l.txn, mode: l.mode, ts: p.ts });
        let holders: Vec<Holder> = holders.collect();
        Ok(!holders.is_empty() && self.cleaned(key, &holders)? == holders.len())
    }

    /// Takes away what those that ended left in a key, and gives how many they were. One that has said nothing for too
    /// long is undone.
    pub(super) fn cleaned(&mut self, key: &[u8], holders: &[Holder]) -> SqlResult<usize> {
        let mut ended = 0;
        for h in holders {
            let push = Push::AbortIfAbandoned { intent_ts: h.ts };
            let op = TxnOp::PushTxn { txn: h.txn, push };
            match self.one(record_key(h.txn), op)? {
                Ok(Reply::Record(r)) if r.status.is_final() => {
                    self.learn(&r);
                    self.clean(&r, vec![key.to_vec()]);
                    ended += 1;
                }
                Ok(Reply::Record(r)) => ended += usize::from(self.without_attempts(key, r)?),
                Ok(other) => return Err(unexpected(&other)),
                Err(e) => return Err(failed(&e)),
            }
        }
        Ok(ended)
    }

    /// Takes numbers from a counter, outside any transaction, and gives the first.
    pub fn reserve(&self, key: &[u8], count: u32) -> SqlResult<u64> {
        let options = Options { start: 0, increment: 1, min: 0, max: i64::MAX, cycle: false };
        match self.numbers(key, options, count)? {
            Some((first, _)) => {
                u64::try_from(first).map_err(|_| SqlError::internal("a counter below zero"))
            }
            None => Err(SqlError::internal("a counter without numbers left")),
        }
    }

    /// Takes numbers from a sequence, outside any transaction: the first and the last. `None` when it has no more.
    pub fn numbers(
        &self,
        key: &[u8],
        options: Options,
        cache: u32,
    ) -> SqlResult<Option<(i64, i64)>> {
        match self.sequence(key, RowOp::Next { key: key.to_vec(), options, cache })? {
            RowReply::Numbers { first, last } => Ok(Some((first, last))),
            RowReply::Exhausted(_) => Ok(None),
            other => Err(SqlError::internal(format!("unexpected {other:?}"))),
        }
    }

    /// Where a sequence is, `None` when it was never set nor gave a number, and how many it can give without writing in
    /// the log.
    pub fn last_number(&self, key: &[u8]) -> SqlResult<(Option<State>, i64)> {
        match self.sequence(key, RowOp::Last { key: key.to_vec() })? {
            RowReply::At(state, left) => Ok((state, left)),
            other => Err(SqlError::internal(format!("unexpected {other:?}"))),
        }
    }

    /// Sets a sequence, outside any transaction.
    pub fn set_number(&self, key: &[u8], state: State) -> SqlResult<()> {
        let State { value, called } = state;
        self.sequence(key, RowOp::Set { key: key.to_vec(), value, called }).map(drop)
    }

    fn sequence(&self, key: &[u8], op: RowOp) -> SqlResult<RowReply> {
        match self.one(key.to_vec(), TxnOp::Rows(Box::new(op)))? {
            Ok(Reply::Rows(r)) => Ok(*r),
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }
}

/// A write as the range takes it.
fn stored(p: &Put, name: Name) -> RowWrite {
    let op = match &p.value {
        Some(v) => IntentOp::Put { value_type: VALUE, value: [&name.0, v.as_slice()].concat() },
        None => IntentOp::Delete,
    };
    let expect = match p.wants {
        Wants::Any => Expect::Any,
        Wants::Absent => Expect::Absent,
        Wants::Name(n) => Expect::Write(n.0.to_vec()),
    };
    RowWrite { key: p.key.clone(), op, expect, mode: p.mode }
}
