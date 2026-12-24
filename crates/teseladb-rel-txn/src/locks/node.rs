//! The locks of the tables in the memory of a node. A strong one of any session is in every node, so a weak one only
//! looks here.

use std::collections::BTreeMap;

use teseladb_range::intents::TxnId;

use super::{Object, conflict};

/// For how long the place of who waits is kept when it does not ask again.
const PLACE_MS: u64 = 5_000;

/// The sessions from this number on are those of the prepared transactions, which no connection has.
pub const PREPARED: u64 = 1 << 63;

/// Who holds a lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Owner {
    /// The session, by the number no other one has.
    pub session: u64,
    /// Its transaction. A strong lock always has one: if it ended, the lock is of nobody.
    pub txn: Option<TxnId>,
}

/// What a session asks of the locks of a node. Asking twice is as asking once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeAsk {
    /// A lock. One that waits keeps its place while it asks again.
    Take {
        /// Who.
        owner: Owner,
        /// What.
        object: Object,
        /// How.
        mode: u8,
        /// Whether it waits.
        wait: bool,
    },
    /// Puts one that waits before another that waits too. If the first one is not in the queue, because it waits for the
    /// turn the other has in the range, the other loses its place.
    Before {
        /// What.
        object: Object,
        /// The session that goes first.
        first: u64,
        /// The one that goes after it.
        second: u64,
    },
    /// Says that a session has a lock that does not meet others here, for `pg_locks`.
    Note {
        /// Who.
        owner: Owner,
        /// What.
        object: Object,
        /// How.
        mode: u8,
    },
    /// Releases a lock, or stops waiting for it.
    Leave {
        /// Who.
        session: u64,
        /// What.
        object: Object,
        /// How.
        mode: u8,
    },
    /// Releases the tables of a session.
    LeaveTables {
        /// Who.
        session: u64,
    },
    /// Releases what a transaction that ended has: its session did not live to do it.
    LeaveTxn {
        /// Which.
        txn: TxnId,
    },
    /// Releases all of a session that is gone.
    LeaveAll {
        /// Who.
        session: u64,
    },
}

/// Who is in the way of a lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Blocked {
    /// Who.
    pub owner: Owner,
    /// Whether it only came first and has nothing yet.
    pub soft: bool,
}

/// A lock, held or waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    owner: Owner,
    mode: u8,
    /// Until when its place is kept, for who waits.
    until_ms: u64,
    /// Whether it has to let another go first.
    yields: bool,
}

#[derive(Debug, Default)]
struct Locked {
    held: Vec<Entry>,
    queue: Vec<Entry>,
}

/// The locks of the tables of a node.
#[derive(Debug, Default)]
pub struct NodeLocks {
    objects: BTreeMap<Object, Locked>,
}

impl NodeLocks {
    /// Does what a session asks: those in its way, none when it has the lock.
    pub fn apply(&mut self, ask: NodeAsk, now_ms: u64) -> Vec<Blocked> {
        match ask {
            NodeAsk::Take { owner, object, mode, wait } => {
                let until_ms = now_ms.saturating_add(PLACE_MS);
                let entry = Entry { owner, mode, until_ms, yields: false };
                return self.take(object, entry, wait, now_ms);
            }
            NodeAsk::Before { object, first, second } => self.before(object, first, second),
            NodeAsk::Note { owner, object, mode } => {
                let held = &mut self.objects.entry(object).or_default().held;
                if !held.iter().any(|e| e.owner.session == owner.session && e.mode == mode) {
                    held.push(Entry { owner, mode, until_ms: 0, yields: false });
                }
            }
            NodeAsk::Leave { session, object, mode } => {
                self.drop_where(|o, e| o == object && e.owner.session == session && e.mode == mode);
            }
            NodeAsk::LeaveTables { session } => self.drop_where(|o, e| {
                matches!(o, Object::Relation { .. }) && e.owner.session == session
            }),
            NodeAsk::LeaveTxn { txn } => self.drop_where(|_, e| e.owner.txn == Some(txn)),
            NodeAsk::LeaveAll { session } => self.drop_where(|_, e| e.owner.session == session),
        }
        Vec::new()
    }

    fn before(&mut self, object: Object, first: u64, second: u64) {
        let Some(locked) = self.objects.get_mut(&object) else { return };
        let at = |session| locked.queue.iter().position(|e| e.owner.session == session);
        match (at(first), at(second)) {
            (Some(first), Some(second)) if second < first => {
                let entry = locked.queue.remove(first);
                locked.queue.insert(second, entry);
            }
            (None, Some(second)) => locked.queue[second].yields = true,
            _ => {}
        }
    }

    /// Whom it waits for; itself when it lost its place.
    fn take(&mut self, object: Object, new: Entry, wait: bool, now_ms: u64) -> Vec<Blocked> {
        let locked = self.objects.entry(object).or_default();
        let mode = new.mode;
        let own = |e: &Entry| e.owner.session == new.owner.session;
        if locked.held.iter().any(|e| own(e) && e.mode == mode) {
            return Vec::new();
        }
        locked.queue.retain(|e| e.until_ms > now_ms || own(e));
        let place = locked.queue.iter().position(|e| own(e) && e.mode == mode);
        if place.is_some_and(|at| locked.queue[at].yields) {
            locked.queue.retain(|e| !(own(e) && e.mode == mode));
            return vec![Blocked { owner: new.owner, soft: true }];
        }
        let ahead = place.unwrap_or(locked.queue.len());
        // Who already holds something that another waits for goes before it, or neither would go on.
        let stops = |e: &Entry| locked.held.iter().any(|h| own(h) && conflict(h.mode, e.mode));
        let first = locked.queue[..ahead].iter().filter(|e| !stops(e)).map(|e| (e, true));
        let others = locked.held.iter().map(|e| (e, false)).chain(first);
        let mut before: Vec<Blocked> = others
            .filter(|(e, _)| !own(e) && conflict(e.mode, mode))
            .map(|(e, soft)| Blocked { owner: e.owner, soft })
            .collect();
        before.sort_unstable();
        before.dedup_by_key(|b| b.owner);
        if before.is_empty() {
            locked.queue.retain(|e| !(own(e) && e.mode == mode));
            locked.held.push(new);
        } else if wait {
            match place {
                Some(at) => locked.queue[at] = new,
                None => locked.queue.push(new),
            }
        }
        before
    }

    fn drop_where(&mut self, goes: impl Fn(Object, &Entry) -> bool) {
        self.objects.retain(|o, locked| {
            locked.held.retain(|e| !goes(*o, e));
            locked.queue.retain(|e| !goes(*o, e));
            !locked.held.is_empty() || !locked.queue.is_empty()
        });
    }

    /// The locks that every node has, the strong ones and those of the prepared transactions: one that starts asks another
    /// for them before it gives any.
    pub fn strong(&self) -> Vec<NodeAsk> {
        let strong = self.held().filter(|(o, owner, mode)| {
            let strong = matches!(o, Object::Relation { .. }) && *mode >= super::SHARE;
            strong || owner.session >= PREPARED
        });
        strong.map(|(object, owner, mode)| NodeAsk::Note { owner, object, mode }).collect()
    }

    /// Every lock held: what, who and how (`pg_locks`).
    pub fn held(&self) -> impl Iterator<Item = (Object, Owner, u8)> {
        let held = |(object, locked): (&Object, &'_ Locked)| (*object, locked.held.clone());
        let entries = self.objects.iter().map(held);
        entries.flat_map(|(object, held)| held.into_iter().map(move |e| (object, e.owner, e.mode)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::Oid;

    const T: Object = Object::Relation { database: Oid(5), relation: Oid(16384) };

    fn take(l: &mut NodeLocks, session: u64, mode: u8, now_ms: u64) -> Vec<u64> {
        let owner = Owner { session, txn: None };
        let ask = NodeAsk::Take { owner, object: T, mode, wait: true };
        l.apply(ask, now_ms).into_iter().map(|b| b.owner.session).collect()
    }

    #[test]
    fn they_are_given_in_the_order_they_came() {
        let mut l = NodeLocks::default();
        assert!(take(&mut l, 1, 1, 0).is_empty());
        assert_eq!(take(&mut l, 2, 8, 0), [1]);
        // It would not conflict with the one held, and goes after the one that came before.
        assert_eq!(take(&mut l, 3, 1, 0), [2]);
        // Who has one already does not wait for who waits for it.
        assert!(take(&mut l, 1, 3, 0).is_empty());
        l.apply(NodeAsk::LeaveAll { session: 1 }, 1);
        assert_eq!(take(&mut l, 3, 1, 1), [2]);
        assert!(take(&mut l, 2, 8, 1).is_empty());
        assert_eq!(take(&mut l, 3, 1, 1), [2]);
        assert_eq!(l.held().count(), 1);
        l.apply(NodeAsk::Leave { session: 2, object: T, mode: 8 }, 2);
        assert!(take(&mut l, 3, 1, 2).is_empty());
        l.apply(NodeAsk::LeaveAll { session: 3 }, 3);
        assert!(l.objects.is_empty());
    }

    #[test]
    fn who_only_came_first_is_told_apart_and_may_be_put_after() {
        let mut l = NodeLocks::default();
        take(&mut l, 1, 1, 0);
        take(&mut l, 2, 8, 0);
        let owner = Owner { session: 3, txn: None };
        let ask = NodeAsk::Take { owner, object: T, mode: 1, wait: true };
        let second = Owner { session: 2, txn: None };
        assert_eq!(l.apply(ask, 0), [Blocked { owner: second, soft: true }]);
        l.apply(NodeAsk::Before { object: T, first: 3, second: 2 }, 0);
        assert!(l.apply(ask, 0).is_empty());
        // The one that goes first does not wait here.
        l.apply(NodeAsk::Before { object: T, first: 9, second: 2 }, 0);
        assert_eq!(take(&mut l, 2, 8, 0), [2]);
        assert_eq!(take(&mut l, 2, 8, 0), [1, 3]);
        let other = Object::Transaction { xid: 1 };
        l.apply(NodeAsk::Before { object: other, first: 3, second: 2 }, 0);
        assert_eq!(l.objects.len(), 1);
    }

    #[test]
    fn what_a_transaction_that_ended_left_goes_and_the_strong_ones_go_to_a_new_node() {
        let mut l = NodeLocks::default();
        let owner = Owner { session: 1, txn: Some(TxnId(7)) };
        let note = |mode| NodeAsk::Note { owner, object: T, mode };
        l.apply(note(8), 0);
        l.apply(note(8), 0);
        take(&mut l, 1, 1, 0);
        let mut other = NodeLocks::default();
        assert_eq!(l.strong(), [note(8)]);
        l.strong().into_iter().for_each(|n| drop(other.apply(n, 0)));
        assert_eq!(take(&mut other, 2, 1, 0), [1]);
        l.apply(NodeAsk::LeaveTxn { txn: TxnId(7) }, 0);
        assert_eq!(l.held().count(), 1);
        l.apply(NodeAsk::LeaveTables { session: 1 }, 0);
        assert!(l.objects.is_empty());
    }

    #[test]
    fn who_asks_no_more_loses_its_place() {
        let mut l = NodeLocks::default();
        take(&mut l, 1, 1, 0);
        take(&mut l, 2, 8, 0);
        assert_eq!(take(&mut l, 3, 1, PLACE_MS - 1), [2]);
        assert!(take(&mut l, 3, 1, PLACE_MS).is_empty());
    }
}
