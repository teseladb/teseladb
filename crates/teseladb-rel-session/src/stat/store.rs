//! The store of the rows as the session uses it: over the one of 032, it counts what is read and written of each table and
//! each index, where the reference does it (`pgstat_count_heap_scan` and the others like it).

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::columns::ColumnScan;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::pushed::{Call, Filter, GroupScan};
use teseladb_rel_core::services::{
    Built, Direction, Placement, RowId, RowLock, RowScan, SampleSpec, ScanKey, ScanSpec, StoredRow,
    TempFile, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Row, Session, SqlResult, Store};

use super::pending::{Change, Fate, Pending};
use super::table::{database, relation};
use super::{counts, database_key, database_of, fated, lock, lock_key, of, relation_key};
use crate::channel;

/// What the scans of a table by an index, or by none, did since it was last told.
#[derive(Debug, Default)]
pub struct ScanCounts {
    scans: Cell<i64>,
    returned: Cell<i64>,
    /// The rows of the table read after its index.
    fetched: Cell<i64>,
    blocks: Cell<i64>,
    hits: Cell<i64>,
}

fn add(cell: &Cell<i64>, n: i64) {
    cell.set(cell.get() + n);
}

impl ScanCounts {
    /// Adds it to the rest.
    pub(super) fn take(&self, database: Oid, table: Oid, index: Oid, pending: &mut Pending) {
        let object = if index.is_valid() { index } else { table };
        for (cell, of, place) in [
            (&self.scans, object, relation::SCANS),
            (&self.returned, object, relation::RETURNED),
            (&self.fetched, object, relation::FOUND),
            (&self.blocks, table, relation::FETCHED),
            (&self.hits, table, relation::HIT),
        ] {
            let n = cell.take();
            if n != 0 {
                *pending.table(database, of).at(place) += n;
            }
        }
    }
}

/// The blocks read and found in memory until now.
fn blocks(s: &mut Session) -> (i64, i64) {
    let used = s.slot::<Usage>();
    let hits = used.shared.hit + used.local.hit;
    ((hits + used.shared.read + used.local.read).cast_signed(), hits.cast_signed())
}

/// Does something and says how many blocks it read and found in memory.
fn measured<T>(s: &mut Session, run: impl FnOnce(&mut Session) -> T) -> (T, (i64, i64)) {
    let before = blocks(s);
    let result = run(s);
    let after = blocks(s);
    (result, (after.0 - before.0, after.1 - before.1))
}

/// A scan that is counted.
struct Counting {
    scan: Box<dyn RowScan>,
    counts: Rc<ScanCounts>,
    by_index: bool,
    index_only: bool,
    /// Whether its next row starts a search of the index.
    is_new: bool,
}

impl RowScan for Counting {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        if self.by_index && std::mem::replace(&mut self.is_new, false) {
            add(&self.counts.scans, 1);
        }
        let (row, (read, hits)) = measured(s, |s| self.scan.next(s, direction));
        add(&self.counts.blocks, read);
        add(&self.counts.hits, hits);
        let row = row?;
        if row.is_some() {
            add(&self.counts.returned, 1);
            if self.by_index && !self.index_only {
                add(&self.counts.fetched, 1);
            }
        }
        Ok(row)
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        self.is_new = true;
        if !self.by_index {
            add(&self.counts.scans, 1);
        }
        self.scan.rescan(s, keys)
    }
}

/// The store over the real one.
pub struct SessionStore(pub Rc<dyn Store>);

/// The scan that counts what another one gives.
fn counting(
    s: &mut Session,
    rel: &Relation,
    scan: Box<dyn RowScan>,
    index: Option<Oid>,
    index_only: bool,
) -> Box<dyn RowScan> {
    // The old rows of a table that is written again are its own.
    let again = rel.row.oid(pg_class::RELREWRITE).ok().filter(|table| table.is_valid());
    let table = again.unwrap_or(rel.oid);
    let key = (database_of(s, table), table, index.unwrap_or(Oid::INVALID));
    let counts = of(s).scans.entry(key).or_default().clone();
    if index.is_none() {
        add(&counts.scans, 1);
    }
    Box::new(Counting { scan, counts, by_index: index.is_some(), index_only, is_new: true })
}

/// `LOCKTAG_RELATION`.
pub(crate) const RELATION: u64 = 0;
/// `LOCKTAG_TRANSACTION`: who waits for a row waits for the transaction that has it.
pub(crate) const TRANSACTION: u64 = 5;

/// Counts a wait for a lock that lasted more than `deadlock_timeout`: `pgstat_count_lock_waits`. `kind` is the number of
/// the kind of the lock.
pub(crate) fn waited<T>(s: &mut Session, kind: u64, run: impl FnOnce(&mut Session) -> T) -> T {
    channel::tell(s);
    let start = s.env().now();
    let result = run(s);
    let time = s.env().now() - start;
    if time >= s.guc.int("deadlock_timeout", 1000) * 1000 {
        // The object 0 of the kind has the moment of the reset.
        let counters = of(s).pending.other(lock_key(kind));
        *counters.at(lock::WAITS) += 1;
        *counters.at(lock::TIME) += time;
    }
    result
}

/// The relation the old rows of a table are read through while a command writes them again, if one does.
fn old_rows(s: &mut Session, rel: &Relation) -> SqlResult<Option<Oid>> {
    let name = format!("pg_temp_{}", rel.oid);
    let Some(row) = s.lookup(CacheId::Relnamensp, &[(&*name).into(), rel.namespace.into()])? else {
        return Ok(None);
    };
    Ok((row.oid(pg_class::RELREWRITE)? == rel.oid).then_some(row.oid(pg_class::OID)?))
}

/// Whether the rows that go to a table are those it had. The reference writes them in a table that is not told of.
fn is_written_again(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let Some((_, old)) = of(s).again.filter(|(of, _)| *of == table) else { return Ok(false) };
    let goes_on = s.lookup(CacheId::Reloid, &[old.into()])?.is_some();
    if !goes_on {
        of(s).again = None;
    }
    Ok(goes_on)
}

/// Writes a row, and counts it if it was written.
fn written(
    s: &mut Session,
    rel: &Relation,
    change: Change,
    write: impl FnOnce(&mut Session) -> SqlResult<WriteOutcome>,
) -> SqlResult<WriteOutcome> {
    if !counts(s) {
        channel::tell(s);
        return write(s);
    }
    let (outcome, (read, hits)) = measured(s, |s| waited(s, TRANSACTION, write));
    let database = database_of(s, rel.oid);
    if read > 0 {
        let counters = of(s).pending.table(database, rel.oid);
        *counters.at(relation::FETCHED) += read;
        *counters.at(relation::HIT) += hits;
    }
    let outcome = outcome?;
    if matches!(outcome, WriteOutcome::Done(_)) && !is_written_again(s, rel.oid)? {
        let depth = s.txn().depth(s).max(1);
        of(s).pending.changed(database, rel.oid, depth, change);
    }
    Ok(outcome)
}

/// Counts the rows found of some that were looked for.
fn found(s: &mut Session, rel: &Relation, rows: &[Option<StoredRow>]) {
    if counts(s) {
        let database = database_of(s, rel.oid);
        let found = rows.iter().flatten().count();
        *of(s).pending.table(database, rel.oid).at(relation::FOUND) += found as i64;
    }
}

/// Counts a scan of a whole table.
fn whole(s: &mut Session, rel: &Relation) {
    if counts(s) {
        let database = database_of(s, rel.oid);
        *of(s).pending.table(database, rel.oid).at(relation::SCANS) += 1;
    }
}

impl Store for SessionStore {
    fn scan(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        let (index, index_only) = (spec.index, spec.index_only);
        let scan = self.0.scan(s, rel, spec)?;
        Ok(if counts(s) { counting(s, rel, scan, index, index_only) } else { scan })
    }

    fn fetch(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.0.fetch(s, rel, id)
    }

    fn fetch_latest(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.0.fetch_latest(s, rel, id)
    }

    fn insert(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome> {
        written(s, rel, Change::Insert, |s| self.0.insert(s, rel, row, arbiters))
    }

    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        written(s, rel, Change::Update, |s| self.0.update(s, rel, id, row, wait))
    }

    fn delete(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        written(s, rel, Change::Delete, |s| self.0.delete(s, rel, id, wait))
    }

    fn move_away(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        written(s, rel, Change::Delete, |s| self.0.move_away(s, rel, id, wait))
    }

    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        waited(s, TRANSACTION, |s| self.0.lock(s, rel, id, lock, wait))
    }

    fn create(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.0.create(s, rel)?;
        let key = relation_key(s, rel.oid);
        fated(s, key, Fate::Made);
        Ok(())
    }

    fn drop(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        Store::drop(&*self.0, s, rel)?;
        let key = relation_key(s, rel.oid);
        fated(s, key, Fate::Dropped);
        Ok(())
    }

    fn truncate(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.0.truncate(s, rel)?;
        if let Some(old) = old_rows(s, rel)? {
            of(s).again = Some((rel.oid, old));
            return Ok(());
        }
        crate::logical::log::emptied(s, rel);
        if counts(s) {
            let (depth, database) = (s.txn().depth(s).max(1), database_of(s, rel.oid));
            of(s).pending.emptied(database, rel.oid, depth);
        }
        Ok(())
    }

    fn build_index(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        index: &Rc<Relation>,
    ) -> SqlResult<Option<Built>> {
        self.0.build_index(s, table, index)
    }

    fn index_serves(&self, s: &mut Session, index: &Rc<Relation>) -> SqlResult<bool> {
        self.0.index_serves(s, index)
    }

    fn placement(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        self.0.placement(s, rel)
    }

    fn fetch_many(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        ids: &[RowId],
        columns: Option<&[i16]>,
    ) -> SqlResult<Vec<Option<StoredRow>>> {
        let rows = self.0.fetch_many(s, rel, ids, columns)?;
        found(s, rel, &rows);
        Ok(rows)
    }

    fn fetch_keys(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        keys: &[Vec<Datum>],
        columns: Option<&[i16]>,
    ) -> SqlResult<Option<Vec<Option<StoredRow>>>> {
        let rows = self.0.fetch_keys(s, rel, keys, columns)?;
        found(s, rel, rows.as_deref().unwrap_or_default());
        Ok(rows)
    }

    fn sample(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        method: Oid,
        spec: &SampleSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        self.0.sample(s, rel, method, spec)
    }

    fn check_unique(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        index: Oid,
        id: &RowId,
    ) -> SqlResult<Option<RowId>> {
        self.0.check_unique(s, rel, index, id)
    }

    fn scan_part(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        let scan = self.0.scan_part(s, rel, spec, part)?;
        if !counts(s) {
            return Ok(scan);
        }
        Ok(scan.map(|scan| counting(s, rel, scan, spec.index, spec.index_only)))
    }

    fn divide(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        nodes: &[Option<u64>],
    ) -> SqlResult<Option<Vec<u8>>> {
        self.0.divide(s, rel, nodes)
    }

    fn divided(&self, rel: &Rc<Relation>, division: &[u8]) -> Option<Rc<dyn Store>> {
        self.0.divided(rel, division).map(|store| Rc::new(SessionStore(store)) as Rc<dyn Store>)
    }

    // Of the scans whose rows are looked at in the ranges, the rows counted are those that come back.

    fn scan_filtered(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        filter: &Filter,
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        let scan = self.0.scan_filtered(s, rel, spec, filter, part)?;
        if !counts(s) {
            return Ok(scan);
        }
        Ok(scan.map(|scan| counting(s, rel, scan, spec.index, spec.index_only)))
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
        let scan = self.0.scan_groups(s, rel, filter, by, calls, part)?;
        if scan.is_some() {
            whole(s, rel);
        }
        Ok(scan)
    }

    fn scan_columns(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        columns: &[i16],
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn ColumnScan>>> {
        let scan = self.0.scan_columns(s, rel, columns, part)?;
        if scan.is_some() {
            whole(s, rel);
        }
        Ok(scan)
    }

    fn temp_file(&self, s: &mut Session) -> SqlResult<Box<dyn TempFile>> {
        let file = self.0.temp_file(s)?;
        if counts(s) {
            let key = database_key(s.database);
            *of(s).pending.other(key).at(database::TEMP_FILES) += 1;
        }
        Ok(file)
    }
}
