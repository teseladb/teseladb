//! A session of before: the catalogs and the tables as they were at a mark, to read what was written then with what its tables
//! were. The reference does it with a historic snapshot of its catalogs (replication/logical/snapbuild.c).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::pushdown::Program;
use teseladb_rel_catalog::lease::Versions;
use teseladb_rel_core::services::{Isolation, RowLock, WaitPolicy};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_store::kv::{
    Kept, Kv, KvChanges, KvCursor, KvHandle, KvPages, KvPart, KvPieces, KvSource, KvValue, KvWrite,
    LockOutcome, Place, ReadAt, ScanOpts, See, Span, SpanStats, WriteBatch,
};

/// The versions of the schema at the mark of a session: that of its database and that of what all of them share.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Schema {
    pub(super) own: u64,
    pub(super) shared: u64,
}

/// Gives each session of before the version it reads at: nobody can change it, so there is no lease.
pub(crate) struct Fixed;

fn only_read() -> SqlError {
    SqlError::internal("what is of before cannot be changed")
}

impl Versions for Fixed {
    fn acquire(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        Ok(self.held(s, database))
    }

    fn held(&self, s: &mut Session, database: Oid) -> u64 {
        let of = *s.slot::<Schema>();
        if database.is_valid() { of.own } else { of.shared }
    }

    fn change(&self, _: &mut Session, _: Oid) -> SqlResult<()> {
        Err(only_read())
    }

    fn wait_for_committed(&self, _: &mut Session, _: Oid) -> SqlResult<()> {
        Ok(())
    }

    fn next_oid(&self, _: &mut Session) -> SqlResult<Oid> {
        Err(only_read())
    }
}

/// The ranges as they were: what asks for the last state gets the one of the mark.
struct PastKv(KvHandle);

fn then(at: ReadAt) -> ReadAt {
    ReadAt { txn: 0, order: 0, see: See::Snapshot, ..at }
}

impl Kv for PastKv {
    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>> {
        self.0.borrow_mut().changes(span, since, then(at))
    }

    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        self.0.borrow_mut().get(key, then(at))
    }

    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>> {
        self.0.borrow_mut().get_many(keys, then(at))
    }

    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>> {
        self.0.borrow_mut().scan(span, then(at), opts)
    }

    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>> {
        self.0.borrow_mut().scan_columns(span, then(at))
    }

    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>> {
        self.0.borrow_mut().work(span, then(at), program)
    }

    fn write(&mut self, _: WriteBatch) -> SqlResult<KvWrite> {
        Err(only_read())
    }

    fn lock(
        &mut self,
        _: &[Vec<u8>],
        _: ReadAt,
        _: RowLock,
        _: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>> {
        Err(only_read())
    }

    fn wait_for(&mut self, _: ReadAt, _: u64, _: WaitPolicy) -> SqlResult<bool> {
        Ok(true)
    }

    fn counted(&mut self, _: &[u8]) -> SqlResult<u64> {
        Err(only_read())
    }

    fn reserve(&mut self, _: &[u8], _: u64) -> SqlResult<u64> {
        Err(only_read())
    }

    fn clear(&mut self, _: Span) -> SqlResult<()> {
        Err(only_read())
    }

    fn place(&mut self, _: ReadAt) -> SqlResult<Place> {
        Err(only_read())
    }

    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        self.0.borrow_mut().stats(span)
    }

    fn parts(&mut self, span: &Span) -> SqlResult<Vec<KvPart>> {
        self.0.borrow_mut().parts(span)
    }

    fn part_cuts(&mut self, part: &KvPart, places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        self.0.borrow_mut().part_cuts(part, places)
    }
}

/// The ranges at a mark, over those of a transaction.
pub(crate) struct At {
    pub(crate) ranges: Rc<dyn KvSource>,
    pub(crate) mark: Hlc,
}

impl KvSource for At {
    fn kv(&self, s: &mut Session) -> SqlResult<KvHandle> {
        Ok(Rc::new(RefCell::new(PastKv(self.ranges.kv(s)?))))
    }

    fn at(&self, _: &mut Session) -> SqlResult<ReadAt> {
        Ok(ReadAt { mark: self.mark, ..ReadAt::default() })
    }
}

/// Makes a session of before, with its transaction not begun, and gives what it reads by.
pub(crate) type Make = Rc<dyn Fn(Hlc) -> (Session, Rc<dyn KvSource>)>;

/// How the session makes others of before.
#[derive(Default)]
struct Maker(Option<Make>);

/// Says how.
pub(crate) fn attach(s: &mut Session, make: Make) {
    s.slot::<Maker>().0 = Some(make);
}

/// A session of before, open to read.
pub(super) struct Past {
    /// The session.
    pub(super) s: Session,
    /// The mark it reads at.
    pub(super) mark: Hlc,
    /// The ranges, to read them at any mark.
    pub(super) kv: KvHandle,
}

impl Past {
    /// The database of a session at a mark, for its role and with its settings.
    pub(super) fn open(s: &mut Session, mark: Hlc, schema: Schema) -> SqlResult<Past> {
        let make = s.slot::<Maker>().0.clone();
        let make = make.ok_or_else(|| SqlError::internal("the session cannot read the past"))?;
        let (mut past, source) = make(mark);
        past.guc = s.guc.clone();
        (past.user, past.session_user, past.database) = (s.user, s.session_user, s.database);
        *past.slot::<Schema>() = schema;
        let txn = past.txn();
        txn.begin(&mut past, Isolation::ReadCommitted, true, false)?;
        let kv = source.kv(&mut past)?;
        Ok(Past { s: past, mark, kv })
    }

    /// The schema it reads with.
    pub(super) fn schema(&mut self) -> Schema {
        *self.s.slot::<Schema>()
    }
}

impl Drop for Past {
    fn drop(&mut self) {
        let txn = self.s.txn();
        // It wrote nothing: there is nothing to undo in any range.
        let _ = txn.rollback(&mut self.s);
    }
}
