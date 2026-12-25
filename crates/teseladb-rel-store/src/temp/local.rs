//! The temporary tables of a session. Only its transactions, one after another, read and write them: there is nothing to
//! wait for, and a write is seen by its order in the transaction, or by all when it is of one that committed.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use teseladb_keys::rel::{TABLE_LEN, TableSpace};
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{HashSet, SqlResult};

use super::pages::{Entry, Pages, Write};
use crate::kv::{
    Expect, KvCursor, KvValue, KvWrite, Place, ReadAt, See, Span, SpanStats, Version, WriteBatch,
};

/// How many keys written are remembered to undo them without looking for them.
const JOURNAL: usize = 100_000;

/// A transaction inside another that has used the tables.
struct Level {
    depth: usize,
    /// Its first write.
    first: u64,
    /// How many spans to free there were before it.
    garbage: usize,
}

/// The tables.
pub(crate) struct Local {
    spaces: HashSet<TableSpace>,
    pub(super) pages: Pages,
    counters: BTreeMap<Vec<u8>, u64>,
    /// The number of the next write.
    next: u64,
    /// The last writes with their keys.
    journal: VecDeque<(u64, Vec<u8>)>,
    /// The writes before this one are not in the journal.
    known: u64,
    /// What to free when the transaction commits.
    garbage: Vec<Span>,
    levels: Vec<Level>,
    /// Whether the end of the transaction in course will be told.
    pub(super) waits: bool,
}

impl Default for Local {
    fn default() -> Local {
        Local {
            spaces: HashSet::default(),
            pages: Pages::all_in_memory(),
            counters: BTreeMap::new(),
            next: 1,
            journal: VecDeque::new(),
            known: 1,
            garbage: Vec::new(),
            levels: Vec::new(),
            waits: false,
        }
    }
}

fn version(txn: u64, order: u32) -> Version {
    Version((u128::from(txn) << 64 | u128::from(order)).to_be_bytes())
}

/// The write a read sees.
fn seen(writes: &[Write], at: ReadAt, settled: u64) -> Option<KvValue> {
    let found = match at.see {
        See::Snapshot => writes.iter().rev().find(|w| w.seq < settled || w.order < at.order),
        See::Latest | See::Dirty => writes.last(),
    }?;
    let bytes = found.value.clone()?;
    Some(KvValue { bytes, version: version(found.txn, found.order), pending: None })
}

/// Forgets the writes of the transaction that nobody can see any more: another came after, and none of the moments that
/// may be read is between the two.
fn forget(writes: &mut Vec<Write>, settled: u64, keep: &[u32]) {
    let next: Vec<u32> = writes.iter().skip(1).map(|w| w.order).collect();
    let mut next = next.into_iter();
    writes.retain(|w| match next.next() {
        Some(after) if w.seq >= settled => keep.iter().any(|k| w.order < *k && *k <= after),
        _ => true,
    });
}

impl Local {
    /// Notes that a table is temporary.
    pub fn add(&mut self, space: TableSpace) {
        self.spaces.insert(space);
    }

    /// Whether there is any.
    pub fn is_used(&self) -> bool {
        !self.spaces.is_empty()
    }

    /// Whether a key is of one of them.
    pub fn has(&self, key: &[u8]) -> bool {
        if self.spaces.is_empty() {
            return false;
        }
        let Some([_, d0, d1, d2, d3, t0, t1, t2, t3]) = key.first_chunk::<TABLE_LEN>() else {
            return false;
        };
        let database = u32::from_be_bytes([*d0, *d1, *d2, *d3]);
        let table = u32::from_be_bytes([*t0, *t1, *t2, *t3]);
        self.spaces.contains(&TableSpace { database, table })
    }

    /// The value of a key.
    pub fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        let settled = self.pages.settled;
        Ok(self.pages.get(key)?.and_then(|e| seen(&e.writes, at, settled)))
    }

    /// What stops a write, if anything does.
    fn refused(&mut self, op: usize, batch: &WriteBatch) -> SqlResult<Option<KvWrite>> {
        let write = &batch.ops[op];
        if write.expect == Expect::Any {
            return Ok(None);
        }
        let (settled, latest) = (self.pages.settled, batch.at.seeing(See::Latest));
        let writes = self.pages.get(&write.key)?.map(|e| e.writes).unwrap_or_default();
        let value = seen(&writes, latest, settled);
        Ok(match (write.expect, value) {
            (Expect::Absent, Some(value)) => Some(KvWrite::Exists { op, value }),
            (Expect::Any | Expect::Absent, _) => None,
            (Expect::Version(wanted), Some(value)) if value.version == wanted => None,
            (Expect::Version(_), value) => {
                let own = writes.last().is_some_and(|w| w.seq >= settled);
                Some(KvWrite::Changed { op, value, own })
            }
        })
    }

    /// Writes a batch. `place` gives its order, which it is only asked for once nothing stops it.
    pub fn write(
        &mut self,
        batch: WriteBatch,
        place: impl FnOnce() -> SqlResult<Place>,
    ) -> SqlResult<KvWrite> {
        for op in 0..batch.ops.len() {
            if let Some(refused) = self.refused(op, &batch)? {
                return Ok(refused);
            }
        }
        let Place { txn, order, keep } = place()?;
        let settled = self.pages.settled;
        for op in batch.ops {
            let write = Write { seq: self.next, txn, order, value: op.value };
            // Noted before, so that one that fails half way is undone with the rest.
            self.note(write.seq, &op.key);
            self.next += 1;
            self.pages.change(&op.key, |writes| {
                writes.push(write);
                if let Some(keep) = &keep {
                    forget(writes, settled, keep);
                }
            })?;
        }
        if !self.waits {
            self.end(true)?;
        }
        Ok(KvWrite::Done(version(txn, order)))
    }

    fn note(&mut self, seq: u64, key: &[u8]) {
        if self.journal.len() >= JOURNAL
            && let Some((seq, _)) = self.journal.pop_front()
        {
            self.known = seq + 1;
        }
        self.journal.push_back((seq, key.to_vec()));
    }

    /// Undoes the writes from one on.
    fn undo(&mut self, from: u64) -> SqlResult<()> {
        if self.known > from {
            self.journal.retain(|(seq, _)| *seq < from);
            return self.pages.undo(from);
        }
        while let Some((_, key)) = self.journal.pop_back_if(|(seq, _)| *seq >= from) {
            self.pages.change(&key, |writes| writes.retain(|w| w.seq < from))?;
        }
        Ok(())
    }

    /// Adds to a counter, which nothing undoes, and gives what it had.
    pub fn reserve(&mut self, key: &[u8], count: u64) -> u64 {
        let counter = self.counters.entry(key.to_vec()).or_default();
        *counter += count;
        *counter - count
    }

    /// What a counter has.
    pub fn counted(&self, key: &[u8]) -> u64 {
        self.counters.get(key).copied().unwrap_or_default()
    }

    /// Removes a span.
    pub fn clear(&mut self, span: &Span) -> SqlResult<()> {
        self.counters.retain(|k, _| !span.contains(k));
        self.pages.clear(span)
    }

    /// Leaves a span to be freed if the transaction commits.
    pub fn free(&mut self, span: Span) {
        self.garbage.push(span);
    }

    /// How much a span holds. It is all in this node.
    pub fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        let (keys, bytes) = self.pages.measure(span)?;
        Ok(SpanStats { keys, bytes, ..SpanStats::default() })
    }

    /// What was read and written since the last time.
    pub fn used(&mut self) -> Usage {
        Usage { local: std::mem::take(&mut self.pages.used), ..Usage::default() }
    }

    /// Notes that a transaction inside another uses the tables. `false` when it was already known.
    pub(super) fn enter(&mut self, depth: usize) -> bool {
        if self.levels.last().is_some_and(|l| l.depth >= depth) {
            return false;
        }
        self.levels.push(Level { depth, first: self.next, garbage: self.garbage.len() });
        true
    }

    /// A transaction inside another ended. When it joins one that had not used the tables, that one has now, and its
    /// depth is given.
    pub(super) fn leave(&mut self, depth: usize, joined: bool) -> SqlResult<Option<usize>> {
        let Some(at) = self.levels.iter().position(|l| l.depth >= depth) else { return Ok(None) };
        let Level { first, garbage, .. } = self.levels[at];
        self.levels.truncate(at);
        if !joined {
            self.garbage.truncate(garbage);
            return self.undo(first).map(|()| None);
        }
        let outer = depth - 1;
        if outer < 2 || self.levels.last().is_some_and(|l| l.depth >= outer) {
            return Ok(None);
        }
        self.levels.push(Level { depth: outer, first, garbage });
        Ok(Some(outer))
    }

    /// The transaction ended.
    pub(super) fn end(&mut self, committed: bool) -> SqlResult<()> {
        self.waits = false;
        self.levels.clear();
        let garbage = std::mem::take(&mut self.garbage);
        let undone = if committed { Ok(()) } else { self.undo(self.pages.settled) };
        self.journal.clear();
        (self.pages.settled, self.known) = (self.next, self.next);
        undone?;
        let freed = if committed { garbage } else { Vec::new() };
        freed.iter().try_for_each(|span| self.clear(span))
    }
}

/// A scan of the tables.
pub(super) struct Cursor {
    pub local: Rc<RefCell<Local>>,
    pub at: ReadAt,
    pub span: Span,
    pub direction: Direction,
}

impl KvCursor for Cursor {
    fn next(&mut self) -> SqlResult<Option<(Vec<u8>, KvValue)>> {
        let mut local = self.local.borrow_mut();
        let (settled, at) = (local.pages.settled, self.at);
        let backward = self.direction == Direction::Backward;
        let see = |e: &Entry| seen(&e.writes, at, settled);
        let found = local.pages.next(&self.span, backward, see)?;
        match &found {
            None => self.span.end.clear(),
            Some((key, _)) if backward => self.span.end.clone_from(key),
            Some((key, _)) => {
                self.span.start.clone_from(key);
                self.span.start.push(0);
            }
        }
        Ok(found)
    }
}
