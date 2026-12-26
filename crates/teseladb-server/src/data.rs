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
    ChangesReq, JoinRefusal, JoinReq, Mutation, MutationError, RangeError, RangeHost, ReadSpec,
    Reply, ReqId, ScanReq, TxnReq, WriteReq,
};
use teseladb_range::mutate::{Erase, Outcome};
use teseladb_range::push::Piece;
use teseladb_range::read::ReadConcern;
use teseladb_range::rows::RowReply;
use teseladb_router::route::{Answer, Router};
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};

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
/// How often a core looks for them among its requests.
const LONG_WAIT_EVERY: Nanos = Nanos::from_secs(1);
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
}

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
    /// What a range did of a commit of several ranges ([`DataCore::join`]).
    Joined(JoinAnswer),
}

/// What the leader of a range answers to its part of a commit of several ranges (033 FR-022).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinAnswer {
    /// Its entry is there, at the mark of the commit.
    Committed(Hlc),
    /// The commit was refused, here or in another range: no range has anything of it.
    Refused(JoinRefusal),
}

/// What a range answered to its part of a commit, with why it refused if it did.
fn joined(r: Result<Reply, RangeError>, why: Option<JoinRefusal>) -> Result<DataReply, RangeError> {
    let Reply::Rows(rows) = r? else { return Err(RangeError::Unavailable) };
    let answer = match *rows {
        RowReply::Committed(Some(at)) => JoinAnswer::Committed(at),
        RowReply::Committed(None) => JoinAnswer::Refused(why.unwrap_or(JoinRefusal::Elsewhere)),
        _ => return Err(RangeError::Unavailable),
    };
    Ok(DataReply::Joined(answer))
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
    Local(DataSender, Option<Box<(GroupId, RemoteReq)>>),
    /// Another node's forwarded request; with the core of this node that received it, when that
    /// is another core (007 FR-011): the answer goes back through it.
    Remote(NodeId, u64, Option<u16>),
    /// A session of the node that asked for the part of a range in a commit of several (033 FR-022).
    Joined(DataSender),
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
    /// A scan that knows nothing about transactions.
    Scan,
    /// A point read that knows nothing about transactions.
    Point,
    /// A read that knows about transactions, a point or a scan (008 FR-003): those of the statements.
    Txn,
}

impl CoreRead {
    /// Every kind, in the order `/metrics` gives them.
    pub const ALL: [CoreRead; 3] = [CoreRead::Scan, CoreRead::Point, CoreRead::Txn];

    /// Its label in `/metrics`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            CoreRead::Scan => "scan",
            CoreRead::Point => "point",
            CoreRead::Txn => "txn",
        }
    }
}

/// The reads the cores took since the process started, by kind, and the rows they gave.
static CORE_READS: [std::sync::atomic::AtomicU64; CoreRead::ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CoreRead::ALL.len()];
static CORE_READ_ROWS: [std::sync::atomic::AtomicU64; CoreRead::ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CoreRead::ALL.len()];

/// The kind of read a request is, if it is one.
fn read_of(r: &RemoteReq) -> Option<CoreRead> {
    match r {
        RemoteReq::Scan { .. } => Some(CoreRead::Scan),
        RemoteReq::Read { .. } => Some(CoreRead::Point),
        RemoteReq::ReadWith { .. } | RemoteReq::ScanRows(_) => Some(CoreRead::Txn),
        _ => None,
    }
}

/// The rows that the answer of a read gives.
fn rows_given(reply: &Reply) -> usize {
    match reply {
        Reply::Value { value, .. } => usize::from(value.is_some()),
        Reply::Batch(rows) => rows.len(),
        Reply::Pieces(pieces) => {
            let rows = |piece: &Piece| match piece {
                Piece::Row(_) => 1,
                Piece::Columns(columns) => columns.docs,
                Piece::Passed(_) => 0,
            };
            pieces.iter().map(rows).sum()
        }
        Reply::Pushed(page) => page.rows.len() + page.groups.len(),
        Reply::Changed(page) => page.as_ref().map_or(0, |page| page.rows.len()),
        _ => 0,
    }
}

fn note_core_read(kind: CoreRead) {
    CORE_READS[kind as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn note_rows_given(kind: CoreRead, rows: usize) {
    let rows = u64::try_from(rows).unwrap_or(u64::MAX);
    CORE_READ_ROWS[kind as usize].fetch_add(rows, std::sync::atomic::Ordering::Relaxed);
}

/// Scans of rows of SQL that came from another node since the process started.
static ROW_SCANS_FOR_OTHERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts a scan of rows of SQL that a session of another node asked for (034 FR-006: a worker reads in its own node).
fn note_row_scan_for_other_node() {
    ROW_SCANS_FOR_OTHERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The scans of rows of SQL that sessions of other nodes asked this one for, since the process started.
#[must_use]
pub fn row_scans_for_other_nodes() -> u64 {
    ROW_SCANS_FOR_OTHERS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The reads the cores took since the process started and the rows they gave, each by kind in the order of
/// [`CoreRead::ALL`].
#[must_use]
pub fn core_reads() -> [(u64, u64); CoreRead::ALL.len()] {
    use std::sync::atomic::Ordering::Relaxed;
    std::array::from_fn(|i| (CORE_READS[i].load(Relaxed), CORE_READ_ROWS[i].load(Relaxed)))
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
    clients: BTreeMap<ReqId, (Client, Option<CoreRead>)>,
    /// Requests forwarded to a range's leader: who waits, the range and the node asked.
    forwarded: BTreeMap<OpId, (DataSender, GroupId, NodeId)>,
    /// Answers to requests of other nodes that another core of this node received and this core
    /// served, with that core, which sends them on its connection (007 FR-011).
    relayed: Vec<(u16, (NodeId, u64), Bytes)>,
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
    /// When it looks for requests that wait too long next.
    long_waits_at: Nanos,
    /// The compactions `compact` asked for (DV-017): the bytes of the files when each was asked,
    /// and who waits for the bytes it freed.
    compactions: BTreeMap<u64, (u64, teseladb_io::engine::answer::Sender<u64>)>,
    /// Its part in what the node's cores hold together (012 FR-018, FR-019), and when it counts
    /// it next.
    pressure: Option<(CorePressure, Nanos)>,
    /// The LSM left background work that waits for no disk operation (004 FR-030).
    lsm_more: bool,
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
            forwarded: BTreeMap::new(),
            relayed: Vec::new(),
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
            long_waits_at: Nanos::ZERO,
            compactions: BTreeMap::new(),
            pressure: None,
            lsm_more: false,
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
            DataReq::At(node, g, r) if node != self.me => {
                // The request names its replica, which may still be a learner the router does
                // not count among the voters: it goes there and nowhere else.
                self.send_to(core, (g, r), reply, node, now);
                return;
            }
            DataReq::At(_, g, r) | DataReq::Remote(g, r) => {
                if !self.host_has(g) {
                    // No replica here (or not open yet): straight to the leader the router knows.
                    self.forward(core, g, r, reply, NodeId(0), now);
                    return;
                }
                let client = Client::Local(reply, Some(Box::new((g, r.clone()))));
                self.run(core, (g, r), client, (now, wall_ms));
                return;
            }
        };
        self.clients.insert(id, (Client::Local(reply, None), None));
        self.answer(core, now);
    }

    /// The part of a range of this core in a commit of several ranges of the node (033 FR-022): it is answered at once
    /// when the range refuses, and otherwise once the commit ended in every range.
    pub fn join(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (req, deadline): (JoinReq, Option<u64>),
        reply: DataSender,
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
        if !self.host_has(req.g) {
            // Its range is not of this core any more: the others do not wait for it.
            core.refuse_joint(&req.joint);
            let refused = JoinAnswer::Refused(JoinRefusal::Leaving);
            let _ = reply.send(Ok(DataReply::Joined(refused)));
            return;
        }
        let id = self.host.join(core, req, deadline, (now, wall_ms));
        self.clients.insert(id, (Client::Joined(reply), None));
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
        let read = read_of(&r);
        if let Some(kind) = read {
            note_core_read(kind);
        }
        let id = match r {
            RemoteReq::Erase { keys, deadline } => {
                let wc = WriteConcern { w: W::Majority, j: true };
                let w = WriteReq { g, keys, m: Box::new(Erase), dedup: None, wc };
                match deadline {
                    Some(d) => self.host.mutate_until(core, w, d, (now, wall_ms)),
                    None => self.host.mutate(core, w, now, wall_ms),
                }
            }
            RemoteReq::Scan { start, end, limit, concern, backward } => {
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                let req = ScanReq { g, start, end, concern, limit, backward };
                self.host.scan(core, req, now, wall_ms)
            }
            RemoteReq::Read { key, at: Some(at) } => {
                self.host.get_at(core, g, &key, at, now, wall_ms)
            }
            // The leader takes the mark under its clock rule (D-003, D-069).
            RemoteReq::Read { key, at: None } => {
                self.host.get(core, g, &key, ReadConcern::Majority, now, wall_ms)
            }
            // A read that knows about transactions whose intents it met (008 FR-003).
            RemoteReq::ReadWith { key, scan, backward, at, concern, view, uncertain_to } => {
                let scan =
                    scan.map(|(end, limit)| (end, usize::try_from(limit).unwrap_or(usize::MAX)));
                let spec = ReadSpec { g, key, scan, backward, at, concern, view, uncertain_to };
                self.host.read_with(core, spec, now, wall_ms)
            }
            RemoteReq::ScanRows(scan) => {
                if matches!(client, Client::Remote(..)) {
                    note_row_scan_for_other_node();
                }
                let (spec, how) = scan.spec(g);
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
            // A backup's or a restore's request (007 FR-021).
            r @ (RemoteReq::BackupFetch { .. }
            | RemoteReq::RestorePiece { .. }
            | RemoteReq::RestoreIngest { .. }
            | RemoteReq::RestoreHeld) => {
                self.backup_request(core, (g, r), client, (now, wall_ms));
                return;
            }
        };
        self.clients.insert(id, (client, read));
        self.answer(core, now);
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
        // Why the parts of commits of several ranges that are among them were refused.
        let refusals = self.host.take_joint_refusals();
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
            let Some((client, read)) = self.clients.remove(&id) else { continue };
            if let (Some(kind), Ok(reply)) = (read, &r) {
                note_rows_given(kind, rows_given(reply));
            }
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
                Client::Joined(to) => {
                    let why = refusals.iter().find(|(asked, _)| *asked == id).map(|(_, why)| *why);
                    let _ = to.send(joined(r, why));
                }
                client => self.send_answer(core, client, r.and_then(remote_reply), now),
            }
        }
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
            Client::Local(to, Some(forward)) => match r {
                Err(RangeError::NotLeader { hint }) => {
                    let (g, req) = *forward;
                    self.forward(core, g, req, to, hint, now);
                }
                r => drop(to.send(r.map(DataReply::Remote))),
            },
            Client::Local(to, None) | Client::Joined(to) => {
                drop(to.send(r.map(DataReply::Remote)));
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

    /// Whether a scan of the host stopped at its share of a turn and goes on at the next poll.
    pub fn runnable(&self) -> bool {
        self.host.runnable()
    }

    /// Moves the scans that stopped at their share of a turn one step on and sends what they
    /// answered: a step each, without a whole [`poll`](DataCore::poll).
    pub fn resume(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos) {
        self.host.resume_scans(core, now);
        self.answer(core, now);
    }

    /// Whether a request may go on since what it waited for was let go.
    pub fn can_go_on(&self) -> bool {
        self.host.can_go_on()
    }

    /// Moves the requests that waited for a write the core just said is applied, `most` at most, and sends what they
    /// answered: how many it looked at.
    pub fn go_on(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos, most: usize) -> usize {
        let looked = self.host.go_on(core, now, most);
        if looked > 0 {
            self.answer(core, now);
        }
        looked
    }

    /// Moves the host's requests, the replicas, the leaders' duties and the transfers.
    pub fn poll(&mut self, core: &mut MultiRaftCore<CoreSm>, at: (Nanos, u64)) {
        self.replicas.open(core, &mut self.host, &self.lsm);
        self.replicas.note_data(core);
        self.poll_requests(core, at);
        self.duties(core, at.0);
    }

    /// Moves the host's requests and sends what they answered, and nothing else: what a request or an operation of the
    /// disk needs. The rest looks at every range of the core, and [`DataCore::poll`] does it now and then.
    pub fn poll_requests(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        (now, wall_ms): (Nanos, u64),
    ) {
        self.wall_ms = wall_ms;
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
        self.answer(core, now);
    }

    /// The upkeep of the replicas, the duties of the leaders and the transfers.
    fn duties(&mut self, core: &mut MultiRaftCore<CoreSm>, now: Nanos) {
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
        if now >= self.long_waits_at {
            self.long_waits_at = Nanos(now.0.saturating_add(LONG_WAIT_EVERY.0));
            for what in self.host.long_waits(now, LONG_WAIT) {
                crate::log::defer(crate::log::Pending {
                    id: 0,
                    msg: "a request waited in its range longer than 10 s".to_owned(),
                    attr: format!("{{\"core\":{},\"request\":{what:?}}}", self.replicas.core()),
                });
            }
        }
        self.checksums.route(core, &mut self.host, now);
        let lsm = self.lsm.clone();
        self.checksums.step(core, &mut self.host, &mut self.replicas, &mut lsm.borrow_mut());
        self.answer(core, now);
        let cmds = self.replicas.lead(core, &mut self.host, &lsm.borrow(), now);
        self.group0.extend(cmds);
        let cmds = self.merges.step(core, &mut self.host, &mut self.replicas, &lsm, now);
        self.group0.extend(cmds);
        let cmds = self.leaders.step(core, &mut self.host, self.me, now);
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
        Reply::Mutated { ts, .. } | Reply::Fenced { ts } => RemoteReply::Intents { ts },
        Reply::Barrier => RemoteReply::Rows(Vec::new()),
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

    use crate::ranges::Ranges;
    use teseladb_io::engine::answer::{Receiver, channel};
    use teseladb_lsm::LsmConfig;
    use teseladb_meta::group0::{RangeDesc, ReplicaRole};
    use teseladb_multiraft::CoreConfig;
    use teseladb_raftlog::{CoreStore, MemDisk, StorageConfig};
    use teseladb_range::push::Passed;
    use teseladb_range::pushdown::Page;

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
        let here = crate::data_wire::encode_for(G, &taken());
        assert_eq!(d.remote_target(&mut core, from, &here), RemoteTarget::Here(G, taken()));
        // The core that runs it hands its answer to the core the request reached (5), not to its
        // own connection, which would reach a core of the asker that never asked.
        let _ = core.drain_actions();
        d.run_relayed(&mut core, from, (G, taken()), 5, (Nanos::ZERO, 0));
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
    fn a_read_counts_the_rows_it_gives_and_not_those_it_asks_for() {
        let ts = Hlc { physical: 5, logical: 0 };
        let point = |value| rows_given(&Reply::Value { ts, value });
        assert_eq!((point(None), point(Some((0, vec![1])))), (0, 1));
        let row = |k: u8| (vec![1, k], (0, vec![k]));
        assert_eq!(rows_given(&Reply::Batch(vec![row(1), row(2)])), 2);
        let ruled_out = Piece::Passed(Passed { last: vec![1, 9], docs: 7 });
        assert_eq!(rows_given(&Reply::Pieces(vec![Piece::Row(row(1)), ruled_out])), 1);
        let page = Page { rows: vec![(vec![1, 1], Vec::new(), true)], ..Page::default() };
        assert_eq!(rows_given(&Reply::Pushed(page)), 1);
        assert_eq!(rows_given(&Reply::Changed(None)), 0);
        assert_eq!(rows_given(&Reply::Barrier), 0);
        let key = || vec![1, 1];
        let whole = RemoteReq::Scan {
            start: key(),
            end: vec![2],
            limit: u32::MAX,
            concern: ReadConcern::Local,
            backward: false,
        };
        assert_eq!(read_of(&whole), Some(CoreRead::Scan));
        assert_eq!(read_of(&RemoteReq::Read { key: key(), at: None }), Some(CoreRead::Point));
        assert_eq!(read_of(&RemoteReq::Cuts { start: key(), end: vec![2] }), None);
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

    fn taken() -> RemoteReq {
        RemoteReq::Taken { start: vec![1], end: vec![4] }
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

    #[test]
    fn a_hint_naming_this_node_goes_to_another_voter() {
        let (mut core, mut d) = setup(&[1, 2, 3]);
        let (tx, _rx) = channel();
        d.forward(&mut core, G, scan(), tx, ME, Nanos::ZERO);
        let (_, (_, _, node)) = d.forwarded.iter().next().map(|(o, v)| (*o, v.clone())).unwrap();
        assert_ne!(node, ME);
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
