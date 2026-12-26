//! The writes and the locks of a transaction, and how it waits for the others (033 FR-004, `spec/tla/RowLocks.tla`).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::intents::{IntentOp, TxnId};
use teseladb_range::rows::sequence::{Options, State};
use teseladb_range::rows::{
    Expect, Holder, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Sight, Writer,
};
use teseladb_rel_core::error::{SqlError, SqlResult};

use super::flying::{Flight, gone};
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

/// What came of locking a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Locked {
    /// Others hold it and it does not wait.
    Blocked,
    /// It is locked. It has what was expected, or nothing was.
    Done,
    /// It is locked, and it has this.
    Has {
        /// Its value.
        value: Option<Value>,
        /// Whether the transaction itself wrote it.
        own: bool,
        /// Whether it is what was expected.
        expected: bool,
    },
    /// It is locked, and only a read says what it has: another transaction that lets this one through wrote it.
    Unsure,
}

/// What a lock looks for in its keys: what each one is expected to have, none when nothing is, and whether it asks for the
/// values of all of them.
type Looks<'a> = (&'a [Wants], bool);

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
    /// Who writes, for a request over some keys of one of so many.
    fn writer(
        &self,
        order: u32,
        snapshots: &[u32],
        (keys, of): (&[Vec<u8>], usize),
    ) -> SqlResult<Writer> {
        let own = self.own.ok_or_else(|| SqlError::internal("a write without a transaction"))?;
        let undone = self.orders.undone().clone();
        // What was there before the batch itself too: it may be undone, or sent again.
        let keep = self.orders.keep(snapshots.iter().copied().chain([order]));
        let (in_memory, had) = (self.in_memory(of), self.flying.left_in(keys));
        Ok(Writer { txn: own.id, order, undone, keep, in_memory, had })
    }

    /// Notes a key before anything is sent: an answer that is lost may have taken effect.
    pub(super) fn touch(&mut self, key: &[u8], order: u32) {
        self.pulse.touch(key);
        self.keys.insert(key.to_vec(), order);
    }

    /// Writes a batch, all or none, a key once at most. `snapshots` are the orders the open snapshots see up to.
    pub fn write(&mut self, puts: &[Put], snapshots: &[u32], waits: Waits) -> SqlResult<Written> {
        let written = self.write_all(puts, snapshots, waits);
        let written = written.and_then(|written| self.go_on().map(|()| written));
        // Of one that failed nobody knows what it left.
        self.wrote |= written.is_err();
        self.unproved |= matches!(written, Ok(Written::Done(_)));
        self.settled(written)
    }

    fn write_all(&mut self, puts: &[Put], snapshots: &[u32], waits: Waits) -> SqlResult<Written> {
        let xid = self.xid()?;
        let mut order = self.orders.take()?;
        puts.iter().for_each(|p| self.touch(&p.key, order));
        self.attempting()?;
        self.land_much()?;
        let mut left: Vec<usize> = (0..puts.len()).collect();
        // Those that are not sent until the ones before them are written.
        let mut later: Vec<usize> = Vec::new();
        // The last place that was written.
        let mut last: Option<usize> = None;
        let mut since = BTreeMap::new();
        for _ in 0..TRIES {
            let name = Name::new(xid, order);
            if left.is_empty() {
                left = std::mem::take(&mut later);
            }
            if left.is_empty() {
                return Ok(Written::Done(name));
            }
            left.sort_by(|a, b| puts[*a].key.cmp(&puts[*b].key));
            let keys: Vec<Vec<u8>> = left.iter().map(|i| puts[*i].key.clone()).collect();
            let parts = self.by_range(&keys)?;
            // Each range says which is the first that cannot be, in the order of the caller.
            parts.iter().for_each(|p| left[p.clone()].sort_unstable());
            let asks = parts.iter().map(|p| {
                let by = self.writer(order, snapshots, (&keys[p.clone()], left.len()))?;
                let writes = left[p.clone()].iter().map(|i| stored(&puts[*i], name)).collect();
                let op = TxnOp::Rows(Box::new(RowOp::Write { by, writes }));
                Ok(Ask { at: keys[p.start].clone(), op })
            });
            let asks = asks.collect::<SqlResult<_>>()?;
            let (answers, flies) = self.leave_behind(asks, left.len())?;
            let mut rest = Vec::new();
            // The first that cannot be, and the first of those nobody has answered for.
            let (mut first, mut unknown) = (None, usize::MAX);
            for (p, answer) in parts.into_iter().zip(answers) {
                match self.part(&left[p.clone()], &keys[p.start], answer)? {
                    Part::Done => {
                        let wrote = left[p.clone()].iter().filter(|_| flies);
                        self.flew(wrote.map(|i| Flight::write(order, stored(&puts[*i], name))));
                        last = last.max(left[p].last().copied());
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
                        if self.cleaned((key, &keys), &holders)? > 0 {
                            continue;
                        }
                        if last.is_some_and(|last| last > at) {
                            // It waits without what comes after the key: whoever has the key may be going for that.
                            order = self.write_again(puts, order)?;
                            (left, later) = ((0..=at).collect(), (at + 1..puts.len()).collect());
                            last = None;
                            continue;
                        }
                        self.wait_turn(key, mode, &holders, waits, &mut since)?;
                        continue;
                    }
                    // Whoever is in the way may have ended without anyone taking its locks away.
                    if self.freed((key, &keys), &holders, &mut BTreeSet::new())? {
                        continue;
                    }
                    Written::Blocked { at }
                }
            };
            // The other ranges may have written their part.
            if let Some(gone) = self.orders.undo_from(order).filter(|_| last.is_some()) {
                self.take_away(gone)?;
            }
            return Ok(why);
        }
        Err(failed(&teseladb_range::host::RangeError::Timeout))
    }

    /// Undoes what was written of a batch, as going back to a savepoint does, and gives the order to send it again with.
    fn write_again(&mut self, puts: &[Put], order: u32) -> SqlResult<u32> {
        if let Some(gone) = self.orders.undo_from(order) {
            self.take_away(gone)?;
        }
        let order = self.orders.take()?;
        puts.iter().for_each(|p| self.touch(&p.key, order));
        Ok(order)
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
            // What it had in one of the keys was lost with the leader.
            RowReply::Proved(None) => return Err(gone()),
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
        let got = self.lock_seeing(keys, (&[], false), mode, waits)?;
        Ok(got.into_iter().map(|got| got != Locked::Blocked).collect())
    }

    /// Locks keys as [`Client::lock`] does, and says what those have that do not have what was expected, or all of them:
    /// whoever locks a row that it read does not have to read it again.
    pub fn lock_seeing(
        &mut self,
        keys: &[Vec<u8>],
        looks: Looks<'_>,
        mode: LockMode,
        waits: Waits,
    ) -> SqlResult<Vec<Locked>> {
        let got = self.lock_all(keys, looks, mode, waits);
        let got = got.and_then(|got| self.go_on().map(|()| got));
        self.settled(got)
    }

    fn lock_all(
        &mut self,
        keys: &[Vec<u8>],
        (wants, give): Looks<'_>,
        mode: LockMode,
        waits: Waits,
    ) -> SqlResult<Vec<Locked>> {
        self.own()?;
        let order = self.orders.take()?;
        let mut left: Vec<usize> = (0..keys.len()).collect();
        left.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
        keys.iter().for_each(|k| self.touch(k, order));
        self.land_much()?;
        let mut got = vec![Locked::Done; keys.len()];
        let mut since = BTreeMap::new();
        for _ in 0..TRIES {
            if left.is_empty() {
                return Ok(got);
            }
            let sorted: Vec<Vec<u8>> = left.iter().map(|i| keys[*i].clone()).collect();
            let parts = self.by_range(&sorted)?;
            let asks = parts.iter().map(|p| {
                let by = self.writer(order, &[], (&sorted[p.clone()], left.len()))?;
                let expect = left[p.clone()].iter().filter_map(|i| wants.get(*i)).map(expected);
                let (keys, expect) = (sorted[p.clone()].to_vec(), expect.collect());
                let op = RowOp::Lock { by, mode, keys, expect, give };
                Ok(Ask { at: sorted[p.start].clone(), op: TxnOp::Rows(Box::new(op)) })
            });
            let asks = asks.collect::<SqlResult<_>>()?;
            let (answers, flies) = self.leave_behind(asks, left.len())?;
            let mut rest = Vec::new();
            let mut blocked: Vec<(usize, Vec<Holder>)> = Vec::new();
            for (p, answer) in parts.into_iter().zip(answers) {
                let (refused, sights) = match answer {
                    Ok(Reply::Rows(r)) => match *r {
                        RowReply::Locked(_, refused, sights) => (refused, sights),
                        RowReply::Proved(None) => return Err(gone()),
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
                let held = |at: usize| !refused.iter().any(|(n, _)| *n as usize == at);
                let locked = sorted[p.clone()].iter().enumerate().filter(|(at, _)| held(*at));
                let locked = locked.filter(|_| flies);
                self.flew(locked.map(|(_, key)| Flight::lock(order, mode, key.clone())));
                let place = |at: u32| {
                    let at = usize::try_from(at).ok().and_then(|at| left[p.clone()].get(at));
                    at.copied().ok_or_else(|| SqlError::internal("a lock nobody asked for"))
                };
                for (at, sight) in sights {
                    got[place(at)?] = seen(sight)?;
                }
                for (at, holders) in refused {
                    blocked.push((place(at)?, holders));
                }
            }
            if waits.block {
                if let Some((at, holders)) = blocked.first() {
                    let key = &keys[*at];
                    if self.cleaned((key, &sorted), holders)? == 0 {
                        self.wait_turn(key, mode, holders, waits, &mut since)?;
                    }
                }
                rest.extend(blocked.into_iter().map(|(at, _)| at));
            } else {
                // Those in the way may have ended without anyone taking their locks away.
                let mut ended = BTreeSet::new();
                for (at, holders) in blocked {
                    match self.freed((&keys[at], &sorted), &holders, &mut ended)? {
                        true => rest.push(at),
                        false => got[at] = Locked::Blocked,
                    }
                }
            }
            rest.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
            left = rest;
        }
        Err(failed(&teseladb_range::host::RangeError::Timeout))
    }

    /// Releases what it took of a key with one order and keeps the rest. With `then`, it goes on holding it so, without
    /// letting it go in between.
    pub fn unlock(&mut self, key: &[u8], order: u32, then: Option<LockMode>) -> SqlResult<()> {
        let id = self.own()?.id;
        self.orders.strike(order);
        self.flying.forget((order, order + 1));
        if let Some(mode) = then {
            let held = self.lock(&[key.to_vec()], mode, Waits::default())?;
            if held == [true] {
                return Ok(());
            }
        }
        let end = RowEnd::Undone(vec![(order, order + 1)]);
        self.release_keys(id, &end, &[key.to_vec()])
    }

    /// Releases the last thing it took of a key.
    pub fn unlock_last(&mut self, key: &[u8]) -> SqlResult<()> {
        match self.keys.get(key).copied() {
            Some(order) => self.unlock(key, order, None),
            None => Ok(()),
        }
    }

    /// Whether a key may be asked for again: all that held it have ended, and what they left in it and in the rest of its
    /// batch is taken away. `ended` keeps those of the batch.
    fn freed(
        &mut self,
        keys: (&[u8], &[Vec<u8>]),
        holders: &[Holder],
        ended: &mut BTreeSet<TxnId>,
    ) -> SqlResult<bool> {
        for h in holders {
            if ended.contains(&h.txn) {
                continue;
            }
            if h.ahead {
                return Ok(false);
            }
            if self.cleaned(keys, std::slice::from_ref(h))? == 0 {
                return Ok(false);
            }
            ended.insert(h.txn);
        }
        Ok(true)
    }

    /// Takes away what those that hold a key and ended left in it and in the rest of its batch, whose keys are in their
    /// order, and gives how many they were. One that has said nothing for too long is undone. Those that only stand in line
    /// have left nothing.
    pub(super) fn cleaned(
        &mut self,
        (key, batch): (&[u8], &[Vec<u8>]),
        holders: &[Holder],
    ) -> SqlResult<usize> {
        let mut ended = 0;
        for h in holders.iter().filter(|h| !h.ahead) {
            self.beat()?;
            match self.record_unless_abandoned(h.txn, h.ts)? {
                Some(r) if r.status.is_final() => {
                    self.learn(&r);
                    self.clean(&r, batch.to_vec());
                    ended += 1;
                }
                Some(r) => ended += usize::from(self.without_attempts((key, batch), r)?),
                None => {}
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

    /// What a counter of [`Client::reserve`] has: the next one to take a number gets this.
    pub fn counted(&self, key: &[u8]) -> SqlResult<u64> {
        self.last_number(key)?.0.map_or(Ok(0), counted)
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

/// What a counter has, from where its sequence is.
pub(super) fn counted(state: State) -> SqlResult<u64> {
    let next = state.value.checked_add(i64::from(state.called));
    let next = next.and_then(|n| u64::try_from(n).ok());
    next.ok_or_else(|| SqlError::internal("a counter out of its limits"))
}

/// A write as the range takes it.
fn stored(p: &Put, name: Name) -> RowWrite {
    let op = match &p.value {
        Some(v) => IntentOp::Put { value_type: VALUE, value: [&name.0, v.as_slice()].concat() },
        None => IntentOp::Delete,
    };
    RowWrite { key: p.key.clone(), op, expect: expected(&p.wants), mode: p.mode }
}

fn expected(wants: &Wants) -> Expect {
    match wants {
        Wants::Any => Expect::Any,
        Wants::Absent => Expect::Absent,
        Wants::Name(n) => Expect::Write(n.0.to_vec()),
    }
}

fn seen(sight: Sight) -> SqlResult<Locked> {
    Ok(match sight {
        Sight::Unsure => Locked::Unsure,
        Sight::Value { value: v, own, expected } => {
            Locked::Has { value: v.map(|v| value(&v, None)).transpose()?, own, expected }
        }
    })
}
