//! The LSM of a core (`lsm-api.md`): writes into memtables, reads over views, and background jobs
//! that write through [`Lsm::poll_io`] and [`Lsm::on_io_done`] with no I/O of their own (FR-001).
//!
//! Jobs run one at a time, each with one operation in flight; reads of blocks go out before
//! them. A full disk keeps the write that failed and retries it every second, and meanwhile the
//! core is read-only (FR-015); any other I/O error stops the core.

mod clearing;
mod io;
mod requests;

pub use io::{Polled, StepRan};
mod schedule;
mod write;

use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_keys::Hlc;
use teseladb_raftlog::{Disk, IoOp};
use teseladb_types::{GroupId, Nanos};

use crate::compaction::{CompactJob, ExportSpec};
use crate::config::LsmConfig;
use crate::entry::Kind;
use crate::error::LsmError;
use crate::gc::GcTable;
use crate::ingest::{FileRef, IngestJob};
use crate::jobs::{FlushJob, ManifestFile, Script};
use crate::manifest::State;
use crate::memtable::Memtable;
use crate::read::Reader;
use crate::recovery;
use crate::sst::MAX_FILE_NUMBER;
use crate::sst::reader::Table;
use crate::version::{Version, View};

/// The commit of a resolved intent: the version 008 takes out of the intent's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commit<'a> {
    /// Commit timestamp.
    pub ts: Hlc,
    /// [`Kind::Put`] or [`Kind::Delete`].
    pub kind: Kind,
    /// The value written.
    pub value: &'a [u8],
}

/// One version of an entry written with [`Lsm::write_entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryWrite<'a> {
    /// Logical key.
    pub key: &'a [u8],
    /// [`Kind::Put`] or [`Kind::Delete`].
    pub kind: Kind,
    /// The value written (empty for a deletion).
    pub value: &'a [u8],
}

/// One version of an entry written with [`Lsm::write_versions`], at its own timestamp: 008's
/// entries write intents, retract them and write their commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionWrite<'a> {
    /// Logical key.
    pub key: &'a [u8],
    /// Timestamp.
    pub ts: Hlc,
    /// Any [`Kind`].
    pub kind: Kind,
    /// The value written (empty for a deletion or a `Retract`).
    pub value: &'a [u8],
}

/// Write pressure for the leader (FR-012).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressure {
    /// Nothing to do.
    Normal,
    /// Slow down new proposals.
    Slow,
    /// Reject new proposals with `Overloaded`.
    Reject,
}

/// Timestamp of the tombstones of a clearing: above every version.
pub(crate) const CLEARED: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

/// What finished since the last call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completions {
    /// Ranges whose flushed index moved, with the new index.
    pub flushed: Vec<(GroupId, u64)>,
    /// Finished exports: their identifier and the files written.
    pub exported: Vec<(u64, Vec<FileRef>)>,
    /// Exports of a range's interval ([`Lsm::export_for`]) that started: their identifier and the
    /// range's flushed index when they took their files, the last entry whose versions they hold
    /// (007 FR-039). It comes before or with the export's files.
    pub exported_flushed: Vec<(u64, u64)>,
    /// Finished ingestions: their identifier and the result.
    pub ingested: Vec<(u64, Result<(), LsmError>)>,
    /// Ranges cleared by [`Lsm::clear_range`]: their identifier.
    pub cleared: Vec<u64>,
    /// Compactions of everything asked by [`Lsm::compact_now`] that ended: their identifier.
    pub compacted: Vec<u64>,
    /// The keys each compaction that ended rewrote (010 FR-029): the lowest and the highest
    /// logical key (both included) of the files it wrote. A flush writes no such span.
    pub rewritten: Vec<(Vec<u8>, Vec<u8>)>,
    /// How long each export, ingestion and clearing that ended waited and ran (lane STOR4): the
    /// node's log tells them with the steps of a core change.
    pub times: Vec<RequestTimes>,
}

/// How long a request (an export, an ingestion or a clearing) waited and ran, from the clock of
/// [`Lsm::poll_io_step`], one turn of its core at most behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestTimes {
    /// The request's identifier.
    pub id: u64,
    /// From the request to the head of the queue: the requests ahead of it.
    pub queued: Nanos,
    /// From the head of the queue to its start: the flush it waits for and the job in progress.
    pub waited: Nanos,
    /// From its start to its end.
    pub ran: Nanos,
    /// The disk operations it ran.
    pub ops: u32,
    /// The files it read.
    pub inputs: u32,
}

/// When a request was asked for and when it first reached the head of the queue.
#[derive(Clone, Copy, Debug)]
struct Stamps {
    asked: Nanos,
    front: Option<Nanos>,
}

/// The request whose job runs: its stamps, when it started and its operations so far.
#[derive(Clone, Copy, Debug)]
struct Running {
    id: u64,
    stamps: Stamps,
    started: Nanos,
    ops: u32,
    inputs: u32,
}

impl Running {
    /// Its times, ended `now`.
    fn ended(&self, now: Nanos) -> RequestTimes {
        let front = self.stamps.front.unwrap_or(self.started);
        RequestTimes {
            id: self.id,
            queued: front - self.stamps.asked,
            waited: self.started - front,
            ran: now - self.started,
            ops: self.ops,
            inputs: self.inputs,
        }
    }
}

impl Completions {
    fn extend(&mut self, other: Completions) {
        self.times.extend(other.times);
        self.flushed.extend(other.flushed);
        self.exported.extend(other.exported);
        self.exported_flushed.extend(other.exported_flushed);
        self.ingested.extend(other.ingested);
        self.cleared.extend(other.cleared);
        self.compacted.extend(other.compacted);
        self.rewritten.extend(other.rewritten);
    }
}

/// Counters behind [`Lsm::metrics`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Counters {
    pub(crate) user_bytes: u64,
    pub(crate) written_bytes: u64,
    /// Bytes of the files written into each level, level 0 (the flushes) first, history files
    /// included; value files apart.
    pub(crate) level_written: Vec<u64>,
    /// Bytes of the value files written (FR-034).
    pub(crate) value_written: u64,
    pub(crate) compactions: u64,
    /// Memtables frozen because they were full, and because whoever applies the writes asked
    /// ([`Lsm::flush`]: a core for its log, for the node's memory, at rest or at its stop).
    /// Blocks of value files the caches let go of for a newer version of their key (FR-052).
    pub(crate) value_blocks_dropped: u64,
    pub(crate) freezes_full: u64,
    pub(crate) freezes_asked: u64,
    pub(crate) stalls: u64,
    pub(crate) rejects: u64,
    /// Data blocks written by compression code.
    pub(crate) blocks: [u64; 5],
    /// Bytes of data blocks written, before and after compression.
    pub(crate) block_bytes: [u64; 2],
    /// Compactions that made room for an ingestion, and the bytes they read and wrote (FR-024).
    pub(crate) ingest_compactions: u64,
    pub(crate) ingest_compaction_bytes: u64,
    /// Disk operations handed out: block reads for clients, flushes, background jobs
    /// ([`Lsm::probe`]).
    pub(crate) ops_by_slot: [u64; 3],
}

impl Counters {
    /// Counts the data blocks of `t`, a file this LSM just wrote.
    pub(crate) fn note_codes(&mut self, t: &Table) {
        for (n, written) in self.blocks.iter_mut().zip(t.written.codes) {
            *n += written;
        }
        self.block_bytes[0] += t.written.raw;
        self.block_bytes[1] += t.written.stored;
    }
}

/// Where a job runs: flushes beside one background job, one operation in flight at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Flush,
    Background,
}

/// A background job.
#[derive(Debug)]
enum Job {
    /// Deleting unused files.
    Delete(Script),
    /// Manifest rotation: no flush starts while it runs.
    Rotate(Script),
    Compact(Box<CompactJob>),
    Ingest(Box<IngestJob>),
    /// The flushed index of a range going back to 0 before its data is cleared.
    Reset(Script),
}

/// An export or an ingestion waiting for its turn. An export and a clearing wait for the memtables that held
/// writes when they were asked for to be flushed ([`Lsm::flush_mark`]), not for those frozen after them.
#[derive(Debug)]
enum Request {
    Export {
        spec: ExportSpec,
        /// The flush mark it waits for.
        needs: u64,
        stamps: Stamps,
    },
    Ingest {
        id: u64,
        files: Vec<FileRef>,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
        flushed: Option<(GroupId, u64)>,
        /// The compaction that makes room for it already ran, or was not needed.
        room: bool,
        stamps: Stamps,
    },
    Clear {
        id: u64,
        range: GroupId,
        intervals: Vec<(Vec<u8>, Vec<u8>)>,
        /// Whether the intervals must be empty when it ends (an ingest follows).
        compact: bool,
        /// The flush mark it waits for.
        needs: u64,
        stamps: Stamps,
    },
}

impl Request {
    fn stamps_mut(&mut self) -> &mut Stamps {
        match self {
            Request::Export { stamps, .. }
            | Request::Ingest { stamps, .. }
            | Request::Clear { stamps, .. } => stamps,
        }
    }
}

/// The jobs (ingestions, clearings and their steps, compactions) that may start ahead of an export
/// ready to start before it goes first: ingestions and clearings go ahead of the exports, and a
/// pressed level 0's compaction too, but while they kept coming one after another an export
/// waited for good (lane STOR4: a core began 87 exports in 10 s, ended 12 and then none in 100
/// s, while ranges handed to it were ingested one after another).
pub(crate) const EXPORT_PASSES: u32 = 2;

/// How many times the live data the files may take before every file is compacted
/// ([`Lsm::set_live_bytes`]).
pub const SPACE_AMP: u64 = 2;
/// Bytes the files may take above that, so that a small LSM does not compact everything for a
/// few megabytes.
pub const SPACE_FLOOR: u64 = 4 << 20;

/// The share of [`LsmConfig::cache_bytes`], in percent, of the cache of the readers on other
/// threads, which serve most reads (005 FR-028); the core's own cache, with every open file's
/// index and filter blocks, has the rest. The two caches share the core's budget (012 FR-013):
/// each with the whole of it, a core used twice its share of the node's memory.
pub const SHARED_CACHE_PERCENT: u64 = 75;

/// The data blocks each shard of the shared cache must hold for the core to keep its own data
/// blocks there rather than in its own cache.
pub const SHARED_SHARD_BLOCKS: u64 = 8;

/// The least the core's own cache keeps of a small budget, up to all of it: it holds every open
/// file's index and filter blocks with the data blocks of one read, and below that its reads stop
/// making progress (the simulator's caches of 64 KiB, of which a quarter is one data block).
pub const MIN_CORE_CACHE: u64 = 256 << 10;

/// The budgets of the core's cache and of the shared one for a block cache of `total` bytes:
/// together never more than `total`.
pub fn cache_split(total: u64) -> (u64, u64) {
    let shared = total / 100 * SHARED_CACHE_PERCENT + total % 100 * SHARED_CACHE_PERCENT / 100;
    let core = (total - shared).max(MIN_CORE_CACHE.min(total));
    (core, total - core)
}

/// The LSM of a core.
#[derive(Debug)]
pub struct Lsm {
    pub(crate) cfg: LsmConfig,
    pub(crate) version: Arc<Version>,
    pub(crate) reader: Reader,
    pub(crate) state: State,
    pub(crate) manifest: ManifestFile,
    pub(crate) next_file: u64,
    flush_job: Option<FlushJob>,
    bg_job: Option<Job>,
    /// What the last step of background work ran ([`Lsm::last_step`]).
    step_ran: io::StepRan,
    /// The active memtable is full and waits to be frozen ([`Lsm::freeze_wanted`]).
    wants_freeze: bool,
    /// The compaction set aside, between two of its disk operations, while an export runs
    /// (FR-028); it goes on when no export waits.
    parked: Option<Job>,
    inflight: Option<(Slot, IoOp)>,
    retry: Option<(Slot, IoOp)>,
    full_until: Option<Nanos>,
    /// Its flushes and compactions are left for a later step ([`Lsm::hold_background`]), and
    /// whether the last step left one that way.
    hold: bool,
    held: bool,
    /// The GC thresholds compactions apply: those handed, with [`CLEARED`] over `clearing`.
    gc: GcTable,
    /// The GC thresholds handed by the embedder (FR-007).
    gc_handed: GcTable,
    /// Intervals of clearings whose snapshot is not ingested yet: their threshold stays
    /// [`CLEARED`] whatever is handed meanwhile.
    clearing: Vec<(Vec<u8>, Vec<u8>)>,
    /// Intervals of the ingestion that runs, by its identifier.
    ingesting: BTreeMap<u64, Vec<(Vec<u8>, Vec<u8>)>>,
    pointers: Vec<Vec<u8>>,
    compact_all: bool,
    /// Bytes of the live versions of the data this LSM holds, as the embedder last counted them
    /// (`None`: never told): the space of the files is bounded by it ([`Lsm::set_live_bytes`]).
    pub(crate) live_bytes: Option<u64>,
    /// Bytes of the files after the last compaction of everything.
    pub(crate) full_after: u64,
    /// A compaction of everything that the space of the files asked for runs.
    full_running: bool,
    /// The highest GC threshold handed and the newest version in the files when the last such
    /// compaction started: what it could not collect then lay between the two, so the next one
    /// waits for the threshold to pass half of that span (see `space_amplified`).
    full_ts: Option<(Option<teseladb_keys::Hlc>, teseladb_keys::Hlc)>,
    /// Clearings for an ingestion whose reset is installed: their tombstones wait for their flush,
    /// then the files that still hold keys of their intervals are written again without them.
    clears: Vec<clearing::Clearing>,
    /// Compactions asked by [`Lsm::compact_now`] whose memtables wait for their flush, with the flush mark they
    /// wait for.
    manual: Vec<(u64, u64)>,
    /// The memtables frozen since the LSM opened, and those of them flushed: the flushes go oldest first, so
    /// the memtable frozen `n`-th is in a file once `flushed >= n` ([`Lsm::flush_mark`]).
    frozen: u64,
    flushed: u64,
    /// Compactions asked by [`Lsm::compact_now`] that run.
    manual_compacting: Vec<u64>,
    budget: i64,
    /// The budget of the compactions that make room for an ingestion (FR-024).
    ingest_budget: i64,
    budget_at: Option<Nanos>,
    requests: std::collections::VecDeque<Request>,
    next_request: u64,
    /// The clock of the last [`Lsm::poll_io_step`]: the requests' times ([`RequestTimes`]).
    clock: Nanos,
    /// The jobs that started ahead of the first export of the queue since it was ready to start
    /// ([`EXPORT_PASSES`]).
    export_passed: u32,
    /// The disk operations the background job may still take before the next flush starts: a
    /// flush ended while another memtable waited (`io::BG_TURN_OPS`).
    bg_turn: u32,
    /// The request whose job runs, or whose clearing takes its steps, with its times so far.
    running: Vec<Running>,
    pub(crate) obsolete: Vec<Arc<Table>>,
    /// Memtables that left the version after their flush, kept until no view holds them, so
    /// that the last one to go never frees one whole on the shard that drops it.
    graveyard: Vec<Arc<Memtable>>,
    /// Memtables nothing holds any more, freed a few nodes at a time ([`Lsm::bury`]).
    tearing: Vec<crate::memtable::MemTeardown>,
    done: Completions,
    pub(crate) counters: Counters,
    /// Bytes compactions wrote per collection since its dictionary was trained (004 FR-022).
    pub(crate) dict_written: crate::dict::Written,
    /// The version readers on other threads take (FR-026).
    pub(crate) shared: crate::concurrent::SharedLsm,
    /// Where the newest separated values its flushes wrote are, by key (FR-052): its flushes
    /// and compactions move it on, and the caches let go of what it drops.
    pub(crate) value_track: crate::value_track::SharedTrack,
    /// Every node of the cluster reads the newer state of the ranges on this core: the sections
    /// their snapshots and their local key of counts gained after 0.2.2 (025 FR-056). The LSM
    /// only holds the flag for the ranges, which share it ([`Lsm::set_newer_range_state`]).
    newer_range_state: bool,
    /// Every node of the cluster reads the exact counts at the end of the snapshots of the ranges
    /// on this core (007 FR-039, range format 7; [`Lsm::set_snapshot_counts`]).
    snapshot_counts: bool,
    /// A compaction of everything was asked to write again the files with pieces the versions
    /// no longer allow ([`Lsm::set_column_pieces_by_versions`]).
    pieces_cleanup_asked: bool,
}

impl Lsm {
    /// Opens the LSM of `cfg.dir`, creating it if it does not exist. Returns it with the flushed
    /// index of each range: the log of each range is replayed from the next one (FR-010).
    pub fn recover(
        cfg: &LsmConfig,
        disk: &mut dyn Disk,
    ) -> Result<(Lsm, BTreeMap<GroupId, u64>), LsmError> {
        assert!(
            (4096..=32 << 10).contains(&cfg.block_bytes),
            "data blocks are 4 to 32 KiB (FR-003)"
        );
        let r = recovery::recover(cfg, disk)?;
        let mut v = Version::empty(cfg.levels);
        let (core_cache, shared_cache) = cache_split(cfg.cache_bytes);
        let mut reader = Reader::new(core_cache);
        for (level, t) in r.tables {
            reader.cache.pin_meta(t.number, t.meta.clone());
            if let Some(h) = &t.history {
                reader.cache.pin_meta(h.number, h.meta.clone());
            }
            let level = usize::from(level).min(cfg.levels);
            v.levels[level].push(Arc::new(t));
        }
        v.levels[0].sort_by_key(|t| std::cmp::Reverse(t.number));
        for level in &mut v.levels[1..] {
            level.sort_by(|a, b| a.props.lo.cmp(&b.props.lo));
        }
        for f in v.value_files().values() {
            reader.cache.pin_meta(f.number, f.meta.clone());
        }
        let flushed = r.state.flushed.clone();
        // The clearings under way when the node stopped, from their tombstones (004 FR-032): a
        // range dropped from this core has no one to clear it again, and what its removed files
        // did not take is collected under their threshold as before the restart.
        let clearing: Vec<(Vec<u8>, Vec<u8>)> = v
            .levels
            .iter()
            .flatten()
            .flat_map(|t| t.props.tombstones.iter())
            .filter(|t| t.ts == CLEARED)
            .map(|t| (t.start.clone(), t.end.clone()))
            .collect();
        let version = Arc::new(v);
        let shared =
            crate::concurrent::SharedLsm::new(version.clone(), shared_cache, cfg.dir.clone());
        // The core keeps its data blocks in the shared cache when each of its shards holds a few:
        // the two caches held the same hot blocks twice. A small budget (the simulator's) keeps
        // them in the core's own cache.
        if shared.holds_blocks(SHARED_SHARD_BLOCKS, cfg.block_bytes as u64) {
            reader.shared = Some(shared.clone());
        }
        let mut lsm = Lsm {
            cfg: cfg.clone(),
            version,
            reader,
            next_file: r.state.next_file,
            state: r.state,
            manifest: ManifestFile {
                number: r.manifest,
                tail: r.manifest_tail,
                encryption: cfg.encryption.clone(),
            },
            flush_job: None,
            bg_job: None,
            step_ran: io::StepRan::default(),
            wants_freeze: false,
            parked: None,
            inflight: None,
            retry: None,
            full_until: None,
            hold: false,
            held: false,
            gc: GcTable::default(),
            gc_handed: GcTable::default(),
            clearing,
            ingesting: BTreeMap::new(),
            pointers: vec![Vec::new(); cfg.levels + 1],
            compact_all: false,
            live_bytes: None,
            full_after: 0,
            full_running: false,
            full_ts: None,
            clears: Vec::new(),
            manual: Vec::new(),
            manual_compacting: Vec::new(),
            frozen: 0,
            flushed: 0,
            budget: i64::try_from(cfg.compaction_bytes_per_sec).unwrap_or(i64::MAX),
            ingest_budget: i64::try_from(cfg.ingest_compaction_bytes_per_sec).unwrap_or(i64::MAX),
            budget_at: None,
            requests: std::collections::VecDeque::new(),
            next_request: 1,
            clock: Nanos::ZERO,
            export_passed: 0,
            bg_turn: 0,
            running: Vec::new(),
            obsolete: Vec::new(),
            graveyard: Vec::new(),
            tearing: Vec::new(),
            done: Completions::default(),
            counters: Counters::default(),
            dict_written: crate::dict::Written::new(),
            shared,
            value_track: Default::default(),
            // A core alone, or a test, runs one binary: the node sets it from the cluster's
            // versions before it opens any range.
            newer_range_state: true,
            snapshot_counts: true,
            pieces_cleanup_asked: false,
        };
        lsm.refresh_gc();
        Ok((lsm, flushed))
    }

    /// The failure that stopped this LSM's reads, flushes and compactions, if any: the embedder
    /// reports it, since nothing it holds is read or written to disk any more.
    #[must_use]
    pub fn failure(&self) -> Option<&LsmError> {
        self.reader.failure.as_ref()
    }

    fn writable(&self) -> Result<(), LsmError> {
        match &self.reader.failure {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    /// Freezes the active memtable so the next jobs flush it; whether it held anything to
    /// freeze.
    fn freeze(&mut self) -> bool {
        self.wants_freeze = false;
        let active = self.version.memtables[0].clone();
        if active.is_empty() && active.applied().is_empty() {
            return false;
        }
        active.freeze();
        let mut v = self.version.clone_shallow();
        v.memtables.insert(0, Arc::new(Memtable::default()));
        self.version = Arc::new(v);
        self.frozen += 1;
        true
    }

    /// The flush mark of the writes applied so far: the number of the memtable that holds the last of them among
    /// those frozen since the LSM opened, counting the active one as the next if it holds anything. Once
    /// [`Lsm::flushed_up_to`] that mark, every write applied before is in a file, whatever was frozen since. An
    /// export or a clearing waits for its own mark: waiting for no memtable to be left unflushed, one asked for
    /// while others kept freezing the memtable (each export and clearing froze it) never started, and the
    /// requests behind it waited too (lane STOR: up to 78 s while ranges changed core and served nothing).
    fn flush_mark(&self) -> u64 {
        let active = &self.version.memtables[0];
        self.frozen + u64::from(!(active.is_empty() && active.applied().is_empty()))
    }

    /// Whether every memtable up to flush mark `mark` is in a file; the active one is frozen if it is among them,
    /// so that its flush starts.
    fn flushed_up_to(&mut self, mark: u64) -> bool {
        if self.frozen < mark {
            self.freeze();
        }
        self.flushed >= mark
    }

    /// Bytes in the memtables, frozen ones included, and those of the active one alone.
    pub fn memtables_bytes(&self) -> (u64, u64) {
        let all = self.version.memtables.iter().map(|m| m.bytes()).sum();
        (all, self.version.memtables[0].bytes())
    }

    /// The column pieces of 025 FR-058 that the flushes and compactions started from now on
    /// write. The node turns a piece on once every node of the cluster reads it (FR-056) and
    /// its measure let it in (FR-059). Before lowering its version it turns them all off and
    /// compacts until [`Lsm::files_with_column_pieces`] is zero: the files written since read
    /// as before the pieces.
    pub fn set_column_pieces(&mut self, pieces: teseladb_keys::columns::Pieces) {
        self.cfg.column_pieces = pieces;
    }

    /// The column pieces the cluster's versions allow (025 FR-056): those every node that is not
    /// removed reads. The flushes and compactions started from now on write them, unless the
    /// pieces were pinned for a measurement run or a test ([`crate::COLUMN_PIECES_ENV`]); whether
    /// they changed.
    pub fn set_column_pieces_by_versions(
        &mut self,
        allowed: teseladb_keys::columns::Pieces,
    ) -> bool {
        if self.cfg.column_pieces_pinned {
            return false;
        }
        let changed = self.cfg.column_pieces != allowed;
        self.cfg.column_pieces = allowed;
        // Fewer pieces than some file holds (a node of the version before, the cluster on its way
        // down to it, or a node restarted without the pieces it pinned, FR-056): one compaction
        // of everything writes those files again with the pieces allowed, so that the version
        // before reads every file left. Asked once since the LSM opened and at every change.
        let ask = changed || !self.pieces_cleanup_asked;
        if ask && self.files_with_column_pieces_beyond(allowed) > 0 {
            self.compact_all();
            self.pieces_cleanup_asked = true;
        }
        changed
    }

    /// The data files of the current version whose column blocks use a piece outside `allowed`.
    #[must_use]
    pub fn files_with_column_pieces_beyond(
        &self,
        allowed: teseladb_keys::columns::Pieces,
    ) -> usize {
        self.version
            .files()
            .filter(|t| t.column_pieces.intersect(allowed) != t.column_pieces)
            .count()
    }

    /// The data files with column pieces plus one while the flushes and compactions still write
    /// some: zero once the version before reads everything this LSM holds and writes (FR-056).
    #[must_use]
    pub fn column_pieces_left(&self) -> usize {
        self.files_with_column_pieces() + usize::from(!self.cfg.column_pieces.is_none())
    }

    /// Whether every node of the cluster reads the newer state of the ranges on this core (025
    /// FR-056): a node of 0.2.2 refuses a range snapshot with the sections of the counts and the
    /// cold tier, and a local key of counts with the intents not resolved yet, as corrupt. The
    /// node sets it from the cluster's versions before it opens the core's ranges.
    pub fn set_newer_range_state(&mut self, on: bool) {
        self.newer_range_state = on;
    }

    /// Whether the ranges on this core write their newer state ([`Lsm::set_newer_range_state`]).
    #[must_use]
    pub fn newer_range_state(&self) -> bool {
        self.newer_range_state
    }

    /// Whether every node of the cluster reads the exact counts at the end of a range snapshot
    /// (007 FR-039, range format 7): a node of an earlier binary refuses a snapshot with bytes past
    /// what it knows. The node sets it from the cluster's versions with
    /// [`Lsm::set_newer_range_state`], before it opens the core's ranges.
    pub fn set_snapshot_counts(&mut self, on: bool) {
        self.snapshot_counts = on;
    }

    /// Whether the snapshots of the ranges on this core carry their exact counts
    /// ([`Lsm::set_snapshot_counts`]).
    #[must_use]
    pub fn snapshot_counts(&self) -> bool {
        self.snapshot_counts
    }

    /// The column pieces the flushes and compactions write now.
    #[must_use]
    pub fn column_pieces(&self) -> teseladb_keys::columns::Pieces {
        self.cfg.column_pieces
    }

    /// The data files of the current version whose column blocks use a piece of 025 FR-058,
    /// which a node from before the pieces does not read.
    #[must_use]
    pub fn files_with_column_pieces(&self) -> usize {
        self.version.files().filter(|t| !t.column_pieces.is_none()).count()
    }

    /// Freezes the active memtable now (before a shutdown, an export or a test).
    pub fn flush(&mut self) {
        if self.freeze() {
            self.counters.freezes_asked += 1;
        }
    }

    /// Whether the active memtable is full and waits to be frozen
    /// ([`LsmConfig::freeze_at_boundary`], 012 FR-042).
    #[must_use]
    pub fn wants_freeze(&self) -> bool {
        self.wants_freeze
    }

    /// Whether a frozen memtable waits for its flush.
    #[must_use]
    pub fn has_frozen(&self) -> bool {
        self.version.memtables.len() > 1
    }

    /// Freezes the active memtable if it waits for it ([`Lsm::wants_freeze`]): whoever applies
    /// the writes calls it between two batches of them, once what it does before a freeze is
    /// done.
    pub fn freeze_wanted(&mut self) {
        if self.wants_freeze && self.freeze() {
            self.counters.freezes_full += 1;
        }
    }

    /// Gives `bytes` of the block caches' budget (`cache_bytes` of its configuration) to another
    /// part of the core's memory for as long as it holds them (025 FR-034: the SQL's statements):
    /// the caches shrink to the rest, split as at the start, and grow back with a smaller `bytes`.
    pub fn cede_cache(&mut self, bytes: u64) {
        let total = self.cfg.cache_bytes.saturating_sub(bytes);
        let (core, shared) = cache_split(total);
        self.reader.cache.set_budget(core);
        self.shared.set_cache_budget(shared);
    }

    /// The budget of the core's own block cache, which [`Lsm::cede_cache`] changes.
    pub fn core_cache_budget(&self) -> u64 {
        self.reader.cache.budget()
    }

    /// Keeps the blocks its caches take from now on in `memory` (012 FR-032): the core's cache
    /// and the one readers on other threads share.
    pub fn place_blocks(&mut self, memory: std::sync::Arc<dyn crate::BlockMemory>) {
        self.reader.cache.set_memory(memory.clone());
        self.shared.place_blocks(&memory);
    }

    /// The handle readers on other threads keep (FR-026).
    pub fn shared(&self) -> crate::concurrent::SharedLsm {
        self.shared.clone()
    }

    /// Publishes the current version to readers on other threads; the core calls it after each
    /// batch it applies. Writes to the active memtable are seen without it; a new memtable or new
    /// files are not ([`crate::SharedView::lacks_a_memtable`]).
    pub fn publish(&self) {
        // The zones of the memtables first: a scan of another thread that takes the version
        // finds them at least as new (FR-039).
        for m in &self.version.memtables {
            m.publish_zones();
        }
        self.shared.publish(self.version.clone());
    }

    /// A view of the current memtables and files.
    pub fn view(&self) -> View {
        View { version: self.version.clone() }
    }

    /// The flushed index of `range`: its log is replayed from the next entry after a restart.
    pub fn flushed_index(&self, range: GroupId) -> u64 {
        self.state.flushed.get(&range).copied().unwrap_or(0)
    }

    /// The highest log index of `range` the LSM no longer needs, or `None` if every entry it
    /// applied is in a file (FR-011). Entries up to the flushed index are in a file even when a
    /// memtable holds them again (a range replays its log after a restart, 005 FR-015).
    pub fn release_floor(&self, range: GroupId) -> Option<u64> {
        let flushed = self.flushed_index(range);
        self.version
            .memtables
            .iter()
            .filter_map(|m| m.applied_of(range))
            .filter(|a| a.last > flushed)
            .map(|a| a.first)
            .min()
            .map(|first| first.saturating_sub(1).max(flushed))
    }

    /// Whether the active memtable holds an entry of `range` at or below `index` that is in no
    /// file yet: a snapshot of `range` at `index` that waits for [`Lsm::release_floor`] then
    /// needs that memtable flushed. Without one, the frozen memtables being flushed are all it
    /// waits for (012 FR-044).
    #[must_use]
    pub fn active_holds(&self, range: GroupId, index: u64) -> bool {
        let flushed = self.flushed_index(range);
        let held = self.version.memtables[0].applied_of(range);
        held.is_some_and(|a| a.last > flushed && a.first <= index)
    }

    /// Leaves its flushes and compactions for a later step while `hold`: the core has messages
    /// to take first (012 FR-030). They go on all the same once the writers are slowed for
    /// them (FR-012), and the reads of blocks always do.
    pub fn hold_background(&mut self, hold: bool) {
        self.hold = hold;
    }

    /// Whether the last step left a flush or a compaction for later ([`Lsm::hold_background`]):
    /// its core comes back for it without sleeping.
    #[must_use]
    pub fn held_background(&self) -> bool {
        self.held
    }

    /// Write pressure (FR-012).
    pub fn pressure(&self) -> Pressure {
        let l0 = self.version.levels[0].len();
        let frozen = self.version.memtables.len() - 1;
        if self.full_until.is_some()
            || l0 >= self.cfg.l0_reject
            || frozen >= 2 * self.cfg.max_frozen
        {
            Pressure::Reject
        } else if l0 >= self.cfg.l0_slow || frozen >= self.cfg.max_frozen {
            Pressure::Slow
        } else {
            Pressure::Normal
        }
    }

    /// The debt the leader's write rate follows (005 FR-038): files in level 0 plus frozen
    /// memtables.
    pub fn write_debt(&self) -> u64 {
        (self.version.levels[0].len() + self.version.memtables.len() - 1) as u64
    }

    /// The state of its background work, for a log line a core writes now and then (lane
    /// STOR4): the requests queued (exports, ingestions, clearings), the job in progress and the
    /// one set aside, whether a flush or a disk operation is in flight or held, the files of
    /// level 0, the frozen memtables, the clearings taking their steps, and the disk operations
    /// handed out so far by kind (block reads for clients, flushes, background jobs).
    #[must_use]
    pub fn probe(&self) -> String {
        let (e, i, c) = self.queued();
        let kind = |job: Option<&Job>| match job {
            None => "none",
            Some(Job::Delete(_)) => "delete",
            Some(Job::Rotate(_)) => "rotate",
            Some(Job::Reset(_)) => "reset",
            Some(Job::Ingest(_)) => "ingest",
            Some(Job::Compact(c)) if c.is_export() => "export",
            Some(Job::Compact(c)) if c.is_clearing() => "clearing",
            Some(Job::Compact(c)) if c.is_for_ingest() => "room",
            Some(Job::Compact(_)) => "compact",
        };
        let inflight = match &self.inflight {
            None => "none",
            Some((Slot::Flush, _)) => "flush",
            Some((Slot::Background, _)) => "background",
        };
        let [reads, flushes, jobs] = self.counters.ops_by_slot;
        format!(
            "{{\"queued\":[{e},{i},{c}],\"job\":\"{}\",\"parked\":\"{}\",\"flushing\":{},\"inflight\":\"{inflight}\",\
             \"held\":{},\"l0\":{},\"frozen\":{},\"clears\":{},\"passed\":{},\"ops\":[{reads},{flushes},{jobs}]}}",
            kind(self.bg_job.as_ref()),
            kind(self.parked.as_ref()),
            self.flush_job.is_some(),
            self.held,
            self.version.levels[0].len(),
            self.version.memtables.len() - 1,
            self.clears.len(),
            self.export_passed,
        )
    }

    /// Makes the reads from here to [`Lsm::release_blocks`] the steps of one read, which holds the blocks just read
    /// for it until it has read them all (FR-058).
    pub fn hold_blocks(&mut self) {
        self.reader.hold();
    }

    /// Ends the read that [`Lsm::hold_blocks`] began; `done` if it missed no block.
    pub fn release_blocks(&mut self, done: bool) {
        self.reader.release(done);
    }

    /// The last block reads asked for and what the reader holds, for a request that goes on missing blocks.
    pub fn block_reads_probe(&self) -> String {
        self.reader.probe()
    }

    /// What a read that just missed blocks waits for: [`Lsm::block_reads_back`] tells when the
    /// block reads asked so far, its own among them, came back.
    pub fn block_reads_asked(&self) -> u64 {
        self.reader.asked()
    }

    /// Whether the block reads asked up to `due` ([`Lsm::block_reads_asked`] then) came back, or
    /// a read failed. A request that missed blocks reads again once this holds: before, it finds
    /// the same blocks missing.
    pub fn block_reads_back(&self, due: u64) -> bool {
        self.reader.back(due)
    }

    /// `Ok` while the core works; the error when it is read-only, corrupt or stopped.
    pub fn health(&self) -> Result<(), LsmError> {
        self.writable()?;
        match self.full_until {
            Some(_) => Err(LsmError::ReadOnly),
            None => Ok(()),
        }
    }

    pub(crate) fn alloc_file(&mut self) -> u64 {
        let n = self.next_file;
        assert!(n <= MAX_FILE_NUMBER, "file numbers exhausted");
        self.next_file += 1;
        n
    }
}
