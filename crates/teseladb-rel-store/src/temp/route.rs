//! Which keys go to the tables of the session, and what it does when its transactions end.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_range::pushdown::Program;
use teseladb_rel_core::services::{RowLock, WaitPolicy};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Session, SqlResult};

use super::disk::{BLOCK, TempDisk};
use super::local::{Cursor, Local};
use crate::index::derived::Derived;
use crate::kv::{
    Kept, Kv, KvChange, KvChanges, KvCursor, KvHandle, KvPages, KvPart, KvPieces, KvSample,
    KvSource, KvValue, KvWrite, LockOutcome, LockedAs, Place, ReadAt, ScanOpts, See, Span,
    SpanStats, Version, WriteBatch, choose,
};

/// The temporary tables of the session.
#[derive(Default)]
struct Own(Rc<RefCell<Local>>);

fn local(s: &mut Session) -> Rc<RefCell<Local>> {
    s.slot::<Own>().0.clone()
}

/// Notes that a table is one of the session.
pub(crate) fn own(s: &mut Session, space: TableSpace) -> SqlResult<()> {
    let own = local(s);
    own.borrow_mut().add(space);
    attach(s, &own)
}

/// Frees some keys when the transaction commits, if they are of a table of the session. `false` when they are not.
pub(crate) fn discard(s: &mut Session, span: &Span) -> SqlResult<bool> {
    let own = local(s);
    if !own.borrow().has(&span.start) {
        return Ok(false);
    }
    if s.txn().depth(s) == 0 {
        own.borrow_mut().clear(span)?;
        return Ok(true);
    }
    attach(s, &own)?;
    own.borrow_mut().free(span.clone());
    Ok(true)
}

/// Waits for the end of the transaction in course and of those that hold it, once.
fn attach(s: &mut Session, own: &Rc<RefCell<Local>>) -> SqlResult<()> {
    let txn = s.txn();
    let depth = txn.depth(s);
    if depth == 0 {
        return Ok(());
    }
    if !std::mem::replace(&mut own.borrow_mut().waits, true) {
        let hook = |s: &mut Session, committed: bool| local(s).borrow_mut().end(committed);
        txn.after_end(s, Box::new(hook));
    }
    if depth > 1 && own.borrow_mut().enter(depth) {
        wait(s, depth)?;
    }
    Ok(())
}

fn wait(s: &mut Session, depth: usize) -> SqlResult<()> {
    let hook = move |s: &mut Session, joined: bool| {
        let outer = local(s).borrow_mut().leave(depth, joined)?;
        outer.map_or(Ok(()), |outer| wait(s, outer))
    };
    s.txn().at_sub_end(s, Box::new(hook))
}

/// The ranges of a session with its own tables apart.
pub(crate) struct Sources {
    pub ranges: Rc<dyn KvSource>,
    pub disk: Rc<dyn TempDisk>,
}

impl KvSource for Sources {
    fn kv(&self, s: &mut Session) -> SqlResult<KvHandle> {
        let ranges = self.ranges.kv(s)?;
        let own = local(s);
        if own.borrow().is_used() {
            let blocks = s.guc.int("temp_buffers", 1024).unsigned_abs();
            let budget = usize::try_from(blocks).map_or(usize::MAX, |n| n.saturating_mul(BLOCK));
            let mut open = own.borrow_mut();
            open.pages.set_disk(&self.disk);
            open.pages.budget = budget;
            drop(open);
            attach(s, &own)?;
        }
        Ok(Rc::new(RefCell::new(Routed { ranges, local: own })))
    }

    fn at(&self, s: &mut Session) -> SqlResult<ReadAt> {
        self.ranges.at(s)
    }
}

/// The ranges, or the memory of the session for its tables. What is asked for at once is all of one table.
struct Routed {
    ranges: KvHandle,
    local: Rc<RefCell<Local>>,
}

impl Routed {
    fn is_own(&self, key: &[u8]) -> bool {
        self.local.borrow().has(key)
    }
}

/// The keys of a table of the session: there is no history of them, so all of them are given every time as its own.
struct All(Box<dyn KvCursor>, bool);

impl KvChanges for All {
    fn next(&mut self) -> SqlResult<Option<KvChange>> {
        let next = self.0.next()?;
        self.1 = next.is_none();
        Ok(next.map(|(key, value)| KvChange { key, value: Some(value), own: true }))
    }

    fn upto(&self) -> Option<Kept> {
        self.1.then(Kept::default)
    }
}

impl Kv for Routed {
    fn derived(&mut self) -> Option<Rc<Derived>> {
        self.ranges.borrow_mut().derived()
    }

    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>> {
        if self.is_own(&span.start) {
            let all = self.scan(span, at.seeing(See::Snapshot), ScanOpts::default())?;
            return Ok(Some(Box::new(All(all, false))));
        }
        self.ranges.borrow_mut().changes(span, since, at)
    }

    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        if self.is_own(key) {
            return self.local.borrow_mut().get(key, at);
        }
        self.ranges.borrow_mut().get(key, at)
    }

    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>> {
        if keys.first().is_some_and(|k| self.is_own(k)) {
            let mut local = self.local.borrow_mut();
            return keys.iter().map(|k| local.get(k, at)).collect();
        }
        self.ranges.borrow_mut().get_many(keys, at)
    }

    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>> {
        if self.is_own(&span.start) {
            let (local, direction) = (self.local.clone(), opts.direction);
            return Ok(Box::new(Cursor { local, at, span, direction }));
        }
        self.ranges.borrow_mut().scan(span, at, opts)
    }

    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>> {
        if self.is_own(&span.start) {
            return Ok(None);
        }
        self.ranges.borrow_mut().scan_columns(span, at)
    }

    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>> {
        if self.is_own(&span.start) {
            return Ok(None);
        }
        self.ranges.borrow_mut().work(span, at, program)
    }

    fn write(&mut self, batch: WriteBatch) -> SqlResult<KvWrite> {
        if batch.ops.first().is_some_and(|op| self.is_own(&op.key)) {
            let at = batch.at;
            return self.local.borrow_mut().write(batch, || self.ranges.borrow_mut().place(at));
        }
        self.ranges.borrow_mut().write(batch)
    }

    fn lock(
        &mut self,
        keys: &[Vec<u8>],
        at: ReadAt,
        mode: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>> {
        if keys.first().is_some_and(|k| self.is_own(k)) {
            return Ok(vec![LockOutcome::Locked; keys.len()]);
        }
        self.ranges.borrow_mut().lock(keys, at, mode, wait)
    }

    fn lock_as(
        &mut self,
        key: &[u8],
        at: ReadAt,
        how: (RowLock, WaitPolicy),
        version: Version,
    ) -> SqlResult<LockedAs> {
        if self.is_own(key) {
            let value = self.get(key, at.seeing(See::Latest))?;
            let is_same = value.as_ref().is_some_and(|v| v.version == version);
            return Ok(if is_same { LockedAs::Same } else { LockedAs::Other(value) });
        }
        self.ranges.borrow_mut().lock_as(key, at, how, version)
    }

    fn unlock(&mut self, key: &[u8], at: ReadAt) -> SqlResult<()> {
        if self.is_own(key) {
            return Ok(());
        }
        self.ranges.borrow_mut().unlock(key, at)
    }

    fn wait_for(&mut self, at: ReadAt, txn: u64, wait: WaitPolicy) -> SqlResult<bool> {
        self.ranges.borrow_mut().wait_for(at, txn, wait)
    }

    fn counted(&mut self, key: &[u8]) -> SqlResult<u64> {
        if self.is_own(key) {
            return Ok(self.local.borrow().counted(key));
        }
        self.ranges.borrow_mut().counted(key)
    }

    fn counted_at_most(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<u64>> {
        if keys.first().is_some_and(|k| self.is_own(k)) {
            let local = self.local.borrow();
            return Ok(keys.iter().map(|k| local.counted(k)).collect());
        }
        self.ranges.borrow_mut().counted_at_most(keys, at)
    }

    fn reserve(&mut self, key: &[u8], count: u64) -> SqlResult<u64> {
        if self.is_own(key) {
            return Ok(self.local.borrow_mut().reserve(key, count));
        }
        self.ranges.borrow_mut().reserve(key, count)
    }

    fn clear(&mut self, span: Span) -> SqlResult<()> {
        if self.is_own(&span.start) {
            return self.local.borrow_mut().clear(&span);
        }
        self.ranges.borrow_mut().clear(span)
    }

    fn join_ranges(&mut self, span: &Span) -> SqlResult<usize> {
        if self.is_own(&span.start) {
            return Ok(0);
        }
        self.ranges.borrow_mut().join_ranges(span)
    }

    fn sample(&mut self, span: Span, at: ReadAt, how: (usize, u64)) -> SqlResult<KvSample> {
        if self.is_own(&span.start) {
            return choose(&mut *self.scan(span, at, ScanOpts::default())?, how);
        }
        self.ranges.borrow_mut().sample(span, at, how)
    }

    fn place(&mut self, at: ReadAt) -> SqlResult<Place> {
        self.ranges.borrow_mut().place(at)
    }

    fn used(&mut self) -> Usage {
        self.ranges.borrow_mut().used().plus(self.local.borrow_mut().used())
    }

    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        if self.is_own(&span.start) {
            return self.local.borrow_mut().stats(span);
        }
        self.ranges.borrow_mut().stats(span)
    }

    fn about(&mut self, span: &Span) -> SqlResult<SpanStats> {
        if self.is_own(&span.start) {
            return self.local.borrow_mut().stats(span);
        }
        self.ranges.borrow_mut().about(span)
    }

    fn leaders(&mut self, span: &Span) -> SqlResult<Vec<u64>> {
        if self.is_own(&span.start) {
            return Ok(self.local.borrow_mut().stats(span)?.leaders);
        }
        self.ranges.borrow_mut().leaders(span)
    }

    fn parts(&mut self, span: &Span) -> SqlResult<Vec<KvPart>> {
        if self.is_own(&span.start) {
            return Ok(Vec::new());
        }
        self.ranges.borrow_mut().parts(span)
    }

    fn part_cuts(&mut self, part: &KvPart, places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        self.ranges.borrow_mut().part_cuts(part, places)
    }
}
