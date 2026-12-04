//! The scan of a table of a statement (025 FR-030, FR-021, `teseladb_sql::source`): the read of the aggregations, not
//! a copy of the documents.
//!
//! A [`TableScan`] reads its table's spans a part at a time through a [`TableRead`]: the range's published view and
//! the storage's scan that hands over a data block as its column block when the block has every field the statement
//! reads (010 FR-033). A column block becomes arrays cell by cell, no document decoded; a document is decoded against
//! the schema. The part of the statement's filter that means the same for documents
//! ([`ScanRequest::prefilter`]) is evaluated where the documents are read, on their stored bytes, and its zone maps
//! pass over blocks unread (004 FR-039); the plan applies the whole filter again. A block that keeps no column for a
//! field the statement reads is read again as its documents. A step gives at most one batch, of `sqlBatchRows` rows,
//! and reads no more than its budget.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_keys::columns::ColumnsView;
use teseladb_keys::fields::FieldNumbers;
use teseladb_keys::zone::Zones;
use teseladb_range::read::ReadConcern;
use teseladb_sql::source::{BatchDecoder, CellFilter, Marks, ScanRequest, SourceError};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::{Inputs, Operator, StatementEnv, Step};
use teseladb_sqlplan::common::SqlError;

use super::super::query::StoredFilter;
use super::super::{Backend, Keep, SCAN_BATCH};
use crate::error::CommandError;

/// The column block of a data block, as the storage keeps it.
pub trait ColumnBlock: fmt::Debug {
    /// Its columns.
    fn view(&self) -> ColumnsView<'_>;
}

/// What a read of a table gives, in key order.
#[derive(Debug)]
pub enum SqlPiece {
    /// A document the filter accepted: its key and its stored value.
    Row {
        /// The key.
        key: Vec<u8>,
        /// The stored value (`teseladb_keys::stored`).
        stored: Vec<u8>,
    },
    /// The documents of a data block, as its column block: all of them, the filter not applied.
    Columns {
        /// The key of its last document.
        last: Vec<u8>,
        /// Its documents.
        docs: usize,
        /// The block.
        block: Box<dyn ColumnBlock>,
    },
    /// Documents the filter ruled out where they were read.
    Passed {
        /// The key of the last one.
        last: Vec<u8>,
    },
}

impl SqlPiece {
    /// The key of its last document.
    fn last(&self) -> &[u8] {
        match self {
            SqlPiece::Row { key, .. } => key,
            SqlPiece::Columns { last, .. } | SqlPiece::Passed { last } => last,
        }
    }
}

/// A part of a span that a read gave.
#[derive(Debug, Default)]
pub struct Part {
    /// What it read, in key order.
    pub pieces: Vec<SqlPiece>,
    /// The documents it examined, those of its column blocks included.
    pub examined: usize,
    /// Where the span goes on; `None` at its end.
    pub next: Option<Vec<u8>>,
}

/// A read of a part of a span.
#[derive(Debug, Clone, Copy)]
pub struct ReadAsk<'a> {
    /// `[start, end)`.
    pub span: (&'a [u8], &'a [u8]),
    /// The most documents it examines (a column block comes whole).
    pub examine: usize,
    /// The statement's read concern.
    pub concern: ReadConcern,
    /// The fields of the column blocks it may give whole; `None`: documents only.
    pub want: Option<&'a Arc<[String]>>,
    /// The filter as the leaders of ranges on other nodes evaluate it, when they may.
    pub sent: Option<&'a [u8]>,
}

/// What reads the spans of a statement's tables.
pub trait TableRead {
    /// The next part of `ask.span`: the documents `keep` accepts, `block` saying which data blocks may hold one, and
    /// the column blocks that give every field of `ask.want` whole.
    ///
    /// # Errors
    ///
    /// The read's error.
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        block: &dyn Fn(&dyn Zones) -> bool,
    ) -> Result<Part, CommandError>;
}

impl<T: TableRead + ?Sized> TableRead for Box<T> {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        block: &dyn Fn(&dyn Zones) -> bool,
    ) -> Result<Part, CommandError> {
        (**self).read(ask, keep, block)
    }
}

/// A part read with `backend`: its column blocks when it gives them ([`Backend::scan_columns`]), its matching
/// documents otherwise ([`Backend::scan_matching`]).
///
/// # Errors
///
/// The backend's error.
pub fn read_with<B: Backend + ?Sized>(
    backend: &mut B,
    ask: ReadAsk<'_>,
    keep: &mut Keep<'_>,
    block: &dyn Fn(&dyn Zones) -> bool,
) -> Result<Part, CommandError> {
    let (start, end) = ask.span;
    if let Some(want) = ask.want
        && let Some(part) =
            backend.scan_columns((start, end), ask.examine, ask.concern, (keep, block), want)?
    {
        return Ok(part);
    }
    let found =
        backend.scan_matching(start, end, ask.examine, ask.concern, keep, block, ask.sent)?;
    Ok(Part {
        pieces: found.rows.into_iter().map(|(key, stored)| SqlPiece::Row { key, stored }).collect(),
        examined: found.examined,
        next: found.next,
    })
}

/// A [`TableRead`] over a backend the statement owns: the node's, made for the statement's thread.
#[derive(Debug)]
pub struct BackendRead<B>(pub B);

impl<B: Backend> TableRead for BackendRead<B> {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        block: &dyn Fn(&dyn Zones) -> bool,
    ) -> Result<Part, CommandError> {
        read_with(&mut self.0, ask, keep, block)
    }
}

/// A [`TableRead`] over the stored documents of the statement's tables read before it ran, in key order: what a
/// backend that cannot give the statement a reader of its own answers with.
#[derive(Debug, Default)]
pub struct Snapshot {
    rows: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Snapshot {
    /// The documents of `spans`, read with `backend` at `concern`.
    ///
    /// # Errors
    ///
    /// The backend's error.
    pub fn read_from<B: Backend + ?Sized>(
        &mut self,
        backend: &mut B,
        spans: &[(Vec<u8>, Vec<u8>)],
        concern: ReadConcern,
    ) -> Result<(), CommandError> {
        const CHUNK: usize = 1024;
        for (start, end) in spans {
            let mut from = start.clone();
            loop {
                let rows = backend.scan(&from, end, CHUNK, concern)?;
                let short = rows.len() < CHUNK;
                if let Some((last, _)) = rows.last() {
                    from = [last.as_slice(), &[0]].concat();
                }
                self.rows.extend(rows);
                if short {
                    break;
                }
            }
        }
        self.rows.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(())
    }
}

impl TableRead for Snapshot {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        _block: &dyn Fn(&dyn Zones) -> bool,
    ) -> Result<Part, CommandError> {
        let (start, end) = ask.span;
        let first = self.rows.partition_point(|(k, _)| k.as_slice() < start);
        let rows: Vec<&(Vec<u8>, Vec<u8>)> = self.rows[first..]
            .iter()
            .take_while(|(k, _)| k.as_slice() < end)
            .take(ask.examine.max(1))
            .collect();
        let mut part = Part { examined: rows.len(), ..Part::default() };
        if rows.len() == ask.examine.max(1) {
            part.next = rows.last().map(|(k, _)| [k.as_slice(), &[0]].concat());
        }
        for batch in rows.chunks(SCAN_BATCH) {
            let docs: Vec<&[u8]> = batch.iter().map(|(_, v)| v.as_slice()).collect();
            let kept = keep(&docs);
            for (i, (key, stored)) in batch.iter().enumerate() {
                let piece = match (kept >> i) & 1 {
                    1 => SqlPiece::Row { key: key.clone(), stored: stored.clone() },
                    _ => SqlPiece::Passed { last: key.clone() },
                };
                part.pieces.push(piece);
            }
        }
        Ok(part)
    }
}

/// Column blocks the node's statements took whole (`teseladb_sql_blocks_total{kind="columns"}`).
static COLUMN_BLOCKS: AtomicU64 = AtomicU64::new(0);
/// Column blocks the node's statements read as their documents because a block lacked a column of the statement
/// (`teseladb_sql_blocks_total{kind="rows"}`).
static ROW_BLOCKS: AtomicU64 = AtomicU64::new(0);
/// Documents the node's statements decoded against a schema.
static DOCUMENTS_DECODED: AtomicU64 = AtomicU64::new(0);
/// Values of the node's statements that did not fit their column (`teseladb_sql_schema_mismatches_total`).
static MISMATCHES: AtomicU64 = AtomicU64::new(0);
/// Blocks the node's statements ruled out by their zone maps (`teseladb_sql_blocks_total{kind="pruned"}`).
static BLOCKS_PRUNED: AtomicU64 = AtomicU64::new(0);

/// Blocks the node's statements ruled out by their zone maps, since it started.
pub fn blocks_pruned_total() -> u64 {
    BLOCKS_PRUNED.load(Ordering::Relaxed)
}

/// Column blocks the node's statements took whole as arrays, since it started.
pub fn column_blocks_total() -> u64 {
    COLUMN_BLOCKS.load(Ordering::Relaxed)
}

/// Column blocks the node's statements read again as their documents, since it started.
pub fn row_blocks_total() -> u64 {
    ROW_BLOCKS.load(Ordering::Relaxed)
}

/// Documents the node's statements decoded against a schema, since it started.
pub fn documents_decoded_total() -> u64 {
    DOCUMENTS_DECODED.load(Ordering::Relaxed)
}

/// Values the node's statements read that did not fit their column, since it started
/// (`teseladb_sql_schema_mismatches_total`).
pub fn schema_mismatches_total() -> u64 {
    MISMATCHES.load(Ordering::Relaxed)
}

/// [`schema_mismatches_total`] by database and collection; a scan that was not told its table counts under empty
/// names. Written only when a value does not fit.
static MISMATCHES_BY_TABLE: Mutex<BTreeMap<(String, String), u64>> = Mutex::new(BTreeMap::new());

/// The values that did not fit their column, by database and collection (`teseladb_sql_schema_mismatches_total{db,
/// collection}`).
pub fn schema_mismatches_by_table() -> BTreeMap<(String, String), u64> {
    MISMATCHES_BY_TABLE.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Counts `n` values that did not fit their column, read from collection `collection` of `database` (empty names
/// when the reader does not know its table): every reader of a statement's documents counts its decoder's here, the
/// command's scans and the leaf fragments and pieces a node reads for any coordinator.
pub fn count_mismatches(database: &str, collection: &str, n: u64) {
    if n == 0 {
        return;
    }
    MISMATCHES.fetch_add(n, Ordering::Relaxed);
    let mut by_table = MISMATCHES_BY_TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    *by_table.entry((database.to_owned(), collection.to_owned())).or_default() += n;
}

/// Counts `n` more in `cell` and in the node's `total`.
fn count(cell: &Cell<u64>, total: &AtomicU64, n: u64) {
    cell.set(cell.get() + n);
    total.fetch_add(n, Ordering::Relaxed);
}

/// What a scan did, for `explain` and the tests: the documents it decoded, the column blocks it took whole and the
/// documents of blocks it read again because a block lacked a column.
#[derive(Debug, Default)]
pub struct ScanStats {
    decoded: Cell<u64>,
    blocks: Cell<u64>,
    again: Cell<u64>,
    examined: Cell<u64>,
    mismatches: Cell<u64>,
    pruned: Cell<u64>,
}

/// Blocks whose zone maps the node's statements checked against their filters, ruled out or not.
static BLOCKS_CHECKED: AtomicU64 = AtomicU64::new(0);
/// Blocks checked and kept whose zone maps knew nothing of any field of the filter (no zone kept for it).
static BLOCKS_ZONE_UNKNOWN: AtomicU64 = AtomicU64::new(0);
/// Blocks checked and kept in which no version holds a field of the filter.
static BLOCKS_FIELD_ABSENT: AtomicU64 = AtomicU64::new(0);

/// The blocks whose zone maps the node's statements checked against their filters, since it started.
pub fn blocks_checked_total() -> u64 {
    BLOCKS_CHECKED.load(Ordering::Relaxed)
}

/// The blocks checked and kept because their zone maps knew nothing of the filter's fields, since the node started.
pub fn blocks_zone_unknown_total() -> u64 {
    BLOCKS_ZONE_UNKNOWN.load(Ordering::Relaxed)
}

/// The blocks checked and kept in which no version holds one of the filter's fields, since the node started.
pub fn blocks_field_absent_total() -> u64 {
    BLOCKS_FIELD_ABSENT.load(Ordering::Relaxed)
}

/// Whether a block with zone maps `zones` may hold a row of `filter`; one that may not is counted as ruled out, and one
/// kept is counted by what its zones knew of the filter's fields.
fn may_match(filter: Option<&StoredFilter>, zones: &dyn Zones, stats: &ScanStats) -> bool {
    let Some(filter) = filter else { return true };
    BLOCKS_CHECKED.fetch_add(1, Ordering::Relaxed);
    let may = filter.block_may_match(zones);
    if !may {
        count(&stats.pruned, &BLOCKS_PRUNED, 1);
        return false;
    }
    match filter.zone_knowledge(zones) {
        super::super::query::ZoneKnowledge::Unknown => {
            BLOCKS_ZONE_UNKNOWN.fetch_add(1, Ordering::Relaxed);
        }
        super::super::query::ZoneKnowledge::Absent => {
            BLOCKS_FIELD_ABSENT.fetch_add(1, Ordering::Relaxed);
        }
        super::super::query::ZoneKnowledge::Known => {}
    }
    true
}

impl ScanStats {
    /// Blocks ruled out by their zone maps (`EXPLAIN ANALYZE`, `teseladb_sql_blocks_total{kind="pruned"}`).
    pub fn blocks_pruned(&self) -> u64 {
        self.pruned.get()
    }

    /// Documents decoded against the schema.
    pub fn documents_decoded(&self) -> u64 {
        self.decoded.get()
    }

    /// Column blocks turned into arrays without their documents.
    pub fn column_blocks(&self) -> u64 {
        self.blocks.get()
    }

    /// Documents of blocks read again as documents.
    pub fn read_again(&self) -> u64 {
        self.again.get()
    }

    /// Documents the reads examined.
    pub fn examined(&self) -> u64 {
        self.examined.get()
    }

    /// Values that did not fit their column (`teseladb_sql_schema_mismatches_total`).
    pub fn mismatches(&self) -> u64 {
        self.mismatches.get()
    }
}

/// A column block goes to the arrays document by document, and not whole, when the conditions asked of its cells
/// keep at most one document in this many: a value read at its place costs tens of times what it costs in an array
/// built at once, so only with fewer documents kept than that does reading them one by one cost less.
const SELECTIVE: usize = 64;

/// The column blocks in a row whose documents a scan's filter kept too many of to give only those, after which
/// the scan stops asking it of every block: asking costs what it costs whatever the answer, and a filter that
/// keeps one document in eight was asked of every block of ten million rows for nothing (025 campaign, chain
/// `t3d-operators`: `op_union` went from 72 to 91 ms).
const ASKED_IN_VAIN: u32 = 8;

/// Once it stopped, the scan asks one block in this many again, in case the filter keeps fewer further on.
const ASK_AGAIN: u32 = 64;

/// The operator that reads a table of a statement ([`TableRead`]) into batches of the columns it reads.
pub struct TableScan {
    schema: SchemaRef,
    reader: Rc<RefCell<dyn TableRead>>,
    spans: VecDeque<(Vec<u8>, Vec<u8>)>,
    decoder: BatchDecoder,
    want: Option<Arc<[String]>>,
    filter: Option<StoredFilter>,
    /// The conditions of the statement's filter it asks of the cells of each column block (025 FR-030), and the
    /// marks of the documents of the block in hand they keep.
    cells: CellFilter,
    keep: Marks,
    /// The blocks in a row the filter was asked of in vain, the blocks since it stopped being asked of each, and
    /// the blocks it was asked of in all.
    in_vain: u32,
    unasked: u32,
    asked: u64,
    /// The rows it may still give, when the statement's limit reached it.
    left: Option<usize>,
    concern: ReadConcern,
    stats: Rc<ScanStats>,
    /// The database and the collection it reads, which its mismatches are counted by.
    table: Option<(String, String)>,
    /// The decoder's mismatches already counted: the decoder counts those of each pushed row and of each finished
    /// batch, and keeps the sum.
    counted: u64,
}

impl fmt::Debug for TableScan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableScan")
            .field("schema", &self.schema)
            .field("spans", &self.spans.len())
            .field("want", &self.want)
            .field("filter", &self.filter)
            .field("left", &self.left)
            .finish_non_exhaustive()
    }
}

impl TableScan {
    /// The scan of the spans of a table with schema `table` (the source's), giving its columns `projection` as
    /// `request` asks them; `fields` is the dictionary of the collection's field names, which the filter compares by
    /// number.
    ///
    /// # Errors
    ///
    /// `BadValue` when the request's filter does not parse as a query filter.
    pub fn new(
        reader: Rc<RefCell<dyn TableRead>>,
        table: SchemaRef,
        projection: &[usize],
        request: &ScanRequest,
        spans: Vec<(Vec<u8>, Vec<u8>)>,
        concern: ReadConcern,
        fields: Option<Arc<FieldNumbers>>,
    ) -> Result<TableScan, CommandError> {
        let schema = Rc::new(teseladb_columns::datatypes::Schema::new(
            projection.iter().map(|&i| table.field(i).clone()).collect::<Vec<_>>(),
        ));
        let decoder = BatchDecoder::new(table, Some(projection));
        let start = spans.first().map(|(s, _)| s.clone()).unwrap_or_default();
        let filter = match &request.prefilter {
            Some(prefilter) => Some(StoredFilter::new(prefilter, &start, fields)?),
            None => None,
        };
        let want = request.columns_serve.then(|| Arc::from(request.fields.clone()));
        Ok(TableScan {
            schema,
            reader,
            spans: spans.into(),
            decoder,
            want,
            filter,
            cells: request.cells.clone(),
            keep: Marks::default(),
            in_vain: 0,
            unasked: 0,
            asked: 0,
            left: request.limit,
            concern,
            stats: Rc::default(),
            table: None,
            counted: 0,
        })
    }

    /// The same scan, reading collection `collection` of `database`: its mismatches count under that name
    /// (`teseladb_sql_schema_mismatches_total{db,collection}`).
    #[must_use]
    pub fn of_table(self, database: &str, collection: &str) -> TableScan {
        TableScan { table: Some((database.to_owned(), collection.to_owned())), ..self }
    }

    /// Reads what it has left under the query filter `prefilter` (from its next part on), in place of the one it had:
    /// a dynamic filter that came while the scan was read (025 FR-052). The filter is evaluated on the stored documents
    /// it still reads and rules out the blocks whose zone maps hold none of its documents; `prefilter` must keep every
    /// row the statement keeps, as a dynamic filter's does.
    ///
    /// # Errors
    ///
    /// `BadValue` when `prefilter` does not parse as a query filter; the scan keeps the filter it had.
    pub fn narrow(
        &mut self,
        prefilter: &teseladb_bson::Document,
        fields: Option<Arc<FieldNumbers>>,
    ) -> Result<(), CommandError> {
        let start = self.spans.front().map(|(s, _)| s.clone()).unwrap_or_default();
        self.filter = Some(StoredFilter::new(prefilter, &start, fields)?);
        Ok(())
    }

    /// Asks `cells` of the column blocks it still reads, in place of the conditions it had: those of the statement's
    /// filter with those of a dynamic filter that came while the scan was read (025 FR-052). They must keep every
    /// row the statement keeps.
    pub fn ask(&mut self, cells: CellFilter) {
        self.cells = cells;
        // Other conditions may keep fewer documents: they are asked of every block again.
        self.in_vain = 0;
    }

    /// The column blocks the scan asked its filter of.
    #[must_use]
    pub fn blocks_asked(&self) -> u64 {
        self.asked
    }

    /// Whether the filter is asked of the block in hand: of every block until it was asked of several in a row in
    /// vain, and then of one now and again.
    fn asks(&mut self) -> bool {
        if self.in_vain < ASKED_IN_VAIN {
            return true;
        }
        self.unasked += 1;
        self.unasked.is_multiple_of(ASK_AGAIN)
    }

    /// What it did so far.
    pub fn stats(&self) -> Rc<ScanStats> {
        Rc::clone(&self.stats)
    }

    /// Reads the next part of the first span into the decoder: the documents it examined and the bytes it decoded.
    fn read_part(&mut self, examine: usize) -> Result<(usize, usize), SqlError> {
        let Some((start, end)) = self.spans.front().cloned() else { return Ok((0, 0)) };
        let mut fault = None;
        let part = {
            let filter = self.filter.as_ref();
            let mut keep = |batch: &[&[u8]]| match filter {
                Some(f) => f.keep(batch, &mut fault),
                None => all_of(batch.len()),
            };
            let block = |z: &dyn Zones| may_match(filter, z, &self.stats);
            let ask = ReadAsk {
                span: (&start, &end),
                examine,
                concern: self.concern,
                want: self.want.as_ref(),
                sent: filter.and_then(StoredFilter::sent),
            };
            self.reader.borrow_mut().read(ask, &mut keep, &block)
        };
        let part = part.map_err(|e| failed(&e))?;
        if let Some(e) = fault {
            return Err(failed(&e));
        }
        self.stats.examined.set(self.stats.examined.get() + part.examined as u64);
        let mut from = start;
        let mut bytes = 0;
        for piece in &part.pieces {
            bytes += self.take(piece, &from, end.as_slice())?;
            from = [piece.last(), &[0]].concat();
        }
        match part.next {
            Some(next) if next < end => self.spans[0].0 = next,
            _ => {
                self.spans.pop_front();
            }
        }
        Ok((part.examined, bytes))
    }

    /// Takes `piece`, which starts at `from`, into the decoder; the bytes it decoded.
    fn take(&mut self, piece: &SqlPiece, from: &[u8], end: &[u8]) -> Result<usize, SqlError> {
        match piece {
            SqlPiece::Row { stored, .. } => {
                let bson = teseladb_keys::stored::bson(stored).map_err(|e| {
                    SqlError::Execution(format!("a stored document is not BSON: {e:?}"))
                })?;
                self.decoder
                    .push_stored_row(bson)
                    .map_err(|e| SqlError::Execution(e.to_string()))?;
                count(&self.stats.decoded, &DOCUMENTS_DECODED, 1);
                Ok(bson.len())
            }
            SqlPiece::Columns { last, docs, block } => {
                let view = block.view();
                // The conditions of the filter the block's cells answer: when they leave few of its documents,
                // only those become rows. With more, the whole block goes to its arrays at once and the plan's
                // filter rules them out there. So does a block with a column read only by walking it, where
                // finding the few would cost more than the arrays of all.
                let asked =
                    !self.cells.is_empty() && self.decoder.reads_at_place(&view) && self.asks();
                let kept = match asked {
                    true => {
                        self.asked += 1;
                        self.cells.select(&view, &mut self.keep)
                    }
                    false => None,
                };
                let pushed = match kept {
                    Some(kept) if kept.saturating_mul(SELECTIVE) <= view.docs() => {
                        self.in_vain = 0;
                        self.decoder.push_columns_where(&view, &self.keep)
                    }
                    Some(_) => {
                        self.in_vain = self.in_vain.saturating_add(1);
                        self.decoder.push_columns(&view)
                    }
                    None => self.decoder.push_columns(&view),
                };
                match pushed {
                    Ok(()) => {
                        count(&self.stats.blocks, &COLUMN_BLOCKS, 1);
                        Ok(0)
                    }
                    Err(SourceError::NoColumn(_) | SourceError::WholeDocument) => {
                        let upto = [last.as_slice(), &[0]].concat();
                        let upto = if upto.as_slice() < end { upto } else { end.to_vec() };
                        self.again(from, &upto, *docs)
                    }
                    Err(e) => Err(SqlError::Execution(e.to_string())),
                }
            }
            SqlPiece::Passed { .. } => Ok(0),
        }
    }

    /// Reads `[from, upto)`, a block whose columns lack a field of the statement, as its documents.
    fn again(&mut self, from: &[u8], upto: &[u8], docs: usize) -> Result<usize, SqlError> {
        ROW_BLOCKS.fetch_add(1, Ordering::Relaxed);
        let mut fault = None;
        let mut start = from.to_vec();
        let mut bytes = 0;
        loop {
            let part = {
                let filter = self.filter.as_ref();
                let mut keep = |batch: &[&[u8]]| match filter {
                    Some(f) => f.keep(batch, &mut fault),
                    None => all_of(batch.len()),
                };
                let block = |z: &dyn Zones| may_match(filter, z, &self.stats);
                let ask = ReadAsk {
                    span: (&start, upto),
                    examine: docs.max(1),
                    concern: self.concern,
                    want: None,
                    sent: filter.and_then(StoredFilter::sent),
                };
                self.reader.borrow_mut().read(ask, &mut keep, &block)
            };
            let part = part.map_err(|e| failed(&e))?;
            if let Some(e) = fault.take() {
                return Err(failed(&e));
            }
            self.stats.again.set(self.stats.again.get() + part.examined as u64);
            for piece in &part.pieces {
                if let SqlPiece::Row { stored, .. } = piece {
                    let bson = teseladb_keys::stored::bson(stored).map_err(|e| {
                        SqlError::Execution(format!("a stored document is not BSON: {e:?}"))
                    })?;
                    self.decoder
                        .push_stored_row(bson)
                        .map_err(|e| SqlError::Execution(e.to_string()))?;
                    count(&self.stats.decoded, &DOCUMENTS_DECODED, 1);
                    bytes += bson.len();
                }
            }
            match part.next {
                Some(next) if next.as_slice() < upto => start = next,
                _ => return Ok(bytes),
            }
        }
    }

    /// The batch the decoder gathered, cut to the rows the limit leaves.
    fn batch(&mut self) -> Result<Option<RecordBatch>, SqlError> {
        if self.decoder.rows() == 0 {
            return Ok(None);
        }
        let batch = self.decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
        // The values of the rows and blocks pushed since the last batch, and those `finish` found.
        let mismatched = self.decoder.mismatches() - self.counted;
        self.counted = self.decoder.mismatches();
        self.stats.mismatches.set(self.stats.mismatches.get() + mismatched);
        let (database, collection) =
            self.table.as_ref().map_or(("", ""), |(d, c)| (d.as_str(), c.as_str()));
        count_mismatches(database, collection, mismatched);
        // A scan that reads no field (`count(*)`) still gives its rows, by their count.
        let batch = super::with_rows(&self.schema, batch.columns().to_vec(), batch.num_rows())?;
        let batch = match self.left {
            Some(left) if batch.num_rows() > left => batch.slice(0, left),
            _ => batch,
        };
        if let Some(left) = self.left.as_mut() {
            *left -= batch.num_rows();
        }
        Ok(Some(batch))
    }
}

impl Operator for TableScan {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, env: &StatementEnv) -> Step {
        // The rows this step gathers: a batch, or what the limit leaves.
        let rows = self.left.map_or(env.batch_rows, |left| left.min(env.batch_rows)).max(1);
        while self.left != Some(0) && !self.spans.is_empty() && self.decoder.rows() < rows {
            let examine = rows - self.decoder.rows();
            match self.read_part(examine) {
                Ok((examined, bytes)) => budget.charge(examined, bytes),
                Err(e) => return Step::Failed(e),
            }
            if budget.is_exhausted() {
                break;
            }
        }
        match self.batch() {
            Ok(Some(batch)) => Step::Output(batch),
            Ok(None) if self.left == Some(0) || self.spans.is_empty() => Step::Done,
            Ok(None) => Step::Yield,
            Err(e) => Step::Failed(e),
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "TableScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.stats.blocks_pruned()
    }
}

/// The bits of every document of a batch of `n`.
fn all_of(n: usize) -> u64 {
    match n {
        0 => 0,
        64.. => u64::MAX,
        _ => (1u64 << n) - 1,
    }
}

/// The statement's error for a read that failed with `error`, its code kept.
fn failed(error: &CommandError) -> SqlError {
    SqlError::External(Box::new(teseladb_sqlexec::error::CodedError {
        code: error.code.code,
        name: error.code.name,
        message: error.errmsg.clone(),
        retryable: error.labels.contains(&"RetryableError"),
    }))
}
