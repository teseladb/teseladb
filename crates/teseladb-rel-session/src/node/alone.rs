//! The transactions of the session that writes the catalogs of a new cluster. It is alone with its rows, which are in
//! memory, so nothing waits and nobody else sees them.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_range::pushdown::Program;
use teseladb_rel_core::services::{EndHook, Isolation, RowLock, Snapshot, WaitPolicy};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, Txn};
use teseladb_rel_store::index::derived::Derived;
use teseladb_rel_store::kv::memory::MemoryKv;
use teseladb_rel_store::kv::{
    Kept, Kv, KvChanges, KvCursor, KvHandle, KvPages, KvPart, KvPieces, KvSource, KvValue, KvWrite,
    LockOutcome, LockedAs, Place, ReadAt, ScanOpts, Span, SpanStats, Version, WriteBatch,
};
use teseladb_rel_txn::client::Name;

/// Keys with their values.
pub type Pairs = Vec<(Vec<u8>, Rc<[u8]>)>;
/// How many numbers were given of each counter.
type Counters = Rc<RefCell<BTreeMap<Vec<u8>, u64>>>;

/// The rows and the transaction in course.
#[derive(Default)]
pub struct Alone {
    kv: MemoryKv,
    counters: Counters,
    txn: Cell<u64>,
    order: Cell<u32>,
    /// The first command of each transaction inside another.
    levels: RefCell<Vec<u32>>,
    /// What runs at the end of the transaction at each level.
    hooks: RefCell<Vec<(usize, EndHook)>>,
}

impl Alone {
    /// Every key with its value, and the counters with how many numbers they gave.
    pub fn all(&self) -> (Pairs, Vec<(Vec<u8>, u64)>) {
        let rows = self.kv.dump(&Span { start: Vec::new(), end: vec![0xFF] });
        (rows, self.counters.borrow().iter().map(|(k, n)| (k.clone(), *n)).collect())
    }

    fn end(&self, s: &mut Session, level: usize, commit: bool) -> SqlResult<()> {
        let (ended, left): (Vec<_>, Vec<_>) =
            self.hooks.take().into_iter().partition(|(at, _)| *at >= level);
        self.hooks.replace(left);
        ended.into_iter().try_for_each(|(_, hook)| hook(s, commit))
    }

    /// Leaves the innermost transaction: its level and its first command.
    fn leave(&self) -> SqlResult<(usize, u32)> {
        let mut levels = self.levels.borrow_mut();
        let level = levels.len() + 1;
        let first = levels.pop().ok_or_else(|| SqlError::internal("no transaction inside"))?;
        Ok((level, first))
    }
}

impl KvSource for Alone {
    fn kv(&self, _: &mut Session) -> SqlResult<KvHandle> {
        let (kv, counters) = (self.kv.clone(), self.counters.clone());
        Ok(Rc::new(RefCell::new(Counted { kv, counters })))
    }

    fn at(&self, _: &mut Session) -> SqlResult<ReadAt> {
        let (txn, order) = (self.txn.get(), self.order.get());
        Ok(ReadAt { txn, order, mark: self.kv.now(), ..ReadAt::default() })
    }
}

/// The keys in memory, with what was taken of the counters written down: they are not among the keys.
struct Counted {
    kv: MemoryKv,
    counters: Counters,
}

impl Kv for Counted {
    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>> {
        self.kv.changes(span, since, at)
    }

    fn derived(&mut self) -> Option<Rc<Derived>> {
        self.kv.derived()
    }

    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        self.kv.get(key, at)
    }

    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>> {
        self.kv.get_many(keys, at)
    }

    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>> {
        self.kv.scan(span, at, opts)
    }

    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>> {
        self.kv.scan_columns(span, at)
    }

    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>> {
        self.kv.work(span, at, program)
    }

    fn write(&mut self, batch: WriteBatch) -> SqlResult<KvWrite> {
        self.kv.write(batch)
    }

    fn lock(
        &mut self,
        keys: &[Vec<u8>],
        at: ReadAt,
        mode: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>> {
        self.kv.lock(keys, at, mode, wait)
    }

    fn lock_as(
        &mut self,
        key: &[u8],
        at: ReadAt,
        how: (RowLock, WaitPolicy),
        version: Version,
    ) -> SqlResult<LockedAs> {
        self.kv.lock_as(key, at, how, version)
    }

    fn unlock(&mut self, key: &[u8], at: ReadAt) -> SqlResult<()> {
        self.kv.unlock(key, at)
    }

    fn wait_for(&mut self, at: ReadAt, txn: u64, wait: WaitPolicy) -> SqlResult<bool> {
        self.kv.wait_for(at, txn, wait)
    }

    fn counted(&mut self, key: &[u8]) -> SqlResult<u64> {
        self.kv.counted(key)
    }

    fn reserve(&mut self, key: &[u8], count: u64) -> SqlResult<u64> {
        *self.counters.borrow_mut().entry(key.to_vec()).or_default() += count;
        self.kv.reserve(key, count)
    }

    fn clear(&mut self, span: Span) -> SqlResult<()> {
        self.counters.borrow_mut().retain(|k, _| !span.contains(k));
        self.kv.clear(span)
    }

    fn join_ranges(&mut self, span: &Span) -> SqlResult<usize> {
        self.kv.join_ranges(span)
    }

    fn place(&mut self, at: ReadAt) -> SqlResult<Place> {
        self.kv.place(at)
    }

    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        // The size of a table of the new cluster is worked out here, and it is the one it has in the ranges.
        let stats = self.kv.stats(span)?;
        Ok(SpanStats { bytes: stats.bytes + stats.keys * Name::LEN as u64, ..stats })
    }

    fn parts(&mut self, span: &Span) -> SqlResult<Vec<KvPart>> {
        self.kv.parts(span)
    }

    fn part_cuts(&mut self, part: &KvPart, places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        self.kv.part_cuts(part, places)
    }
}

/// The transactions of a session over it.
pub struct AloneTxn(pub Rc<Alone>);

fn no_sequences<T>() -> SqlResult<T> {
    Err(SqlError::internal("a new cluster has no sequences"))
}

impl Txn for AloneTxn {
    fn begin(&self, _: &mut Session, _: Isolation, _: bool, _: bool) -> SqlResult<()> {
        self.0.txn.set(self.0.kv.begin());
        self.0.order.set(1);
        Ok(())
    }

    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        self.0.end(s, 1, true)?;
        self.0.kv.commit(self.0.txn.replace(0));
        Ok(())
    }

    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        self.0.kv.rollback(self.0.txn.replace(0), 0);
        self.0.levels.borrow_mut().clear();
        self.0.end(s, 1, false)
    }

    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        self.command_counter_increment(s)?;
        self.0.levels.borrow_mut().push(self.0.order.get());
        Ok(())
    }

    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        let (level, _) = self.0.leave()?;
        self.0.end(s, level, true)
    }

    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        let (level, first) = self.0.leave()?;
        self.0.kv.rollback(self.0.txn.get(), first);
        self.0.end(s, level, false)
    }

    fn depth(&self, _: &mut Session) -> usize {
        if self.0.txn.get() == 0 { 0 } else { self.0.levels.borrow().len() + 1 }
    }

    fn isolation(&self, _: &mut Session) -> Isolation {
        Isolation::ReadCommitted
    }

    fn read_only(&self, _: &mut Session) -> bool {
        false
    }

    fn statement_snapshot(&self, _: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(Rc::new(())))
    }

    fn push_snapshot(&self, _: &mut Session, _: Snapshot) {}

    fn pop_snapshot(&self, _: &mut Session) {}

    fn update_active_snapshot(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn command_counter_increment(&self, _: &mut Session) -> SqlResult<()> {
        self.0.order.set(self.0.order.get() + 1);
        Ok(())
    }

    fn xid(&self, _: &mut Session) -> SqlResult<u64> {
        match self.0.txn.get() {
            0 => Err(SqlError::internal("a number of transaction outside any")),
            txn => Ok(txn),
        }
    }

    fn lock_table(&self, _: &mut Session, _: Oid, _: i32, _: WaitPolicy) -> SqlResult<bool> {
        Ok(true)
    }

    fn unlock_table(&self, _: &mut Session, _: Oid, _: i32) {}

    fn sequence_next(&self, _: &mut Session, _: Oid) -> SqlResult<i64> {
        no_sequences()
    }

    fn sequence_set(&self, _: &mut Session, _: Oid, _: i64, _: bool) -> SqlResult<()> {
        no_sequences()
    }

    fn sequence_last(&self, _: &mut Session, _: Oid) -> SqlResult<(i64, bool)> {
        no_sequences()
    }

    fn at_end(&self, _: &mut Session, hook: EndHook) {
        self.0.hooks.borrow_mut().push((1, hook));
    }

    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        let level = self.depth(s);
        self.0.hooks.borrow_mut().push((level, hook));
        Ok(())
    }

    fn wait_for_schema(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn wait_for_older_snapshots(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}
