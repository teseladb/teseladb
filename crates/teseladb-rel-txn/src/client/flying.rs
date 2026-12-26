//! What a transaction left in the ranges before a majority had it (033 FR-004): its statements do not wait for the logs, and
//! its commit, or whatever makes it stand, first asks the ranges whether all of it is there (`spec/tla/FlyingWrites.tla`).
//! What is of one range may be only in the memory of its leader, and then the commit is the only entry of the transaction
//! (`spec/tla/KeptWrites.tla`).

use std::collections::BTreeMap;
use std::ops::{Bound, Range};

use teseladb_hlc::Hlc;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::{IntentOp, TxnId, TxnStatus, record_key};
use teseladb_range::rows::{Expect, Left, LockMode, RowEnd, RowOp, RowReply, RowWrite};
use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::states;

use super::read::{Value, value};
use super::{Client, Own, TRIES, again, change_of, failed, lost, unexpected};
use crate::port::{Ask, CommitWay, JointAsk, Page, Together};

/// The most keys a request leaves behind. A longer one waits for its majority, which costs it less than asking for each key.
const BATCH_KEYS: usize = 64;
/// The most keys that it leaves in the memory of the leaders, which are also those that a commit of one entry writes.
const MEMORY_KEYS: usize = 64;
/// The most keys, and bytes of them and of their values, that fly before something waits for them.
const MOST_KEYS: usize = 1_000;
const MOST_BYTES: usize = 1 << 20;

/// No key of SQL is below this one.
const FIRST_KEY: &[u8] = &[1];

/// Something it left in a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Flight {
    key: Vec<u8>,
    order: u32,
    mode: LockMode,
    /// The value it wrote, or that it removed it; `None` for a lock alone.
    wrote: Option<Option<Vec<u8>>>,
    /// Whether the key had nothing before.
    is_new: bool,
}

impl Flight {
    pub(super) fn write(order: u32, write: RowWrite) -> Flight {
        let value = match write.op {
            IntentOp::Put { value, .. } => Some(value),
            IntentOp::Delete => None,
        };
        let is_new = write.expect == Expect::Absent;
        Flight { key: write.key, order, mode: write.mode, wrote: Some(value), is_new }
    }

    pub(super) fn lock(order: u32, mode: LockMode, key: Vec<u8>) -> Flight {
        Flight { key, order, mode, wrote: None, is_new: false }
    }

    fn bytes(&self) -> usize {
        self.key.len() + self.wrote.iter().flatten().map(Vec::len).sum::<usize>()
    }
}

/// What flies: for each key, everything it left there since the last time it landed, as it did it. What was before is seen
/// again when the last thing is undone.
#[derive(Debug, Default)]
pub(super) struct Flying {
    keys: BTreeMap<Vec<u8>, Vec<Flight>>,
    bytes: usize,
}

impl Flying {
    fn add(&mut self, flight: Flight) {
        self.bytes += flight.bytes();
        self.keys.entry(flight.key.clone()).or_default().push(flight);
    }

    fn landed(&mut self, key: &[u8]) {
        let flights = self.keys.remove(key).unwrap_or_default();
        self.bytes -= flights.iter().map(Flight::bytes).sum::<usize>();
    }

    fn is_full(&self) -> bool {
        self.keys.len() > MOST_KEYS || self.bytes > MOST_BYTES
    }

    /// What was written with some orders was undone: it no longer has to be there.
    pub(super) fn forget(&mut self, (from, to): (u32, u32)) {
        self.keys.retain(|_, flights| {
            flights.retain(|f| !(from..to).contains(&f.order));
            !flights.is_empty()
        });
        self.bytes = self.keys.values().flatten().map(Flight::bytes).sum();
    }

    /// The value of a key that it wrote and that a read below an order sees, or that it removed it.
    fn seen(&self, key: &[u8], seen: Option<u32>) -> Option<&Option<Vec<u8>>> {
        let flights = self.keys.get(key)?.iter().rev();
        let mut flights = flights.filter(|f| seen.is_none_or(|seen| f.order < seen));
        flights.find_map(|f| f.wrote.as_ref())
    }

    /// The keys of an interval with a value that a read below an order sees, with it.
    fn seen_in<'a>(
        &'a self,
        (start, end): (&[u8], &'a [u8]),
        seen: Option<u32>,
    ) -> impl Iterator<Item = (&'a Vec<u8>, &'a Option<Vec<u8>>)> {
        let keys = self.keys.range::<[u8], _>((Bound::Included(start), Bound::Unbounded));
        let keys = keys.map(|(k, _)| k).take_while(move |k| end.is_empty() || k.as_slice() < end);
        keys.filter_map(move |k| Some((k, self.seen(k, seen)?)))
    }

    /// What has to be in a key.
    fn left(&self, key: &[u8]) -> Option<Left> {
        let flights = self.keys.get(key)?;
        let mode = flights.iter().map(|f| f.mode).max()?;
        let order = flights.iter().rev().find(|f| f.wrote.is_some()).map(|f| f.order);
        Some(Left { key: key.to_vec(), mode, order })
    }

    /// Cuts parts of some keys so that the values of each one fit in an entry.
    fn cut(&self, keys: &[Vec<u8>], parts: Vec<Range<usize>>) -> Vec<Range<usize>> {
        let of =
            |at: usize| self.keys.get(&keys[at]).into_iter().flatten().map(Flight::bytes).sum();
        let mut out = Vec::with_capacity(parts.len());
        for part in parts {
            let (mut start, mut bytes) = (part.start, 0usize);
            for at in part.clone() {
                let more: usize = of(at);
                if at > start && bytes + more > MOST_BYTES {
                    out.push(start..at);
                    (start, bytes) = (at, 0);
                }
                bytes += more;
            }
            out.push(start..part.end);
        }
        out
    }

    /// What has to be in some keys.
    pub(super) fn left_in(&self, keys: &[Vec<u8>]) -> Vec<Left> {
        keys.iter().filter_map(|k| self.left(k)).collect()
    }
}

impl Client {
    /// Whether it may be told of something before a majority has it: only who commits finds out if that was lost.
    pub(super) fn may_fly(&self) -> bool {
        self.holder.is_none() && self.trying.is_none()
    }

    fn flies(&self, keys: usize) -> bool {
        self.may_fly() && keys <= BATCH_KEYS
    }

    /// Whether what it does in some keys may stay in the memory of their leaders until it commits.
    pub(super) fn in_memory(&self, keys: usize) -> bool {
        self.flies(keys) && self.flying.keys.len() + keys <= MEMORY_KEYS
    }

    /// Sends the writes or the locks of a statement. What says that it was answered before a majority had it goes to
    /// [`Client::flew`].
    pub(super) fn leave_behind(
        &mut self,
        asks: Vec<Ask>,
        keys: usize,
    ) -> SqlResult<(Vec<Result<Reply, RangeError>>, bool)> {
        let flies = self.flies(keys);
        self.in_log |= !self.in_memory(keys);
        let answers = if flies { self.cluster.send_soon(asks) } else { self.cluster.send(asks) };
        Ok((answers?, flies))
    }

    /// Notes what a request left.
    pub(super) fn flew(&mut self, flights: impl IntoIterator<Item = Flight>) {
        flights.into_iter().for_each(|f| self.flying.add(f));
    }

    /// Waits for everything that flies once it is much.
    pub(super) fn land_much(&mut self) -> SqlResult<()> {
        if self.flying.is_full() { self.proved(self.flown(), false) } else { Ok(()) }
    }

    /// Waits for what flies over an interval and a read sees: a range only reads by columns, or makes something of its rows,
    /// with what is in its log.
    pub(crate) fn land_in(&mut self, span: (&[u8], &[u8]), seen: Option<u32>) -> SqlResult<()> {
        let keys = self.flying.seen_in(span, seen).map(|(k, _)| k.clone()).collect();
        self.proved(keys, false)
    }

    /// The keys and the bytes that what it wrote adds to an interval, while all of it is only in the memory of the leaders;
    /// `None` when some is in their logs, where it is counted.
    pub(crate) fn flown_in(&self, span: (&[u8], &[u8])) -> Option<(i64, i64)> {
        if self.in_log {
            return None;
        }
        let of = |key: &[u8], v: &Option<Vec<u8>>| {
            let flights = self.flying.keys.get(key).into_iter().flatten();
            let was_there = !flights.filter(|f| f.wrote.is_some()).take(1).any(|f| f.is_new);
            let bytes = v.as_ref().map_or(0, |v| (key.len() + v.len()) as i64);
            // One that is written again takes about what it did.
            match (was_there, v) {
                (false, Some(_)) => (1, bytes),
                (true, None) => (-1, -(key.len() as i64)),
                _ => (0, 0),
            }
        };
        let own = self.flying.seen_in(span, None).map(|(k, v)| of(k, v));
        Some(own.fold((0, 0), |(keys, bytes), (k, b)| (keys + k, bytes + b)))
    }

    /// A page of the rows of an interval in the logs, with what flies over it and a read sees in its place: `limit` rows at
    /// most.
    pub(super) fn with_flying(
        &self,
        (rows, next): Page,
        (from, to): (&[u8], &[u8]),
        seen: Option<u32>,
        (limit, backward): (usize, bool),
    ) -> Page {
        // Only over what the page looked at: up to where it goes on.
        let (from, to) = match &next {
            Some(k) if backward => (k.as_slice(), to),
            Some(k) => (from, k.as_slice()),
            None => (from, to),
        };
        let own: Vec<_> = self.flying.seen_in((from, to), seen).collect();
        if own.is_empty() {
            return (rows, next);
        }
        let mut merged: BTreeMap<Vec<u8>, Vec<u8>> = rows.into_iter().collect();
        for (key, wrote) in own {
            match wrote {
                Some(v) => merged.insert(key.clone(), v.clone()),
                None => merged.remove(key),
            };
        }
        let mut rows: Vec<_> = match backward {
            true => merged.into_iter().rev().collect(),
            false => merged.into_iter().collect(),
        };
        if rows.len() <= limit {
            return (rows, next);
        }
        rows.truncate(limit);
        let last =
            rows.last().map(|(k, _)| if backward { k.clone() } else { [k, &[0][..]].concat() });
        (rows, last)
    }

    fn flown(&self) -> Vec<Vec<u8>> {
        self.flying.keys.keys().cloned().collect()
    }

    /// Waits until all it left is in the logs of a majority, with its record.
    ///
    /// # Errors
    ///
    /// 40001: some of it was lost with the leader of its range, or another node undid it.
    pub(super) fn land(&mut self) -> SqlResult<()> {
        self.proved(self.flown(), true)
    }

    /// Waits until what flies over some keys is in the logs of a majority. With `record` its record goes too, at the same
    /// time: the same syncs take them.
    fn proved(&mut self, mut keys: Vec<Vec<u8>>, record: bool) -> SqlResult<()> {
        let Some(own) = self.own else { return Ok(()) };
        let txn = own.id;
        for _ in 0..TRIES {
            let begins = record && !self.pulse.is_recorded();
            if keys.is_empty() && !begins {
                return Ok(());
            }
            self.in_log |= !keys.is_empty();
            let parts = self.flying.cut(&keys, self.by_range(&keys)?);
            let asks = parts.iter().map(|p| {
                let op = RowOp::Prove { txn, left: self.flying.left_in(&keys[p.clone()]) };
                Ask { at: keys[p.start].clone(), op: TxnOp::Rows(Box::new(op)) }
            });
            let begin = begins.then(|| change_of(txn, self.pulse.first()));
            let mut answers = self.cluster.send(asks.chain(begin).collect())?;
            match answers.pop_if(|_| begins) {
                Some(Ok(Reply::Record(r))) if r.status == TxnStatus::Pending => {
                    self.pulse.recorded();
                }
                Some(Ok(Reply::Record(_))) => return Err(lost()),
                Some(Ok(other)) => return Err(unexpected(&other)),
                Some(Err(e)) if again(&e) => self.pause(&record_key(txn), &e)?,
                Some(Err(e)) => return Err(failed(&e)),
                None => {}
            }
            let mut rest = Vec::new();
            for (p, answer) in parts.into_iter().zip(answers) {
                match answer {
                    Ok(Reply::Rows(r)) => match *r {
                        RowReply::Proved(Some(at)) => {
                            self.floor = self.floor.max(at);
                            keys[p].iter().for_each(|k| self.flying.landed(k));
                        }
                        // Faulty variant: it commits whatever became of what it left.
                        #[cfg(teseladb_bug = "commit_before_landing")]
                        RowReply::Proved(None) => {
                            keys[p].iter().for_each(|k| self.flying.landed(k));
                        }
                        #[cfg(not(teseladb_bug = "commit_before_landing"))]
                        RowReply::Proved(None) => return Err(gone()),
                        other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
                    },
                    Ok(other) => return Err(unexpected(&other)),
                    Err(e) if again(&e) => {
                        self.pause(&keys[p.start], &e)?;
                        rest.extend_from_slice(&keys[p]);
                    }
                    Err(e) => return Err(failed(&e)),
                }
            }
            keys = rest;
        }
        Err(failed(&RangeError::Timeout))
    }

    /// Commits with one entry, which writes its values, when all it did is in the memory of the leader of one range: the mark
    /// of the commit. `None` when it is not so, and it has to commit by its record.
    pub(super) fn commit_there(&mut self, own: Own, soon: bool) -> SqlResult<Option<Hlc>> {
        if self.pulse.is_recorded() || self.in_log || self.flying.is_full() || !self.may_fly() {
            return Ok(None);
        }
        let keys: Vec<Vec<u8>> = self.flying.keys.keys().cloned().collect();
        for _ in 0..TRIES {
            if keys.is_empty() {
                return Ok(None);
            }
            let parts = self.by_range(&keys)?;
            if parts.len() > 1 {
                return self.commit_together(own, soon, &keys, &parts);
            }
            self.way = CommitWay::OneRange;
            let commit = RowOp::Commit {
                txn: own.id,
                left: self.flying.left_in(&keys),
                undone: self.orders.undone().clone(),
                floor: self.floor.max(self.cluster.now()),
            };
            // From here on it may have committed, whatever is answered.
            self.may_be_done = Some(keys[0].clone());
            let ask = Ask { at: keys[0].clone(), op: TxnOp::Rows(Box::new(commit)) };
            let answers = match soon {
                true => self.cluster.send_soon(vec![ask]),
                false => self.cluster.send(vec![ask]),
            };
            match answers?.pop() {
                Some(Ok(Reply::Rows(r))) => match *r {
                    RowReply::Committed(at) => return Ok(at),
                    other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
                },
                Some(Ok(other)) => return Err(unexpected(&other)),
                Some(Err(e)) if again(&e) => self.pause(&keys[0], &e)?,
                Some(Err(e)) => return Err(failed(&e)),
                None => return Err(SqlError::internal("a request without an answer")),
            }
        }
        Err(failed(&RangeError::Timeout))
    }

    /// Commits with an entry in each of its ranges, all at one mark, when the node can (FR-022): the mark of the commit.
    /// `None` when a range refused, and it has to commit by its record.
    fn commit_together(
        &mut self,
        own: Own,
        soon: bool,
        keys: &[Vec<u8>],
        parts: &[Range<usize>],
    ) -> SqlResult<Option<Hlc>> {
        let (undone, floor) = (self.orders.undone().clone(), self.floor.max(self.cluster.now()));
        let ask = |part: &Range<usize>| JointAsk {
            at: keys[part.start].clone(),
            txn: own.id,
            left: self.flying.left_in(&keys[part.clone()]),
            undone: undone.clone(),
            floor,
        };
        let asks: Vec<JointAsk> = parts.iter().map(ask).collect();
        // A range where it wrote keeps how it ended, for whoever loses the answer. One where it only locked rows keeps
        // nothing, so a transaction that wrote nowhere commits by its record.
        let Some(written) = asks.iter().find(|ask| ask.writes()) else { return Ok(None) };
        // From here on it may have committed, whatever is answered.
        self.may_be_done = Some(written.at.clone());
        self.way = CommitWay::Joint;
        match self.cluster.commit_together(asks, soon)? {
            Together::Committed(at) => Ok(Some(at)),
            // No range has anything of it.
            Together::Refused => {
                self.may_be_done = None;
                Ok(None)
            }
            Together::Unknown(e) => Err(failed(&e)),
        }
    }

    /// When a transaction committed with one entry in the range of a key, if it did.
    fn decided(&self, txn: TxnId, key: Vec<u8>) -> SqlResult<Option<Hlc>> {
        let op = RowOp::Decided { txn, key: key.clone() };
        match self.one(key, TxnOp::Rows(Box::new(op)))? {
            Ok(Reply::Rows(r)) => match *r {
                RowReply::Committed(at) => Ok(at),
                other => Err(SqlError::internal(format!("unexpected {other:?}"))),
            },
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// The same, in whatever range.
    pub(super) fn decided_somewhere(&self, txn: TxnId) -> SqlResult<Option<Hlc>> {
        let mut start = FIRST_KEY.to_vec();
        loop {
            if let Some(at) = self.decided(txn, start.clone())? {
                return Ok(Some(at));
            }
            start = self.cluster.range_end(&start)?;
            if start.is_empty() {
                return Ok(None);
            }
        }
    }

    /// Undoes one without a record: nobody can commit it once what it left is not there. When its commit was sent, the mark
    /// at which it was made before that, if it was.
    pub(super) fn undo_there(&mut self, own: Own) -> SqlResult<Option<Hlc>> {
        let keys: Vec<Vec<u8>> = self.keys.keys().cloned().collect();
        let released = self.release_keys(own.id, &RowEnd::Aborted, &keys);
        let Some(key) = self.may_be_done.clone() else { return released.map(|()| None) };
        let known = released.and_then(|()| self.decided(own.id, key));
        // Faulty variant: it says that it was undone without asking.
        if cfg!(teseladb_bug = "undo_without_asking") {
            return known.map(|_| None);
        }
        known.map_err(|e| {
            let message = "it is not known whether the transaction committed";
            SqlError::new(states::TRANSACTION_RESOLUTION_UNKNOWN, message).detail(e.message)
        })
    }

    /// What came of its commit when something failed before its record had it: the mark if it was made after all.
    ///
    /// # Errors
    ///
    /// What failed, once it is sure that it did not commit, or 08007 when that cannot be known.
    pub(super) fn made_there(&mut self, own: Own, e: SqlError) -> SqlResult<Hlc> {
        if self.may_be_done.is_none() {
            return Err(e);
        }
        let made = self.undo_there(own)?;
        self.may_be_done = None;
        made.ok_or(e)
    }

    /// The value of a key that a read sees because the transaction wrote it and it still flies: the range would only give
    /// it once it landed. Nobody else can have changed it since.
    pub(super) fn own_flying(
        &self,
        key: &[u8],
        seen: Option<u32>,
    ) -> SqlResult<Option<Option<Value>>> {
        let wrote = self.flying.seen(key, seen);
        wrote.map(|v| v.as_deref().map(|v| value(v, None)).transpose()).transpose()
    }

    /// The same for the last state of an interval, when it is of one key.
    pub(super) fn own_flying_in(
        &self,
        (start, end): (&[u8], &[u8]),
    ) -> SqlResult<Option<Option<Value>>> {
        let one = end.strip_prefix(start) == Some(&[0]);
        if one { self.own_flying(start, None) } else { Ok(None) }
    }
}

pub(super) fn gone() -> SqlError {
    super::serialization("could not serialize access due to a change of leader")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrote(key: &[u8], order: u32, value: Option<&[u8]>) -> Flight {
        let mode = LockMode::Update;
        Flight {
            key: key.to_vec(),
            order,
            mode,
            wrote: Some(value.map(<[u8]>::to_vec)),
            is_new: false,
        }
    }

    #[test]
    fn a_read_sees_what_flies_from_below_its_order_and_that_was_not_undone() {
        let mut flying = Flying::default();
        flying.add(wrote(b"a", 3, Some(b"one")));
        flying.add(wrote(b"b", 4, None));
        flying.add(Flight::lock(5, LockMode::Share, b"c".to_vec()));

        assert_eq!(flying.seen(b"a", None), Some(&Some(b"one".to_vec())));
        assert_eq!(flying.seen(b"a", Some(4)), Some(&Some(b"one".to_vec())));
        assert_eq!(flying.seen(b"a", Some(3)), None);
        assert_eq!(flying.seen(b"b", None), Some(&None));
        assert_eq!(flying.seen(b"c", None), None, "a lock says nothing of the value");

        flying.add(wrote(b"a", 5, Some(b"two")));
        flying.add(Flight::lock(5, LockMode::Update, b"a".to_vec()));
        assert_eq!(flying.seen(b"a", None), Some(&Some(b"two".to_vec())));
        assert_eq!(flying.seen(b"a", Some(5)), Some(&Some(b"one".to_vec())));
        let keys = |span, seen| flying.seen_in(span, seen).map(|(k, _)| &k[..]).collect::<Vec<_>>();
        assert_eq!(keys((b"a", b"z"), None), [b"a", b"b"]);
        assert_eq!(keys((b"a", b""), Some(4)), [b"a"]);
        assert_eq!(flying.left(b"a").and_then(|l| l.order), Some(5));

        flying.forget((4, 6));
        assert_eq!(flying.seen(b"a", None), Some(&Some(b"one".to_vec())), "what was before");
        assert_eq!(flying.left(b"a").and_then(|l| l.order), Some(3));
        assert_eq!(flying.seen(b"b", None), None);
        assert_eq!(flying.keys.len(), 1);
    }

    #[test]
    fn its_bytes_go_with_what_flies() {
        let mut flying = Flying::default();
        flying.add(wrote(b"a", 1, Some(&[0; 100])));
        flying.add(wrote(b"a", 2, Some(&[0; 10])));
        flying.add(wrote(b"b", 3, Some(&[0; 20])));
        assert_eq!(flying.bytes, 133);
        flying.landed(b"a");
        assert_eq!(flying.bytes, 21);
        flying.forget((0, 9));
        assert_eq!(flying.bytes, 0);

        flying.add(wrote(b"a", 1, Some(&vec![0; MOST_BYTES])));
        assert!(flying.is_full());
        // Each part has to fit in an entry.
        flying.add(wrote(b"b", 2, Some(&[0; 9])));
        flying.add(wrote(b"c", 3, Some(&[0; 9])));
        let keys = [b"a", b"b", b"c"].map(|k| k.to_vec());
        let whole = std::iter::once(0..3).collect();
        assert_eq!(flying.cut(&keys, whole), [0..1, 1..3]);
    }
}
