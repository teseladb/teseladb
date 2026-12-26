//! The store of a session: each call opens the table and hands the work to its part.

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::columns::ColumnScan;
use teseladb_rel_core::pushed::{Call, Filter, GroupScan};
use teseladb_rel_core::services::{
    Built, Change, Placement, RowId, RowLock, RowScan, SampleSpec, ScanSpec, StoredRow, TempFile,
    WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, Store};

use crate::build;
use crate::heap::{Changed, KeptRows, Reader, Writer, decode, split_id};
use crate::index::unique;
use crate::kv::{KvSource, See, SpanStats, account};
use crate::made;
use crate::online::at_a_snapshot;
use crate::scan::division::{self, Division};
use crate::scan::{self, sample::SampleScan};
use crate::sequence;
use crate::size;
use crate::table::{Index, Table, is_system, serves, storage_of};
use crate::temp::{self, MemoryDisk, Sources, TempDisk};

/// The rows of the tables on the ranges a source gives.
#[derive(Clone)]
pub struct RelStore {
    pub(crate) source: Rc<dyn KvSource>,
    disk: Rc<dyn TempDisk>,
    /// How a table is given out among the sessions that read it together.
    division: Option<Rc<Division>>,
    /// What the sessions of the core have changed.
    changed: Rc<Changed>,
}

/// The store of a session, for the functions and the commands that ask for more than [`Store`] has.
#[derive(Default)]
struct Installed(Option<RelStore>);

impl RelStore {
    /// A store over the ranges of a source, whose sessions keep in memory what is only theirs.
    pub fn new(source: Rc<dyn KvSource>) -> RelStore {
        RelStore::with_disk(source, Rc::new(MemoryDisk::default()))
    }

    /// The same, where what is only of a session goes to a disk when it does not fit in its memory.
    pub fn with_disk(ranges: Rc<dyn KvSource>, disk: Rc<dyn TempDisk>) -> RelStore {
        let source = Rc::new(Sources { ranges, disk: disk.clone() });
        RelStore { source, disk, division: None, changed: Rc::default() }
    }

    /// Where its keys are.
    pub fn source(&self) -> Rc<dyn KvSource> {
        self.source.clone()
    }

    /// Leaves the store in a session, whose [`Store`] it is, for [`RelStore::of`].
    pub fn install(&self, s: &mut Session) {
        s.slot::<Installed>().0 = Some(self.clone());
    }

    /// The store of a session.
    pub fn of(s: &mut Session) -> SqlResult<RelStore> {
        let installed = s.slot::<Installed>().0.clone();
        installed.ok_or_else(|| SqlError::internal("the session has no store of ranges"))
    }

    /// A table to read some columns of at the active snapshot.
    pub(crate) fn reader(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        columns: Option<&[i16]>,
    ) -> SqlResult<Reader> {
        let kv = self.source.kv(s)?;
        let at = self.source.at(s)?;
        let table = Table::open(s, rel, &kv, at)?;
        let columns = columns.map(|wanted| {
            (1i16..).take(table.rel.desc.len()).map(|n| wanted.contains(&n)).collect()
        });
        Ok(Reader { table, kv, at, columns, division: self.division.clone() })
    }

    /// The same, for who reads what the active snapshot sees, with the rows where they are for it.
    fn seen(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        columns: Option<&[i16]>,
    ) -> SqlResult<Reader> {
        let reader = self.reader(s, rel, columns)?;
        Ok(match serves::older(s, &reader)? {
            Some(table) => Reader { table, ..reader },
            None => reader,
        })
    }

    /// The same, for who goes to a row by the place where the snapshot saw it. It fails if it is no longer the one it has.
    fn placed(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Reader> {
        let reader = self.reader(s, rel, None)?;
        if serves::older(s, &reader)?.is_some() { Err(serves::moved()) } else { Ok(reader) }
    }

    /// Fails if what an index has to work out cannot be, also one where nobody writes yet: `ExecOpenIndices` of the reference
    /// makes all of them ready.
    fn check_indexes(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        if is_system(rel) || rel.indexes.is_empty() {
            return Ok(());
        }
        let table = self.reader(s, rel, None)?.table;
        let waits = |index: &&Rc<Index>| !index.writes && index.computes();
        table.indexes.iter().filter(waits).try_for_each(|index| index.ready(s).map(|_| ()))
    }

    /// Who changes rows by their place.
    fn changer(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Writer> {
        let writer = self.writer(s, rel)?;
        self.placed(s, rel)?;
        Ok(writer)
    }

    /// Does something and adds what it read and wrote to what the session has, also when it fails.
    pub(crate) fn counted<T>(
        &self,
        s: &mut Session,
        run: impl FnOnce(&mut Session) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let done = run(s);
        // Without ranges nothing was read, and the error is that of the work.
        if let Ok(kv) = self.source.kv(s) {
            account(s, &kv);
        }
        done
    }

    fn writer(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Writer> {
        let txn = s.txn();
        // The first number of a transaction gives it its place in the ranges, so it goes before the moment.
        let xid = txn.xid(s)?;
        let changed = self.changed.clone();
        Ok(Writer { reader: self.reader(s, rel, None)?, xid, changed })
    }
}

/// Says that a statement writes in a catalog, as `CacheInvalidateHeapTuple` does in the reference.
fn note_catalog(s: &mut Session, rel: &Relation) -> SqlResult<()> {
    if is_system(rel) { s.catalog().touched(s, rel.oid) } else { Ok(()) }
}

impl Store for RelStore {
    fn temp_file(&self, s: &mut Session) -> SqlResult<Box<dyn TempFile>> {
        Ok(temp::open(s, self.disk.clone()))
    }

    fn scan(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        if sequence::is_sequence(rel) {
            return Ok(sequence::open(rel.oid, spec.direction));
        }
        self.counted(s, |s| {
            let reader = self.seen(s, rel, spec.columns.as_deref())?;
            scan::open(s, reader, spec)
        })
    }

    fn scan_part(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        if sequence::is_sequence(rel) {
            return Ok(None);
        }
        self.counted(s, |s| {
            let reader = self.seen(s, rel, spec.columns.as_deref())?;
            scan::open_part(s, reader, spec.clone(), part)
        })
    }

    fn scan_columns(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        columns: &[i16],
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn ColumnScan>>> {
        if sequence::is_sequence(rel) {
            return Ok(None);
        }
        self.counted(s, |s| {
            let reader = self.seen(s, rel, Some(columns))?;
            scan::columns::open(reader, columns, part)
        })
    }

    fn scan_filtered(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        filter: &Filter,
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        self.counted(s, |s| {
            let reader = self.seen(s, rel, spec.columns.as_deref())?;
            scan::pushed::filtered(s, reader, spec, filter, part)
        })
    }

    fn scan_groups(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        filter: Option<&Filter>,
        by: &[i16],
        calls: &[Call],
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn GroupScan>>> {
        self.counted(s, |s| {
            let reader = self.seen(s, rel, None)?;
            scan::pushed::groups(s, reader, filter, (by, calls), part)
        })
    }

    fn divide(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        nodes: &[Option<u64>],
    ) -> SqlResult<Option<Vec<u8>>> {
        if sequence::is_sequence(rel) {
            return Ok(None);
        }
        self.counted(s, |s| {
            let reader = self.seen(s, rel, None)?;
            Ok(division::divide(&reader, nodes)?.map(|d| d.encode()))
        })
    }

    fn divided(&self, _: &Rc<Relation>, division: &[u8]) -> Option<Rc<dyn Store>> {
        let division = Some(Rc::new(Division::decode(division)?));
        Some(Rc::new(RelStore { division, ..self.clone() }))
    }

    fn fetch(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        if sequence::is_sequence(rel) {
            return sequence::row(s, rel.oid).map(Some);
        }
        self.counted(s, |s| {
            let reader = self.seen(s, rel, None)?;
            let (version, suffix) = split_id(id)?;
            let kept = KeptRows::of(s, rel.oid);
            let key = reader.table.row_key(suffix);
            match kept.and_then(|kept| kept.read_at(&key, version, reader.at)) {
                Some(value) => decode(s, &reader, suffix, &value),
                None => reader.row(s, suffix),
            }
        })
    }

    fn keep_rows(&self, s: &mut Session, rel: &Rc<Relation>) -> Option<Rc<dyn Any>> {
        Some(KeptRows::start(s, rel.oid))
    }

    fn fetch_latest(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.counted(s, |s| {
            let reader = self.placed(s, rel)?;
            reader.seeing(See::Latest).row(s, split_id(id)?.1)
        })
    }

    fn insert(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome> {
        note_catalog(s, rel)?;
        self.check_indexes(s, rel)?;
        self.counted(s, |s| self.writer(s, rel)?.insert(s, row, arbiters.unwrap_or_default()))
    }

    fn insert_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        note_catalog(s, rel)?;
        self.check_indexes(s, rel)?;
        self.counted(s, |s| self.writer(s, rel)?.insert_all(s, rows))
    }

    fn holders(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
        indexes: &[Oid],
    ) -> SqlResult<Option<Vec<Option<RowId>>>> {
        self.counted(s, |s| self.placed(s, rel)?.holders(s, rows, indexes))
    }

    fn stays(&self, s: &mut Session, rel: &Rc<Relation>, id: &RowId) -> SqlResult<bool> {
        self.counted(s, |s| {
            let (version, suffix) = split_id(id)?;
            let now = self.placed(s, rel)?.seeing(See::Dirty).value(suffix)?;
            Ok(now.is_some_and(|now| now.version == version && now.pending.is_none()))
        })
    }

    fn change_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        changes: &[Change],
    ) -> SqlResult<Option<Vec<RowId>>> {
        note_catalog(s, rel)?;
        if changes.iter().any(|change| matches!(change, Change::Insert(_))) {
            self.check_indexes(s, rel)?;
        }
        self.counted(s, |s| self.changer(s, rel)?.change_all(s, changes))
    }

    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        note_catalog(s, rel)?;
        self.check_indexes(s, rel)?;
        self.counted(s, |s| self.changer(s, rel)?.update(s, id, row, wait))
    }

    fn update_in_place(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
    ) -> SqlResult<WriteOutcome> {
        note_catalog(s, rel)?;
        self.counted(s, |s| self.changer(s, rel)?.update_in_place(s, id, row))
    }

    fn delete(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        note_catalog(s, rel)?;
        self.counted(s, |s| self.changer(s, rel)?.delete(s, id, wait))
    }

    fn move_away(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.counted(s, |s| self.changer(s, rel)?.move_away(s, id, wait))
    }

    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.lock_row(s, rel, id, lock, wait).map(|(outcome, _)| outcome)
    }

    fn lock_row(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<(WriteOutcome, Option<StoredRow>)> {
        self.counted(s, |s| self.changer(s, rel)?.lock(s, id, lock, wait))
    }

    fn create(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        // A table without rows has no key: its first one makes it.
        made::note(s, storage_of(rel)?)
    }

    fn drop(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        // A command that commits half way no longer has the snapshot of its statement.
        self.counted(s, |s| at_a_snapshot(s, |s| build::remove(&self.source, s, rel)))
    }

    fn is_new(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<bool> {
        made::is_new_table(s, rel)
    }

    fn truncate(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.counted(s, |s| build::empty(&self.source, s, rel))
    }

    fn build_index(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        index: &Rc<Relation>,
    ) -> SqlResult<Option<Built>> {
        self.counted(s, |s| {
            let writer = self.writer(s, table)?;
            build::index(&self.source, s, &writer, index)
        })
    }

    fn index_serves(&self, s: &mut Session, index: &Rc<Relation>) -> SqlResult<bool> {
        self.counted(s, |s| serves::serves(self, s, index))
    }

    fn placement(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        let stats = size::stats(&self.source, s, rel)?;
        let SpanStats { leaders, here, keys, bytes } = stats;
        Ok(Placement { leaders, here, rows: keys as f64, bytes })
    }

    fn about(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        let stats = size::about(&self.source, s, rel)?;
        let SpanStats { leaders, here, keys, bytes } = stats;
        Ok(Placement { leaders, here, rows: keys as f64, bytes })
    }

    fn leaders(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Vec<u64>> {
        size::leaders(&self.source, s, rel)
    }

    fn fetch_many(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        ids: &[RowId],
        columns: Option<&[i16]>,
    ) -> SqlResult<Vec<Option<StoredRow>>> {
        self.counted(s, |s| self.seen(s, rel, columns)?.placed(s, ids))
    }

    fn fetch_keys(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        keys: &[Vec<Datum>],
        columns: Option<&[i16]>,
    ) -> SqlResult<Option<Vec<Option<StoredRow>>>> {
        self.counted(s, |s| {
            let reader = self.seen(s, rel, columns)?;
            let layout = &reader.table.layout;
            // The place in the primary key of each column of the key of the rows, when they are the same ones.
            let place = |attnum: i16| rel.primary_key.iter().position(|c| *c == attnum);
            let places: Option<Vec<_>> = layout.key.iter().map(|k| place(k.attnum)).collect();
            let is_key =
                layout.exact && !layout.stale() && layout.key.len() == rel.primary_key.len();
            let Some(places) = places.filter(|p| is_key && !p.is_empty()) else { return Ok(None) };
            let mut suffixes = Vec::with_capacity(keys.len());
            for key in keys {
                let mut suffix = Vec::with_capacity(16);
                for (part, at) in layout.key.iter().zip(&places) {
                    let value = key.get(*at).ok_or_else(|| {
                        SqlError::internal(format!(
                            "a key of {} has {} values",
                            rel.name,
                            key.len()
                        ))
                    })?;
                    part.column.encode(s, Some(value), &mut suffix)?;
                }
                suffixes.push(suffix);
            }
            reader.rows(s, &suffixes).map(Some)
        })
    }

    fn sample(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        method: Oid,
        spec: &SampleSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        self.counted(s, |s| {
            let reader = self.seen(s, rel, spec.columns.as_deref())?;
            Ok(Box::new(SampleScan::new(s, reader, method, spec)?) as Box<dyn RowScan>)
        })
    }

    fn check_unique(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        index: Oid,
        id: &RowId,
    ) -> SqlResult<Option<RowId>> {
        self.counted(s, |s| {
            let reader = self.placed(s, rel)?;
            unique::check_later(s, &reader, index, id)
        })
    }
}
