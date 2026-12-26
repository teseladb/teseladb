//! The reads of a transaction (033 FR-001, FR-002): at the mark of a snapshot, or the last state of the keys.

use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::{IntentOwner, TxnId, TxnStatus, pred, record_key};
use teseladb_range::push::Known;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_range::rows::{Holder, LockMode, Peeked, RowEnd, RowOp, RowReply, sequence};
use teseladb_rel_core::error::{SqlError, SqlResult};

use super::ids::{txn_id, xid_of};
use super::write::{Name, counted};
use super::{Client, KEYS, Mark, TRIES, again, failed, unexpected};
use crate::port::{Ask, Cluster, Pieces, Read};

/// A value read, with the write that left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    /// Its bytes.
    pub bytes: Rc<[u8]>,
    /// The write.
    pub name: Name,
    /// The transaction that is writing it and has not ended, when it is another one.
    pub pending: Option<u64>,
}

/// Some rows, and the key to go on from: a scan backward goes on below it.
pub type Rows = (Vec<(Vec<u8>, Value)>, Option<Vec<u8>>);

/// Takes the name of the write off a stored value.
pub(crate) fn value(stored: &[u8], pending: Option<u64>) -> SqlResult<Value> {
    let (name, bytes) = Name::split(stored)
        .ok_or_else(|| SqlError::internal("a stored value without the name of its write"))?;
    Ok(Value { bytes: Rc::from(bytes), name, pending })
}

/// What a range gave of the part of an interval it has, and where to go on in it; `None` when it does not give it so.
type Part<T> = Option<Result<(T, Option<Vec<u8>>), RangeError>>;

/// A read of one range that stopped.
enum Stop {
    /// It goes again as it is.
    Again,
    /// The routes were old: it has to be cut again.
    Moved,
}

impl Client {
    /// Learns what stopped a read at a mark.
    fn unstop(&mut self, mark: &Mark, at: &[u8], e: RangeError) -> SqlResult<Stop> {
        match e {
            RangeError::ReadIntent { owners, .. } => {
                let txns: Vec<TxnId> = owners.iter().map(|o| o.txn).collect();
                for (r, owner) in self.push_all_above(&txns, mark.ts())?.iter().zip(owners) {
                    if r.status.is_final() {
                        // Whoever comes after does not find it.
                        self.clean(r, vec![owner.key]);
                    }
                }
                Ok(Stop::Again)
            }
            RangeError::ReadUncertain { ts } => {
                self.raise(mark, ts)?;
                Ok(Stop::Again)
            }
            e if again(&e) => {
                let moved = e == RangeError::OutOfRange;
                self.pause(at, &e)?;
                self.beat()?;
                Ok(if moved { Stop::Moved } else { Stop::Again })
            }
            e => Err(failed(&e)),
        }
    }

    /// Takes away what a transaction that ended left in some keys. Whether it can or not, readers know what it is.
    pub(super) fn clean(&self, r: &teseladb_range::intents::TxnRecord, keys: Vec<Vec<u8>>) {
        let undone = r.sql.as_ref().map(|s| s.undone.clone()).unwrap_or_default();
        let end = match r.status {
            TxnStatus::Committed => RowEnd::Committed(r.commit_ts, undone),
            TxnStatus::Aborted => RowEnd::Aborted,
            TxnStatus::Pending => return,
        };
        let _ = self.release_keys(r.txn, &end, &keys);
    }

    /// A read at a mark; with `elsewhere`, of keys where this transaction has nothing. One that reads for another does not
    /// know where that one wrote.
    fn read_at(&mut self, mark: &Mark, seen: Option<u32>, elsewhere: bool) -> Read {
        self.look_from(mark.ts());
        let uncertain_to = Some(mark.uncertain_to.get()).filter(|to| *to > mark.ts());
        let mut view = self.view(seen);
        view.rows.elsewhere = elsewhere && self.own.is_some();
        Read { ts: mark.ts(), uncertain_to, view }
    }

    /// Notes what a read at a mark found out, for when it has to be validated.
    fn noted(&self, mark: &Mark) {
        let left_out = self.known.iter().filter(|(_, k)| **k == Known::Pushed).map(|(t, _)| *t);
        mark.met.borrow_mut().extend(left_out);
    }

    /// The values of some keys at a mark, each in its place. `seen` is the order below which it sees its own writes;
    /// without it, all of them.
    pub fn get(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        keys: &[Vec<u8>],
    ) -> SqlResult<Vec<Option<Value>>> {
        let mut out = vec![None; keys.len()];
        let (mut left, mut places) = (Vec::new(), Vec::new());
        for (at, key) in keys.iter().enumerate() {
            match self.own_flying(key, seen)? {
                Some(own) => {
                    mark.reads.borrow_mut().key(key);
                    out[at] = own;
                }
                None => {
                    left.push(key.clone());
                    places.push(at);
                }
            }
        }
        for (at, found) in places.into_iter().zip(self.stored(mark, seen, &left)?) {
            out[at] = found.map(|bytes| value(&bytes, None)).transpose()?;
        }
        Ok(out)
    }

    /// What some counters have at a mark, or a little more: what the log has, which goes ahead of the numbers given.
    pub fn counted_at_most(&mut self, mark: &Mark, keys: &[Vec<u8>]) -> SqlResult<Vec<u64>> {
        let count = |stored: Option<Vec<u8>>| {
            let Some(bytes) = stored else { return Ok(0) };
            let state = sequence::decode(&bytes)
                .ok_or_else(|| SqlError::internal("a counter that cannot be read"))?;
            counted(state)
        };
        self.stored(mark, None, keys)?.into_iter().map(count).collect()
    }

    /// The bytes that some keys have at a mark, each in its place.
    fn stored(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        keys: &[Vec<u8>],
    ) -> SqlResult<Vec<Option<Vec<u8>>>> {
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
        let mut left: Vec<Vec<u8>> = order.iter().map(|i| keys[*i].clone()).collect();
        left.dedup();
        let mut found: Vec<Option<Vec<u8>>> = Vec::with_capacity(keys.len());
        let mut tries = 0;
        while !left.is_empty() {
            let part = self.by_range(&left)?.first().map_or(left.len(), |p| p.end);
            let elsewhere = !left[..part].iter().any(|key| self.has_touched(key));
            let read = self.read_at(mark, seen, elsewhere);
            match self.cluster.get(&left[..part], &read)? {
                Ok(values) => {
                    left.drain(..part).for_each(|k| mark.reads.borrow_mut().key(&k));
                    found.extend(values);
                    self.noted(mark);
                }
                Err(e) => {
                    let at = left[0].clone();
                    self.unstop(mark, &at, e)?;
                    tries += 1;
                    if tries > TRIES {
                        return Err(failed(&RangeError::Timeout));
                    }
                }
            }
        }
        self.go_on()?;
        let mut out = vec![None; keys.len()];
        let mut place = 0;
        for (n, at) in order.iter().enumerate() {
            // One asked for twice was read once.
            place += usize::from(n > 0 && keys[order[n - 1]] != keys[*at]);
            out[*at].clone_from(&found[place]);
        }
        Ok(out)
    }

    /// The next rows of an interval at a mark, `limit` at most, from its end when `backward`. It may give none and a key
    /// to go on from.
    pub fn scan(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        (start, end): (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> SqlResult<Rows> {
        for _ in 0..TRIES {
            let (from, to, more) = self.first_part(start, end, backward)?;
            let elsewhere = !self.has_touched_in((&from, &to));
            let read = self.read_at(mark, seen, elsewhere);
            let page = match self.cluster.scan((&from, &to), &read, limit, backward)? {
                Ok(page) => page,
                Err(e) => {
                    self.unstop(mark, &from, e)?;
                    continue;
                }
            };
            let (rows, next) = self.with_flying(page, (&from, &to), seen, (limit, backward));
            // What was looked at: up to where it goes on, or all of the part.
            let looked = match (&next, backward) {
                (None, _) => (from.clone(), to.clone()),
                (Some(k), false) => (from.clone(), k.clone()),
                (Some(k), true) => (k.clone(), to.clone()),
            };
            mark.reads.borrow_mut().span(looked.0, looked.1);
            self.noted(mark);
            self.go_on()?;
            let rows = rows.into_iter().map(|(k, v)| Ok((k, value(&v, None)?)));
            let border = if backward { from } else { to };
            return Ok((rows.collect::<SqlResult<_>>()?, next.or(more.then_some(border))));
        }
        Err(failed(&RangeError::Timeout))
    }

    /// The next part of an interval at a mark as one range gives it, forward.
    fn scan_part<T>(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        (start, end): (&[u8], &[u8]),
        ask: impl Fn(&dyn Cluster, (&[u8], &[u8]), &Read) -> SqlResult<Part<T>>,
    ) -> SqlResult<Option<(T, Option<Vec<u8>>)>> {
        for _ in 0..TRIES {
            let (from, to, more) = self.first_part(start, end, false)?;
            self.land_in((&from, &to), seen)?;
            let elsewhere = !self.has_touched_in((&from, &to));
            let read = self.read_at(mark, seen, elsewhere);
            let (found, next) = match ask(&*self.cluster, (&from, &to), &read)? {
                None => return Ok(None),
                Some(Ok(part)) => part,
                Some(Err(e)) => {
                    self.unstop(mark, &from, e)?;
                    continue;
                }
            };
            // All that was looked at, also the rows that are not in the answer.
            mark.reads.borrow_mut().span(from, next.clone().unwrap_or_else(|| to.clone()));
            self.noted(mark);
            self.go_on()?;
            return Ok(Some((found, next.or(more.then_some(to)))));
        }
        Err(failed(&RangeError::Timeout))
    }

    /// The next rows of an interval at a mark, about `limit`, those of whole blocks by their columns (032 FR-013). `None`
    /// when the range only gives them one by one.
    pub fn scan_columns(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        span: (&[u8], &[u8]),
        limit: usize,
    ) -> SqlResult<Option<Pieces>> {
        self.scan_part(mark, seen, span, |cluster, span, read| {
            cluster.scan_rows_columns(span, read, limit)
        })
    }

    /// The next keys of an interval that changed since a mark, about `limit`, as they are at another one. `None` when the
    /// range no longer has the history from it on.
    pub fn changed(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        span: (&[u8], &[u8]),
        (since, limit): (Hlc, usize),
    ) -> SqlResult<Option<(ChangedPage, Option<Vec<u8>>)>> {
        let own = match self.first {
            // Whoever reads for another one does not know where that one wrote.
            None if self.whose().is_some() && self.is_reader() => Hlc::default(),
            first => first.map_or(since, pred),
        };
        let since = Since { all: since, own };
        self.scan_part(mark, seen, span, |cluster, span, read| {
            let page = cluster.changed_rows(span, read, since, limit)?.transpose();
            Ok(page.map(|page| page.map(|p| (ChangedPage { next: None, ..p.clone() }, p.next))))
        })
    }

    /// What a program makes of the next rows of an interval at a mark, in the range that has them (032 FR-008). `None` when
    /// it has to be done here.
    pub fn pushdown(
        &mut self,
        mark: &Mark,
        seen: Option<u32>,
        span: (&[u8], &[u8]),
        (program, room): (&Program, Room),
    ) -> SqlResult<Option<pushdown::Page>> {
        let part = self.scan_part(mark, seen, span, |cluster, span, read| {
            let page = cluster.pushdown(span, read, program, room)?;
            Ok(page.map(|page| {
                page.map(|mut page| {
                    let next = page.next.take();
                    (page, next)
                })
            }))
        })?;
        Ok(part.map(|(page, next)| pushdown::Page { next, ..page }))
    }

    /// The first part of an interval in a direction that is of one range, and whether there is more.
    fn first_part(
        &self,
        start: &[u8],
        end: &[u8],
        backward: bool,
    ) -> SqlResult<(Vec<u8>, Vec<u8>, bool)> {
        let mut from = start.to_vec();
        loop {
            let border = self.cluster.range_end(&from)?;
            let last = border.is_empty() || border.as_slice() >= end;
            if last {
                let more = backward && from.as_slice() > start;
                return Ok((from, end.to_vec(), more));
            }
            if !backward {
                return Ok((from, border, true));
            }
            from = border;
        }
    }

    /// The last state of some keys of an interval, `limit` at most: what is committed, or what the transaction itself
    /// wrote. With `dirty`, what others are writing comes instead, with who does.
    pub fn latest(
        &mut self,
        (start, end): (&[u8], &[u8]),
        limit: u32,
        dirty: bool,
    ) -> SqlResult<Rows> {
        if let Some(own) = self.own_flying_in((start, end))? {
            self.go_on()?;
            return Ok((own.map(|v| (start.to_vec(), v)).into_iter().collect(), None));
        }
        let (keys, next) = self.peek((start, end), limit)?;
        self.go_on()?;
        let mut rows = Vec::with_capacity(keys.len());
        for p in keys {
            let key = p.key.clone();
            if let Some(v) = self.last_of(p, dirty)? {
                rows.push((key, v));
            }
        }
        Ok((rows, next))
    }

    /// Takes away what the transaction that stops a read of an interval of one range left from there to its end, if it ended or
    /// has said nothing for too long: whether it did.
    pub(crate) fn take_left(&mut self, owner: &IntentOwner, end: &[u8]) -> SqlResult<bool> {
        let op = RowOp::Peek { span: (owner.key.clone(), end.to_vec()), limit: KEYS as u32 };
        let ask = Ask { at: owner.key.clone(), op: TxnOp::Rows(Box::new(op)) };
        // Whoever reads tries again what the range could not do.
        let Some(Ok(Reply::Rows(there))) = self.cluster.send(vec![ask])?.pop() else {
            return Ok(false);
        };
        let RowReply::Peeked(there, _) = *there else { return Ok(false) };
        let is_its = |p: &Peeked| {
            p.writing.as_ref().is_some_and(|w| w.0 == owner.txn)
                || p.locks.iter().any(|l| l.txn == owner.txn)
        };
        let batch: Vec<Vec<u8>> = there.into_iter().filter(is_its).map(|p| p.key).collect();
        let holder = Holder { txn: owner.txn, mode: LockMode::Update, ts: owner.ts, ahead: false };
        Ok(self.cleaned((&owner.key, &batch), &[holder])? > 0)
    }

    /// Some keys of an interval as they are, `limit` at most, and where to go on.
    pub fn peek(
        &self,
        (start, end): (&[u8], &[u8]),
        limit: u32,
    ) -> SqlResult<(Vec<Peeked>, Option<Vec<u8>>)> {
        let span = (start.to_vec(), end.to_vec());
        let op = TxnOp::Rows(Box::new(RowOp::Peek { span, limit }));
        match self.one(start.to_vec(), op)? {
            Ok(Reply::Rows(r)) => match *r {
                RowReply::Peeked(keys, next) => Ok((keys, next)),
                other => Err(SqlError::internal(format!("unexpected {other:?}"))),
            },
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// The last state of a key.
    fn last_of(&mut self, p: Peeked, dirty: bool) -> SqlResult<Option<Value>> {
        let committed = p.committed.and_then(|(_, v)| v);
        let Some((txn, values)) = p.writing else {
            return committed.map(|v| value(&v, None)).transpose();
        };
        let own = self.whose() == Some(txn);
        let (known, undone) = match own {
            true => (Known::Pushed, self.orders.undone().clone()),
            false => (self.state_of(txn)?, self.undone.get(&txn).cloned().unwrap_or_default()),
        };
        let stands = |o: u32| !teseladb_range::rows::is_undone(&undone, o);
        let written = values.into_iter().rev().find(|(o, _)| stands(*o)).map(|(_, v)| v);
        let pending = || xid_of(txn).filter(|_| !own);
        match (written, known) {
            (Some(v), Known::Pushed) if own || dirty => {
                match v {
                    Some(v) => value(&v, pending()).map(Some),
                    // It is being removed: the row is there until whoever does it commits.
                    None if own => Ok(None),
                    None => {
                        let v = committed.map(|v| value(&v, pending()));
                        v.transpose()
                    }
                }
            }
            (Some(v), Known::Committed(_)) => v.map(|v| value(&v, None)).transpose(),
            _ => committed.map(|v| value(&v, None)).transpose(),
        }
    }

    /// How a transaction is now, without changing it: `Pushed` for one that goes on.
    pub(super) fn state_of(&mut self, txn: TxnId) -> SqlResult<Known> {
        if let Some(k @ (Known::Committed(_) | Known::Aborted)) = self.known.get(&txn) {
            return Ok(*k);
        }
        match self.one(record_key(txn), TxnOp::ReadRecord { txn })? {
            Ok(Reply::Record(r)) if r.status.is_final() => Ok(self.learn(&r)),
            Ok(Reply::Record(r)) => {
                if let Some(sql) = &r.sql {
                    self.undone.insert(txn, sql.undone.clone());
                }
                Ok(Known::Pushed)
            }
            // Its record has not got there yet.
            Err(RangeError::NoSuchTransaction) => Ok(Known::Pushed),
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// How the transaction of a number ended; `None` when it has not, or nothing is known of it any more.
    pub fn outcome(&mut self, xid: u64) -> SqlResult<Option<bool>> {
        let txn = txn_id(xid);
        if let Some(Known::Committed(_)) = self.known.get(&txn) {
            return Ok(Some(true));
        }
        match self.record_now(txn)?.map(|r| r.status) {
            Some(TxnStatus::Committed) => Ok(Some(true)),
            Some(TxnStatus::Pending) => Ok(None),
            // One that commits with one entry has no record of its own: who met it may have left one.
            other => Ok(match self.decided_somewhere(txn)? {
                Some(_) => Some(true),
                None => other.map(|_| false),
            }),
        }
    }

    /// The mark of the newest thing it wrote.
    pub fn floor(&self) -> Hlc {
        self.floor
    }
}
