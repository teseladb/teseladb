//! What the leader of a range keeps in its memory of the transactions that have not ended (033 FR-004,
//! `spec/tla/KeptWrites.tla`): their locks and their values, over what the log has. It goes to the log when the transaction
//! has something in another range too, when it lasts, when there is too much or before the range changes hands. The sessions
//! of its node see it and add to it too ([`HeldRows`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use teseladb_hlc::Hlc;

use super::held::{HeldRows, Own};
use super::{Change, Current, Left, LockMode, NOBODY, RowIntent};
use crate::intents::{Intent, IntentOp, TxnId};
use crate::latch::LatchId;

/// The most bytes that the leaders of a core keep: what does not fit goes to the log.
pub(crate) const MOST_BYTES: usize = 16 << 20;
/// For how long something is kept before it goes to the log.
pub(crate) const KEPT_MS: u64 = 1_000;
/// From when on a transaction with something kept no longer commits in one entry: others may have undone it for its silence,
/// which takes them twice as long.
pub(crate) const OLD_MS: u64 = crate::intents::ABANDONED_AFTER_MS / 2;
/// The bytes from which on what a transaction keeps goes to the log in several entries, each of which has to fit in it.
const ENTRY_BYTES: usize = 1 << 20;
/// What a key costs besides its bytes.
const KEY_BYTES: usize = 128;

/// What is kept of a key.
#[derive(Clone, Debug)]
pub(crate) struct KeptKey {
    pub(crate) intent: Intent,
    /// When the first of it came and when the last did.
    pub(crate) since: Hlc,
    pub(crate) last: Hlc,
}

/// What a leader keeps.
pub(crate) struct Kept {
    /// What the sessions of its node see too.
    table: Own,
    /// What goes to the log in entries that are not applied yet, from here or straight, by the latch of each one: until then
    /// the log does not show it, and nobody may miss it.
    leaving: BTreeMap<LatchId, Vec<(Vec<u8>, KeptKey)>>,
    /// The bytes of all the leaders of the core.
    bytes: Arc<AtomicUsize>,
}

fn op_bytes(op: &IntentOp) -> usize {
    match op {
        IntentOp::Put { value, .. } => value.len(),
        IntentOp::Delete => 0,
    }
}

pub(crate) fn bytes_of(key: &[u8], intent: &Intent) -> usize {
    let rows = intent.rows.iter();
    let own: usize = rows
        .map(|r| r.values.iter().map(|(_, op)| op_bytes(op)).sum::<usize>() + r.locks.len() * 32)
        .sum();
    KEY_BYTES + 2 * key.len() + own
}

/// What a transaction has in an intent, and what the others do.
pub(crate) fn split(intent: Intent, txn: TxnId) -> (RowIntent, RowIntent) {
    let rows = intent.rows.unwrap_or_default();
    let (own, others) = rows.locks.into_iter().partition(|l| l.txn == txn);
    let (values, rest) =
        if intent.txn == txn { (rows.values, Vec::new()) } else { (Vec::new(), rows.values) };
    (RowIntent { values, locks: own }, RowIntent { values: rest, locks: others })
}

impl Kept {
    pub(crate) fn new(bytes: Arc<AtomicUsize>) -> Kept {
        Kept { table: Own::new(Arc::clone(&bytes)), leaving: BTreeMap::new(), bytes }
    }

    /// What the sessions see and add to.
    pub(crate) fn table(&self) -> &HeldRows {
        &self.table
    }

    /// The same, for the views of the range.
    pub(crate) fn shared(&self) -> Arc<HeldRows> {
        self.table.shared()
    }

    /// Lets the sessions add nothing more, because the range is about to change hands: whether nothing is left.
    pub(crate) fn drain(&self) -> bool {
        // Before it looks: a session that is adding something then is seen (`spec/tla/SharedRows.tla`).
        self.table.set_open(false);
        self.table.is_empty()
    }

    /// Leaves an intent in a key, or nothing.
    pub(crate) fn set(&self, key: &[u8], intent: Option<Intent>, now: Hlc) {
        self.table.set(key, intent, now);
    }

    /// What a transaction has in a key goes to the log in the entry with a latch.
    pub(crate) fn take(&mut self, key: &[u8], txn: TxnId, latch: LatchId) {
        let own = self.table.take(key, txn);
        // Faulty variant: it is nowhere until the entry is applied.
        let Some(own) = own.filter(|_| !cfg!(teseladb_bug = "kept_until_proposed")) else {
            return;
        };
        self.goes_with(latch, key.to_vec(), own);
    }

    /// What a transaction leaves in a key went straight to the log, at a mark, in the entry with a latch.
    pub(crate) fn goes(&mut self, change: Change, (txn, at): (TxnId, Hlc), latch: LatchId) {
        let own = change.intent.and_then(|i| split(i, txn).0.into_intent(txn));
        if let Some(intent) = own {
            self.goes_with(latch, change.key, KeptKey { intent, since: at, last: at });
        }
    }

    fn goes_with(&mut self, latch: LatchId, key: Vec<u8>, own: KeptKey) {
        self.bytes.fetch_add(bytes_of(&key, &own.intent), Ordering::Relaxed);
        self.leaving.entry(latch).or_default().push((key, own));
    }

    /// The entry with a latch is applied, or was lost.
    pub(crate) fn left(&mut self, latch: LatchId) {
        let left = self.leaving.remove(&latch).unwrap_or_default();
        self.free(&left);
    }

    fn free(&self, left: &[(Vec<u8>, KeptKey)]) {
        let had: usize = left.iter().map(|(key, k)| bytes_of(key, &k.intent)).sum();
        self.bytes.fetch_sub(had, Ordering::Relaxed);
    }

    /// What is on its way to the log in a key.
    pub(crate) fn leaving(&self, key: &[u8]) -> impl Iterator<Item = &KeptKey> {
        self.leaving.values().flatten().filter(move |(k, _)| k == key).map(|(_, k)| k)
    }

    /// How many transactions have something here.
    pub(crate) fn transactions(&self) -> usize {
        self.txns(|_| true).len()
    }

    /// Those with something that is so.
    fn txns(&self, so: impl Fn(&KeptKey) -> bool) -> BTreeSet<TxnId> {
        let mut found = BTreeSet::new();
        self.table.each_in(b"", b"", |_, k| {
            if so(k) {
                found.extend(txns_of(&k.intent));
            }
        });
        found
    }

    /// The transactions with something older than a time, with what each one has, up to the bytes of an entry.
    pub(crate) fn older(&self, than_ms: u64) -> Vec<(TxnId, Vec<Left>)> {
        let txns = self.txns(|k| k.since.physical <= than_ms).into_iter();
        let mut old: BTreeMap<TxnId, (usize, Vec<Left>)> =
            txns.map(|txn| (txn, Default::default())).collect();
        if old.is_empty() {
            return Vec::new();
        }
        self.table.each_in(b"", b"", |key, k| {
            for txn in txns_of(&k.intent).collect::<BTreeSet<_>>() {
                let of_txn = old.get_mut(&txn).filter(|(bytes, _)| *bytes < ENTRY_BYTES);
                let (Some((bytes, left)), Some(mode)) = (of_txn, mode_of(&k.intent, txn)) else {
                    continue;
                };
                *bytes += bytes_of(key, &k.intent);
                let values =
                    k.intent.rows.as_ref().filter(|_| k.intent.txn == txn).map(|r| &r.values);
                let order = values.and_then(|v| v.last()).map(|(order, _)| *order);
                left.push(Left { key: key.to_vec(), mode, order });
            }
        });
        old.into_iter().map(|(txn, (_, left))| (txn, left)).collect()
    }

    /// What an interval has that the log does not show: what is kept and what is on its way. An empty end is no end.
    pub(crate) fn visible(&self, start: &[u8], end: &[u8]) -> Vec<(Vec<u8>, KeptKey)> {
        let inside = |k: &[u8]| k >= start && (end.is_empty() || k < end);
        let leaving = self.leaving.values().flatten().filter(|(k, _)| inside(k));
        let mut found: Vec<_> = leaving.cloned().collect();
        self.table.each_in(start, end, |key, k| found.push((key.to_vec(), k.clone())));
        found
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        for left in std::mem::take(&mut self.leaving).values() {
            self.free(left);
        }
    }
}

fn txns_of(intent: &Intent) -> impl Iterator<Item = TxnId> + '_ {
    intent.rows.iter().flat_map(|r| &r.locks).map(|l| l.txn)
}

/// A key with what the log and the memory of the leader have of it.
pub(crate) struct Layers {
    /// What the log has.
    pub(crate) logged: Current,
    /// What is kept, over the same committed value.
    pub(crate) kept: Option<(KeptKey, Current)>,
    /// Both.
    both: Option<Current>,
}

impl Layers {
    pub(crate) fn new(logged: Current, kept: Option<KeptKey>) -> Layers {
        let kept = kept.map(|k| {
            let intent = Some((k.last, k.intent.clone()));
            (k, Current { intent, committed: logged.committed.clone() })
        });
        let both = kept.as_ref().map(|(k, own)| match &logged.intent {
            None => own.clone(),
            Some((ts, below)) => {
                let joined = join(below, &k.intent);
                Current {
                    intent: joined.map(|i| ((*ts).max(k.last), i)),
                    committed: own.committed.clone(),
                }
            }
        });
        Layers { logged, kept, both }
    }

    /// All there is in the key, as the rules look at it.
    pub(crate) fn all(&self) -> &Current {
        self.both.as_ref().unwrap_or(&self.logged)
    }

    /// What is kept, for a change that stays in the memory.
    pub(crate) fn in_memory(&self) -> Current {
        let nothing = || Current { intent: None, committed: self.logged.committed.clone() };
        self.kept.as_ref().map_or_else(nothing, |(_, own)| own.clone())
    }

    /// What the log has with what is kept of a transaction, for a change of it that goes to the log.
    pub(crate) fn with(&self, txn: TxnId) -> Current {
        let own = self.kept.as_ref().map(|(k, _)| (k.last, split(k.intent.clone(), txn).0));
        let Some((last, own)) = own.filter(|(_, own)| own.holds(txn, txn)) else {
            return self.logged.clone();
        };
        let Some(own) = own.into_intent(txn) else { return self.logged.clone() };
        let intent = match &self.logged.intent {
            None => Some((last, own)),
            Some((ts, below)) => join(below, &own).map(|i| (*ts, i)),
        };
        Current { intent, committed: self.logged.committed.clone() }
    }

    /// Whether the log has something of a transaction here.
    pub(crate) fn is_logged(&self, txn: TxnId) -> bool {
        let Some((_, i)) = &self.logged.intent else { return false };
        i.rows.as_ref().is_some_and(|r| r.holds(i.txn, txn))
    }

    /// Whether something of a transaction is kept here.
    pub(crate) fn is_kept(&self, txn: TxnId) -> bool {
        let Some((k, _)) = &self.kept else { return false };
        k.intent.rows.as_ref().is_some_and(|r| r.holds(k.intent.txn, txn))
    }

    /// The mark of the intent in the log, which a change of it replaces.
    pub(crate) fn logged_at(&self) -> Option<Hlc> {
        self.logged.intent.as_ref().map(|(ts, _)| *ts)
    }

    /// Whether the log has a value of another transaction here, whose mark stays.
    pub(crate) fn has_value_of_another(&self, txn: TxnId) -> bool {
        self.logged.intent.as_ref().is_some_and(|(_, i)| i.txn != txn && i.txn != NOBODY)
    }
}

/// Two intents of a key as one. Only one of them has values: a writer lets no other write.
fn join(a: &Intent, b: &Intent) -> Option<Intent> {
    let (x, y) = (a.rows.clone().unwrap_or_default(), b.rows.clone().unwrap_or_default());
    let writer = if x.values.is_empty() { b.txn } else { a.txn };
    let mut values = [x.values, y.values].concat();
    values.sort_by_key(|(order, _)| *order);
    RowIntent { values, locks: [x.locks, y.locks].concat() }.into_intent(writer)
}

/// How strongly a transaction holds a key in an intent.
pub(crate) fn mode_of(intent: &Intent, txn: TxnId) -> Option<LockMode> {
    let locks = intent.rows.iter().flat_map(|r| &r.locks);
    locks.filter(|l| l.txn == txn).map(|l| l.mode).max()
}
