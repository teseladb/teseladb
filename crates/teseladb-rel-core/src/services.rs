//! The services of a session (027, contracts/session-services.md). Each one is shared and takes the session, so that a
//! service can use another; what it keeps for a session is in a slot of it. A method that waits does so inside.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use crate::catalog_data::ids::CacheId;
use crate::columns::ColumnScan;
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::pushed::{Call, Filter, GroupScan};
use crate::relation::{Relation, TypeInfo};
use crate::row::{Row, TupleDesc};
use crate::session::Session;

/// What a row becomes, `None` if it stays.
pub type RowChange<'a> = &'a dyn Fn(&Row) -> SqlResult<Option<Row>>;

/// The catalogs (031).
pub trait Catalog {
    /// The row of a cache with these keys. An error for a relation that does not exist is of the caller.
    fn lookup(&self, s: &mut Session, cache: CacheId, keys: &[Datum])
    -> SqlResult<Option<Rc<Row>>>;
    /// The rows of a cache whose first keys are these, in the order of the index.
    fn list(&self, s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Vec<Rc<Row>>>;
    /// The rows of a catalog whose columns have these values, in the order of its primary key.
    fn scan(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Vec<Rc<Row>>>;
    /// The same as the session keeps them until the schema changes, as [`Catalog::lookup`] does: for what every statement asks
    /// of a relation.
    ///
    /// # Errors
    ///
    /// Those of [`Catalog::scan`].
    fn known(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Rc<[Rc<Row>]>> {
        Ok(self.scan(s, catalog, filter)?.into())
    }
    /// Notes that a statement of a client writes rows of a catalog by itself, before it does: what was kept of the
    /// catalogs is worth nothing, and the version of the schema changes with the transaction.
    fn touched(&self, _s: &mut Session, _catalog: Oid) -> SqlResult<()> {
        Ok(())
    }
    /// Adds a row to a catalog.
    fn insert(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()>;
    /// Changes a row, found by the primary key of the catalog, which does not change.
    fn update(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()>;
    /// Changes the first row with these values outside the transaction, which does not take it back: others see it at once
    /// and nobody waits for the end of this transaction to change it too. It is for what is true whatever becomes of the
    /// transaction. `change` gets the row as it is, once or more, and gives the new one, or `None` to leave it. A row that the
    /// transaction itself wrote changes with it.
    fn update_in_place(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
        change: RowChange<'_>,
    ) -> SqlResult<()> {
        let row = self.scan(s, catalog, filter)?.into_iter().next();
        let row = row.ok_or_else(|| {
            SqlError::internal(format!("there is no such row in the catalog {catalog}"))
        })?;
        match change(&row)? {
            Some(new) => self.update(s, catalog, new),
            None => Ok(()),
        }
    }
    /// The first row with these values as it is now, which nobody else changes until the transaction ends, not even in place:
    /// for who changes some of its columns without a lock of the object.
    fn locked(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Option<Rc<Row>>> {
        Ok(self.scan(s, catalog, filter)?.into_iter().next())
    }
    /// Removes a row, found by the primary key of the catalog.
    fn delete(&self, s: &mut Session, catalog: Oid, row: &Row) -> SqlResult<()>;
    /// A relation, or `None` if there is none.
    fn relation(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>>;
    /// A type, or `None` if there is none.
    fn type_info(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<TypeInfo>>>;
    /// A new identifier for a row of a catalog.
    fn new_oid(&self, s: &mut Session, catalog: Oid) -> SqlResult<Oid>;
    /// The version of the schema the session sees; it grows with every change, its own too.
    fn version(&self, s: &mut Session) -> u64;
}

/// Where a row is. Its bytes are for the store: the first [`RowId::VERSION`] say which write it was read from, and the rest
/// which row it is. Those of a store that keeps one version of each row are fewer than that, and all of them say which row.
///
/// Two identifiers of a row are not always equal: a scan that reads no more than an index gives the write that left the entry,
/// and an entry stays when a change of the row leaves its columns as they were. Compare rows with [`RowId::same_row`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowId(pub Rc<[u8]>);

impl RowId {
    /// How many bytes say the write.
    pub const VERSION: usize = 16;

    /// The bytes that say which row of its table it is, in the order of the table.
    pub fn row(&self) -> &[u8] {
        self.0.get(Self::VERSION..).unwrap_or(&self.0)
    }

    /// Whether another identifier is of the same row, whatever the write.
    pub fn same_row(&self, other: &RowId) -> bool {
        self.row() == other.row()
    }
}

/// A row by its identifier, whatever the write it was read from: equal and in order as the rows are.
#[derive(Clone, Debug)]
pub struct RowPlace(pub RowId);

impl PartialEq for RowPlace {
    fn eq(&self, other: &RowPlace) -> bool {
        self.0.same_row(&other.0)
    }
}

impl Eq for RowPlace {}

impl PartialOrd for RowPlace {
    fn partial_cmp(&self, other: &RowPlace) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RowPlace {
    fn cmp(&self, other: &RowPlace) -> std::cmp::Ordering {
        self.0.row().cmp(other.0.row())
    }
}

/// A row read from a table.
#[derive(Clone, Debug)]
pub struct StoredRow {
    /// Where it is.
    pub id: RowId,
    /// Its values; the columns that were not asked for are null.
    pub row: Row,
    /// The transaction that wrote it.
    pub xmin: u64,
    /// `ctid`, as a block and a place in it.
    pub ctid: (u32, u16),
}

/// The direction of a scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Direction {
    #[default]
    Forward,
    Backward,
}

/// A condition on a column of an index.
#[derive(Clone, Debug)]
pub struct ScanKey {
    /// The column of the index, from 1.
    pub column: i16,
    /// The strategy of the operator in the family of the column.
    pub strategy: u16,
    /// The type of the right side.
    pub subtype: Oid,
    /// The collation.
    pub collation: Oid,
    /// The function of the operator.
    pub function: Oid,
    /// The right side; `None` is `IS NULL` with strategy 0 and `IS NOT NULL` with strategy 1.
    pub argument: Option<Datum>,
    /// Whether the right side is an array and any of its elements will do.
    pub any_of: bool,
}

/// What a scan reads.
#[derive(Clone, Debug, Default)]
pub struct ScanSpec {
    /// The index to read by; without one, the rows in the order of the table.
    pub index: Option<Oid>,
    /// The conditions the index answers.
    pub keys: Vec<ScanKey>,
    /// The operators the index gives an order by, for the methods that can.
    pub order_by: Vec<ScanKey>,
    /// The direction.
    pub direction: Direction,
    /// The columns to read; `None` is all of them.
    pub columns: Option<Vec<i16>>,
    /// Whether the columns of the index are enough and the table is not read.
    pub index_only: bool,
    /// Whether the order has to be that of the distances of the index: a class that only knows them more or less is an error
    /// (`xs_recheckorderby` of a scan of the index alone).
    pub exact_order: bool,
    /// About how many rows will be read, to ask for no more; 0 is unknown.
    pub limit: u64,
    /// The plan scans the table whole and the store is asked, by the index of its key, for the row that the condition
    /// names: the statistics count it as a scan of the table that read that row.
    pub counts_as_table: bool,
}

/// A scan in course.
pub trait RowScan {
    /// The next row in a direction: turning back gives the row before the one given last, and after the end, the last one.
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>>;
    /// Starts again, with other conditions if they are given.
    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()>;
    /// Whoever kept its rows gave them again instead of asking for them: as many times from the first one, and as many rows.
    /// Only who counts the scans needs to know.
    fn given_again(&mut self, _starts: i64, _rows: i64) {}
}

/// What came of writing a row.
#[derive(Clone, Debug)]
pub enum WriteOutcome {
    /// It is written, here.
    Done(RowId),
    /// A row with the same key of this unique index is there, or was being written by the transaction.
    Duplicate {
        /// The index.
        index: Oid,
        /// The row, when it is visible or its transaction committed.
        existing: Option<RowId>,
    },
    /// Another transaction changed the row and committed; here is where it is now.
    Updated(RowId),
    /// Another transaction deleted the row and committed.
    Deleted,
    /// Another transaction moved the row to another partition and committed ([`Store::move_away`]).
    MovedAway,
    /// This same command had already changed the row.
    SelfModified,
    /// Someone else holds it and the caller asked not to wait.
    WouldBlock,
}

/// How strong the lock of a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(missing_docs)]
pub enum RowLock {
    KeyShare,
    Share,
    NoKeyUpdate,
    Update,
}

/// What to do when someone else holds a lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaitPolicy {
    /// Wait for it.
    #[default]
    Block,
    /// Leave the row out.
    Skip,
    /// Fail.
    Error,
}

/// Counts that some statements no longer work at those versions, each of a database.
pub type FreeVersions = Rc<dyn Fn(Vec<(Oid, u64)>)>;

/// The versions of the schemas that the statement of a session works at, by database, which hold back whoever changes one.
#[derive(Clone, Default)]
pub struct SchemaInUse {
    /// The versions.
    pub versions: Rc<RefCell<Vec<(Oid, u64)>>>,
    /// Who counts the statements that work at each.
    pub free: Option<FreeVersions>,
    /// Where the other sessions read them.
    pub seen: Option<Rc<dyn SchemaSeen>>,
}

/// The versions of the schemas that a session works at, for the other sessions of its node: that of what the databases
/// share and that of its database. Whoever reads it while it changes can see a version of before, so it only tells for whom
/// a change waits, never whether it has to.
pub trait SchemaSeen {
    /// It works at a version of a database.
    fn add(&self, database: Oid, version: u64);
    /// It works at none.
    fn clear(&self);
    /// The versions, each of a database.
    fn versions(&self) -> Vec<(Oid, u64)>;
}

impl SchemaInUse {
    /// The statement works at a version of a database from now on.
    pub fn add(&self, database: Oid, version: u64) {
        self.versions.borrow_mut().push((database, version));
        if let Some(seen) = &self.seen {
            seen.add(database, version);
        }
    }

    /// The statement no longer works at them: whoever calls counts it.
    pub fn take(&self) -> Vec<(Oid, u64)> {
        let versions = self.versions.take();
        if let Some(seen) = self.seen.as_ref().filter(|_| !versions.is_empty()) {
            seen.clear();
        }
        versions
    }

    /// The statement no longer works at them, and takes the newest ones when it reads the catalogs again. Whoever waits for
    /// another session, for its client, for another server or for some time does so before: what it waits for may be about
    /// to change the schema, or wait for who is. The locks of the tables of the
    /// statement keep them as it knows them.
    pub fn let_go(&self) {
        let versions = self.take();
        if let Some(free) = self.free.as_ref().filter(|_| !versions.is_empty()) {
            free(versions);
        }
    }
}

/// The nodes and the sizes of a relation, for the planner.
#[derive(Clone, Debug, Default)]
pub struct Placement {
    /// The node that leads each range, in the order of the keys.
    pub leaders: Vec<u64>,
    /// The node of the session; 0 when it is not known.
    pub here: u64,
    /// About how many rows it has.
    pub rows: f64,
    /// Its bytes.
    pub bytes: u64,
}

/// What an index was filled with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Built {
    /// The rows that were read of its table.
    pub table: u64,
    /// The entries that were written in it.
    pub index: u64,
}

/// A file for what does not fit in the memory of a statement. It is freed when it is dropped.
pub trait TempFile {
    /// Adds some bytes at the end and says where they start.
    fn append(&mut self, s: &mut Session, bytes: &[u8]) -> SqlResult<u64>;
    /// Fills `into` with the bytes from a place.
    fn read(&mut self, s: &mut Session, from: u64, into: &mut [u8]) -> SqlResult<()>;
}

/// A change of a row that is made with others.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A new row.
    Insert(Row),
    /// The row at a place has other values.
    Update(RowId, Row),
    /// The row at a place is taken away.
    Delete(RowId),
}

/// The rows of the tables and their indexes (032).
pub trait Store {
    /// Starts a scan at the active snapshot.
    fn scan(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>>;
    /// The row at `id` the active snapshot sees.
    fn fetch(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>>;
    /// The last committed version of the row at `id`, for a row another transaction changed.
    fn fetch_latest(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>>;
    /// Adds a row and its index entries. `arbiters` are the indexes whose duplicates the caller handles.
    fn insert(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome>;
    /// Adds rows with their index entries, together when it can: where each one is, in their order, or the place of the first
    /// that could not be added with what came of it. Then others of them may be written: the statement has to end.
    fn insert_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        let mut ids = Vec::with_capacity(rows.len());
        for (at, row) in rows.iter().enumerate() {
            match self.insert(s, rel, row, None)? {
                WriteOutcome::Done(id) => ids.push(id),
                outcome => return Ok(Err((at, outcome))),
            }
        }
        Ok(Ok(ids))
    }
    /// Makes several changes together or none of them: where each row is, in their order, or `None` when nothing is written and
    /// each has to be made by itself, which says what is in its way.
    fn change_all(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _: &[Change],
    ) -> SqlResult<Option<Vec<RowId>>> {
        Ok(None)
    }
    /// The row that already has a key of each new row in the unique indexes `indexes`, as the statement sees them, or `None`
    /// when only adding each row can tell.
    fn holders(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _rows: &[Row],
        _indexes: &[Oid],
    ) -> SqlResult<Option<Vec<Option<RowId>>>> {
        Ok(None)
    }
    /// Whether the row at `id` is still that one and no other transaction is changing it or taking it away.
    fn stays(&self, s: &mut Session, rel: &Rc<Relation>, id: &RowId) -> SqlResult<bool> {
        Ok(self.fetch_latest(s, rel, id)?.is_some_and(|now| now.id == *id))
    }
    /// Changes the row at `id` and its index entries.
    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome>;
    /// Changes a row outside the transaction, as [`Catalog::update_in_place`] says.
    fn update_in_place(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
    ) -> SqlResult<WriteOutcome> {
        self.update(s, rel, id, row, WaitPolicy::Block)
    }
    /// Removes the row at `id` and its index entries.
    fn delete(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome>;
    /// Removes a row that goes to another partition. Whoever finds it changed is told so, and not that it was deleted.
    fn move_away(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.delete(s, rel, id, wait)
    }
    /// Locks the row at `id`.
    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome>;
    /// The same, and gives the row as it is once it is locked: the last version there is of it.
    fn lock_row(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<(WriteOutcome, Option<StoredRow>)> {
        let outcome = self.lock(s, rel, id, lock, wait)?;
        let row = match &outcome {
            WriteOutcome::Done(at) => self.fetch_latest(s, rel, at)?,
            _ => None,
        };
        Ok((outcome, row))
    }
    /// Keeps the last rows that the session reads of a table, for who is going to change them, as long as what it gives is
    /// alive. Whoever does not call it reads each row again to change it. `None` when the store has no use for it.
    fn keep_rows(&self, _: &mut Session, _: &Rc<Relation>) -> Option<Rc<dyn Any>> {
        None
    }
    /// Makes the space of a new relation.
    fn create(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()>;
    /// Frees the space of a relation when the transaction commits.
    fn drop(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()>;
    /// Whether the innermost transaction open made the storage of a table, so that undoing it takes the table or what it
    /// has now away.
    fn is_new(&self, _: &mut Session, _: &Rc<Relation>) -> SqlResult<bool> {
        Ok(false)
    }
    /// Leaves a table and its indexes empty.
    fn truncate(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()>;
    /// Fills an index from its table. `None` when it did not read the table, as it already had it all.
    fn build_index(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        index: &Rc<Relation>,
    ) -> SqlResult<Option<Built>>;
    /// Whether an index has all that the active snapshot sees of its table (`indcheckxmin`): what an index is filled with is
    /// seen from when that was committed, so one made or made again after the snapshot was taken lacks rows for it. It is
    /// `true` for the index whose entries are the rows of the table and for the one that the transaction itself made, unless
    /// others could change the table between the snapshot and the index. Without an active snapshot it is the error of any
    /// read. Whoever reads what is there now (repeated values, `ON CONFLICT`, foreign keys) does not need it.
    ///
    /// # Errors
    ///
    /// There is no active snapshot, or the catalogs cannot be read.
    fn index_serves(&self, _: &mut Session, _index: &Rc<Relation>) -> SqlResult<bool> {
        Ok(true)
    }
    /// Where the relation is and how large.
    fn placement(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement>;
    /// The same for a plan, which needs its pages and not each row: the size may be of a while ago, when nothing written since
    /// changes the plan.
    ///
    /// # Errors
    ///
    /// Those of [`Store::placement`].
    fn about(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        self.placement(s, rel)
    }
    /// The node that leads each range of the relation, as [`Placement::leaders`] says them, for who does not ask how large it
    /// is: no row is read.
    ///
    /// # Errors
    ///
    /// Those of [`Store::placement`].
    fn leaders(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Vec<u64>> {
        Ok(self.about(s, rel)?.leaders)
    }
    /// The rows at `ids`, each in its place; `None` for those the active snapshot does not see. For the rows a bitmap of
    /// several indexes gives.
    fn fetch_many(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        ids: &[RowId],
        columns: Option<&[i16]>,
    ) -> SqlResult<Vec<Option<StoredRow>>> {
        let _ = columns;
        ids.iter().map(|id| self.fetch(s, rel, id)).collect()
    }
    /// Starts a scan of the rows a method of `TABLESAMPLE` chooses. `method` is its handler function.
    fn sample(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        method: Oid,
        _: &SampleSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        Err(SqlError::unsupported(format!("the store has no sampling method {method}")))
    }
    /// Another live row with the key of the row at `id` in an index whose uniqueness or exclusion is checked later. It
    /// waits for the transactions that are writing one.
    fn check_unique(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        index: Oid,
        _: &RowId,
    ) -> SqlResult<Option<RowId>> {
        Err(SqlError::unsupported(format!("the store cannot check the index {index} later")))
    }
    /// Starts a scan that gives only the part of the rows at this place of so many: the parts together are the whole scan,
    /// without repetitions. `None` when the store does not divide that scan; whoever asks then leaves out rows itself.
    fn scan_part(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _: &ScanSpec,
        _part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        Ok(None)
    }
    /// Starts a scan of a whole table, at the active snapshot, that gives these columns (from 1) in batches: only the rows of the
    /// part at this place of so many, the same ones as [`Store::scan_part`]. `None` when the store has not the table by columns
    /// or does not divide it; whoever asks then reads it by rows.
    fn scan_columns(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _columns: &[i16],
        _part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn ColumnScan>>> {
        Ok(None)
    }
    /// Starts a scan, like [`Store::scan_part`], that leaves out the rows a filter does not take. The columns of the filter need
    /// not be among those of `spec`. `None` when the store does not do it; whoever asks then reads the rows and looks at them.
    fn scan_filtered(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _: &ScanSpec,
        _: &Filter,
        _part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        Ok(None)
    }
    /// Starts a scan of a whole table, at the active snapshot, that gives what `calls` add up of the rows the filter takes, by
    /// the groups of the columns `by`; without any there is one group, also without rows. It is of the rows of a part, as in
    /// [`Store::scan_part`]. `None` when the store does not do it.
    fn scan_groups(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _: Option<&Filter>,
        _by: &[i16],
        _calls: &[Call],
        _part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn GroupScan>>> {
        Ok(None)
    }
    /// Gives out the rows of a table among some sessions, each in one of these nodes (`None` is that of the session that asks),
    /// so that each one reads what is near. What it says goes to all of them, for [`Store::divided`], and every key there is or
    /// may be is of one of them, whoever leads its range later. `None` to cut as [`Store::scan_part`] does by itself.
    fn divide(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _nodes: &[Option<u64>],
    ) -> SqlResult<Option<Vec<u8>>> {
        Ok(None)
    }
    /// This store with its scans by parts of a table cut as [`Store::divide`] said: the part at a place is that of the session
    /// at that place. A scan the division does not say anything about, such as that of an index, is cut as without it. `None`
    /// when the store does not know that division.
    fn divided(&self, _: &Rc<Relation>, _division: &[u8]) -> Option<Rc<dyn Store>> {
        None
    }
    /// The rows with some primary keys, each in its place, at the active snapshot; `None` for those there are not. A key has a
    /// value for each column of [`Relation::primary_key`], of the type of that column. Without an answer the store does not do it
    /// and whoever asks reads them one by one.
    fn fetch_keys(
        &self,
        _: &mut Session,
        _: &Rc<Relation>,
        _keys: &[Vec<Datum>],
        _columns: Option<&[i16]>,
    ) -> SqlResult<Option<Vec<Option<StoredRow>>>> {
        Ok(None)
    }
    /// A new file for what a statement cannot hold in `work_mem`. `temp_file_limit` is of the store.
    fn temp_file(&self, _: &mut Session) -> SqlResult<Box<dyn TempFile>> {
        Err(SqlError::unsupported("the store has no temporary files"))
    }
}

/// The arguments of `TABLESAMPLE`.
#[derive(Clone, Debug, Default)]
pub struct SampleSpec {
    /// The arguments of the method.
    pub args: Vec<Option<Datum>>,
    /// The seed of `REPEATABLE`, or one by chance: the same seed gives the same rows.
    pub seed: u32,
    /// The columns to read; `None` is all of them.
    pub columns: Option<Vec<i16>>,
}

/// What to do at the end of a prepared transaction with what was kept of a kind: runs before it commits or is undone, with
/// whether it commits.
pub type PreparedEnd = fn(&mut Session, &[u8], bool) -> SqlResult<()>;

/// The levels of isolation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[allow(missing_docs)]
pub enum Isolation {
    ReadUncommitted,
    #[default]
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

/// What to do at the end of a transaction: runs with whether it commits.
pub type EndHook = Box<dyn FnOnce(&mut Session, bool) -> SqlResult<()>>;

/// A snapshot. What it holds is of the service of transactions.
#[derive(Clone)]
pub struct Snapshot(pub Rc<dyn Any>);

/// The transactions and the locks (033).
pub trait Txn {
    /// Starts a transaction.
    fn begin(
        &self,
        s: &mut Session,
        isolation: Isolation,
        read_only: bool,
        deferrable: bool,
    ) -> SqlResult<()>;
    /// Runs the hooks and commits.
    fn commit(&self, s: &mut Session) -> SqlResult<()>;
    /// Undoes the transaction.
    fn rollback(&self, s: &mut Session) -> SqlResult<()>;
    /// Starts a transaction inside the current one.
    fn sub_begin(&self, s: &mut Session) -> SqlResult<()>;
    /// Joins it to the one that holds it.
    fn sub_commit(&self, s: &mut Session) -> SqlResult<()>;
    /// Undoes it.
    fn sub_abort(&self, s: &mut Session) -> SqlResult<()>;
    /// How many transactions are open one inside another, 0 outside any.
    fn depth(&self, s: &mut Session) -> usize;
    /// The level of isolation of the transaction.
    fn isolation(&self, s: &mut Session) -> Isolation;
    /// Whether the transaction writes nothing.
    fn read_only(&self, s: &mut Session) -> bool;
    /// How deep is the outermost of the open transactions that writes nothing; 0 when there is none. Without more to say it
    /// is the first one.
    fn read_only_depth(&self, s: &mut Session) -> usize {
        usize::from(self.read_only(s))
    }
    /// The snapshot a new statement reads at.
    fn statement_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot>;
    /// The snapshot the catalogs are read at: what is committed now and what the transaction wrote, whatever its level
    /// of isolation.
    fn catalog_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        self.statement_snapshot(s)
    }
    /// The snapshot the statement in course reads at, for who goes on reading at it later.
    fn active_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        self.statement_snapshot(s)
    }
    /// Makes a snapshot the active one.
    fn push_snapshot(&self, s: &mut Session, snapshot: Snapshot);
    /// Goes back to the one before.
    fn pop_snapshot(&self, s: &mut Session);
    /// Makes the active snapshot see what the commands before this moment wrote, at the same mark. Those who keep the one
    /// there was read as before.
    fn update_active_snapshot(&self, _: &mut Session) -> SqlResult<()> {
        Err(SqlError::unsupported("cannot bring the active snapshot up to the last command"))
    }
    /// Lets the next command see what the commands before it wrote.
    fn command_counter_increment(&self, s: &mut Session) -> SqlResult<()>;
    /// The number of the transaction, given on first use.
    fn xid(&self, s: &mut Session) -> SqlResult<u64>;
    /// Locks a table in one of the eight modes, 1 to 8. `false` when it would wait and `wait` is not `Block`.
    fn lock_table(
        &self,
        s: &mut Session,
        table: Oid,
        mode: i32,
        wait: WaitPolicy,
    ) -> SqlResult<bool>;
    /// Releases a lock of a table taken in this transaction.
    fn unlock_table(&self, s: &mut Session, table: Oid, mode: i32);
    /// The next value of a sequence.
    fn sequence_next(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64>;
    /// Sets a sequence.
    fn sequence_set(
        &self,
        s: &mut Session,
        sequence: Oid,
        value: i64,
        called: bool,
    ) -> SqlResult<()>;
    /// The last value and whether it was given.
    fn sequence_last(&self, s: &mut Session, sequence: Oid) -> SqlResult<(i64, bool)>;
    /// How many numbers a sequence can give before it writes in the log again (`log_cnt`).
    fn sequence_log_count(&self, _: &mut Session, _: Oid) -> SqlResult<i64> {
        Ok(0)
    }
    /// Runs something when the transaction ends, before it commits.
    fn at_end(&self, s: &mut Session, hook: EndHook);
    /// The same, after everything that others left for its end, and what those leave: for what would make another transaction
    /// that they wait for wait for this one.
    fn at_last(&self, s: &mut Session, hook: EndHook) {
        self.at_end(s, hook);
    }
    /// Runs something once the transaction has ended, with whether it committed: what is only of the session then does the
    /// same. By default it is told before, with what was asked for.
    fn after_end(&self, s: &mut Session, hook: EndHook) {
        self.at_end(s, hook);
    }
    /// Runs something when the innermost transaction open ends: with `true` if it joins the one that holds it or
    /// commits, with `false` if it is undone.
    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        if self.depth(s) > 1 {
            return Err(SqlError::unsupported("the end of a subtransaction cannot be waited for"));
        }
        self.at_end(s, hook);
        Ok(())
    }
    /// Whether the transaction may wait at its start to read without being cancelled.
    fn deferrable(&self, _: &mut Session) -> bool {
        false
    }
    /// Changes the modes of the transaction in course. The rules of `SET TRANSACTION` are of the caller.
    fn set_modes(&self, _: &mut Session, _: TxnModes) -> SqlResult<()> {
        Err(SqlError::unsupported("the modes of the transaction cannot be changed"))
    }
    /// Whether the transaction is being prepared: what is done at its end before the commit is then left for the end of the
    /// prepared one, with [`Txn::keep_prepared`].
    fn preparing(&self, _: &mut Session) -> bool {
        false
    }
    /// Says that the transaction can no longer be prepared, and with which error `PREPARE TRANSACTION` fails.
    fn cannot_prepare(&self, _: &mut Session, _why: SqlError) {}
    /// Keeps something with the transaction that is being prepared. The one that ends it, in any session, hands it to the
    /// [`PreparedEnd`] of its kind.
    fn keep_prepared(&self, _: &mut Session, kind: &'static str, _: Vec<u8>) -> SqlResult<()> {
        Err(SqlError::unsupported(format!("cannot keep the {kind} of a prepared transaction")))
    }
    /// Leaves the transaction prepared under a name, apart from the session.
    fn prepare(&self, _: &mut Session, name: &str) -> SqlResult<()> {
        Err(SqlError::unsupported(format!("cannot prepare the transaction \"{name}\"")))
    }
    /// Commits or undoes a prepared transaction.
    fn finish_prepared(&self, _: &mut Session, name: &str, _commit: bool) -> SqlResult<()> {
        Err(SqlError::unsupported(format!("cannot finish the transaction \"{name}\"")))
    }
    /// Reads from now on at a snapshot another transaction exported.
    fn import_snapshot(&self, _: &mut Session, id: &str) -> SqlResult<()> {
        Err(SqlError::unsupported(format!("cannot import the snapshot \"{id}\"")))
    }
    /// What another session needs to read as this transaction does: at the active snapshot, with what it wrote. `None` when
    /// it cannot be shared.
    fn share(&self, _: &mut Session) -> SqlResult<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Starts, outside any transaction, one that only reads and does it as the one that gave this. Its end does nothing to
    /// the other one.
    fn join(&self, _: &mut Session, _shared: &[u8]) -> SqlResult<()> {
        Err(SqlError::unsupported("cannot read as another transaction"))
    }
    /// Waits until every transaction that has now a lock of a table that conflicts with `mode` ends, without keeping
    /// others from taking theirs meanwhile. By default it takes the lock and lets it go.
    fn wait_for_lockers(&self, s: &mut Session, table: Oid, mode: i32) -> SqlResult<()> {
        self.lock_table(s, table, mode, WaitPolicy::Block)?;
        self.unlock_table(s, table, mode);
        Ok(())
    }
    /// Waits until no transaction reads at a snapshot older than the active one.
    fn wait_for_older_snapshots(&self, _: &mut Session) -> SqlResult<()> {
        Err(SqlError::unsupported("cannot wait for older snapshots"))
    }
    /// Waits until another transaction ends.
    fn wait_for(&self, _: &mut Session, xid: u64) -> SqlResult<()> {
        Err(SqlError::unsupported(format!("cannot wait for the transaction {xid}")))
    }
    /// Waits, outside any transaction, until every node uses the last committed version of the schema and no statement runs
    /// at an older one. Who has something of a table in an open transaction is waited for with `wait_for_lockers`.
    fn wait_for_schema(&self, _: &mut Session) -> SqlResult<()> {
        Err(SqlError::unsupported("the nodes cannot be waited for to use the last schema"))
    }
}

/// The modes `SET TRANSACTION` changes; `None` leaves one as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct TxnModes {
    pub isolation: Option<Isolation>,
    pub read_only: Option<bool>,
    pub deferrable: Option<bool>,
}

/// The clock, chance and the client (036).
pub trait Env {
    /// Microseconds since 2000-01-01 UTC, now.
    fn now(&self) -> i64;
    /// The same, when the transaction started.
    fn transaction_start(&self) -> i64;
    /// The same, when the statement came.
    fn statement_start(&self) -> i64;
    /// Random bits good for keys.
    fn random(&self) -> u64;
    /// The number of the session in the cluster. Another one has it only on a node whose own number is a multiple of 1024
    /// away.
    fn backend(&self) -> i32 {
        0
    }
    /// Waits some microseconds.
    fn sleep(&self, micros: u64) -> SqlResult<()>;
    /// Gives the core to others if the turn is over, and fails if the statement was cancelled or is out of time.
    fn check(&self) -> SqlResult<()>;
    /// The bytes of stack left.
    fn stack_left(&self) -> usize;
    /// The bytes of stack the statement has used; `None` when it is not known, and then `max_stack_depth` limits nothing.
    fn stack_used(&self) -> Option<usize> {
        None
    }
    /// Sends a notice to the client and to the log.
    fn notice(&self, notice: SqlError);
}

/// Rows a statement gives to a function.
#[derive(Clone, Debug, Default)]
pub struct SpiResult {
    /// The columns.
    pub desc: Rc<TupleDesc>,
    /// The rows.
    pub rows: Vec<Row>,
    /// How many rows it read or changed.
    pub processed: u64,
    /// The tag of the command, such as `SELECT`.
    pub tag: String,
}

/// The moment the query of a foreign key reads at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckMoment {
    /// That of any statement of the transaction.
    #[default]
    Statement,
    /// What is committed now and what the transaction wrote, whatever its level of isolation.
    Latest,
    /// The same, and to update or delete a row that the transaction would not see is a serialization failure. To lock it
    /// with `FOR KEY SHARE` is not.
    LatestCrosschecked,
}

/// How the query of a foreign key runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckRun {
    /// When it reads.
    pub moment: CheckMoment,
    /// Whether it changes nothing: it does not advance the command either.
    pub read_only: bool,
    /// How many rows it reads or changes at most; 0 is every row.
    pub limit: u64,
}

/// Which rows of a cursor are read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FetchDirection {
    /// Some rows after the current one.
    #[default]
    Forward,
    /// Some rows before the current one.
    Backward,
    /// The row at a place, from the end when it is negative.
    Absolute,
    /// The row at a distance from the current one.
    Relative,
}

/// A statement a function keeps.
pub type SpiPlan = Rc<dyn Any>;

/// The statements a function runs (035).
pub trait Spi {
    /// Prepares statements with parameters of these types.
    fn prepare(&self, s: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan>;
    /// Runs them. `limit` 0 is every row.
    fn execute(
        &self,
        s: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        limit: u64,
    ) -> SqlResult<SpiResult>;
    /// Runs the query of a foreign key (`SPI_execute_snapshot` without firing triggers): the triggers after the rows it
    /// changes are left in the queue of the statement that fired this one, which runs them after those it has.
    fn execute_check(
        &self,
        _: &mut Session,
        _plan: &SpiPlan,
        _args: &[Option<Datum>],
        _how: CheckRun,
    ) -> SqlResult<SpiResult> {
        Err(SqlError::internal("this session does not run the queries of the foreign keys"))
    }
    /// Opens a cursor over a query and gives its name.
    fn open(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
    ) -> SqlResult<String>;
    /// Reads from a cursor: some rows forward, or backward when `count` is negative.
    fn fetch(&self, s: &mut Session, cursor: &str, count: i64) -> SqlResult<SpiResult>;
    /// Closes a cursor.
    fn close(&self, s: &mut Session, cursor: &str) -> SqlResult<()>;
    /// Whether a cursor of this name is open.
    fn is_open(&self, _: &mut Session, _: &str) -> SqlResult<bool> {
        Err(SqlError::internal("this session does not look its cursors up"))
    }
    /// Opens a cursor that has to be able to go backward (`true`), that must not (`false`) or as its plan allows.
    fn open_scroll(
        &self,
        s: &mut Session,
        name: Option<&str>,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        scroll: Option<bool>,
    ) -> SqlResult<String> {
        match scroll {
            None => self.open(s, name, plan, args, read_only),
            Some(_) => Err(SqlError::internal("this session does not choose how a cursor moves")),
        }
    }
    /// Reads from a cursor, `i64::MAX` for every row, or only moves it. `processed` says how many rows it went over.
    fn scroll(
        &self,
        s: &mut Session,
        cursor: &str,
        direction: FetchDirection,
        count: i64,
        only_move: bool,
    ) -> SqlResult<SpiResult> {
        let count = match direction {
            FetchDirection::Forward => count,
            FetchDirection::Backward => count.saturating_neg(),
            _ => return Err(SqlError::internal("this session does not place its cursors")),
        };
        let result = self.fetch(s, cursor, count)?;
        Ok(if only_move { SpiResult { rows: Vec::new(), ..result } } else { result })
    }
    /// Keeps a cursor open, also when the transaction ends, while a loop reads it (`true`), or lets it go.
    fn pin(&self, _: &mut Session, _: &str, _pinned: bool) -> SqlResult<()> {
        Err(SqlError::internal("this session does not pin its cursors"))
    }
    /// Ends the transaction from a procedure and starts another, with the same characteristics if it is a chain. The
    /// cursors that a loop of the procedure reads go on, held.
    fn end_transaction(&self, _: &mut Session, _commit: bool, _chain: bool) -> SqlResult<()> {
        Err(SqlError::internal("this session does not end its transaction from a procedure"))
    }
    /// Calls a function that is not written in Rust.
    fn call(&self, s: &mut Session, call: &mut crate::fmgr::FnCall<'_>)
    -> SqlResult<Option<Datum>>;
}
