//! Who waits for the rows of a range, in the order they came (033 FR-004, `spec/tla/RowLocks.tla`). The queue is in the
//! memory of the leader: after a change of leader those who wait ask again, and only their order is lost.
//!
//! A request that the holders of a row let through does not look at the queue, as in the reference. When nobody holds
//! the row, the first of the queue goes first, for as long as it takes it to ask again. The locks of the tables and the
//! advisory ones are taken in turn: a request also waits for those that came before it, except from the first one that
//! waits for something it has already (`JoinWaitQueue` of the reference).

use std::collections::{BTreeMap, BTreeSet};

use super::{Holder, LockMode, Waiting};
use crate::intents::TxnId;

/// How long the turn of one that was called is kept.
pub const TURN_MS: u64 = 1_000;

#[derive(Clone, Debug)]
struct Waiter {
    txn: TxnId,
    mode: LockMode,
    ticket: u64,
    /// Whether those who come later stand behind it whatever the holders say.
    in_turn: bool,
    /// Until when it is in the queue.
    until_ms: u64,
}

/// The queues of a range.
#[derive(Debug, Default)]
pub struct WaitQueue {
    keys: BTreeMap<Vec<u8>, Vec<Waiter>>,
    next: u64,
}

impl WaitQueue {
    /// Puts a transaction in the queue of a key, at the end or, if it is already there, where it was.
    pub fn join(
        &mut self,
        key: &[u8],
        (txn, mode, in_turn): (TxnId, LockMode, bool),
        until_ms: u64,
    ) {
        let until_ms = until_ms.saturating_add(TURN_MS);
        let queue = self.keys.entry(key.to_vec()).or_default();
        if let Some(w) = queue.iter_mut().find(|w| w.txn == txn && w.mode == mode) {
            w.until_ms = until_ms;
            return;
        }
        queue.retain(|w| w.txn != txn);
        self.next += 1;
        queue.push(Waiter { txn, mode, ticket: self.next, in_turn, until_ms });
    }

    /// Takes a transaction out of the queue of a key, if it is there: it has what it waited for, or waits no more.
    pub fn leave(&mut self, key: &[u8], txn: TxnId) -> Option<Waiting> {
        let queue = self.keys.get_mut(key)?;
        let w = queue.remove(queue.iter().position(|w| w.txn == txn)?);
        if queue.is_empty() {
            self.keys.remove(key);
        }
        Some(Waiting { key: key.to_vec(), txn, mode: w.mode, ticket: w.ticket, on: Vec::new() })
    }

    /// Puts one that waits before another one: whether the first was behind.
    pub fn put_before(&mut self, key: &[u8], first: TxnId, second: TxnId) -> bool {
        let Some(queue) = self.keys.get_mut(key) else { return false };
        let place = |txn| queue.iter().position(|w| w.txn == txn);
        let (Some(from), Some(to)) = (place(first), place(second)) else { return false };
        if from > to {
            queue[to..=from].rotate_right(1);
        }
        from > to
    }

    /// Whether a key is taken in turn.
    #[must_use]
    pub fn in_turn(&self, key: &[u8]) -> bool {
        self.keys.get(key).is_some_and(|queue| queue.iter().any(|w| w.in_turn))
    }

    /// Those of the queue that go before a transaction that wants a key. `blocked` says whether the transaction already has
    /// something that one of the queue waits for.
    #[must_use]
    pub fn before(
        &self,
        key: &[u8],
        txn: TxnId,
        mode: LockMode,
        now_ms: u64,
        blocked: impl Fn(TxnId, LockMode) -> bool,
    ) -> Vec<TxnId> {
        self.keys.get(key).map_or_else(Vec::new, |queue| {
            queue
                .iter()
                .take_while(|w| w.txn != txn && !(w.in_turn && blocked(w.txn, w.mode)))
                .filter(|w| w.until_ms > now_ms && w.mode.conflicts(mode))
                .map(|w| w.txn)
                .collect()
        })
    }

    /// Those a change of a key may let through. Those that ask for a mode only one can hold stand one behind another, so
    /// the first of each such mode is enough, and it may go before one of another mode that came earlier: who the holders
    /// of a row let through does not look at the queue. Those that share it go together, and in a key taken in turn each
    /// one looks for itself. One that already holds the row is not stopped by its own lock, and the queue does not know
    /// it: whoever puts it to sleep does.
    #[must_use]
    pub fn next(&self, key: &[u8], now_ms: u64) -> Vec<TxnId> {
        let Some(queue) = self.keys.get(key) else { return Vec::new() };
        if self.in_turn(key) {
            return queue.iter().map(|w| w.txn).collect();
        }
        let mut alone = BTreeSet::new();
        let waiting = queue.iter().filter(|w| w.until_ms > now_ms);
        let next = waiting.filter(|w| !w.mode.conflicts(w.mode) || alone.insert(w.mode));
        next.map(|w| w.txn).collect()
    }

    /// Drops those whose time ended, and gives the keys that nobody waits for now.
    pub fn expire(&mut self, now_ms: u64) -> Vec<Vec<u8>> {
        let mut left = Vec::new();
        self.keys.retain(|key, queue| {
            queue.retain(|w| w.until_ms > now_ms);
            if queue.is_empty() {
                left.push(key.clone());
            }
            !queue.is_empty()
        });
        left
    }

    /// Whether someone waits for a key.
    #[must_use]
    pub fn has(&self, key: &[u8]) -> bool {
        self.keys.contains_key(key)
    }

    /// Whether nobody waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The keys of an interval with someone in their queue; an empty end is no end.
    pub fn keys_in(&self, start: &[u8], end: &[u8]) -> impl Iterator<Item = &Vec<u8>> {
        let end = end.to_vec();
        self.keys
            .range(start.to_vec()..)
            .map(|(k, _)| k)
            .take_while(move |k| end.is_empty() || **k < end)
    }

    /// Those who wait for a key, with those each one waits for: the holders in its way and those before it.
    #[must_use]
    pub fn waits(
        &self,
        key: &[u8],
        holders: impl Fn(TxnId, LockMode) -> Vec<Holder>,
        now_ms: u64,
    ) -> Vec<Waiting> {
        let Some(queue) = self.keys.get(key) else { return Vec::new() };
        let waits = queue.iter().filter(|w| w.until_ms > now_ms).map(|w| {
            let mut on: Vec<TxnId> = holders(w.txn, w.mode).iter().map(|h| h.txn).collect();
            if on.is_empty() || w.in_turn {
                let blocked = |t, m| holders(t, m).iter().any(|h| h.txn == w.txn);
                let first = self.before(key, w.txn, w.mode, now_ms, blocked);
                let new: Vec<_> = first.into_iter().filter(|t| !on.contains(t)).collect();
                on.extend(new);
            }
            Waiting { key: key.to_vec(), txn: w.txn, mode: w.mode, ticket: w.ticket, on }
        });
        waits.collect()
    }
}
