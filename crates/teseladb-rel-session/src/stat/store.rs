//! The store of the rows as the session uses it: over the one of 032, it counts what is read and written of each table and
//! each index, where the reference does it (`pgstat_count_heap_scan` and the others like it). No row is added to a database
//! that is over its limit.

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::columns::{ColumnScan, RecordBatch};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::pushed::{Call, Filter, GroupScan};
use teseladb_rel_core::services::{
    Built, Change, Direction, Placement, RowId, RowLock, RowScan, SampleSpec, ScanKey, ScanSpec,
    StoredRow, TempFile, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Row, Session, SqlResult, Store};

use super::pending::{Change as Kind, Fate, Pending};
use super::table::{database, relation};
use super::{counts, database_key, database_of, fated, lock, lock_key, of, relation_key};
use crate::channel;
use crate::limits::{has_room_in, holds_rows};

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

    fn given_again(&mut self, starts: i64, rows: i64) {
        add(&self.counts.scans, starts);
        add(&self.counts.returned, rows);
    }
}

/// A scan by columns that is counted.
struct CountingColumns {
    scan: Box<dyn ColumnScan>,
    counts: Rc<ScanCounts>,
}

impl ColumnScan for CountingColumns {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<RecordBatch>> {
        let (batch, (read, hits)) = measured(s, |s| self.scan.next(s));
        add(&self.counts.blocks, read);
        add(&self.counts.hits, hits);
        let batch = batch?;
        add(&self.counts.returned, batch.as_ref().map_or(0, |b| b.num_rows() as i64));
        Ok(batch)
    }

    fn given_again(&mut self, starts: i64, rows: i64) {
        add(&self.counts.scans, starts);
        add(&self.counts.returned, rows);
    }
}

/// The store over the real one.
pub struct SessionStore(pub Rc<dyn Store>);

/// Where the scans of a table by an index, or by none, are counted.
fn counts_of(s: &mut Session, rel: &Relation, index: Option<Oid>) -> Rc<ScanCounts> {
    // The old rows of a table that is written again are its own.
    let again = rel.row.oid(pg_class::RELREWRITE).ok().filter(|table| table.is_valid());
    let table = again.unwrap_or(rel.oid);
    let key = (database_of(s, table), table, index.unwrap_or(Oid::INVALID));
    of(s).scans.entry(key).or_default().clone()
}

/// The scan that counts what another one gives.
fn counting(
    s: &mut Session,
    rel: &Relation,
    scan: Box<dyn RowScan>,
    index: Option<Oid>,
    index_only: bool,
) -> Box<dyn RowScan> {
    let counts = counts_of(s, rel, index);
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

/// Locks a row that was there, which others may wait for from now on.
fn locking<T>(s: &mut Session, run: impl FnOnce(&mut Session) -> SqlResult<T>) -> SqlResult<T> {
    let done = run(s);
    holds_rows(s, true);
    done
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
    kind: Kind,
    write: impl FnOnce(&mut Session) -> SqlResult<WriteOutcome>,
) -> SqlResult<WriteOutcome> {
    let done = |outcome: &WriteOutcome| usize::from(matches!(outcome, WriteOutcome::Done(_)));
    written_together(s, rel, |outcome| [(kind, done(outcome))], write)
}

/// Writes rows, and counts those that were written, which `done` says.
fn written_together<T, const N: usize>(
    s: &mut Session,
    rel: &Relation,
    done: impl FnOnce(&T) -> [(Kind, usize); N],
    write: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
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
    let counts = done(&outcome);
    if counts.iter().any(|(_, count)| *count > 0) && !is_written_again(s, rel.oid)? {
        let depth = s.txn().depth(s).max(1);
        for (kind, count) in counts.into_iter().filter(|(_, count)| *count > 0) {
            of(s).pending.changed((database, rel.oid), depth, kind, count);
        }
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
        // The row that a scan of the whole table finds by its key is a row of that scan (DP-069).
        let index = spec.index.filter(|_| !spec.counts_as_table);
        let index_only = spec.index_only;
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
        has_room_in(s, rel)?;
        written(s, rel, Kind::Insert, |s| self.0.insert(s, rel, row, arbiters))
    }

    fn insert_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        has_room_in(s, rel)?;
        // When one could not be added the statement ends, and what it wrote with it.
        let done = |ids: &Result<Vec<RowId>, _>| [(Kind::Insert, ids.as_ref().map_or(0, Vec::len))];
        written_together(s, rel, done, |s| self.0.insert_all(s, rel, rows))
    }

    fn holders(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
        indexes: &[Oid],
    ) -> SqlResult<Option<Vec<Option<RowId>>>> {
        self.0.holders(s, rel, rows, indexes)
    }

    fn stays(&self, s: &mut Session, rel: &Rc<Relation>, id: &RowId) -> SqlResult<bool> {
        self.0.stays(s, rel, id)
    }

    fn change_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        changes: &[Change],
    ) -> SqlResult<Option<Vec<RowId>>> {
        let kind = |change: &Change| match change {
            Change::Insert(_) => Kind::Insert,
            Change::Update(..) => Kind::Update,
            Change::Delete(_) => Kind::Delete,
        };
        let done = |ids: &Option<Vec<RowId>>| {
            [Kind::Insert, Kind::Update, Kind::Delete].map(|wanted| {
                let of_it = changes.iter().filter(|change| kind(change) == wanted);
                (wanted, if ids.is_some() { of_it.count() } else { 0 })
            })
        };
        if changes.iter().any(|change| kind(change) != Kind::Delete) {
            has_room_in(s, rel)?;
        }
        let run = |s: &mut Session| {
            written_together(s, rel, done, |s| self.0.change_all(s, rel, changes))
        };
        // Nobody waits for a row that is new.
        match changes.iter().any(|change| kind(change) != Kind::Insert) {
            true => locking(s, run),
            false => run(s),
        }
    }

    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        has_room_in(s, rel)?;
        locking(s, |s| written(s, rel, Kind::Update, |s| self.0.update(s, rel, id, row, wait)))
    }

    fn update_in_place(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
    ) -> SqlResult<WriteOutcome> {
        self.0.update_in_place(s, rel, id, row)
    }

    fn delete(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        locking(s, |s| written(s, rel, Kind::Delete, |s| self.0.delete(s, rel, id, wait)))
    }

    fn move_away(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        locking(s, |s| written(s, rel, Kind::Delete, |s| self.0.move_away(s, rel, id, wait)))
    }

    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        locking(s, |s| waited(s, TRANSACTION, |s| self.0.lock(s, rel, id, lock, wait)))
    }

    fn lock_row(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<(WriteOutcome, Option<StoredRow>)> {
        locking(s, |s| waited(s, TRANSACTION, |s| self.0.lock_row(s, rel, id, lock, wait)))
    }

    fn keep_rows(&self, s: &mut Session, rel: &Rc<Relation>) -> Option<Rc<dyn Any>> {
        self.0.keep_rows(s, rel)
    }

    fn create(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.0.create(s, rel)?;
        let key = relation_key(s, rel.oid);
        fated(s, key, Fate::Made);
        if counts(s) && rel.kind == b'S' {
            // Its only row is there from the start.
            let counters = of(s).pending.table(key.database, rel.oid);
            *counters.at(relation::FETCHED) += 1;
            *counters.at(relation::HIT) += 1;
        }
        Ok(())
    }

    fn drop(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        Store::drop(&*self.0, s, rel)?;
        let key = relation_key(s, rel.oid);
        fated(s, key, Fate::Dropped);
        Ok(())
    }

    fn is_new(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<bool> {
        self.0.is_new(s, rel)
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

    fn about(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        self.0.about(s, rel)
    }

    fn leaders(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Vec<u64>> {
        self.0.leaders(s, rel)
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
        Ok(match scan {
            Some(scan) if counts(s) => {
                let counts = counts_of(s, rel, None);
                add(&counts.scans, 1);
                Some(Box::new(CountingColumns { scan, counts }))
            }
            scan => scan,
        })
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
