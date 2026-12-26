//! How a transaction waits for the others (033 FR-004, FR-005, FR-007, FR-008): it says what it waits for, goes on saying
//! that it lives, looks for those that wait for it in turn and gives up when its time is over.

use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::intents::{Push, record_key};
use teseladb_range::push::Known;
use teseladb_range::rows::{Holder, LockMode, RowOp, RowReply};
use teseladb_rel_core::error::{SqlError, SqlResult};

use super::ids::{txn_id, xid_of};
use super::{Client, failed, unexpected};
use crate::deadlock::{Blocker, Wait};
use crate::locks::node::{Blocked, NodeAsk, Owner};
use crate::locks::{Object, SHARE};
use crate::port::Ask;
use crate::stall::{LONGEST_PAUSE_MS, SLICE_MS};

/// How a transaction waits for the others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    /// Whether it waits.
    pub block: bool,
    /// `lock_timeout`, 0 without one.
    pub lock_timeout_ms: u64,
    /// `deadlock_timeout`.
    pub deadlock_timeout_ms: u64,
    /// What it waits for and how; without it, for the end of whoever holds the row.
    pub what: Option<(Object, u8)>,
    /// Whether it has something already of what it waits for.
    pub more: bool,
}

/// What came of asking for the lock of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// It has it.
    Yes,
    /// Others have it, and it does not wait.
    No,
    /// Another that has something of the table goes first: it has to ask again from the beginning.
    Later,
}

impl Client {
    /// The wait is over, whatever came of it.
    pub(super) fn settled<T>(&mut self, result: SqlResult<T>) -> SqlResult<T> {
        self.stall.end(&*self.cluster);
        result
    }

    /// One more turn of a wait that began at a time: until when it may last.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    fn stall(
        &mut self,
        began_ms: u64,
        (object, mode): (Object, u8),
        mut on: Vec<(Blocker, bool)>,
        waits: Waits,
    ) -> SqlResult<u64> {
        self.beat()?;
        on.sort_unstable();
        on.dedup();
        self.schema.let_go();
        let wait = Wait { object, mode, on, since_ms: began_ms, dying: false, older: None };
        let mut stall = std::mem::take(&mut self.stall);
        let reorder = |object, first, second| self.put_before(object, first, second);
        let now = self.cluster.now().physical;
        let until = stall.turn(&*self.cluster, now, wait, waits, &reorder);
        self.stall = stall;
        until
    }

    /// Puts a session before another one among those who wait for an object in its range.
    fn put_before(&self, object: Object, first: u64, second: u64) -> SqlResult<()> {
        let Some(key) = object.key() else { return Ok(()) };
        let end = [&key[..], &[0]].concat();
        let ask = RowOp::Waiting { span: (key.clone(), end) };
        let waiting = match self.one(key.clone(), TxnOp::Rows(Box::new(ask)))? {
            Ok(Reply::Rows(r)) => match *r {
                RowReply::Waiting(waiting) => waiting,
                other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
            },
            Ok(other) => return Err(unexpected(&other)),
            Err(e) => return Err(failed(&e)),
        };
        let xids: Vec<(u64, Option<u64>)> =
            self.cluster.sessions()?.iter().map(|v| (v.session, v.xid)).collect();
        // The advisory locks are of a session and those of the tables of its transaction.
        let of = |session: u64| {
            let is = |b| match b {
                Blocker::Session(s) => s == session,
                Blocker::Xid(xid) => xids.contains(&(session, Some(xid))),
            };
            waiting.iter().map(|w| w.txn).find(|t| Blocker::of(*t).is_some_and(is))
        };
        let (Some(first), Some(second)) = (of(first), of(second)) else { return Ok(()) };
        let ahead = RowOp::Ahead { key: key.clone(), first, second };
        self.one(key, TxnOp::Rows(Box::new(ahead)))?.map(drop).map_err(|e| failed(&e))
    }

    /// Waits until it may ask again for a key others hold, none of which has ended. `since` keeps when it began to wait for
    /// each key.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    pub(super) fn wait_turn(
        &mut self,
        key: &[u8],
        mode: LockMode,
        holders: &[Holder],
        waits: Waits,
        since: &mut BTreeMap<Vec<u8>, u64>,
    ) -> SqlResult<()> {
        let began = *since.entry(key.to_vec()).or_insert_with(|| self.cluster.now().physical);
        let xid = holders.iter().find_map(|h| xid_of(h.txn)).unwrap_or(0);
        let what = waits.what.unwrap_or((Object::Transaction { xid }, SHARE));
        let in_turn = waits.what.is_some();
        // A free row is for the first in its line, who has nothing of it and goes on by itself: nobody is in a circle
        // because of the line.
        let blocks = holders.iter().filter(|h| in_turn || !h.ahead);
        let on = blocks.filter_map(|h| Some((Blocker::of(h.txn)?, h.ahead))).collect();
        let txn = self.own()?.id;
        let wait = |for_ms| {
            TxnOp::Rows(Box::new(RowOp::Wait { txn, key: key.to_vec(), mode, for_ms, in_turn }))
        };
        let waited = self.stall(began, what, on, waits).and_then(|until_ms| {
            let left = until_ms.saturating_sub(self.cluster.now().physical);
            self.one(key.to_vec(), wait(left.max(1)))
        });
        if waited.is_err() {
            // The transaction may go on without this, and nobody has to wait behind it.
            self.cluster.post(vec![Ask { at: key.to_vec(), op: wait(0) }]);
        }
        waited?.map(drop).map_err(|e| failed(&e))
    }

    /// Waits until another transaction ends: whether it did, when it may not wait.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    pub fn wait_for(&mut self, xid: u64, waits: Waits) -> SqlResult<bool> {
        let ended = self.wait_end(xid, waits);
        self.settled(ended)
    }

    /// Waits until the transaction that a session is in ends, whether it has a number or not.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the other waits for it.
    pub fn wait_for_virtual(
        &mut self,
        session: u64,
        xid: (i32, u32),
        waits: Waits,
    ) -> SqlResult<()> {
        let ended = self.wait_virtual_end(session, xid, waits);
        self.settled(ended)
    }

    fn wait_virtual_end(&mut self, session: u64, xid: (i32, u32), waits: Waits) -> SqlResult<()> {
        let began = self.cluster.now().physical;
        let mut pause = 1;
        loop {
            let there = self.cluster.sessions()?;
            if !there
                .iter()
                .any(|v| v.session == session && v.in_transaction && v.virtual_xid == xid)
            {
                return Ok(());
            }
            let on = vec![(Blocker::Session(session), false)];
            self.stall(began, (Object::Virtual { xid }, SHARE), on, waits)?;
            self.cluster.rest_ms(pause)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
    }

    fn wait_end(&mut self, xid: u64, waits: Waits) -> SqlResult<bool> {
        let (txn, began) = (txn_id(xid), self.cluster.now());
        let mut pushed = began.physical;
        let mut pause = 1;
        loop {
            if self.state_of(txn)? != Known::Pushed || self.is_over(xid)? {
                return Ok(true);
            }
            if !waits.block {
                return Ok(false);
            }
            let now = self.cluster.now().physical;
            if now >= pushed + SLICE_MS {
                pushed = now;
                self.record_unless_abandoned(txn, began)?;
            }
            let what = (Object::Transaction { xid }, SHARE);
            self.stall(began.physical, what, vec![(Blocker::Xid(xid), false)], waits)?;
            self.cluster.rest_ms(pause)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
    }

    /// Whether a transaction that began no record ended: it may have done so without leaving one.
    fn is_over(&mut self, xid: u64) -> SqlResult<bool> {
        let txn = txn_id(xid);
        // One that ended in this very millisecond may have a mark above that of now. The clocks go up to what they are asked,
        // so it is no more than the next one.
        let now = self.cluster.now();
        let next = Hlc { physical: now.physical + 1, logical: 0 };
        // One that only another left says nothing of how it goes.
        let has_begun = self.record_now(txn)?.is_some_and(|r| r.sql.is_some());
        if has_begun || !self.cluster.running_at(next)?.sees(xid) {
            return Ok(false);
        }
        // Whoever waits comes back for it when it left something: its node is gone, and nobody will take it away.
        if self.over.replace(xid) == Some(xid) {
            let intent_ts = Hlc { physical: 0, logical: 0 };
            let record = self.record_unless_abandoned(txn, intent_ts)?;
            if let Some(r) = record.filter(|r| r.status.is_final()) {
                self.learn(&r);
            }
        }
        Ok(true)
    }

    /// Takes a lock of a table in the memory of this node, or of every one.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    pub fn take(
        &mut self,
        object: Object,
        mode: u8,
        everywhere: bool,
        waits: Waits,
    ) -> SqlResult<Taken> {
        let taken = self.take_in_nodes(object, mode, everywhere, waits);
        if !matches!(taken, Ok(Taken::Yes)) {
            let session = self.cluster.session();
            self.cluster.unlock(NodeAsk::Leave { session, object, mode }, everywhere);
        }
        self.settled(taken)
    }

    fn take_in_nodes(
        &mut self,
        object: Object,
        mode: u8,
        everywhere: bool,
        waits: Waits,
    ) -> SqlResult<Taken> {
        // A strong one always goes with its transaction: whoever finds it knows by its record whether it still stands.
        let txn = if everywhere { Some(self.has_record()?.id) } else { self.own.map(|o| o.id) };
        let owner = Owner { session: self.cluster.session(), txn };
        let began = self.cluster.now().physical;
        let mut looked = None;
        let mut pause = 1;
        loop {
            let ask = NodeAsk::Take { owner, object, mode, wait: waits.block };
            // The session cannot say it for this one, which is in use until it has its answer.
            let cluster = self.cluster.clone();
            let blocked = cluster.lock_alive(ask, everywhere, &mut || self.beat())?;
            if blocked.is_empty() {
                return Ok(Taken::Yes);
            }
            if blocked.iter().any(|b| b.owner.session == owner.session) {
                return Ok(Taken::Later);
            }
            let now = self.cluster.now().physical;
            if looked.is_none_or(|at| now >= at + SLICE_MS) {
                looked = Some(now);
                if self.gone(&blocked)? {
                    continue;
                }
            }
            if !waits.block {
                return Ok(Taken::No);
            }
            let on = blocked.iter().map(|b| (Blocker::Session(b.owner.session), b.soft)).collect();
            self.stall(began, (object, mode), on, waits)?;
            self.cluster.rest_ms(pause)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
    }

    /// Takes away the locks of the transactions that ended without doing it: whether there was one.
    fn gone(&mut self, blocked: &[Blocked]) -> SqlResult<bool> {
        let mut any = false;
        let intent_ts = self.cluster.now();
        for txn in blocked.iter().filter_map(|b| b.owner.txn) {
            let op = TxnOp::PushTxn { txn, push: Push::AbortIfAbandoned { intent_ts } };
            match self.one(record_key(txn), op)? {
                Ok(Reply::Record(r)) if r.status.is_final() => {
                    self.cluster.unlock(NodeAsk::LeaveTxn { txn }, true);
                    any = true;
                }
                Ok(Reply::Record(_)) => {}
                Ok(other) => return Err(unexpected(&other)),
                Err(e) => return Err(failed(&e)),
            }
        }
        Ok(any)
    }
}
