//! The data ranges of a core (005 FR-015, FR-016, FR-012; 007 FR-003, FR-005, FR-007): the core's
//! LSM and the host of its ranges, the in-process requests of the node's handle ([`DataReq`]),
//! each request sent to the leader of its range through the router, the replicas Group 0 gives
//! this node created and opened ([`crate::ranges`]), the replica changes and splits the ranges'
//! leaders carry out ([`crate::replicas`], [`crate::ranges`]) and the snapshot transfers
//! ([`crate::transfer`]).
//!
//! The core's disk thread runs one stream of operations whose results come back in submission
//! order; [`DataCore::poll_io`] gives the LSM's and the transfers' and says whose each one is, so
//! that the logic routes every result to its owner.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use teseladb_io::engine::answer::Sender;

use teseladb_hlc::Hlc;
use teseladb_io::IoClass;
use teseladb_lsm::{Completions, Lsm, Polled};
use teseladb_meta::command::Group0Command;
use teseladb_multiraft::{Done, MultiRaftCore, NodeClock, OpError, OpId, StateMachine};
use teseladb_raft::Role;
use teseladb_raftlog::{IoDone, IoOp};
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::checksum::Report;
use teseladb_range::command::Put;
use teseladb_range::host::{
    ChangesReq, Mutation, MutationError, RangeError, RangeHost, ReadSpec, Reply, ReqId, ScanReq,
    TxnReq, WriteReq,
};
use teseladb_range::mutate::Outcome;
use teseladb_range::push::Piece;
use teseladb_range::read::ReadConcern;
use teseladb_router::route::{Answer, Router};
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};
use teseladb_wire::commands::mutation::Sent;

use crate::backup::source::Backups;
use crate::checksums::Checksums;
use crate::coresm::{CoreOutput, CoreSm};
use crate::data_wire::{
    RemoteReply, RemoteReq, decode_for, decode_reply, encode_for, encode_reply,
};
use crate::forward::{Fetch, Request};
use crate::hosting::Hosting;
use crate::leaders::Leaders;
use crate::merges::{MERGE_BYTES, MERGE_COLD, Merges};
use crate::pressure::{CorePressure, NodePressure};
use crate::ranges::{Ranges, Replicas};
use crate::relocations::{RelocateMsg, Relocations};
use crate::removals::Removals;
use crate::transfer::Transfers;

/// Value type of the values the node's handle writes: a document (as the simulator's
/// `range-docs`).
pub const DOCUMENT: u8 = 1;

/// A range that applied nothing for this long has its memtable flushed: what stays only in a
/// memtable holds the range's log back (`StateMachine::release_floor`), so an idle range would
/// keep its whole log and never take a snapshot.
pub const IDLE_FLUSH: Nanos = Nanos::from_secs(1);
/// A request that waits this long in its range is written to the log, once.
const LONG_WAIT: Nanos = Nanos::from_secs(10);
/// How often the LSM learns the live bytes of the core's ranges, which bound its files' space.
const LIVE_EVERY: Nanos = Nanos::from_secs(5);
/// How often a core counts its memtables and its log with the node's.
const PRESSURE_EVERY: Nanos = Nanos::from_millis(100);
/// Longest a memtable holds back a range's log before it is flushed, however busy its core:
/// The reference storage engine's checkpoint period (`syncPeriodSecs`), after which the reference
/// server removes old journal files.
pub const CHECKPOINT_EVERY: Nanos = Nanos::from_secs(60);

pub use crate::idle_flush::IdleFlush;
/// How long a replica waits for a snapshot that does not come before it asks for its range as
/// its split left it.
pub const UNSERVED_FETCH: Nanos = Nanos::from_secs(2);

/// Attempts the router of a core makes before it leaves a request to the caller's retries.
const ROUTER_ATTEMPTS: u32 = 3;

/// A request of the node's handle for a data range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataReq {
    /// Writes `value` at `key` with write concern `wc`, in the range of this core that holds it.
    Put {
        /// Key (inside `[01, 04)`).
        key: Vec<u8>,
        /// Value.
        value: Vec<u8>,
        /// Write concern.
        wc: WriteConcern,
    },
    /// Reads `key` with read concern `linearizable`, in the range of this core that holds it.
    Get {
        /// Key.
        key: Vec<u8>,
    },
    /// The state of this node's replica of a range.
    Status(GroupId),
    /// The state of every replica of a data range this core has, open or not (007
    /// `admin ranges`): a replica on another core than its descriptor's shows too.
    Replicas,
    /// Where a split by size would cut this node's replica of a range: the middle key of its
    /// data. Asked apart from [`DataReq::Status`] because measuring walks the range's memtable,
    /// which periodic status checks did on the core of the data range several times a second
    /// (H-007 of the native tests).
    Cut(GroupId),
    /// A write or a scan of the CRUD commands (006 FR-014) for a range: run here if this replica
    /// leads it, or forwarded to its leader.
    Remote(GroupId, RemoteReq),
    /// A request for the replica of a range on node `.0` (a restore's, 007 FR-021): run here if
    /// it is this node, or forwarded to it.
    At(NodeId, GroupId, RemoteReq),
    /// The sizes of this core's LSM, for the metrics (004 FR-019).
    Lsm,
    /// A scan of a range this replica leads (`.1`, a [`RemoteReq::Scan`]) whose documents go
    /// through `.2`, the `$match`es and partial `$group` of an aggregation, on this core (010
    /// FR-034): the answer is the partial groups, not the documents.
    Partial(GroupId, RemoteReq, Fold),
    /// As [`DataReq::Partial`], over the whole span of its scan: the core goes on with the next
    /// part of `limit` documents itself, a part per step of the host, and answers once with the
    /// partial groups of every part in key order (010 FR-034). The coordinator then waits for one
    /// answer per range instead of one per part.
    Folds(GroupId, RemoteReq, Fold),
    /// A [`DataReq::Folds`] at the mark `.3`, the one its command took for all its ranges (005 FR-044): the core
    /// reads every part at that mark, where it reads those of a [`DataReq::Folds`] at the clock's.
    FoldsAt(GroupId, RemoteReq, Fold, Hlc),
    /// A [`DataReq::Folds`] over the documents of the entries of an index (010 FR-034): `.1` is
    /// the scan of the entries this range holds of the index's interval, which the core reads
    /// first; the span from the lowest to the highest of their documents' keys, found with
    /// `.3`, is then folded under the cap its number of keys gives it, and the core answers
    /// once. The coordinator reads no entry and makes one trip where it made two. With `.4`, the
    /// mark its command took for all its ranges (005 FR-044), the core reads the entries and folds
    /// the span at that mark.
    FoldsByIndex(GroupId, RemoteReq, Fold, teseladb_wire::commands::EntryKeys, Option<Hlc>),
    /// The next part of the [`DataReq::Folds`] numbered `.0` this core goes on with, which it
    /// sends to itself in the background class: the parts give way to the document operations
    /// as each [`DataReq::Partial`] did, without a round trip to the coordinator.
    FoldsNext(u64),
}

/// The program of an aggregation that a core runs over the documents of its range (010 FR-034),
/// and the most documents a [`DataReq::Folds`] may examine before the core leaves its span:
/// the cap of a span of an index scan's document keys, none for a scan of the collection.
/// Two are equal when they are the same program.
#[derive(Clone, Debug)]
pub struct Fold(pub Arc<teseladb_exec::pipeline::Program>, pub Option<usize>);

impl PartialEq for Fold {
    fn eq(&self, other: &Fold) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Fold {}

/// The answer to a [`DataReq::Partial`].
#[derive(Clone, Debug)]
pub struct Folded {
    /// The partial groups of the parts of a [`DataReq::Folds`] before the last, in key order.
    pub before: Vec<Arc<teseladb_exec::pipeline::PartialGroups>>,
    /// The partial groups of the documents read; `None` when the core declined them.
    pub groups: Option<Arc<teseladb_exec::pipeline::PartialGroups>>,
    /// Documents read.
    pub examined: usize,
    /// Where the scan of the range goes on, when it stopped at its number of documents.
    pub next: Option<Vec<u8>>,
    /// The core left the span of a [`DataReq::Folds`]: it held more documents than its cap
    /// ([`Fold`], 010 FR-034). It gives no groups then.
    pub left: bool,
}

impl PartialEq for Folded {
    fn eq(&self, other: &Folded) -> bool {
        let same = match (&self.groups, &other.groups) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let before = self.before.len() == other.before.len()
            && self.before.iter().zip(&other.before).all(|(a, b)| Arc::ptr_eq(a, b));
        let rest = self.examined == other.examined && self.next == other.next;
        same && before && rest && self.left == other.left
    }
}

impl Eq for Folded {}

/// Why a core asks its storage to flush a memtable that is not full: the node's memtables are
/// over their budget, the core's log is over its part of the disk or of the memory, its ranges
/// went quiet with the log held back, a snapshot someone waits for needs it, or a range held
/// the log back for too long.
pub const FLUSH_CAUSES: [&str; 6] = ["memory", "log", "entries", "idle", "snapshot", "checkpoint"];

/// The sizes of a core's LSM: its files by level and what it holds in memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LsmSizes {
    /// Bytes of the files of each level, level 0 first.
    pub level_bytes: Vec<u64>,
    /// Bytes of its history files (004 FR-031), which `level_bytes` counts too.
    pub history_bytes: u64,
    /// Versions in the files of each level, level 0 first, their history files left out.
    pub level_versions: Vec<u64>,
    /// Data blocks of the files of each level, level 0 first, their history files left out.
    pub level_blocks: Vec<u64>,
    /// Versions and data blocks of its history files.
    pub history_shape: (u64, u64),
    /// Bytes of the data blocks it wrote since it opened, before and after compression.
    pub block_bytes_written: [u64; 2],
    /// Blocks of value files its caches let go of for a newer version of their key (004
    /// FR-052).
    pub value_blocks_dropped: u64,
    /// The memtables its core asked it to flush before they were full, by cause, in the order
    /// of [`FLUSH_CAUSES`].
    pub flushes_asked: [u64; 6],
    /// Files of each level, level 0 first.
    pub level_files: Vec<usize>,
    /// Bytes in its memtables, frozen ones included.
    pub memtable_bytes: u64,
    /// Bytes in its block cache.
    pub cache_bytes: u64,
    /// Bytes in the block cache it shares with the reads on other threads.
    pub shared_cache_bytes: u64,
    /// Those bytes by the kind of block, in the order of [`teseladb_lsm::CACHE_KINDS`]: data
    /// blocks ready to read, as their writer left them, column blocks and meta bytes.
    pub shared_cache_kind_bytes: [u64; 4],
    /// Bytes of blocks in either cache whose files left its current version.
    pub retired_cache_bytes: u64,
    /// Bytes of its files no version uses that stay until their readers let them go.
    pub unused_file_bytes: u64,
    /// Block lookups its cache answered, and those it read from the disk (004 FR-013).
    pub cache_hits: u64,
    /// Block lookups its cache read from the disk.
    pub cache_misses: u64,
    /// Compactions it ran since it opened.
    pub compactions: u64,
    /// Memtables it froze because they were full, and because its core asked for it.
    pub freezes: (u64, u64),
    /// The live bytes of the core's ranges it was last told.
    pub live_bytes: u64,
    /// Bytes of its files after its last compaction of everything that their space asked for.
    pub full_after: u64,
    /// Reads and writes of the core's ranges that waited for another write's latch.
    pub latch_waits: u64,
    /// Bytes the core's Raft log takes on disk, and those of the entries it holds in memory
    /// (012 FR-016, FR-018).
    pub log_disk_bytes: u64,
    /// Bytes of the Raft entries the core's groups hold in memory.
    pub log_memory_bytes: u64,
    /// Bytes its LSM wrote to files per thousand bytes its callers wrote.
    pub write_amp_milli: u64,
    /// Writes that came while the LSM asked to slow down, and while it rejected them.
    pub stalls: u64,
    /// Writes that came while the LSM rejected proposals.
    pub rejects: u64,
    /// Bytes its callers wrote since it opened.
    pub user_bytes: u64,
    /// Bytes of the files it wrote since it opened into each level, level 0 (its flushes) first.
    pub level_written: Vec<u64>,
    /// Bytes of the value files it wrote since it opened.
    pub value_written: u64,
}

/// What this node's replica of a range looks like.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataStatus {
    /// Its role (`None`: no replica on this node).
    pub role: Option<Role>,
    /// Known leader (0 = none).
    pub leader: NodeId,
    /// Its term.
    pub term: u64,
    /// Voters of its configuration.
    pub voters: Vec<NodeId>,
    /// Learners of its configuration.
    pub learners: Vec<NodeId>,
    /// Index the range applied.
    pub applied: u64,
    /// The commit index this replica knows.
    pub commit: u64,
    /// The last index of its log.
    pub last_index: u64,
    /// The index of its last snapshot (0: its log starts at its first entry).
    pub snapshot_index: u64,
    /// It was opened with nothing of its range and takes no entry until a snapshot is installed.
    pub awaiting_snapshot: bool,
    /// This core opened it ([`crate::ranges::Replicas::is_open`]).
    pub open: bool,
    /// The step of its move away from this core (007 FR-011), if it is leaving
    /// ([`crate::relocations::Relocations::stage`]).
    pub moving: Option<&'static str>,
    /// It goes on applying after a `Relocate` to another core, until its cut.
    pub lingering: bool,
    /// The index of the snapshot whose data it waits for (0: the range as its split left it),
    /// if it waits for one.
    pub wanted: Option<u64>,
    /// The range's flushed index in the LSM: after a restart the log replays from the next one.
    pub flushed: u64,
    /// A snapshot of the range waits for its data.
    pub waiting_data: bool,
    /// Snapshots whose data this core received from another and ingested since it started.
    pub ingested: u64,
    /// Exports this core keeps for others.
    pub exports: usize,
    /// The range's bounds as its state machine applied them (empty: no replica).
    pub bounds: (Vec<u8>, Vec<u8>),
    /// Replicas of this core whose data a checksum had rebuilt since it started (FR-014).
    pub rebuilt: u64,
    /// This replica is being rebuilt.
    pub rebuilding: bool,
}

/// The answer to a [`DataReq`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataReply {
    /// The write is confirmed at this mark.
    Put(Hlc),
    /// The value at `key`, if any.
    Get(Option<Vec<u8>>),
    /// The replica's state.
    Status(DataStatus),
    /// The answer to a [`DataReq::Replicas`], by range.
    Replicas(Vec<(GroupId, DataStatus)>),
    /// The answer to a [`DataReq::Cut`] (`None`: no replica, or no data to cut).
    Cut(Option<Vec<u8>>),
    /// The answer to a [`DataReq::Remote`].
    Remote(RemoteReply),
    /// The answer to a [`DataReq::Lsm`].
    Lsm(Box<LsmSizes>),
    /// The answer to a [`DataReq::Partial`].
    Partial(Folded),
}

/// Why a request of the node's handle failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataError {
    /// The range refused it or failed.
    Range(RangeError),
    /// No answer in time (the core is stopping or busy).
    NoAnswer,
    /// An answer of another kind (a defect of the core).
    Unexpected(String),
}

/// Where the answer to a request goes.
pub type DataSender = Sender<Result<DataReply, RangeError>>;

/// Who waits for a request of the host.
enum Client {
    /// The node's handle; with the range and the request, to forward it to the leader once.
    Local(DataSender, Option<(GroupId, RemoteReq)>),
    /// Another node's forwarded request; with the core of this node that received it, when that
    /// is another core (007 FR-011): the answer goes back through it.
    Remote(NodeId, u64, Option<u16>),
    /// The handle's scan for an aggregation's program (010 FR-034), of at most `.2` documents;
    /// with `.3`, a [`DataReq::Folds`] the core goes on with to the end of its span.
    Partial(DataSender, Fold, usize, Option<Box<Folding>>),
    /// The scan of the entries of a [`DataReq::FoldsByIndex`], for the handle `.0`: once it is
    /// back the core folds the span of their documents in range `.2` with `.1`, at the read
    /// concern of the scan. With when the core took the request, on its clock, and the mark of
    /// its command, which the scan and the fold read at (005 FR-044).
    Entries(
        DataSender,
        Fold,
        (GroupId, ReadConcern, Nanos, Option<Hlc>),
        teseladb_wire::commands::EntryKeys,
    ),
    /// A scan whose rows go through work for whoever asked (`.0`), of at most `.2` documents
    /// (010 FR-034): run here when this replica leads the range.
    Worked(Box<Client>, crate::pushed::Work, usize),
    /// The read of key `.1` of lookup `.0` (010 FR-027).
    Looked(u64, usize),
}

/// Where a request another node forwarded goes ([`DataCore::remote_target`]).
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteTarget {
    /// This core runs its range.
    Here(GroupId, RemoteReq),
    /// Core `.0` of the node runs its range: the request goes there, and its answer comes back
    /// through the core it reached (007 FR-011).
    Core(u16, GroupId, RemoteReq),
    /// It was answered at once: no core of the node runs its range, or it does not decode.
    Answered,
}

/// A kind of read a core serves, for [`core_reads`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreRead {
    /// A part of a scan whose documents go back as they are.
    Scan,
    /// A part of a scan folded by an aggregation's program (010 FR-034).
    Fold,
    /// A part of a scan whose documents go through a filter (010 FR-027).
    Filter,
    /// The keys of a batch of point reads (010 FR-027).
    Lookup,
    /// A part of a scan with a read preference (007 FR-013).
    FollowerScan,
    /// A point read.
    Point,
    /// A read that knows about transactions, a point or a scan (008 FR-003).
    Txn,
}

impl CoreRead {
    /// Every kind, in the order `/metrics` gives them.
    pub const ALL: [CoreRead; 7] = [
        CoreRead::Scan,
        CoreRead::Fold,
        CoreRead::Filter,
        CoreRead::Lookup,
        CoreRead::FollowerScan,
        CoreRead::Point,
        CoreRead::Txn,
    ];

    /// Its label in `/metrics`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            CoreRead::Scan => "scan",
            CoreRead::Fold => "fold",
            CoreRead::Filter => "filter",
            CoreRead::Lookup => "lookup",
            CoreRead::FollowerScan => "follower_scan",
            CoreRead::Point => "point",
            CoreRead::Txn => "txn",
        }
    }
}

/// The reads the cores took since the process started, by kind, and the documents they asked
/// for at most (the limit of a scan's part, the keys of a batch).
static CORE_READS: [std::sync::atomic::AtomicU64; CoreRead::ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CoreRead::ALL.len()];
static CORE_READ_DOCS: [std::sync::atomic::AtomicU64; CoreRead::ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CoreRead::ALL.len()];

fn note_core_read(kind: CoreRead, docs: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    CORE_READS[kind as usize].fetch_add(1, Relaxed);
    CORE_READ_DOCS[kind as usize].fetch_add(u64::try_from(docs).unwrap_or(u64::MAX), Relaxed);
}

/// The reads the cores took since the process started and the documents they asked for at
/// most, each by kind in the order of [`CoreRead::ALL`]: which requests make the cores scan
/// (002 run p51: 1,270 million documents scanned in 300 s, most of them with no known owner).
#[must_use]
pub fn core_reads() -> [(u64, u64); CoreRead::ALL.len()] {
    use std::sync::atomic::Ordering::Relaxed;
    std::array::from_fn(|i| (CORE_READS[i].load(Relaxed), CORE_READ_DOCS[i].load(Relaxed)))
}

/// Documents the cores read for the parts of aggregations, since the process started.
static FOLD_DOCS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The documents the cores read for the parts of aggregations they folded (010 FR-034), since
/// the process started: those of the blocks a part skipped by their zones are not read and do
/// not count (004 FR-039).
#[must_use]
pub fn fold_documents() -> u64 {
    FOLD_DOCS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn note_fold_documents(docs: usize) {
    let docs = u64::try_from(docs).unwrap_or(u64::MAX);
    FOLD_DOCS.fetch_add(docs, std::sync::atomic::Ordering::Relaxed);
}

/// Documents of those the cores read for the parts of aggregations that the program's filter
/// ruled out where they were read, and that were not copied, since the process started.
static FOLD_DOCS_PASSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The documents the cores read for the parts of aggregations and did not copy: the program's
/// filter ruled them out on their stored bytes (010 FR-027). They are among
/// [`fold_documents`].
#[must_use]
pub fn fold_documents_passed() -> u64 {
    FOLD_DOCS_PASSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Parts of a [`DataReq::Folds`] a core went on with itself, since the process started.
static FOLDS_GONE_ON: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Parts of the aggregations' scans the cores went on with themselves, without an answer to
/// the coordinator in between (010 FR-034), since the process started.
pub fn folds_gone_on() -> u64 {
    FOLDS_GONE_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Spans of an index scan's document keys a core left because they held more documents than
/// their cap.
static FOLDS_LEFT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The spans of an index scan's document keys the cores left since the process started: each
/// held more documents than its cap (010 FR-034).
pub fn folds_left() -> u64 {
    FOLDS_LEFT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The documents of the next part of a fold whose span may still examine `left` under its cap
/// (010 FR-034), when a part takes `limit`; `None` is a fold without a cap. One past the cap at
/// most: the part that passes it tells that the span holds more, and a part of its own size
/// could end the span past the cap and fold it whole.
pub(crate) fn part_under_cap(left: Option<usize>, limit: usize) -> usize {
    left.map_or(limit, |left| limit.min(left.saturating_add(1)))
}

/// A [`DataReq::Folds`] the core goes on with: its range, where its span ends, its read concern,
/// and the partial groups and documents of its parts so far.
struct Folding {
    g: GroupId,
    end: Vec<u8>,
    concern: ReadConcern,
    before: Vec<Arc<teseladb_exec::pipeline::PartialGroups>>,
    examined: usize,
    /// The scan of its next part, while it waits for its [`DataReq::FoldsNext`].
    next: Option<RemoteReq>,
    /// When the core took it, on the core's clock (012 FR-015).
    began: Nanos,
    /// The mark its command took for all its ranges, which every part reads at (005 FR-044); `None`: each part
    /// reads at the clock's.
    at: Option<Hlc>,
}

/// A lookup whose point reads the host runs: who waits, its keys and filter, and the reads
/// answered so far.
struct Gather {
    client: Client,
    keys: Vec<Vec<u8>>,
    filter: Option<Vec<u8>>,
    reads: Vec<Option<Result<RemoteReply, RangeError>>>,
    left: usize,
}

/// What a scan whose documents `program` folds knows of the ones it keeps (004 FR-039, 010
/// FR-027, FR-034): what rules out its data blocks by their zone maps, and which stored
/// documents the program may keep, so that the scan copies no other. `None` when the program
/// has no `$match` or its filter does not parse: every block is read and every document given.
fn block_filter(
    program: &teseladb_exec::pipeline::Program,
) -> Option<teseladb_range::host::ReaderFilter> {
    let filter = program.row_filter().filter(teseladb_exec::pipeline::RowFilter::filters)?;
    let filter = Rc::new(filter);
    let rows = filter.clone();
    let keep: teseladb_range::push::RowKeep = Rc::new(move |stored: &[u8]| rows.keeps(stored));
    let prune: teseladb_range::push::BlockFilter =
        Rc::new(move |zones: &dyn teseladb_keys::zone::Zones| filter.block_may_match(zones));
    Some((prune, Some(keep)))
}

/// The answer to a [`DataReq::Partial`] from the answer `r` of its scan of at most `limit`
/// documents: the program run over the rows, on this core. A leader that moved, or an answer
/// without rows, goes back as an error and the caller reads the range itself.
fn folded(
    r: Result<RemoteReply, RangeError>,
    fold: &Fold,
    limit: usize,
) -> Result<DataReply, RangeError> {
    match r? {
        RemoteReply::Rows(rows) => {
            let next = match (rows.len() >= limit, rows.last()) {
                (true, Some((k, _))) => Some([k.as_slice(), &[0]].concat()),
                _ => None,
            };
            note_fold_documents(rows.len());
            let groups = fold.0.run(&rows).map(Arc::new);
            Ok(DataReply::Partial(Folded {
                before: Vec::new(),
                groups,
                examined: rows.len(),
                next,
                left: false,
            }))
        }
        _ => Err(RangeError::Unavailable),
    }
}

/// The answer to a [`DataReq::Partial`] whose scan of at most `limit` documents took columns
/// (010 FR-033): the program run over its rows and batches, on this core.
fn folded_pieces(pieces: &[Piece], fold: &Fold, limit: usize) -> DataReply {
    let (inputs, examined, next) = inputs_of(pieces, limit);
    note_fold_documents(examined);
    let groups = fold.0.run_inputs(&inputs).map(Arc::new);
    DataReply::Partial(Folded { before: Vec::new(), groups, examined, next, left: false })
}

/// The inputs of a program from the pieces of a scan of at most `limit` documents, the documents
/// they hold and where the scan goes on when it stopped at its limit.
pub(crate) fn inputs_of(
    pieces: &[Piece],
    limit: usize,
) -> (Vec<teseladb_exec::pipeline::Input<'_>>, usize, Option<Vec<u8>>) {
    use teseladb_exec::pipeline::Input;
    let mut docs = 0;
    let inputs: Vec<Input<'_>> = pieces
        .iter()
        .filter_map(|p| match p {
            Piece::Row((_, (_, v))) => {
                docs += 1;
                Some(Input::Row(v))
            }
            Piece::Columns(c) => {
                docs += c.docs;
                Some(Input::Columns(c.view()))
            }
            // Examined where they were read, and none of them an input (010 FR-027).
            Piece::Passed(p) => {
                docs += p.docs;
                None
            }
        })
        .collect();
    let batches = pieces.iter().filter(|p| matches!(p, Piece::Columns(_))).count();
    crate::pushed::note_column_batches(batches);
    let passed: usize = pieces
        .iter()
        .map(|p| match p {
            Piece::Passed(p) => p.docs,
            Piece::Row(_) | Piece::Columns(_) => 0,
        })
        .sum();
    let passed = u64::try_from(passed).unwrap_or(u64::MAX);
    FOLD_DOCS_PASSED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
    let last = pieces.last().map(|p| match p {
        Piece::Row((k, _)) => k.as_slice(),
        Piece::Columns(c) => c.last.as_slice(),
        Piece::Passed(p) => p.last.as_slice(),
    });
    let next = last.filter(|_| docs >= limit).map(|k| [k, &[0]].concat());
    (inputs, docs, next)
}

/// Whether the range of `sm` holds some key of the documents of collection `coll`, by its bounds
/// as applied: only then do its counts speak of the collection (007 FR-039). A range that a
/// split left without the collection's keys names it in no count, and a reader whose routes are
/// older than the split would take that for a collection without documents.
/// Whether a range with `bounds` answers a count routed to the keys `span` (007 FR-039): only
/// when its asker's routes give it exactly its keys. A route older than a split gives it more,
/// and the asker, going on from the route's end, would skip the keys the range gave away; one
/// older than a merge gives it less, and the asker would count the range's documents twice.
/// `None`: a node of the version before asked, without a span.
fn counts_for(bounds: (&[u8], &[u8]), span: Option<(&[u8], &[u8])>) -> bool {
    span.is_none_or(|span| span == bounds)
}

/// The span of a count's request, borrowed.
fn span_of(span: &Option<(Vec<u8>, Vec<u8>)>) -> Option<(&[u8], &[u8])> {
    span.as_ref().map(|(start, end)| (start.as_slice(), end.as_slice()))
}

fn holds_documents(sm: &teseladb_range::sm::RangeSm, (tenant, collection): (u32, u32)) -> bool {
    use teseladb_keys::space::KeyBuilder;
    let (start, end) = sm.bounds();
    let docs = KeyBuilder::index_prefix(tenant, collection, 0);
    let docs_end = KeyBuilder::index_prefix(tenant, collection, 1);
    // A range without an end holds every key from its start on.
    start < docs_end.as_bytes() && (end.is_empty() || docs.as_bytes() < end)
}

/// The mutation of a put: the new value, whatever was there.
struct PutValue {
    key: Vec<u8>,
    value: Vec<u8>,
}

impl Mutation for PutValue {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let put = Put { key: self.key.clone(), value_type: DOCUMENT, value: self.value.clone() };
        Ok(Outcome { puts: vec![put], deletes: Vec::new(), change: Vec::new(), result: Vec::new() })
    }
}

/// Whose a disk operation of [`DataCore::poll_io`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IoOwner {
    /// The LSM's.
    Lsm,
    /// The snapshot transfers'.
    Transfer,
    /// The core changes' (007 FR-011).
    Relocate,
    /// The backups' and restores' (007 FR-021).
    Backup,
}

/// The data ranges of a core.
pub struct DataCore {
    me: NodeId,
    host: RangeHost,
    lsm: Rc<RefCell<Lsm>>,
    clients: BTreeMap<ReqId, Client>,
    /// Lookups waiting for their point reads, by number.
    lookups: BTreeMap<u64, Gather>,
    /// The number of the next lookup.
    next_lookup: u64,
    /// Requests forwarded to a range's leader: who waits, the range and the node asked.
    forwarded: BTreeMap<OpId, (DataSender, GroupId, NodeId)>,
    /// Answers to requests of other nodes that another core of this node received and this core
    /// served, with that core, which sends them on its connection (007 FR-011).
    relayed: Vec<(u16, (NodeId, u64), Bytes)>,
    /// Scans with a read preference forwarded to a candidate, with the request whose next
    /// candidate a refusal tries (007 FR-013).
    follower_forwards: BTreeMap<OpId, (DataSender, GroupId, RemoteReq)>,
    /// The wall clock of the last call, for a scan that passes to its next candidate.
    wall_ms: u64,
    /// Where each range's leader is.
    router: Router,
    /// This core's replicas: created and opened as Group 0 gives them, changed and split by their
    /// leaders.
    replicas: Replicas,
    transfers: Transfers,
    /// The sums of the replicas on their way to the leaders, and the rebuilds (FR-014).
    checksums: Checksums,
    /// The reference server's UUID of each collection, by its identifier (from Group 0's catalog).
    collections: BTreeMap<u32, [u8; 16]>,
    /// The merges of this core's ranges (007 FR-009).
    merges: Merges,
    /// What the leaders of this core's ranges do with the leader their descriptor names (007
    /// FR-010).
    leaders: Leaders,
    /// Group 0 commands for core 0 (`ReplicasSettled`, `SplitRange`, `CompleteSplit`, the
    /// merges').
    group0: Vec<Group0Command>,
    /// When the memtable is flushed for an idle core or for a snapshot a replica waits for.
    idle: IdleFlush,
    /// The memtables it asked its storage to flush before they were full, by cause, in the
    /// order of [`FLUSH_CAUSES`].
    flushes_asked: [u64; 6],
    /// Since when each replica has waited for a snapshot with none on its way.
    unserved: BTreeMap<GroupId, Nanos>,
    /// The core changes of this core's ranges (007 FR-011).
    relocations: Relocations,
    /// The replicas of this core removed from their range (007 FR-041).
    removals: Removals,
    /// Backups and restores of the ranges this core leads (007 FR-021).
    backups: Backups,
    /// Who waits for each answer of `backups`.
    backup_clients: BTreeMap<u64, Client>,
    /// The identifier of the next request of `backups`.
    backup_next: u64,
    /// The failure of the core's LSM was written to the log.
    failure_told: bool,
    /// When the LSM learns the live bytes of the core's ranges next.
    live_at: Nanos,
    /// The compactions `compact` asked for (DV-017): the bytes of the files when each was asked,
    /// and who waits for the bytes it freed.
    compactions: BTreeMap<u64, (u64, teseladb_io::engine::answer::Sender<u64>)>,
    /// Its part in what the node's cores hold together (012 FR-018, FR-019), and when it counts
    /// it next.
    pressure: Option<(CorePressure, Nanos)>,
    /// The LSM left background work that waits for no disk operation (004 FR-030).
    lsm_more: bool,
    /// The [`DataReq::Folds`] this core goes on with, by number, until their next part runs.
    folds: BTreeMap<u64, (DataSender, Fold, usize, Box<Folding>)>,
    /// Their numbers whose [`DataReq::FoldsNext`] the core still has to send to itself.
    folds_due: Vec<u64>,
    /// The number of the next of them.
    next_fold: u64,
    /// When the core next writes the state of its LSM's background work to the log, while ranges
    /// change core ([`PROBE_EVERY`]).
    probe_at: Nanos,
}

/// How often a core writes the state of its LSM's background work to the log while it has
/// exports, ingestions or clearings queued or running (lane STOR4): the log tells what held them.
const PROBE_EVERY: Nanos = Nanos::from_secs(5);

impl DataCore {
    /// The data ranges of core `core` of node `me` over `lsm`; the node's `clock` gives the marks
    /// and `split_bytes` is the size at which a range splits.
    pub fn new(
        me: NodeId,
        core: u16,
        lsm: Rc<RefCell<Lsm>>,
        clock: NodeClock,
        transfers: Transfers,
        split_bytes: u64,
    ) -> DataCore {
        DataCore {
            me,
            host: RangeHost::new(lsm.clone(), clock),
            lsm,
            clients: BTreeMap::new(),
            lookups: BTreeMap::new(),
            next_lookup: 0,
            forwarded: BTreeMap::new(),
            relayed: Vec::new(),
            follower_forwards: BTreeMap::new(),
            wall_ms: 0,
            router: Router::new(ROUTER_ATTEMPTS),
            replicas: Replicas::new(me, core, split_bytes),
            transfers,
            checksums: Checksums::new(me),
            merges: Merges::new(me, MERGE_BYTES, MERGE_COLD),
            leaders: Leaders::default(),
            collections: BTreeMap::new(),
            group0: Vec::new(),
            idle: IdleFlush::default(),
            flushes_asked: [0; 6],
            unserved: BTreeMap::new(),
            relocations: Relocations::new(core, PathBuf::from("relocate"), Hosting::default()),
            removals: Removals::new(me, core),
            backups: Backups::new(PathBuf::from("backup"), 0),
            backup_clients: BTreeMap::new(),
            backup_next: 0,
            failure_told: false,
            live_at: Nanos::ZERO,
            compactions: BTreeMap::new(),
            pressure: None,
            lsm_more: false,
            folds: BTreeMap::new(),
            folds_due: Vec::new(),
            next_fold: 0,
            probe_at: Nanos::ZERO,
        }
    }

    /// Leaves the flushes and compactions of the core's LSM for a later turn while `hold` (012
    /// FR-030): the core has messages to take first.
    pub fn hold_background(&mut self, hold: bool) {
        self.lsm.borrow_mut().hold_background(hold);
    }

    /// Whether the LSM has background work that waits for no disk operation (004 FR-030): the
    /// core's loop comes back to [`DataCore::poll_io`] without sleeping, and serves what
    /// arrived meanwhile between two steps of that work.
    pub fn has_more(&self) -> bool {
        self.lsm_more
    }

    /// The core counts its memtables and its log with the node's other cores, and flushes for
    /// the node when `node` asks (012 FR-018, FR-019).
    pub fn with_pressure(mut self, node: Arc<NodePressure>) -> DataCore {
        self.pressure = Some((CorePressure::new(node), Nanos::ZERO));
        self
    }

    /// Compacts the core's LSM for `compact` (DV-017, H-054): `reply` gets the bytes of files it
    /// freed once the memtable is in files and every file was compacted.
    pub fn compact(&mut self, reply: teseladb_io::engine::answer::Sender<u64>) {
        let mut lsm = self.lsm.borrow_mut();
        let before = lsm.metrics().level_bytes.iter().sum::<u64>();
        let id = lsm.compact_now();
        self.compactions.insert(id, (before, reply));
    }

    /// The bytes of the files the core's LSM no longer uses and that stay on disk until their
    /// readers let them go, for `compact` with `dryRun` (DV-017).
    pub fn unused_file_bytes(&self) -> u64 {
        self.lsm.borrow().unused_file_bytes()
    }

    /// Core changes with their files under `dir` and the node's table of which cores hold each
    /// range (007 FR-011); with `link`, the node's cores share one file system and a range that
    /// changes core hands over its whole files as hard links (004 FR-033).
    pub fn with_relocations(mut self, dir: PathBuf, hosting: Hosting, link: bool) -> DataCore {
        let core = self.replicas.core();
        self.replicas.set_hosting(hosting.clone());
        let relocations = Relocations::new(core, dir, hosting);
        self.relocations = if link { relocations.linking() } else { relocations };
        self
    }

    /// The node's cores, among which the new half of a split by load moves (007 FR-040).
    pub fn with_cores(mut self, cores: u16) -> DataCore {
        self.replicas.set_cores(cores);
        self
    }

    /// Publishes the views of the ranges this core leads in `views`, which the node's client
    /// workers read (005 FR-028).
    pub fn with_views(mut self, views: teseladb_range::view::RangeViews) -> DataCore {
        self.host.set_views(views);
        self
    }

    /// The views this core publishes of the ranges it leads, for the reads served without it (005 FR-028).
    pub fn views(&self) -> teseladb_range::view::RangeViews {
        self.host.views()
    }

    /// A client worker served reads of range `g` without this core (005 FR-028). They are not
    /// load for the range's split (007 FR-006): on one node the split would move its half to
    /// another core (FR-040) for reads that use no core, each move leaving its keys unserved
    /// for a moment (H-051 of the native tests), and with other nodes it would send those
    /// reads to another node.
    pub fn read_outside(&mut self, g: GroupId, now: Nanos) {
        self.host.read_outside(g, now);
    }

    /// Backups and restores with their files under `dir`; `nonce` tells this life's file names
    /// from an earlier one's (007 FR-021).
    pub fn with_backups(mut self, dir: PathBuf, nonce: u64) -> DataCore {
        self.backups = Backups::new(dir, nonce);
        self
    }

    /// Runs a backup's or a restore's request `r` for range `g` for `client`.
    fn backup_request(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, r): (GroupId, RemoteReq),
        client: Client,
        at: (Nanos, u64),
    ) {
        // A replica that still waits for its first snapshot, or for the data of the one it
        // installed, keeps the restore's files staged until it has it (007 FR-021): that
        // snapshot holds the range as it was before the restore and would drop them.
        let incomplete = || {
            core.state_machine(g).is_some_and(StateMachine::needs_snapshot)
                || self.transfers.waiting_for(g)
        };
        if matches!(r, RemoteReq::RestoreIngest { .. }) && incomplete() {
            let not_yet = Ok(RemoteReply::Restored { done: false });
            self.send_answer(core, client, not_yet, at.0);
            return;
        }
        self.backup_next += 1;
        let id = self.backup_next;
        self.backup_clients.insert(id, client);
        self.backups.request((core, &mut self.host), id, (g, r), at);
        self.answer(core, at.0);
    }

    /// A core change message from another core of the node.
    pub fn on_relocate(&mut self, core: &mut MultiRaftCore<CoreSm>, msg: RelocateMsg) {
        let lsm = self.lsm.clone();
        self.relocations.on_message(core, &mut self.replicas, &lsm, msg);
    }

    /// The other core of the node that runs range `g`, if one does (007 FR-011).
    pub fn holder(&self, g: GroupId) -> Option<u16> {
        self.relocations.holder(g)
    }

    /// The leader of range `g` said this node left it (007 FR-041): the replica of this core, if
    /// it has one, goes at the next poll.
    pub fn on_retire(&mut self, g: GroupId) {
        self.removals.told(g);
    }

    /// The nodes that left a range this core leads and still reach it, each with the range: each
    /// is told it left (007 FR-041).
    pub fn take_retires(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        now: Nanos,
    ) -> Vec<(NodeId, GroupId)> {
        let outsiders = core.take_outsiders();
        if outsiders.is_empty() {
            return Vec::new();
        }
        self.removals.tell(outsiders, &self.replicas, now)
    }

    /// Core change messages for other cores of the node, with their core.
    pub fn take_relocate_msgs(&mut self) -> Vec<(u16, RelocateMsg)> {
        self.relocations.take_msgs()
    }

    /// A core change message for core `to` that could not leave: it goes on a later turn.
    pub fn requeue_relocate(&mut self, to: u16, msg: RelocateMsg) {
        self.relocations.requeue(to, msg);
    }

    /// Ranges merge below `bytes` of live data each, once no write reached them for `cold`
    /// (FR-009; tests shorten it).
    pub fn with_merges(self, bytes: u64, cold: Nanos) -> DataCore {
        DataCore { merges: Merges::new(self.me, bytes, cold), ..self }
    }

    /// Another node asks whether this node's replica of `range` is frozen for `merge` with its
    /// data on disk (FR-009).
    pub fn on_merge_probe(
        &self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        of: (GroupId, u64),
        now: Nanos,
    ) {
        let answer = crate::merges::probe_answer((core, &self.lsm.borrow(), &self.host), of, now);
        core.answer_forward(from.0, from.1, answer);
    }

    /// Operations per second the ranges this core leads served in the last whole second (007
    /// FR-010).
    pub fn ops(&self, core: &MultiRaftCore<CoreSm>) -> u64 {
        core.group_ids().into_iter().map(|g| self.host.load(g)).sum()
    }

    /// The core's data files with column pieces, plus one while it still writes them (025
    /// FR-056, `Lsm::column_pieces_left`).
    pub fn column_pieces_left(&self) -> u64 {
        u64::try_from(self.lsm.borrow().column_pieces_left()).unwrap_or(u64::MAX)
    }

    /// Group 0's ranges changed (from core 0).
    pub fn set_ranges(&mut self, ranges: &Ranges) {
        // Before any range opens or sends a snapshot: what every node reads (025 FR-056).
        // The cold tier's section and the 0.2.2 layout of the local key of counts follow format 6;
        // the exact counts at the end of a snapshot follow format 7 (007 FR-039).
        self.lsm.borrow_mut().set_newer_range_state(!ranges.older_range_state);
        self.lsm.borrow_mut().set_snapshot_counts(ranges.snapshot_counts);
        // A snapshot's data says the last entry it holds once every node reads format 8.
        self.transfers.set_stated(ranges.stated_index);
        self.router.set_non_voting(ranges.non_voting.clone());
        self.router.refresh_ranges(ranges.descs.iter());
        self.leaders.set(ranges);
        self.replicas.set(ranges);
        self.relocations.set_intents(&ranges.relocations);
        self.host.set_moving(self.relocations.leaving());
        self.host.set_counted_writes(ranges.counted_writes);
        self.host.set_reaching_records(ranges.reaching_records);
        self.host.set_local_ids(ranges.local_ids);
        self.host.set_counted_resolutions(ranges.counted_resolutions);
        self.host.set_sized_counts(ranges.sized_counts);
        // The column pieces every node reads (025 FR-056) whose measure let them in (FR-059), unless a
        // measurement run pinned them.
        self.lsm.borrow_mut().set_column_pieces_by_versions(ranges.column_pieces);
        self.collections.clone_from(&ranges.collections);
        if let Some(ms) = ranges.history_ms {
            self.host.set_gc_ttl_ms(ms);
        }
        if let Some(ops) = ranges.load_split_ops {
            self.host.set_load_split_ops(ops);
        }
        self.merges.set_off(ranges.automerge_off);
    }

    /// The Group 0 commands for core 0 since the last call.
    pub fn take_group0(&mut self) -> Vec<Group0Command> {
        std::mem::take(&mut self.group0)
    }

    /// The range of this core that holds `key` on this node.
    fn local_range(&self, key: &[u8]) -> Option<GroupId> {
        self.router.table().lookup(key).map(|e| e.group).filter(|g| self.host_has(*g))
    }

    fn host_has(&self, g: GroupId) -> bool {
        self.replicas.is_open(g)
    }

    /// A request of the node's handle.
    pub fn request(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        req: DataReq,
        reply: DataSender,
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
        let id = match req {
            DataReq::Cut(g) => {
                let sm = core.state_machine(g).and_then(CoreSm::range);
                let cut = sm
                    .and_then(|s| self.lsm.borrow().interval_size(s.bounds().0, s.bounds().1).cut);
                let _ = reply.send(Ok(DataReply::Cut(cut)));
                return;
            }
            DataReq::Status(g) => {
                let _ = reply.send(Ok(DataReply::Status(self.status(core, g))));
                return;
            }
            DataReq::Replicas => {
                let all = core
                    .group_ids()
                    .into_iter()
                    .filter(|g| core.state_machine(*g).and_then(CoreSm::range).is_some())
                    .map(|g| (g, self.status(core, g)))
                    .collect();
                let _ = reply.send(Ok(DataReply::Replicas(all)));
                return;
            }
            DataReq::Lsm => {
                let latch_waits = self
                    .replicas
                    .open_ranges()
                    .filter_map(|g| self.host.metrics(core, g, now))
                    .map(|m| m.latch_waits)
                    .sum();
                let m = self.lsm.borrow().metrics();
                let sizes = LsmSizes {
                    level_bytes: m.level_bytes,
                    history_bytes: m.history_bytes,
                    level_versions: m.level_versions,
                    level_blocks: m.level_blocks,
                    history_shape: (m.history_versions, m.history_blocks),
                    block_bytes_written: m.block_bytes_written,
                    value_blocks_dropped: m.value_blocks_dropped_total,
                    flushes_asked: self.flushes_asked,
                    level_files: m.level_files,
                    memtable_bytes: m.memtable_bytes,
                    cache_bytes: m.cache_bytes,
                    shared_cache_bytes: m.shared_cache_bytes,
                    shared_cache_kind_bytes: m.shared_cache_kind_bytes,
                    retired_cache_bytes: m.retired_cache_bytes,
                    unused_file_bytes: m.unused_file_bytes,
                    cache_hits: m.cache_hits_total,
                    cache_misses: m.cache_misses_total,
                    compactions: m.compactions_total,
                    freezes: (m.freezes_full_total, m.freezes_asked_total),
                    live_bytes: m.live_bytes,
                    full_after: m.full_after,
                    latch_waits,
                    log_disk_bytes: core.store().wal_disk_bytes(),
                    log_memory_bytes: core.store().entries_bytes(),
                    write_amp_milli: (m.write_amp * 1000.0) as u64,
                    stalls: m.stalls_total,
                    rejects: m.rejects_total,
                    user_bytes: m.user_bytes_total,
                    level_written: m.level_written_total,
                    value_written: m.value_written_total,
                };
                let _ = reply.send(Ok(DataReply::Lsm(Box::new(sizes))));
                return;
            }
            DataReq::Put { key, value, wc } => {
                let Some(g) = self.local_range(&key) else {
                    let _ = reply.send(Err(RangeError::OutOfRange));
                    return;
                };
                let keys = vec![key.clone()];
                let w = WriteReq { g, keys, m: Box::new(PutValue { key, value }), dedup: None, wc };
                self.host.mutate(core, w, now, wall_ms)
            }
            DataReq::Get { key } => {
                let Some(g) = self.local_range(&key) else {
                    let _ = reply.send(Err(RangeError::OutOfRange));
                    return;
                };
                self.host.get(core, g, &key, ReadConcern::Linearizable, now, wall_ms)
            }
            DataReq::Remote(g, r @ RemoteReq::FollowerScan { .. }) => {
                self.follower_scan(core, g, r, reply, (now, wall_ms));
                return;
            }
            DataReq::At(node, g, r) if node != self.me => {
                // The request names its replica, which may still be a learner the router does
                // not count among the voters: it goes there and nowhere else.
                self.send_to(core, (g, r), reply, node, now);
                return;
            }
            DataReq::Partial(g, r, fold) => {
                self.fold(core, (g, r, fold, None), reply, (now, wall_ms, now));
                return;
            }
            DataReq::Folds(g, r, fold) => {
                self.fold(core, (g, r, fold, Some(None)), reply, (now, wall_ms, now));
                return;
            }
            DataReq::FoldsAt(g, r, fold, at) => {
                self.fold(core, (g, r, fold, Some(Some(at))), reply, (now, wall_ms, now));
                return;
            }
            DataReq::FoldsByIndex(g, r, fold, keys, at) => {
                self.fold_by_index(core, (g, r, fold, keys), reply, (now, wall_ms, at));
                return;
            }
            DataReq::FoldsNext(id) => {
                drop(reply);
                self.fold_next(core, id, (now, wall_ms));
                return;
            }
            DataReq::At(_, g, r) | DataReq::Remote(g, r) => {
                if !self.host_has(g) {
                    // No replica here (or not open yet): straight to the leader the router knows.
                    self.forward(core, g, r, reply, NodeId(0), now);
                    return;
                }
                let client = Client::Local(reply, Some((g, r.clone())));
                self.run(core, (g, r), client, (now, wall_ms));
                return;
            }
        };
        self.clients.insert(id, Client::Local(reply, None));
        self.answer(core, now);
    }

    /// Forwards a request for range `g` to its leader: `hint` if it is one of the range's voters
    /// other than this node, or the leader the router knows.
    fn forward(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        g: GroupId,
        r: RemoteReq,
        to: DataSender,
        hint: NodeId,
        now: Nanos,
    ) {
        let voters = self.router.table().entry(g).map(|e| e.voters.clone()).unwrap_or_default();
        let target = Some(hint)
            .filter(|n| *n != self.me && voters.contains(n))
            .or_else(|| self.router.route_group(g).map(|t| t.node).filter(|n| *n != self.me))
            .or_else(|| voters.iter().copied().find(|n| *n != self.me));
        let Some(node) = target else {
            // No other replica to ask: the range has no reachable leader yet.
            let _ = to.send(Err(RangeError::NotLeader { hint: NodeId(0) }));
            return;
        };
        self.send_to(core, (g, r), to, node, now);
    }

    /// Sends request `r` for range `g` to `node`; its answer goes to `to`.
    fn send_to(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, r): (GroupId, RemoteReq),
        to: DataSender,
        node: NodeId,
        now: Nanos,
    ) {
        let body = Request::Data(encode_for(g, &r)).encode();
        let op = core.forward(node, Bytes::from_vec(body), now);
        self.forwarded.insert(op, (to, g, node));
    }

    /// A scan with a read preference: on its first candidate, here or forwarded; a candidate that
    /// cannot serve it (no replica here, a closed mark too old) passes it to the next one, and the
    /// last refusal goes back to the caller (007 FR-013).
    fn follower_scan(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        g: GroupId,
        mut r: RemoteReq,
        reply: DataSender,
        (now, wall_ms): (Nanos, u64),
    ) {
        // A request without candidates goes where any other request of the range goes.
        let RemoteReq::FollowerScan { nodes, .. } = &mut r else {
            self.request(core, DataReq::Remote(g, r), reply, (now, wall_ms));
            return;
        };
        // This node is skipped without a replica, and when it leads the range and the request
        // does not let the leader serve it (`secondary`, which never reads the primary).
        let leads = core.status(g).is_some_and(|st| st.role == Role::Leader);
        while nodes.first().is_some_and(|(n, leader_ok)| {
            *n == self.me && (!self.host_has(g) || (leads && !*leader_ok))
        }) {
            nodes.remove(0);
        }
        let Some(&(node, _)) = nodes.first() else {
            let _ = reply.send(Err(RangeError::NotLeader { hint: NodeId(0) }));
            return;
        };
        if node == self.me {
            let client = Client::Local(reply, Some((g, r.clone())));
            self.run(core, (g, r), client, (now, wall_ms));
            return;
        }
        let body = Request::Data(encode_for(g, &r)).encode();
        let op = core.forward(node, Bytes::from_vec(body), now);
        self.follower_forwards.insert(op, (reply, g, r));
    }

    /// The scan `r` without its first candidate, which refused it.
    fn next_candidate(r: RemoteReq) -> RemoteReq {
        match r {
            RemoteReq::FollowerScan {
                start,
                end,
                limit,
                max_stale_ms,
                mut nodes,
                backward,
                at,
            } => {
                if !nodes.is_empty() {
                    nodes.remove(0);
                }
                RemoteReq::FollowerScan { start, end, limit, max_stale_ms, nodes, backward, at }
            }
            other => other,
        }
    }

    /// Runs a write or a scan on the host.
    fn run(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, r): (GroupId, RemoteReq),
        client: Client,
        (now, wall_ms): (Nanos, u64),
    ) {
        // A write the core's free memory cannot hold is refused before it starts.
        if let Err(e) = crate::write_admission::admit(&r, crate::write_admission::core_room()) {
            self.send_answer(core, client, Err(e), now);
            return;
        }
        let id = match r {
            RemoteReq::Write { keys, mutation, dedup, wc, deadline, prepared } => {
                // Decoded only if the host has to evaluate it (005 FR-035); a mutation that
                // does not decode fails inside the host as a refused one.
                let m: Box<dyn Mutation> = Box::new(Sent::new(mutation, prepared.0.map(|p| *p)));
                let w = WriteReq { g, keys, m, dedup, wc };
                match deadline {
                    Some(d) => self.host.mutate_until(core, w, d, (now, wall_ms)),
                    None => self.host.mutate(core, w, now, wall_ms),
                }
            }
            RemoteReq::Scan { start, end, limit, concern, backward } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                let folds = matches!(client, Client::Partial(..));
                note_core_read(if folds { CoreRead::Fold } else { CoreRead::Scan }, limit);
                // An aggregation's part takes the columns of the fields its program reads (010
                // FR-033) and passes over the blocks its `$match`es rule out (004 FR-039).
                let (want, prune) = match &client {
                    Client::Partial(_, fold, ..) => (fold.0.columns(), block_filter(&fold.0)),
                    _ => (None, None),
                };
                // The part of a fold at its command's mark (005 FR-044) is read at that mark, and
                // so are the entries of the index it folds by.
                let at = match &client {
                    Client::Partial(_, _, _, Some(folding)) => folding.at,
                    Client::Entries(_, _, (_, _, _, at), _) => *at,
                    _ => None,
                };
                match at {
                    Some(at) => {
                        let spec = ReadSpec {
                            g,
                            key: start,
                            scan: Some((end, limit)),
                            backward,
                            at: Some(at),
                            concern: ReadConcern::Majority,
                            view: teseladb_range::push::TxnView::default(),
                            uncertain_to: None,
                        };
                        match prune {
                            Some(filter) => {
                                self.host.scan_pruned_at(core, (spec, filter), now, wall_ms)
                            }
                            None => self.host.read_with(core, spec, now, wall_ms),
                        }
                    }
                    None => {
                        let req = ScanReq { g, start, end, concern, limit, backward };
                        self.scan_for(core, req, (want, prune), (now, wall_ms))
                    }
                }
            }
            // The scan as any other on the leader; its rows go through the work (010 FR-034).
            // A SQL fragment's filtered part at its statement's mark, which the range's view did not
            // serve: read at that mark, past the blocks the filter's zone maps rule out (025 FR-052).
            RemoteReq::Pushed {
                start,
                end,
                limit,
                work: work @ crate::pushed::Work::FilterAt(..),
                ..
            } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                note_core_read(CoreRead::Filter, limit);
                let crate::pushed::Work::FilterAt(at, _) = &work else { return };
                let Some(filter) = work.block_filter(&start) else {
                    // A filter that does not parse: the reader reads the part itself.
                    let worked = crate::pushed::Worked::Declined;
                    self.send_answer(core, client, Ok(RemoteReply::Pushed(worked)), now);
                    return;
                };
                let spec = ReadSpec {
                    g,
                    key: start,
                    scan: Some((end, limit)),
                    backward: false,
                    at: Some(*at),
                    concern: ReadConcern::Majority,
                    view: teseladb_range::push::TxnView::default(),
                    uncertain_to: None,
                };
                let id = self.host.scan_pruned_at(core, (spec, filter), now, wall_ms);
                self.clients.insert(id, Client::Worked(Box::new(client), work, limit));
                self.answer(core, now);
                return;
            }
            // A fold's part at the one mark of the command that asks, which its node sends to
            // this range's leader (005 FR-044): the scan exactly at that mark, its rows through
            // the program.
            RemoteReq::Pushed {
                start,
                end,
                limit,
                work: work @ crate::pushed::Work::FoldAt(..),
                ..
            } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                note_core_read(CoreRead::Fold, limit);
                let crate::pushed::Work::FoldAt(at, _) = &work else { return };
                let spec = ReadSpec {
                    g,
                    key: start,
                    scan: Some((end, limit)),
                    backward: false,
                    at: Some(*at),
                    concern: ReadConcern::Majority,
                    view: teseladb_range::push::TxnView::default(),
                    uncertain_to: None,
                };
                let id = self.host.read_with(core, spec, now, wall_ms);
                self.clients.insert(id, Client::Worked(Box::new(client), work, limit));
                self.answer(core, now);
                return;
            }
            RemoteReq::Pushed { start, end, limit, concern, work } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                let req = ScanReq { g, start, end, concern, limit, backward: false };
                let (want, prune) = match &work {
                    crate::pushed::Work::Fold(p) | crate::pushed::Work::FoldAt(_, p) => {
                        note_core_read(CoreRead::Fold, limit);
                        match teseladb_exec::pipeline::Program::decode(p) {
                            Some(p) => (p.columns(), block_filter(&p)),
                            None => (None, None),
                        }
                    }
                    crate::pushed::Work::Filter(_) | crate::pushed::Work::FilterAt(..) => {
                        note_core_read(CoreRead::Filter, limit);
                        (None, None)
                    }
                };
                let id = self.scan_for(core, req, (want, prune), (now, wall_ms));
                self.clients.insert(id, Client::Worked(Box::new(client), work, limit));
                self.answer(core, now);
                return;
            }
            // A point read of each key, answered together once all of them are (010 FR-027).
            RemoteReq::Lookup { keys, concern, filter, at } => {
                note_core_read(CoreRead::Lookup, keys.len());
                self.lookup(core, g, (keys, concern, filter, at), client, (now, wall_ms));
                return;
            }
            // The leader scans as for `primary`; a follower at its closed mark. The replica that
            // leads serves it as the leader even when the router did not know it led yet, if the
            // request lets the leader serve it (each candidate's flag); `follower_scan` skipped it
            // otherwise.
            RemoteReq::FollowerScan { start, end, limit, max_stale_ms, backward, at, .. } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                note_core_read(CoreRead::FollowerScan, limit);
                let leads = core.status(g).is_some_and(|st| st.role == Role::Leader);
                if leads && at.is_some() {
                    // A SQL statement's scan at its mark (025 T074b), on the leader: exactly at the mark.
                    let spec = ReadSpec {
                        g,
                        key: start,
                        scan: Some((end, limit)),
                        backward,
                        at,
                        concern: ReadConcern::Majority,
                        view: teseladb_range::push::TxnView::default(),
                        uncertain_to: None,
                    };
                    self.host.read_with(core, spec, now, wall_ms)
                } else if leads {
                    let concern = ReadConcern::Majority;
                    let req = ScanReq { g, start, end, concern, limit, backward };
                    self.host.scan(core, req, now, wall_ms)
                } else {
                    let view = teseladb_range::push::TxnView::default();
                    let scan = Some((end, limit));
                    let concern = ReadConcern::Local;
                    let spec = ReadSpec {
                        g,
                        key: start,
                        scan,
                        backward,
                        // A follower reads at the statement's mark once a closed mark it applied covers it; at
                        // its highest closed mark without one (007 FR-012).
                        at,
                        concern,
                        view,
                        uncertain_to: None,
                    };
                    self.host.read_follower(core, spec, max_stale_ms, now, wall_ms)
                }
            }
            RemoteReq::Read { key, at: Some(at) } => {
                note_core_read(CoreRead::Point, 1);
                self.host.get_at(core, g, &key, at, now, wall_ms)
            }
            // The leader takes the mark under its clock rule (D-003, D-069).
            RemoteReq::Read { key, at: None } => {
                note_core_read(CoreRead::Point, 1);
                self.host.get(core, g, &key, ReadConcern::Majority, now, wall_ms)
            }
            // A read that knows about transactions whose intents it met (008 FR-003).
            RemoteReq::ReadWith { key, scan, backward, at, concern, view, uncertain_to } => {
                let scan =
                    scan.map(|(end, limit)| (end, usize::try_from(limit).unwrap_or(usize::MAX)));
                note_core_read(CoreRead::Txn, scan.as_ref().map_or(1, |(_, limit)| *limit));
                let spec = ReadSpec { g, key, scan, backward, at, concern, view, uncertain_to };
                self.host.read_with(core, spec, now, wall_ms)
            }
            RemoteReq::ScanRows(scan) => {
                let (spec, how) = scan.spec(g);
                note_core_read(CoreRead::Txn, spec.scan.as_ref().map_or(1, |(_, limit)| *limit));
                self.host.scan_rows(core, (spec, how), now, wall_ms)
            }
            // Every request of a transaction waits for the range's majority (008), but its intents,
            // which answer once in the leader's log: the coordinator checks they were applied
            // before it commits (FR-021, D-160).
            RemoteReq::Txn { op, deadline } => {
                let wc = match op {
                    // Those of a batch that commits next wait for the majority like the rest:
                    // their answer says they are applied and no check follows (D-192).
                    teseladb_range::host::TxnOp::PutIntents { settled: false, .. } => {
                        WriteConcern { w: W::Nodes(1), j: false }
                    }
                    _ => WriteConcern { w: W::Majority, j: true },
                };
                let req = TxnReq { g, op, wc };
                match deadline {
                    Some(d) => self.host.txn_until(core, req, d, (now, wall_ms)),
                    None => self.host.txn(core, req, now, wall_ms),
                }
            }
            RemoteReq::TxnSoon { op, deadline } => {
                let req = TxnReq { g, op, wc: WriteConcern { w: W::Nodes(1), j: false } };
                match deadline {
                    Some(d) => self.host.txn_until(core, req, d, (now, wall_ms)),
                    None => self.host.txn(core, req, now, wall_ms),
                }
            }
            // A change stream's read, on the leader (014 FR-003).
            RemoteReq::Changes { start, end, from, at } => {
                self.host.changes(core, ChangesReq { g, start, end, from, at }, now)
            }
            // A resharding's write fence, on the leader (018 FR-002).
            RemoteReq::Fence { start, end, on } => self.host.fence(core, (g, start, end), on, now),
            // The archive's range commands, on the leader (025 FR-065).
            RemoteReq::Archive { cmd } => match teseladb_range::command::Command::decode(&cmd) {
                Ok(cmd) => self.host.archive(core, g, cmd, now),
                Err(_) => {
                    let e = RangeError::Mutation(teseladb_range::host::MutationError(
                        "an archive command that does not decode".to_owned(),
                    ));
                    self.send_answer(core, client, Err(e), now);
                    return;
                }
            },
            // The range's archive state, from its leader's state machine at once (025 FR-065).
            RemoteReq::ArchiveState => {
                let st = core.status(g);
                let leads =
                    st.as_ref().is_some_and(|s| s.role == Role::Leader) && core.leader_ready(g);
                let hint = st.map_or(NodeId(0), |s| s.leader);
                let sm = core.state_machine(g).and_then(CoreSm::range).filter(|_| leads);
                let r = sm.map(|sm| {
                    let (start, end) = sm.bounds();
                    RemoteReply::ArchiveState {
                        archive: sm.archive().encode(),
                        start: start.to_vec(),
                        end: end.to_vec(),
                        applied: teseladb_range::sm::RangeState::applied_mark(sm),
                        gc: teseladb_range::sm::RangeState::gc_threshold(sm),
                    }
                });
                self.send_answer(core, client, r.ok_or(RangeError::NotLeader { hint }), now);
                return;
            }
            // A command's statement barrier, on the leader (005 FR-036).
            RemoteReq::Barrier { entries, wc } => {
                let req = teseladb_range::host::BarrierReq { g, entries, wc };
                self.host.barrier(core, req, now)
            }
            // The derived writes of an index, from the leader's state machine at once (026 FR-065).
            RemoteReq::Derived { index, asker, pending, read } => {
                let st = core.status(g);
                let leads =
                    st.as_ref().is_some_and(|s| s.role == Role::Leader) && core.leader_ready(g);
                let hint = st.map_or(NodeId(0), |s| s.leader);
                let sm = core.state_machine(g).and_then(CoreSm::range).filter(|_| leads);
                // Only the leader's own embedding leader takes the waiting versions.
                let pending = if asker == self.me { pending } else { 0 };
                let r = sm.map(|sm| {
                    RemoteReply::Rows(crate::embed_driver::serve(sm, index, pending, &read))
                });
                self.send_answer(core, client, r.ok_or(RangeError::NotLeader { hint }), now);
                return;
            }
            // The bytes of the derived writes of a span of the range's documents, from the
            // leader's state machine at once (026 FR-066). A block not in memory is read by the
            // core, and the asker tries again.
            RemoteReq::DerivedBytes { start, end } => {
                let st = core.status(g);
                let leads =
                    st.as_ref().is_some_and(|s| s.role == Role::Leader) && core.leader_ready(g);
                let hint = st.map_or(NodeId(0), |s| s.leader);
                let sm = core.state_machine(g).and_then(CoreSm::range).filter(|_| leads);
                let r = match sm.map(|sm| sm.derived_bytes_in(&start, &end)) {
                    None => Err(RangeError::NotLeader { hint }),
                    Some(Ok(Some(bytes))) => Ok(RemoteReply::Live { bytes }),
                    Some(Ok(None)) => Err(RangeError::Overloaded),
                    Some(Err(e)) => Err(RangeError::Mutation(teseladb_range::host::MutationError(
                        format!("the derived writes of a range do not read: {e:?}"),
                    ))),
                };
                self.send_answer(core, client, r, now);
                return;
            }
            // Where the blocks of its files end, from their indexes, which are in memory.
            RemoteReq::Cuts { start, end } => {
                let cuts = self.host.lsm().borrow().block_cuts(&start, &end);
                let rows = cuts.into_iter().map(|key| (key, Vec::new())).collect();
                self.send_answer(core, client, Ok(RemoteReply::Rows(rows)), now);
                return;
            }
            // About what an interval takes, from what is in memory of its files.
            RemoteReq::Taken { start, end } => {
                let bytes = self.host.lsm().borrow().interval_about(&start, &end);
                self.send_answer(core, client, Ok(RemoteReply::Live { bytes }), now);
                return;
            }
            // The live bytes, from the state machine at once (018 FR-017).
            RemoteReq::Live => {
                let live = core.state_machine(g).and_then(CoreSm::range).map(|sm| sm.live_bytes());
                let hint = core.status(g).map_or(NodeId(0), |s| s.leader);
                let r = live.map(|bytes| RemoteReply::Live { bytes });
                self.send_answer(core, client, r.ok_or(RangeError::NotLeader { hint }), now);
                return;
            }
            // A collection's live documents, from the leader's counts (007 FR-039): only the
            // leader has applied every write it acknowledged.
            RemoteReq::DocCount { tenant, collection, span } => {
                // The next counts read the view, which a quiescent group does not publish.
                self.host.note_reads(core, g, now);
                let st = core.status(g);
                let leads =
                    st.as_ref().is_some_and(|s| s.role == Role::Leader) && core.leader_ready(g);
                let sm = core.state_machine(g).and_then(CoreSm::range).filter(|_| leads);
                let hint = st.map_or(NodeId(0), |s| s.leader);
                let r = match sm {
                    // Asked by routes older than a split: the range's counts say nothing of a
                    // collection whose documents it does not hold, nor of the keys the routes
                    // still give it.
                    Some(sm)
                        if !holds_documents(sm, (tenant, collection))
                            || !counts_for(sm.bounds(), span_of(&span)) =>
                    {
                        Err(RangeError::OutOfRange)
                    }
                    Some(sm) => Ok(RemoteReply::DocCount {
                        n: sm
                            .doc_counts()
                            .map(|c| c.get(&(tenant, collection)).copied().unwrap_or(0)),
                    }),
                    None => Err(RangeError::NotLeader { hint }),
                };
                self.send_answer(core, client, r, now);
                return;
            }
            // The same with the bytes of the documents, when those are exact too (`collStats`).
            RemoteReq::DocTally { tenant, collection, span } => {
                self.host.note_reads(core, g, now);
                let st = core.status(g);
                let leads =
                    st.as_ref().is_some_and(|s| s.role == Role::Leader) && core.leader_ready(g);
                let sm = core.state_machine(g).and_then(CoreSm::range).filter(|_| leads);
                let hint = st.map_or(NodeId(0), |s| s.leader);
                let r = match sm {
                    Some(sm)
                        if !holds_documents(sm, (tenant, collection))
                            || !counts_for(sm.bounds(), span_of(&span)) =>
                    {
                        Err(RangeError::OutOfRange)
                    }
                    Some(sm) => Ok(RemoteReply::DocTally { t: sm.doc_tally((tenant, collection)) }),
                    None => Err(RangeError::NotLeader { hint }),
                };
                self.send_answer(core, client, r, now);
                return;
            }
            // A backup's or a restore's request (007 FR-021).
            r @ (RemoteReq::BackupFetch { .. }
            | RemoteReq::RestorePiece { .. }
            | RemoteReq::RestoreIngest { .. }
            | RemoteReq::RestoreHeld) => {
                self.backup_request(core, (g, r), client, (now, wall_ms));
                return;
            }
        };
        self.clients.insert(id, client);
        self.answer(core, now);
    }

    /// Runs a point read of each of `keys` on the host, whose answers [`DataCore::looked`]
    /// gathers for `client`: at mark `at`, the one of the command that asks (005 FR-044), or at
    /// a mark the leader takes for each.
    fn lookup(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        g: GroupId,
        (keys, concern, filter, at): (Vec<Vec<u8>>, ReadConcern, Option<Vec<u8>>, Option<Hlc>),
        client: Client,
        (now, wall_ms): (Nanos, u64),
    ) {
        let id = self.next_lookup;
        self.next_lookup += 1;
        let reads = (0..keys.len()).map(|_| None).collect();
        let left = keys.len();
        let specs: Vec<ReadSpec> = keys
            .iter()
            .map(|key| ReadSpec {
                g,
                key: key.clone(),
                scan: None,
                backward: false,
                at,
                concern,
                view: teseladb_range::push::TxnView::default(),
                uncertain_to: None,
            })
            .collect();
        self.lookups.insert(id, Gather { client, keys, filter, reads, left });
        // The host answers through `answer`, once every read is sent. The reads are one
        // operation for the range's load, as their request is one (007 FR-006).
        let reqs = self.host.read_batch(core, specs, now, wall_ms);
        for (at, req) in reqs.into_iter().enumerate() {
            self.clients.insert(req, Client::Looked(id, at));
        }
        if left == 0 {
            self.looked(core, id, now);
        }
        self.answer(core, now);
    }

    /// Lookup `id` once every read of it answered: its answer goes to whoever asked.
    fn looked(&mut self, core: &mut MultiRaftCore<CoreSm>, id: u64, now: Nanos) {
        let Some(gather) = self.lookups.remove(&id) else { return };
        let reads =
            gather.reads.into_iter().map(|r| r.unwrap_or(Err(RangeError::Unavailable))).collect();
        let r = crate::lookup::answer(&gather.keys, reads, gather.filter.as_deref());
        if r.is_ok() && matches!(gather.client, Client::Remote(..)) {
            crate::pushed::note_ran_for_other_node();
        }
        self.send_answer(core, gather.client, r, now);
    }

    /// A request another node forwarded to this replica (as the range's leader). A range this
    /// core does not hold answers `NotLeader` with the leader the router knows.
    pub fn request_remote(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        body: &[u8],
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
        match self.remote_target(core, from, body) {
            RemoteTarget::Here(g, r) => self.run_remote(core, from, (g, r), (now, wall_ms)),
            // Without the node's other cores at hand: refused as when no core runs it.
            RemoteTarget::Core(_, g, _) => {
                let refused = Err(self.not_here(g));
                core.answer_forward(from.0, from.1, Bytes::from_vec(encode_reply(&refused)));
            }
            RemoteTarget::Answered => {}
        }
    }

    /// Where a request `from` forwarded goes (012 FR-030): this core when it hosts the range,
    /// the other core of the node that runs it when exactly one does (007 FR-011: a request reaches
    /// the core of the asker's number, and while a range moves its replicas may run on different
    /// cores of different nodes); otherwise it is answered here at once, with the leader this core
    /// knows or as out of range.
    pub fn remote_target(
        &self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        body: &[u8],
    ) -> RemoteTarget {
        let refused = match decode_for(body) {
            Ok((g, r)) if self.host_has(g) => return RemoteTarget::Here(g, r),
            Ok((g, r)) => match self.holder(g) {
                Some(c) => return RemoteTarget::Core(c, g, r),
                None => self.not_here(g),
            },
            Err(_) => RangeError::OutOfRange,
        };
        core.answer_forward(from.0, from.1, Bytes::from_vec(encode_reply(&Err(refused))));
        RemoteTarget::Answered
    }

    /// The refusal of a request for range `g` that no core of this node serves: the leader the
    /// router knows, unless that is this node.
    fn not_here(&self, g: GroupId) -> RangeError {
        let hint = self.router.route_group(g).map_or(NodeId(0), |t| t.node);
        RangeError::NotLeader { hint: if hint == self.me { NodeId(0) } else { hint } }
    }

    /// Runs request `(g, r)` that node `from.0` forwarded as its request `from.1`.
    pub fn run_remote(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        (g, r): (GroupId, RemoteReq),
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
        self.run(core, (g, r), Client::Remote(from.0, from.1, None), (now, wall_ms));
    }

    /// [`DataCore::run_remote`] for a request that core `via` of the node received without
    /// running its range: the answer goes back through it ([`DataCore::take_relayed`]).
    pub fn run_relayed(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        (g, r): (GroupId, RemoteReq),
        via: u16,
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
        self.run(core, (g, r), Client::Remote(from.0, from.1, Some(via)), (now, wall_ms));
    }

    /// Answers request `from.1` that node `from.0` forwarded with `Overloaded` (012 FR-029).
    pub fn refuse_remote(core: &mut MultiRaftCore<CoreSm>, from: (NodeId, u64)) {
        let body = encode_reply(&Err(RangeError::Overloaded));
        core.answer_forward(from.0, from.1, Bytes::from_vec(body));
    }

    /// The answer `Overloaded` (012 FR-029) to a request another core received, for that core to
    /// send.
    pub fn overloaded_answer() -> Bytes {
        Bytes::from_vec(encode_reply(&Err(RangeError::Overloaded)))
    }

    fn status(&self, core: &MultiRaftCore<CoreSm>, g: GroupId) -> DataStatus {
        let st = core.status(g);
        let conf = core.conf(g);
        let sm = core.state_machine(g).and_then(CoreSm::range);
        DataStatus {
            role: st.as_ref().map(|s| s.role),
            leader: st.as_ref().map_or(NodeId(0), |s| s.leader),
            term: st.as_ref().map_or(0, |s| s.hard_state.term),
            voters: conf.map(|c| c.voters.clone()).unwrap_or_default(),
            learners: conf.map(|c| c.learners.clone()).unwrap_or_default(),
            applied: core.state_machine(g).map_or(0, StateMachine::applied_index),
            commit: st.as_ref().map_or(0, |s| s.hard_state.commit),
            last_index: st.as_ref().map_or(0, |s| s.last_index),
            snapshot_index: core.snapshot_index(g).unwrap_or(0),
            awaiting_snapshot: core.state_machine(g).is_some_and(StateMachine::needs_snapshot),
            open: self.replicas.is_open(g),
            moving: self.relocations.stage(g),
            wanted: self.transfers.wanted_index(g),
            lingering: sm.is_some_and(|s| {
                s.relocated().is_some_and(|(to, _)| to != self.replicas.core()) && !s.halted()
            }),
            flushed: self.lsm.borrow().flushed_index(g),
            waiting_data: self.transfers.waiting_for(g),
            ingested: self.transfers.ingested(),
            exports: self.transfers.exports(),
            bounds: sm.map(|s| (s.bounds().0.to_vec(), s.bounds().1.to_vec())).unwrap_or_default(),
            rebuilt: self.checksums.rebuilt(),
            rebuilding: self.checksums.rebuilding(g),
        }
    }

    /// Sends the host's answers to whoever asked; a request of the handle that this replica
    /// does not lead goes once to the leader it names, or to the one the router knows.
    fn answer(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos) {
        let replies = self.host.take_replies();
        let lsm = self.lsm.clone();
        let replies: Vec<_> = replies
            .into_iter()
            .filter(|(id, r)| !self.backups.on_host_reply(&mut lsm.borrow_mut(), *id, r))
            .collect();
        let backups: Vec<_> = self.backups.take_replies();
        for (id, r) in backups {
            let Some(client) = self.backup_clients.remove(&id) else { continue };
            self.send_answer(core, client, r, now);
        }
        for (id, r) in replies {
            let Some(client) = self.clients.remove(&id) else { continue };
            match client {
                Client::Local(to, None) => {
                    let r = r.and_then(|reply| {
                        Ok(match reply {
                            Reply::Mutated { ts, .. } => DataReply::Put(ts),
                            Reply::Value { value, .. } => DataReply::Get(value.map(|(_, v)| v)),
                            Reply::Batch(rows) => {
                                DataReply::Get(rows.into_iter().next().map(|(_, (_, v))| v))
                            }
                            Reply::Intents { ts } | Reply::IntentsApplied { ts } => {
                                DataReply::Put(ts)
                            }
                            Reply::Record(record) => DataReply::Get(Some(record.encode())),
                            // A stream's read comes as a remote request, never from the handle.
                            Reply::Changes { .. } | Reply::Barrier => DataReply::Get(None),
                            Reply::Fenced { ts } => DataReply::Put(ts),
                            // Only an aggregation's part and a scan of SQL ask for these, from another path.
                            Reply::Pieces(_) | Reply::Pushed(_) | Reply::Changed(_) => {
                                DataReply::Get(None)
                            }
                            // The rows of SQL do not travel yet (036 T010).
                            Reply::Rows(_) => return Err(RangeError::Unavailable),
                        })
                    });
                    let _ = to.send(r);
                }
                Client::Partial(to, fold, limit, folding) if matches!(r, Ok(Reply::Pieces(_))) => {
                    let Ok(Reply::Pieces(pieces)) = r else { unreachable!("checked") };
                    let part = Ok(folded_pieces(&pieces, &fold, limit));
                    self.go_on_folding((to, fold, limit, folding), part, now);
                }
                Client::Worked(client, work, limit) if matches!(r, Ok(Reply::Pieces(_))) => {
                    let Ok(Reply::Pieces(pieces)) = r else { unreachable!("checked") };
                    if matches!(*client, Client::Remote(..)) {
                        crate::pushed::note_ran_for_other_node();
                    }
                    let worked = work.apply_pieces(&pieces, limit);
                    self.send_answer(core, *client, Ok(RemoteReply::Pushed(worked)), now);
                }
                client => self.send_answer(core, client, r.and_then(remote_reply), now),
            }
        }
    }

    /// Runs the first step of a [`DataReq::FoldsByIndex`] on range `g`: the scan of the entries
    /// of the index, whose answer [`DataCore::fold_span_of`] takes.
    fn fold_by_index(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, r, fold, keys): (GroupId, RemoteReq, Fold, teseladb_wire::commands::EntryKeys),
        reply: DataSender,
        (now, wall_ms, at): (Nanos, u64, Option<Hlc>),
    ) {
        let RemoteReq::Scan { concern, .. } = &r else {
            let _ = reply.send(Err(RangeError::Unavailable));
            return;
        };
        let concern = *concern;
        // Only where this replica holds the range, as any fold.
        if !self.host_has(g) {
            let _ = reply.send(Err(RangeError::NotLeader { hint: NodeId(0) }));
            return;
        }
        let client = Client::Entries(reply, fold, (g, concern, now, at), keys);
        self.run(core, (g, r), client, (now, wall_ms));
    }

    /// The second step of a [`DataReq::FoldsByIndex`]: `rows` are the entries the range holds
    /// of the index's interval, and the span of their documents' keys is folded as a
    /// [`DataReq::Folds`] under its cap. It declines when the entries are more than the core
    /// was to read, when one does not read, and when the span is not within the range, which a
    /// split may have left with the entries and without the documents: the coordinator then
    /// reads the entries itself.
    fn fold_span_of(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, concern, began, at): (GroupId, ReadConcern, Nanos, Option<Hlc>),
        (fold, keys): (Fold, teseladb_wire::commands::EntryKeys),
        rows: &[(Vec<u8>, Vec<u8>)],
        (to, now): (DataSender, Nanos),
    ) {
        let span = match rows.len() > keys.most {
            true => None,
            false => keys.span_of(rows.iter().map(|(key, _)| key.as_slice())),
        };
        let Some(span) = span else {
            let _ = to.send(Err(RangeError::Unavailable));
            return;
        };
        let Some(run) = span else {
            // No entry, no document: the fold of nothing, as a scan that found none gives it.
            let _ = to.send(folded(Ok(RemoteReply::Rows(Vec::new())), &fold, 1));
            return;
        };
        let within = core.state_machine(g).and_then(CoreSm::range).is_some_and(|sm| {
            let (start, end) = sm.bounds();
            start <= run.start.as_slice() && (end.is_empty() || run.end.as_slice() <= end)
        });
        if !within {
            let _ = to.send(Err(RangeError::Unavailable));
            return;
        }
        let part = part_under_cap(Some(run.most), crate::backend::CORE_SCAN_PART);
        let scan = RemoteReq::Scan {
            start: run.start,
            end: run.end,
            limit: u32::try_from(part).unwrap_or(u32::MAX),
            concern,
            backward: false,
        };
        let wall_ms = self.wall_ms;
        let whole = Some(at);
        self.fold(core, (g, scan, Fold(fold.0, Some(run.most)), whole), to, (now, wall_ms, began));
    }

    /// Runs a [`DataReq::Partial`], or a [`DataReq::Folds`] when `whole` (with the mark of its
    /// command, if it took one), on range `g`; `began` is when the core took the request it
    /// belongs to.
    fn fold(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (g, r, fold, whole): (GroupId, RemoteReq, Fold, Option<Option<Hlc>>),
        reply: DataSender,
        (now, wall_ms, began): (Nanos, u64, Nanos),
    ) {
        // Only where this replica holds the range: the program does not go to another node, and
        // the caller reads the range itself instead.
        let (limit, folding) = match &r {
            RemoteReq::Scan { limit, end, concern, .. } => (
                usize::try_from(*limit).unwrap_or(usize::MAX),
                whole.map(|at| {
                    Box::new(Folding {
                        g,
                        end: end.clone(),
                        concern: *concern,
                        before: Vec::new(),
                        examined: 0,
                        next: None,
                        began,
                        at,
                    })
                }),
            ),
            _ => (0, None),
        };
        if !self.host_has(g) || limit == 0 {
            let _ = reply.send(Err(RangeError::NotLeader { hint: NodeId(0) }));
            return;
        }
        self.run(core, (g, r), Client::Partial(reply, fold, limit, folding), (now, wall_ms));
    }

    /// The answer `part` of a part of an aggregation's scan: to its sender for a
    /// [`DataReq::Partial`], or for the last part of a [`DataReq::Folds`], with the groups of the
    /// parts before it; a part of a [`DataReq::Folds`] that stopped before the end of its span
    /// keeps its groups, and its next part waits in the core's background class
    /// ([`DataReq::FoldsNext`]).
    fn go_on_folding(
        &mut self,
        (to, fold, limit, folding): (DataSender, Fold, usize, Option<Box<Folding>>),
        part: Result<DataReply, RangeError>,
        now: Nanos,
    ) {
        let Some(mut folding) = folding else {
            let _ = to.send(part);
            return;
        };
        let part = match part {
            Ok(DataReply::Partial(f)) => f,
            other => {
                let _ = to.send(other);
                return;
            }
        };
        let go_on = part.next.clone().filter(|n| folding.end.is_empty() || *n < folding.end);
        // What the fold took in its core, from taking it to its answer (012 FR-015): a span of
        // an index scan's keys, or a range of a scan with the waits of its parts.
        let stage = match fold.1 {
            Some(_) => teseladb_stages::Stage::FoldSpanCore,
            None => teseladb_stages::Stage::FoldRangeCore,
        };
        let answered = |folding: &Folding| {
            teseladb_stages::record(stage, now.0.saturating_sub(folding.began.0));
        };
        match (go_on, part.groups.clone()) {
            (Some(next), Some(groups)) => {
                folding.before.push(groups);
                folding.examined += part.examined;
                // The span holds more than its cap and has more to give: the core leaves it,
                // and its caller reads the documents by their index (010 FR-034).
                if fold.1.is_some_and(|most| folding.examined > most) {
                    FOLDS_LEFT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    answered(&folding);
                    let examined = folding.examined;
                    let left = Folded {
                        before: Vec::new(),
                        groups: None,
                        examined,
                        next: None,
                        left: true,
                    };
                    let _ = to.send(Ok(DataReply::Partial(left)));
                    return;
                }
                FOLDS_GONE_ON.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // The next part's documents are also what its answer is measured against to
                // tell whether it stopped at its limit or at the end of the span ([`folded`]).
                let left = fold.1.map(|most| most.saturating_sub(folding.examined));
                let limit = part_under_cap(left, limit);
                let scan = RemoteReq::Scan {
                    start: next,
                    end: folding.end.clone(),
                    limit: u32::try_from(limit).unwrap_or(u32::MAX),
                    concern: folding.concern,
                    backward: false,
                };
                folding.next = Some(scan);
                let id = self.next_fold;
                self.next_fold += 1;
                self.folds.insert(id, (to, fold, limit, folding));
                self.folds_due.push(id);
            }
            _ => {
                answered(&folding);
                let mut before = std::mem::take(&mut folding.before);
                before.extend(part.before);
                let examined = folding.examined + part.examined;
                let _ = to.send(Ok(DataReply::Partial(Folded { before, examined, ..part })));
            }
        }
    }

    /// The numbers of the [`DataReq::FoldsNext`] the core has to send to itself.
    pub fn take_folds_due(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.folds_due)
    }

    /// Starts scan `req` for a reader that takes the columns of `want`, if any (010 FR-033),
    /// passes over the blocks `prune` rules out, if given (004 FR-039), and copies no document
    /// the reader does not keep when `prune` says which those are (010 FR-027).
    fn scan_for(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        req: ScanReq,
        (want, prune): (Option<Vec<String>>, Option<teseladb_range::host::ReaderFilter>),
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        match (want, prune) {
            (want, Some(prune)) => {
                let read = (req, want.map(Into::into), prune);
                self.host.scan_pruned(core, read, now, wall_ms)
            }
            (Some(want), None) => self.host.scan_columns(core, (req, want.into()), now, wall_ms),
            (None, None) => self.host.scan(core, req, now, wall_ms),
        }
    }

    /// Runs the next part of the [`DataReq::Folds`] numbered `id`; nothing when it is gone.
    fn fold_next(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        id: u64,
        (now, wall_ms): (Nanos, u64),
    ) {
        let Some((to, fold, limit, mut folding)) = self.folds.remove(&id) else { return };
        let Some(scan) = folding.next.take() else { return };
        let g = folding.g;
        if !self.host_has(g) {
            let _ = to.send(Err(RangeError::NotLeader { hint: NodeId(0) }));
            return;
        }
        self.run(core, (g, scan), Client::Partial(to, fold, limit, Some(folding)), (now, wall_ms));
    }

    /// Sends a leader's answer `r` to `client`: a request of the handle that this replica does
    /// not lead goes once to the leader it names, or to the one the router knows.
    fn send_answer(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        client: Client,
        r: Result<RemoteReply, RangeError>,
        now: Nanos,
    ) {
        match client {
            Client::Local(to, Some((g, req @ RemoteReq::FollowerScan { .. }))) => match r {
                Err(RangeError::NotLeader { .. }) => {
                    let wall_ms = self.wall_ms;
                    self.follower_scan(core, g, Self::next_candidate(req), to, (now, wall_ms));
                }
                r => drop(to.send(r.map(DataReply::Remote))),
            },
            Client::Local(to, Some((g, req))) => match r {
                Err(RangeError::NotLeader { hint }) => {
                    self.forward(core, g, req, to, hint, now);
                }
                r => drop(to.send(r.map(DataReply::Remote))),
            },
            Client::Local(to, None) => drop(to.send(r.map(DataReply::Remote))),
            Client::Partial(to, fold, limit, folding) => {
                let part = folded(r, &fold, limit);
                self.go_on_folding((to, fold, limit, folding), part, now);
            }
            Client::Entries(to, fold, at, keys) => match r {
                Ok(RemoteReply::Rows(rows)) => {
                    self.fold_span_of(core, at, (fold, keys), &rows, (to, now));
                }
                Ok(_) => drop(to.send(Err(RangeError::Unavailable))),
                Err(e) => drop(to.send(Err(e))),
            },
            Client::Worked(client, work, limit) => {
                // A refusal goes back as it is: the node's handle sends it on to the leader.
                let r = r.and_then(|reply| match reply {
                    RemoteReply::Rows(rows) => Ok(RemoteReply::Pushed(work.apply(rows, limit))),
                    _ => Err(RangeError::Unavailable),
                });
                if r.is_ok() && matches!(*client, Client::Remote(..)) {
                    crate::pushed::note_ran_for_other_node();
                }
                self.send_answer(core, *client, r, now);
            }
            Client::Looked(id, at) => {
                let Some(gather) = self.lookups.get_mut(&id) else { return };
                if let Some(slot @ None) = gather.reads.get_mut(at) {
                    *slot = Some(r);
                    gather.left -= 1;
                }
                if gather.left == 0 {
                    self.looked(core, id, now);
                }
            }
            Client::Remote(node, req, None) => {
                let body = encode_reply(&r);
                core.answer_forward(node, req, Bytes::from_vec(body));
            }
            Client::Remote(node, req, Some(via)) => {
                self.relayed.push((via, (node, req), Bytes::from_vec(encode_reply(&r))));
            }
        }
    }

    /// Whether no request waits in the host (H-037).
    pub fn idle(&self) -> bool {
        self.host.idle()
    }

    /// Whether a scan of the host stopped at its share of a turn and goes on at the next poll,
    /// or an aggregation's scan has its next part to start.
    pub fn runnable(&self) -> bool {
        self.host.runnable() || !self.folds_due.is_empty()
    }

    /// Moves the scans that stopped at their share of a turn one step on and sends what they
    /// answered: a step each, without a whole [`poll`](DataCore::poll). An aggregation's scan
    /// that ended a part starts its next one here, without a trip through the core's mailbox
    /// and its background class for each part of 256 documents: the core asks for the shard
    /// back between steps, and the document operations of a turn are taken before this.
    pub fn resume(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos) {
        self.host.resume_scans(core, now);
        self.answer(core, now);
        let wall_ms = self.wall_ms;
        for id in std::mem::take(&mut self.folds_due) {
            self.fold_next(core, id, (now, wall_ms));
        }
    }

    /// Moves the host's requests, the replicas, the leaders' duties and the transfers.
    pub fn poll(&mut self, core: &mut MultiRaftCore<CoreSm>, (now, wall_ms): (Nanos, u64)) {
        self.wall_ms = wall_ms;
        self.replicas.open(core, &mut self.host, &self.lsm);
        self.replicas.note_data(core);
        // Each replica follows what its state machine applied: a split's cut, the GC threshold
        // handed to the LSM.
        self.host.follow_state(core);
        self.host.poll(core, now, wall_ms);
        for (g, why) in core.take_stops() {
            crate::log::defer_at(
                crate::log::Level::Error,
                crate::log::Pending {
                    id: 0,
                    msg: "a range stopped: it applies, reads and writes nothing more".to_owned(),
                    attr: format!("{{\"range\":{},\"why\":{why:?}}}", g.0),
                },
            );
        }
        if now >= self.live_at {
            self.live_at = Nanos(now.0.saturating_add(LIVE_EVERY.0));
            let live: u64 = self
                .replicas
                .open_ranges()
                .filter_map(|g| core.state_machine(g).and_then(CoreSm::range))
                .map(teseladb_range::sm::RangeSm::live_bytes)
                .sum();
            self.lsm.borrow_mut().set_live_bytes(live);
        }
        for what in self.host.long_waits(now, LONG_WAIT) {
            crate::log::defer(crate::log::Pending {
                id: 0,
                msg: "a request waited in its range longer than 10 s".to_owned(),
                attr: format!("{{\"core\":{},\"request\":{what:?}}}", self.replicas.core()),
            });
        }
        self.checksums.route(core, &mut self.host, now);
        let lsm = self.lsm.clone();
        self.checksums.step(core, &mut self.host, &mut self.replicas, &mut lsm.borrow_mut());
        self.answer(core, now);
        let cmds = self.replicas.lead(core, &mut self.host, &lsm.borrow(), now);
        self.group0.extend(cmds);
        let cmds = self.merges.step(core, &mut self.host, &mut self.replicas, &lsm, now);
        self.group0.extend(cmds);
        let cmds = self.leaders.step(core, self.me, now);
        self.group0.extend(cmds);
        self.relocations.step(core, &mut self.host, &mut self.replicas, &lsm, now);
        for g in self.relocations.take_removed() {
            self.removals.removed(g, &mut self.replicas, &lsm);
        }
        let (relocations, sink) = (&self.relocations, self.transfers.sink_group());
        let busy = |g| relocations.handles(g) || sink == Some(g);
        self.removals.step(core, &mut self.host, &mut self.replicas, busy, now);
        // A range whose leader is about to propose `Relocate` proposes no more writes (H-025).
        self.host.set_moving(self.relocations.leaving());
        self.group0.extend(self.relocations.take_group0());
        self.flush_idle(core, now);
        self.relieve(core, now);
        let nodes = self.transfers.sink_group().map(|g| self.replicas.nodes(g)).unwrap_or_default();
        self.transfers.forget_unawaited(core);
        // A replica frozen for a merge keeps its data: the left range of the node takes it over, and
        // a clearing for an ingestion would run over what the left range writes there. Its
        // snapshot waits for the merge to end (given up: it thaws; done: it is retired).
        let merging = self.transfers.sink_group().is_some_and(|g| {
            let frozen = core
                .state_machine(g)
                .and_then(CoreSm::range)
                .and_then(teseladb_range::sm::RangeSm::frozen_for);
            let absorbing = self.replicas.absorbing(g).is_some_and(|(_, m)| frozen == Some(m));
            absorbing || self.replicas.merged_away(g)
        });
        if !merging {
            self.transfers.tick(core, &nodes, now);
        }
        self.backups.tick(now);
        self.fetch_unserved(core, now);
        // The replica keeps the snapshot as its own without its data, votes and appends meanwhile,
        // and asks the leader for a newer one with each round of entries until one comes (007
        // FR-012). It cannot open again from its log instead: its snapshot is on disk and the log
        // below it is gone, so a reopened group restores the same snapshot (the fallback that
        // tried it was never reached: `close_group` refuses a group with its own snapshot).
        for g in self.transfers.take_stale() {
            core.reject_awaited(g);
        }
    }

    /// A replica opened with nothing of its range waits for a snapshot from the leader, which
    /// the leader takes once it applied an entry. A range born from a split whose other replicas
    /// cannot commit without this one never gets one: after [`UNSERVED_FETCH`] the replica asks a
    /// replica of the range for the range as its split left it (index 0), if one has applied
    /// nothing yet, and opens again with it as a replica born from the split.
    fn fetch_unserved(&mut self, core: &MultiRaftCore<CoreSm>, now: Nanos) {
        let unserved: Vec<GroupId> = self
            .replicas
            .open_groups()
            .filter(|g| !core.awaits_snapshot(*g))
            .filter(|g| {
                core.state_machine(*g).is_some_and(|sm| {
                    use teseladb_multiraft::StateMachine;
                    sm.needs_snapshot()
                })
            })
            .collect();
        self.unserved.retain(|g, _| unserved.contains(g));
        for g in unserved {
            let since = *self.unserved.entry(g).or_insert(now);
            if !self.transfers.waiting() && now.saturating_since(since) >= UNSERVED_FETCH {
                let end =
                    core.state_machine(g).and_then(CoreSm::range).map(|sm| sm.bounds().1.to_vec());
                self.transfers.want(g, 0, end.unwrap_or_default(), now);
                self.unserved.insert(g, now);
            }
        }
    }

    /// Flushes the memtable once the core's ranges applied nothing for [`IDLE_FLUSH`] and one of
    /// them holds its log back, or at once, once per mark, for a snapshot someone waits for
    /// ([`MultiRaftCore::snapshot_flush_mark`]).
    fn flush_idle(&mut self, core: &MultiRaftCore<CoreSm>, now: Nanos) {
        let groups = core.group_ids();
        let ranges = groups.iter().filter(|g| self.host_has(**g));
        let applied = ranges
            .clone()
            .filter_map(|g| core.state_machine(*g))
            .map(StateMachine::applied_index)
            .fold(0u64, u64::wrapping_add);
        let held = ranges.clone().any(|g| self.lsm.borrow().release_floor(*g).is_some());
        let flushed_at = self.idle.flushed_at;
        let (idle, why) = self.idle.step_why(applied, held, core.snapshot_flush_mark(), now);
        self.idle = idle;
        let Some(why) = why else { return };
        // A snapshot that waits needs the active memtable flushed only when it holds an entry
        // the snapshot covers. The memtables frozen before are on their way to their files,
        // and the node's relief for its log freezes one right before it asks for the snapshots
        // of the groups that hold the log: the flush for them froze a memtable with nothing in
        // it that mattered, twice for each relief (106 for the log and 213 for snapshots in
        // the first minute of a pass, series s16 of 002; 012 FR-044).
        if why == crate::idle_flush::Why::Snapshot {
            let lsm = self.lsm.borrow();
            if !core.snapshots_awaiting_flush().any(|(g, index)| lsm.active_holds(g, index)) {
                // Nothing is flushed: the next checkpoint counts from the last real one.
                self.idle.flushed_at = flushed_at;
                return;
            }
        }
        let cause = match why {
            crate::idle_flush::Why::Idle => 3,
            crate::idle_flush::Why::Snapshot => 4,
            crate::idle_flush::Why::Checkpoint => 5,
        };
        self.flushes_asked[cause] += 1;
        self.lsm.borrow_mut().flush();
    }

    /// Counts the core's memtables and its log with the node's, and does what the node asks of
    /// it: its memtable flushed, and the snapshots of the groups that hold its log's oldest
    /// segment or the most of its log in memory (a snapshot the release floor holds back gets
    /// its flush from `flush_idle`).
    fn relieve(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos) {
        let Some((pressure, at)) = self.pressure.as_mut() else { return };
        if now < *at {
            return;
        }
        *at = Nanos(now.0.saturating_add(PRESSURE_EVERY.0));
        let memtables = self.lsm.borrow().memtables_bytes();
        let log = (core.store().wal_disk_bytes(), core.store().entries_bytes());
        let relief = pressure.step(memtables, log, now);
        // Half its part of the memory is what the log keeps: the next entries have room.
        let keep = pressure.log_memory_cap() / 2;
        if relief.flush {
            // Its log on disk, its log in memory or, with neither, the node's memtables.
            let cause = match (relief.snapshots, relief.entries) {
                (true, _) => 1,
                (false, true) => 2,
                (false, false) => 0,
            };
            self.flushes_asked[cause] += 1;
            self.lsm.borrow_mut().flush();
        }
        if relief.snapshots {
            for holder in core.store().wal_holders() {
                core.snapshot_now(holder.group);
            }
        }
        if relief.entries {
            for group in core.store().memory_holders(keep) {
                core.snapshot_now(group);
            }
        }
    }

    /// The end of one of the core's operations; `false` if it is not this module's.
    pub fn on_done(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        op: OpId,
        r: Result<Done<CoreOutput>, OpError>,
        now: Nanos,
    ) -> bool {
        if self.replicas.on_done(op) || self.checksums.on_done(op) {
            return true;
        }
        let body = match &r {
            Ok(Done::Forwarded(b)) => Some(b.as_ref()),
            Ok(_) | Err(_) => None,
        };
        if self.merges.on_done(op, body) {
            return true;
        }
        let lsm = self.lsm.clone();
        if self.transfers.on_done(core, &mut lsm.borrow_mut(), op, &r, now) {
            return true;
        }
        if let Some((to, g, req)) = self.follower_forwards.remove(&op) {
            let answer = match r {
                Ok(Done::Forwarded(body)) => {
                    decode_reply(&body).unwrap_or(Err(RangeError::Unavailable))
                }
                // Nothing reached it, or it did not answer: the next candidate.
                Ok(_) | Err(_) => Err(RangeError::NotLeader { hint: NodeId(0) }),
            };
            match answer {
                Err(RangeError::NotLeader { .. }) => {
                    let wall_ms = self.wall_ms;
                    self.follower_scan(core, g, Self::next_candidate(req), to, (now, wall_ms));
                }
                r => drop(to.send(r.map(DataReply::Remote))),
            }
            return true;
        }
        if let Some((to, g, node)) = self.forwarded.remove(&op) {
            let answer = match r {
                Ok(Done::Forwarded(body)) => match decode_reply(&body) {
                    Ok(r) => r.map(DataReply::Remote),
                    Err(_) => Err(RangeError::Unavailable),
                },
                Ok(_) => Err(RangeError::Unavailable),
                // Nothing was sent: the node is gone (a leader that died). The caller tries again
                // and the router another replica.
                Err(OpError::Unreachable) => Err(RangeError::NotLeader { hint: NodeId(0) }),
                Err(_) => Err(RangeError::Timeout),
            };
            self.learn(g, node, &answer);
            let _ = to.send(answer);
            return true;
        }
        let mine = self.host.on_done(core, op, r);
        self.answer(core, now);
        mine
    }

    /// The router learns from the answer of `node` for range `g`.
    fn learn(&mut self, g: GroupId, node: NodeId, answer: &Result<DataReply, RangeError>) {
        let Some(t) = self.router.route_group(g) else { return };
        let read = match answer {
            Ok(_) => Answer::Done,
            Err(RangeError::NotLeader { hint }) => {
                Answer::NotLeader { hint: Some(*hint).filter(|n| *n != NodeId(0)) }
            }
            Err(RangeError::Timeout | RangeError::Unavailable | RangeError::Overloaded) => {
                Answer::Busy
            }
            Err(_) => Answer::Failed,
        };
        let start = self.router.table().entry(g).map(|e| e.start.clone()).unwrap_or_default();
        let sent = teseladb_router::route::Target { node, ..t };
        // Only the leader cache matters here: the caller retries.
        let _ = self.router.on_answer(&start, &sent, 1, true, read);
    }

    /// The reference server's UUID of each collection, by its identifier.
    pub fn collections(&self) -> &BTreeMap<u32, [u8; 16]> {
        &self.collections
    }

    /// The core's LSM.
    pub fn lsm(&self) -> &Rc<RefCell<Lsm>> {
        &self.lsm
    }

    /// Asks this core's replica of `g`, if it leads, for a checksum now (FR-014, on demand).
    pub fn check(&mut self, core: &MultiRaftCore<CoreSm>, g: GroupId) -> Result<(), RangeError> {
        self.host.check(core, g)
    }

    /// Another replica's sum for a range of this core, sent to it as the range's leader.
    pub fn on_checksum_report(&mut self, r: &Report) {
        Checksums::on_report(&mut self.host, r);
    }

    /// The range's leader marked this node's replica of `g` for rebuild.
    pub fn rebuild(&mut self, g: GroupId) {
        self.checksums.order(g);
    }

    /// The core parked a snapshot of range `g` until its data is here.
    pub fn snapshot_data(
        &mut self,
        core: &MultiRaftCore<CoreSm>,
        g: GroupId,
        index: u64,
        now: Nanos,
    ) {
        // The range's end in the snapshot: its data reaches it.
        let end = core_end(core, g);
        self.transfers.want(g, index, end, now);
    }

    /// A request of another replica for a piece of a range's export.
    pub fn on_fetch(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        f: Fetch,
        now: Nanos,
    ) {
        let lsm = self.lsm.clone();
        self.transfers.on_fetch(core, &mut lsm.borrow_mut(), from, f, now);
    }

    /// The other core of the node that serves a request for a piece of range `g`'s export that
    /// reached this core, which does not run the range (007 FR-011: a request reaches the core of
    /// the asker's number, and while a range moves its replicas may run on different cores of
    /// different nodes).
    pub fn fetch_holder(&self, core: &MultiRaftCore<CoreSm>, g: GroupId) -> Option<u16> {
        if core.state_machine(g).is_some() {
            return None;
        }
        self.holder(g)
    }

    /// [`DataCore::on_fetch`] for a request that core `via` of the node received: the answers go
    /// back through it ([`DataCore::take_relayed`]).
    pub fn on_fetch_for(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        from: (NodeId, u64),
        (f, via): (Fetch, u16),
        now: Nanos,
    ) {
        let lsm = self.lsm.clone();
        self.transfers.on_fetch_for(core, &mut lsm.borrow_mut(), from, f, via, now);
    }

    /// The answers to requests another core of the node received, with that core: pieces of
    /// exports and requests for ranges.
    pub fn take_relayed(&mut self) -> Vec<(u16, (NodeId, u64), Bytes)> {
        let mut out = self.transfers.take_relayed();
        out.append(&mut self.relayed);
        out
    }

    /// Whether the runtime sends the pieces of exported files itself (012 FR-026).
    pub fn set_file_sends(&mut self, on: bool) {
        self.transfers.set_file_sends(on);
    }

    /// Moves the transfers' answers whose piece the runtime reads and sends to `out`.
    pub fn take_file_sends(&mut self, out: &mut Vec<(NodeId, teseladb_io::file_send::FileSend)>) {
        self.transfers.take_file_sends(out);
    }

    /// Next disk operation of the LSM or the transfers, with its owner and its class: the LSM's
    /// flushes and compactions and the core changes go in the background's, which the executor
    /// caps while the clients' reads wait (012 FR-028).
    pub fn poll_io(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        now: Nanos,
    ) -> Option<(IoOp, IoOwner, IoClass)> {
        let began = std::time::Instant::now();
        let (polled, done, ran, held) = {
            let mut lsm = self.lsm.borrow_mut();
            // One step of its background work a turn (004 FR-030).
            let polled = lsm.poll_io_step(now);
            // A job that ended inside `poll_io_step` (an export) is only told here.
            (polled, lsm.take_completions(), lsm.last_step(), lsm.held_background())
        };
        let stepped = began.elapsed();
        self.lsm_done(core, done, now);
        self.probe(now);
        // A stretch that held the core long says what it ran.
        let stretch = (began.elapsed(), stepped);
        if let Some(line) = crate::lsm_stretch::line(core.core_index(), stretch.0, stretch.1, ran) {
            crate::log::defer(line);
        }
        self.tell_failure();
        // Work left behind the core's messages is come back for as work that goes on (012 FR-030).
        self.lsm_more = matches!(polled, Polled::More) || held;
        if let Polled::Op(op) = polled {
            let class = if self.lsm.borrow().is_background(&op) {
                IoClass::Background
            } else {
                IoClass::Data
            };
            return Some((op, IoOwner::Lsm, class));
        }
        if let Some(op) = self.transfers.poll_io() {
            return Some((op, IoOwner::Transfer, IoClass::Data));
        }
        if let Some(op) = self.backups.poll_io() {
            return Some((op, IoOwner::Backup, IoClass::Data));
        }
        self.relocations.poll_io().map(|op| (op, IoOwner::Relocate, IoClass::Background))
    }

    /// The result of an operation of [`DataCore::poll_io`].
    pub fn on_io_done(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        owner: IoOwner,
        done: IoDone,
        now: Nanos,
    ) {
        match owner {
            IoOwner::Lsm => {
                let c = self.lsm.borrow_mut().on_io_done(done, now);
                self.lsm_done(core, c, now);
                self.tell_failure();
            }
            IoOwner::Transfer => {
                let lsm = self.lsm.clone();
                self.transfers.on_io_done(core, &mut lsm.borrow_mut(), done, now);
            }
            IoOwner::Relocate => {
                let lsm = self.lsm.clone();
                self.relocations.on_io_done(&lsm, done);
            }
            IoOwner::Backup => {
                let lsm = self.lsm.clone();
                self.backups.on_io_done(core, &mut lsm.borrow_mut(), done);
                self.answer(core, now);
            }
        }
    }

    /// Writes the state of the LSM's background work to the log every [`PROBE_EVERY`] while it
    /// has requests queued or a job running.
    fn probe(&mut self, now: Nanos) {
        if now < self.probe_at {
            return;
        }
        self.probe_at = now + PROBE_EVERY;
        let lsm = self.lsm.borrow();
        if lsm.queued() == (0, 0, 0) && !lsm.has_frozen() {
            return;
        }
        let state = lsm.probe();
        let core = self.replicas.core();
        crate::log::defer_at(
            crate::log::Level::Info,
            crate::log::Pending {
                id: 0,
                msg: "the background work of a core's storage".to_owned(),
                attr: format!("{{\"core\":{core},\"state\":{state}}}"),
            },
        );
    }

    /// Writes the failure of the core's LSM to the log the first time it appears: from then on
    /// the core reads and flushes nothing, and its ranges answer that they are unavailable.
    fn tell_failure(&mut self) {
        if self.failure_told {
            return;
        }
        let Some(e) = self.lsm.borrow().failure().cloned() else { return };
        self.failure_told = true;
        crate::log::defer_at(
            crate::log::Level::Error,
            crate::log::Pending {
                id: 0,
                msg: "the storage of a core failed: it reads and flushes nothing more".to_owned(),
                attr: format!(
                    "{{\"core\":{},\"error\":{:?}}}",
                    self.replicas.core(),
                    e.to_string()
                ),
            },
        );
    }

    fn lsm_done(&mut self, core: &mut MultiRaftCore<CoreSm>, c: Completions, now: Nanos) {
        let lsm = self.lsm.clone();
        // How long the core changes' exports, ingestions and clearings waited and ran, for the
        // log lines of their steps.
        self.relocations.note_times(&c.times);
        // Only the snapshot transfers export with a range (`Lsm::export_for`); before the files
        // of the same exports.
        for (id, flushed) in c.exported_flushed {
            self.transfers.on_export_started(id, flushed);
        }
        for (id, files) in c.exported {
            let Err(files) = self.relocations.on_exported(id, files) else { continue };
            if let Err(files) = self.backups.on_exported(id, files) {
                self.transfers.on_exported(id, files);
            }
        }
        for (id, r) in c.ingested {
            let Err(r) = self.relocations.on_ingested(core, &lsm, id, r) else { continue };
            let restore = self.backups.on_ingested(&mut lsm.borrow_mut(), id, r);
            let r = match restore {
                Ok(restored) => {
                    if let Some(g) = restored {
                        // The log no longer rebuilds what was ingested: a replica behind it gets
                        // a snapshot past it.
                        let ingested = teseladb_range::sm::RangeSm::data_ingested;
                        core.data_entered(g, |sm| sm.range_mut().into_iter().for_each(ingested));
                        // That snapshot is saved once the memtable's entries are down: they go
                        // now, rather than when the core is next idle, so that a replica behind
                        // it does not wait on the load.
                        lsm.borrow_mut().flush();
                    }
                    continue;
                }
                Err(r) => r,
            };
            let ready = self.transfers.on_ingested(core, &mut lsm.borrow_mut(), id, r, now);
            match ready {
                // The range as its split left it: the replica opens again with it.
                Some(g) if !core.awaits_snapshot(g) => {
                    if core.close_group(g).is_ok() {
                        self.host.remove_range(g);
                        self.replicas.hold(g);
                        self.replicas.release(g);
                    }
                }
                Some(g) => core.snapshot_data_ready(g, now),
                None => {}
            }
        }
        // The ranges of this core whose keys a compaction rewrote get their statistics again
        // (010 FR-029).
        for (lo, hi) in &c.rewritten {
            for e in self.router.table().entries() {
                let touched = (e.end.is_empty() || lo < &e.end) && hi >= &e.start;
                if touched && self.host_has(e.group) {
                    teseladb_plan::stats::mark_compacted(e.group.0, &e.start, &e.end);
                }
            }
        }
        for id in c.compacted {
            if let Some((before, reply)) = self.compactions.remove(&id) {
                let after = lsm.borrow().metrics().level_bytes.iter().sum::<u64>();
                let _ = reply.send(before.saturating_sub(after));
            }
        }
        for id in c.cleared {
            if self.relocations.on_cleared(&lsm, id) {
                continue;
            }
            if self.backups.on_cleared(&mut lsm.borrow_mut(), id) {
                continue;
            }
            self.transfers.on_cleared(core, &mut lsm.borrow_mut(), id);
            self.checksums.on_cleared(&mut self.replicas, id);
        }
    }
}

/// The end of the range in the snapshot `g` waits for (empty: unknown).
fn core_end(core: &MultiRaftCore<CoreSm>, g: GroupId) -> Vec<u8> {
    let sm = core.state_machine(g).and_then(CoreSm::range);
    sm.zip(core.awaited_snapshot(g))
        .and_then(|(sm, snap)| sm.snapshot_end(snap))
        .unwrap_or_default()
}

/// The answer of the host to a [`RemoteReq`].
fn remote_reply(reply: Reply) -> Result<RemoteReply, RangeError> {
    Ok(match reply {
        Reply::Mutated { ts, result, entry, .. } => RemoteReply::Written { ts, result, entry },
        Reply::Barrier => RemoteReply::Settled,
        Reply::Batch(rows) => {
            RemoteReply::Rows(rows.into_iter().map(|(k, (_, v))| (k, v)).collect())
        }
        Reply::Value { ts, value } => RemoteReply::Value { ts, value },
        Reply::Intents { ts } => RemoteReply::Intents { ts },
        Reply::IntentsApplied { ts } => RemoteReply::IntentsApplied { ts },
        Reply::Record(record) => RemoteReply::Record(record),
        Reply::Changes { rows, to, oldest_intent } => {
            RemoteReply::Changes { rows, to, oldest_intent }
        }
        Reply::Fenced { ts } => RemoteReply::Fenced { ts },
        Reply::Rows(reply) => RemoteReply::SqlRows(reply),
        Reply::Pieces(pieces) => RemoteReply::Pieces(pieces),
        Reply::Pushed(page) => RemoteReply::RowsWorked(page),
        Reply::Changed(page) => RemoteReply::RowsChanged(page),
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_range_answers_a_count_only_for_the_span_its_asker_routed_it() {
        let bounds = (&[1_u8][..], &[4_u8][..]);
        // Without a span (a node of the version before asked): as before.
        assert!(counts_for(bounds, None));
        assert!(counts_for(bounds, Some((&[1][..], &[4][..]))));
        // Routes older than a split: the range holds only part of what its asker thinks, and
        // the asker would skip the rest of the span.
        assert!(!counts_for(bounds, Some((&[1][..], &[7][..]))));
        assert!(!counts_for(bounds, Some((&[0][..], &[4][..]))));
        // A range without an end and a route with one: older than a merge.
        assert!(!counts_for((&[1][..], &[][..]), Some((&[1][..], &[4][..]))));
    }

    #[test]
    fn a_part_of_a_capped_span_ends_one_document_past_what_is_left_of_its_cap() {
        // Without a cap, the part's own size.
        assert_eq!(part_under_cap(None, 1024), 1024);
        // A cap over a part: the first part is whole and the next one stops one past the cap.
        assert_eq!(part_under_cap(Some(1256), 1024), 1024);
        assert_eq!(part_under_cap(Some(1256 - 1024), 1024), 233);
        // Nothing left of the cap: one document tells whether the span holds more.
        assert_eq!(part_under_cap(Some(0), 1024), 1);
        assert_eq!(part_under_cap(Some(usize::MAX), 1024), 1024);
    }
    use crate::ranges::Ranges;
    use teseladb_io::engine::answer::{Receiver, channel};
    use teseladb_lsm::LsmConfig;
    use teseladb_meta::group0::{RangeDesc, ReplicaRole};
    use teseladb_multiraft::CoreConfig;
    use teseladb_raftlog::{CoreStore, MemDisk, StorageConfig};

    use crate::forward::FetchReply;
    use crate::transfer::FETCH_RETRY;

    const ME: NodeId = NodeId(1);
    const G: GroupId = GroupId(4);

    fn desc(voters: &[u64]) -> RangeDesc {
        RangeDesc {
            group: G,
            start: vec![1],
            end: vec![4],
            core: 0,
            replicas: voters.iter().map(|n| (NodeId(*n), ReplicaRole::Voter)).collect(),
            replica_epoch: 1,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: false,
            moved_ms: 0,
        }
    }

    fn setup(voters: &[u64]) -> (MultiRaftCore<CoreSm>, DataCore) {
        let (core, d, _) = setup_disk(voters);
        (core, d)
    }

    /// [`setup`] with the disk the core's LSM is on.
    fn setup_disk(voters: &[u64]) -> (MultiRaftCore<CoreSm>, DataCore, MemDisk) {
        setup_disk_with(voters, CoreConfig::new(ME, 0))
    }

    /// [`setup_disk`] with the core's configuration `cfg`.
    fn setup_disk_with(
        voters: &[u64],
        cfg: CoreConfig,
    ) -> (MultiRaftCore<CoreSm>, DataCore, MemDisk) {
        let mut disk = MemDisk::new();
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let core = MultiRaftCore::new(cfg, store, 1);
        let lcfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
        let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
        let t = Transfers::new(ME, "core-00/t".into(), 1);
        let mut d = DataCore::new(ME, 0, lsm, NodeClock::for_node(ME), t, 1 << 20);
        d.set_ranges(&Ranges { descs: vec![desc(voters)], ..Ranges::default() });
        (core, d, disk)
    }

    /// Answers the forward in flight with `reply`; the request it answered was the core's.
    fn answer_forward(
        core: &mut MultiRaftCore<CoreSm>,
        d: &mut DataCore,
        reply: &[u8],
        now: Nanos,
    ) {
        let done = || Ok(Done::Forwarded(Bytes::from_vec(reply.to_vec())));
        let answered = (0..256).any(|op| d.on_done(core, OpId(op), done(), now));
        assert!(answered, "a forward in flight");
    }

    /// Ticks a lone replica until it leads its range and applied an entry, as the replica of a
    /// cluster's first range does: the time it got there.
    fn lead_alone(core: &mut MultiRaftCore<CoreSm>, d: &mut DataCore, disk: &mut MemDisk) -> Nanos {
        use teseladb_raftlog::Disk;
        let mut now = Nanos::from_secs(1);
        for _ in 0..1_000 {
            now = now + Nanos::from_millis(10);
            core.on_tick(now, 0);
            while let Some(op) = core.poll_io(now) {
                let done = disk.execute(op);
                core.on_io_done(done, now);
            }
            let _ = core.drain_actions();
            d.poll(core, (now, 0));
            run_io(core, d, disk, now);
            if core.state_machine(G).is_some_and(|sm| sm.applied_index() > 0) {
                return now;
            }
        }
        panic!("the replica never applied an entry")
    }

    /// Runs the disk operations of the core's LSM and transfers until none is left, and the
    /// LSM's background work until it waits for a disk operation.
    fn run_io(core: &mut MultiRaftCore<CoreSm>, d: &mut DataCore, disk: &mut MemDisk, now: Nanos) {
        use teseladb_raftlog::Disk;
        loop {
            match d.poll_io(core, now) {
                Some((op, owner, _)) => {
                    let done = disk.execute(op);
                    d.on_io_done(core, owner, done, now);
                }
                None if d.has_more() => {}
                None => return,
            }
        }
    }

    #[test]
    fn the_lsm_does_a_step_of_background_work_a_turn_and_the_core_is_asked_again() {
        // 004 FR-030: a flush of 300 KiB yields after each 64 KiB. The core gets no operation
        // for its disk then, and is told that there is more to do without one.
        use teseladb_raftlog::Disk;
        let (mut core, mut d, mut disk) = setup_disk(&[1]);
        {
            let mut lsm = d.lsm.borrow_mut();
            for i in 1..=300u64 {
                let at = teseladb_hlc::Hlc { physical: i, logical: 0 };
                lsm.put(GroupId(900), i, format!("k{i:04}").as_bytes(), at, &[7; 1024]).unwrap();
            }
            lsm.flush();
        }
        let now = Nanos::from_secs(1);
        let (mut yields, mut ops) = (0, 0);
        loop {
            match d.poll_io(&mut core, now) {
                Some((op, owner, class)) => {
                    assert!(!d.has_more(), "an operation for the disk comes first");
                    // The flush and its compactions are the LSM's background work (012 FR-028).
                    assert_eq!((owner, class), (IoOwner::Lsm, IoClass::Background), "{op:?}");
                    ops += 1;
                    let done = disk.execute(op);
                    d.on_io_done(&mut core, owner, done, now);
                }
                None if d.has_more() => yields += 1,
                None => break,
            }
        }
        assert!(yields >= 3, "{yields} yields");
        assert!(ops >= 3, "{ops} operations: the file, its bytes and its sync");
        assert!(!d.has_more());
    }

    #[test]
    fn group0s_history_and_load_settings_reach_the_host() {
        let (_, mut d) = setup(&[1]);
        let ranges = Ranges {
            descs: vec![desc(&[1])],
            history_ms: Some(5_000),
            load_split_ops: Some(70),
            ..Ranges::default()
        };
        // The host's setters are tested in `teseladb-range`; here the ranges still apply.
        d.set_ranges(&ranges);
        assert_eq!(d.replicas.descs().count(), 1);
    }

    #[test]
    fn a_follower_scan_without_candidates_left_goes_as_any_request() {
        let (mut core, mut d) = setup(&[2, 3]);
        let (tx, _rx) = channel();
        d.follower_scan(&mut core, G, scan(), tx, (Nanos::ZERO, 0));
        assert_eq!(d.forwarded.len(), 1, "to the range's leader");
    }

    /// A request for the replica on a node goes to that node even while the router does not
    /// count it among the voters yet (a learner that a restore sends its files to): sent to the
    /// leader instead, the files would never reach it and its ingestion would find nothing.
    #[test]
    fn a_request_for_a_replica_goes_to_its_node_even_as_a_learner() {
        let (mut core, mut d) = setup(&[2, 3]);
        let (tx, _rx) = channel();
        let piece = RemoteReq::RestorePiece { file: 0, offset: 0, data: Vec::new() };
        d.request(&mut core, DataReq::At(NodeId(9), G, piece), tx, (Nanos::ZERO, 0));
        let asked: Vec<NodeId> = d.forwarded.values().map(|(_, _, n)| *n).collect();
        assert_eq!(asked, vec![NodeId(9)]);
    }

    /// A request for a piece of a range's export reaches the core of the asker's number; when the
    /// node runs the range on another core (archive-release run arc4a: range 25 on core 1 of one
    /// node and on core 2 of the others), that core serves it.
    #[test]
    fn a_piece_asked_of_a_core_without_the_range_goes_to_the_core_that_runs_it() {
        let (mut core, d) = setup(&[1]);
        let hosting = Hosting::default();
        let mut d = d.with_relocations("relocate".into(), hosting.clone(), false);
        d.poll(&mut core, (Nanos::ZERO, 0));
        let other = GroupId(G.0 + 7);
        assert_eq!(d.fetch_holder(&core, other), None, "no core runs it");
        hosting.add(other, 3);
        assert_eq!(d.fetch_holder(&core, other), Some(3));
        // While two cores hold it (a move under way), the core it reached answers as before.
        hosting.add(other, 4);
        assert_eq!(d.fetch_holder(&core, other), None);
        // A range this core runs is served here.
        assert!(core.state_machine(G).is_some());
        hosting.add(G, 3);
        assert_eq!(d.fetch_holder(&core, G), None);
    }

    /// A request another node forwards reaches the core of the asker's number. When the node runs
    /// the range on another core (dump-restore-indexes of the battery, 025 T080: range 17 moved
    /// from core 11 to core 1 on two nodes and not on the third, whose requests reached core 11
    /// for minutes), that core serves it and its answer goes back through the core it reached,
    /// whose connection the asker waits on.
    #[test]
    fn a_request_forwarded_to_a_core_without_the_range_goes_to_the_core_that_runs_it() {
        let (mut core, d) = setup(&[1]);
        let hosting = Hosting::default();
        let mut d = d.with_relocations("relocate".into(), hosting.clone(), false);
        d.poll(&mut core, (Nanos::ZERO, 0));
        let other = GroupId(G.0 + 7);
        let from = (NodeId(2), 41);
        let body = crate::data_wire::encode_for(other, &scan());
        // No core of the node runs it: refused here at once.
        assert_eq!(d.remote_target(&mut core, from, &body), RemoteTarget::Answered);
        // Core 3 runs it: it goes there.
        hosting.add(other, 3);
        let to_core = RemoteTarget::Core(3, other, scan());
        assert_eq!(d.remote_target(&mut core, from, &body), to_core);
        // While two cores hold it (a move under way), the core it reached answers as before.
        hosting.add(other, 4);
        assert_eq!(d.remote_target(&mut core, from, &body), RemoteTarget::Answered);
        // A range this core runs is served here.
        hosting.add(G, 3);
        let here = crate::data_wire::encode_for(G, &RemoteReq::Live);
        assert_eq!(d.remote_target(&mut core, from, &here), RemoteTarget::Here(G, RemoteReq::Live));
        // The core that runs it hands its answer to the core the request reached (5), not to its
        // own connection, which would reach a core of the asker that never asked.
        let _ = core.drain_actions();
        d.run_relayed(&mut core, from, (G, RemoteReq::Live), 5, (Nanos::ZERO, 0));
        let relayed = d.take_relayed();
        assert_eq!(relayed.len(), 1, "{relayed:?}");
        let (via, to, answer) = &relayed[0];
        assert_eq!((*via, *to), (5, from));
        assert!(matches!(decode_reply(answer), Ok(Ok(RemoteReply::Live { .. }))), "{answer:?}");
        assert!(core.drain_actions().send.is_empty(), "nothing on this core's connection");
    }

    #[test]
    fn a_replica_no_snapshot_reaches_asks_for_its_range_and_the_stale_answers_are_rejected() {
        let (mut core, mut d, _disk) = setup_disk(&[1, 2]);
        let t0 = Nanos::from_secs(1);
        d.poll(&mut core, (t0, 0));
        assert!(core.state_machine(G).is_some_and(StateMachine::needs_snapshot));
        assert!(!d.transfers.waiting(), "not before UNSERVED_FETCH");
        let t1 = t0 + UNSERVED_FETCH;
        d.poll(&mut core, (t1, 0));
        assert!(d.transfers.waiting_for(G), "the range as its split left it");
        d.poll(&mut core, (t1, 0));
        // The other replica applied a split since: no replica serves it.
        answer_forward(&mut core, &mut d, &FetchReply::Stale.encode(), t1);
        d.poll(&mut core, (t1, 0));
        // The replica stays open and goes on waiting for a snapshot: nothing was parked, so
        // nothing is rejected, and it asks again later.
        d.poll(&mut core, (t1 + FETCH_RETRY, 0));
        assert!(core.state_machine(G).is_some_and(StateMachine::needs_snapshot));
        assert!(core.awaited_snapshot(G).is_none());
    }

    #[test]
    fn a_restore_whose_file_the_lsm_refuses_ends_in_an_error_and_takes_no_snapshot() {
        let (mut core, mut d, mut disk) = setup_disk(&[1]);
        let now = lead_alone(&mut core, &mut d, &mut disk);
        let mut ask = |core: &mut MultiRaftCore<CoreSm>, d: &mut DataCore, r: RemoteReq| {
            let (tx, rx) = channel();
            d.request(core, DataReq::At(ME, G, r), tx, (now, 0));
            // A piece is answered once it is on the disk.
            run_io(core, d, &mut disk, now);
            rx.try_recv().expect("answered")
        };
        let piece = RemoteReq::RestorePiece { file: 0, offset: 0, data: b"not an sst".to_vec() };
        assert!(ask(&mut core, &mut d, piece).is_ok());
        let before = core.snapshot_index(G);
        assert!(ask(&mut core, &mut d, RemoteReq::RestoreIngest { files: 1 }).is_ok());
        let r = ask(&mut core, &mut d, RemoteReq::RestoreIngest { files: 1 });
        assert!(matches!(&r, Err(RangeError::Mutation(m)) if m.0.contains("failed")), "{r:?}");
        assert_eq!(core.snapshot_index(G), before);
    }

    /// A scan with a read preference that lets the leader serve it (`secondaryPreferred`,
    /// `nearest`) and names this node, while its replica leads (the router had no hint of the
    /// leader yet): the leader takes it as the leader, with what it has applied. As a follower it
    /// had no closed mark yet and refused it at once (a follower's closed mark runs seconds
    /// behind the writes). A `secondary` read never reads the primary: the leader passes it on,
    /// and with no other candidate it is refused.
    #[test]
    fn a_follower_scan_on_the_leader_reads_as_the_leader_when_the_preference_lets_it() {
        let (mut core, mut d, mut disk) = setup_disk(&[1]);
        let now = lead_alone(&mut core, &mut d, &mut disk);
        let (tx, rx) = channel();
        let req = DataReq::Remote(G, follower(&[(1, true)]));
        d.request(&mut core, req, tx, (now, 0));
        d.poll(&mut core, (now, 0));
        let refused = matches!(rx.try_recv(), Ok(Err(RangeError::NotLeader { .. })));
        assert!(!refused, "refused as a follower");
        let (tx, rx) = channel();
        let req = DataReq::Remote(G, follower(&[(1, false)]));
        d.request(&mut core, req, tx, (now, 0));
        d.poll(&mut core, (now, 0));
        let refused = matches!(rx.try_recv(), Ok(Err(RangeError::NotLeader { .. })));
        assert!(refused, "a secondary read served by the primary");
    }

    /// A change stream's read reaches the leader's host and comes back with its rows (014 FR-003).
    #[test]
    fn a_change_streams_read_runs_on_the_leader() {
        let (mut core, mut d, mut disk) = setup_disk(&[1]);
        let from = Hlc { physical: 1, logical: 0 };
        let changes = RemoteReq::Changes { start: vec![1], end: vec![4], from, at: None };
        let mut answer = None;
        for ms in (1_000..30_000).step_by(10) {
            let now = Nanos::from_millis(ms);
            run_io(&mut core, &mut d, &mut disk, now);
            d.poll(&mut core, (now, ms));
            let (tx, rx) = channel();
            d.request(&mut core, DataReq::Remote(G, changes.clone()), tx, (now, ms));
            d.poll(&mut core, (now, ms));
            if let Ok(Ok(DataReply::Remote(r))) = rx.try_recv() {
                answer = Some(r);
                break;
            }
        }
        match answer {
            Some(RemoteReply::Changes { rows, to, .. }) => assert!(rows.is_empty() && to >= from),
            other => panic!("no changes: {other:?}"),
        }
    }

    #[test]
    fn a_replica_waiting_for_its_first_snapshot_keeps_a_restore_s_files_until_it_has_it() {
        // 007 FR-021: the snapshot it waits for holds the range as it was before the restore,
        // and installing it after the restore's files would drop them.
        let (mut core, mut d, mut disk) = setup_disk(&[1, 2]);
        let now = Nanos::from_secs(1);
        d.poll(&mut core, (now, 0));
        assert!(core.state_machine(G).is_some_and(StateMachine::needs_snapshot));
        let mut ask = |core: &mut MultiRaftCore<CoreSm>, d: &mut DataCore, r: RemoteReq| {
            let (tx, rx) = channel();
            d.request(core, DataReq::At(ME, G, r), tx, (now, 0));
            // A piece is answered once it is on the disk.
            run_io(core, d, &mut disk, now);
            rx.try_recv().expect("answered")
        };
        let piece = RemoteReq::RestorePiece { file: 0, offset: 0, data: b"not an sst".to_vec() };
        assert!(ask(&mut core, &mut d, piece).is_ok());
        let not_yet = Ok(DataReply::Remote(RemoteReply::Restored { done: false }));
        assert_eq!(ask(&mut core, &mut d, RemoteReq::RestoreIngest { files: 1 }), not_yet);
        // Nothing went to the LSM: the files wait, staged, for the snapshot.
        assert_eq!(ask(&mut core, &mut d, RemoteReq::RestoreIngest { files: 1 }), not_yet);
    }

    #[test]
    fn a_read_at_a_mark_runs_on_the_replica_here() {
        let (mut core, mut d) = setup(&[1]);
        d.poll(&mut core, (Nanos::from_secs(1), 0));
        assert!(d.host_has(G), "the replica is open");
        let (tx, rx) = channel();
        let at = Hlc { physical: 5, logical: 0 };
        let read = RemoteReq::Read { key: vec![1, 1], at: Some(at) };
        d.request(&mut core, DataReq::Remote(G, read), tx, (Nanos::from_secs(1), 0));
        d.poll(&mut core, (Nanos::from_secs(1), 0));
        // The replica waits for its range's data: the read waits on the host with it.
        assert!(rx.try_recv().is_err());
        assert_eq!(d.clients.len(), 1);
    }

    #[test]
    fn a_follower_scan_that_got_no_answer_goes_to_the_next_candidate() {
        let (mut core, mut d) = setup(&[2, 3]);
        let (tx, _rx) = channel();
        let r = follower(&[(2, true), (3, false)]);
        d.request(&mut core, DataReq::Remote(G, r), tx, (Nanos::ZERO, 0));
        let op = *d.follower_forwards.keys().next().unwrap();
        assert!(d.on_done(&mut core, op, Err(OpError::Timeout), Nanos::ZERO));
        let (_, (_, _, sent)) =
            d.follower_forwards.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        assert_eq!(sent, follower(&[(3, false)]));
    }

    #[test]
    fn the_range_its_split_left_reopens_the_replica_once_ingested() {
        for close_first in [false, true] {
            let (mut core, mut d, mut disk) = setup_disk(&[1, 2]);
            let t0 = Nanos::from_secs(1);
            d.poll(&mut core, (t0, 0));
            let t1 = t0 + UNSERVED_FETCH;
            d.poll(&mut core, (t1, 0));
            d.poll(&mut core, (t1, 0));
            // An empty range: only the bundle's last file, ingested at once.
            let last = teseladb_range::snapshot::trailer(0, 0);
            let empty = teseladb_range::snapshot::Chunk {
                range: G,
                index: 0,
                file: 0,
                files: 1,
                offset: 0,
                size: last.len() as u64,
                data: last,
            };
            answer_forward(&mut core, &mut d, &FetchReply::Chunk(empty).encode(), t1);
            if close_first {
                core.close_group(G).unwrap();
            }
            run_io(&mut core, &mut d, &mut disk, t1);
            assert_eq!(d.transfers.ingested(), 1);
            assert!(core.state_machine(G).is_none(), "closed to open again with it");
        }
    }

    #[test]
    fn a_snapshot_of_a_range_merged_away_waits_for_the_merge() {
        let (mut core, mut d, _disk) = setup_disk(&[1, 2]);
        let t0 = Nanos::from_secs(1);
        d.poll(&mut core, (t0, 0));
        d.poll(&mut core, (t0 + UNSERVED_FETCH, 0));
        assert!(d.transfers.waiting_for(G));
        // Group 0 no longer has the range, and gave a higher number since.
        let gone = Ranges { last_group: G.0 + 1, ..Ranges::default() };
        d.set_ranges(&gone);
        d.poll(&mut core, (t0 + UNSERVED_FETCH, 0));
        assert!(!(0..256).any(|op| d.forwarded.contains_key(&OpId(op))));
    }

    fn scan() -> RemoteReq {
        let concern = ReadConcern::Local;
        RemoteReq::Scan { start: vec![1], end: vec![2], limit: 1, concern, backward: false }
    }

    /// Sends a request for `G` and gives the forward it became.
    fn forward(
        core: &mut MultiRaftCore<CoreSm>,
        d: &mut DataCore,
    ) -> (OpId, NodeId, Receiver<Result<DataReply, RangeError>>) {
        let (tx, rx) = channel();
        d.request(core, DataReq::Remote(G, scan()), tx, (Nanos::ZERO, 0));
        let (op, (_, _, node)) = d.forwarded.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        (op, node, rx)
    }

    #[test]
    fn a_node_without_a_replica_forwards_and_follows_the_answers() {
        let (mut core, mut d) = setup(&[2, 3]);
        let now = Nanos::ZERO;
        // First the first voter; a timeout moves to the next one.
        let (op, node, rx) = forward(&mut core, &mut d);
        assert_eq!(node, NodeId(2));
        assert!(d.on_done(&mut core, op, Err(OpError::Timeout), now));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::Timeout));
        let (op, node, rx) = forward(&mut core, &mut d);
        assert_eq!(node, NodeId(3));
        // A `NotLeader` that names the other voter.
        let body = encode_reply(&Err(RangeError::NotLeader { hint: NodeId(2) }));
        assert!(d.on_done(&mut core, op, Ok(Done::Forwarded(Bytes::from_vec(body))), now));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::NotLeader { hint: NodeId(2) }));
        let (op, node, rx) = forward(&mut core, &mut d);
        assert_eq!(node, NodeId(2));
        // An answer that does not decode, or of another kind.
        let junk = Ok(Done::Forwarded(Bytes::from_vec(vec![0xff, 0xff])));
        assert!(d.on_done(&mut core, op, junk, now));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::Unavailable));
        let (op, _, rx) = forward(&mut core, &mut d);
        assert!(d.on_done(&mut core, op, Ok(Done::Read { index: 1 }), now));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::Unavailable));
        let (op, _, rx) = forward(&mut core, &mut d);
        let rows = encode_reply(&Ok(RemoteReply::Rows(vec![])));
        assert!(d.on_done(&mut core, op, Ok(Done::Forwarded(Bytes::from_vec(rows))), now));
        assert_eq!(rx.recv().unwrap(), Ok(DataReply::Remote(RemoteReply::Rows(vec![]))));
        // A failure the leader decided.
        let (op, _, rx) = forward(&mut core, &mut d);
        let failed = encode_reply(&Err(RangeError::Unsatisfiable));
        assert!(d.on_done(&mut core, op, Ok(Done::Forwarded(Bytes::from_vec(failed))), now));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::Unsatisfiable));
        assert!(!d.on_done(&mut core, OpId(999_999), Err(OpError::Timeout), now));
    }

    #[test]
    fn a_hint_that_is_no_voter_is_ignored_and_answers_without_a_route_teach_nothing() {
        let (mut core, mut d) = setup(&[2, 3]);
        let now = Nanos::ZERO;
        // A hint outside the range's voters goes to the leader the router knows, or a voter.
        let (tx, rx) = channel();
        d.forward(&mut core, G, scan(), tx, NodeId(9), now);
        let (op, (_, _, node)) = d.forwarded.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        assert_eq!(node, NodeId(2));
        // The range left Group 0 while its request travelled: the answer still reaches the
        // client, and the router has no route to correct.
        d.set_ranges(&Ranges::default());
        let rows = encode_reply(&Ok(RemoteReply::Rows(vec![])));
        assert!(d.on_done(&mut core, op, Ok(Done::Forwarded(Bytes::from_vec(rows))), now));
        assert_eq!(rx.recv().unwrap(), Ok(DataReply::Remote(RemoteReply::Rows(vec![]))));
    }

    #[test]
    fn host_answers_nobody_waits_for_and_ingestions_of_no_transfer_are_dropped() {
        let (mut core, mut d) = setup(&[1]);
        let now = Nanos::ZERO;
        // A read the host answers for a range it does not hold, asked by no client of this core.
        d.host.get(&mut core, GroupId(77), &[1], ReadConcern::Local, now, 0);
        d.answer(&mut core, now);
        assert!(d.clients.is_empty() && d.host.take_replies().is_empty());
        // The end of an ingestion no transfer waits for asks for no snapshot.
        let c = Completions { ingested: vec![(42, Ok(()))], ..Completions::default() };
        d.lsm_done(&mut core, c, now);
        assert_eq!(d.transfers.ingested(), 0);
    }

    #[test]
    fn a_range_led_by_this_node_but_not_open_here_names_no_leader() {
        // The router's leader is this node, which has not opened the range: another voter.
        let (mut core, mut d) = setup(&[1, 2]);
        let (_, node, _) = forward(&mut core, &mut d);
        assert_eq!(node, NodeId(2));
        // A forwarded request for it names no leader.
        let body = encode_for(G, &scan());
        d.request_remote(&mut core, (NodeId(2), 5), &body, (Nanos::ZERO, 0));
        let (mut core, mut d) = setup(&[1]);
        let (tx, rx) = channel();
        d.request(&mut core, DataReq::Remote(G, scan()), tx, (Nanos::ZERO, 0));
        assert_eq!(rx.recv().unwrap(), Err(RangeError::NotLeader { hint: NodeId(0) }));
        d.request_remote(&mut core, (NodeId(2), 6), &body, (Nanos::ZERO, 0));
        // The status of a range this node does not hold.
        let (tx, rx) = channel();
        d.request(&mut core, DataReq::Status(G), tx, (Nanos::ZERO, 0));
        let Ok(DataReply::Status(s)) = rx.recv().unwrap() else { panic!() };
        assert_eq!((s.role, s.bounds), (None, (Vec::new(), Vec::new())));
    }

    fn follower(nodes: &[(u64, bool)]) -> RemoteReq {
        RemoteReq::FollowerScan {
            start: vec![1],
            end: vec![2],
            limit: 1,
            max_stale_ms: None,
            nodes: nodes.iter().map(|(n, l)| (NodeId(*n), *l)).collect(),
            backward: false,
            at: None,
        }
    }

    #[test]
    fn a_hint_naming_this_node_goes_to_another_voter() {
        let (mut core, mut d) = setup(&[1, 2, 3]);
        let (tx, _rx) = channel();
        d.forward(&mut core, G, scan(), tx, ME, Nanos::ZERO);
        let (_, (_, _, node)) = d.forwarded.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        assert_ne!(node, ME);
    }

    #[test]
    fn a_follower_scan_skips_this_node_when_it_has_no_replica() {
        let (mut core, mut d) = setup(&[1, 2]);
        let (tx, _rx) = channel();
        let r = follower(&[(1, false), (2, true)]);
        d.request(&mut core, DataReq::Remote(G, r), tx, (Nanos::ZERO, 0));
        let (_, (_, g, sent)) =
            d.follower_forwards.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        assert_eq!(g, G);
        assert_eq!(sent, follower(&[(2, true)]), "forwarded without this node");
        // The candidate after the last one: none; any other request stays as it is.
        assert_eq!(DataCore::next_candidate(follower(&[])), follower(&[]));
        assert_eq!(DataCore::next_candidate(scan()), scan());
    }

    #[test]
    fn a_core_change_message_that_could_not_leave_goes_with_the_next_ones() {
        let (_, mut d) = setup(&[1]);
        d.requeue_relocate(1, RelocateMsg::Imported { group: G });
        let msgs = d.take_relocate_msgs();
        assert!(matches!(msgs[..], [(1, RelocateMsg::Imported { group: G })]));
    }

    #[test]
    fn a_core_flushes_its_memtable_when_the_node_asks() {
        let (mut core, d, mut disk) = setup_disk(&[1]);
        let put = |d: &DataCore, k: u8| {
            let at = Hlc { physical: 1, logical: 0 };
            d.lsm.borrow_mut().put(G, 1, &[1, k], at, &[k; 64]).unwrap();
        };
        // Alone, a core keeps what its memtable holds.
        let mut d = d;
        let now = lead_alone(&mut core, &mut d, &mut disk);
        put(&d, 1);
        d.poll(&mut core, (now, 0));
        assert!(d.lsm.borrow().memtables_bytes().1 > 0);
        // A node with a byte for its memtables is over it: the core, above its share, flushes.
        let node = Arc::new(NodePressure::new(1, 8 << 20, 1, u64::MAX));
        let mut d = d.with_pressure(node.clone());
        d.poll(&mut core, (now, 0));
        assert_eq!(d.lsm.borrow().memtables_bytes().1, 0, "the active memtable was frozen");
        assert!(node.memtables() > 0, "the frozen one counts until it is in a file");
        run_io(&mut core, &mut d, &mut disk, now);
        // A log past its cap flushes too, with the node well under its memory: a segment of
        // this core's log is larger than the cap of a node of many cores without segments kept.
        let node = Arc::new(NodePressure::new(u16::MAX, 0, u64::MAX, u64::MAX));
        assert!(core.store().wal_disk_bytes() > node.log_cap());
        let mut d = d.with_pressure(node);
        put(&d, 2);
        d.poll(&mut core, (now + Nanos::from_secs(2), 0));
        assert_eq!(d.lsm.borrow().memtables_bytes().1, 0);
    }

    #[test]
    fn a_core_whose_log_holds_more_than_its_part_of_its_memory_lets_the_entries_go() {
        use teseladb_raftlog::Disk;
        // Twenty writes of 4 KiB through the log of a core alone and three seconds more, under
        // `node` if any: the bytes of entries its log holds in memory at the end.
        // The log keeps what the range applied, as that of a range with other replicas does:
        // a range alone lets it go as it applies it (012 FR-043), whatever its budget.
        let keeps = || CoreConfig { shed_applied: false, ..CoreConfig::new(ME, 0) };
        let held_after = |node: Option<Arc<NodePressure>>| {
            let (mut core, d, mut disk) = setup_disk_with(&[1], keeps());
            let mut d = match node {
                Some(node) => d.with_pressure(node),
                None => d,
            };
            let mut now = lead_alone(&mut core, &mut d, &mut disk);
            let mut turn = |core: &mut MultiRaftCore<CoreSm>, d: &mut DataCore, by: Nanos| {
                now = now + by;
                core.on_tick(now, 0);
                while let Some(op) = core.poll_io(now) {
                    let done = disk.execute(op);
                    core.on_io_done(done, now);
                }
                let _ = core.drain_actions();
                d.poll(core, (now, 0));
                run_io(core, d, &mut disk, now);
                now
            };
            for k in 0..20u8 {
                let (tx, _rx) = channel();
                let wc = WriteConcern { w: W::Nodes(1), j: false };
                let put = DataReq::Put { key: vec![1, k], value: vec![k; 4096], wc };
                let at = turn(&mut core, &mut d, Nanos::from_millis(10));
                d.request(&mut core, put, tx, (at, 0));
                for _ in 0..3 {
                    turn(&mut core, &mut d, Nanos::from_millis(10));
                }
            }
            for _ in 0..10 {
                turn(&mut core, &mut d, Nanos::from_millis(300));
            }
            core.store().entries_bytes()
        };
        // Left alone, the core still holds every entry: no snapshot is due yet.
        let alone = held_after(None);
        assert!(alone > 20 * 4096, "the log holds {alone} bytes of entries");
        // A core with 32 KiB of memory: its log may hold 4 KiB of entries. It flushes what
        // holds the log back and takes the snapshots that cover them.
        let small = Arc::new(NodePressure::new(1, 8 << 20, u64::MAX, 8 * 4096));
        let left = held_after(Some(small));
        assert!(left <= 4096, "the log still holds {left} bytes of entries");
    }
}
