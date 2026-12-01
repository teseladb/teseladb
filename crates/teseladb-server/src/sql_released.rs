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

/// What the local part answers from its column blocks: the batches that stand for its count and bounds.
type LocalStatistics = Vec<teseladb_columns::record_batch::RecordBatch>;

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

/// Why the local part of a piece was read rather than answered from the blocks of its range (025 T240).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalUnseen {
    /// The fragment reads at no fixed mark.
    NoReadMark,
    /// This node leads no view of the range.
    NoView,
    /// The view's reason ([`teseladb_range::view::Unseen`]).
    View(teseladb_range::view::Unseen),
    /// A column's bounds that give no `min` and `max` of its type.
    MinMax,
    /// The batches did not make.
    Batch,
}

/// The reasons of the server's side, before the view's.
const LOCAL_OWN: [&str; 4] = ["noReadMark", "noView", "minMax", "batch"];
const LOCAL_REASONS: usize = LOCAL_OWN.len() + teseladb_range::view::Unseen::ALL.len();
static LOCAL_UNSEEN: [AtomicU64; LOCAL_REASONS] = [const { AtomicU64::new(0) }; LOCAL_REASONS];

impl LocalUnseen {
    fn index(self) -> usize {
        match self {
            LocalUnseen::NoReadMark => 0,
            LocalUnseen::NoView => 1,
            LocalUnseen::MinMax => 2,
            LocalUnseen::Batch => 3,
            LocalUnseen::View(why) => {
                let at = teseladb_range::view::Unseen::ALL.iter().position(|w| *w == why);
                LOCAL_OWN.len() + at.unwrap_or(0)
            }
        }
    }
}

/// The local parts of pieces this process read rather than answered from the blocks of their range, by reason
/// (025 T240); only the reasons counted at least once.
#[must_use]
pub fn local_parts_refused() -> Vec<(&'static str, u64)> {
    let names =
        LOCAL_OWN.iter().copied().chain(teseladb_range::view::Unseen::ALL.iter().map(|w| w.name()));
    names
        .zip(LOCAL_UNSEEN.iter())
        .map(|(name, n)| (name, n.load(Ordering::Relaxed)))
        .filter(|(_, n)| *n > 0)
        .collect()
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

/// Why a piece of a fragment over released windows, or a row group of its files, was not answered from statistics
/// (025 T240): what a node's test prints when no row group is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The coordinator did not let the fragment answer from statistics (`FragmentSpec::statistics`).
    NotLetByCoordinator,
    /// The piece reads at no mark.
    NoMark,
    /// The piece reads a replica.
    Replica,
    /// The fragment is not only a count, or only `min` and `max`, without filter, projection or limit.
    Shape,
    /// The fragment reads a column its `min` and `max` do not name.
    Columns,
    /// A dynamic filter applies to the piece.
    DynamicFilters,
    /// A row group's footer rows do not add up to its manifest entry's rows.
    Rows,
    /// A row group's `_key` column has no statistics, or no least or greatest key.
    GroupKeyStatistics,
    /// A row group's keys do not all lie inside the read's (the fragment's span).
    GroupSpan,
    /// A row group's `_key` column counts nulls, or a key the local part holds again lies between its bounds.
    GroupKeys,
    /// A column's least or greatest value in a row group is not exact.
    GroupInexact,
    /// A row group's answer is not of the output's types.
    Batch,
    /// The local side may hold a key of the row group (or too many local keys lie inside it).
    Local,
    /// On the coordinator: the statement may not answer from statistics (a client's mark, a read concern or a read
    /// of replicas, or a transaction of this node not resolved over the collection).
    Placement,
    /// On the coordinator: the fragment's shape after planning is not one statistics answer.
    CoordinatorShape,
}

impl Refused {
    /// Every reason, in the order of [`statistics_refused`].
    pub const ALL: [Refused; 15] = [
        Refused::NotLetByCoordinator,
        Refused::NoMark,
        Refused::Replica,
        Refused::Shape,
        Refused::Columns,
        Refused::DynamicFilters,
        Refused::Rows,
        Refused::GroupKeyStatistics,
        Refused::GroupSpan,
        Refused::GroupKeys,
        Refused::GroupInexact,
        Refused::Batch,
        Refused::Local,
        Refused::Placement,
        Refused::CoordinatorShape,
    ];
}

/// The refusals of this process, by [`Refused`] in order.
static REFUSED: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

/// Counts `why` and gives `None`, for a caller that returns no statistics.
pub(crate) fn refuse<T>(why: Refused) -> Option<T> {
    note_refused(why, 1);
    None
}

fn note_refused(why: Refused, n: u64) {
    REFUSED[why as usize].fetch_add(n, Ordering::Relaxed);
}

/// What this process refused to answer from the statistics of released files, by reason, since it started.
#[must_use]
pub fn statistics_refused() -> Vec<(Refused, u64)> {
    Refused::ALL.iter().map(|&r| (r, REFUSED[r as usize].load(Ordering::Relaxed))).collect()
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

    fn keys_between(
        &mut self,
        low: &[u8],
        high: &[u8],
        most: usize,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let end = [high, &[0_u8][..]].concat();
        let mut found: Vec<Vec<u8>> = Vec::new();
        let mut over = false;
        self.walk(low.to_vec(), &end, &mut |key| {
            if found.len() == most {
                over = true;
                return None;
            }
            found.push(key.to_vec());
            // On to the next local key: none is skipped.
            Some(Vec::new())
        })?;
        Ok((!over).then_some(found))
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
    /// The span of the fragment whose piece the plan reads: a row group inside it is answered whole by one piece.
    fragment: (Vec<u8>, Vec<u8>),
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
    let fragment = (spec.scan.start.clone(), spec.scan.end.clone());
    Ok(Some(ArchivePlan { side, files, store, stored, pruned, backend: None, fragment }))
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
            archive = archive.with_statistics(statistics).with_fragment_span(self.fragment.clone());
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
    /// under the fragment's partial aggregate (its rows without columns, or each column's least and greatest value).
    /// The rows of a count come in batches of at most `batch_rows` rows, as every batch of the statement
    /// (`sqlBatchRows`, FR-029). The copies of released documents are not counted (`visible_at` hides them), so
    /// the answer does not depend on how the local keys interleave with the files'. `None`: the local part is read.
    pub(crate) fn local_statistics(
        &self,
        backend: &mut ServerBackend,
        span: &KeySpan,
        schema: &SchemaRef,
        batch_rows: usize,
    ) -> Option<LocalStatistics> {
        let answer = self.local_statistics_why(backend, span, schema, batch_rows);
        if let Err(why) = &answer {
            LOCAL_UNSEEN[why.index()].fetch_add(1, Ordering::Relaxed);
        }
        answer.ok()
    }

    /// [`ArchivePlan::local_statistics`], with why the local part is read when it is.
    fn local_statistics_why(
        &self,
        backend: &mut ServerBackend,
        span: &KeySpan,
        schema: &SchemaRef,
        batch_rows: usize,
    ) -> Result<LocalStatistics, LocalUnseen> {
        let read = backend.sql_read_mark().ok_or(LocalUnseen::NoReadMark)?;
        let (rule, hidden) = self.hidden(read);
        let keys = (span.start.as_slice(), span.end.as_slice());
        let ask = (rule.as_str(), hidden.as_slice());
        let unseen = |why: Option<teseladb_range::view::Unseen>| match why {
            Some(why) => LocalUnseen::View(why),
            None => LocalUnseen::NoView,
        };
        if schema.fields().is_empty() {
            let seen = backend.range_visible_at(keys, ask, None, read).map_err(unseen)?;
            let docs = usize::try_from(seen.docs).map_err(|_| LocalUnseen::Batch)?;
            return rows_without_columns(schema, docs, batch_rows).ok_or(LocalUnseen::Batch);
        }
        let mut columns: Vec<teseladb_columns::array::ArrayRef> = Vec::new();
        for field in schema.fields() {
            let seen =
                backend.range_visible_at(keys, ask, Some(field.name()), read).map_err(unseen)?;
            let bounds = seen.bounds.ok_or(LocalUnseen::MinMax)?;
            let (lo, hi) = teseladb_sql::source::bounds::min_max(field.data_type(), &bounds)
                .ok_or(LocalUnseen::MinMax)?;
            let both =
                teseladb_columns::compute::concat(&[&*lo, &*hi]).map_err(|_| LocalUnseen::Batch)?;
            columns.push(both);
        }
        let batch =
            teseladb_columns::record_batch::RecordBatch::try_new(Rc::clone(schema), columns)
                .map_err(|_| LocalUnseen::Batch)?;
        Ok(vec![batch])
    }

    /// The piece answered from statistics on both sides (025 T240): the local part as `local` (from
    /// [`ArchivePlan::local_statistics`]), then the files, each row group the read takes whole answered from its
    /// statistics when the local side gives no key inside its least and greatest key (one question to the local
    /// side per row group, [`LocalProbe::holds_between`](teseladb_sql::archive::union::LocalProbe)); a row group
    /// with a local key inside is read and merged with the local side as [`ArchivePlan::union`] merges it, its rows
    /// of keys the local side gives left out, since `local` already stands for them. How the local keys interleave
    /// with the files' (documents' keys start with the bucket of their `_id`) does not matter.
    pub(crate) fn statistics_first(
        self,
        local: LocalStatistics,
        schema: &SchemaRef,
        statistics: ArchiveStatistics,
    ) -> Box<dyn Operator> {
        STATISTICS_LOCAL.fetch_add(1, Ordering::Relaxed);
        let source = teseladb_sqlexec::source::BatchSource::new(Rc::clone(schema), local);
        self.union(Box::new(source), schema, None, Some(statistics))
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
        note_refused(Refused::Rows, stats.refused_rows as u64);
        let [keys, span, held, inexact] = stats.refused_group;
        note_refused(Refused::GroupKeyStatistics, keys as u64);
        note_refused(Refused::GroupSpan, span as u64);
        note_refused(Refused::GroupKeys, held as u64);
        note_refused(Refused::GroupInexact, inexact as u64);
        note_refused(Refused::Batch, stats.refused_batch as u64);
        note_refused(Refused::Local, stats.refused_local as u64);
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
