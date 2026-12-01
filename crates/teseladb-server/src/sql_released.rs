//! The reads of a SQL fragment over a range whose collection released windows to the cold tier (025 FR-064, FR-067,
//! T152-T154): the range's local documents, the local copies of the released ones hidden, then the rows of the files
//! the read takes at its mark ([`teseladb_sql::archive::ArchiveScan`], by byte ranges of the objects: row groups
//! pruned by their statistics and by the read's keys, Bloom filters and the page index under the fragment's dynamic
//! filters), a key in both once, the local one ([`ReleasedUnion`]). The entries a read takes are those of the MQL
//! reads ([`teseladb_wire::archive_reads::Released::visible`]): every entry written to be released, foreign ones
//! included, whose rows were read at or below the statement's mark, so a statement reads what an MQL read of the
//! collection at the same mark reads.
//!
//! A sealed object (encryption at rest, or the cluster's archive keys) is not read by ranges: a fragment whose read
//! takes one, or on a node whose store seals, reads the range through the backend's union of the MQL reads instead
//! (`ServerBackend::scan_matching`, which takes the files whole), as a fragment without `archive` does.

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

use crate::archive_reads::ArchiveFiles;
use crate::backend::ServerBackend;
use crate::sql_host::from_command;

/// Row groups of released files the fragments of this node read, answered from their statistics and pruned, since
/// the process started.
static GROUPS_READ: AtomicU64 = AtomicU64::new(0);
static GROUPS_ANSWERED: AtomicU64 = AtomicU64::new(0);
static GROUPS_PRUNED: AtomicU64 = AtomicU64::new(0);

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
pub(crate) struct ArchivePlan {
    side: LocalSide,
    files: Vec<FileRead>,
    store: Arc<ArchiveFiles>,
}

/// What a fragment of `spec` reading `span` with `backend`, at the mark `backend` reads at, takes from the files of
/// its collection's released windows; `None` when it takes none, or when one of them is sealed (the backend's union
/// then reads them, `ServerBackend::scan_matching`).
///
/// # Errors
///
/// The collection's options do not read.
pub(crate) fn archive_plan(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    span: &KeySpan,
) -> Result<Option<ArchivePlan>> {
    if !spec.archive {
        return Ok(None);
    }
    let Some(released) = backend.sql_released(&span.start).map_err(from_command)? else {
        return Ok(None);
    };
    let read: Option<Hlc> = backend.sql_read_mark();
    let mut files: Vec<FileRead> = Vec::new();
    let mut taken: Vec<(Span, (i64, i64))> = Vec::new();
    for f in released.visible(read) {
        let Some(keys) = clip(&f.span, (&span.start, &span.end)) else { continue };
        // Two entries of one window (a job that ran twice) hold the same rows: the first is read.
        if taken.iter().any(|(s, w)| *s == f.span && *w == f.window) {
            continue;
        }
        taken.push((f.span.clone(), f.window));
        files.push(FileRead {
            entry: 0,
            object: f.object.clone(),
            keys,
            window: f.window,
            file_mark: f.mark,
            schema_version: 0,
            bytes: f.bytes,
            rows: Some(f.rows),
            checksum: Some(f.checksum),
        });
    }
    if files.is_empty() {
        return Ok(None);
    }
    let Some(store) = backend.routes().archive_files() else { return Ok(None) };
    let sealed = teseladb_sql::archive::job::SEALED_OBJECT_SUFFIX;
    if store.seals() || files.iter().any(|f| f.object.ends_with(sealed)) {
        return Ok(None);
    }
    let spans = files.iter().map(|f| f.keys.clone()).collect();
    let side = LocalSide { released, spans, keys: Rc::new(RefCell::new(Vec::new())) };
    Ok(Some(ArchivePlan { side, files, store }))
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
        Box::new(ArchiveFetch { union, inputs: Inputs::new(0), store: self.store, counted: false })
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
    }
}

impl Operator for ArchiveFetch {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, env: &StatementEnv) -> Step {
        // Neither side has inputs; the files' reads are answered here, on this thread.
        loop {
            match self.union.step(budget, &mut self.inputs, env) {
                Step::NeedIo(IoRequest::ArchiveRead { file, offset, len }) => {
                    match self.store.range(&file, offset, len) {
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
}
