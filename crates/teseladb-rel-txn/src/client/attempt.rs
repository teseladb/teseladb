//! The attempts to commit a prepared transaction that has to write something first, as the version of a schema that it
//! changed (033 FR-011, `spec/tla/PreparedSchema.tla`). Whoever makes one writes in the name of the transaction, and its
//! record decides which attempt commits.

use std::rc::Rc;

use teseladb_range::host::{RangeError, TxnOp};
use teseladb_range::intents::{TxnRecord, TxnStatus};
use teseladb_range::rows::record::RecordChange;
use teseladb_range::rows::{RowEnd, RowOp, is_undone};
use teseladb_rel_core::{SqlError, SqlResult, states};

use super::ids::xid_of;
use super::{Client, Orders, Own, failed};
use crate::port::{Ask, Cluster};

/// The attempt that a client makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Trying {
    number: u32,
    /// The orders of its writes.
    orders: (u32, u32),
}

/// The error of who ends a prepared transaction while another session does.
pub(crate) fn busy(gid: &str) -> SqlError {
    let message = format!("prepared transaction with identifier \"{gid}\" is busy");
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
}

fn overtaken() -> SqlError {
    let message = "another session goes on with the end of the prepared transaction";
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
}

impl Client {
    /// Begins an attempt to commit a prepared transaction: `None` when another session is at it or it ended.
    pub fn resume(cluster: &Rc<dyn Cluster>, record: &TxnRecord) -> SqlResult<Option<Client>> {
        let mut client = Client::new(cluster.clone());
        let now = cluster.now();
        let moment = now.physical << 20 | u64::from(now.logical & 0xF_FFFF);
        let by = u128::from(cluster.session()) << 64 | u128::from(moment);
        let change = RecordChange::Resume { by, over: record.abandoned_attempt_at(now) };
        let r = match client.record_of(record.txn, change, false)? {
            Ok(r) => r,
            Err(RangeError::NoSuchTransaction) => return Ok(None),
            Err(e) => return Err(failed(&e)),
        };
        let Some(sql) = r.sql.as_ref().filter(|_| r.status == TxnStatus::Pending) else {
            return Ok(None);
        };
        let Some(mine) = sql.trying().filter(|a| a.by == by) else { return Ok(None) };
        let orders = sql.orders_of(mine.number).ok_or_else(overtaken)?;
        let own = Own { xid: xid_of(r.txn).unwrap_or(0), id: r.txn };
        client.goes_on(own, now, Some(mine.number));
        client.orders = Orders::between(orders, sql.undone.clone());
        client.pulse.recorded();
        client.trying = Some(Trying { number: mine.number, orders });
        Ok(Some(client))
    }

    /// Its attempt.
    pub(super) fn attempt(&self) -> Option<u32> {
        self.trying.map(|t| t.number)
    }

    /// Takes the place of another client of its session, or gives it back.
    pub fn exchange(&mut self, other: &mut Client) {
        std::mem::swap(self, other);
        std::mem::swap(&mut self.partner, &mut other.partner);
    }

    /// Says in the record that its attempt goes on, with what it is about to write.
    ///
    /// # Errors
    ///
    /// Another session undid it.
    pub(super) fn attempting(&mut self) -> SqlResult<()> {
        let Some(Trying { number, .. }) = self.trying else { return Ok(()) };
        let change = RecordChange::Attempting { number, spans: self.pulse.spans().intervals() };
        let r = self.record(change)?.map_err(|e| failed(&e))?;
        let trying = r.sql.as_ref().and_then(|s| s.trying());
        let goes_on = r.status == TxnStatus::Pending && trying.is_some_and(|a| a.number == number);
        if goes_on { Ok(()) } else { Err(overtaken()) }
    }

    /// Undoes its attempt, which does not commit: the transaction is prepared as before. Nobody waits for it, as whoever
    /// meets what is left does the same.
    pub fn give_up(&mut self) {
        let (Some(t), Some(own)) = (self.trying.take(), self.own) else { return };
        self.pulse.end();
        let undo = RecordChange::UndoAttempt { number: t.number };
        let mut asks = vec![super::change_of(own.id, undo)];
        let release = |key: &Vec<u8>| {
            let end = RowEnd::Undone(vec![t.orders]);
            let op = RowOp::Release { txn: own.id, end, keys: vec![key.clone()] };
            Ask { at: key.clone(), op: TxnOp::Rows(Box::new(op)) }
        };
        asks.extend(self.keys.keys().map(release));
        self.cluster.post(asks);
    }

    /// Takes away of a key what a prepared transaction wrote in attempts that do not commit: whether there was something.
    /// One that said nothing for too long is undone first, if its record still allows it.
    pub(super) fn without_attempts(
        &mut self,
        (key, batch): (&[u8], &[Vec<u8>]),
        r: TxnRecord,
    ) -> SqlResult<bool> {
        if r.sql.as_ref().is_none_or(|s| s.attempt.is_none()) {
            return Ok(false);
        }
        let r = match r.abandoned_attempt_at(self.cluster.now()) {
            Some(number) => {
                let undo = RecordChange::UndoAttempt { number };
                self.record_of(r.txn, undo, false)?.map_err(|e| failed(&e))?
            }
            None => r,
        };
        let Some(sql) = r.sql.as_ref().filter(|_| r.status == TxnStatus::Pending) else {
            // It ended meanwhile: the next look finds it so.
            return Ok(true);
        };
        let (there, _) = self.peek((key, &[key, &[0]].concat()), 1)?;
        let left = there.iter().any(|p| {
            let wrote = p.writing.iter().filter(|w| w.0 == r.txn).flat_map(|w| &w.1);
            let locked = p.locks.iter().filter(|l| l.txn == r.txn).map(|l| l.order);
            wrote.map(|(order, _)| *order).chain(locked).any(|o| is_undone(&sql.undone, o))
        });
        if left {
            self.release_keys(r.txn, &RowEnd::Undone(sql.undone.clone()), batch)?;
        }
        Ok(left)
    }

    /// The record of a prepared transaction as it is now, which another session may be ending.
    pub(crate) fn is_busy(&self, r: &TxnRecord) -> bool {
        let trying = r.sql.as_ref().and_then(|s| s.trying()).is_some();
        trying && r.abandoned_attempt_at(self.cluster.now()).is_none()
    }
}
