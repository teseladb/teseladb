//! How a transaction waits for the others (033 FR-004, FR-005, FR-007, FR-008): it says what it waits for, goes on saying
//! that it lives, looks for those that wait for it in turn and gives up when its time is over.

use std::collections::BTreeMap;

use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::intents::{Push, record_key};
use teseladb_range::push::Known;
use teseladb_range::rows::{Holder, LockMode, RowOp, RowReply};
use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::states;

use super::ids::{txn_id, xid_of};
use super::{Client, failed, unexpected};
use crate::deadlock::{Blocker, Verdict, Wait, look, look_at_once};
use crate::locks::node::{Blocked, NodeAsk, Owner};
use crate::locks::{Object, SHARE};
use crate::port::Ask;

/// How long it waits at a time: in between it says that it goes on and looks at whether those it waits for do.
const SLICE_MS: u64 = 1_000;
/// The longest between two looks at whether what it waits for came.
const LONGEST_PAUSE_MS: u64 = 50;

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

/// The wait in course.
#[derive(Debug, Default)]
pub(super) struct Stall {
    /// What it said last.
    said: Option<Wait>,
    /// When it looked for a circle last.
    looked_ms: Option<u64>,
}

fn lock_timeout() -> SqlError {
    SqlError::new(states::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout")
}

impl Client {
    /// The wait is over, whatever came of it.
    pub(super) fn settled<T>(&mut self, result: SqlResult<T>) -> SqlResult<T> {
        if std::mem::take(&mut self.stall).said.is_some() {
            self.cluster.waiting(None);
        }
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
        self.beat_partner()?;
        let limit = match waits.lock_timeout_ms {
            0 => u64::MAX,
            ms => began_ms.saturating_add(ms),
        };
        let now = self.cluster.now().physical;
        if now >= limit {
            return Err(lock_timeout());
        }
        on.sort_unstable();
        on.dedup();
        let wait = Wait { object, mode, on, since_ms: began_ms, dying: false };
        let first = self.stall.said.is_none();
        if self.stall.said.as_ref() != Some(&wait) {
            self.cluster.waiting(Some(wait.clone()));
            self.stall.said = Some(wait.clone());
        }
        if first && waits.more {
            self.obey(look_at_once(&*self.cluster, &wait)?)?;
        }
        let next = match self.stall.looked_ms {
            None => began_ms.saturating_add(waits.deadlock_timeout_ms),
            Some(at) => at.saturating_add(SLICE_MS),
        };
        if now < next {
            return Ok(limit.min(next).min(now.saturating_add(SLICE_MS)));
        }
        self.stall.looked_ms = Some(now);
        self.obey(look(&*self.cluster, &wait)?)?;
        Ok(limit.min(now.saturating_add(SLICE_MS)))
    }

    fn obey(&self, verdict: Verdict) -> SqlResult<()> {
        match verdict {
            Verdict::Wait => {}
            Verdict::Reorder(moves) => {
                for (object, first, second) in moves {
                    self.cluster.unlock(NodeAsk::Before { object, first, second }, true);
                    self.put_before(object, first, second)?;
                }
            }
            Verdict::Die(e) => return Err(e),
        }
        Ok(())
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

    /// Waits until it may ask again for a key others hold. `since` keeps when it began to wait for each.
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
        if self.cleaned(key, holders)? > 0 {
            return Ok(());
        }
        let xid = holders.iter().find_map(|h| xid_of(h.txn)).unwrap_or(0);
        let what = waits.what.unwrap_or((Object::Transaction { xid }, SHARE));
        let on = holders.iter().filter_map(|h| Blocker::of(h.txn)).map(|b| (b, false)).collect();
        let txn = self.own()?.id;
        let in_turn = waits.what.is_some();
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
            self.cluster.sleep_ms(pause)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
    }

    fn wait_end(&mut self, xid: u64, waits: Waits) -> SqlResult<bool> {
        let (txn, began) = (txn_id(xid), self.cluster.now());
        let mut pushed = began.physical;
        let mut pause = 1;
        loop {
            if self.state_of(txn)? != Known::Pushed {
                return Ok(true);
            }
            if !waits.block {
                return Ok(false);
            }
            let now = self.cluster.now().physical;
            if now >= pushed + SLICE_MS {
                pushed = now;
                let push = Push::AbortIfAbandoned { intent_ts: began };
                self.one(record_key(txn), TxnOp::PushTxn { txn, push })?.map_err(|e| failed(&e))?;
            }
            let what = (Object::Transaction { xid }, SHARE);
            self.stall(began.physical, what, vec![(Blocker::Xid(xid), false)], waits)?;
            self.cluster.sleep_ms(pause)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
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
        let txn = if everywhere { Some(self.own()?.id) } else { self.own.map(|o| o.id) };
        let owner = Owner { session: self.cluster.session(), txn };
        let began = self.cluster.now().physical;
        let mut looked = None;
        let mut pause = 1;
        loop {
            let ask = NodeAsk::Take { owner, object, mode, wait: waits.block };
            let blocked = self.cluster.lock(ask, everywhere)?;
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
            self.cluster.sleep_ms(pause)?;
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
