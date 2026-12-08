//! A data range's snapshot between nodes (005 FR-012, plan «Instantáneas de un rango»). The
//! snapshot that `teseladb-multiraft` sends only carries the range's local state; a replica
//! without the data parks it and asks for the data (`Actions::snapshot_data`). This module is
//! both ends of that request on the range's core:
//!
//! - The replica that waits asks another replica of the range (any live one, in turn) for the
//!   export, piece by piece, with forwarded requests ([`Fetch`]): at most 1 MiB per answer. It
//!   writes the files whole on its disk, ingests them with the snapshot's index as the range's
//!   flushed index (clearing first an older copy of the range, which the ingestion refuses), and
//!   tells the core that the data is there.
//! - A replica asked for it exports the range's two intervals (local keys and data) once it has
//!   applied the snapshot's index, opens the files and answers each piece with a read. The export
//!   goes once the last piece was read, or after [`EXPORT_IDLE`] without a request.
//!
//! - On a core whose runtime sends files itself (012 FR-026: an io_uring disk and plaintext
//!   links), a piece of an exported file is not read here: the answer names the file's bytes
//!   ([`FileSend`]) and the runtime reads them into its ring's buffers and sends them from there.
//!   A piece it cannot read goes as "not ready".
//!
//! - The segment files of the search indexes over the range (011 FR-013) travel behind the SST
//!   files, as `teseladb_range::snapshot` bundles them: the source has its node make them off the
//!   shard when the export starts (F012: making them can take seconds) and holds them in memory
//!   with the bundle's last file; the replica hands them to its node once the SST files are
//!   ingested.
//!
//! An answer "not ready", an error or a deadline sends the replica to the next source after
//! [`FETCH_RETRY`]: a replica that waits for data does not vote, so it never waits for a leader.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_lsm::{FileRef, Lsm, LsmError};
use teseladb_multiraft::{Done, MultiRaftCore, OpError, OpId};
use teseladb_raftlog::{Disk, FileId, IoDone, IoErrno, IoOp};
use teseladb_range::sm::RangeSm;
use teseladb_range::snapshot::{Assembler, CHUNK_BYTES, Chunk, trailer_at, unbundle, write_ops};
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};

use teseladb_io::file_send::{FileSend, MAX_FILE_SEND};

use crate::coresm::CoreSm;
use crate::forward::{Fetch, FetchReply, Request};

/// Pause before asking again after "not ready" or a failure.
pub const FETCH_RETRY: Nanos = Nanos::from_millis(100);
/// An export nobody asked for in this long is removed.
pub const EXPORT_IDLE: Nanos = Nanos::from_secs(30);
/// File identifiers of this module on the core's disk thread: between the log's (from 1) and the
/// LSM's (from `0x8000_0000`).
const FILE_BASE: u32 = 0x4000_0000;
/// Identifiers this module cycles through.
const FILE_SPAN: u32 = 0x3fff_0000;
/// The newest mark: an export carries everything the source holds.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

/// Where a core takes the segment files of the search indexes for a range snapshot and gives
/// those it received (011 FR-013): the node's search indexes.
pub trait SegmentExchange: Send + Sync + 'static {
    /// The segment files in memory of the indexes with a segment over `intervals`.
    fn ship(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Vec<Vec<u8>>;
    /// Those of the indexes whose segments are not in memory (written out, or held by a query),
    /// which wait in the node's files (026 FR-035): a read the caller runs off the shards, since
    /// it may wait for the disk. `None` when there are none.
    fn ship_stored(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Option<StoredRead> {
        let _ = intervals;
        None
    }
    /// Every segment file over `intervals`, those in memory ([`SegmentExchange::ship`]) and then
    /// those in the node's files ([`SegmentExchange::ship_stored`]), as a read the caller runs off
    /// the shards: making the files of the indexes in memory compacts their graphs, seconds for a
    /// large `vectorSearch` index, which on a shard stalled its reactor (F012).
    fn ship_off_shard(self: Arc<Self>, intervals: Vec<(Vec<u8>, Vec<u8>)>) -> StoredRead {
        Box::new(move || {
            let mut files = self.ship(&intervals);
            files.extend(self.ship_stored(&intervals).map_or_else(Vec::new, |read| read()));
            files
        })
    }
    /// Takes the segment files of an ingested snapshot.
    fn receive(&self, files: Vec<Vec<u8>>);
}

/// A read of segment files from the node's disk, run off the shards.
pub type StoredRead = Box<dyn FnOnce() -> Vec<Vec<u8>> + Send>;

impl SegmentExchange for teseladb_wire::commands::Shared {
    fn ship(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Vec<Vec<u8>> {
        teseladb_wire::commands::lock(self).search.ship_over(intervals)
    }

    fn ship_stored(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Option<StoredRead> {
        let stored = teseladb_wire::commands::lock(self).search.stored_over(intervals)?;
        Some(Box::new(move || stored.read()))
    }

    /// The lock of the node's sessions is held only to copy the segments over `intervals`
    /// (F012): their files are made without it, so that the commands and the cores that take it
    /// meanwhile do not wait for the graphs' compaction.
    fn ship_off_shard(self: Arc<Self>, intervals: Vec<(Vec<u8>, Vec<u8>)>) -> StoredRead {
        Box::new(move || {
            let (memory, stored) = {
                let sessions = teseladb_wire::commands::lock(&self);
                (sessions.search.memory_over(&intervals), sessions.search.stored_over(&intervals))
            };
            let mut files = memory.files();
            files.extend(stored.map_or_else(Vec::new, |s| s.read()));
            files
        })
    }

    fn receive(&self, files: Vec<Vec<u8>>) {
        let mut tables = teseladb_wire::commands::lock(self);
        // A damaged file is left out: its index is built from the documents.
        for f in &files {
            tables.search.restore(f);
        }
    }
}

/// An export: the replica that asked, its range and the snapshot's index. Two ranges of a core
/// can have snapshots at the same index, so the range is part of it (007).
type ExportKey = (NodeId, GroupId, u64);

/// What a disk operation of this module is for. Sinks and exports carry a serial number, so that
/// a result for one that was replaced in the meantime is not taken for its successor's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    /// Writing a received file of sink `serial`.
    Write(u64),
    /// Opening an exported file of the export of `key` with this serial.
    Open(ExportKey, u64),
    /// Reading a piece of export `key` (`serial`) for request `req` of `from`, answered as `reply`
    /// says.
    Read {
        from: NodeId,
        req: u64,
        reply: Reply,
        key: ExportKey,
        serial: u64,
        file: u32,
        offset: u64,
    },
    /// Closing or removing what is no longer needed.
    Cleanup,
}

/// How a request for a piece is answered: by this core, on its connection to the node that asked,
/// or through core `.0` of the node, which received it without holding the range (007 FR-011:
/// a request reaches the core of the asker's number, and the replicas of a range may run on
/// different cores of different nodes while one moves).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Direct,
    Via(u16),
}

enum SinkState {
    /// Asks a source at this instant.
    Idle(Nanos),
    /// Waiting for piece `next` of source `from`.
    Fetching { from: NodeId, op: OpId, next: (u32, u64), asm: Assembler },
    /// Writing the files; `left` operations to go.
    Writing { refs: Vec<FileRef>, left: usize, failed: bool },
    /// Ingesting them.
    Ingesting { id: u64, refs: Vec<FileRef> },
    /// Clearing an older copy of the range before ingesting.
    Clearing { id: u64, refs: Vec<FileRef> },
}

/// The snapshot this replica waits for.
struct Sink {
    serial: u64,
    group: GroupId,
    index: u64,
    /// End of the range in the snapshot.
    end: Vec<u8>,
    /// The segment files that came with the SST files, for the node once these are ingested.
    segments: Vec<Vec<u8>>,
    /// The last entry the SST files hold, as their source stated it (007 FR-039); `None` from a
    /// source that did not.
    reach: Option<u64>,
    state: SinkState,
    /// A newer snapshot of the range the core parked meanwhile (its index and its range's end):
    /// it waits for this transfer to end, and takes its place only if no replica serves this one.
    newer: Option<(u64, Vec<u8>)>,
}

impl Sink {
    fn new(serial: u64, group: GroupId, (index, end): (u64, Vec<u8>), at: Nanos) -> Sink {
        let state = SinkState::Idle(at);
        Sink { serial, group, index, end, segments: Vec::new(), reach: None, state, newer: None }
    }

    /// Takes the newer snapshot the core waits for in place of this one; `false` if there is none.
    fn take_newer(&mut self) -> bool {
        let Some((index, end)) = self.newer.take() else { return false };
        (self.index, self.end) = (index, end);
        true
    }
}

enum SourceState {
    /// The LSM writes the exports with these identifiers.
    Exporting { pending: Vec<u64>, files: Vec<FileRef> },
    /// The files are being opened.
    Opening { files: Vec<(FileId, FileRef)>, left: usize, failed: bool },
    /// Open: pieces are read on request.
    Ready(Vec<(FileId, FileRef)>),
}

/// An export for another replica, by [`ExportKey`].
struct Source {
    serial: u64,
    group: GroupId,
    state: SourceState,
    /// The files sent after the SST files, held in memory: the segment files and, once the
    /// export is written, the bundle's last file.
    tail: Vec<Vec<u8>>,
    /// Last request.
    touched: Nanos,
    /// The replica that asked reads the last entry the export holds (007 FR-039): the bundle's
    /// last file states it.
    stated: bool,
    /// The range's flushed index each export of an interval started at
    /// ([`Transfers::on_export_started`]).
    reached: Vec<u64>,
    /// The segment files, those of the indexes in memory and those read from the node's disk
    /// (026 FR-035), being made off the shard (F012): they join the tail once made.
    reading: Option<Reading>,
    /// Once the export is written: its number of SST files and the last entry it states, for the
    /// bundle's last file, which closes the tail after the files being read.
    closing: Option<(usize, Option<u64>)>,
}

/// Segment files being read off the shard: `None` until read.
pub(crate) type Reading = Arc<std::sync::Mutex<Option<Vec<Vec<u8>>>>>;

impl Source {
    /// Whether the tail is whole: the segment files read from disk joined it and, once the
    /// export is written, the bundle's last file closes it. `false` while they are being read.
    fn seal(&mut self) -> bool {
        if let Some(reading) = &self.reading {
            let read = reading.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            let Some(files) = read else { return false };
            self.tail.extend(files);
            self.reading = None;
        }
        if let Some((ssts, index)) = self.closing.take() {
            let segments = self.tail.len();
            self.tail.push(trailer_at(ssts, segments, index));
        }
        true
    }
}

/// Starts `read` off the shard; what it gives waits in the returned slot.
pub(crate) fn read_off_shard(read: StoredRead) -> Reading {
    let slot: Reading = Arc::default();
    let filled = Arc::clone(&slot);
    teseladb_io::engine::wait::spawn_off_shard(move || {
        let files = read();
        *filled.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(files);
    });
    slot
}

/// The snapshot transfers of a core.
pub struct Transfers {
    me: NodeId,
    dir: PathBuf,
    nonce: u64,
    next_name: u64,
    next_file: u32,
    turn: usize,
    ingested: u64,
    sink: Option<Sink>,
    /// Snapshots of other ranges of the core that wait for theirs to end, by range (007: one
    /// transfer at a time per core).
    queued: BTreeMap<GroupId, (u64, Vec<u8>, Nanos)>,
    sources: BTreeMap<ExportKey, Source>,
    /// The exports the LSM still writes for a source that went meanwhile: their files are
    /// removed as they come.
    orphans: BTreeSet<u64>,
    /// The files of sinks a newer snapshot replaced while the LSM ingested them or cleared the
    /// way for them, by the LSM's job: they go when the job ends.
    abandoned: BTreeMap<u64, Vec<FileRef>>,
    /// Ranges whose awaited snapshot a source called stale, for the core to reject.
    stale: Vec<GroupId>,
    ops: VecDeque<(IoOp, Tag)>,
    inflight: VecDeque<Tag>,
    /// The node's search indexes; without them a snapshot carries no segment files.
    segments: Option<Arc<dyn SegmentExchange>>,
    /// Whether the runtime sends the pieces of exported files itself (012 FR-026).
    file_sends: bool,
    /// Answers whose piece the runtime reads and sends.
    files_out: Vec<(NodeId, FileSend)>,
    /// Every node reads range format 8: a replica that waits asks its source for the last entry
    /// the export holds (007 FR-039). Off while a node of 0.2.2 may be the source.
    stated: bool,
    /// Answers to requests another core of the node received: `(that core, (asker, request),
    /// answer)`, for that core to send.
    relayed: Vec<(u16, (NodeId, u64), Bytes)>,
    /// How a read of segment files leaves the shard: [`read_off_shard`]; a test holds the reads
    /// back to see what runs on the core.
    off_shard: fn(StoredRead) -> Reading,
}

fn not_ready() -> Bytes {
    Bytes::from_vec(FetchReply::NotReady.encode())
}

impl Transfers {
    /// The transfers of node `me`, with their files under `dir`; `nonce` tells this life's file
    /// names from those an earlier one may have left.
    pub fn new(me: NodeId, dir: PathBuf, nonce: u64) -> Transfers {
        Transfers {
            me,
            dir,
            nonce,
            next_name: 0,
            next_file: 0,
            turn: 0,
            ingested: 0,
            sink: None,
            queued: BTreeMap::new(),
            sources: BTreeMap::new(),
            orphans: BTreeSet::new(),
            abandoned: BTreeMap::new(),
            stale: Vec::new(),
            ops: VecDeque::new(),
            inflight: VecDeque::new(),
            segments: None,
            file_sends: false,
            files_out: Vec::new(),
            stated: false,
            relayed: Vec::new(),
            off_shard: read_off_shard,
        }
    }

    /// Whether every node reads range format 8 (007 FR-039): the replicas that wait then ask
    /// their sources for the last entry the data holds, and ingest it with that entry as the
    /// range's flushed index.
    pub fn set_stated(&mut self, on: bool) {
        self.stated = on;
    }

    /// Whether the runtime sends the pieces of exported files itself (012 FR-026).
    pub fn set_file_sends(&mut self, on: bool) {
        self.file_sends = on;
    }

    /// Moves the answers whose piece the runtime reads and sends to `out`.
    pub fn take_file_sends(&mut self, out: &mut Vec<(NodeId, FileSend)>) {
        out.append(&mut self.files_out);
    }

    /// The transfers sending and receiving the segment files of `segments` with the snapshots.
    pub fn with_segments(self, segments: Arc<dyn SegmentExchange>) -> Transfers {
        Transfers { segments: Some(segments), ..self }
    }

    /// Whether a snapshot is waiting for its data here.
    pub fn waiting(&self) -> bool {
        self.sink.is_some()
    }

    /// Whether a snapshot of range `group` is waiting for its data here.
    pub fn waiting_for(&self, group: GroupId) -> bool {
        self.sink.as_ref().is_some_and(|s| s.group == group) || self.queued.contains_key(&group)
    }

    /// The index of the snapshot of range `group` whose data this core waits for (0: the range
    /// as its split left it), if it waits for one.
    pub fn wanted_index(&self, group: GroupId) -> Option<u64> {
        match &self.sink {
            Some(s) if s.group == group => Some(s.index),
            _ => self.queued.get(&group).map(|(index, ..)| *index),
        }
    }

    /// The range whose snapshot is being received.
    pub fn sink_group(&self) -> Option<GroupId> {
        self.sink.as_ref().map(|s| s.group)
    }

    /// Snapshots received and ingested in this life.
    pub fn ingested(&self) -> u64 {
        self.ingested
    }

    /// Ranges whose awaited snapshot no replica serves any more, since the last call: the caller
    /// rejects it (`MultiRaftCore::reject_awaited`) so that the leader sends a newer one.
    pub fn take_stale(&mut self) -> Vec<GroupId> {
        std::mem::take(&mut self.stale)
    }

    /// Exports kept for other replicas.
    pub fn exports(&self) -> usize {
        self.sources.len()
    }

    fn name(&mut self, what: &str) -> PathBuf {
        self.next_name += 1;
        self.dir.join(format!("{what}-{:016x}-{}", self.nonce, self.next_name))
    }

    fn serial(&mut self) -> u64 {
        self.next_name += 1;
        self.next_name
    }

    fn file_id(&mut self) -> FileId {
        let id = FileId(FILE_BASE + self.next_file);
        self.next_file = (self.next_file + 1) % FILE_SPAN;
        id
    }

    /// The core parked the snapshot `index` of `group`, whose range ends at `end`, until its
    /// data is here; index 0 asks for the range as its split left it, for a replica that waits
    /// for a snapshot no leader sends.
    pub fn want(&mut self, group: GroupId, index: u64, end: Vec<u8>, now: Nanos) {
        if let Some(s) = self.sink.as_mut().filter(|s| s.group == group && s.index == index) {
            s.newer = None;
            return;
        }
        // The transfer of an older snapshot of the range goes on to its end, and the newer one
        // waits for it. A leader that sends a newer snapshot each time it takes one (at least
        // every few seconds while entries are applied, and the replica asks for it) would
        // otherwise start the transfer over each time, and a transfer slower than that would never
        // end (e2e shared cluster, 7-12-2026: range 1 of a node waited for 40 minutes). Once its
        // data is in, the core installs the newer one if the data reaches it, or asks again.
        // Index 0 (the range as its split left it) is no snapshot's: one that comes replaces it.
        if let Some(s) =
            self.sink.as_mut().filter(|s| s.group == group && s.index != 0 && index != 0)
        {
            s.newer = Some((index, end));
            return;
        }
        // Another range's transfer goes on, or other ranges wait for their turn: this one waits
        // behind them, from the first time it asked (007: one transfer at a time per core, which
        // never holds a range back for good).
        let busy = self.sink.as_ref().is_some_and(|s| s.group != group);
        if busy || (self.sink.is_none() && !self.queued.is_empty()) {
            let since = self.queued.get(&group).map_or(now, |(.., at)| *at);
            self.queued.insert(group, (index, end, since));
            return;
        }
        // The files of a replaced sink still being written go once written; those of one being
        // ingested or cleared belong to the LSM's job until it ends, and go then.
        match self.sink.take().map(|s| s.state) {
            Some(SinkState::Writing { refs, .. }) => self.cleanup(&[], &refs),
            Some(SinkState::Ingesting { id, refs } | SinkState::Clearing { id, refs }) => {
                self.abandoned.insert(id, refs);
            }
            Some(SinkState::Idle(_) | SinkState::Fetching { .. }) | None => {}
        }
        let serial = self.serial();
        self.sink = Some(Sink::new(serial, group, (index, end), now));
    }

    /// Forgets the snapshots the core no longer waits for (a newer one replaced one, and its
    /// data was here): asking for them would hold back the other ranges' transfers. One whose
    /// files are being written or ingested ends by itself.
    pub fn forget_unawaited(&mut self, core: &MultiRaftCore<CoreSm>) {
        // The range as its split left it (index 0) is wanted while the replica waits for a
        // snapshot no leader sends.
        let awaited = |g: &GroupId, index: u64| {
            core.awaits_snapshot(*g)
                || (index == 0
                    && core.state_machine(*g).is_some_and(|sm| {
                        use teseladb_multiraft::StateMachine;
                        sm.needs_snapshot()
                    }))
        };
        self.queued.retain(|g, (index, ..)| awaited(g, *index));
        let obsolete = self.sink.as_ref().is_some_and(|s| {
            matches!(s.state, SinkState::Idle(_) | SinkState::Fetching { .. })
                && !awaited(&s.group, s.index)
        });
        if obsolete {
            self.sink = None;
        }
    }

    /// Next disk operation, if any.
    pub fn poll_io(&mut self) -> Option<IoOp> {
        let (op, tag) = self.ops.pop_front()?;
        self.inflight.push_back(tag);
        Some(op)
    }

    /// Asks a source for the next piece, and removes the exports nobody asks for. `nodes` are the
    /// range's replicas this node knows of.
    pub fn tick(&mut self, core: &mut MultiRaftCore<CoreSm>, nodes: &[NodeId], now: Nanos) {
        let idle: Vec<ExportKey> = self
            .sources
            .iter()
            .filter(|(_, s)| now.saturating_since(s.touched) >= EXPORT_IDLE)
            .map(|(k, _)| *k)
            .collect();
        for key in idle {
            self.drop_source(key);
        }
        // The range that has waited the longest goes next.
        let next = self.queued.iter().min_by_key(|(_, (.., at))| *at).map(|(g, _)| *g);
        if self.sink.is_none()
            && let Some((group, (index, end, at))) = next.and_then(|g| self.queued.remove_entry(&g))
        {
            let serial = self.serial();
            self.sink = Some(Sink::new(serial, group, (index, end), at));
        }
        let Some(sink) = &self.sink else { return };
        let SinkState::Idle(at) = sink.state else { return };
        if now < at {
            return;
        }
        let group = sink.group;
        // A snapshot whose range covers another range this core holds is older than a split
        // this core already applied or received: its data would land over that range's (an
        // ingestion clears what is there first). It needs a newer snapshot (D-067), which may
        // be waiting already.
        let sink = self.sink.as_mut().expect("checked above");
        while covers_another(core, group, &sink.end) {
            if !sink.take_newer() {
                sink.state = SinkState::Idle(now + FETCH_RETRY);
                self.stale.push(group);
                return;
            }
        }
        let index = sink.index;
        let mut candidates: Vec<NodeId> = nodes.to_vec();
        let conf = core.conf(group).cloned().unwrap_or_default();
        candidates.extend(conf.voters.iter().chain(&conf.learners));
        candidates.retain(|n| *n != self.me);
        candidates.sort_unstable();
        candidates.dedup();
        let sink = self.sink.as_mut().expect("checked above");
        let Some(&from) = candidates.get(self.turn % candidates.len().max(1)) else {
            sink.state = SinkState::Idle(now + FETCH_RETRY);
            return;
        };
        self.turn = self.turn.wrapping_add(1);
        let first = Fetch { group, index, file: 0, offset: 0, stated: self.stated };
        let op = fetch(core, first, from, now);
        let asm = Assembler::new(group, index);
        sink.state = SinkState::Fetching { from, op, next: (0, 0), asm };
    }

    /// The end of one of the core's operations; `false` if it was not one of this module's.
    pub fn on_done(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        op: OpId,
        r: &Result<Done<crate::coresm::CoreOutput>, OpError>,
        now: Nanos,
    ) -> bool {
        let stated = self.stated;
        let Some(sink) = &mut self.sink else { return false };
        let (group, index) = (sink.group, sink.index);
        let SinkState::Fetching { from, op: waiting, next, asm } = &mut sink.state else {
            return false;
        };
        if *waiting != op {
            return false;
        }
        let reply = match r {
            Ok(Done::Forwarded(body)) => FetchReply::decode(body).ok(),
            _ => None,
        };
        let chunk = match reply {
            Some(FetchReply::Chunk(c)) => c,
            // No replica will serve this snapshot: the core asks the leader for a newer one, and
            // the sink keeps asking until it replaces this one.
            Some(FetchReply::Stale) => {
                sink.state = SinkState::Idle(now + FETCH_RETRY);
                // A newer snapshot the core waits for takes its place.
                if !sink.take_newer() {
                    self.stale.push(group);
                }
                return true;
            }
            // Not ready, an error or no answer: the next source, a little later.
            _ => {
                sink.state = SinkState::Idle(now + FETCH_RETRY);
                return true;
            }
        };
        let piece_end = chunk.offset + chunk.data.len() as u64;
        let after =
            if piece_end >= chunk.size { (chunk.file + 1, 0) } else { (chunk.file, piece_end) };
        match asm.add(chunk) {
            Ok(None) => {
                *next = after;
                let f = Fetch { group, index, file: after.0, offset: after.1, stated };
                *waiting = fetch(core, f, *from, now);
            }
            Ok(Some(files)) => match unbundle(files) {
                Some(b) => {
                    sink.segments = b.segments;
                    sink.reach = b.index;
                    self.write(core, lsm, &b.ssts);
                }
                None => sink.state = SinkState::Idle(now + FETCH_RETRY),
            },
            Err(_) => sink.state = SinkState::Idle(now + FETCH_RETRY),
        }
        true
    }

    /// Writes the files received whole.
    fn write(&mut self, core: &MultiRaftCore<CoreSm>, lsm: &mut Lsm, files: &[Vec<u8>]) {
        let dir = self.name("incoming");
        let first = self.file_id();
        // The identifiers the files take after the first.
        for _ in 1..files.len() {
            self.file_id();
        }
        let (ops, refs) = write_ops(files, &dir, first);
        // An empty range has no files to write: its index is ingested at once.
        if ops.is_empty() {
            self.ingest(core, lsm, refs);
            return;
        }
        let left = ops.len();
        let sink = self.sink.as_mut().expect("a sink that writes");
        self.ops.extend(ops.into_iter().map(|op| (op, Tag::Write(sink.serial))));
        sink.state = SinkState::Writing { refs, left, failed: false };
    }

    /// Ingests the files of the sink's snapshot with the last entry they hold as the range's
    /// flushed index, as their source stated it (007 FR-039): data and index agree, and the range
    /// applies the entries in between from the snapshot's state without writing them again, or
    /// skips them if it opens again first. A source of 0.2.2 states nothing, and its data takes
    /// the snapshot's index.
    fn ingest(&mut self, core: &MultiRaftCore<CoreSm>, lsm: &mut Lsm, refs: Vec<FileRef>) {
        let sink = self.sink.as_mut().expect("a sink that ingests");
        let intervals = intervals(core, sink.group, &sink.end);
        let flushed = sink.reach.map_or(sink.index, |r| r.max(sink.index));
        let id = lsm.ingest_range(refs.clone(), intervals, (sink.group, flushed));
        sink.state = SinkState::Ingesting { id, refs };
    }

    /// A request of another replica for a piece of the export of a range this core holds.
    pub fn on_fetch(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        from: (NodeId, u64),
        f: Fetch,
        now: Nanos,
    ) {
        self.serve(core, lsm, (from, Reply::Direct), f, now);
    }

    /// [`Transfers::on_fetch`] for a request that core `via` of the node received without
    /// holding the range: the answers go back through that core ([`Transfers::take_relayed`]),
    /// which sends them on the connection the request came by.
    pub fn on_fetch_for(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        from: (NodeId, u64),
        f: Fetch,
        via: u16,
        now: Nanos,
    ) {
        self.serve(core, lsm, (from, Reply::Via(via)), f, now);
    }

    /// The answers to requests other cores of the node received, since the last call, with the
    /// core each goes back through: `(core, (asker, request), answer)`.
    pub fn take_relayed(&mut self) -> Vec<(u16, (NodeId, u64), Bytes)> {
        std::mem::take(&mut self.relayed)
    }

    /// Answers request `req` of `from` with `body`, as `reply` says.
    fn answer(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        ((from, req), reply): ((NodeId, u64), Reply),
        body: Bytes,
    ) {
        match reply {
            Reply::Direct => core.answer_forward(from, req, body),
            Reply::Via(via) => self.relayed.push((via, (from, req), body)),
        }
    }

    fn serve(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        asker: ((NodeId, u64), Reply),
        f: Fetch,
        now: Nanos,
    ) {
        let ((from, req), reply) = asker;
        let key = (from, f.group, f.index);
        // A replica that waits for a snapshot has nothing of its range to give.
        let applied = core.state_machine(f.group).and_then(CoreSm::range).filter(|sm| {
            use teseladb_multiraft::StateMachine;
            !sm.needs_snapshot()
        });
        let applied = applied.map(|sm| {
            use teseladb_multiraft::StateMachine;
            (sm.applied_index(), sm.snapshot_floor(), sm.intervals())
        });
        let Some((applied, floor, intervals)) = applied else {
            self.answer(core, asker, not_ready());
            return;
        };
        // A snapshot from before the range's last split is never served (D-067): the export is
        // the range as it is now, without the part that split gave away, and the replica that
        // asks would replay the split over nothing. It needs a newer snapshot.
        // Index 0 is a range as its split left it (a replica that never applied its parent's
        // cut, 007): only one that applied nothing of its own log has it.
        if f.index < floor || (f.index == 0 && applied > 0) {
            self.answer(core, asker, Bytes::from_vec(FetchReply::Stale.encode()));
            return;
        }
        // A request for the first piece with no export yet, or after an earlier one ended,
        // starts one.
        if !self.sources.contains_key(&key) {
            if (f.file, f.offset) == (0, 0) && applied >= f.index {
                let dir = self.name("export");
                // Each export reports the range's flushed index when it takes its files: the last
                // entry it holds, which may be past the snapshot's index (007 FR-039).
                let pending = intervals
                    .iter()
                    .map(|(start, end)| lsm.export_for(f.group, (start, end), NEWEST, dir.clone()))
                    .collect();
                let state = SourceState::Exporting { pending, files: Vec::new() };
                let serial = self.serial();
                // The segment files, those in memory and those of the indexes not in memory
                // (026 FR-035), are made off the shard (F012) and join the tail once made.
                let reading = self
                    .segments
                    .as_ref()
                    .map(|s| (self.off_shard)(Arc::clone(s).ship_off_shard(intervals.to_vec())));
                let source = Source {
                    serial,
                    group: f.group,
                    state,
                    tail: Vec::new(),
                    touched: now,
                    stated: f.stated,
                    reached: Vec::new(),
                    reading,
                    closing: None,
                };
                self.sources.insert(key, source);
            }
            self.answer(core, asker, not_ready());
            return;
        }
        let source = self.sources.get_mut(&key).expect("checked above");
        source.touched = now;
        // Every piece states how many files there are: the tail has to be whole first.
        if !matches!(source.state, SourceState::Ready(_)) || !source.seal() {
            self.answer(core, asker, not_ready());
            return;
        }
        let SourceState::Ready(files) = &source.state else {
            self.answer(core, asker, not_ready());
            return;
        };
        let Some((id, r)) = files.get(f.file as usize) else {
            // A file of the tail, from memory.
            let at = f.file as usize - files.len();
            let Some(whole) = source.tail.get(at) else {
                self.answer(core, asker, not_ready());
                return;
            };
            let start = (f.offset as usize).min(whole.len());
            let data = whole[start..whole.len().min(start + CHUNK_BYTES)].to_vec();
            let (file, size) = (f.file, whole.len() as u64);
            let total = files.len() + source.tail.len();
            let last = at + 1 == source.tail.len() && f.offset + data.len() as u64 >= size;
            let c = Chunk {
                range: f.group,
                index: f.index,
                file,
                files: total as u32,
                offset: f.offset,
                size,
                data,
            };
            self.answer(core, asker, Bytes::from_vec(FetchReply::Chunk(c).encode()));
            if last {
                self.drop_source(key);
            }
            return;
        };
        let len = r.size.saturating_sub(f.offset).min(CHUNK_BYTES as u64) as u32;
        // The runtime sends a piece on this core's connection: only for a request that came by it.
        if self.file_sends && reply == Reply::Direct && len > 0 && len <= MAX_FILE_SEND {
            let c = Chunk {
                range: f.group,
                index: f.index,
                file: f.file,
                files: (files.len() + source.tail.len()) as u32,
                offset: f.offset,
                size: r.size,
                data: Vec::new(),
            };
            let send = FileSend {
                req,
                hlc: Some(core.answer_clock()),
                head: FetchReply::chunk_head(&c, u64::from(len)),
                file: *id,
                offset: f.offset,
                len,
                fallback: not_ready(),
            };
            self.files_out.push((from, send));
            return;
        }
        let (serial, file, offset) = (source.serial, f.file, f.offset);
        let tag = Tag::Read { from, req, reply, key, serial, file, offset };
        let op = IoOp::ReadAt { file: *id, offset: f.offset, len, token: req };
        self.ops.push_back((op, tag));
    }

    /// Closes and removes the files of an export. What the LSM has not written of it yet is
    /// removed when it comes ([`Transfers::on_exported`]).
    fn drop_source(&mut self, key: ExportKey) {
        let s = self.sources.remove(&key).expect("an export of this module");
        let (open, files): (Vec<FileId>, Vec<FileRef>) = match s.state {
            SourceState::Exporting { pending, files } => {
                self.orphans.extend(pending);
                (Vec::new(), files)
            }
            SourceState::Opening { files, .. } | SourceState::Ready(files) => {
                files.into_iter().unzip()
            }
        };
        self.cleanup(&open, &files);
    }

    /// Closes and removes `files`, then their directories, which only held them.
    fn cleanup(&mut self, open: &[FileId], files: &[FileRef]) {
        for &file in open {
            self.ops.push_back((IoOp::Close { file }, Tag::Cleanup));
        }
        for f in files {
            self.ops.push_back((IoOp::Remove { path: f.path.clone() }, Tag::Cleanup));
        }
        self.remove_dirs(files);
    }

    /// Removes the directories of `files` once the files are gone from them (removed, or moved
    /// into the LSM by an ingestion).
    fn remove_dirs(&mut self, files: &[FileRef]) {
        let dirs: BTreeSet<PathBuf> =
            files.iter().filter_map(|f| f.path.parent().map(Path::to_path_buf)).collect();
        for path in dirs {
            self.ops.push_back((IoOp::RemoveDir { path }, Tag::Cleanup));
        }
    }

    /// The LSM's export `id` took its files with the range's flushed index at `flushed`
    /// (`Completions::exported_flushed`): the last entry it holds (007 FR-039).
    pub fn on_export_started(&mut self, id: u64, flushed: u64) {
        let source = self.sources.values_mut().find(
            |s| matches!(&s.state, SourceState::Exporting { pending, .. } if pending.contains(&id)),
        );
        if let Some(s) = source {
            s.reached.push(flushed);
        }
    }

    /// The LSM finished export `id` with these files. Those of an export whose source went
    /// while the LSM wrote them are removed: nothing would read or remove them later, and a
    /// node whose exports went that way one after the other kept every one of them (a node of
    /// one core and 256 MB that took a million documents on 23-11-2026: 26 GB in 4,760 files of
    /// its transfer directory for 750 MB of data, and a full disk).
    pub fn on_exported(&mut self, id: u64, written: Vec<FileRef>) {
        if self.orphans.remove(&id) {
            self.cleanup(&[], &written);
            return;
        }
        let mut finished = None;
        for (key, s) in &mut self.sources {
            let SourceState::Exporting { pending, files } = &mut s.state else { continue };
            let Some(at) = pending.iter().position(|p| *p == id) else { continue };
            pending.remove(at);
            files.extend(written);
            if pending.is_empty() {
                finished = Some((*key, std::mem::take(files)));
            }
            break;
        }
        let Some((key, files)) = finished else { return };
        let source = self.sources.get_mut(&key).expect("found above");
        // The two intervals' exports took their files at the same entry, or a memtable flushed
        // between them: the data would hold the local keys of one entry and the documents of
        // another. It goes, and the replica that asks starts it again.
        let reached = match source.reached.split_first() {
            Some((first, rest)) if rest.iter().all(|r| r == first) => Some(*first),
            _ => None,
        };
        if source.stated && reached.is_none() {
            self.cleanup(&[], &files);
            self.sources.remove(&key);
            return;
        }
        let index = if source.stated { reached } else { None };
        source.closing = Some((files.len(), index));
        // With segment files still being read, the first request for a piece closes the tail.
        source.seal();
        let serial = source.serial;
        // The files are opened to be read piece by piece; an empty range has none.
        let ids: Vec<(FileId, FileRef)> = files.into_iter().map(|f| (self.file_id(), f)).collect();
        for (id, f) in &ids {
            self.ops.push_back((
                IoOp::Open { file: *id, path: f.path.clone() },
                Tag::Open(key, serial),
            ));
        }
        let s = self.sources.get_mut(&key).expect("found above");
        s.state = match ids.len() {
            0 => SourceState::Ready(Vec::new()),
            left => SourceState::Opening { files: ids, left, failed: false },
        };
    }

    /// The LSM finished ingestion `id`. Returns the range whose data is now here: the caller tells
    /// the core (`MultiRaftCore::snapshot_data_ready`) once it no longer holds the LSM, which the
    /// range's restore reads.
    pub fn on_ingested(
        &mut self,
        core: &MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        id: u64,
        r: Result<(), LsmError>,
        now: Nanos,
    ) -> Option<GroupId> {
        // The ingestion of a sink a newer snapshot replaced: the LSM moved its files in, or they
        // stay unused and go.
        if let Some(refs) = self.abandoned.remove(&id) {
            match r {
                Ok(()) => self.remove_dirs(&refs),
                Err(_) => self.cleanup(&[], &refs),
            }
            return None;
        }
        let sink = self.sink.as_mut()?;
        let SinkState::Ingesting { id: waiting, refs } = &mut sink.state else { return None };
        if *waiting != id {
            return None;
        }
        let group = sink.group;
        match r {
            Ok(()) => {
                // The LSM moved the files in: their directory is empty.
                let refs = std::mem::take(refs);
                let segments = std::mem::take(&mut sink.segments);
                self.remove_dirs(&refs);
                self.sink = None;
                if let Some(exchange) = &self.segments {
                    exchange.receive(segments);
                }
                self.ingested += 1;
                return Some(group);
            }
            // An older copy of the range is still here: it goes first.
            Err(LsmError::IngestOverlap) => {
                let refs = std::mem::take(refs);
                let id = lsm.clear_range(group, intervals(core, group, &sink.end));
                sink.state = SinkState::Clearing { id, refs };
            }
            // The files stay unused: they go, and the data is asked for again.
            Err(_) => {
                let refs = std::mem::take(refs);
                sink.state = SinkState::Idle(now + FETCH_RETRY);
                self.cleanup(&[], &refs);
            }
        }
        None
    }

    /// The LSM finished clearing `id`: the ingestion goes again.
    pub fn on_cleared(&mut self, core: &MultiRaftCore<CoreSm>, lsm: &mut Lsm, id: u64) {
        // The way was cleared for a sink a newer snapshot replaced: its files are not ingested.
        if let Some(refs) = self.abandoned.remove(&id) {
            self.cleanup(&[], &refs);
            return;
        }
        let Some(sink) = &mut self.sink else { return };
        let SinkState::Clearing { id: waiting, refs } = &mut sink.state else { return };
        if *waiting != id {
            return;
        }
        let refs = std::mem::take(refs);
        self.ingest(core, lsm, refs);
    }

    /// The result of one of this module's disk operations.
    pub fn on_io_done(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        done: IoDone,
        now: Nanos,
    ) {
        let tag = self.inflight.pop_front().expect("an operation of this module in flight");
        let ok = !matches!(done, IoDone::Err { .. } | IoDone::Read { data: Err(_), .. });
        match tag {
            Tag::Cleanup => {}
            Tag::Write(serial) => self.written(core, lsm, serial, ok, now),
            Tag::Open(key, serial) => self.opened(key, serial, ok),
            Tag::Read { from, req, reply, key, serial, file, offset } => {
                let data = match done {
                    IoDone::Read { data: Ok(d), .. } => Some(d.to_vec()),
                    _ => None,
                };
                self.read(core, ((from, req), reply), (key, serial), (file, offset), data);
            }
        }
    }

    fn written(
        &mut self,
        core: &MultiRaftCore<CoreSm>,
        lsm: &mut Lsm,
        serial: u64,
        ok: bool,
        now: Nanos,
    ) {
        // A sink replaced by a newer snapshot meanwhile ignores the writes of the old one.
        let Some(Sink { state: SinkState::Writing { refs, left, failed }, .. }) =
            self.sink.as_mut().filter(|s| s.serial == serial)
        else {
            return;
        };
        *left -= 1;
        *failed |= !ok;
        if *left > 0 {
            return;
        }
        let (refs, failed) = (std::mem::take(refs), *failed);
        if failed {
            self.sink.as_mut().expect("matched above").state = SinkState::Idle(now + FETCH_RETRY);
            self.cleanup(&[], &refs);
            return;
        }
        self.ingest(core, lsm, refs);
    }

    fn opened(&mut self, key: ExportKey, serial: u64, ok: bool) {
        // An export removed (or replaced) meanwhile ignores the opens of the old one.
        let Some(Source { state: SourceState::Opening { files, left, failed }, .. }) =
            self.sources.get_mut(&key).filter(|s| s.serial == serial)
        else {
            return;
        };
        *left -= 1;
        *failed |= !ok;
        if *left > 0 {
            return;
        }
        if *failed {
            self.drop_source(key);
            return;
        }
        let files = std::mem::take(files);
        self.sources.get_mut(&key).expect("matched above").state = SourceState::Ready(files);
    }

    fn read(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        asker: ((NodeId, u64), Reply),
        (key, serial): (ExportKey, u64),
        (file, offset): (u32, u64),
        data: Option<Vec<u8>>,
    ) {
        // The export may have gone (and another started) while the piece was read.
        let source = self
            .sources
            .get(&key)
            .filter(|s| s.serial == serial)
            .map(|s| (s.group, &s.state, s.tail.len()));
        let (group, files, tail, data) = match (source, data) {
            (Some((group, SourceState::Ready(files), tail)), Some(data)) => {
                (group, files, tail, data)
            }
            _ => {
                self.answer(core, asker, not_ready());
                return;
            }
        };
        // The tail always follows (at least the bundle's last file): a file of the disk is never
        // the last piece.
        let size = files[file as usize].1.size;
        let c = Chunk {
            range: group,
            index: key.2,
            file,
            files: (files.len() + tail) as u32,
            offset,
            size,
            data,
        };
        self.answer(core, asker, Bytes::from_vec(FetchReply::Chunk(c).encode()));
    }
}

/// Directory of a core's transfer files.
pub fn transfer_dir(core_dir: &Path) -> PathBuf {
    core_dir.join("transfer")
}

/// Removes what an earlier life of the node left in a core's transfer directory `dir`, before
/// the core runs: the exports and the files received that were on disk when the process ended.
/// Each has a directory of its own, named with that life's number, so nothing of this life
/// would use or remove them, and they stayed for good (the 26 GB of [`Transfers::on_exported`]
/// were still there after the node started again).
///
/// # Errors
///
/// The error of the disk when the directory cannot be read or something in it removed.
pub fn clear(disk: &mut dyn Disk, dir: &Path) -> Result<(), IoErrno> {
    let done = |d: IoDone| match d {
        IoDone::Err { errno, .. } => Err(errno),
        IoDone::Ok(_) | IoDone::Read { .. } => Ok(()),
    };
    let entries = match disk.list(dir) {
        Ok(entries) => entries,
        // No transfer has made the directory yet.
        Err(IoErrno::NotFound) => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        match disk.list(&entry) {
            Ok(files) => {
                for path in files {
                    done(disk.execute(IoOp::Remove { path }))?;
                }
                done(disk.execute(IoOp::RemoveDir { path: entry }))?;
            }
            // A file of its own, which no transfer writes there.
            Err(_) => done(disk.execute(IoOp::Remove { path: entry }))?,
        }
    }
    Ok(())
}

/// The intervals of a snapshot of range `group` that ends at `end` (empty: where the replica
/// ends): its local keys and its data.
fn intervals(core: &MultiRaftCore<CoreSm>, group: GroupId, end: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let own = core.state_machine(group).and_then(CoreSm::range).map(RangeSm::intervals);
    let mut own = own.unwrap_or_default();
    if let Some((_, e)) = own.last_mut().filter(|_| !end.is_empty()) {
        *e = end.to_vec();
    }
    own
}

/// Whether the data of a snapshot of range `group` that ends at `end` (empty: where the replica
/// ends) overlaps another range of the core.
fn covers_another(core: &MultiRaftCore<CoreSm>, group: GroupId, end: &[u8]) -> bool {
    let Some(sm) = core.state_machine(group).and_then(CoreSm::range) else { return false };
    let start = sm.bounds().0;
    let end = if end.is_empty() { sm.bounds().1 } else { end };
    core.group_ids()
        .into_iter()
        .filter(|g| *g != group)
        .filter_map(|g| core.state_machine(g).and_then(CoreSm::range))
        .any(|other| other.bounds().0 < end && start < other.bounds().1)
}

/// Asks `from` for a piece of a snapshot.
fn fetch(core: &mut MultiRaftCore<CoreSm>, f: Fetch, from: NodeId, now: Nanos) -> OpId {
    core.forward(from, Bytes::from_vec(Request::Fetch(f).encode()), now)
}

/// Reads that a test holds back instead of running them off the shard, to see what runs on the
/// core (F012).
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod held {
    use std::cell::RefCell;
    use std::sync::Arc;

    use super::{Reading, StoredRead};

    thread_local! {
        static HELD: RefCell<Vec<(StoredRead, Reading)>> = const { RefCell::new(Vec::new()) };
    }

    /// Holds `read` back until [`run_held`].
    pub(crate) fn hold(read: StoredRead) -> Reading {
        let slot: Reading = Arc::default();
        HELD.with(|h| h.borrow_mut().push((read, Arc::clone(&slot))));
        slot
    }

    /// Runs the reads held back, as the threads off the shard would.
    pub(crate) fn run_held() {
        for (read, slot) in HELD.with(|h| std::mem::take(&mut *h.borrow_mut())) {
            *slot.lock().unwrap() = Some(read());
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use teseladb_lsm::{EntryWrite, Kind, Lookup, LsmConfig};
    use teseladb_meta::bootstrap::{DATA_END, DATA_RANGE, DATA_START};
    use teseladb_multiraft::{ApplyCtx, CoreConfig, GroupDesc, PeerFrame, StateMachine};
    use teseladb_raftlog::{CoreStore, MemDisk, StorageConfig};
    use teseladb_range::command::{Command, Put};
    use teseladb_range::sm::RangeSm;

    use super::*;
    use crate::coresm::CoreOutput;

    const G: GroupId = DATA_RANGE;
    /// Value size: 1 500 documents make a file of more than one 1 MiB piece.
    const VALUE: usize = 1 << 10;

    /// Which kind of this module's disk operation fails once, if any.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        Write,
        Open,
        Read,
    }

    /// A node with the range over its LSM, on `MemDisk`, whose disk runs synchronously.
    struct Side {
        core: MultiRaftCore<CoreSm>,
        lsm: Rc<RefCell<Lsm>>,
        disk: MemDisk,
        t: Transfers,
        ready: Vec<GroupId>,
        fault: Fault,
        fail_ingest: bool,
        /// Directories of the files created under the transfer directory, and those removed.
        dirs: (BTreeSet<PathBuf>, BTreeSet<PathBuf>),
        /// The requests of other nodes reach this core through core `relay` of its node, which
        /// does not hold the range (its runner's core changed, 007 FR-011): this core answers
        /// them through that one.
        relay: Option<u16>,
    }

    fn key(i: u32) -> Vec<u8> {
        [&DATA_START[..], format!("k{i:05}").as_bytes()].concat()
    }

    /// Node `me` holding `docs` documents written as entries 1..=docs and flushed: its range
    /// applied index `docs`.
    fn side(me: u64, docs: u32) -> Side {
        side_cut(me, docs, None)
    }

    /// [`side`] whose range then applied a `Split` at `at` as entry `docs + 1`.
    fn side_cut(me: u64, docs: u32, at: Option<Vec<u8>>) -> Side {
        side_with(me, docs, |sm| {
            let Some(at) = at else { return };
            let split =
                Command::Split { at, new_range: GroupId(G.0 + 1), records: vec![], right_live: 0 };
            let ts = Hlc { physical: u64::from(docs) + 1, logical: 0 };
            let ctx = ApplyCtx { group: G, index: u64::from(docs) + 1, term: 1, ts };
            sm.apply(&split.encode(), &ctx).unwrap();
        })
    }

    /// [`side`] whose range applied entries `docs + 1..=past` after opening, as writes of one
    /// document each, left in the memtable: its snapshot floor stays at `docs`.
    fn side_past(me: u64, docs: u32, past: u32) -> Side {
        side_with(me, docs, |sm| {
            for i in docs + 1..=past {
                let put = Put { key: key(i), value_type: 3, value: vec![7u8; VALUE] };
                let write = Command::Write {
                    puts: vec![put],
                    deletes: vec![],
                    dedup: None,
                    live_delta: 0,
                    docs: None,
                };
                let ts = Hlc { physical: u64::from(i), logical: 0 };
                let ctx = ApplyCtx { group: G, index: u64::from(i), term: 1, ts };
                sm.apply(&write.encode(), &ctx).unwrap();
            }
        })
    }

    /// [`side`] whose range then goes through `then` before its core takes it.
    fn side_with(me: u64, docs: u32, then: impl FnOnce(&mut RangeSm)) -> Side {
        let mut disk = MemDisk::new();
        let cfg = LsmConfig {
            memtable_bytes: 4 << 20,
            block_bytes: 4096,
            cache_bytes: 1 << 20,
            ..LsmConfig::default()
        };
        let (lsm, _) = Lsm::recover(&cfg, &mut disk).unwrap();
        let lsm = Rc::new(RefCell::new(lsm));
        let value = vec![7u8; VALUE];
        for i in 1..=docs {
            let k = key(i);
            let w = [EntryWrite { key: &k, kind: Kind::Put, value: &value }];
            let ts = Hlc { physical: u64::from(i), logical: 0 };
            lsm.borrow_mut().write_entry(G, u64::from(i), ts, &w).unwrap();
        }
        lsm.borrow_mut().flush();
        lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
        let mut sm =
            RangeSm::open(G, DATA_START.to_vec(), DATA_END.to_vec(), lsm.clone(), &mut disk)
                .unwrap();
        then(&mut sm);
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let mut core = MultiRaftCore::new(CoreConfig::new(NodeId(me), 0), store, me);
        // Two voters and no ticks: nobody campaigns, so nothing is applied over the seeded state.
        let desc = GroupDesc { group: G, voters: vec![NodeId(1), NodeId(2)], learners: vec![] };
        core.create_group(desc, CoreSm::Range(sm)).unwrap();
        let t = Transfers::new(NodeId(me), PathBuf::from("transfer"), me);
        let mut s = Side {
            core,
            lsm,
            disk,
            t,
            ready: Vec::new(),
            fault: Fault::None,
            fail_ingest: false,
            dirs: (BTreeSet::new(), BTreeSet::new()),
            relay: None,
        };
        s.io(Nanos::ZERO);
        s
    }

    impl Side {
        /// Runs `op`, noting the transfer directories it creates and removes.
        fn run(&mut self, op: IoOp) -> IoDone {
            match &op {
                IoOp::Create { path, .. } if path.starts_with(&self.t.dir) => {
                    self.dirs.0.extend(path.parent().map(Path::to_path_buf));
                }
                IoOp::RemoveDir { path } => {
                    self.dirs.1.insert(path.clone());
                }
                _ => {}
            }
            self.disk.execute(op)
        }

        /// Transfer directories made and never removed.
        fn left_dirs(&self) -> Vec<&PathBuf> {
            self.dirs.0.difference(&self.dirs.1).collect()
        }

        fn applied(&self) -> u64 {
            self.core.state_machine(G).map_or(0, StateMachine::applied_index)
        }

        fn lsm_done(&mut self, c: teseladb_lsm::Completions, now: Nanos) {
            let lsm = self.lsm.clone();
            for (id, flushed) in c.exported_flushed {
                self.t.on_export_started(id, flushed);
            }
            for (id, files) in c.exported {
                self.t.on_exported(id, files);
            }
            for (id, r) in c.ingested {
                let r =
                    if std::mem::take(&mut self.fail_ingest) { Err(LsmError::ReadOnly) } else { r };
                let ready = self.t.on_ingested(&self.core, &mut lsm.borrow_mut(), id, r, now);
                self.ready.extend(ready);
            }
            for id in c.cleared {
                self.t.on_cleared(&self.core, &mut lsm.borrow_mut(), id);
            }
        }

        /// Runs every disk operation, failing the one `fault` names once.
        fn io(&mut self, now: Nanos) {
            loop {
                if let Some(op) = self.core.poll_io(now) {
                    let d = self.disk.execute(op);
                    self.core.on_io_done(d, now);
                    continue;
                }
                let op = self.lsm.borrow_mut().poll_io(now);
                let c = self.lsm.borrow_mut().take_completions();
                self.lsm_done(c, now);
                if let Some(op) = op {
                    let d = self.run(op);
                    let c = self.lsm.borrow_mut().on_io_done(d, now);
                    self.lsm_done(c, now);
                    continue;
                }
                let Some(op) = self.t.poll_io() else { return };
                let hit = matches!(
                    (&op, self.fault),
                    (IoOp::WriteAt { .. }, Fault::Write)
                        | (IoOp::Open { .. }, Fault::Open)
                        | (IoOp::ReadAt { .. }, Fault::Read)
                );
                let d = if hit {
                    self.fault = Fault::None;
                    IoDone::Err { op: op.without_data(), errno: IoErrno::NoSpace }
                } else {
                    self.run(op)
                };
                let lsm = self.lsm.clone();
                self.t.on_io_done(&mut self.core, &mut lsm.borrow_mut(), d, now);
            }
        }

        /// Whether `key` is visible in the LSM.
        fn has(&mut self, k: &[u8]) -> bool {
            let ts = Hlc { physical: u64::MAX, logical: 0 };
            loop {
                let view = self.lsm.borrow().view();
                let found = view.get(&mut self.lsm.borrow_mut(), k, ts);
                match found {
                    Lookup::Hit(_) => return true,
                    Lookup::NotFound | Lookup::Failed(_) => return false,
                    Lookup::Miss(_) => {
                        self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                    }
                }
            }
        }
    }

    /// Moves what `from` produced to `to`; `true` if there was something.
    fn half(from: &mut Side, to: &mut Side, now: Nanos) -> bool {
        from.io(now);
        let me = from.t.me;
        let acts = from.core.drain_actions();
        let mut moved = false;
        for (op, r) in acts.done {
            moved = true;
            let lsm = from.lsm.clone();
            from.t.on_done(&mut from.core, &mut lsm.borrow_mut(), op, &r, now);
        }
        for f in acts.forwarded {
            moved = true;
            let Ok(Request::Fetch(fetch)) = Request::decode(&f.body) else { panic!("a fetch") };
            let lsm = from.lsm.clone();
            let asker = (f.from, f.req);
            match from.relay {
                None => from.t.on_fetch(&mut from.core, &mut lsm.borrow_mut(), asker, fetch, now),
                Some(via) => {
                    let mut lsm = lsm.borrow_mut();
                    from.t.on_fetch_for(&mut from.core, &mut lsm, asker, fetch, via, now);
                }
            }
        }
        // What the core a request came through does with the answers relayed to it: it sends them
        // on its own connection, as answers to the requests it received.
        for (via, (_, req), body) in from.t.take_relayed() {
            moved = true;
            assert_eq!(Some(via), from.relay, "relayed through the core it came through");
            let hlc = Some(from.core.answer_clock());
            to.core.on_peer_message(me, PeerFrame::ForwardResp { req, hlc, body }, now);
        }
        // What a runtime that sends files does (012 FR-026): it reads the piece and sends it
        // behind its head, or the fallback when the read fails.
        let mut sends = Vec::new();
        from.t.take_file_sends(&mut sends);
        assert!(
            from.relay.is_none() || sends.is_empty(),
            "a piece of a relayed request went on this core's connection, to a core that never asked"
        );
        for (_, send) in sends {
            moved = true;
            let read =
                IoOp::ReadAt { file: send.file, offset: send.offset, len: send.len, token: 0 };
            let failed = from.fault == Fault::Read;
            if failed {
                from.fault = Fault::None;
            }
            let data = match from.run(read) {
                IoDone::Read { data: Ok(d), .. } if !failed && d.len() == send.len as usize => {
                    Some(d)
                }
                _ => None,
            };
            let body = data.map_or(send.fallback.clone(), |d| {
                Bytes::from_vec([&send.head[..], d.as_ref()].concat())
            });
            to.core.on_peer_message(
                me,
                PeerFrame::ForwardResp { req: send.req, hlc: send.hlc, body },
                now,
            );
        }
        for (_, frame) in acts.send {
            // An answer this core sends on its own connection reaches a core of the asker that
            // never asked: lost.
            if from.relay.is_some() && matches!(frame, PeerFrame::ForwardResp { .. }) {
                continue;
            }
            // Only forwards and their answers matter here, not the range's own Raft.
            if matches!(frame, PeerFrame::Forward { .. } | PeerFrame::ForwardResp { .. }) {
                moved = true;
                to.core.on_peer_message(me, frame, now);
            }
        }
        moved
    }

    /// Moves the frames of `a` and `b` between them, and what they ask of each other's
    /// transfers, until both are quiet.
    fn exchange(a: &mut Side, b: &mut Side, now: Nanos) {
        for _ in 0..1000 {
            let moved = half(a, b, now) | half(b, a, now);
            if !moved {
                return;
            }
        }
        panic!("never quiet");
    }

    /// Ticks and exchanges until the sink has its data, or `steps` rounds of [`FETCH_RETRY`] pass.
    fn transfer(src: &mut Side, dst: &mut Side, index: u64, steps: u32) -> Nanos {
        let mut now = Nanos::from_secs(1);
        dst.t.want(G, index, Vec::new(), now);
        for _ in 0..steps {
            let nodes = [src.t.me];
            dst.t.tick(&mut dst.core, &nodes, now);
            src.t.tick(&mut src.core, &[], now);
            exchange(src, dst, now);
            if !dst.ready.is_empty() {
                return now;
            }
            now = now + FETCH_RETRY;
        }
        now
    }

    #[test]
    fn a_snapshot_travels_in_pieces_and_is_ingested() {
        travels_in_pieces(false);
    }

    #[test]
    fn a_snapshot_travels_in_pieces_the_runtime_reads_and_sends() {
        // 012 FR-026: the source hands the pieces of its files to the runtime instead of reading
        // them, and the replica takes them as it took the ones read here.
        travels_in_pieces(true);
    }

    fn travels_in_pieces(file_sends: bool) {
        let mut src = side(1, 1500);
        src.t.set_file_sends(file_sends);
        let mut dst = side(2, 0);
        let index = src.applied();
        assert_eq!(index, 1500);
        transfer(&mut src, &mut dst, index, 20);
        assert_eq!(dst.ready, [G]);
        assert_eq!((dst.t.ingested(), dst.t.waiting()), (1, false));
        assert_eq!(dst.lsm.borrow().flushed_index(G), index);
        assert!(dst.has(&key(1)) && dst.has(&key(1500)));
        // The export went with its last piece, and no transfer directory is left on either side.
        assert_eq!(src.t.exports(), 0);
        assert!(src.left_dirs().is_empty(), "{:?}", src.left_dirs());
        assert!(dst.left_dirs().is_empty(), "{:?}", dst.left_dirs());
    }

    /// The leader takes a newer snapshot while the data of the parked one travels, and the
    /// replica parks each one in turn (e2e shared cluster, 7-12-2026: range 1 of a node waited 40
    /// minutes, its transfer started over with every newer snapshot of its leader, which sends one
    /// every 2 s to a replica that does not answer). The transfer under way goes on to its end.
    #[test]
    fn a_newer_snapshot_does_not_start_over_the_transfer_under_way() {
        let mut src = side_past(1, 1500, 1540);
        let mut dst = side(2, 0);
        dst.t.set_stated(true);
        let mut now = Nanos::from_secs(1);
        dst.t.want(G, 1500, Vec::new(), now);
        for step in 1..=30u64 {
            dst.t.tick(&mut dst.core, &[src.t.me], now);
            src.t.tick(&mut src.core, &[], now);
            exchange(&mut src, &mut dst, now);
            if !dst.ready.is_empty() {
                break;
            }
            // A newer snapshot of the leader each round.
            dst.t.want(G, 1500 + step, Vec::new(), now);
            now = now + FETCH_RETRY;
        }
        assert_eq!(dst.ready, [G], "the transfer never ended");
        assert!(dst.has(&key(1)) && dst.has(&key(1540)));
        assert_eq!(dst.lsm.borrow().flushed_index(G), 1540);
    }

    /// A range whose snapshot waits for the transfer of another range of the core goes before that
    /// range asks again: one transfer at a time per core never starves the others (the same node:
    /// ranges 2 and 5 waited behind range 1 for good).
    #[test]
    fn a_range_that_waits_its_turn_goes_before_one_that_asks_again() {
        let mut src = side(1, 10);
        let mut dst = side(2, 0);
        let other = GroupId(G.0 + 7);
        dst.t.want(G, 10, Vec::new(), Nanos::from_secs(1));
        dst.t.want(other, 6, Vec::new(), Nanos::from_secs(1));
        transfer(&mut src, &mut dst, 10, 20);
        assert_eq!(dst.ready, [G]);
        assert_eq!(dst.t.sink_group(), None);
        let later = Nanos::from_secs(5);
        dst.t.want(G, 20, Vec::new(), later);
        dst.t.tick(&mut dst.core, &[], later);
        assert_eq!(dst.t.sink_group(), Some(other));
        assert_eq!(dst.t.wanted_index(G), Some(20), "G waits in turn");
    }

    /// A newer snapshot waits behind the transfer of an older one of the range, and takes its place
    /// once no replica serves the older one (a split past it, D-067): no stale snapshot is reported
    /// for the core to reject, since the core waits for the newer one.
    #[test]
    fn a_newer_snapshot_takes_the_place_of_a_stale_one() {
        let at = key(500);
        let mut src = side_cut(1, 1000, Some(at));
        let mut dst = side(2, 0);
        dst.t.want(G, 900, Vec::new(), Nanos::from_secs(1));
        dst.t.want(G, 1001, Vec::new(), Nanos::from_secs(1));
        assert_eq!(dst.t.wanted_index(G), Some(900), "the older one goes on");
        let mut now = Nanos::from_secs(1);
        for _ in 0..20 {
            dst.t.tick(&mut dst.core, &[src.t.me], now);
            src.t.tick(&mut src.core, &[], now);
            exchange(&mut src, &mut dst, now);
            if !dst.ready.is_empty() {
                break;
            }
            now = now + FETCH_RETRY;
        }
        assert!(dst.t.take_stale().is_empty(), "the newer one replaced it");
        assert_eq!(dst.ready, [G]);
        assert_eq!(dst.lsm.borrow().flushed_index(G), 1001);
    }

    /// A node runs the range on another core than the one the asking replica's requests reach
    /// (archive-release run arc4a: range 25 on core 1 of one node and core 2 of the others; every
    /// request for its data reached core 1 of the others, which answered "not ready" for good).
    /// The core that holds it serves the pieces, and its answers go back through the core the
    /// requests came through, read here even where the runtime sends files: the runtime of this
    /// core would send them on its own connection, whose answers the asker does not wait for.
    #[test]
    fn a_snapshot_asked_of_another_core_of_the_node_is_served_by_the_core_that_holds_it() {
        let mut src = side(1, 1500);
        src.t.set_file_sends(true);
        src.relay = Some(2);
        let mut dst = side(2, 0);
        transfer(&mut src, &mut dst, 1500, 20);
        assert_eq!(dst.ready, [G]);
        assert!(dst.has(&key(1)) && dst.has(&key(1500)));
        assert_eq!(src.t.exports(), 0);
        // A core that holds the range answers "not ready" through the other core too.
        let mut behind = side(1, 5);
        behind.relay = Some(4);
        let mut dst = side(2, 0);
        transfer(&mut behind, &mut dst, 50, 3);
        assert!(dst.ready.is_empty() && dst.t.waiting());
    }

    /// A replica that waits for a snapshot whose source has applied past its index gets the data
    /// with the last entry it holds, and ingests it with that entry as the range's flushed index
    /// (007 FR-039): data and index agree. While some node is of 0.2.2 it asks without, gets the
    /// 0.2.2 bundle and ingests the data at the snapshot's index, as before.
    #[test]
    fn the_data_of_a_snapshot_is_ingested_at_the_entry_its_source_says_it_reaches() {
        for stated in [true, false] {
            // Flushed up to 20 (its snapshot floor), then entries 21 to 40 in the memtable.
            let mut src = side_past(1, 20, 40);
            let mut dst = side(2, 0);
            dst.t.set_stated(stated);
            transfer(&mut src, &mut dst, 25, 20);
            assert_eq!(dst.ready, [G], "stated {stated}");
            let flushed = dst.lsm.borrow().flushed_index(G);
            assert_eq!(flushed, if stated { 40 } else { 25 }, "stated {stated}");
            assert!(dst.has(&key(40)), "the data is the source's newest");
            assert_eq!(src.t.exports(), 0);
            assert!(src.left_dirs().is_empty() && dst.left_dirs().is_empty());
        }
    }

    /// The two exports of a stated snapshot took their files at different entries (a memtable
    /// flushed between them): the export goes, and the replica that asks gets a new one whose
    /// data is one cut.
    #[test]
    fn an_export_whose_intervals_reach_different_entries_is_started_again() {
        let mut src = side(1, 10);
        let lsm = src.lsm.clone();
        let f = Fetch { group: G, index: 10, file: 0, offset: 0, stated: true };
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 1),
            f.clone(),
            Nanos::ZERO,
        );
        assert_eq!(src.t.exports(), 1);
        let pending = match &src.t.sources.values().next().expect("one").state {
            SourceState::Exporting { pending, .. } => pending.clone(),
            _ => panic!("exporting"),
        };
        src.t.on_export_started(pending[0], 10);
        src.t.on_export_started(pending[1], 11);
        src.t.on_exported(pending[0], Vec::new());
        src.t.on_exported(pending[1], Vec::new());
        assert_eq!(src.t.exports(), 0, "the export went");
        // The next first piece starts it again.
        src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), 2), f, Nanos::ZERO);
        assert_eq!(src.t.exports(), 1);
    }

    /// Intervals of a range.
    type Intervals = Vec<(Vec<u8>, Vec<u8>)>;

    /// The segment files a node gives and takes, as its search indexes would.
    #[derive(Default)]
    struct Segs {
        gives: Vec<Vec<u8>>,
        /// Those of indexes not in memory, read from the node's files.
        stored: Vec<Vec<u8>>,
        asked: std::sync::Mutex<Vec<Intervals>>,
        took: std::sync::Mutex<Vec<Vec<u8>>>,
    }

    impl SegmentExchange for Segs {
        fn ship(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Vec<Vec<u8>> {
            self.asked.lock().unwrap().push(intervals.to_vec());
            self.gives.clone()
        }
        fn ship_stored(&self, _: &[(Vec<u8>, Vec<u8>)]) -> Option<StoredRead> {
            let stored = self.stored.clone();
            (!stored.is_empty()).then(|| Box::new(move || stored) as StoredRead)
        }
        fn receive(&self, files: Vec<Vec<u8>>) {
            self.took.lock().unwrap().extend(files);
        }
    }

    fn with_segs(side: &mut Side, segs: &Arc<Segs>) {
        let t = std::mem::replace(&mut side.t, Transfers::new(NodeId(0), PathBuf::new(), 0));
        side.t = t.with_segments(segs.clone());
    }

    #[test]
    fn the_segment_files_travel_behind_the_sst_files() {
        let mut src = side(1, 300);
        let mut dst = side(2, 0);
        let gives = vec![vec![5u8; CHUNK_BYTES + 3], Vec::new(), vec![6]];
        let theirs = Arc::new(Segs { gives: gives.clone(), ..Segs::default() });
        let ours = Arc::new(Segs::default());
        with_segs(&mut src, &theirs);
        with_segs(&mut dst, &ours);
        transfer(&mut src, &mut dst, 300, 30);
        assert_eq!(dst.ready, [G]);
        assert!(dst.has(&key(1)) && dst.has(&key(300)));
        assert_eq!(*ours.took.lock().unwrap(), gives, "handed over once ingested");
        let asked = theirs.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains(&(DATA_START.to_vec(), DATA_END.to_vec())), "{asked:?}");
        assert_eq!(src.t.exports(), 0, "the last piece of the tail ends the export");
        assert!(src.left_dirs().is_empty() && dst.left_dirs().is_empty());
        // A piece of the tail past its files is not there.
        let mut src = side(1, 3);
        with_segs(&mut src, &theirs);
        let lsm = src.lsm.clone();
        for file in [0, 0, 9] {
            let f = Fetch { group: G, index: 3, file, offset: 0, stated: false };
            src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), 7), f, Nanos::ZERO);
            src.io(Nanos::ZERO);
        }
        let last = src.core.drain_actions().send.into_iter().rev().find_map(|(_, f)| match f {
            PeerFrame::ForwardResp { body, .. } => FetchReply::decode(&body).ok(),
            _ => None,
        });
        assert_eq!(last, Some(FetchReply::NotReady));
    }

    /// 026 FR-035: the segment files of the indexes not in memory on the source (written out, or
    /// held by a query) are read from its disk off the shard and travel behind those in memory,
    /// before the bundle's last file.
    #[test]
    fn the_segment_files_read_from_disk_travel_too() {
        let mut src = side(1, 300);
        let mut dst = side(2, 0);
        let gives = vec![vec![5u8; 3]];
        let stored = vec![vec![7u8; CHUNK_BYTES + 1], vec![8]];
        let theirs =
            Arc::new(Segs { gives: gives.clone(), stored: stored.clone(), ..Segs::default() });
        let ours = Arc::new(Segs::default());
        with_segs(&mut src, &theirs);
        with_segs(&mut dst, &ours);
        transfer(&mut src, &mut dst, 300, 30);
        assert_eq!(dst.ready, [G]);
        let want: Vec<Vec<u8>> = gives.into_iter().chain(stored).collect();
        assert_eq!(*ours.took.lock().unwrap(), want, "in memory and from disk");
        assert_eq!(src.t.exports(), 0);
        assert!(src.left_dirs().is_empty() && dst.left_dirs().is_empty());
    }

    use super::held::{hold, run_held};

    /// F012: making the segment files of the indexes in memory compacts their HNSW graphs, seconds
    /// for a large `vectorSearch` index, which on the core stalled its reactor past the links'
    /// silence limit in a cluster. The core only starts it off the shard and answers "not ready"
    /// meanwhile; the files travel once made.
    #[test]
    fn the_segment_files_in_memory_are_made_off_the_shard() {
        let mut src = side(1, 3);
        let gives = vec![vec![5u8; 3]];
        let stored = vec![vec![8u8; 2]];
        let theirs =
            Arc::new(Segs { gives: gives.clone(), stored: stored.clone(), ..Segs::default() });
        with_segs(&mut src, &theirs);
        src.t.off_shard = hold;
        let lsm = src.lsm.clone();
        let fetch = |src: &mut Side, req: u64, file: u32| {
            let f = Fetch { group: G, index: 3, file, offset: 0, stated: false };
            src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), req), f, Nanos::ZERO);
            src.io(Nanos::ZERO);
            src.core.drain_actions().send.into_iter().rev().find_map(|(_, f)| match f {
                PeerFrame::ForwardResp { body, .. } => FetchReply::decode(&body).ok(),
                _ => None,
            })
        };
        assert_eq!(fetch(&mut src, 1, 0), Some(FetchReply::NotReady));
        assert!(theirs.asked.lock().unwrap().is_empty(), "no segment file made on the core");
        // The export of the SST files is written meanwhile; the tail is not whole yet.
        for req in 2..6 {
            assert_eq!(fetch(&mut src, req, 0), Some(FetchReply::NotReady), "not made yet");
        }
        run_held();
        assert_eq!(theirs.asked.lock().unwrap().len(), 1, "made off the shard");
        let Some(FetchReply::Chunk(c)) = fetch(&mut src, 6, 0) else { panic!("a piece") };
        // The SST files, the segment files (in memory first, then from disk) and the bundle's
        // last file.
        assert!(c.files >= 3, "{c:?}");
        let Some(FetchReply::Chunk(m)) = fetch(&mut src, 7, c.files - 3) else { panic!() };
        assert_eq!(m.data, gives[0]);
        let Some(FetchReply::Chunk(d)) = fetch(&mut src, 8, c.files - 2) else { panic!() };
        assert_eq!(d.data, stored[0]);
    }

    #[test]
    fn the_node_search_indexes_give_and_take_segment_files() {
        use teseladb_wire::commands::search_ops::Shipped;
        let shared = teseladb_wire::commands::Shared::default();
        let all = [(Vec::new(), Vec::new())];
        assert!(SegmentExchange::ship(&shared, &all).is_empty(), "nothing built");
        let id = [4u8; 12];
        let segment = teseladb_search::indexer::SegmentFile {
            start: Vec::new(),
            end: Vec::new(),
            bytes: vec![1],
        };
        let file = Shipped { collection: 1, version: 1, files: vec![segment], unfinished: false }
            .encode(&id);
        SegmentExchange::receive(&shared, vec![b"damaged".to_vec(), file.clone()]);
        // Received files wait for a query to serve them, and travel with the ranges meanwhile
        // (026 FR-035); a damaged one was left out.
        assert_eq!(SegmentExchange::ship(&shared, &all), vec![file.clone()]);
        assert!(SegmentExchange::ship_stored(&shared, &all).is_none(), "no store");
        // Made off the shard, they are the same files (F012).
        let shared = Arc::new(shared);
        assert_eq!(Arc::clone(&shared).ship_off_shard(all.to_vec())(), vec![file]);
    }

    #[test]
    fn files_that_are_not_a_bundle_start_the_transfer_again() {
        let mut dst = side(2, 0);
        let now = Nanos::ZERO;
        dst.t.want(G, 3, Vec::new(), now);
        dst.t.tick(&mut dst.core, &[NodeId(1)], now);
        let SinkState::Fetching { op, .. } = dst.t.sink.as_ref().unwrap().state else { panic!() };
        let whole =
            Chunk { range: G, index: 3, file: 0, files: 1, offset: 0, size: 1, data: vec![1] };
        let body = Bytes::from_vec(FetchReply::Chunk(whole).encode());
        let lsm = dst.lsm.clone();
        let r = Ok(Done::Forwarded(body));
        assert!(dst.t.on_done(&mut dst.core, &mut lsm.borrow_mut(), op, &r, now));
        assert!(matches!(dst.t.sink.as_ref().unwrap().state, SinkState::Idle(_)));
    }

    #[test]
    fn a_replica_with_an_old_copy_clears_it_before_ingesting() {
        let mut src = side(1, 40);
        let mut dst = side(2, 10);
        transfer(&mut src, &mut dst, 40, 20);
        assert_eq!(dst.ready, [G]);
        assert_eq!(dst.lsm.borrow().flushed_index(G), 40);
        assert!(dst.has(&key(40)));
    }

    #[test]
    fn an_empty_range_travels_as_one_empty_piece() {
        let mut src = side(1, 0);
        let mut dst = side(2, 0);
        transfer(&mut src, &mut dst, 0, 20);
        assert_eq!(dst.ready, [G]);
        assert_eq!(src.t.exports(), 0);
    }

    #[test]
    fn a_source_behind_the_snapshot_or_without_the_range_is_not_ready() {
        let mut src = side(1, 5);
        let mut dst = side(2, 0);
        // The source applied 5: it never exports for 50.
        transfer(&mut src, &mut dst, 50, 5);
        assert!(dst.ready.is_empty() && dst.t.waiting());
        assert_eq!(src.t.exports(), 0);
        // Asked again for the same snapshot, nothing changes.
        dst.t.want(G, 50, Vec::new(), Nanos::ZERO);
        assert!(dst.t.waiting());
        // A core without the range answers "not ready".
        let (store, _) =
            CoreStore::recover(&StorageConfig::default(), 0, &mut MemDisk::new()).unwrap();
        let mut bare: MultiRaftCore<CoreSm> =
            MultiRaftCore::new(CoreConfig::new(NodeId(3), 0), store, 3);
        let f = Fetch { group: G, index: 1, file: 0, offset: 0, stated: false };
        let mut t = Transfers::new(NodeId(3), PathBuf::from("t"), 3);
        t.on_fetch(&mut bare, &mut src.lsm.borrow_mut(), (NodeId(2), 9), f.clone(), Nanos::ZERO);
        let sent = bare.drain_actions().send;
        let answer = sent.iter().find_map(|(_, f)| match f {
            PeerFrame::ForwardResp { body, .. } => Some(body.to_vec()),
            _ => None,
        });
        assert_eq!(answer, Some(FetchReply::NotReady.encode()));
    }

    #[test]
    fn a_replica_that_waits_for_a_snapshot_serves_none() {
        // Opened with nothing of its range, it would export what an older life of the range left
        // in its LSM, or nothing at all.
        let mut src = side(1, 0);
        let mut waiting = RangeSm::open(
            G,
            DATA_START.to_vec(),
            DATA_END.to_vec(),
            src.lsm.clone(),
            &mut src.disk,
        )
        .unwrap();
        waiting.expect_snapshot();
        assert!(waiting.needs_snapshot());
        src.core.remove_group(G).unwrap();
        let desc = GroupDesc { group: G, voters: vec![NodeId(1), NodeId(2)], learners: vec![] };
        src.core.create_group(desc, CoreSm::Range(waiting)).unwrap();
        src.io(Nanos::ZERO);
        let mut dst = side(2, 0);
        transfer(&mut src, &mut dst, 0, 5);
        assert!(dst.ready.is_empty() && dst.t.waiting());
        assert_eq!(src.t.exports(), 0);
    }

    #[test]
    fn a_snapshot_from_before_the_last_split_is_never_served() {
        // The source split its range after entry 40: an export now would lack the half it gave
        // away, and the replica would replay the split over nothing (D-067).
        let mut src = side_cut(1, 40, Some(key(20)));
        let mut dst = side(2, 0);
        transfer(&mut src, &mut dst, 40, 5);
        assert!(dst.ready.is_empty() && dst.t.waiting());
        assert_eq!(src.t.exports(), 0);
        // The source says so: the replica rejects that snapshot for a newer one.
        assert!(!dst.t.take_stale().is_empty() && dst.t.take_stale().is_empty());
        // The snapshot taken after the split is served, with the range's half only.
        let mut dst = side(2, 0);
        transfer(&mut src, &mut dst, 41, 20);
        assert_eq!(dst.ready, [G]);
        assert!(dst.has(&key(19)) && !dst.has(&key(20)));
    }

    #[test]
    fn exports_of_two_ranges_at_the_same_index_stay_apart() {
        // An export of several pieces, which stays while they are asked for, and another range of
        // the core past the data space with a snapshot at the same index.
        let mut src = side(1, 1500);
        let other = GroupId(G.0 + 1);
        let (start, end) = (vec![DATA_END[0] + 1], vec![DATA_END[0] + 2]);
        let k = [&start[..], b"x"].concat();
        let w = [EntryWrite { key: &k, kind: Kind::Put, value: b"v" }];
        let ts = Hlc { physical: 1, logical: 0 };
        src.lsm.borrow_mut().write_entry(other, 1500, ts, &w).unwrap();
        src.lsm.borrow_mut().flush();
        src.lsm.borrow_mut().run_io(&mut src.disk, Nanos::ZERO);
        let sm = RangeSm::open(other, start, end, src.lsm.clone(), &mut src.disk).unwrap();
        let desc = GroupDesc { group: other, voters: vec![NodeId(1), NodeId(2)], learners: vec![] };
        src.core.create_group(desc, CoreSm::Range(sm)).unwrap();
        src.io(Nanos::ZERO);
        let answer = |src: &mut Side, group: GroupId, file: u32| {
            let f = Fetch { group, index: 1500, file, offset: 0, stated: false };
            let lsm = src.lsm.clone();
            src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), 7), f, Nanos::ZERO);
            src.io(Nanos::ZERO);
            src.core.drain_actions().send.into_iter().find_map(|(_, f)| match f {
                PeerFrame::ForwardResp { body, .. } => FetchReply::decode(&body).ok(),
                _ => None,
            })
        };
        // The first request starts the export of `G` at 1500, which is then ready.
        assert_eq!(answer(&mut src, G, 0), Some(FetchReply::NotReady));
        let second = answer(&mut src, G, 0);
        assert!(matches!(&second, Some(FetchReply::Chunk(c)) if c.range == G), "{second:?}");
        // The other range at the same index gets an export of its own.
        assert_eq!(answer(&mut src, other, 0), Some(FetchReply::NotReady));
        let third = answer(&mut src, other, 0);
        assert!(matches!(&third, Some(FetchReply::Chunk(c)) if c.range == other), "{third:?}");
        // Its SST file and the bundle's last file: that one ends the export.
        let last = answer(&mut src, other, 1);
        assert!(matches!(&last, Some(FetchReply::Chunk(c)) if c.files == 2), "{last:?}");
        assert_eq!(src.t.exports(), 1, "the other range's last piece went, `G`'s export stays");
    }

    #[test]
    fn a_snapshot_over_another_range_of_the_core_is_stale() {
        // The replica split its range at key 20 and holds the new half too.
        let mut dst = side_cut(2, 0, Some(key(20)));
        let new = GroupId(G.0 + 1);
        let sm = RangeSm::try_open(new, key(20), DATA_END.to_vec(), dst.lsm.clone());
        let desc = GroupDesc { group: new, voters: vec![NodeId(1), NodeId(2)], learners: vec![] };
        dst.core.create_group(desc, CoreSm::Range(sm.unwrap().unwrap())).unwrap();
        let fetches = |dst: &mut Side| {
            dst.core
                .drain_actions()
                .send
                .iter()
                .filter(|(_, f)| matches!(f, PeerFrame::Forward { .. }))
                .count()
        };
        // A snapshot of the whole space, from before that split, is not asked for.
        dst.t.want(G, 5, DATA_END.to_vec(), Nanos::ZERO);
        dst.t.tick(&mut dst.core, &[NodeId(1)], Nanos::ZERO);
        assert_eq!((dst.t.take_stale(), fetches(&mut dst)), (vec![G], 0));
        assert!(dst.t.take_stale().is_empty(), "handed out once");
        // One that ends at the cut is.
        dst.t.want(G, 6, key(20), Nanos::ZERO);
        dst.t.tick(&mut dst.core, &[NodeId(1)], Nanos::from_secs(1));
        assert_eq!((dst.t.take_stale(), fetches(&mut dst)), (vec![], 1));
    }

    #[test]
    fn snapshots_the_core_no_longer_waits_for_are_forgotten() {
        let mut dst = side(2, 0);
        let other = GroupId(G.0 + 1);
        dst.t.want(G, 5, Vec::new(), Nanos::ZERO);
        dst.t.want(other, 7, Vec::new(), Nanos::ZERO);
        assert!(dst.t.waiting_for(G) && dst.t.waiting_for(other));
        // The core parked neither: both go.
        dst.t.forget_unawaited(&dst.core);
        assert!(!dst.t.waiting() && !dst.t.waiting_for(other));
    }

    #[test]
    fn without_another_replica_the_replica_waits() {
        let mut dst = side(2, 0);
        // A group this core does not have: no configuration names another replica.
        let other = GroupId(9);
        dst.t.want(other, 3, Vec::new(), Nanos::ZERO);
        dst.t.tick(&mut dst.core, &[], Nanos::ZERO);
        // Not yet time to ask again.
        dst.t.tick(&mut dst.core, &[NodeId(1)], Nanos::from_millis(1));
        assert!(dst.core.drain_actions().send.is_empty());
        assert!(dst.t.waiting());
    }

    #[test]
    fn answers_that_are_not_a_piece_or_not_awaited_restart_the_request() {
        let mut dst = side(2, 0);
        let now = Nanos::ZERO;
        let r: Result<Done<CoreOutput>, OpError> = Err(OpError::Timeout);
        assert!(
            !dst.t.on_done(&mut dst.core, &mut dst.lsm.clone().borrow_mut(), OpId(1), &r, now),
            "no sink"
        );
        dst.t.want(G, 3, Vec::new(), now);
        assert!(
            !dst.t.on_done(&mut dst.core, &mut dst.lsm.clone().borrow_mut(), OpId(1), &r, now),
            "not fetching"
        );
        dst.t.tick(&mut dst.core, &[NodeId(1)], now);
        let op = dst.core.drain_actions();
        assert!(!op.send.is_empty());
        let SinkState::Fetching { op, .. } = dst.t.sink.as_ref().unwrap().state else { panic!() };
        assert!(
            !dst.t.on_done(
                &mut dst.core,
                &mut dst.lsm.clone().borrow_mut(),
                OpId(op.0 + 1),
                &r,
                now
            ),
            "another operation"
        );
        // A piece of another snapshot is refused and the request starts over.
        let wrong =
            Chunk { range: G, index: 99, file: 0, files: 1, offset: 0, size: 1, data: vec![1] };
        let body = Bytes::from_vec(FetchReply::Chunk(wrong).encode());
        assert!(dst.t.on_done(
            &mut dst.core,
            &mut dst.lsm.clone().borrow_mut(),
            op,
            &Ok(Done::Forwarded(body)),
            now
        ));
        assert!(matches!(dst.t.sink.as_ref().unwrap().state, SinkState::Idle(_)));
        // A failed request too.
        dst.t.tick(&mut dst.core, &[NodeId(1)], now + FETCH_RETRY);
        let SinkState::Fetching { op, .. } = dst.t.sink.as_ref().unwrap().state else { panic!() };
        assert!(dst.t.on_done(&mut dst.core, &mut dst.lsm.clone().borrow_mut(), op, &r, now));
        assert!(matches!(dst.t.sink.as_ref().unwrap().state, SinkState::Idle(_)));
    }

    #[test]
    fn disk_failures_start_the_transfer_again() {
        disk_failures(false);
    }

    #[test]
    fn a_piece_the_runtime_cannot_read_starts_the_transfer_again() {
        disk_failures(true);
    }

    fn disk_failures(file_sends: bool) {
        for fault in [Fault::Write, Fault::Open, Fault::Read] {
            let mut src = side(1, 30);
            src.t.set_file_sends(file_sends);
            let mut dst = side(2, 0);
            match fault {
                Fault::Write => dst.fault = fault,
                _ => src.fault = fault,
            }
            transfer(&mut src, &mut dst, 30, 40);
            assert_eq!(
                dst.ready,
                [G],
                "after a failed {}",
                match fault {
                    Fault::Write => "write",
                    Fault::Open => "open",
                    _ => "read",
                }
            );
            assert!(dst.has(&key(30)));
            assert!(src.left_dirs().is_empty() && dst.left_dirs().is_empty());
        }
    }

    #[test]
    fn a_failed_ingestion_asks_for_the_data_again() {
        let mut src = side(1, 30);
        let mut dst = side(2, 0);
        dst.fail_ingest = true;
        transfer(&mut src, &mut dst, 30, 40);
        assert_eq!(dst.ready, [G]);
        assert_eq!(dst.t.ingested(), 1);
        // The files of the failed ingestion went with their directory.
        assert!(dst.left_dirs().is_empty(), "{:?}", dst.left_dirs());
    }

    /// The answers `side` sent, by request.
    fn answers(side: &mut Side) -> Vec<(u64, Vec<u8>)> {
        side.core
            .drain_actions()
            .send
            .into_iter()
            .filter_map(|(_, f)| match f {
                PeerFrame::ForwardResp { req, body, .. } => Some((req, body.to_vec())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_piece_read_after_its_export_went_is_not_ready() {
        let mut src = side(1, 30);
        let lsm = src.lsm.clone();
        let first = Fetch { group: G, index: 30, file: 0, offset: 0, stated: false };
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 1),
            first.clone(),
            Nanos::ZERO,
        );
        // Exporting: asked again meanwhile, it is not ready.
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 2),
            first.clone(),
            Nanos::ZERO,
        );
        src.io(Nanos::ZERO);
        // Ready now: the read is queued, and the export goes before it completes.
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 3),
            first.clone(),
            Nanos::ZERO,
        );
        src.t.tick(&mut src.core, &[], EXPORT_IDLE);
        src.io(EXPORT_IDLE);
        let not_ready = FetchReply::NotReady.encode();
        let got: Vec<(u64, bool)> =
            answers(&mut src).into_iter().map(|(r, b)| (r, b == not_ready)).collect();
        assert_eq!(got, [(1, true), (2, true), (3, true)]);
        assert_eq!(src.t.exports(), 0);
    }

    #[test]
    fn opens_of_an_export_that_went_are_ignored() {
        let mut src = side(1, 30);
        let lsm = src.lsm.clone();
        let first = Fetch { group: G, index: 30, file: 0, offset: 0, stated: false };
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 1),
            first.clone(),
            Nanos::ZERO,
        );
        // Run the LSM alone: the export ends and its files wait to be opened.
        loop {
            let op = lsm.borrow_mut().poll_io(Nanos::ZERO);
            let c = lsm.borrow_mut().take_completions();
            src.lsm_done(c, Nanos::ZERO);
            let Some(op) = op else { break };
            let d = src.disk.execute(op);
            let c = lsm.borrow_mut().on_io_done(d, Nanos::ZERO);
            src.lsm_done(c, Nanos::ZERO);
        }
        src.t.tick(&mut src.core, &[], EXPORT_IDLE);
        assert_eq!(src.t.exports(), 0);
        // A new export of the same key starts before the old opens complete.
        src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), 2), first, EXPORT_IDLE);
        src.io(EXPORT_IDLE);
        assert_eq!(src.t.exports(), 1);
        let s = src.t.sources.values().next().unwrap();
        assert!(matches!(s.state, SourceState::Ready(_)));
    }

    /// A snapshot replaces the range as its split left it (index 0, no snapshot's) while its files
    /// are written.
    #[test]
    fn a_snapshot_replaces_the_split_state_being_written() {
        let mut dst = side(2, 0);
        let lsm = dst.lsm.clone();
        dst.t.want(G, 0, Vec::new(), Nanos::ZERO);
        dst.t.write(&dst.core, &mut lsm.borrow_mut(), &[vec![1, 2, 3]]);
        dst.t.want(G, 9, Vec::new(), Nanos::ZERO);
        dst.io(Nanos::ZERO);
        let sink = dst.t.sink.as_ref().unwrap();
        assert_eq!(sink.index, 9);
        assert!(matches!(sink.state, SinkState::Idle(_)));
        // The old snapshot's file went.
        assert!(
            dst.disk
                .list(Path::new("transfer"))
                .unwrap_or_default()
                .iter()
                .all(|d| { dst.disk.list(d).unwrap_or_default().is_empty() })
        );
    }

    #[test]
    fn snapshots_of_two_ranges_go_one_after_the_other() {
        let mut dst = side(2, 0);
        let other = GroupId(G.0 + 1);
        dst.t.want(G, 5, Vec::new(), Nanos::ZERO);
        dst.t.want(G, 5, Vec::new(), Nanos::ZERO);
        dst.t.want(other, 7, Vec::new(), Nanos::ZERO);
        assert_eq!(dst.t.sink_group(), Some(G));
        assert!(dst.t.waiting_for(G) && dst.t.waiting_for(other));
        assert!(!dst.t.waiting_for(GroupId(99)));
        // Once the first one is done, the next tick starts the other.
        dst.t.sink = None;
        dst.t.tick(&mut dst.core, &[], Nanos::ZERO);
        assert_eq!(dst.t.sink_group(), Some(other));
        assert_eq!(dst.t.sink.as_ref().map(|s| s.index), Some(7));
        assert!(!dst.t.waiting_for(G));
    }

    #[test]
    fn results_of_a_replaced_sink_change_nothing() {
        let mut src = side(1, 30);
        let mut dst = side(2, 10);
        let lsm = dst.lsm.clone();
        // An ingestion and a clearing of another sink end while this one waits.
        dst.t.want(G, 30, Vec::new(), Nanos::ZERO);
        let sink = dst.t.sink.as_mut().unwrap();
        sink.state = SinkState::Ingesting { id: 1000, refs: Vec::new() };
        assert_eq!(
            dst.t.on_ingested(&dst.core, &mut lsm.borrow_mut(), 7, Ok(()), Nanos::ZERO),
            None
        );
        dst.t.sink.as_mut().unwrap().state = SinkState::Clearing { id: 1000, refs: Vec::new() };
        dst.t.on_cleared(&dst.core, &mut lsm.borrow_mut(), 7);
        assert!(matches!(dst.t.sink.as_ref().unwrap().state, SinkState::Clearing { id: 1000, .. }));
        // Nor while it waits to ask.
        dst.t.sink.as_mut().unwrap().state = SinkState::Idle(Nanos::ZERO);
        assert_eq!(
            dst.t.on_ingested(&dst.core, &mut lsm.borrow_mut(), 7, Ok(()), Nanos::ZERO),
            None
        );
        dst.t.on_cleared(&dst.core, &mut lsm.borrow_mut(), 7);
        // Two replicas ask the same source at once: two exports, each ended on its own.
        let lsm = src.lsm.clone();
        for from in [2, 3] {
            let f = Fetch { group: G, index: 30, file: 0, offset: 0, stated: false };
            src.t.on_fetch(
                &mut src.core,
                &mut lsm.borrow_mut(),
                (NodeId(from), 1),
                f.clone(),
                Nanos::ZERO,
            );
        }
        // An export that is not one of theirs changes neither.
        src.t.on_exported(99_999, Vec::new());
        src.io(Nanos::ZERO);
        assert_eq!(src.t.exports(), 2);
        assert!(src.t.sources.values().all(|s| matches!(s.state, SourceState::Ready(_))));
        // A piece other than the first, of an export that does not exist, starts nothing.
        let f = Fetch { group: G, index: 30, file: 1, offset: 0, stated: false };
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(4), 1),
            f.clone(),
            Nanos::ZERO,
        );
        assert_eq!(src.t.exports(), 2);
    }

    #[test]
    fn exports_nobody_asks_for_are_removed() {
        let mut src = side(1, 30);
        let mut dst = side(2, 0);
        dst.t.want(G, 30, Vec::new(), Nanos::ZERO);
        dst.t.tick(&mut dst.core, &[NodeId(1)], Nanos::ZERO);
        exchange(&mut src, &mut dst, Nanos::ZERO);
        assert_eq!(src.t.exports(), 1);
        // A piece that is not there is not ready.
        let f = Fetch { group: G, index: 30, file: 9, offset: 0, stated: false };
        let lsm = src.lsm.clone();
        src.t.on_fetch(
            &mut src.core,
            &mut lsm.borrow_mut(),
            (NodeId(2), 77),
            f.clone(),
            Nanos::ZERO,
        );
        src.t.tick(&mut src.core, &[], EXPORT_IDLE);
        assert_eq!(src.t.exports(), 0);
        src.io(EXPORT_IDLE);
        // Results that belong to nothing any more change nothing.
        src.t.on_exported(12345, Vec::new());
        assert_eq!(
            src.t.on_ingested(&src.core, &mut lsm.borrow_mut(), 5, Ok(()), Nanos::ZERO),
            None
        );
        src.t.on_cleared(&src.core, &mut lsm.borrow_mut(), 5);
    }

    /// An export whose source went while the LSM still wrote it leaves no file: on a busy core
    /// the LSM may take longer to write an export than [`EXPORT_IDLE`], and the replica that
    /// asked for it may by then wait for a newer snapshot.
    #[test]
    fn the_files_of_an_export_that_went_while_it_was_written_are_removed() {
        let mut src = side(1, 30);
        let lsm = src.lsm.clone();
        // The first request starts the export; the LSM has not run yet.
        let f = Fetch { group: G, index: 30, file: 0, offset: 0, stated: false };
        src.t.on_fetch(&mut src.core, &mut lsm.borrow_mut(), (NodeId(2), 1), f, Nanos::ZERO);
        assert_eq!(src.t.exports(), 1);
        // Nobody asks again: the export goes.
        src.t.tick(&mut src.core, &[], EXPORT_IDLE);
        assert_eq!(src.t.exports(), 0);
        // The LSM writes it now, for nobody.
        src.io(EXPORT_IDLE);
        assert!(!src.dirs.0.is_empty(), "the LSM wrote the export");
        assert!(src.left_dirs().is_empty(), "{:?}", src.left_dirs());
    }

    /// A newer snapshot of the range waits for the one whose files are being written and
    /// ingested: that one is announced, and the core then installs the newer one or asks again.
    #[test]
    fn a_newer_snapshot_waits_for_the_one_being_written() {
        let mut dst = side(2, 0);
        let lsm = dst.lsm.clone();
        dst.t.want(G, 5, Vec::new(), Nanos::ZERO);
        dst.t.write(&dst.core, &mut lsm.borrow_mut(), &[vec![1, 2, 3]]);
        dst.t.want(G, 9, Vec::new(), Nanos::ZERO);
        assert_eq!(dst.t.wanted_index(G), Some(5));
        let state = dst.t.sink.as_ref().map(|s| &s.state);
        assert!(matches!(state, Some(SinkState::Writing { .. })));
        // One being ingested (an empty range's, ingested at once) is announced.
        let mut dst = side(2, 0);
        let lsm = dst.lsm.clone();
        dst.t.want(G, 5, Vec::new(), Nanos::ZERO);
        dst.t.write(&dst.core, &mut lsm.borrow_mut(), &[]);
        let state = dst.t.sink.as_ref().map(|s| &s.state);
        assert!(matches!(state, Some(SinkState::Ingesting { .. })));
        dst.t.want(G, 9, Vec::new(), Nanos::ZERO);
        dst.io(Nanos::ZERO);
        assert_eq!(dst.ready, [G], "the data of the older one is in");
        assert_eq!((dst.t.sink_group(), dst.t.ingested()), (None, 1));
        assert!(dst.left_dirs().is_empty(), "{:?}", dst.left_dirs());
    }

    /// The files of a snapshot a newer one replaced while the LSM ingested them go when the
    /// ingestion ends, also when it fails and leaves them where they were written: the range as
    /// its split left it (index 0) is replaced by the snapshot that comes.
    #[test]
    fn the_files_of_a_replaced_snapshot_go_when_its_ingestion_ends() {
        for fails in [false, true] {
            let mut dst = side(2, 0);
            let lsm = dst.lsm.clone();
            dst.t.want(G, 0, Vec::new(), Nanos::ZERO);
            dst.t.write(&dst.core, &mut lsm.borrow_mut(), &[vec![1, 2, 3]]);
            // The file is written and its ingestion asked for, but the LSM has not run it.
            while let Some(op) = dst.t.poll_io() {
                let d = dst.run(op);
                dst.t.on_io_done(&mut dst.core, &mut lsm.borrow_mut(), d, Nanos::ZERO);
            }
            let state = dst.t.sink.as_ref().map(|s| &s.state);
            assert!(matches!(state, Some(SinkState::Ingesting { .. })));
            dst.t.want(G, 9, Vec::new(), Nanos::ZERO);
            dst.fail_ingest = fails;
            dst.io(Nanos::ZERO);
            assert_eq!(dst.t.sink.as_ref().map(|s| s.index), Some(9));
            assert!(dst.ready.is_empty(), "the replaced snapshot's data is not announced");
            assert!(dst.left_dirs().is_empty(), "fails={fails}: {:?}", dst.left_dirs());
        }
    }

    /// What an earlier life left in the transfer directory goes before the core runs, on the
    /// disk the node uses: directories of exports and of files received, and a file of its own.
    #[test]
    fn what_an_earlier_life_left_in_the_transfer_directory_goes_at_the_start() {
        let root =
            std::env::temp_dir().join(format!("teseladb-transfer-clear-{}", std::process::id()));
        let dir = root.join("core-00").join("transfer");
        let left =
            [("export-0000000000000007-1", "000001.sst"), ("incoming-0000000000000007-2", "a")];
        for (sub, file) in left {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            std::fs::write(dir.join(sub).join(file), [7u8; 100]).unwrap();
        }
        std::fs::write(dir.join("stray"), [1u8]).unwrap();
        let mut disk = teseladb_io::files::BlockingDisk::open(root.clone()).unwrap();
        let at = Path::new("core-00").join("transfer");
        assert_eq!(clear(&mut disk, &at), Ok(()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // A core that never transferred has no directory, and nothing to clear.
        assert_eq!(clear(&mut disk, &Path::new("core-01").join("transfer")), Ok(()));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
