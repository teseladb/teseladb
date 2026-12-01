//! The reads of a SQL fragment over a range whose collection released windows to the cold tier (025 FR-064, FR-067,
//! T152-T154): the range's local documents, the local copies of the released ones hidden, then the rows of the files
//! the read takes at its mark ([`teseladb_sql::archive::ArchiveScan`], by byte ranges of the objects: row groups
//! pruned by their statistics and by the read's keys, Bloom filters and the page index under the fragment's dynamic
//! filters), a key in both once, the local one ([`ReleasedUnion`]). The entries a read takes are those of the MQL
//! reads ([`teseladb_wire::archive_reads::Released::visible`]): every entry written to be released, foreign ones
//! included, whose rows were read at or below the statement's mark, so a statement reads what an MQL read of the
//! collection at the same mark reads.
//!
//! Before any file is opened, the files whose manifest entry's least and greatest values rule out the fragment's
//! filter and dynamic filters are left out (`EXPLAIN ANALYZE`: `pruned files`). A sealed object (encryption at rest,
//! or the cluster's archive keys) is read by ranges as well: its seal opens chunk by chunk
//! ([`ArchiveFiles::range`]). The footers, page indexes and Bloom filters read are kept node-wide.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_bson::Document;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_io::peer::KeySpan;
use teseladb_keys::Hlc;
use teseladb_range::archive::Span;
use teseladb_range::read::ReadConcern;
use teseladb_sql::archive::union::{LocalKeys, ReleasedUnion};
use teseladb_sql::archive::{ArchiveScan, ArchiveStatistics, FileRead};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::fragment::FragmentSpec;
use teseladb_sqlexec::operator::{Inputs, IoRequest, IoResult, Operator, StatementEnv, Step};
use teseladb_sqlplan::common::Result;
use teseladb_wire::archive_reads::{Released, Rows};
use teseladb_wire::commands::sql::scan::{Part, ReadAsk, SqlPiece, TableRead};
use teseladb_wire::commands::{Keep, SCAN_BATCH};
use teseladb_wire::error::CommandError;

use crate::archive_reads::{ArchiveFiles, Stored};
use crate::backend::ServerBackend;
use crate::sql_host::from_command;

/// Row groups of released files the fragments of this node read, answered from their statistics and pruned, since
/// the process started.
static GROUPS_READ: AtomicU64 = AtomicU64::new(0);
static GROUPS_ANSWERED: AtomicU64 = AtomicU64::new(0);
static GROUPS_PRUNED: AtomicU64 = AtomicU64::new(0);
static FILES_PRUNED: AtomicU64 = AtomicU64::new(0);
static STATISTICS_LOCAL: AtomicU64 = AtomicU64::new(0);

/// The pieces of SQL fragments over released windows whose local part this process answered from the blocks of
/// its range (025 T240): the documents it sees locally without its hidden copies, beside the files' statistics.
#[must_use]
pub fn local_parts_from_blocks() -> u64 {
    STATISTICS_LOCAL.load(Ordering::Relaxed)
}

/// The archived files the SQL fragments of this process left out by their manifest's bounds without opening them
/// (025 FR-067).
#[must_use]
pub fn archive_files_pruned() -> u64 {
    FILES_PRUNED.load(Ordering::Relaxed)
}

/// The row groups of released files the SQL fragments of this process read, answered from their statistics and
/// left out by pruning (025 FR-067, T240).
#[must_use]
pub fn archive_row_groups() -> (u64, u64, u64) {
    (
        GROUPS_READ.load(Ordering::Relaxed),
        GROUPS_ANSWERED.load(Ordering::Relaxed),
        GROUPS_PRUNED.load(Ordering::Relaxed),
    )
}

/// `a` and `b` together, `None` when they share no key; an empty end is no end.
fn clip(a: &Span, (start, end): (&[u8], &[u8])) -> Option<Span> {
    let from = if a.0.as_slice() >= start { a.0.clone() } else { start.to_vec() };
    let to = match (a.1.is_empty(), end.is_empty()) {
        (true, true) => Vec::new(),
        (true, false) => end.to_vec(),
        (false, true) => a.1.clone(),
        (false, false) => a.1.clone().min(end.to_vec()),
    };
    (to.is_empty() || from < to).then_some((from, to))
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

/// The local side of a read of a range with released windows: what it hides and the keys it notes.
#[derive(Debug, Clone)]
pub(crate) struct LocalSide {
    released: Released,
    /// The keys of the files the read takes: a local document there is noted.
    spans: Vec<Span>,
    keys: LocalKeys,
}

impl LocalSide {
    /// The local documents of `[start, end)`, at most `limit` read, the released ones hidden, noting the keys of
    /// those a file the read takes may hold; and where the span goes on.
    fn read(
        &self,
        backend: &mut ServerBackend,
        span: (&[u8], &[u8], usize),
        concern: ReadConcern,
    ) -> std::result::Result<(Rows, usize, Option<Vec<u8>>), CommandError> {
        let (rows, examined, next) = backend.sql_local_side(&self.released, span, concern)?;
        let mut keys = self.keys.borrow_mut();
        keys.extend(
            rows.iter()
                .filter(|(k, _)| self.spans.iter().any(|s| inside(s, k)))
                .map(|(k, _)| k.clone()),
        );
        Ok((rows, examined, next))
    }
}

/// The files a fragment's piece reads beside its range, and the local side that goes with them.
#[derive(Clone)]
pub(crate) struct ArchivePlan {
    side: LocalSide,
    files: Vec<FileRead>,
    store: Arc<ArchiveFiles>,
    /// Each file's object in the store, by its name: its bytes (a sealed object is longer than its file) and checksum.
    stored: Vec<(String, Stored)>,
    /// The files the read takes that `prefilter` ruled out by their manifest's bounds, unopened.
    pruned: u64,
}

/// The manifest of the collection of `spec`, from this node's catalogue.
fn manifest_of(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
) -> Option<teseladb_meta::archive::ArchiveState> {
    use teseladb_wire::commands::Backend;
    let (db, coll) = spec.scan.collection.split_once('.')?;
    let ns = teseladb_meta::catalog::Namespace { db: db.to_owned(), coll: coll.to_owned() };
    let entry = backend.collection(&ns).ok()??;
    backend.archive_state(entry.id)
}

/// What a fragment of `spec` reading `span` with `backend`, at the mark `backend` reads at, takes from the files of
/// its collection's released windows; `None` when it takes none. A file whose manifest entry's least and greatest
/// values rule out `prefilter` (the fragment's filter and dynamic filters on the documents) is not opened (025
/// FR-067, [`teseladb_sql::archive::prune`]). A sealed object is read by ranges too, chunk by chunk
/// ([`ArchiveFiles::range`]).
///
/// # Errors
///
/// The collection's options do not read; the store does not answer or a seal does not open.
pub(crate) fn archive_plan(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    span: &KeySpan,
    prefilter: Option<&Document>,
) -> Result<Option<ArchivePlan>> {
    if !spec.archive {
        return Ok(None);
    }
    let Some(released) = backend.sql_released(&span.start).map_err(from_command)? else {
        return Ok(None);
    };
    let Some(store) = backend.routes().archive_files() else { return Ok(None) };
    let manifest = match prefilter {
        Some(_) => manifest_of(backend, spec),
        None => None,
    };
    let read: Option<Hlc> = backend.sql_read_mark();
    let mut files: Vec<FileRead> = Vec::new();
    let mut stored: Vec<(String, Stored)> = Vec::new();
    let mut taken: Vec<(Span, (i64, i64))> = Vec::new();
    let mut pruned = 0;
    for f in released.visible(read) {
        let Some(keys) = clip(&f.span, (&span.start, &span.end)) else { continue };
        // Two entries of one window (a job that ran twice) hold the same rows: the first is read.
        if taken.iter().any(|(s, w)| *s == f.span && *w == f.window) {
            continue;
        }
        taken.push((f.span.clone(), f.window));
        let entry = manifest.as_ref().and_then(|m| m.entry_by_object(&f.object));
        if let (Some(filter), Some(entry)) = (prefilter, entry) {
            let bounds = teseladb_sql::archive::Bounds::from_entry(&entry.min, &entry.max);
            if !teseladb_sql::archive::prune(filter, &bounds) {
                pruned += 1;
                continue;
            }
        }
        let version = Stored::of(f);
        let bytes = store.plain_len(&f.object, version).map_err(from_command)?;
        stored.push((f.object.clone(), version));
        files.push(FileRead {
            entry: entry.map_or(0, |e| e.id),
            object: f.object.clone(),
            keys,
            window: f.window,
            file_mark: f.mark,
            schema_version: 0,
            bytes,
            rows: Some(f.rows),
            checksum: Some(f.checksum),
        });
    }
    if files.is_empty() && pruned == 0 {
        return Ok(None);
    }
    let spans = files.iter().map(|f| f.keys.clone()).collect();
    let side = LocalSide { released, spans, keys: Rc::new(RefCell::new(Vec::new())) };
    Ok(Some(ArchivePlan { side, files, store, stored, pruned }))
}

impl ArchivePlan {
    /// The reader of the local documents of `[start, end)` this plan's local side gives, as a statement's table
    /// read.
    pub(crate) fn local_read(&self, backend: ServerBackend) -> LocalRead {
        LocalRead { backend, side: self.side.clone() }
    }

    /// The reader of the local documents of a fragment that reads no column (a `count(*)`): batches of their rows.
    pub(crate) fn local_count(
        &self,
        backend: ServerBackend,
        schema: SchemaRef,
        span: &KeySpan,
        rows: usize,
    ) -> LocalCount {
        LocalCount {
            backend,
            side: self.side.clone(),
            schema,
            next: Some(span.start.clone()),
            end: span.end.clone(),
            rows: rows.max(1),
        }
    }

    /// `local`, the plan's local side read with the batches of `schema`, then the plan's files for the same
    /// columns, pruned by `prefilter`, without the keys the local side gave; with `statistics`, the row groups the
    /// read takes whole are answered from their statistics (025 T240).
    pub(crate) fn union(
        self,
        local: Box<dyn Operator>,
        schema: &SchemaRef,
        prefilter: Option<Document>,
        statistics: Option<ArchiveStatistics>,
    ) -> Box<dyn Operator> {
        let mut archive = ArchiveScan::new(self.files, Rc::clone(schema), None, prefilter);
        if let Some(statistics) = statistics {
            archive = archive.with_statistics(statistics);
        }
        let union = ReleasedUnion::new(local, Rc::clone(&self.side.keys), archive);
        Box::new(ArchiveFetch {
            union,
            inputs: Inputs::new(0),
            store: self.store,
            stored: self.stored,
            files_pruned: self.pruned,
            counted: false,
        })
    }
}

/// `rows` rows of `schema`, which has no column, in batches of at most `batch_rows` rows (at least one); none for no
/// row. `None` when a batch does not make.
fn rows_without_columns(
    schema: &SchemaRef,
    rows: usize,
    batch_rows: usize,
) -> Option<Vec<teseladb_columns::record_batch::RecordBatch>> {
    let most = batch_rows.max(1);
    let batch = |n: usize| {
        let options =
            teseladb_columns::record_batch::RecordBatchOptions::new().with_row_count(Some(n));
        teseladb_columns::record_batch::RecordBatch::try_new_with_options(
            Rc::clone(schema),
            Vec::new(),
            &options,
        )
        .ok()
    };
    (0..rows.div_ceil(most)).map(|i| batch(most.min(rows - i * most))).collect()
}

impl ArchivePlan {
    /// The windows the read's files stand for, as the local side hides them, and the rule's field they are by.
    fn hidden(&self, read: Hlc) -> (String, Vec<teseladb_range::view::HiddenWindow>) {
        let released = &self.side.released;
        let rule = match released.bucketed {
            true => format!("control.max.{}", released.field),
            false => released.field.clone(),
        };
        let windows = released
            .visible(Some(read))
            .map(|f| teseladb_range::view::HiddenWindow {
                span: f.span.clone(),
                low: f.window.0,
                high: f.window.1,
            })
            .collect();
        (rule, windows)
    }

    /// The local part of a piece of a fragment that gives only a count, or only `min` and `max` of the columns of
    /// `schema`, from the blocks of its range (025 T240, `RangeView::visible_at`): the batches that stand for it
    /// under the fragment's partial aggregate (its rows without columns, or each column's least and greatest value),
    /// and the spans its keys lie between. The rows of a count come in batches of at most `batch_rows` rows, as
    /// every batch of the statement (`sqlBatchRows`, FR-029). `None`: the local part is read.
    pub(crate) fn local_statistics(
        &self,
        backend: &mut ServerBackend,
        span: &KeySpan,
        schema: &SchemaRef,
        batch_rows: usize,
    ) -> Option<(Vec<teseladb_columns::record_batch::RecordBatch>, Vec<(Vec<u8>, Vec<u8>)>)> {
        let read = backend.sql_read_mark()?;
        let (rule, hidden) = self.hidden(read);
        let keys = (span.start.as_slice(), span.end.as_slice());
        let ask = (rule.as_str(), hidden.as_slice());
        if schema.fields().is_empty() {
            let seen = backend.range_visible_at(keys, ask, None, read)?;
            let docs = usize::try_from(seen.docs).ok()?;
            return Some((rows_without_columns(schema, docs, batch_rows)?, seen.keys));
        }
        let mut columns: Vec<teseladb_columns::array::ArrayRef> = Vec::new();
        let mut spans = None;
        for field in schema.fields() {
            let seen = backend.range_visible_at(keys, ask, Some(field.name()), read)?;
            let (lo, hi) = teseladb_sql::source::bounds::min_max(field.data_type(), &seen.bounds?)?;
            columns.push(teseladb_columns::compute::concat(&[&*lo, &*hi]).ok()?);
            spans.get_or_insert(seen.keys);
        }
        let batch =
            teseladb_columns::record_batch::RecordBatch::try_new(Rc::clone(schema), columns)
                .ok()?;
        Some((vec![batch], spans.unwrap_or_default()))
    }

    /// The piece answered from statistics on both sides (025 T240): the local part as `local` (from
    /// [`ArchivePlan::local_statistics`], whose keys lie between `spans`), then the files with their row groups
    /// taken whole answered from their statistics, once a check of their footers found no row group the read takes
    /// that may hold a key of the local part; when one may, the piece is read by `fallback` instead (the plan's
    /// [`ArchivePlan::union`]). The footers the check reads are kept by the node: the files' scan does not read them
    /// again.
    pub(crate) fn statistics_first(
        self,
        (local, spans): (Vec<teseladb_columns::record_batch::RecordBatch>, Vec<(Vec<u8>, Vec<u8>)>),
        schema: &SchemaRef,
        statistics: ArchiveStatistics,
        fallback: Box<dyn Operator>,
    ) -> Box<dyn Operator> {
        let blocked = Rc::new(std::cell::Cell::new(false));
        let nothing = || -> Box<dyn Operator> {
            Box::new(teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), Vec::new()))
        };
        let check = ArchiveScan::new(self.files.clone(), Rc::clone(schema), None, None)
            .with_local_spans(spans.clone())
            .check_only(Rc::clone(&blocked));
        let keys: LocalKeys = Rc::new(RefCell::new(Vec::new()));
        // The check prunes the same row groups the piece then prunes again: only the piece's are counted.
        let check = self.fetch(ReleasedUnion::new(nothing(), Rc::clone(&keys), check), None);
        let scan = ArchiveScan::new(self.files.clone(), Rc::clone(schema), None, None)
            .with_statistics(statistics)
            .with_local_spans(spans);
        let source = teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), local);
        let answered =
            self.fetch(ReleasedUnion::new(Box::new(source), keys, scan), Some(self.pruned));
        Box::new(StatisticsFirst {
            check,
            blocked,
            answered: Some(answered),
            fallback: Some(fallback),
            running: None,
        })
    }

    /// `union` with its files' reads answered from the plan's store; its row groups and `files_pruned` are added to
    /// the process's counters ([`archive_row_groups`], [`archive_files_pruned`]), none when `files_pruned` is `None`.
    fn fetch(&self, union: ReleasedUnion, files_pruned: Option<u64>) -> Box<dyn Operator> {
        Box::new(self.archive_fetch(union, files_pruned))
    }

    fn archive_fetch(&self, union: ReleasedUnion, files_pruned: Option<u64>) -> ArchiveFetch {
        ArchiveFetch {
            union,
            inputs: Inputs::new(0),
            store: Arc::clone(&self.store),
            stored: self.stored.clone(),
            files_pruned: files_pruned.unwrap_or(0),
            counted: files_pruned.is_none(),
        }
    }
}

/// [`ArchivePlan::statistics_first`]: a check of the files' footers, then the piece answered from statistics, or
/// read when the check found a row group that may hold a local key.
struct StatisticsFirst {
    check: Box<dyn Operator>,
    blocked: Rc<std::cell::Cell<bool>>,
    answered: Option<Box<dyn Operator>>,
    fallback: Option<Box<dyn Operator>>,
    running: Option<Box<dyn Operator>>,
}

impl std::fmt::Debug for StatisticsFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatisticsFirst")
            .field("blocked", &self.blocked.get())
            .finish_non_exhaustive()
    }
}

impl Operator for StatisticsFirst {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if self.running.is_none() {
            match self.check.step(budget, input, env) {
                Step::Done => {
                    self.running = match self.blocked.get() {
                        true => self.fallback.take(),
                        false => {
                            STATISTICS_LOCAL.fetch_add(1, Ordering::Relaxed);
                            self.answered.take()
                        }
                    };
                    return Step::Yield;
                }
                // The check gives no row.
                Step::Output(_) => return Step::Yield,
                other => return other,
            }
        }
        match self.running.as_mut() {
            Some(running) => running.step(budget, input, env),
            None => Step::Done,
        }
    }

    fn schema(&self) -> SchemaRef {
        self.check.schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.running.as_ref().map_or(0, |r| r.blocks_pruned())
    }

    fn files_pruned(&self) -> u64 {
        self.running.as_ref().map_or(0, |r| r.files_pruned())
    }
}

/// The local side of a read as a statement's table read: its documents, after the scan's filter.
pub(crate) struct LocalRead {
    backend: ServerBackend,
    side: LocalSide,
}

impl std::fmt::Debug for LocalRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalRead").finish_non_exhaustive()
    }
}

impl TableRead for LocalRead {
    fn read(
        &mut self,
        ask: ReadAsk<'_>,
        keep: &mut Keep<'_>,
        _block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
    ) -> std::result::Result<Part, CommandError> {
        let (start, end) = ask.span;
        let (rows, examined, next) =
            self.side.read(&mut self.backend, (start, end, ask.examine), ask.concern)?;
        let mut pieces = Vec::with_capacity(rows.len());
        for chunk in rows.chunks(SCAN_BATCH) {
            let docs: Vec<&[u8]> = chunk.iter().map(|(_, d)| d.as_slice()).collect();
            let kept = keep(&docs);
            for (at, (key, stored)) in chunk.iter().enumerate() {
                if (kept >> at) & 1 == 1 {
                    pieces.push(SqlPiece::Row { key: key.clone(), stored: stored.clone() });
                }
            }
        }
        Ok(Part { pieces, examined, next })
    }
}

/// The local side of a read of no column: batches of as many rows as it gives, without columns.
pub(crate) struct LocalCount {
    backend: ServerBackend,
    side: LocalSide,
    schema: SchemaRef,
    next: Option<Vec<u8>>,
    end: Vec<u8>,
    rows: usize,
}

impl std::fmt::Debug for LocalCount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCount").field("rows", &self.rows).finish_non_exhaustive()
    }
}

impl Operator for LocalCount {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        let Some(from) = self.next.take() else { return Step::Done };
        let read =
            self.side.read(&mut self.backend, (&from, &self.end, self.rows), ReadConcern::Local);
        let (rows, examined, next) = match read {
            Ok(read) => read,
            Err(error) => return Step::Failed(from_command(error)),
        };
        self.next = next;
        budget.charge(examined, rows.iter().map(|(k, d)| k.len() + d.len()).sum());
        if rows.is_empty() {
            return match self.next {
                Some(_) => Step::Yield,
                None => Step::Done,
            };
        }
        let options = teseladb_columns::record_batch::RecordBatchOptions::new()
            .with_row_count(Some(rows.len()));
        match teseladb_columns::record_batch::RecordBatch::try_new_with_options(
            Rc::clone(&self.schema),
            Vec::new(),
            &options,
        ) {
            Ok(batch) => Step::Output(batch),
            Err(error) => Step::Failed(error.into()),
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }
}

/// A [`ReleasedUnion`] whose reads of the files go to the node's archive store on the calling thread, as the MQL
/// reads of released windows do: the store's errors are the MQL reads' (`HostUnreachable`, 6, when it does not
/// answer; `DataCorruptionDetected`, 347, when it lost an object).
struct ArchiveFetch {
    union: ReleasedUnion,
    inputs: Inputs,
    store: Arc<ArchiveFiles>,
    /// Each object in the store, by name: its bytes and checksum.
    stored: Vec<(String, Stored)>,
    /// The files ruled out by their manifest's bounds before any was opened.
    files_pruned: u64,
    /// Whether its row groups were added to [`archive_row_groups`].
    counted: bool,
}

impl std::fmt::Debug for ArchiveFetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveFetch").field("union", &self.union).finish_non_exhaustive()
    }
}

impl ArchiveFetch {
    fn count(&mut self) {
        if self.counted {
            return;
        }
        self.counted = true;
        let stats = self.union.archive_stats();
        GROUPS_READ.fetch_add(stats.row_groups_read as u64, Ordering::Relaxed);
        GROUPS_ANSWERED.fetch_add(stats.row_groups_answered as u64, Ordering::Relaxed);
        let pruned = stats.row_groups_pruned + stats.row_groups_bloom;
        GROUPS_PRUNED.fetch_add(pruned as u64, Ordering::Relaxed);
        FILES_PRUNED.fetch_add(self.files_pruned, Ordering::Relaxed);
    }
}

impl Operator for ArchiveFetch {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, env: &StatementEnv) -> Step {
        // Neither side has inputs; the files' reads are answered here, on this thread.
        loop {
            match self.union.step(budget, &mut self.inputs, env) {
                Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, metadata }) => {
                    let stored = self.stored.iter().find(|(o, _)| **o == *file).map(|(_, n)| *n);
                    let Some(stored) = stored else {
                        return Step::Failed(teseladb_sqlexec::error::internal(format!(
                            "a read of {file}, which the fragment does not take"
                        )));
                    };
                    match self.store.range(&file, (offset, len), stored, metadata) {
                        Ok(bytes) => self.inputs.complete_io(IoResult::Bytes(bytes)),
                        Err(error) => return Step::Failed(from_command(error)),
                    }
                    if budget.is_exhausted() {
                        return Step::Yield;
                    }
                }
                Step::Done => {
                    self.count();
                    return Step::Done;
                }
                other => return other,
            }
        }
    }

    fn schema(&self) -> SchemaRef {
        self.union.schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.union.blocks_pruned()
    }

    fn files_pruned(&self) -> u64 {
        self.files_pruned
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn span(start: &[u8], end: &[u8]) -> Span {
        (start.to_vec(), end.to_vec())
    }

    /// `a` clipped to the range `[start, end)`.
    fn within(a: &Span, start: &[u8], end: &[u8]) -> Option<Span> {
        clip(a, (start, end))
    }

    #[test]
    fn a_span_clipped_to_a_range_keeps_the_keys_both_hold() {
        assert_eq!(within(&span(b"a", b"m"), b"c", b"z"), Some(span(b"c", b"m")));
        assert_eq!(within(&span(b"d", b"f"), b"a", b"z"), Some(span(b"d", b"f")));
    }

    #[test]
    fn open_ends_take_the_other_s_end_or_stay_open() {
        assert_eq!(within(&span(b"a", b""), b"c", b""), Some(span(b"c", b"")));
        assert_eq!(within(&span(b"a", b""), b"c", b"k"), Some(span(b"c", b"k")));
        assert_eq!(within(&span(b"a", b"k"), b"c", b""), Some(span(b"c", b"k")));
    }

    #[test]
    fn spans_that_share_no_key_or_only_touch_give_none() {
        assert_eq!(within(&span(b"a", b"c"), b"d", b"z"), None);
        assert_eq!(within(&span(b"a", b"c"), b"c", b"z"), None, "an end is not in its span");
        assert_eq!(within(&span(b"x", b""), b"a", b"c"), None);
    }

    #[test]
    fn a_key_is_inside_from_the_start_up_to_but_not_at_the_end() {
        let s = span(b"c", b"f");
        assert!(inside(&s, b"c"));
        assert!(inside(&s, b"e\xff"));
        assert!(!inside(&s, b"f"));
        assert!(!inside(&s, b"b"));
        let open = span(b"c", b"");
        assert!(inside(&open, b"\xff\xff"), "an empty end is no end");
        assert!(!inside(&open, b"a"));
    }

    fn plan() -> ArchivePlan {
        let released = Released { field: "t".into(), bucketed: false, files: Vec::new() };
        ArchivePlan {
            side: LocalSide {
                released,
                spans: Vec::new(),
                keys: Rc::new(RefCell::new(Vec::new())),
            },
            files: Vec::new(),
            store: Arc::new(ArchiveFiles::new(crate::archive_job::ArchiveConfig::default())),
            stored: Vec::new(),
            pruned: 3,
        }
    }

    fn union(schema: &SchemaRef) -> ReleasedUnion {
        let local = teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), Vec::new());
        let scan = ArchiveScan::new(Vec::new(), Rc::clone(schema), None, None);
        ReleasedUnion::new(Box::new(local), Rc::new(RefCell::new(Vec::new())), scan)
    }

    /// The rows that stand for a local count come in batches of at most the statement's rows (FR-029).
    #[test]
    fn the_rows_of_a_local_count_come_in_batches_of_at_most_the_statements_rows() {
        let schema: SchemaRef = Rc::new(teseladb_columns::datatypes::Schema::empty());

        let batches = rows_without_columns(&schema, 2_500, 1_024).expect("batches");

        let sizes: Vec<usize> = batches.iter().map(|b| b.num_rows()).collect();
        assert_eq!(sizes, vec![1_024, 1_024, 452]);
        assert!(rows_without_columns(&schema, 0, 1_024).expect("none").is_empty());
        assert_eq!(rows_without_columns(&schema, 3, 0).expect("batches").len(), 3);
    }

    /// The check of the footers that comes before a piece answered from statistics prunes the same row groups the
    /// piece prunes again: only the piece adds its row groups and its files to the process's counters.
    #[test]
    fn the_check_of_the_footers_adds_nothing_to_the_counters_and_the_piece_adds_its_own() {
        let plan = plan();
        let schema: SchemaRef = Rc::new(teseladb_columns::datatypes::Schema::empty());

        let check = plan.archive_fetch(union(&schema), None);
        let piece = plan.archive_fetch(union(&schema), Some(plan.pruned));

        assert!(check.counted, "the check is never counted");
        assert_eq!(check.files_pruned, 0);
        assert!(!piece.counted, "the piece is counted once it ends");
        assert_eq!(piece.files_pruned, 3);
    }
}
