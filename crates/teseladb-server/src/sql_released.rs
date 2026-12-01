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
use teseladb_sql::archive::union::ReleasedUnion;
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

/// What the local part answers from its column blocks: the batches that stand for its count and bounds, and the key
/// spans its documents lie between.
type LocalStatistics = (Vec<teseladb_columns::record_batch::RecordBatch>, Vec<(Vec<u8>, Vec<u8>)>);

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

/// The local documents a probe of the files' rows reads at a time.
const PROBE_ROWS: usize = 1_024;

/// The backend a plan's local side reads with, shared with the probe of its files' scan, which reads after it.
type SharedBackend = Rc<RefCell<ServerBackend>>;

/// The local side of a read of a range with released windows: what it hides.
#[derive(Debug, Clone)]
pub(crate) struct LocalSide {
    released: Released,
}

impl LocalSide {
    /// The local documents of `[start, end)`, at most `limit` read, the released ones hidden; and where the span
    /// goes on.
    fn read(
        &self,
        backend: &SharedBackend,
        span: (&[u8], &[u8], usize),
        concern: ReadConcern,
    ) -> std::result::Result<(Rows, usize, Option<Vec<u8>>), CommandError> {
        backend.borrow_mut().sql_local_side(&self.released, span, concern)
    }
}

/// The local side as the scan of the files asks it, in key order, which keys it gives (security review R54): each
/// question reads the local documents between the keys asked, a chunk of [`PROBE_ROWS`] at a time, skipping ahead to
/// the next key asked; nothing is held between two questions.
#[derive(Debug)]
struct BackendProbe {
    backend: SharedBackend,
    side: LocalSide,
}

impl BackendProbe {
    /// The keys of the local documents the side gives from `from` until `end` (excluded), a chunk at a time, each
    /// given to `seen` in order until it answers `false`, with where the next chunk would start.
    fn walk(
        &self,
        mut from: Vec<u8>,
        end: &[u8],
        seen: &mut dyn FnMut(&[u8]) -> Option<Vec<u8>>,
    ) -> Result<()> {
        loop {
            let (rows, _, next) = self
                .side
                .read(&self.backend, (&from, end, PROBE_ROWS), ReadConcern::Local)
                .map_err(from_command)?;
            let mut skip_to: Option<Vec<u8>> = None;
            for (key, _) in &rows {
                match seen(key) {
                    Some(target) => skip_to = Some(target),
                    None => return Ok(()),
                }
            }
            let Some(next) = next else { return Ok(()) };
            // On from where the chunk ended, or from the next key asked when that is further.
            from = match skip_to {
                Some(target) if target > next => target,
                _ => next,
            };
        }
    }
}

impl teseladb_sql::archive::union::LocalProbe for BackendProbe {
    fn holds(&mut self, keys: &[&[u8]]) -> Result<Vec<bool>> {
        let mut found = vec![false; keys.len()];
        let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return Ok(found) };
        let end = [*last, &[0_u8][..]].concat();
        let mut at = 0;
        self.walk(first.to_vec(), &end, &mut |key| {
            while at < keys.len() && keys[at] < key {
                at += 1;
            }
            if at < keys.len() && keys[at] == key {
                found[at] = true;
                at += 1;
            }
            // Past the last key asked: done; else on from the next one.
            keys.get(at).map(|next| next.to_vec())
        })?;
        Ok(found)
    }

    fn holds_between(&mut self, low: &[u8], high: &[u8]) -> Result<bool> {
        let end = [high, &[0_u8][..]].concat();
        let mut any = false;
        self.walk(low.to_vec(), &end, &mut |_| {
            any = true;
            None
        })?;
        Ok(any)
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
    /// The backend of its local side once [`ArchivePlan::local_read`] or [`ArchivePlan::local_count`] made it: the
    /// probe of the files' scan reads with it after the local side.
    backend: Option<SharedBackend>,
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
        let version = crate::archive_reads::stored_of(f);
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
    let side = LocalSide { released };
    Ok(Some(ArchivePlan { side, files, store, stored, pruned, backend: None }))
}

impl ArchivePlan {
    /// The reader of the local documents of `[start, end)` this plan's local side gives, as a statement's table
    /// read. The plan keeps `backend` for the probe of its files.
    pub(crate) fn local_read(&mut self, backend: ServerBackend) -> LocalRead {
        let backend = Rc::new(RefCell::new(backend));
        self.backend = Some(Rc::clone(&backend));
        LocalRead { backend, side: self.side.clone() }
    }

    /// The reader of the local documents of a fragment that reads no column (a `count(*)`): batches of their rows.
    /// The plan keeps `backend` for the probe of its files.
    pub(crate) fn local_count(
        &mut self,
        backend: ServerBackend,
        schema: SchemaRef,
        span: &KeySpan,
        rows: usize,
    ) -> LocalCount {
        let backend = Rc::new(RefCell::new(backend));
        self.backend = Some(Rc::clone(&backend));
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
        // The files' rows are merged in key order with the local side, which the probe reads after it: no key of it
        // is held (security review R54). Without the local side's backend no row of a file could be told apart from
        // a local one: the read fails rather than give a key twice.
        let Some(backend) = self.backend else {
            let missing =
                teseladb_sqlexec::error::internal("the files of a read without its local side");
            return Box::new(Failing { schema: Rc::clone(schema), error: Some(missing) });
        };
        let probe = BackendProbe { backend, side: self.side.clone() };
        let archive = archive.with_local_probe(Box::new(probe));
        let union = ReleasedUnion::new(local, archive);
        Box::new(ArchiveFetch {
            union,
            inputs: Inputs::new(0),
            store: self.store as Arc<dyn RangeSource>,
            stored: self.stored,
            files_pruned: self.pruned,
            counted: false,
            pending: None,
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
    ) -> Option<LocalStatistics> {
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
        // The check prunes the same row groups the piece then prunes again: only the piece's are counted.
        let check = self.fetch(ReleasedUnion::new(nothing(), check), None);
        let scan = ArchiveScan::new(self.files.clone(), Rc::clone(schema), None, None)
            .with_statistics(statistics)
            .with_local_spans(spans);
        let source = teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), local);
        let answered = self.fetch(ReleasedUnion::new(Box::new(source), scan), Some(self.pruned));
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
            store: Arc::clone(&self.store) as Arc<dyn RangeSource>,
            stored: self.stored.clone(),
            files_pruned: files_pruned.unwrap_or(0),
            counted: files_pruned.is_none(),
            pending: None,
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

/// An operator that fails with its error at its first step.
#[derive(Debug)]
struct Failing {
    schema: SchemaRef,
    error: Option<teseladb_sqlplan::common::SqlError>,
}

impl Operator for Failing {
    fn step(&mut self, _budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        match self.error.take() {
            Some(error) => Step::Failed(error),
            None => Step::Done,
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

/// The local side of a read as a statement's table read: its documents, after the scan's filter.
pub(crate) struct LocalRead {
    backend: SharedBackend,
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
            self.side.read(&self.backend, (start, end, ask.examine), ask.concern)?;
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
    backend: SharedBackend,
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
        let read = self.side.read(&self.backend, (&from, &self.end, self.rows), ReadConcern::Local);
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

/// A [`ReleasedUnion`] whose reads of the files go to the node's archive store, as the MQL reads of released windows
/// do: off the core, the fragment's engine thread parked meanwhile, on a store of the node's pool
/// ([`ArchiveFiles::range`]); the store's errors are the MQL reads' (`HostUnreachable`, 6, when it does not answer;
/// `DataCorruptionDetected`, 347, when it lost an object).
struct ArchiveFetch {
    union: ReleasedUnion,
    inputs: Inputs,
    store: Arc<dyn RangeSource>,
    /// Each object in the store, by name: its bytes and checksum.
    stored: Vec<(String, Stored)>,
    /// The files ruled out by their manifest's bounds before any was opened.
    files_pruned: u64,
    /// Whether its row groups were added to [`archive_row_groups`].
    counted: bool,
    /// A read handed off by a task of a shard that is not an engine thread (it cannot park): the fragment yields
    /// until it resolves on the shard, which runs its other work meanwhile.
    pending: Option<teseladb::engine::core::future::Future<ReadAnswer>>,
}

/// What a read of the store handed off gives.
type ReadAnswer = std::result::Result<Vec<u8>, CommandError>;

/// Where an [`ArchiveFetch`] reads the byte ranges of the files: the node's store ([`ArchiveFiles`]), or a store of
/// the tests (a slow one).
trait RangeSource: Send + Sync {
    /// `len` bytes of the plain file of `object` from `offset`, as [`ArchiveFiles::range`] gives them.
    fn range(&self, object: &str, at: (u64, u32), version: Stored, metadata: bool) -> ReadAnswer;
}

impl RangeSource for ArchiveFiles {
    fn range(&self, object: &str, at: (u64, u32), version: Stored, metadata: bool) -> ReadAnswer {
        ArchiveFiles::range(self, object, at, version, metadata)
    }
}

/// Whether the caller is a task of a shard that is not an engine thread: it cannot park while the store answers, so
/// it hands the read off and polls for it between its steps.
fn on_shard_task() -> bool {
    use teseladb_io::engine::wait;
    wait::this_shard().is_some() && !wait::in_engine_thread()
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
        // A read handed off: its answer once it came, else the shard's other work goes first.
        if let Some(pending) = self.pending.take() {
            if !pending.available() {
                self.pending = Some(pending);
                return Step::Yield;
            }
            match pending.get() {
                Ok(Ok(bytes)) => self.inputs.complete_io(IoResult::Bytes(bytes)),
                Ok(Err(error)) => return Step::Failed(from_command(error)),
                Err(e) => {
                    let failed = format!("a read of the archive handed off failed: {e:?}");
                    return Step::Failed(teseladb_sqlexec::error::internal(failed));
                }
            }
        }
        // Neither side has inputs; the files' reads are answered here.
        loop {
            match self.union.step(budget, &mut self.inputs, env) {
                Step::NeedIo(IoRequest::ArchiveRead { file, offset, len, metadata }) => {
                    let stored = self.stored.iter().find(|(o, _)| **o == *file).map(|(_, n)| *n);
                    let Some(stored) = stored else {
                        return Step::Failed(teseladb_sqlexec::error::internal(format!(
                            "a read of {file}, which the fragment does not take"
                        )));
                    };
                    // A task of a shard cannot park: the read goes to a thread that is not a shard and resolves on
                    // this shard, and the step yields until it did (security review R54).
                    if on_shard_task() {
                        let (store, file) = (Arc::clone(&self.store), file.to_string());
                        self.pending = Some(teseladb_io::engine::blocking::offload(move || {
                            store.range(&file, (offset, len), stored, metadata)
                        }));
                        return Step::Yield;
                    }
                    // An engine thread parks in the read, which runs off the core; a thread that is not a shard reads.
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

    fn plan() -> ArchivePlan {
        let released = Released { field: "t".into(), bucketed: false, files: Vec::new() };
        ArchivePlan {
            side: LocalSide { released },
            files: Vec::new(),
            store: ArchiveFiles::new(crate::archive_job::ArchiveConfig::default()),
            stored: Vec::new(),
            pruned: 3,
            backend: None,
        }
    }

    fn union(schema: &SchemaRef) -> ReleasedUnion {
        let local = teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), Vec::new());
        let scan = ArchiveScan::new(Vec::new(), Rc::clone(schema), None, None);
        ReleasedUnion::new(Box::new(local), scan)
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

    /// A store that answers each range after `delay`, from the bytes of one file.
    struct Delayed {
        bytes: Vec<u8>,
        delay: std::time::Duration,
    }

    impl RangeSource for Delayed {
        fn range(
            &self,
            _object: &str,
            (offset, len): (u64, u32),
            _: Stored,
            _: bool,
        ) -> ReadAnswer {
            std::thread::sleep(self.delay);
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(self.bytes.len());
            let end = start.saturating_add(len as usize).min(self.bytes.len());
            Ok(self.bytes[start..end].to_vec())
        }
    }

    /// A file of `n` documents `{_id: i}` (keys `k·i`) and the schema of its table.
    fn written(n: i32) -> teseladb_sql::archive::file::WrittenFile {
        use teseladb_sql::archive::file::{ArchiveRow, FileHeader, FileLayout, write_file};
        let rows = (0..n)
            .map(|i| ArchiveRow {
                key: vec![b'k', u8::try_from(i).unwrap_or(u8::MAX)],
                doc: Document::new()
                    .with("_id", teseladb_bson::Value::Int32(i))
                    .to_bytes()
                    .unwrap(),
            })
            .collect();
        let header = FileHeader {
            mark: Hlc { physical: 1, logical: 0 },
            span: (b"k".to_vec(), Vec::new()),
            collection: 1,
            schema_version: 0,
            field: "at".into(),
        };
        write_file(&table(), &header, rows, FileLayout::default()).unwrap()
    }

    /// The table of [`written`]'s files: the sampled table without fields, every column nullable.
    fn table() -> SchemaRef {
        use teseladb_sql::schema::{Source, SqlSchema};
        let sampled = SqlSchema::new(Vec::new(), Source::Sampled).table_schema();
        let fields: Vec<teseladb_columns::datatypes::Field> =
            sampled.fields().iter().map(|f| f.as_ref().clone().with_nullable(true)).collect();
        Rc::new(teseladb_columns::datatypes::Schema::new(fields))
    }

    /// Security review R54: a scan of a released file driven by a task of a shard that is not an engine thread (a
    /// coroutine of the shard, as the statements' driver runs them) hands each read of a slow store off and yields
    /// until it came: the shard runs other work posted to it meanwhile, and the scan gives every row of the file.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_scan_on_a_shards_task_hands_its_reads_of_a_slow_store_off() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use teseladb::engine::core::coroutine::make_coroutine;
        use teseladb::engine::core::future::ExceptionPtr;
        use teseladb::engine::core::reactor::internal_misc::run_in_background;
        use teseladb::engine::coroutine::maybe_yield::maybe_yield;
        use teseladb_io::engine::wait;

        const DELAY: Duration = Duration::from_millis(200);
        const LIMIT: Duration = Duration::from_secs(60);
        let _engine = crate::outbound::test_engine::scoped();
        let file = written(40);
        let (bytes, rows, checksum) = (file.bytes.clone(), file.rows, file.checksum);
        let (tx, done) = mpsc::sync_channel(1);
        let posted = wait::post(
            0,
            Box::new(move || {
                let len = bytes.len() as u64;
                let read = FileRead {
                    entry: 0,
                    object: "f".into(),
                    keys: (b"k".to_vec(), Vec::new()),
                    window: (0, 1),
                    file_mark: Hlc { physical: 1, logical: 0 },
                    schema_version: 0,
                    bytes: len,
                    rows: Some(rows),
                    checksum: Some(checksum),
                };
                let schema = table();
                let local =
                    teseladb_sqlexec::source::BatchSource::new(Rc::clone(&schema), Vec::new());
                let scan = ArchiveScan::new(vec![read], Rc::clone(&schema), None, None);
                let mut fetch = ArchiveFetch {
                    union: ReleasedUnion::new(Box::new(local), scan),
                    inputs: Inputs::new(0),
                    store: Arc::new(Delayed { bytes, delay: DELAY }),
                    stored: vec![("f".into(), Stored { bytes: len, checksum })],
                    files_pruned: 0,
                    // Not added to the process's counters.
                    counted: true,
                    pending: None,
                };
                run_in_background(make_coroutine(async move {
                    let on_task = on_shard_task();
                    let env = StatementEnv::new(
                        0,
                        0,
                        teseladb_columns::account::MemoryAccount::new(usize::MAX),
                    );
                    let mut inputs = Inputs::new(0);
                    let (mut given, mut yields) = (0_usize, 0_usize);
                    let failed = loop {
                        let mut budget = Budget::new(1 << 20);
                        match fetch.step(&mut budget, &mut inputs, &env) {
                            Step::Output(batch) => given += batch.num_rows(),
                            Step::Done => break None,
                            Step::Yield => {
                                yields += 1;
                                maybe_yield().await;
                            }
                            Step::Failed(e) => break Some(e.to_string()),
                            _ => break Some("a scan without inputs asked for one".to_owned()),
                        }
                    };
                    drop(tx.send((on_task, given, yields, failed)));
                    Ok::<(), ExceptionPtr>(())
                }));
            }),
        );
        assert!(posted, "the engine runs");
        std::thread::sleep(DELAY / 4);
        // Another statement's work on the same shard while the store does not answer.
        let (other_tx, other) = mpsc::sync_channel(1);
        let asked = Instant::now();
        assert!(wait::post(0, Box::new(move || other_tx.send(Instant::now()).unwrap_or(()))));
        let ran = other.recv_timeout(LIMIT).expect("the shard ran other work");
        assert!(
            ran.duration_since(asked) < DELAY / 2,
            "the shard ran other work while the store did not answer: {:?}",
            ran.duration_since(asked)
        );

        let (on_task, given, yields, failed) = done.recv_timeout(LIMIT).expect("the scan ended");

        assert!(on_task, "the scan ran on a task of the shard, not in an engine thread");
        assert_eq!(failed, None);
        assert_eq!(given, 40, "every row of the file");
        assert!(yields > 0, "the scan yielded while its reads were away");
    }
}
