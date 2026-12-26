//! The ranges in memory: an ordered map with the versions of each key, the writes in course of its transactions and their
//! locks. It has no threads, so a wait calls what the test left in [`MemoryKv::on_wait`] to finish the other transaction.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use std::rc::Rc;

use teseladb_keys::Hlc;
use teseladb_keys::rel::row::Kind;
use teseladb_keys::rel::split;
use teseladb_lsm::Columns;
use teseladb_lsm::columns::typed::RowsBuilder;
use teseladb_range::pushdown::{Page, Program, Room};
use teseladb_rel_core::services::{Direction, RowLock, WaitPolicy};
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{SqlError, SqlResult, states};

use super::{
    Expect, Kept, Kv, KvChange, KvChanges, KvCursor, KvPages, KvPart, KvPiece, KvPieces, KvValue,
    KvWrite, LockOutcome, Place, ReadAt, ScanOpts, See, Span, SpanStats, Version, WriteBatch,
};
use crate::index::derived::Derived;

/// The value of a write; `None` is a removal.
type Value = Option<Rc<[u8]>>;

/// A committed write.
struct Committed {
    mark: Hlc,
    version: Version,
    value: Value,
}

/// A write in course.
struct Intent {
    order: u32,
    lock: RowLock,
    value: Value,
}

#[derive(Default)]
struct Key {
    /// The oldest first.
    committed: Vec<Committed>,
    /// The transaction that writes the key, with its writes in their order.
    writer: Option<(u64, Vec<Intent>)>,
    locks: Vec<(u64, RowLock, u32)>,
}

/// What to do to end a wait: it gets the ranges and the transaction waited for.
type OnWait = Box<dyn FnMut(&MemoryKv, u64)>;

#[derive(Default)]
struct State {
    keys: BTreeMap<Vec<u8>, Key>,
    counters: BTreeMap<Vec<u8>, u64>,
    open: Vec<u64>,
    last_txn: u64,
    clock: u64,
    /// The history before it was collected.
    collected: Hlc,
}

/// The ranges in memory. A copy is another handle to the same ones.
#[derive(Clone, Default)]
pub struct MemoryKv {
    state: Rc<RefCell<State>>,
    waiting: Rc<RefCell<Option<OnWait>>>,
    used: Rc<Cell<Usage>>,
    blocks: Rc<RefCell<Option<(Vec<Kind>, usize)>>>,
    /// The pages of work given.
    worked: Rc<Cell<usize>>,
    /// The batches written, and those of locks: each is an entry of the log.
    batches: Rc<Cell<usize>>,
    derived: Rc<Derived>,
    /// Where the ranges are, once a test says it.
    parts: Rc<RefCell<Vec<KvPart>>>,
}

/// How many keys of a scan count as a block.
const BLOCK: usize = 64;

fn conflicts(held: RowLock, wanted: RowLock) -> bool {
    use RowLock::{KeyShare, NoKeyUpdate, Share, Update};
    match held {
        KeyShare => wanted == Update,
        Share => matches!(wanted, NoKeyUpdate | Update),
        NoKeyUpdate => wanted != KeyShare,
        Update => true,
    }
}

fn version_of(txn: u64, order: u32) -> Version {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&txn.to_be_bytes());
    out[8..12].copy_from_slice(&order.to_be_bytes());
    Version(out)
}

impl Key {
    /// Who holds the key against a transaction that wants it in a mode.
    fn holder(&self, txn: u64, mode: RowLock) -> Option<u64> {
        let writer = self.writer.iter().flat_map(|(t, w)| w.iter().map(|i| (*t, i.lock)));
        let locks = self.locks.iter().map(|(t, l, _)| (*t, *l));
        writer.chain(locks).find(|(t, held)| *t != txn && conflicts(*held, mode)).map(|(t, _)| t)
    }

    /// The write a read sees: its value, its version and who is writing it.
    fn seen(&self, at: ReadAt) -> Option<(&Value, Version, Option<u64>)> {
        if let Some((txn, writes)) = &self.writer {
            let own = *txn == at.txn;
            let write = match at.see {
                See::Snapshot if own => writes.iter().rev().find(|i| i.order < at.order),
                See::Latest if own => writes.last(),
                See::Dirty => writes.last(),
                _ => None,
            };
            if let Some(write) = write {
                let version = version_of(*txn, write.order);
                return Some((&write.value, version, (!own).then_some(*txn)));
            }
        }
        let committed = match at.see {
            See::Snapshot => self.committed.iter().rev().find(|c| c.mark <= at.mark),
            _ => self.committed.last(),
        };
        committed.map(|c| (&c.value, c.version, None))
    }

    fn read(&self, at: ReadAt) -> Option<KvValue> {
        let (value, version, pending) = self.seen(at)?;
        value.clone().map(|bytes| KvValue { bytes, version, pending })
    }
}

impl State {
    fn value(&self, key: &[u8], at: ReadAt) -> Option<KvValue> {
        self.keys.get(key).and_then(|k| k.read(at))
    }

    /// What stops a write, if anything does.
    fn refused(&self, op: usize, batch: &WriteBatch) -> Option<KvWrite> {
        let write = &batch.ops[op];
        let latest = batch.at.seeing(See::Latest);
        match write.expect {
            Expect::Any => None,
            Expect::Absent => {
                self.value(&write.key, latest).map(|value| KvWrite::Exists { op, value })
            }
            Expect::Version(version) => {
                let key = self.keys.get(&write.key);
                match key.and_then(|k| k.seen(latest)) {
                    Some((Some(_), v, _)) if v == version => None,
                    _ => Some(KvWrite::Changed {
                        op,
                        value: self.value(&write.key, latest),
                        own: key.is_some_and(|k| {
                            k.writer.as_ref().is_some_and(|(t, _)| *t == batch.at.txn)
                        }),
                    }),
                }
            }
        }
    }

    fn apply(&mut self, batch: WriteBatch) {
        let ReadAt { txn, order, .. } = batch.at;
        for op in batch.ops {
            let key = self.keys.entry(op.key).or_default();
            if txn == 0 {
                self.clock += 1;
                let mark = Hlc { physical: self.clock, logical: 0 };
                key.committed.push(Committed {
                    mark,
                    version: version_of(0, self.clock as u32),
                    value: op.value,
                });
                continue;
            }
            let (_, writes) = key.writer.get_or_insert_with(|| (txn, Vec::new()));
            writes.retain(|i| i.order != order);
            writes.push(Intent { order, lock: op.lock, value: op.value });
        }
    }
}

impl MemoryKv {
    /// How many pages the programs have given since the last time this was asked.
    pub fn worked(&self) -> usize {
        self.worked.take()
    }

    /// The batches written so far, those of locks too.
    pub fn batches(&self) -> usize {
        self.batches.get()
    }

    /// Gives the rows of a table by columns from now on, in blocks of so many. Its columns are of these kinds.
    pub fn keep_blocks(&self, kinds: Vec<Kind>, rows: usize) {
        *self.blocks.borrow_mut() = Some((kinds, rows));
    }

    /// Empty ranges.
    pub fn new() -> MemoryKv {
        MemoryKv::default()
    }

    /// Starts a transaction and gives its number.
    pub fn begin(&self) -> u64 {
        let mut state = self.state.borrow_mut();
        state.last_txn += 1;
        let txn = state.last_txn;
        state.open.push(txn);
        txn
    }

    /// The mark of now: a snapshot taken at it sees what is committed.
    pub fn now(&self) -> Hlc {
        Hlc { physical: self.state.borrow().clock, logical: 0 }
    }

    /// Commits a transaction: its writes are seen from the next mark on.
    pub fn commit(&self, txn: u64) {
        let mut state = self.state.borrow_mut();
        state.clock += 1;
        let mark = Hlc { physical: state.clock, logical: 0 };
        for key in state.keys.values_mut() {
            key.locks.retain(|(t, ..)| *t != txn);
            if let Some((_, writes)) = key.writer.take_if(|(t, _)| *t == txn)
                && let Some(last) = writes.into_iter().next_back()
            {
                let version = version_of(txn, last.order);
                key.committed.push(Committed { mark, version, value: last.value });
            }
        }
        state.open.retain(|t| *t != txn);
    }

    /// Undoes what a transaction wrote and locked in the orders from `order` on; from 0, all of it, and it ends.
    pub fn rollback(&self, txn: u64, order: u32) {
        let mut state = self.state.borrow_mut();
        for key in state.keys.values_mut() {
            key.locks.retain(|(t, _, o)| *t != txn || *o < order);
            if let Some((t, writes)) = &mut key.writer
                && *t == txn
            {
                writes.retain(|i| i.order < order);
            }
            key.writer.take_if(|(_, writes)| writes.is_empty());
        }
        if order == 0 {
            state.open.retain(|t| *t != txn);
        }
    }

    /// Collects the history before a mark: what a read at it or after does not see.
    pub fn collect(&self, before: Hlc) {
        let mut state = self.state.borrow_mut();
        state.collected = state.collected.max(before);
        for key in state.keys.values_mut() {
            let kept = key.committed.iter().rposition(|c| c.mark <= before).unwrap_or(0);
            key.committed.drain(..kept);
            key.committed.pop_if(|c| c.value.is_none() && c.mark <= before);
        }
    }

    /// Says where the ranges are.
    pub fn set_parts(&self, parts: Vec<KvPart>) {
        *self.parts.borrow_mut() = parts;
    }

    /// Sets what ends the waits.
    pub fn on_wait(&self, f: impl FnMut(&MemoryKv, u64) + 'static) {
        *self.waiting.borrow_mut() = Some(Box::new(f));
    }

    /// The keys of a span with a value now, for the tests to look at.
    pub fn dump(&self, span: &Span) -> Vec<(Vec<u8>, Rc<[u8]>)> {
        let at = ReadAt { see: See::Latest, ..ReadAt::default() };
        let state = self.state.borrow();
        let range = state.keys.range(span.start.clone()..span.end.clone());
        range.filter_map(|(k, v)| Some((k.clone(), v.read(at)?.bytes))).collect()
    }

    fn count(&self, hit: usize, dirtied: usize) {
        let (hit, dirtied) = (hit as u64, dirtied as u64);
        let more = BlockUsage { hit, dirtied, ..BlockUsage::default() };
        self.used.set(self.used.get().plus(Usage { shared: more, ..Usage::default() }));
    }

    /// Whether a transaction has written or locked a key of a batch.
    fn holds(&self, txn: u64, batch: &WriteBatch) -> bool {
        let state = self.state.borrow();
        let held = |k: &Key| {
            k.writer.iter().map(|w| w.0).chain(k.locks.iter().map(|l| l.0)).any(|t| t == txn)
        };
        batch.ops.iter().filter_map(|op| state.keys.get(&op.key)).any(held)
    }

    fn is_open(&self, txn: u64) -> bool {
        self.state.borrow().open.contains(&txn)
    }

    /// Waits for a transaction. The function of the test runs without any borrow, so it can write and commit.
    fn wait(&self, txn: u64) -> SqlResult<()> {
        let hook = self.waiting.borrow_mut().take();
        let Some(mut hook) = hook else { return Err(deadlock()) };
        hook(self, txn);
        self.waiting.borrow_mut().get_or_insert(hook);
        if self.is_open(txn) { Err(deadlock()) } else { Ok(()) }
    }

    /// Waits until nobody holds a key against a mode; `false` when the caller does not wait.
    fn acquire(&self, key: &[u8], txn: u64, mode: RowLock, wait: WaitPolicy) -> SqlResult<bool> {
        loop {
            let holder = self.state.borrow().keys.get(key).and_then(|k| k.holder(txn, mode));
            match holder {
                None => return Ok(true),
                Some(_) if wait != WaitPolicy::Block => return Ok(false),
                Some(holder) => self.wait(holder)?,
            }
        }
    }
}

#[cold]
fn deadlock() -> SqlError {
    SqlError::new(states::T_R_DEADLOCK_DETECTED, "deadlock detected")
}

struct Cursor {
    kv: MemoryKv,
    at: ReadAt,
    span: Span,
    direction: Direction,
    given: usize,
}

impl KvCursor for Cursor {
    fn next(&mut self) -> SqlResult<Option<(Vec<u8>, KvValue)>> {
        if self.span.is_empty() {
            return Ok(None);
        }
        let state = self.kv.state.borrow();
        let bounds = (
            Bound::Included(self.span.start.as_slice()),
            Bound::Excluded(self.span.end.as_slice()),
        );
        let mut range = state.keys.range::<[u8], _>(bounds);
        let read = |(k, v): (&Vec<u8>, &Key)| Some((k.clone(), v.read(self.at)?));
        let found = match self.direction {
            Direction::Forward => range.find_map(read),
            Direction::Backward => range.rev().find_map(read),
        };
        drop(state);
        if self.given.is_multiple_of(BLOCK) {
            self.kv.count(1, 0);
        }
        self.given += 1;
        match (&found, self.direction) {
            (None, _) => self.span.end.clear(),
            (Some((key, _)), Direction::Forward) => {
                self.span.start.clone_from(key);
                self.span.start.push(0);
            }
            (Some((key, _)), Direction::Backward) => self.span.end.clone_from(key),
        }
        Ok(found)
    }
}

/// Some rows by columns and the next ones by themselves, in turns.
struct Pieces {
    cursor: Cursor,
    kinds: Vec<Kind>,
    rows: usize,
    in_block: bool,
    ready: VecDeque<KvPiece>,
}

impl Pieces {
    /// The rows as a block; `None` when one of them cannot be in it.
    fn block(&self, rows: &[(Vec<u8>, KvValue)]) -> Option<Columns> {
        let (last, _) = rows.last()?;
        let (table, part, _) = split(last)?;
        let mut block = RowsBuilder::new(table, part, self.kinds.clone());
        let add =
            |(key, v): &(Vec<u8>, KvValue)| block.add(key, &[&v.version.0[..], &v.bytes].concat());
        rows.iter()
            .all(add)
            .then(|| block.finish())?
            .and_then(|bytes| Columns::of_block(last.clone(), bytes, 0..rows.len()))
    }
}

impl KvPieces for Pieces {
    fn next(&mut self) -> SqlResult<Option<KvPiece>> {
        if self.ready.is_empty() {
            let mut rows = Vec::new();
            while rows.len() < self.rows {
                let Some(row) = self.cursor.next()? else { break };
                rows.push(row);
            }
            self.in_block = !self.in_block;
            match self.block(&rows).filter(|_| self.in_block) {
                Some(block) => self.ready.push_back(KvPiece::Columns(block)),
                None => self.ready.extend(rows.into_iter().map(|(k, v)| KvPiece::Row(k, v))),
            }
        }
        Ok(self.ready.pop_front())
    }
}

/// What a program makes of the rows of a span, of some at a time.
struct Pages {
    kv: MemoryKv,
    at: ReadAt,
    left: Option<Span>,
    program: Rc<Program>,
    rows: usize,
}

impl KvPages for Pages {
    fn next(&mut self) -> SqlResult<Option<Page>> {
        let Some(span) = self.left.take() else { return Ok(None) };
        self.kv.worked.set(self.kv.worked.get() + 1);
        let (kv, end, direction) = (self.kv.clone(), span.end.clone(), Direction::Forward);
        let mut cursor = Cursor { kv, at: self.at, span, direction, given: 0 };
        let rows = std::iter::from_fn(|| cursor.next().transpose());
        let rows = rows.map(|row| row.map(|(key, v)| (key, [&v.version.0[..], &v.bytes].concat())));
        let page = self.program.run(rows, Room { looked: self.rows, bytes: 1 << 20 })?;
        self.left = page.next.clone().map(|start| Span { start, end });
        Ok(Some(page))
    }
}

/// What changed, looked up at once.
struct Changes {
    ready: VecDeque<KvChange>,
    upto: Kept,
}

impl KvChanges for Changes {
    fn next(&mut self) -> SqlResult<Option<KvChange>> {
        Ok(self.ready.pop_front())
    }

    fn upto(&self) -> Option<Kept> {
        self.ready.is_empty().then_some(self.upto)
    }
}

impl Kv for MemoryKv {
    fn derived(&mut self) -> Option<Rc<Derived>> {
        Some(self.derived.clone())
    }

    /// Every commit takes the next mark, so nothing appears later at or below a snapshot.
    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>> {
        let state = self.state.borrow();
        if since != Kept::default() && (since.from < state.collected || since.seen > at.mark) {
            return Ok(None);
        }
        let mut ready = VecDeque::new();
        let keys = state.keys.iter().filter(|(key, _)| span.contains(key));
        for (key, k) in keys {
            let value = |version: Version, value: &Value| {
                value.clone().map(|bytes| KvValue { bytes, version, pending: None })
            };
            let committed = k.committed.iter().rev().find(|c| c.mark <= at.mark);
            if let Some(c) = committed.filter(|c| c.mark > since.from) {
                let value = value(c.version, &c.value);
                ready.push_back(KvChange { key: key.clone(), value, own: false });
            }
            let writes = k.writer.iter().filter(|(txn, _)| *txn == at.txn).flat_map(|(_, w)| w);
            if let Some(w) = writes.rev().find(|w| w.order < at.order) {
                let value = value(version_of(at.txn, w.order), &w.value);
                ready.push_back(KvChange { key: key.clone(), value, own: true });
            }
        }
        Ok(Some(Box::new(Changes { ready, upto: Kept { from: at.mark, seen: at.mark } })))
    }

    fn used(&mut self) -> Usage {
        self.used.take()
    }

    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        self.count(1, 0);
        Ok(self.state.borrow().value(key, at))
    }

    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>> {
        self.count(keys.len(), 0);
        let state = self.state.borrow();
        Ok(keys.iter().map(|k| state.value(k, at)).collect())
    }

    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>> {
        Ok(Box::new(Cursor { kv: self.clone(), at, span, direction: opts.direction, given: 0 }))
    }

    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>> {
        let Some((kinds, rows)) = self.blocks.borrow().clone() else { return Ok(None) };
        let direction = Direction::Forward;
        let cursor = Cursor { kv: self.clone(), at, span, direction, given: 0 };
        let ready = VecDeque::new();
        Ok(Some(Box::new(Pieces { cursor, kinds, rows, in_block: false, ready })))
    }

    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>> {
        let Some(rows) = self.blocks.borrow().as_ref().map(|(_, rows)| *rows) else {
            return Ok(None);
        };
        let (kv, program) = (self.clone(), program.clone());
        Ok(Some(Box::new(Pages { kv, at, left: Some(span), program, rows })))
    }

    fn write(&mut self, mut batch: WriteBatch) -> SqlResult<KvWrite> {
        self.batches.set(self.batches.get() + 1);
        if std::mem::take(&mut batch.apart) && !self.holds(batch.at.txn, &batch) {
            batch.at.txn = self.begin();
            let (txn, written) = (batch.at.txn, self.write(batch));
            match &written {
                Ok(KvWrite::Done(_)) => self.commit(txn),
                _ => self.rollback(txn, 0),
            }
            return written;
        }
        for (op, write) in batch.ops.iter().enumerate() {
            if !self.acquire(&write.key, batch.at.txn, write.lock, batch.wait)? {
                return Ok(KvWrite::Blocked { op });
            }
            if let Some(refused) = self.state.borrow().refused(op, &batch) {
                return Ok(refused);
            }
        }
        let version = version_of(batch.at.txn, batch.at.order);
        self.count(0, batch.ops.len());
        self.state.borrow_mut().apply(batch);
        Ok(KvWrite::Done(version))
    }

    fn lock(
        &mut self,
        keys: &[Vec<u8>],
        at: ReadAt,
        mode: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>> {
        self.batches.set(self.batches.get() + 1);
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if !self.acquire(key, at.txn, mode, wait)? {
                out.push(LockOutcome::Blocked);
                continue;
            }
            let mut state = self.state.borrow_mut();
            state.keys.entry(key.clone()).or_default().locks.push((at.txn, mode, at.order));
            out.push(LockOutcome::Locked);
        }
        Ok(out)
    }

    fn unlock(&mut self, key: &[u8], at: ReadAt) -> SqlResult<()> {
        if let Some(key) = self.state.borrow_mut().keys.get_mut(key)
            && let Some(last) = key.locks.iter().rposition(|(txn, ..)| *txn == at.txn)
        {
            key.locks.remove(last);
        }
        Ok(())
    }

    fn wait_for(&mut self, _: ReadAt, txn: u64, wait: WaitPolicy) -> SqlResult<bool> {
        if !self.is_open(txn) {
            return Ok(true);
        }
        if wait != WaitPolicy::Block {
            return Ok(false);
        }
        self.wait(txn).map(|()| true)
    }

    fn counted(&mut self, key: &[u8]) -> SqlResult<u64> {
        Ok(self.state.borrow().counters.get(key).copied().unwrap_or_default())
    }

    fn reserve(&mut self, key: &[u8], count: u64) -> SqlResult<u64> {
        let mut state = self.state.borrow_mut();
        let counter = state.counters.entry(key.to_vec()).or_default();
        *counter += count;
        Ok(*counter - count)
    }

    fn clear(&mut self, span: Span) -> SqlResult<()> {
        let mut state = self.state.borrow_mut();
        state.keys.retain(|k, _| !span.contains(k));
        state.counters.retain(|k, _| !span.contains(k));
        Ok(())
    }

    // As the ranges do: each time every other one of the cuts in a row goes, and the next time the rest.
    fn join_ranges(&mut self, span: &Span) -> SqlResult<usize> {
        let inside = |key: &[u8]| key > span.start.as_slice() && key < span.end.as_slice();
        let mut parts = self.parts.borrow_mut();
        let cuts = parts.iter().skip(1).filter(|p| inside(&p.start)).count();
        let mut joined: Vec<KvPart> = Vec::new();
        let mut taken = false;
        for part in parts.drain(..) {
            match joined.last_mut() {
                Some(last) if inside(&part.start) && !taken => {
                    last.end = part.end;
                    taken = true;
                }
                _ => {
                    taken = false;
                    joined.push(part);
                }
            }
        }
        *parts = joined;
        Ok(cuts)
    }

    /// What is written here takes the order of its command, and the next one sees it.
    fn place(&mut self, at: ReadAt) -> SqlResult<Place> {
        Ok(Place { txn: at.txn, order: at.order, keep: None })
    }

    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        let rows = self.dump(span);
        let bytes = rows.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum();
        Ok(SpanStats { leaders: vec![1], here: 1, keys: rows.len() as u64, bytes })
    }

    fn parts(&mut self, _: &Span) -> SqlResult<Vec<KvPart>> {
        Ok(self.parts.borrow().clone())
    }

    /// The pieces of a part have the same number of keys.
    fn part_cuts(&mut self, part: &KvPart, places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        let rows = self.dump(&Span { start: part.start.clone(), end: part.end.clone() });
        let at = |place: &u64| (rows.len() as u64 * place / part.pieces) as usize;
        Ok(places.iter().filter_map(|place| rows.get(at(place))).map(|(k, _)| k.clone()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(kv: &MemoryKv, txn: u64, order: u32) -> ReadAt {
        ReadAt { txn, mark: kv.now(), order, see: See::Snapshot }
    }

    fn put(kv: &MemoryKv, at: ReadAt, key: &str, value: &str, expect: Expect) -> KvWrite {
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(key.into(), Some(value.into()), expect);
        kv.clone().write(batch).unwrap()
    }

    fn get(kv: &MemoryKv, at: ReadAt, key: &str) -> Option<String> {
        let value = kv.clone().get(key.as_bytes(), at).unwrap();
        value.map(|v| String::from_utf8(v.bytes.to_vec()).unwrap())
    }

    #[test]
    fn a_snapshot_sees_what_was_committed_and_the_commands_before() {
        let mut kv = MemoryKv::new();
        let (a, b) = (kv.begin(), kv.begin());
        let old = at(&kv, b, 0);
        put(&kv, at(&kv, a, 0), "k", "1", Expect::Absent);
        assert_eq!(get(&kv, at(&kv, a, 0), "k"), None);
        assert_eq!(get(&kv, at(&kv, a, 1), "k").as_deref(), Some("1"));
        assert_eq!(get(&kv, old, "k"), None);
        assert_eq!(kv.get(b"k", old.seeing(See::Dirty)).unwrap().unwrap().pending, Some(a));
        kv.commit(a);
        assert_eq!(get(&kv, old, "k"), None);
        assert_eq!(get(&kv, old.seeing(See::Latest), "k").as_deref(), Some("1"));
        assert_eq!(get(&kv, at(&kv, b, 0), "k").as_deref(), Some("1"));
    }

    #[test]
    fn a_write_waits_and_is_refused_by_what_it_finds() {
        let mut kv = MemoryKv::new();
        let (a, b) = (kv.begin(), kv.begin());
        put(&kv, at(&kv, a, 0), "k", "1", Expect::Absent);
        let mut batch =
            WriteBatch { at: at(&kv, b, 0), wait: WaitPolicy::Error, ..WriteBatch::default() };
        batch.add(b"k".to_vec(), Some(b"2".to_vec()), Expect::Absent);
        assert_eq!(kv.write(batch.clone()).unwrap(), KvWrite::Blocked { op: 0 });
        batch.wait = WaitPolicy::Block;
        assert_eq!(kv.write(batch.clone()).unwrap_err().code, states::T_R_DEADLOCK_DETECTED);
        kv.on_wait(|kv, txn| kv.commit(txn));
        assert!(matches!(kv.write(batch).unwrap(), KvWrite::Exists { op: 0, .. }));
    }

    #[test]
    fn a_change_expects_the_version_it_read() {
        let kv = MemoryKv::new();
        let a = kv.begin();
        let KvWrite::Done(first) = put(&kv, at(&kv, a, 0), "k", "1", Expect::Any) else { panic!() };
        kv.commit(a);
        let b = kv.begin();
        let expect = Expect::Version(first);
        assert!(matches!(put(&kv, at(&kv, b, 0), "k", "2", expect), KvWrite::Done(_)));
        let again = put(&kv, at(&kv, b, 0), "k", "3", expect);
        assert!(matches!(again, KvWrite::Changed { own: true, value: Some(_), .. }));
        kv.rollback(b, 0);
        assert_eq!(get(&kv, at(&kv, 0, 0), "k").as_deref(), Some("1"));
    }

    #[test]
    fn a_rollback_undoes_the_orders_from_one_on() {
        let kv = MemoryKv::new();
        let a = kv.begin();
        put(&kv, at(&kv, a, 1), "k", "1", Expect::Any);
        put(&kv, at(&kv, a, 2), "k", "2", Expect::Any);
        put(&kv, at(&kv, a, 2), "j", "2", Expect::Any);
        kv.rollback(a, 2);
        assert_eq!(get(&kv, at(&kv, a, 9), "k").as_deref(), Some("1"));
        assert_eq!(get(&kv, at(&kv, a, 9), "j"), None);
    }

    #[test]
    fn a_scan_goes_both_ways_and_locks_conflict_by_their_modes() {
        let mut kv = MemoryKv::new();
        let a = kv.begin();
        for k in ["a1", "a2", "b"] {
            put(&kv, at(&kv, a, 0), k, k, Expect::Any);
        }
        kv.commit(a);
        let now = at(&kv, 0, 0);
        for (direction, wanted) in
            [(Direction::Forward, ["a1", "a2"]), (Direction::Backward, ["a2", "a1"])]
        {
            let opts = ScanOpts { direction, ..ScanOpts::default() };
            let mut scan = kv.scan(Span::prefix(b"a".to_vec()), now, opts).unwrap();
            let keys: Vec<_> =
                std::iter::from_fn(|| scan.next().unwrap()).map(|(k, _)| k).collect();
            assert_eq!(keys, wanted.map(|k| k.as_bytes().to_vec()));
        }
        let (b, c) = (kv.begin(), kv.begin());
        let key = [b"a1".to_vec()];
        let mut lock =
            |txn, mode| kv.lock(&key, ReadAt { txn, ..now }, mode, WaitPolicy::Skip).unwrap()[0];
        assert_eq!(lock(b, RowLock::KeyShare), LockOutcome::Locked);
        assert_eq!(lock(c, RowLock::NoKeyUpdate), LockOutcome::Locked);
        assert_eq!(lock(b, RowLock::Share), LockOutcome::Blocked);
        assert_eq!(lock(c, RowLock::Update), LockOutcome::Blocked);
        assert_eq!(kv.reserve(b"n", 10).unwrap(), 0);
        assert_eq!(kv.reserve(b"n", 1).unwrap(), 10);
    }
}
