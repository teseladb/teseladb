//! The table of what the transactions that have not ended have in the memory of the leader of their range: their locks and
//! their values (033 FR-021, `spec/tla/SharedRows.tla`). Every core of the node sees it and may change it. A key is of who
//! has its latch, or of a session that finds the latch free while it is alone with the key.
//!
//! No thread sleeps for one of its locks, which are held for a few instructions. A session that finds one taken asks the
//! leader. The leader looks at it again until it has it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use teseladb_hlc::Hlc;

use super::kept::{KeptKey, MOST_BYTES, bytes_of, split};
use crate::intents::{Intent, TxnId};
use crate::latch::KeySlots;

/// How many parts the keys of a range go to, each with its lock.
const PARTS: usize = 16;

/// Some of the keys of a range.
#[derive(Debug, Default)]
struct Part {
    keys: BTreeMap<Vec<u8>, KeptKey>,
    /// Those that someone waits for, in line on the leader.
    awaited: BTreeSet<Vec<u8>>,
}

/// A part, away from the lines of the processor's cache of the others.
#[derive(Debug, Default)]
#[repr(align(128))]
struct Locked(Mutex<Part>);

impl Locked {
    /// The part, for the leader, however many times it has to look.
    fn wait(&self) -> MutexGuard<'_, Part> {
        loop {
            match self.0.try_lock() {
                Ok(part) => return part,
                // What it guards is changed in one step.
                Err(TryLockError::Poisoned(e)) => return e.into_inner(),
                Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
            }
        }
    }
}

/// How many keys a table has, away from what the sessions only read.
#[derive(Debug, Default)]
#[repr(align(128))]
struct Counted(AtomicUsize);

/// The table of a range.
#[derive(Debug)]
pub(crate) struct HeldRows {
    parts: [Locked; PARTS],
    keys: Counted,
    /// How many times it was closed or opened. The sessions may add to it while it is even.
    turn: AtomicU64,
    /// The bytes of the tables of all the leaders of the core.
    bytes: Arc<AtomicUsize>,
}

fn place(key: &[u8]) -> usize {
    KeySlots::slot(key) % PARTS
}

impl HeldRows {
    pub(crate) fn new(bytes: Arc<AtomicUsize>) -> HeldRows {
        HeldRows {
            parts: Default::default(),
            keys: Counted::default(),
            turn: AtomicU64::new(0),
            bytes,
        }
    }

    /// Lets the sessions add to it, or not. One that is adding when it closes is seen by who looks at every part after it.
    pub(crate) fn set_open(&self, open: bool) {
        // Only its leader does it.
        if self.is_open() != open {
            self.turn.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.turn().is_multiple_of(2)
    }

    /// The number a view has it by: when it opens again its range may have other keys, and a view from before finds
    /// another number.
    pub(crate) fn turn(&self) -> u64 {
        self.turn.load(Ordering::SeqCst)
    }

    /// Whether it may have something, without a look at its parts.
    pub(crate) fn may_have_keys(&self) -> bool {
        self.keys.0.load(Ordering::SeqCst) != 0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.parts.iter().all(|part| part.wait().keys.is_empty())
    }

    pub(crate) fn is_full(&self) -> bool {
        self.bytes.load(Ordering::Relaxed) >= MOST_BYTES
    }

    pub(crate) fn get(&self, key: &[u8]) -> Option<KeptKey> {
        self.parts[place(key)].wait().keys.get(key).cloned()
    }

    /// Leaves an intent in a key, or nothing.
    pub(crate) fn set(&self, key: &[u8], intent: Option<Intent>, now: Hlc) {
        let mut part = self.parts[place(key)].wait();
        self.set_in(&mut part, key, intent, now);
    }

    fn set_in(&self, part: &mut Part, key: &[u8], intent: Option<Intent>, now: Hlc) {
        let Some(intent) = intent else {
            if let Some(before) = part.keys.remove(key) {
                self.less(key, &before);
            }
            return;
        };
        let more = bytes_of(key, &intent);
        match part.keys.get_mut(key) {
            Some(kept) => {
                let had = bytes_of(key, &kept.intent);
                (kept.intent, kept.last) = (intent, now);
                self.bytes.fetch_add(more, Ordering::Relaxed);
                self.bytes.fetch_sub(had, Ordering::Relaxed);
            }
            None => {
                part.keys.insert(key.to_vec(), KeptKey { intent, since: now, last: now });
                self.bytes.fetch_add(more, Ordering::Relaxed);
                self.keys.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    /// A key is no longer here.
    fn less(&self, key: &[u8], kept: &KeptKey) {
        self.bytes.fetch_sub(bytes_of(key, &kept.intent), Ordering::Relaxed);
        self.keys.0.fetch_sub(1, Ordering::SeqCst);
    }

    /// Takes out what a transaction has in a key.
    pub(crate) fn take(&self, key: &[u8], txn: TxnId) -> Option<KeptKey> {
        let mut part = self.parts[place(key)].wait();
        let kept = part.keys.remove(key)?;
        self.less(key, &kept);
        let KeptKey { intent, since, last } = kept;
        let writer = intent.txn;
        let (own, others) = split(intent, txn);
        if let Some(intent) = others.into_intent(writer) {
            self.bytes.fetch_add(bytes_of(key, &intent), Ordering::Relaxed);
            self.keys.0.fetch_add(1, Ordering::SeqCst);
            part.keys.insert(key.to_vec(), KeptKey { intent, since, last });
        }
        Some(KeptKey { intent: own.into_intent(txn)?, since, last })
    }

    /// Someone waits for a key, or nobody does any more.
    pub(crate) fn set_awaited(&self, key: &[u8], awaited: bool) {
        let mut part = self.parts[place(key)].wait();
        match awaited {
            true => drop(part.awaited.insert(key.to_vec())),
            false => drop(part.awaited.remove(key)),
        }
    }

    /// Looks at the keys of an interval, not in order; an empty end is no end.
    pub(crate) fn each_in(&self, start: &[u8], end: &[u8], mut look: impl FnMut(&[u8], &KeptKey)) {
        for part in &self.parts {
            let part = part.wait();
            let from = part
                .keys
                .range::<[u8], _>((std::ops::Bound::Included(start), std::ops::Bound::Unbounded));
            from.take_while(|(key, _)| end.is_empty() || key.as_slice() < end)
                .for_each(|(key, kept)| look(key, kept));
        }
    }

    /// The parts of some keys for a session, if the table is open, with the number that its view has, and nobody has any of
    /// them.
    pub(crate) fn alone<'a>(
        &self,
        turn: u64,
        keys: impl Iterator<Item = &'a Vec<u8>>,
    ) -> Result<Alone<'_>, Busy> {
        let mut wanted = [false; PARTS];
        keys.for_each(|key| wanted[place(key)] = true);
        let mut parts = [const { None }; PARTS];
        // Always in the same order, though none waits for another.
        for ((slot, part), _) in parts.iter_mut().zip(&self.parts).zip(wanted).filter(|(_, w)| *w) {
            *slot = Some(part.0.try_lock().map_err(|_| Busy::Taken)?);
        }
        // Looked at with the locks: who closed it before looks at them after.
        // Faulty variant: a session does not look at whether the table is closed.
        let is_open = turn.is_multiple_of(2) && self.turn() == turn;
        if !is_open && !cfg!(teseladb_bug = "session_ignores_closed") {
            return Err(Busy::Closed);
        }
        Ok(Alone { table: self, parts })
    }

    /// Takes nothing more and forgets what it has: its leader goes.
    fn end(&self) {
        self.set_open(false);
        for part in &self.parts {
            let mut part = part.wait();
            std::mem::take(&mut part.keys).iter().for_each(|(key, kept)| self.less(key, kept));
            part.awaited.clear();
        }
    }
}

/// Why a session does not have the parts it asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Busy {
    /// Another thread has one.
    Taken,
    /// The table is closed, or was since the view of the session.
    Closed,
}

/// Some keys of a table, which nobody else sees or changes meanwhile.
pub(crate) struct Alone<'a> {
    table: &'a HeldRows,
    parts: [Option<MutexGuard<'a, Part>>; PARTS],
}

impl Alone<'_> {
    fn part(&self, key: &[u8]) -> Option<&Part> {
        self.parts[place(key)].as_deref()
    }

    pub(crate) fn get(&self, key: &[u8]) -> Option<&KeptKey> {
        self.part(key)?.keys.get(key)
    }

    pub(crate) fn is_awaited(&self, key: &[u8]) -> bool {
        self.part(key).is_some_and(|part| part.awaited.contains(key))
    }

    pub(crate) fn set(&mut self, key: &[u8], intent: Option<Intent>, now: Hlc) {
        if let Some(part) = self.parts[place(key)].as_deref_mut() {
            self.table.set_in(part, key, intent, now);
        }
    }
}

/// The table of a leader, which ends with it: the views that still have it find it closed.
#[derive(Debug)]
pub(crate) struct Own(Arc<HeldRows>);

impl Own {
    pub(crate) fn new(bytes: Arc<AtomicUsize>) -> Own {
        Own(Arc::new(HeldRows::new(bytes)))
    }

    /// The table, for the views.
    pub(crate) fn shared(&self) -> Arc<HeldRows> {
        Arc::clone(&self.0)
    }
}

impl std::ops::Deref for Own {
    type Target = HeldRows;

    fn deref(&self) -> &HeldRows {
        &self.0
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.0.end();
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::intents::IntentOp;
    use crate::rows::{Lock, LockMode, RowIntent};

    const T1: TxnId = TxnId(1);
    const T2: TxnId = TxnId(2);
    const A: &[u8] = b"a";

    fn at(physical: u64) -> Hlc {
        Hlc { physical, logical: 0 }
    }

    /// Two transactions that lock a key, the first of which writes it.
    fn intent(txns: &[TxnId], value: &[u8]) -> Option<Intent> {
        let mode = LockMode::KeyShare;
        let locks = txns.iter().map(|txn| Lock { txn: *txn, mode, order: 1 }).collect();
        let op = IntentOp::Put { value_type: 1, value: value.to_vec() };
        RowIntent { values: vec![(1, op)], locks }.into_intent(txns[0])
    }

    fn table() -> (Own, Arc<AtomicUsize>) {
        let bytes = Arc::new(AtomicUsize::new(0));
        (Own::new(Arc::clone(&bytes)), bytes)
    }

    fn txns(kept: Option<KeptKey>) -> Vec<TxnId> {
        let rows = kept.and_then(|k| k.intent.rows).unwrap_or_default();
        rows.locks.iter().map(|l| l.txn).collect()
    }

    /// Another key of the same part.
    fn beside(key: &[u8]) -> Vec<u8> {
        let numbered = (0u32..).map(|i| [key, &i.to_be_bytes()].concat());
        numbered.into_iter().find(|k| place(k) == place(key)).expect("one")
    }

    #[test]
    fn a_key_keeps_when_its_first_part_came_and_its_room_is_given_back() {
        let (table, bytes) = table();
        assert!(table.is_empty() && !table.may_have_keys());
        table.set(A, intent(&[T1], b"one"), at(1));
        let small = bytes.load(Ordering::Relaxed);
        table.set(A, intent(&[T1, T2], b"twenty-two"), at(2));
        let kept = table.get(A).expect("kept");
        assert_eq!((kept.since, kept.last), (at(1), at(2)));
        assert!(bytes.load(Ordering::Relaxed) > small);
        assert!(!table.is_empty() && table.may_have_keys());

        // What one takes out is no longer there, and the rest is as it was.
        let own = table.take(A, T1).expect("it had something");
        assert_eq!((own.since, own.last), (at(1), at(2)));
        assert_eq!(own.intent.rows.as_ref().map(|r| r.values.len()), Some(1));
        assert_eq!(txns(Some(own)), [T1]);
        assert_eq!(txns(table.get(A)), [T2]);
        assert!(table.take(A, T1).is_none(), "it has nothing more");
        assert_eq!(txns(table.get(A)), [T2]);
        table.set(A, None, at(3));
        table.set(A, None, at(3));
        assert!(table.is_empty() && !table.may_have_keys());
        assert_eq!(bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn an_interval_is_looked_at_whole() {
        let (table, _) = table();
        let keys: Vec<Vec<u8>> = (0u8..64).map(|k| vec![b'k', k]).collect();
        keys.iter().for_each(|key| table.set(key, intent(&[T1], b"v"), at(1)));
        let seen = |start: &[u8], end: &[u8]| {
            let mut seen = Vec::new();
            table.each_in(start, end, |key, _| seen.push(key.to_vec()));
            seen.sort();
            seen
        };
        assert_eq!(seen(b"", b""), keys);
        assert_eq!(seen(&keys[3], &keys[9]), keys[3..9]);
        assert_eq!(seen(&keys[60], b""), keys[60..]);
    }

    #[test]
    fn a_session_has_its_keys_for_itself_or_has_none() {
        let (table, _) = table();
        let keys = [A.to_vec(), beside(A)];
        let mut alone = table.alone(0, keys.iter()).expect("nobody has them");
        assert!(alone.get(A).is_none());
        alone.set(A, intent(&[T1], b"v"), at(1));
        assert_eq!(txns(alone.get(A).cloned()), [T1]);
        assert_eq!(table.alone(0, keys[1..].iter()).err(), Some(Busy::Taken));
        // A key of another part is of nobody.
        let other = (0u8..).map(|k| vec![k]).find(|k| place(k) != place(A)).expect("one");
        assert!(table.alone(0, [&other].into_iter()).is_ok());
        assert!(alone.get(&other).is_none() && !alone.is_awaited(&other));
        alone.set(&other, intent(&[T2], b"v"), at(1));
        drop(alone);
        assert!(table.get(&other).is_none(), "it was not alone with it");
        assert_eq!(txns(table.get(A)), [T1]);

        table.set_awaited(A, true);
        let awaited = |table: &HeldRows| {
            let alone = table.alone(0, keys.iter());
            alone.ok().map(|alone| (alone.is_awaited(A), alone.is_awaited(&keys[1])))
        };
        assert_eq!(awaited(&table), Some((true, false)));
        table.set_awaited(A, false);
        assert_eq!(awaited(&table), Some((false, false)));
    }

    /// Its range may have other keys by then: who still has the view of before does not add to it.
    #[test]
    fn one_that_opens_again_is_another_for_the_views_of_before() {
        let (table, _) = table();
        let key = A.to_vec();
        let has = |turn: u64| table.alone(turn, [&key].into_iter()).err();
        let before = table.turn();
        assert_eq!(has(before), None);
        table.set_open(true);
        assert_eq!(table.turn(), before, "it was open");
        table.set_open(false);
        table.set_open(false);
        assert_eq!((has(before), has(table.turn())), (Some(Busy::Closed), Some(Busy::Closed)));
        table.set_open(true);
        assert_eq!((has(before), has(table.turn())), (Some(Busy::Closed), None));
    }

    #[test]
    fn the_leader_waits_for_a_session_that_has_a_key() {
        let (table, _) = table();
        let (table, entered) = (table.shared(), std::sync::Barrier::new(2));
        let key = A.to_vec();
        std::thread::scope(|threads| {
            threads.spawn(|| {
                let mut alone = table.alone(0, [&key].into_iter()).expect("nobody has it");
                entered.wait();
                std::thread::sleep(std::time::Duration::from_millis(20));
                alone.set(A, intent(&[T1], b"v"), at(1));
            });
            entered.wait();
            assert_eq!(txns(table.get(A)), [T1]);
        });
        // One that failed with a key leaves it as it was.
        let failed = std::thread::scope(|threads| {
            let fails = threads.spawn(|| {
                let _alone = table.alone(0, [&key].into_iter());
                panic!("with the key");
            });
            fails.join()
        });
        assert!(failed.is_err());
        assert_eq!(txns(table.get(A)), [T1]);
        assert_eq!(table.alone(0, [&key].into_iter()).err(), Some(Busy::Taken));
    }

    #[test]
    fn it_ends_with_its_leader() {
        let (table, bytes) = table();
        table.set(A, intent(&[T1], b"v"), at(1));
        table.set_awaited(A, true);
        let view = table.shared();
        drop(table);
        assert!(view.is_empty() && !view.may_have_keys());
        assert_eq!(bytes.load(Ordering::Relaxed), 0);
        assert_eq!(view.alone(0, [&A.to_vec()].into_iter()).err(), Some(Busy::Closed));
    }

    #[test]
    fn it_is_full_from_some_bytes_on() {
        let (table, _) = table();
        table.set(A, intent(&[T1], &vec![0; MOST_BYTES / 4]), at(1));
        assert!(!table.is_full(), "its value counts twice at most");
        table.set(b"b", intent(&[T1], &vec![0; MOST_BYTES]), at(1));
        assert!(table.is_full());
        table.set(b"b", None, at(1));
        assert!(!table.is_full());
    }
}
