//! `MultiRaftCore`: the Raft groups of one core over its `CoreStore`, for any [`StateMachine`]
//! (contract `state-machine-api.md`). It does no I/O: the core loop passes it the time, the disk
//! results and the frames from other nodes, runs the disk operations `poll_io` hands out and sends
//! what `drain_actions` returns.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use teseladb_hlc::{ClockGuard, Hlc, LOGICAL_BITS, Next};

use teseladb_raft::{
    ConfChange, ConfState, Entry, EntryKind, LeaderChange, LogStore, Message, MessageType,
    ProposeError, RaftConfig, RawNode, Ready, Role, Snapshot, Status,
};
use teseladb_raftlog::{
    CoreStore, IoDone, IoOp, LogEntry, ReadToken, ReleaseProvider, SnapshotMeta, Ticket,
    format::wal::EntryKind as WalKind,
};
use teseladb_types::{
    Bytes, DecodeError, Decoder, Durability, Encoder, GroupId, Nanos, NodeId, Rng,
};

use crate::chunks::{Reassembly, Received, split};
use crate::config::{CoreConfig, GroupDesc, ReadMode, snapshot_timeout};
use crate::envelope;
use crate::error::OpError;
use crate::frame::{
    GroupHeartbeat, PeerFrame, coalesce, expand_heartbeat_resps, expand_heartbeats,
};
use crate::lease_clock::{own_minimum, read_cache_minimum};
use crate::log_store::{
    GroupStore, decode_conf, encode_conf, hs_from_store, hs_to_store, refused_why, to_store,
};
use crate::state_machine::{ApplyCtx, StateMachine};
use crate::terms::TermRuns;

mod handover;

pub use handover::{Durable, ExportBase, GroupImport};

/// Identifier of an operation in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpId(pub u64);

/// How an operation ended well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done<O> {
    /// The proposed entry was committed and applied here, with the state machine's output.
    Applied(O),
    /// The read may be served from the local state machine, which applied `index`.
    Read {
        /// Commit index at the moment of the read.
        index: u64,
    },
    /// The configuration change was committed: the resulting configuration.
    ConfChanged(ConfState),
    /// The answer to a forwarded request.
    Forwarded(Bytes),
}

/// Why [`MultiRaftCore::propose_at`] proposed nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposeAt<E> {
    /// The core refused the proposal.
    Op(OpError),
    /// The payload could not be built.
    Build(E),
}

impl<E> From<OpError> for ProposeAt<E> {
    fn from(e: OpError) -> ProposeAt<E> {
        ProposeAt::Op(e)
    }
}

/// A request another node forwarded to this one; the layer above answers it with
/// [`MultiRaftCore::answer_forward`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forwarded {
    /// Node that forwarded it.
    pub from: NodeId,
    /// Its number on that node.
    pub req: u64,
    /// Milliseconds it waits for the answer.
    pub deadline_ms: u32,
    /// Request.
    pub body: Bytes,
}

/// What the core loop has to do.
#[derive(Debug)]
pub struct Actions<O> {
    /// Frames for other nodes.
    pub send: Vec<(NodeId, PeerFrame)>,
    /// Operations that ended.
    pub done: Vec<(OpId, Result<Done<O>, OpError>)>,
    /// Requests forwarded by other nodes.
    pub forwarded: Vec<Forwarded>,
    /// Snapshots `(group, index)` waiting for their data (`StateMachine::has_data_for`).
    pub snapshot_data: Vec<(GroupId, u64)>,
}

/// What a core records with [`CoreConfig::observe`] for the simulator's Raft checker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    /// An entry applied (or skipped) here, with the CRC32C of its data.
    Applied {
        /// Group.
        group: GroupId,
        /// Index.
        index: u64,
        /// Term.
        term: u64,
        /// CRC32C of the entry's data.
        crc: u32,
    },
    /// This replica won an election.
    Elected {
        /// Group.
        group: GroupId,
        /// Term.
        term: u64,
    },
    /// This replica's commit index.
    Committed {
        /// Group.
        group: GroupId,
        /// Commit index.
        commit: u64,
    },
    /// The leader takes `index` (its commit index) for read `ctx`.
    ReadRegistered {
        /// Group.
        group: GroupId,
        /// Read context, unique in this core's life.
        ctx: u64,
        /// Index the read reflects.
        index: u64,
        /// The leader's term.
        term: u64,
        /// Term of the entry at `index` (`None` if the leader's log no longer has it: it applied and
        /// compacted beyond its commit index, which the simulator's checker reports).
        index_term: Option<u64>,
        /// Served right away through the lease.
        lease: bool,
    },
    /// Read `ctx` was confirmed.
    ReadServed {
        /// Group.
        group: GroupId,
        /// Read context.
        ctx: u64,
    },
}

/// First number of a request counter: far from zero and different on every start, so that an
/// answer to a request of an earlier life of the core is never taken for one of this life.
pub fn first_request_id(rng: &mut Rng) -> u64 {
    (1 << 32) + rng.next_u64() % (1 << 62)
}

struct Group<S> {
    raw: RawNode,
    sm: S,
    /// Its snapshot is being read at start-up: nothing is applied until it is restored.
    loading: bool,
    /// The log refused a write, or an entry or a snapshot could not be applied.
    stopped: bool,
    /// A received snapshot is being made durable: no new `Ready` until then.
    installing: bool,
    /// The last confirm round a sole voter answered itself, with its term (013 FR-012, H-039).
    alone_heard: Option<(u64, Nanos)>,
    /// A snapshot from the leader waiting for its data, with the rest of its `Ready`.
    parked: Option<(Snapshot, Deferred)>,
    /// The hard state of a parked `Ready` that a newer snapshot replaced: it goes with the next
    /// `Ready` that has none of its own.
    replaced_hs: Option<teseladb_raftlog::HardState>,
    /// The commit index on disk when a leader's snapshot came that is not durable yet (parked for
    /// its data, being saved, or replaced by a newer one). Raft took the snapshot's index as
    /// committed in memory; until a snapshot is durable, a hard state written with any other
    /// `Ready` carries at most this commit, or a restart would take the old entries the snapshot
    /// replaces for committed and apply them (seed 4058 of `txn-bank`).
    commit_cap: Option<u64>,
    /// The latest hard state that only moved the commit index, which is not in the log yet: the
    /// next batch with entries writes it (H-008 of the native tests). Kept here and not in the
    /// store, which refuses any call while its disk is full.
    unwritten_hs: Option<teseladb_raftlog::HardState>,
    /// When a replica that needs a snapshot last refused the leader's entries.
    refused_at: Nanos,
    /// After a restart, its own snapshot `(index, data)` waiting for the state machine's data.
    /// Meanwhile the replica votes, appends and commits but applies nothing (007 T016).
    own: Option<(u64, Bytes)>,
    /// No replica will serve the data of `own`: it asks the leader for its snapshot.
    own_stale: bool,
    /// Opened over a log it had before (a restart, or a group closed and opened again) with a
    /// state machine that needs a snapshot: the entries of that log start from data this replica
    /// no longer has (a range born from a split whose cut it lost), so it applies none of them
    /// until a snapshot is installed, and meanwhile votes, appends and commits (005 FR-015). Never
    /// set for a sole voter, whose log is the range's whole history.
    log_without_data: bool,
    /// Highest HLC mark of the group's entries.
    last_mark: Hlc,
    /// The last entry this core applied that carries a mark, and its mark: what
    /// [`MultiRaftCore::capture_export`] needs of a log that shed its applied entries.
    marked: Option<(u64, Hlc)>,
    /// The term this replica leads and the cluster time it won it at, for a state machine with a
    /// read cache ([`StateMachine::read_cache_margin_ms`]).
    lease_mark: Option<(u64, Hlc)>,
    /// The index an export taken while the group runs starts from (007 FR-011): the log keeps
    /// the entries above it until the export leaves or is given up.
    export_hold: Option<u64>,
    /// Own proposals: index → (term, operation).
    proposals: BTreeMap<u64, (u64, OpId)>,
    /// ReadIndex reads: context → operation.
    reads: BTreeMap<u64, OpId>,
    /// Persistence tickets in flight, in order, with the messages that leave once each one is
    /// durable.
    persisting: VecDeque<(Ticket, Vec<Message>)>,
    /// Index of the latest snapshot taken or installed.
    snap_index: u64,
    /// The index whose state that snapshot holds (`StateMachine::snapshot_state_index`): its own,
    /// or more for one taken while the log replayed entries the state machine held already. It is
    /// what the state machine's floor is compared with.
    snap_state: u64,
    /// Terms of the log up to the latest snapshot taken, installed or restored (written in it).
    terms: TermRuns,
    /// A snapshot taken at an entry the state machine still holds in memory (`HOLDS_LOG`): it is
    /// saved once the release floor reaches it.
    pending_snap: Option<(SnapshotMeta, Bytes)>,
    /// When it last took a snapshot or looked for one by age (001 FR-005).
    snap_at: Nanos,
    /// The index whose state `pending_snap` holds.
    pending_state: u64,
    /// Reads served `(with the lease, with ReadIndex)` (005 FR-022).
    read_counts: (u64, u64),
    /// As leader: the term, the mark it closed and its last index then, sent in the heartbeats of
    /// that term (007 FR-012).
    closed_out: Option<(u64, Hlc, u64)>,
    /// The highest closed mark heard from a leader, with its index.
    closed_in: Option<(Hlc, u64)>,
}

impl<S: StateMachine> Group<S> {
    /// Raft learns whether the state machine waits for the data of its own snapshot after a
    /// restart (007 T016). A replica opened without its range's data (`needs_snapshot`) takes no
    /// entries at all, and the founder of a range, which also starts without them, has to apply
    /// its first entry to stop needing them.
    /// The index whose state the snapshot at `index` holds: the latest snapshot's state, or the
    /// index itself for an older one.
    fn state_of(&self, index: u64) -> u64 {
        if index == self.snap_index { self.snap_state } else { index }
    }

    fn sync_awaiting(&mut self) {
        let on = self.own.is_some() || (self.log_without_data && self.sm.needs_snapshot());
        self.raw.set_awaiting_snapshot(on);
    }
}

#[derive(Clone, Copy, Debug)]
enum OpKind {
    Propose {
        group: GroupId,
    },
    Conf {
        group: GroupId,
    },
    /// `retry`: ReadIndex refused (no leader or no entry of its term committed yet), tried again
    /// on the next tick. `waiting`: confirmed at that index, waits for it to be applied.
    Read {
        group: GroupId,
        retry: bool,
        waiting: Option<u64>,
    },
    Forward {
        req: u64,
        /// Node it was sent to.
        to: NodeId,
    },
}

impl OpKind {
    fn group(&self) -> Option<GroupId> {
        match *self {
            OpKind::Propose { group } | OpKind::Conf { group } | OpKind::Read { group, .. } => {
                Some(group)
            }
            OpKind::Forward { .. } => None,
        }
    }
}

struct Op {
    kind: OpKind,
    deadline: Nanos,
}

/// The rest of a `Ready` that brought a snapshot, persisted once the snapshot is durable.
struct Deferred {
    number: u64,
    entries: Vec<LogEntry>,
    hs: Option<teseladb_raftlog::HardState>,
    after: Vec<Message>,
    /// Node that sent the snapshot and its size, for the acknowledgement.
    from: (NodeId, u64),
    index: u64,
}

enum Wait {
    Persist {
        group: GroupId,
        number: u64,
        last: u64,
        last_term: u64,
        /// When the entries went to the store, for the time they take to be durable (012
        /// FR-015).
        since: Nanos,
    },
    Install {
        group: GroupId,
        deferred: Box<Deferred>,
    },
    /// Group creation and deletion: nothing waits for them.
    Nothing,
    /// A snapshot the core took: nothing waits for it, but the group does not close meanwhile
    /// (reopened, it would not know the snapshot that compacts its log).
    Saved {
        group: GroupId,
    },
    /// The snapshot of a group being imported (007 FR-011): once durable, its hard state and
    /// the entries past it go to the log.
    Import {
        group: GroupId,
        hard: teseladb_raftlog::HardState,
        entries: Vec<LogEntry>,
    },
    /// A hand-over step the layer above waits for (007 FR-011).
    Note(Durable),
}

impl Wait {
    fn group(&self) -> Option<GroupId> {
        match self {
            Wait::Persist { group, .. }
            | Wait::Install { group, .. }
            | Wait::Import { group, .. }
            | Wait::Saved { group } => Some(*group),
            Wait::Nothing | Wait::Note(_) => None,
        }
    }
}

enum Load {
    Restore { group: GroupId },
    Send { group: GroupId, to: NodeId },
}

impl Load {
    fn group(&self) -> GroupId {
        match self {
            Load::Restore { group } | Load::Send { group, .. } => *group,
        }
    }
}

/// How often a core tells the peers of its groups that it is alive ([`MultiRaftCore::on_tick`]).
pub const PING_EVERY: Nanos = Nanos::from_millis(100);
/// Silence after which a peer is suspect: several pings lost, below the election timeouts that
/// follow it (150 to 300 ms by default), so a quiet group elects within about a second.
pub const SILENT_AFTER: Nanos = Nanos::from_millis(500);
/// The most peers held silent that [`MultiRaftCore::take_silenced`] keeps between two calls.
const MAX_SILENCED: usize = 1024;

/// Snapshot file: the group's highest cluster time, the terms of the log up to the snapshot and
/// the state machine's snapshot.
fn wrap_snapshot(last_ms: u64, terms: &TermRuns, sm: &[u8]) -> Bytes {
    let mut e = Encoder::new();
    e.u64(last_ms);
    terms.encode(&mut e);
    e.raw(sm);
    Bytes::from_vec(e.finish())
}

/// The bit of a stored snapshot's first word that says the replica keeps it as its own without
/// its data (`reject_awaited`, D-067). It is durable with the snapshot, so after a restart the
/// replica waits for the data whatever its state machine says of it, and it goes when a
/// leader's snapshot replaces this one. Wall-clock milliseconds never reach it.
const WITHOUT_DATA: u64 = 1 << 63;

/// Whether stored snapshot `b` is kept without its data.
fn kept_without_data(b: &[u8]) -> bool {
    Decoder::new(b).u64().is_ok_and(|w| w & WITHOUT_DATA != 0)
}

/// Snapshot `b` with its mark of [`WITHOUT_DATA`] set to `on`.
fn marked(b: &[u8], on: bool) -> Bytes {
    let Ok(word) = Decoder::new(b).u64() else { return Bytes::from_vec(b.to_vec()) };
    let word = if on { word | WITHOUT_DATA } else { word & !WITHOUT_DATA };
    let mut e = Encoder::new();
    e.u64(word);
    e.raw(&b[8..]);
    Bytes::from_vec(e.finish())
}

fn unwrap_snapshot(b: &[u8]) -> Result<(u64, TermRuns, &[u8]), DecodeError> {
    let mut d = Decoder::new(b);
    let ms = d.u64()? & !WITHOUT_DATA;
    let terms = TermRuns::decode(&mut d)?;
    Ok((ms, terms, d.raw(d.remaining())?))
}

/// The group, if it can take operations.
fn usable<S>(
    groups: &mut BTreeMap<GroupId, Group<S>>,
    g: GroupId,
) -> Result<&mut Group<S>, OpError> {
    let grp = groups.get_mut(&g).ok_or(OpError::GroupNotFound)?;
    if grp.stopped || grp.loading {
        return Err(OpError::Unavailable);
    }
    Ok(grp)
}

/// How often a replica that needs a snapshot refuses the leader's entries, which makes the
/// leader send its snapshot (or its entries again, while its log is not compacted).
const NEEDS_SNAPSHOT_EVERY: Nanos = Nanos::from_millis(100);
/// Stray frames kept for the layer above at most: one that never takes them keeps no more.
const MAX_STRAYS: usize = 256;

/// What this node served of a group's reads (005 FR-005).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Led {
    /// The term of the last entry of the group's log while every read of its keys was this
    /// node's.
    term: u64,
    /// For a group that has led nothing yet, the group a split cut it from and the index of the
    /// cut in that group's log.
    parent: Option<(GroupId, u64)>,
}

/// Multi-Raft facade of one core.
pub struct MultiRaftCore<S: StateMachine> {
    cfg: CoreConfig,
    store: CoreStore,
    rng: Rng,
    groups: BTreeMap<GroupId, Group<S>>,
    /// What this node served of each group's reads, in this process (005 FR-005). It outlives a
    /// group that is closed and opened again, and comes with one handed over from another core.
    led: BTreeMap<GroupId, Led>,
    ops: BTreeMap<OpId, Op>,
    next_op: u64,
    next_ctx: u64,
    next_forward: u64,
    waits: BTreeMap<Ticket, Wait>,
    loads: BTreeMap<ReadToken, Load>,
    /// Raft messages for other nodes.
    outbox: Vec<(GroupId, Message)>,
    /// Groups whose leader registered ReadIndex reads that wait for a heartbeat round: one round
    /// per group and step confirms them all (005 FR-009).
    read_rounds: BTreeSet<GroupId>,
    /// The caller sends those rounds itself at the end of its turn ([`MultiRaftCore::flush_read_rounds`])
    /// instead of at each [`MultiRaftCore::drain_actions`].
    hold_read_rounds: bool,
    /// Other frames for other nodes.
    frames: Vec<(NodeId, PeerFrame)>,
    done: Vec<(OpId, Result<Done<S::Output>, OpError>)>,
    forwarded: Vec<Forwarded>,
    snapshot_data: Vec<(GroupId, u64)>,
    observations: Vec<Observation>,
    /// Entries of this replica's log a later leader's log overwrote (005 FR-010).
    rolled_back: Vec<(GroupId, LogEntry)>,
    /// Entries ever handed to `rolled_back`, ever taken by the layer above, and ever confirmed
    /// in durable rollback files: no disk operation runs while one is not confirmed, so the log
    /// never drops an entry before its rollback file is on disk.
    rolled_counts: (u64, u64, u64),
    reassembly: Reassembly,
    /// Snapshots received whole and `SnapshotReq`s, which arrive in either order.
    received: BTreeMap<GroupId, (NodeId, Received)>,
    snapshot_reqs: BTreeMap<GroupId, Message>,
    /// Snapshot being stepped into Raft: who sent it and its size.
    installing_from: BTreeMap<GroupId, (NodeId, u64)>,
    /// Transfers this core is sending, per group and destination, with their start and size (0
    /// until the snapshot is loaded).
    sending: BTreeMap<GroupId, BTreeMap<NodeId, (Nanos, u64)>>,
    /// The groups that stopped since the embedder last asked, with why ([`Self::take_stops`]).
    stops: Vec<(GroupId, String)>,
    /// Groups whose snapshot was asked for now ([`MultiRaftCore::snapshot_now`]): while it waits
    /// for the release floor, a flush is owed ([`MultiRaftCore::snapshot_awaits_flush`]).
    floor_waits: BTreeSet<GroupId>,
    /// Counts the snapshots that began to wait in `floor_waits` (a group added, or the snapshot of
    /// one replaced by a newer one): each owes its own flush ([`MultiRaftCore::snapshot_flush_mark`]).
    floor_wait_mark: u64,
    /// Nodes whose connection dropped and that sent nothing since: a request forwarded to one
    /// ends at once with `Unreachable` instead of waiting for its deadline.
    unreachable: BTreeSet<NodeId>,
    /// When each peer of this core's groups was last heard from (any frame).
    heard: BTreeMap<NodeId, Nanos>,
    /// The peers this core began to hold silent ([`SILENT_AFTER`] without a frame), with how long
    /// it had not heard them: the node's log says it ([`MultiRaftCore::take_silenced`]).
    silenced: Vec<(NodeId, Nanos)>,
    /// When this core last ticked: a gap past [`PING_EVERY`] is time it did not run, which does
    /// not count toward its peers' silence ([`MultiRaftCore::discount_held_up`]).
    last_tick: Option<Nanos>,
    /// The peers of this core's groups at its last tick: one that was not starts its silence
    /// count anew ([`MultiRaftCore::ping_and_suspect`]).
    peers_last: BTreeSet<NodeId>,
    /// When this core next tells its peers it is alive.
    next_ping: Nanos,
    /// Snapshots not sent because they were below their state machine's floor, by group and
    /// destination: they go once a newer one is saved.
    refused: BTreeSet<(GroupId, NodeId)>,
    now: Nanos,
    wall_ms: u64,
    /// The local clock rule (005 FR-006).
    clock_rule: ClockGuard,
    /// Attempts to hand over a leadership while the clock is out of margin.
    aside_turn: usize,
    /// Hand-over steps durable and not yet taken (007 FR-011).
    durable: Vec<Durable>,
    /// Frames of groups this core does not run, by the node that sent them: another core of the
    /// node may hold the group (007 FR-011, a range on its way between cores).
    strays: Vec<(NodeId, PeerFrame)>,
    /// The frame being stepped came from another core of the node: what it carries for groups
    /// this core does not run is dropped, never sent on again.
    from_core: bool,
    /// Permanent learners of the cluster (sorted), given to every group (025 FR-080).
    permanent: Vec<NodeId>,
    /// The nodes that sent a group this core leads a message while its configuration does not
    /// have them, since [`MultiRaftCore::take_outsiders`].
    outsiders: BTreeSet<(GroupId, NodeId)>,
    /// The changes of the leader each group's replica knows, with the core's wall clock when it
    /// saw them, until the host takes them ([`MultiRaftCore::take_leader_changes`]).
    leader_changes: VecDeque<(GroupId, LeaderChange, u64)>,
    /// The term and the leader a replica knew when it was closed or handed over: opened again
    /// (here or on the core it was handed to), it starts knowing that leader.
    known_leaders: BTreeMap<GroupId, (u64, NodeId)>,
    /// The halves of cuts this node's replica of the parent led, in the term that proposed the
    /// cut, that stand for election until they have a leader, with the ticks they may still
    /// stand for ([`BORN_STAND_TICKS`]).
    born_standing: BTreeMap<GroupId, u32>,
}

/// The ticks the half of a cut stands for election again and again on the node that cut it, as
/// long as the election timeout's lower bound (`RaftConfig::election_ticks_min`): the other
/// replicas create the half when they apply the cut, a moment after this one, and drop the votes
/// asked before (007 SC-002). Past it, the election timeout goes on as for any group.
pub const BORN_STAND_TICKS: u32 = 15;

/// The ticks between two stands of such a half: a vote's answer has one tick to come.
pub const BORN_STAND_EVERY: u32 = 2;

/// Leader changes a core keeps while its host does not take them: the oldest go first.
const CORE_LEADER_CHANGES_KEPT: usize = 4096;

impl<S: StateMachine> MultiRaftCore<S> {
    /// The changes of the leader each group's replica knows since the last call, with the core's
    /// wall clock (ms) when it saw them: what the node's log says of each range's leader change.
    pub fn take_leader_changes(&mut self) -> Vec<(GroupId, LeaderChange, u64)> {
        self.leader_changes.drain(..).collect()
    }

    /// The peers this core began to hold silent since the last call, each with how long it had
    /// not heard from it: a node held silent has its ranges' followers here stand as after a
    /// dropped link, and the node's log says so.
    pub fn take_silenced(&mut self) -> Vec<(NodeId, Nanos)> {
        core::mem::take(&mut self.silenced)
    }

    /// The node this core belongs to.
    #[must_use]
    pub fn node_id(&self) -> NodeId {
        self.cfg.node_id
    }

    fn keep_leader_changes(&mut self, g: GroupId) {
        let Some(grp) = self.groups.get_mut(&g) else { return };
        for c in grp.raw.take_leader_changes() {
            if self.leader_changes.len() == CORE_LEADER_CHANGES_KEPT {
                self.leader_changes.pop_front();
            }
            self.leader_changes.push_back((g, c, self.wall_ms));
        }
    }

    /// The groups this core leads that heard from a node their configuration does not have, with
    /// that node, since the last call: a replica removed from the group that never learnt it.
    pub fn take_outsiders(&mut self) -> BTreeSet<(GroupId, NodeId)> {
        std::mem::take(&mut self.outsiders)
    }

    /// Core over a freshly recovered store. Its groups stay closed until the layer above gives
    /// each one its state machine ([`MultiRaftCore::recovered_groups`],
    /// [`MultiRaftCore::create_group`]).
    pub fn new(cfg: CoreConfig, store: CoreStore, seed: u64) -> MultiRaftCore<S> {
        let mut ids = Rng::new(seed.rotate_left(32) ^ cfg.instance);
        let (next_ctx, next_forward) = (first_request_id(&mut ids), first_request_id(&mut ids));
        MultiRaftCore {
            cfg,
            store,
            rng: Rng::new(seed),
            groups: BTreeMap::new(),
            ops: BTreeMap::new(),
            next_op: 1,
            next_ctx,
            next_forward,
            waits: BTreeMap::new(),
            loads: BTreeMap::new(),
            outbox: Vec::new(),
            led: BTreeMap::new(),
            read_rounds: BTreeSet::new(),
            hold_read_rounds: false,
            frames: Vec::new(),
            done: Vec::new(),
            forwarded: Vec::new(),
            snapshot_data: Vec::new(),
            observations: Vec::new(),
            leader_changes: VecDeque::new(),
            known_leaders: BTreeMap::new(),
            born_standing: BTreeMap::new(),
            rolled_back: Vec::new(),
            rolled_counts: (0, 0, 0),
            reassembly: Reassembly::default(),
            received: BTreeMap::new(),
            snapshot_reqs: BTreeMap::new(),
            installing_from: BTreeMap::new(),
            sending: BTreeMap::new(),
            stops: Vec::new(),
            floor_waits: BTreeSet::new(),
            floor_wait_mark: 0,
            unreachable: BTreeSet::new(),
            heard: BTreeMap::new(),
            silenced: Vec::new(),
            last_tick: None,
            peers_last: BTreeSet::new(),
            next_ping: Nanos::ZERO,
            refused: BTreeSet::new(),
            now: Nanos::ZERO,
            wall_ms: 0,
            clock_rule: ClockGuard::default(),
            aside_turn: 0,
            durable: Vec::new(),
            strays: Vec::new(),
            from_core: false,
            permanent: Vec::new(),
            outsiders: BTreeSet::new(),
        }
    }

    /// The nodes started with `--non-voting`, as the catalog names them (025 FR-080): in every
    /// group of this core, those opened later too, their replicas are permanent learners (see
    /// [`RawNode::set_permanent_learners`]). A proposal to promote one ends with
    /// [`OpError::InvalidConfChange`].
    pub fn permanent_learners(&self) -> &[NodeId] {
        &self.permanent
    }

    /// Sets the permanent learners of every group of this core (see
    /// [`MultiRaftCore::permanent_learners`]).
    pub fn set_permanent_learners(&mut self, nodes: &[NodeId]) {
        let mut v = nodes.to_vec();
        v.sort_unstable();
        v.dedup();
        for grp in self.groups.values_mut() {
            grp.raw.set_permanent_learners(&v);
        }
        self.permanent = v;
    }

    /// Groups of the log that have no state machine yet.
    pub fn recovered_groups(&self) -> Vec<GroupId> {
        self.store.group_ids().into_iter().filter(|g| !self.groups.contains_key(g)).collect()
    }

    /// Creates a group with its state machine, or gives a recovered group its state machine (then
    /// `desc` is not used: the configuration is the one in the log).
    /// A new group whose configuration is not valid is refused with `InvalidConfChange`.
    pub fn create_group(&mut self, desc: GroupDesc, sm: S) -> Result<(), OpError> {
        let g = desc.group;
        if self.groups.contains_key(&g) {
            return Err(OpError::GroupExists);
        }
        let recovered = self.store.group(g).is_some();
        if !recovered {
            let mut conf = ConfState::voters(&desc.voters);
            conf.learners = desc.learners.clone();
            conf.learners.sort_unstable();
            // What reaches the log has to read back (a node is not voter and learner at once).
            let encoded = encode_conf(&conf);
            decode_conf(&encoded).map_err(|_| OpError::InvalidConfChange)?;
            let t = self
                .store
                .create_group(g, encoded, Durability::Strict)
                .map_err(|_| OpError::Unavailable)?;
            self.waits.insert(t, Wait::Nothing);
        }
        self.open_group(g, sm, recovered);
        Ok(())
    }

    /// [`MultiRaftCore::create_group`] for a new group whose keys a split cut from group `parent`
    /// with the entry at `cut` of its log (005 FR-005). While this node leads the term that
    /// proposed the cut, the reads of those keys were its own: the group's first leader here
    /// takes its term without the margin over its wall clock.
    pub fn create_group_cut_from(
        &mut self,
        desc: GroupDesc,
        sm: S,
        (parent, cut): (GroupId, u64),
    ) -> Result<(), OpError> {
        let g = desc.group;
        let new = !self.groups.contains_key(&g) && self.store.group(g).is_none();
        if new {
            self.led.insert(g, Led { term: 0, parent: Some((parent, cut)) });
        }
        let created = self.create_group(desc, sm);
        if new && created.is_err() {
            self.led.remove(&g);
            self.known_leaders.remove(&g);
        }
        // The node whose replica of the parent proposed the cut, and still leads in that term,
        // stands at once (007 SC-002): left to the election timeout, the half had no leader for
        // 150 to 300 ms, and every operation on its keys waited for one.
        // Each replica of the half votes at once: none of them ever acknowledged a leader of it.
        if new && let Some(grp) = self.groups.get_mut(&g) {
            grp.raw.created_new();
        }
        // Without the lease of the parent too: the stand only decides who leads first, and the
        // read cache of FR-005 still asks `leads_cut` when the half wins.
        let parent_leads = self.groups.get(&parent).is_some_and(|pg| pg.raw.role() == Role::Leader);
        if new && created.is_ok() && parent_leads {
            self.born_standing.insert(g, BORN_STAND_TICKS);
            self.stand_born(g);
        }
        created
    }

    /// The half of a cut `g`, just created here from files another core of the node exported
    /// (007 FR-040), stands at once and again as one created on the parent's core does
    /// ([`BORN_STAND_TICKS`]): the host calls it on the node whose replica of the parent leads.
    /// A group that has a term already, or a leader, is left alone.
    pub fn stand_born_here(&mut self, g: GroupId) {
        let fresh = self.groups.get(&g).is_some_and(|grp| {
            grp.raw.status(&GroupStore::new(&self.store, g)).hard_state.term == 0
                && grp.raw.leader().0 == 0
        });
        if fresh {
            self.born_standing.insert(g, BORN_STAND_TICKS);
            self.stand_born(g);
        }
    }

    /// Whether this core's replica of `parent` leads, with its lease, the term of entry `cut`.
    fn leads_cut(&self, parent: GroupId, cut: u64) -> bool {
        let (Some(pg), Some(plog)) = (self.groups.get(&parent), self.store.group(parent)) else {
            return false;
        };
        let st = pg.raw.status(&GroupStore::new(&self.store, parent));
        st.role == Role::Leader
            && pg.raw.can_lease_read(self.now)
            && plog.term(cut) == Some(st.hard_state.term)
    }

    /// The half of a cut `g` stands for election (see [`BORN_STAND_TICKS`]).
    fn stand_born(&mut self, g: GroupId) {
        let Some(grp) = self.groups.get_mut(&g) else { return };
        grp.raw.campaign_now(&GroupStore::new(&self.store, g), &mut self.rng);
        self.drive(g);
    }

    /// At each tick, the halves of cuts that still have no leader stand again, every
    /// [`BORN_STAND_EVERY`] ticks, for at most [`BORN_STAND_TICKS`].
    fn stand_born_again(&mut self) {
        if self.born_standing.is_empty() {
            return;
        }
        let mut again = Vec::new();
        let (groups, store) = (&self.groups, &self.store);
        self.born_standing.retain(|g, left| {
            let Some(grp) = groups.get(g) else { return false };
            let st = grp.raw.status(&GroupStore::new(store, *g));
            if st.role == Role::Leader || grp.raw.leader().0 != 0 || *left == 0 {
                return false;
            }
            *left -= 1;
            if (BORN_STAND_TICKS - *left).is_multiple_of(BORN_STAND_EVERY) {
                again.push(*g);
            }
            true
        });
        for g in again {
            self.stand_born(g);
        }
    }

    fn raft_cfg(&self) -> RaftConfig {
        RaftConfig { id: self.cfg.node_id, ..self.cfg.raft.clone() }
    }

    /// Opens group `g` of the store with `sm`; `recovered` when its log was there before (a
    /// restart, or a group closed and opened again), not created for it now.
    fn open_group(&mut self, g: GroupId, sm: S, recovered: bool) {
        let log = self.store.group(g).expect("a group of the store");
        // The store checks the CRC of what it reads: an unreadable configuration is our own bug.
        let conf = decode_conf(&log.conf).expect("group configuration");
        let single = conf.voters == [self.cfg.node_id] && conf.learners.is_empty();
        let hs = hs_from_store(&log.hard);
        let snap_index = log.snapshot_index;
        let view = GroupStore::new(&self.store, g);
        let mut raw = RawNode::new(self.raft_cfg(), g, conf, hs, &view, &mut self.rng);
        raw.set_permanent_learners(&self.permanent);
        // A single replica leads without waiting for the election timeout.
        if single {
            raw.campaign_now(&view, &mut self.rng);
        } else if let Some((term, leader)) = self.known_leaders.remove(&g) {
            raw.know_leader(term, leader);
        }
        // A log of its own under a state machine with nothing of the range: the founder of a group
        // applies its first entries from a log created now, never from one it had before. A sole
        // voter is not held back: no other replica can send it a snapshot, nor have given one past
        // a cut to its parent, so its log is the range's whole history and it applies it.
        let log_without_data = recovered && !single && sm.needs_snapshot();
        raw.set_awaiting_snapshot(log_without_data);
        let loading = snap_index > 0;
        if loading {
            let (_, token) = self.store.load_snapshot(g).expect("a group with a snapshot index");
            self.loads.insert(token, Load::Restore { group: g });
        }
        let grp = Group {
            raw,
            sm,
            loading,
            stopped: false,
            installing: false,
            alone_heard: None,
            parked: None,
            replaced_hs: None,
            commit_cap: None,
            unwritten_hs: None,
            refused_at: Nanos::ZERO,
            own: None,
            own_stale: false,
            log_without_data,
            last_mark: Hlc { physical: 0, logical: 0 },
            marked: None,
            lease_mark: None,
            export_hold: None,
            proposals: BTreeMap::new(),
            reads: BTreeMap::new(),
            persisting: VecDeque::new(),
            snap_index,
            snap_state: snap_index,
            pending_snap: None,
            snap_at: self.now,
            pending_state: 0,
            terms: TermRuns::default(),
            read_counts: (0, 0),
            closed_out: None,
            closed_in: None,
        };
        self.groups.insert(g, grp);
        self.drive(g);
    }

    /// Removes a group from this core and its log; its operations end with `GroupNotFound`.
    pub fn remove_group(&mut self, g: GroupId) -> Result<(), OpError> {
        if self.groups.remove(&g).is_none() {
            return Err(OpError::GroupNotFound);
        }
        // Refused only if the core stopped: the group is gone from this core anyway.
        if let Some(t) = self.forget_group(g) {
            self.waits.insert(t, Wait::Nothing);
        }
        Ok(())
    }

    /// Deletes group `g` from the store and forgets what this core keeps of it; the ticket of the
    /// deletion, or `None` if the store refused it (the core stopped).
    fn forget_group(&mut self, g: GroupId) -> Option<Ticket> {
        let ticket = self.store.delete_group(g).ok();
        self.led.remove(&g);
        self.known_leaders.remove(&g);
        self.received.remove(&g);
        self.snapshot_reqs.remove(&g);
        self.installing_from.remove(&g);
        self.sending.remove(&g);
        self.refused.retain(|(x, _)| *x != g);
        // What was waiting for its disk operations is no longer awaited.
        self.waits.retain(|_, w| w.group() != Some(g));
        self.loads.retain(|_, l| l.group() != g);
        self.fail_group(g, OpError::GroupNotFound);
        ticket
    }

    /// Closes a group on this core and keeps its log, so that `create_group` opens it again as a
    /// recovered group: from its snapshot and its log, as after a restart (005 FR-014, a replica
    /// whose data is rebuilt). Its operations end with `GroupNotFound` and its frames are dropped
    /// until then. Refused with `Busy` while something of the group is in flight with the disk
    /// (a write, a snapshot read or received, its own snapshot waiting for data), which the
    /// reopened group would not know of. A snapshot from the leader parked for its data is not on
    /// disk: it goes with the group, as in a crash (007: no replica will serve its data and no
    /// leader sends a newer one, so the replica, which votes for no one while it waits, opens
    /// again from its log).
    pub fn close_group(&mut self, g: GroupId) -> Result<(), OpError> {
        let grp = self.groups.get(&g).ok_or(OpError::GroupNotFound)?;
        if self.close_refused(g, grp) {
            return Err(OpError::Busy);
        }
        // Opened again on this core, the replica starts knowing the leader it knew.
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        if st.leader.0 != 0 {
            self.known_leaders.insert(g, (st.hard_state.term, st.leader));
        }
        self.groups.remove(&g);
        self.snapshot_reqs.remove(&g);
        self.sending.remove(&g);
        self.fail_group(g, OpError::GroupNotFound);
        Ok(())
    }

    /// Whether `close_group` refuses group `g` (`grp`) now: something of it is in flight with
    /// the disk.
    fn close_refused(&self, g: GroupId, grp: &Group<S>) -> bool {
        grp.loading
            || (grp.installing && grp.parked.is_none())
            || grp.own.is_some()
            || grp.pending_snap.is_some()
            || self.waits.values().any(|w| w.group() == Some(g))
            || self.loads.values().any(|l| l.group() == g)
            || self.received.contains_key(&g)
            || self.installing_from.contains_key(&g)
    }

    // ----- operations -----

    fn new_op(&mut self, kind: OpKind) -> OpId {
        let id = OpId(self.next_op);
        self.next_op += 1;
        self.ops.insert(id, Op { kind, deadline: self.now + self.cfg.op_timeout });
        id
    }

    fn finish(&mut self, id: OpId, r: Result<Done<S::Output>, OpError>) {
        // Every caller ends an operation still in progress (a finished one is in no list).
        self.ops.remove(&id).expect("an operation in progress");
        // Its read indexes and proposals are no longer awaited: an index that arrives later is
        // dropped, and an entry of its that commits is applied without answering anyone.
        for grp in self.groups.values_mut() {
            grp.reads.retain(|_, o| *o != id);
            grp.proposals.retain(|_, (_, o)| *o != id);
        }
        self.done.push((id, r));
    }

    fn fail_group(&mut self, g: GroupId, err: OpError) {
        let ids: Vec<OpId> =
            self.ops.iter().filter(|(_, o)| o.kind.group() == Some(g)).map(|(id, _)| *id).collect();
        for id in ids {
            self.finish(id, Err(err));
        }
    }

    /// Proposes an entry for the group's state machine; the result arrives as `Applied`.
    pub fn propose(&mut self, g: GroupId, payload: &[u8], now: Nanos) -> Result<OpId, OpError> {
        let zero = Hlc { physical: 0, logical: 0 };
        let build = |_| Ok::<_, std::convert::Infallible>(payload.to_vec());
        match self.propose_at(g, zero, now, build) {
            Ok((op, _)) => Ok(op),
            Err(ProposeAt::Op(e)) => Err(e),
            Err(ProposeAt::Build(never)) => match never {},
        }
    }

    /// The mark of a read served now (005 FR-006, FR-009): from the wall clock the clock rule
    /// checked at the last tick; `None` while the clock is out of margin or the mark has to wait.
    pub fn read_mark(&self, now: Nanos) -> Option<Hlc> {
        if !self.clock_rule.in_margin(now) {
            return None;
        }
        // With other voters, no mark while no other clock vouches for this one (005 FR-006): a
        // read's mark goes into the clock like a write's.
        let others = self.groups.values().any(|g| g.raw.conf().voters.len() > 1);
        if others && !self.clock_rule.vouched(now) {
            return None;
        }
        match self.cfg.clock.0.now(self.wall_ms) {
            Next::Mark(ts) => Some(ts),
            Next::WaitUntil(_) | Next::AboveBound => None,
        }
    }

    /// Whether this node's clock reached mark `at` while it may give out marks (005 FR-006,
    /// FR-032): in margin, vouched for when there are other voters, and with the bound on disk
    /// above it, as [`MultiRaftCore::read_mark`] requires of the mark of a read served now. A read
    /// at `at` is then at or below that mark. The round that confirms its leadership leaves
    /// after this, so its frames carry a clock at or above `at` to the voters, which hand it to
    /// whoever leads next: that leader's read cache starts above its own clock, and so above
    /// `at` (`ReadAt` of `spec/tla/HlcLease.tla`). A node that restarts starts its clock above
    /// the bound. It takes no mark from the clock.
    pub fn clock_reached(&self, at: Hlc, now: Nanos) -> bool {
        let clock = &self.cfg.clock.0;
        if !clock.reached(at) || !clock.covered() || !self.clock_rule.in_margin(now) {
            return false;
        }
        let others = self.groups.values().any(|g| g.raw.conf().voters.len() > 1);
        !others || self.clock_rule.vouched(now)
    }

    /// Whether a read of `g` with the lease could be served at monotonic time `at` (005 FR-028):
    /// this replica leads it, its clock is in margin and vouched, and the lease covers `at`, as
    /// [`MultiRaftCore::read`] and [`MultiRaftCore::read_mark`] check when a read arrives. The host
    /// asks it for now and for the end of what it publishes.
    pub fn lease_readable(&self, g: GroupId, at: Nanos) -> bool {
        let Some(grp) = self.groups.get(&g) else { return false };
        let others = self.groups.values().any(|g| g.raw.conf().voters.len() > 1);
        self.clock_rule.in_margin(at)
            && (!others || self.clock_rule.vouched(at))
            && grp.raw.can_lease_read(at)
    }

    /// Group 0's `ClockReport` (005 FR-006): this node's offset from the median of the voters.
    /// Out of margin, the node hands over its leaderships at once.
    pub fn on_clock_report(&mut self, offset_ms: i64, now: Nanos) {
        self.clock_rule.report(offset_ms, now);
        self.say_clock(now);
        self.apply_clock_rule(now);
    }

    /// The clock rule (005 FR-006): out of margin, no group of this node campaigns and the
    /// leadership of each one it leads goes to another voter, a different one on each attempt in
    /// case that voter may not lead either.
    fn apply_clock_rule(&mut self, now: Nanos) {
        let ok = self.clock_rule.in_margin(now);
        let me = self.cfg.node_id;
        let ids: Vec<GroupId> = self.groups.keys().copied().collect();
        for g in ids {
            let grp = self.groups.get_mut(&g).expect("listed");
            // A replica that waits for a snapshot lacks the data of its log's start (a range
            // born on a node that did not apply its parent's cut): leading, it would serve what
            // an older life of the range left on its disk. It still votes and follows.
            grp.raw.set_may_lead(ok && !grp.sm.needs_snapshot());
            let view = GroupStore::new(&self.store, g);
            if ok || grp.stopped || grp.raw.status(&view).role != Role::Leader {
                continue;
            }
            let others: Vec<NodeId> =
                grp.raw.conf().voters.iter().copied().filter(|&v| v != me).collect();
            if others.is_empty() {
                continue;
            }
            self.aside_turn = self.aside_turn.wrapping_add(1);
            let to = others[self.aside_turn % others.len()];
            grp.raw.transfer_leader(to, &view);
            self.drive(g);
        }
    }

    /// Hands the leadership of `g` to voter `to` (007 FR-010, the balancer's leader moves): once
    /// `to` is up to date it campaigns at once. `false` if this replica does not lead `g` or `to`
    /// is not another voter of it. A transfer that does not end in time leaves this one leader if
    /// `to` was never told to stand; if it was, this one steps down (a late election of `to`
    /// would lose the writes it took meanwhile).
    pub fn transfer_leader(&mut self, g: GroupId, to: NodeId) -> bool {
        let me = self.cfg.node_id;
        let Some(grp) = self.groups.get_mut(&g) else { return false };
        let view = GroupStore::new(&self.store, g);
        let leads = !grp.stopped && grp.raw.status(&view).role == Role::Leader;
        if !leads || to == me || !grp.raw.conf().voters.contains(&to) {
            return false;
        }
        grp.raw.transfer_leader(to, &view);
        self.drive(g);
        true
    }

    /// Proposes an entry whose mark is above `floor` (the reads of its keys, 005 FR-004):
    /// `build` gets the mark and returns the payload, so a write can be evaluated at its own mark.
    /// It runs only on the leader; if it fails, or the entry is too large or the queue is full,
    /// nothing is proposed.
    pub fn propose_at<E>(
        &mut self,
        g: GroupId,
        floor: Hlc,
        now: Nanos,
        build: impl FnOnce(Hlc) -> Result<Vec<u8>, E>,
    ) -> Result<(OpId, Hlc), ProposeAt<E>> {
        self.now = now;
        let max_entry = self.cfg.raft.max_entry_bytes;
        let max_pending = self.cfg.max_pending_proposals;
        let wall = self.wall_ms;
        let clock = self.cfg.clock.0.clone();
        // A clock out of margin assigns no mark (005 FR-006).
        if !self.clock_rule.in_margin(now) {
            return Err(OpError::Overloaded.into());
        }
        let grp = usable(&mut self.groups, g)?;
        let view = GroupStore::new(&self.store, g);
        let st = grp.raw.status(&view);
        if st.role != Role::Leader {
            return Err(OpError::NotLeader { hint: st.leader }.into());
        }
        // With other voters, no mark while no other clock vouches for this one (005 FR-006).
        if grp.raw.conf().voters.len() > 1 && !self.clock_rule.vouched(now) {
            return Err(OpError::Overloaded.into());
        }
        // Above every entry of the group this replica applied or proposed, and above the floor
        // (FR-004). An entry of an earlier term reaches `last_mark` when it is applied, so the
        // caller proposes only once those are applied (the range host waits for it).
        // Faulty variant (005 T017): the clock does not take the group's marks, so after a restart
        // a node whose clock is behind writes below what was written.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        clock.update(grp.last_mark);
        clock.update(floor);
        let ts = match clock.now(wall) {
            Next::Mark(ts) => ts,
            // The sequence of the millisecond ran out, or the mark would reach the bound on disk
            // before its renewal is written: the proposal comes back later (D-003, FR-003).
            Next::WaitUntil(_) | Next::AboveBound => return Err(OpError::Overloaded.into()),
        };
        let payload = build(ts).map_err(ProposeAt::Build)?;
        let data = envelope::encode(ts, &payload);
        if data.len() > max_entry {
            return Err(OpError::TooLarge.into());
        }
        if grp.proposals.len() >= max_pending {
            return Err(OpError::Overloaded.into());
        }
        let id = grp.raw.propose(Bytes::from_vec(data), &view).map_err(|e| match e {
            ProposeError::NotLeader { hint } => OpError::NotLeader { hint },
            ProposeError::TooLarge => OpError::TooLarge,
            _ => OpError::Overloaded,
        })?;
        grp.last_mark = ts;
        let term = st.hard_state.term;
        let op = self.new_op(OpKind::Propose { group: g });
        self.groups.get_mut(&g).expect("checked").proposals.insert(id.0, (term, op));
        self.drive(g);
        Ok((op, ts))
    }

    /// Proposes a configuration change; the result arrives as `ConfChanged`.
    pub fn propose_conf_change(
        &mut self,
        g: GroupId,
        cc: ConfChange,
        now: Nanos,
    ) -> Result<OpId, OpError> {
        self.now = now;
        let grp = usable(&mut self.groups, g)?;
        let view = GroupStore::new(&self.store, g);
        let id = grp.raw.propose_conf_change(cc, &view).map_err(|e| match e {
            ProposeError::NotLeader { hint } => OpError::NotLeader { hint },
            ProposeError::ConfChangePending => OpError::ConfChangePending,
            ProposeError::NotReady => OpError::NotReady,
            _ => OpError::InvalidConfChange,
        })?;
        let term = grp.raw.status(&view).hard_state.term;
        let op = self.new_op(OpKind::Conf { group: g });
        self.groups.get_mut(&g).expect("checked").proposals.insert(id.0, (term, op));
        self.drive(g);
        Ok(op)
    }

    /// Linearizable read on the leader; it ends as `Read { index }` once the local state machine
    /// applied the commit index of the moment of the read.
    pub fn read(&mut self, g: GroupId, mode: ReadMode, now: Nanos) -> Result<OpId, OpError> {
        self.now = now;
        let grp = usable(&mut self.groups, g)?;
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        if st.role != Role::Leader {
            // Faulty variant (002 T014): a follower that knows the leader answers from its own
            // state, which may miss writes the leader already acknowledged.
            #[cfg(teseladb_bug = "follower_local_read")]
            if st.leader.0 != 0 {
                let op = self.new_op(OpKind::Read { group: g, retry: false, waiting: None });
                self.finish(op, Ok(Done::Read { index: st.applied }));
                return Ok(op);
            }
            return Err(OpError::NotLeader { hint: st.leader });
        }
        // A clock out of margin serves no lease read (005 FR-006): ReadIndex does not need it.
        let lease = mode == ReadMode::Lease
            && self.clock_rule.in_margin(now)
            && grp.raw.can_lease_read(now);
        if lease {
            grp.read_counts.0 += 1;
        } else {
            grp.read_counts.1 += 1;
        }
        let op = self.new_op(OpKind::Read { group: g, retry: false, waiting: None });
        if lease {
            if self.cfg.observe {
                let ctx = self.next_ctx;
                self.next_ctx += 1;
                self.observe_read(g, ctx, &st, true);
                self.observations.push(Observation::ReadServed { group: g, ctx });
            }
            self.confirmed(op, g, st.hard_state.commit);
        } else {
            self.read_index(op, g);
        }
        Ok(op)
    }

    fn read_index(&mut self, op: OpId, g: GroupId) {
        let ctx = self.next_ctx;
        self.next_ctx += 1;
        let grp = self.groups.get_mut(&g).expect("a read's group");
        let view = GroupStore::new(&self.store, g);
        let st = grp.raw.status(&view);
        let registered = grp.raw.read_index(ctx, &view).is_ok();
        if registered && self.cfg.observe {
            self.observe_read(g, ctx, &st, false);
        }
        let grp = self.groups.get_mut(&g).expect("a read's group");
        self.ops.get_mut(&op).expect("a read in progress").kind =
            OpKind::Read { group: g, retry: !registered, waiting: None };
        if registered {
            grp.reads.insert(ctx, op);
            self.drive(g);
        }
    }

    /// Records a read the leader registers at its commit index (a leader's committed entries are in
    /// its own log unless it applied beyond them).
    fn observe_read(&mut self, g: GroupId, ctx: u64, st: &Status, lease: bool) {
        let index = st.hard_state.commit;
        let index_term = GroupStore::new(&self.store, g).term(index).ok();
        let term = st.hard_state.term;
        self.observations.push(Observation::ReadRegistered {
            group: g,
            ctx,
            index,
            term,
            index_term,
            lease,
        });
    }

    /// What was recorded with [`CoreConfig::observe`] since the last call.
    pub fn take_observations(&mut self) -> Vec<Observation> {
        core::mem::take(&mut self.observations)
    }

    /// The entries this replica drops from its log because a later leader's entries took their
    /// indexes (005 FR-010, D-034: a rollback), handed out once, in log order. None was
    /// committed; the layer above writes their writes to its rollback files and then calls
    /// [`MultiRaftCore::rollback_durable`]: until then the core runs no disk operation, so the
    /// entries stay in the log on disk if the node crashes first.
    pub fn take_rolled_back(&mut self) -> Vec<(GroupId, LogEntry)> {
        self.rolled_counts.1 = self.rolled_counts.0;
        core::mem::take(&mut self.rolled_back)
    }

    /// The rollback files of every entry [`MultiRaftCore::take_rolled_back`] handed out so far
    /// are durable (or held nothing): the disk operations that drop those entries may run.
    pub fn rollback_durable(&mut self) {
        self.rolled_counts.2 = self.rolled_counts.1;
    }

    /// The connection to `node` dropped: its groups stop counting on what was in flight to it (a
    /// snapshot transfer starts again), and the requests forwarded to it end with `Unavailable`,
    /// since no answer comes on a connection that is gone (005 SC-004: a request forwarded to a
    /// leader that died does not wait for its deadline).
    pub fn report_unreachable(&mut self, node: NodeId) {
        self.unreachable.insert(node);
        let lost: Vec<OpId> = self
            .ops
            .iter()
            .filter(|(_, o)| matches!(o.kind, OpKind::Forward { to, .. } if to == node))
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            self.finish(id, Err(OpError::Unavailable));
        }
        let ids: Vec<GroupId> = self.groups.keys().copied().collect();
        for g in ids {
            let grp = self.groups.get_mut(&g).expect("listed");
            grp.raw.report_unreachable(node);
            // A follower of that node wakes from quiescence: it campaigns if it does not hear its
            // leader in time (an idle group would otherwise wait for a request forever, 007). One
            // that is awake keeps counting: every failed redial of a dead leader reports it again,
            // and starting its count over each time held the election back (005 SC-004).
            let view = GroupStore::new(&self.store, g);
            let st = grp.raw.status(&view);
            if grp.raw.is_quiesced() && st.role != Role::Leader && st.leader == node {
                grp.raw.wake(&view);
            }
            let was_sending = self.sending.get_mut(&g).is_some_and(|s| s.remove(&node).is_some());
            if was_sending {
                grp.raw.report_snapshot(node, false);
            }
            self.drive(g);
        }
    }

    /// Read `op` was confirmed at `index`: it ends now or once `index` is applied.
    fn confirmed(&mut self, op: OpId, g: GroupId, index: u64) {
        let applied = self.groups[&g].raw.status(&GroupStore::new(&self.store, g)).applied;
        if applied >= index {
            self.finish(op, Ok(Done::Read { index }));
        } else {
            self.ops.get_mut(&op).expect("a read in progress").kind =
                OpKind::Read { group: g, retry: false, waiting: Some(index) };
        }
    }

    /// Forwards a request to another node; its answer arrives as `Forwarded`. To a node whose
    /// connection dropped and that sent nothing since, nothing is sent and it ends at once with
    /// `Unreachable`: the caller tries another node or later.
    pub fn forward(&mut self, to: NodeId, body: Bytes, now: Nanos) -> OpId {
        self.now = now;
        let req = self.next_forward;
        self.next_forward += 1;
        let op = self.new_op(OpKind::Forward { req, to });
        if self.unreachable.contains(&to) {
            self.finish(op, Err(OpError::Unreachable));
            return op;
        }
        let deadline_ms = u32::try_from(self.cfg.op_timeout.as_millis()).unwrap_or(u32::MAX);
        let hlc = Some(self.cfg.clock.0.peek());
        self.frames.push((to, PeerFrame::Forward { req, deadline_ms, hlc, body }));
        op
    }

    /// The HLC an answer to a forwarded request carries ([`MultiRaftCore::answer_forward`]), for
    /// an answer the caller hands to the network itself (012 FR-026).
    pub fn answer_clock(&self) -> Hlc {
        self.cfg.clock.0.peek()
    }

    /// Answers a request `to` forwarded to this node.
    pub fn answer_forward(&mut self, to: NodeId, req: u64, body: Bytes) {
        let hlc = Some(self.cfg.clock.0.peek());
        self.frames.push((to, PeerFrame::ForwardResp { req, hlc, body }));
    }

    // ----- time, network and disk -----

    /// Global tick of the core; `wall_ms` is the node's wall clock.
    pub fn on_tick(&mut self, now: Nanos, wall_ms: u64) {
        self.on_wake(now, wall_ms);
        self.discount_held_up(now);
        self.ping_and_suspect(now);
        let ids: Vec<GroupId> = self.groups.keys().copied().collect();
        for g in ids {
            let grp = self.groups.get_mut(&g).expect("group");
            if grp.stopped {
                continue;
            }
            // A leader whose node this core still hears (any frame, for any group, within
            // `SILENT_AFTER`) is alive, only held up: its followers here do not depose it before
            // `leader_alive_ticks`. A node that dropped its connection or went silent
            // leaves the election timeout as it is.
            let leader = grp.raw.leader();
            let heard = leader.0 != 0
                && leader != self.cfg.node_id
                && !self.unreachable.contains(&leader)
                && self.heard.get(&leader).is_some_and(|at| *at + SILENT_AFTER > now);
            grp.raw.set_leader_node_heard(heard);
            grp.raw.tick(&GroupStore::new(&self.store, g), &mut self.rng, now);
            self.declare_floor(g);
            self.save_pending_snapshot(g);
            self.snapshot_by_age(g, now);
            self.drive(g);
        }
        self.stand_born_again();
        self.retry_reads();
        let stale: Vec<(GroupId, NodeId)> = self
            .sending
            .iter()
            .flat_map(|(g, to)| to.iter().map(move |(n, sent)| (*g, *n, *sent)))
            .filter(|(_, _, (at, size))| *at + snapshot_timeout(*size) <= now)
            .map(|(g, n, _)| (g, n))
            .collect();
        for (g, to) in stale {
            self.end_sending(g, to);
            let grp = self.groups.get_mut(&g).expect("removed with its group");
            grp.raw.retry_snapshot(to, &GroupStore::new(&self.store, g));
            self.drive(g);
        }
        // Snapshots refused below a floor go once a snapshot past it is saved.
        let due: Vec<(GroupId, NodeId)> = self
            .refused
            .iter()
            .filter(|(g, _)| {
                self.groups.get(g).is_none_or(|grp| grp.snap_state >= grp.sm.snapshot_floor())
            })
            .copied()
            .collect();
        for (g, to) in due {
            self.refused.remove(&(g, to));
            if let Some(grp) = self.groups.get_mut(&g) {
                grp.raw.retry_snapshot(to, &GroupStore::new(&self.store, g));
                self.drive(g);
            }
        }
        let late: Vec<OpId> =
            self.ops.iter().filter(|(_, o)| o.deadline <= now).map(|(id, _)| *id).collect();
        for id in late {
            self.finish(id, Err(OpError::Timeout));
        }
        self.store.on_tick(now);
    }

    /// A core that did not run for a while (its thread not scheduled on a loaded machine, a long
    /// turn) heard nothing meanwhile, whatever its peers sent: their frames wait in its sockets and
    /// are read in its next turns, maybe after this tick. Only the time the core ran counts toward
    /// a peer's silence, as its groups' election timeouts count only the ticks it ran: the time
    /// between two ticks past [`PING_EVERY`] (the longest a core at rest waits between ticks) moves
    /// each peer's last frame forward by as much. A peer that stops is still held silent after
    /// [`SILENT_AFTER`] of this core running (e026-iw: a core held up 700 ms marked both of its
    /// live peers silent at once, and its ranges' followers stood against a live leader).
    fn discount_held_up(&mut self, now: Nanos) {
        let previous = self.last_tick.replace(now);
        let Some(previous) = previous else { return };
        let held = (now - previous) - PING_EVERY;
        if held == Nanos::ZERO {
            return;
        }
        for at in self.heard.values_mut() {
            *at = (*at + held).min(now);
        }
    }

    /// Node-level liveness between quiet groups (005 FR-016). A quiescent group's leader sends no
    /// heartbeats, and only a dropped connection used to tell its followers that it was gone; a
    /// partition that drops packets closes no connection, and the group never elected again.
    /// Every [`PING_EVERY`] this core sends each peer of its groups an empty `Heartbeats` frame;
    /// a peer not heard from in [`SILENT_AFTER`] is suspect: the quiescent followers of a group it
    /// leads wake (and campaign if they still do not hear from it), and requests forwarded to it
    /// end at once until it is heard from again.
    fn ping_and_suspect(&mut self, now: Nanos) {
        let me = self.cfg.node_id;
        let mut peers = BTreeSet::new();
        for grp in self.groups.values() {
            let conf = grp.raw.conf();
            peers.extend(conf.voters.iter().chain(&conf.learners).copied().filter(|n| *n != me));
        }
        for p in &peers {
            // A peer starts counting from when this core has it again: while no group of this core
            // had it, the core pinged it not and was maybe pinged by no core of it, so the last
            // frame before then says nothing (a range that came back to this core found its live
            // peers silent at once).
            let fresh = !self.peers_last.contains(p);
            let at = self.heard.entry(*p).or_insert(now);
            if fresh {
                *at = (*at).max(now);
            }
        }
        if now >= self.next_ping {
            self.next_ping = now + PING_EVERY;
            let hlc = self.cfg.clock.0.peek();
            for p in &peers {
                let beat = PeerFrame::Heartbeats { wall_ms: self.wall_ms, hlc, beats: Vec::new() };
                self.frames.push((*p, beat));
            }
        }
        let silent: BTreeSet<NodeId> = peers
            .iter()
            .copied()
            .filter(|p| self.heard.get(p).is_some_and(|at| *at + SILENT_AFTER <= now))
            .collect();
        self.peers_last = peers;
        if silent.is_empty() {
            return;
        }
        for p in &silent {
            // Only the change: a peer already held unreachable (its link dropped, or silent
            // before) is not told again; a caller that never takes them keeps a bounded list.
            if self.unreachable.insert(*p) && self.silenced.len() < MAX_SILENCED {
                let at = self.heard.get(p).copied().unwrap_or(now);
                self.silenced.push((*p, now.saturating_since(at)));
            }
        }
        let ids: Vec<GroupId> = self.groups.keys().copied().collect();
        for g in ids {
            let grp = self.groups.get_mut(&g).expect("listed");
            let view = GroupStore::new(&self.store, g);
            let st = grp.raw.status(&view);
            if grp.raw.is_quiesced() && st.role != Role::Leader && silent.contains(&st.leader) {
                grp.raw.wake(&view);
                self.drive(g);
            }
        }
    }

    /// The peers of this core's groups not heard from in [`SILENT_AFTER`] at `now`, which is longer than a group's
    /// election timeout: suspect, as [`Self::ping_and_suspect`] holds them. Every core pings the peers of its groups
    /// every [`PING_EVERY`], quiescent or not, so a peer that is alive is heard from; one whose process hangs with its
    /// connections open is not.
    #[must_use]
    pub fn silent_peers(&self, now: Nanos) -> Vec<NodeId> {
        self.silent_peers_iter(now).collect()
    }

    /// [`Self::silent_peers`] in order, read without allocating: what a caller that asks on every tick walks (025
    /// FR-084).
    pub fn silent_peers_iter(&self, now: Nanos) -> impl Iterator<Item = NodeId> + '_ {
        self.heard.iter().filter(move |(_, at)| **at + SILENT_AFTER <= now).map(|(node, _)| *node)
    }

    fn retry_reads(&mut self) {
        // A leader cut off from its quorum confirms no read until it hears from it again: its
        // reads end now, as on a node that does not lead, rather than at their deadline.
        let unconfirmed: Vec<OpId> = self
            .ops
            .iter()
            .filter(|(_, o)| {
                matches!(o.kind, OpKind::Read { group, waiting: None, .. }
                    if self.groups.get(&group).is_some_and(|g| g.raw.lost_quorum()))
            })
            .map(|(id, _)| *id)
            .collect();
        for op in unconfirmed {
            self.finish(op, Err(OpError::NotLeader { hint: NodeId(0) }));
        }
        let again: Vec<(OpId, GroupId)> = self
            .ops
            .iter()
            .filter_map(|(id, o)| match o.kind {
                OpKind::Read { group, retry: true, .. } => Some((*id, group)),
                _ => None,
            })
            .collect();
        for (op, g) in again {
            let grp = &self.groups[&g];
            let st = grp.raw.status(&GroupStore::new(&self.store, g));
            if st.role == Role::Leader {
                self.read_index(op, g);
            } else {
                self.finish(op, Err(OpError::NotLeader { hint: st.leader }));
            }
        }
    }

    /// The HLC of a forwarded request or answer moves this node's clock past it (005 FR-003): the
    /// request runs, or the answer is read, above every mark its sender gave out.
    fn receive_clock(&mut self, hlc: Option<Hlc>) {
        // Faulty variant `hlc_regress_restart`: the clock takes no mark it receives.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        if let Some(h) = hlc {
            self.cfg.clock.0.hear(h);
        }
        #[cfg(teseladb_bug = "hlc_regress_restart")]
        let _ = hlc;
    }

    /// The clocks of a frame from `from`: its HLC moves this node's clock past it (005 FR-003);
    /// its wall clock is a sample for the clock rule (FR-006) only from a voter of one of this
    /// core's groups, as the median is the voters'.
    fn observe_clock(&mut self, from: NodeId, wall_ms: u64, hlc: Hlc, now: Nanos) {
        // Faulty variant `hlc_regress_restart`: the clock takes no mark it receives, from an
        // entry or from a frame.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        self.cfg.clock.0.hear(hlc);
        #[cfg(teseladb_bug = "hlc_regress_restart")]
        let _ = hlc;
        if self.groups.values().any(|g| g.raw.conf().voters.contains(&from)) {
            self.clock_rule.observe(from, wall_ms, self.wall_ms, now);
        }
        // Its flight (012 FR-015); a clock of 0 is not known yet and says nothing.
        if wall_ms != 0 && self.wall_ms != 0 {
            let flight_ms = self.wall_ms.saturating_sub(wall_ms);
            teseladb_stages::record(
                teseladb_stages::Stage::PeerFrameFlight,
                flight_ms.saturating_mul(1_000_000),
            );
        }
    }

    /// A frame from another node.
    pub fn on_peer_message(&mut self, from: NodeId, frame: PeerFrame, now: Nanos) {
        self.now = now;
        self.unreachable.remove(&from);
        self.heard.insert(from, now);
        let me = self.cfg.node_id;
        match frame {
            PeerFrame::Raft { wall_ms, hlc, msgs } => {
                self.observe_clock(from, wall_ms, hlc, now);
                self.step_all(from, (wall_ms, hlc), msgs);
            }
            PeerFrame::Heartbeats { wall_ms, hlc, beats } => {
                self.observe_clock(from, wall_ms, hlc, now);
                self.hear_closed(&beats);
                self.step_all(from, (wall_ms, hlc), expand_heartbeats(from, me, &beats));
            }
            PeerFrame::HeartbeatResps { wall_ms, hlc, resps } => {
                self.observe_clock(from, wall_ms, hlc, now);
                self.step_all(from, (wall_ms, hlc), expand_heartbeat_resps(from, me, &resps));
            }
            PeerFrame::SnapshotChunk(c) if self.stray(c.group) => {
                self.keep_stray(from, PeerFrame::SnapshotChunk(c));
            }
            PeerFrame::SnapshotAck { group, index, offset, ok } if self.stray(group) => {
                self.keep_stray(from, PeerFrame::SnapshotAck { group, index, offset, ok });
            }
            PeerFrame::SnapshotChunk(c) => {
                let (group, index, offset) = (c.group, c.index, c.offset);
                match self.reassembly.push(c) {
                    Ok(None) => {}
                    Ok(Some(r)) => {
                        self.received.insert(group, (from, r));
                        self.try_install(group);
                    }
                    Err(_) => {
                        let ack = PeerFrame::SnapshotAck { group, index, offset, ok: false };
                        self.frames.push((from, ack));
                    }
                }
            }
            PeerFrame::SnapshotAck { group, index, ok, .. } => {
                // A request for a snapshot (index 0) ends no transfer: one in flight keeps its
                // timeout, so that one lost on its way (the follower restarted) goes again, since
                // Raft answers the request with nothing while it counts one in flight (007 T016).
                if ok || index != 0 {
                    self.end_sending(group, from);
                }
                // A follower that needs a snapshot (index 0) from a leader whose log was never
                // compacted: the leader takes one now, and sends it when it is saved (007 T016:
                // a range born from a split, with a replica that never applied the cut).
                let leads = self.groups.get(&group).is_some_and(|grp| {
                    grp.raw.status(&GroupStore::new(&self.store, group)).role == Role::Leader
                });
                if !ok && index == 0 && leads && self.snapshot_index(group) == Some(0) {
                    self.snapshot_now(group);
                }
                if let Some(grp) = self.groups.get_mut(&group) {
                    // A failed transfer goes again at once: the follower may be waiting for the
                    // data of an older snapshot and answer nothing else.
                    // Index 0: the follower waits for a snapshot and cannot use its log.
                    let view = GroupStore::new(&self.store, group);
                    match (ok, index) {
                        (true, _) => grp.raw.snapshot_installed(from, index),
                        (false, 0) => grp.raw.request_snapshot(from, &view),
                        (false, _) => grp.raw.retry_snapshot(from, &view),
                    }
                    self.drive(group);
                }
            }
            PeerFrame::Forward { req, deadline_ms, hlc, body } => {
                self.receive_clock(hlc);
                self.forwarded.push(Forwarded { from, req, deadline_ms, body });
            }
            PeerFrame::ForwardResp { req, hlc, body } => {
                self.receive_clock(hlc);
                let op = self.ops.iter().find_map(|(id, o)| match o.kind {
                    OpKind::Forward { req: r, .. } if r == req => Some(*id),
                    _ => None,
                });
                if let Some(op) = op {
                    self.finish(op, Ok(Done::Forwarded(body)));
                }
            }
        }
    }

    /// Whether a frame of group `g` goes to another core of the node: this core does not run
    /// the group, and the frame did not come from another core.
    fn stray(&self, g: GroupId) -> bool {
        !self.from_core && !self.groups.contains_key(&g)
    }

    /// Keeps a stray frame for the layer above; past [`MAX_STRAYS`] untaken ones it is dropped,
    /// as the network may drop it.
    fn keep_stray(&mut self, from: NodeId, frame: PeerFrame) {
        if self.strays.len() < MAX_STRAYS {
            self.strays.push((from, frame));
        }
    }

    /// Whether group `g` is halted with a state it can hand over (007 FR-011): its state machine
    /// has its state (not loading, nor waiting for the data of its own snapshot) and that state's
    /// index is in its log. One that cannot be handed over yet goes on taking the leader's
    /// messages, a snapshot among them.
    pub(crate) fn hands_over(&self, g: GroupId) -> bool {
        let (Some(grp), Some(log)) = (self.groups.get(&g), self.store.group(g)) else {
            return false;
        };
        let index = grp.sm.snapshot_state_index();
        grp.sm.halted()
            && !grp.loading
            && grp.own.is_none()
            && (log.snapshot_index..=log.last_index()).contains(&index)
    }

    fn step_all(
        &mut self,
        from: NodeId,
        (wall_ms, hlc): (u64, Hlc),
        batch: Vec<(GroupId, Message)>,
    ) {
        let (strays, batch): (Vec<_>, Vec<_>) =
            batch.into_iter().partition(|(g, _)| self.stray(*g));
        if !strays.is_empty() {
            self.keep_stray(from, PeerFrame::Raft { wall_ms, hlc, msgs: strays });
        }
        for (g, m) in batch {
            // A replica that moved to another core keeps the log and the state it hands over
            // (007 FR-011): it takes no more entries, snapshots or votes and does not campaign,
            // so that nothing of it is in flight with the disk when its core closes it. Its copy
            // there does all that; the answers still reach a halted leader handing its role on.
            let to_halted = matches!(
                m.ty,
                MessageType::AppendReq
                    | MessageType::Heartbeat
                    | MessageType::SnapshotReq
                    | MessageType::VoteReq
                    | MessageType::PreVoteReq
                    | MessageType::TimeoutNow
            );
            if to_halted && self.hands_over(g) {
                continue;
            }
            if m.ty == MessageType::SnapshotReq {
                // The data travels apart, in chunks.
                self.snapshot_reqs.insert(g, m);
                self.try_install(g);
            } else {
                self.step_raft(g, m);
            }
        }
    }

    fn step_raft(&mut self, g: GroupId, m: Message) {
        let Some(grp) = self.groups.get_mut(&g) else { return };
        if grp.stopped {
            return;
        }
        // A leader hears from a node its configuration no longer has: a replica removed from the
        // group that never learnt it (it campaigns, it answers), which the layer above tells.
        let conf = grp.raw.conf();
        if grp.raw.role() == Role::Leader
            && m.from != self.cfg.node_id
            && !conf.voters.contains(&m.from)
            && !conf.learners.contains(&m.from)
        {
            self.outsiders.insert((g, m.from));
        }
        // A replica whose snapshot waits for its data takes nothing but a newer snapshot: an
        // entry appended past the parked one would leave the log behind it with a gap if a newer
        // snapshot replaces it, and the replica cannot answer anything until its data is here.
        // It still asks whoever leads now for its newest snapshot, once per round: a leader that
        // took the role after it parked never sent it anything and, with no answer, would probe
        // it forever without sending a snapshot (007 FR-012: archive-release run arc3f, a replica
        // parked at index 6 for six minutes while its leader was at snapshot 130). The leader's
        // snapshot is the parked one or newer; a newer one replaces it (`try_install`).
        if grp.parked.is_some() && m.ty != MessageType::SnapshotReq {
            let from_leader = matches!(m.ty, MessageType::AppendReq | MessageType::Heartbeat);
            if from_leader && self.now >= grp.refused_at + NEEDS_SNAPSHOT_EVERY {
                grp.refused_at = self.now;
                let ask = PeerFrame::SnapshotAck { group: g, index: 0, offset: 0, ok: false };
                self.frames.push((m.from, ask));
            }
            return;
        }
        grp.sync_awaiting();
        // Its own snapshot's data will not come: each round of the leader's entries asks for the
        // leader's snapshot, and the entries are still taken, so that the group commits.
        if grp.own_stale
            && m.ty == MessageType::AppendReq
            && self.now >= grp.refused_at + NEEDS_SNAPSHOT_EVERY
        {
            grp.refused_at = self.now;
            let ask = PeerFrame::SnapshotAck { group: g, index: 0, offset: 0, ok: false };
            self.frames.push((m.from, ask));
        }
        // A replica over a log it had before may match the leader's log already: the leader then
        // sends it heartbeats only, and each one asks for the snapshot as an entry would.
        let asks_on_heartbeat = m.ty == MessageType::Heartbeat && grp.log_without_data;
        if grp.sm.needs_snapshot()
            && asks_on_heartbeat
            && self.now >= grp.refused_at + NEEDS_SNAPSHOT_EVERY
        {
            grp.refused_at = self.now;
            let ask = PeerFrame::SnapshotAck { group: g, index: 0, offset: 0, ok: false };
            self.frames.push((m.from, ask));
        }
        if grp.sm.needs_snapshot() && m.ty == MessageType::AppendReq {
            // Once per round of the leader's: each refusal makes it try again at once.
            if self.now >= grp.refused_at + NEEDS_SNAPSHOT_EVERY {
                grp.refused_at = self.now;
                let ack = PeerFrame::SnapshotAck { group: g, index: 0, offset: 0, ok: false };
                self.frames.push((m.from, ack));
            }
            return;
        }
        // A misaddressed message or one from ourselves is dropped: it does not belong to this
        // group's conversation.
        let _ = grp.raw.step(m, &GroupStore::new(&self.store, g), &mut self.rng);
        self.drive(g);
    }

    /// Steps a `SnapshotReq` once its data arrived whole.
    fn try_install(&mut self, g: GroupId) {
        let (Some(m), Some((_, r))) = (self.snapshot_reqs.get(&g), self.received.get(&g)) else {
            return;
        };
        if m.index != r.index {
            // Keep the newer one: the older transfer will not be completed.
            if r.index < m.index {
                self.received.remove(&g);
            } else {
                self.snapshot_reqs.remove(&g);
            }
            return;
        }
        let mut m = self.snapshot_reqs.remove(&g).expect("checked");
        let (from, r) = self.received.remove(&g).expect("checked");
        // A newer snapshot replaces one still waiting for its data, which may never come (007:
        // no replica serves a snapshot from before the range's last split). The parked `Ready`
        // is dropped but for its hard state, which goes with the next one.
        let parked = self.groups.get(&g).and_then(|grp| grp.parked.as_ref());
        if parked.is_some_and(|(s, _)| s.meta.index < m.index) {
            let grp = self.groups.get_mut(&g).expect("it parked a snapshot");
            let (_, old) = grp.parked.take().expect("checked");
            grp.installing = false;
            grp.replaced_hs = old.hs;
        }
        self.installing_from.insert(g, (from, r.data.len() as u64));
        m.snapshot = m.snapshot.map(|s| Snapshot { data: r.data, ..s });
        self.step_raft(g, m);
    }

    /// Next disk operation to run; none while a rollback file is not durable yet.
    pub fn poll_io(&mut self, now: Nanos) -> Option<IoOp> {
        self.now = now;
        if self.rollback_pending() {
            return None;
        }
        self.store.poll_io(now)
    }

    /// Result of a disk operation.
    pub fn on_io_done(&mut self, done: IoDone, now: Nanos) {
        self.now = now;
        let c = self.store.on_io_done(done, now);
        let mut ready = BTreeSet::new();
        for (t, r) in c.tickets {
            // A removed group's tickets were forgotten with it.
            let Some(w) = self.waits.remove(&t) else { continue };
            // An error stops the store (fail-stop): nothing that depends on it is acknowledged.
            if r.is_err() {
                continue;
            }
            match w {
                Wait::Persist { group, number, last, last_term, since } => {
                    teseladb_stages::record(
                        teseladb_stages::Stage::LogAppendToDurable,
                        self.now.0.saturating_sub(since.0),
                    );
                    let grp = self.groups.get_mut(&group).expect("its waits go with it");
                    // The store completes a group's tickets in order.
                    let (_, after) = grp.persisting.pop_front().expect("the ticket in flight");
                    grp.raw.on_persisted(
                        number,
                        last,
                        last_term,
                        &GroupStore::new(&self.store, group),
                    );
                    self.outbox.extend(after.into_iter().map(|m| (group, m)));
                    ready.insert(group);
                }
                Wait::Install { group, deferred: d } => {
                    let grp = self.groups.get_mut(&group).expect("its waits go with it");
                    // The snapshot is durable: the commit of its `Ready` may go to disk now.
                    (grp.installing, grp.commit_cap) = (false, None);
                    let (index, (node, total)) = (d.index, d.from);
                    if self.persist(group, d.number, d.entries, d.hs, d.after, false) {
                        let ack = PeerFrame::SnapshotAck { group, index, offset: total, ok: true };
                        self.frames.push((node, ack));
                    }
                    ready.insert(group);
                }
                Wait::Import { group, hard, entries } => self.imported(group, hard, &entries),
                Wait::Note(d) => self.durable.push(d),
                Wait::Nothing | Wait::Saved { .. } => {}
            }
        }
        for (token, r) in c.snapshots {
            match (self.loads.remove(&token), r) {
                (Some(Load::Restore { group }), Ok((meta, data))) => {
                    let without = kept_without_data(&data);
                    if without || self.missing_data(group, &data) {
                        // Its data comes another way (a range cleared before a crash): the group
                        // asks for it and meanwhile votes, appends and commits, but applies
                        // nothing; the leader's snapshot may come first (007 T016).
                        let wanted = self.data_index(group, &data, meta.index);
                        self.snapshot_data.push((group, wanted));
                        let grp = self.groups.get_mut(&group).expect("loading");
                        grp.own = Some((meta.index, data));
                        grp.loading = false;
                        ready.insert(group);
                        // Nobody served its data before the restart: it asks the leader for a
                        // newer snapshot again.
                        if without {
                            self.reject_awaited(group);
                        }
                    } else if self.restore(group, &data) {
                        self.restored_own(group);
                        ready.insert(group);
                    }
                }
                (Some(Load::Restore { group }), Err(e)) => {
                    self.stop(group, format!("its snapshot could not be read: {e:?}"));
                }
                // Read before the state machine's floor passed it: it does not go (see
                // `start_snapshot_send`).
                (Some(Load::Send { group, to }), Ok((meta, _)))
                    if self.groups[&group].state_of(meta.index)
                        < self.groups[&group].sm.snapshot_floor() =>
                {
                    self.end_sending(group, to);
                    let grp = self.groups.get_mut(&group).expect("its loads go with it");
                    grp.raw.report_snapshot(to, false);
                    self.refused.insert((group, to));
                }
                (Some(Load::Send { group, to }), Ok((meta, data))) => {
                    if let Some(sent) = self.sending.get_mut(&group).and_then(|s| s.get_mut(&to)) {
                        sent.1 = data.len() as u64;
                    }
                    for c in split(group, meta.index, meta.term, &data) {
                        self.frames.push((to, PeerFrame::SnapshotChunk(c)));
                    }
                }
                (Some(Load::Send { group, to }), Err(_)) => {
                    self.end_sending(group, to);
                    let grp = self.groups.get_mut(&group).expect("its loads go with it");
                    grp.raw.report_snapshot(to, false);
                }
                // A removed group's reads were forgotten with it.
                (None, _) => {}
            }
        }
        for g in ready {
            self.drive(g);
        }
    }

    /// Next deadline of the store.
    pub fn next_deadline(&self) -> Option<Nanos> {
        // While a rollback file is not durable no disk operation runs: nothing is due.
        if self.rollback_pending() {
            return None;
        }
        self.store.next_deadline()
    }

    /// Whether every entry and hard state this core handed to its log is on disk, or cannot get
    /// there now (the store is out of space or stopped after an I/O error). A clean stop waits
    /// for it: a `w: 1` write is confirmed once in the leader's log, so a stop must not leave it
    /// out of the disk (005 FR-010). The rollback files the log waits for are the layer above's
    /// to count.
    pub fn writes_settled(&self) -> bool {
        self.store.writes_settled()
    }

    /// Whether a rollback file is not durable yet, so that no disk operation runs (005 FR-010).
    pub fn rollback_pending(&self) -> bool {
        self.rolled_counts.2 < self.rolled_counts.0
    }

    /// What the core loop has to do: frames (Raft messages grouped per node), operations that
    /// ended and forwarded requests.
    pub fn drain_actions(&mut self) -> Actions<S::Output> {
        if !self.hold_read_rounds {
            self.flush_read_rounds();
        }
        let hlc = self.cfg.clock.0.peek();
        // A received mark passed the bound on disk: no frame leaves, an answer to a leader
        // included, until a bound above it is written (005 FR-003, research R13); a voter that
        // restarted would otherwise carry less than it acknowledged. They go at the next call.
        let mut send = Vec::new();
        if self.cfg.clock.0.covered() {
            let out = core::mem::take(&mut self.outbox);
            let groups = &self.groups;
            let closed = |g: GroupId, term: u64| {
                let (t, mark, index) = groups.get(&g)?.closed_out?;
                (t == term).then_some((mark, index))
            };
            send = coalesce(self.cfg.node_id, out, self.wall_ms, hlc, &closed);
            send.append(&mut self.frames);
        }
        Actions {
            send,
            done: core::mem::take(&mut self.done),
            forwarded: core::mem::take(&mut self.forwarded),
            snapshot_data: core::mem::take(&mut self.snapshot_data),
        }
    }

    // ----- Raft -----

    /// A replica of `g` won an election: with a read cache, the node's clock goes to its minimum
    /// now, before the messages of the term leave (005 FR-003, FR-005, research R12). The
    /// previous leader read until its lease ended, at most a lease after the last round its voters
    /// acknowledged, and at a mark no higher than its wall clock then plus that lease: each round
    /// carried its clock, at least its wall clock (`keep_lease_clock`), and the voters handed it
    /// on. So the minimum is the millisecond after a lease above the clock this node heard from
    /// other nodes, the millisecond after its own clock (a previous leader on this node, or the
    /// range a split cut this one from, read at marks it gave out), and at least the margin above
    /// its own wall clock (`read_cache_minimum`). It does not run away: a new term comes only after
    /// the previous lease ended, so the wall clocks advance at least a lease between two elections,
    /// and the cluster time stays within the margin plus a lease and a millisecond of the wall time
    /// (seed 4086 of `splits`; seed 730 of `range-docs` for the reads at the wall clock late in a
    /// term). The node's own raises get no lease on top: the halves of several splits elected
    /// together stacked one each (H-013 of the native tests).
    fn raise_to_read_cache(&mut self, g: GroupId) {
        let own = self.reads_were_own(g);
        let grp = self.groups.get_mut(&g).expect("group");
        let Some(margin) = grp.sm.read_cache_margin_ms() else { return };
        let clock = &self.cfg.clock.0;
        let lease_ms = self.cfg.raft.lease_dur.0.div_ceil(1_000_000);
        // A replica whose node served every read of the group's keys so far has no other clock
        // to cover (FR-005): the margin and the lease are for a previous leader on another node.
        let minimum = match own {
            true => own_minimum(clock.peek()),
            false => {
                let heard = clock.heard_ms();
                read_cache_minimum(heard, clock.peek(), self.wall_ms, (lease_ms, margin))
            }
        };
        // The read cache starts at the lease mark plus the margin: at the minimum.
        let lease = Hlc { physical: minimum.physical.saturating_sub(margin), logical: 0 };
        // Faulty variant (005 T017): the clock stays where it was; with the write's read floor
        // gone too (see `RangeHost::propose`), nothing keeps the new leader's writes above the
        // reads the previous one served.
        #[cfg(not(teseladb_bug = "write_below_read"))]
        clock.update(minimum);
        let term = grp.raw.status(&GroupStore::new(&self.store, g)).hard_state.term;
        grp.lease_mark = Some((term, lease));
        // From now on the reads of its keys are this node's, while its log ends in this term.
        self.led.insert(g, Led { term, parent: None });
    }

    /// Whether this node served, in this process, every read of the keys of `g` so far, as its
    /// replica wins a term (005 FR-005). The last entry its log has from before that term is of
    /// the term until which that held: no other replica led in between, since a leader reads
    /// only once it committed an entry of its term, and the log of a later leader holds every
    /// committed entry. A group that a split cut from another has led nothing yet: its reads
    /// were its parent's, and this node's while it still leads, with its lease, the term that
    /// proposed the cut.
    fn reads_were_own(&self, g: GroupId) -> bool {
        let (Some(led), Some(grp), Some(log)) =
            (self.led.get(&g), self.groups.get(&g), self.store.group(g))
        else {
            return false;
        };
        let term = grp.raw.status(&GroupStore::new(&self.store, g)).hard_state.term;
        // The entries of the term it just won are its own; under them, the snapshot's term
        // stands for what the log no longer holds.
        let mut at = log.last_index();
        while at > log.snapshot_index && log.term(at) == Some(term) {
            at -= 1;
        }
        let last = log.term(at);
        let parent_led = led.parent.is_none_or(|(p, cut)| self.leads_cut(p, cut));
        last == Some(led.term) && parent_led
    }

    /// While this node leads a group with a read cache, its clock is at least its wall clock, so
    /// the frames of its lease rounds carry that wall clock to its voters (005 FR-005, research
    /// R12): its reads until the lease ends stay within a lease of what they hand to the next
    /// leader.
    fn keep_lease_clock(&mut self) {
        // Faulty variant (005 T017): see `raise_to_read_cache`.
        if cfg!(teseladb_bug = "write_below_read") {
            return;
        }
        // A clock out of margin, or one no other clock vouches for, gives out no mark (005
        // FR-006): nor does it carry its wall clock to the voters.
        if !self.clock_rule.in_margin(self.now) || !self.clock_rule.vouched(self.now) {
            return;
        }
        let leads = self
            .groups
            .values()
            .any(|grp| grp.raw.role() == Role::Leader && grp.sm.read_cache_margin_ms().is_some());
        if leads {
            self.cfg.clock.0.update(Hlc { physical: self.wall_ms, logical: 0 });
        }
    }

    fn drive(&mut self, g: GroupId) {
        for _ in 0..1000 {
            let grp = self.groups.get_mut(&g).expect("group");
            grp.sync_awaiting();
            if grp.stopped || grp.installing || grp.loading || !grp.raw.has_ready() {
                break;
            }
            let rd = grp.raw.ready(&GroupStore::new(&self.store, g), &mut self.rng);
            self.handle_ready(g, rd);
        }
        self.keep_leader_changes(g);
        if self.groups.get(&g).is_some_and(|grp| grp.raw.read_round_due()) {
            self.read_rounds.insert(g);
        }
    }

    /// The caller sends the heartbeat rounds of the ReadIndex reads itself, once per turn, with
    /// [`MultiRaftCore::flush_read_rounds`]: the reads of every event of the turn share one round
    /// per group. Off by default: each [`MultiRaftCore::drain_actions`] sends them.
    pub fn hold_read_rounds(&mut self, hold: bool) {
        self.hold_read_rounds = hold;
    }

    /// Whether ReadIndex reads wait for a round that has not been sent.
    pub fn read_rounds_due(&self) -> bool {
        !self.read_rounds.is_empty()
    }

    /// Sends one heartbeat round per group for the ReadIndex reads registered since its last
    /// round (005 FR-009): each read was registered at the commit index when it arrived and is
    /// answered once a majority confirms a round sent after it.
    pub fn flush_read_rounds(&mut self) {
        for g in core::mem::take(&mut self.read_rounds) {
            let Some(grp) = self.groups.get_mut(&g) else { continue };
            if grp.stopped || grp.installing || grp.loading {
                continue;
            }
            grp.raw.send_read_round(&GroupStore::new(&self.store, g));
            self.drive(g);
        }
    }

    fn handle_ready(&mut self, g: GroupId, rd: Ready) {
        if rd.soft_state.is_some_and(|s| s.role == Role::Leader) {
            self.raise_to_read_cache(g);
        }
        if self.cfg.observe {
            if rd.soft_state.is_some_and(|s| s.role == Role::Leader) {
                let grp = &self.groups[&g];
                let term = grp.raw.status(&GroupStore::new(&self.store, g)).hard_state.term;
                self.observations.push(Observation::Elected { group: g, term });
            }
            if let Some(hs) = &rd.hard_state {
                self.observations.push(Observation::Committed { group: g, commit: hs.commit });
            }
        }
        // A replica that stops leading cannot confirm the reads it registered: they end now (the
        // caller retries at the new leader) instead of at their deadline.
        if let Some(s) = rd.soft_state.filter(|s| s.role != Role::Leader) {
            let grp = self.groups.get_mut(&g).expect("group");
            for op in std::mem::take(&mut grp.reads).into_values() {
                self.finish(op, Err(OpError::NotLeader { hint: s.leader }));
            }
        }
        let snapshot_to: Vec<NodeId> =
            rd.messages.iter().filter(|m| m.ty == MessageType::SnapshotReq).map(|m| m.to).collect();
        let refused: Vec<NodeId> =
            snapshot_to.into_iter().filter(|to| !self.start_snapshot_send(g, *to)).collect();
        let sent = |m: &Message| m.ty != MessageType::SnapshotReq || !refused.contains(&m.to);
        self.outbox.extend(rd.messages.into_iter().filter(sent).map(|m| (g, m)));
        let entries: Vec<LogEntry> = rd.entries_to_persist.iter().map(to_store).collect();
        let replaced = self.groups.get_mut(&g).expect("group").replaced_hs.take();
        let hs = rd.hard_state.as_ref().map(hs_to_store).or(replaced);
        if rd.snapshot_to_apply.is_some() {
            let on_disk = self.store.hard_state(g).map_or(0, |h| h.commit);
            self.groups.get_mut(&g).expect("group").commit_cap.get_or_insert(on_disk);
        }
        let after = rd.messages_after_persist;
        // A configuration change is applied as its entry is committed: the commit that covers
        // it goes to disk now (`persist`).
        let conf_changes = rd.committed.iter().any(|e| e.kind == EntryKind::ConfChange);
        let ok = match rd.snapshot_to_apply {
            // A snapshot from the leader: the state is restored now and the rest of the `Ready`
            // is persisted once the snapshot is durable.
            Some(snap) => {
                let from = self.installing_from.remove(&g).expect("a snapshot comes whole");
                let d = Deferred { number: rd.number, entries, hs, after, from, index: 0 };
                self.install(g, snap, d)
            }
            // Raft drops a snapshot at or below what it committed, or one whose entries it has
            // (a transfer that arrives again): nothing of it is being installed any more, and the
            // group may close (H-047 of the native tests).
            None => {
                self.installing_from.remove(&g);
                self.persist(g, rd.number, entries, hs, after, conf_changes)
            }
        };
        if !ok {
            return;
        }
        // Committed entries the log no longer has, never applied: the group could only commit
        // without applying, so it stops as for any other entry it cannot apply.
        if let Some(gap) = rd.apply_gap {
            let why = format!(
                "entries {} to {} are committed, not applied and gone from the log ({:?})",
                gap.from, gap.upto, gap.gap
            );
            self.stop(g, why);
            return;
        }
        let mut last = None;
        for e in &rd.committed {
            // A halted state machine is handed nothing more (007 FR-011): the entries stay in the
            // log, which goes with the group to another core.
            if self.groups[&g].sm.halted() {
                break;
            }
            // A configuration change this version cannot read: the group stops instead of
            // guessing its configuration, as for any other entry it cannot apply.
            if rd.undecodable_conf_change == Some(e.index) {
                let why = format!("configuration change {} could not be decoded", e.index);
                self.stop(g, why);
                return;
            }
            if !self.apply(g, e) {
                return;
            }
            last = Some(e);
        }
        if let Some(e) = last {
            self.groups.get_mut(&g).expect("group").raw.on_applied(e.index);
            self.applied_reads(g, e.index);
            self.shed_applied(g);
            self.note_log_floor(g);
            self.declare_floor(g);
            self.maybe_snapshot(g, e.index, e.term);
        }
        for rs in rd.read_states {
            // Only the contexts this core gave Raft arrive; one whose read already ended is dropped.
            if let Some(op) = self.groups.get_mut(&g).expect("group").reads.remove(&rs.ctx) {
                if self.cfg.observe {
                    self.observations.push(Observation::ReadServed { group: g, ctx: rs.ctx });
                }
                self.confirmed(op, g, rs.index);
            }
        }
    }

    /// Reads of `g` that were waiting for an index up to `applied`.
    fn applied_reads(&mut self, g: GroupId, applied: u64) {
        let ready: Vec<(OpId, u64)> = self
            .ops
            .iter()
            .filter_map(|(id, o)| match o.kind {
                OpKind::Read { group, waiting: Some(i), .. } if group == g && i <= applied => {
                    Some((*id, i))
                }
                _ => None,
            })
            .collect();
        for (op, index) in ready {
            self.finish(op, Ok(Done::Read { index }));
        }
    }

    /// Keeps the entries of `g`'s log that appending `entries` drops (the store discards its
    /// suffix from the first one): those another leader's entry replaces at their index, and those
    /// after the last new one. Only proposals count: neither a leader's `Noop` nor a
    /// configuration change carries a write.
    fn note_overwritten(&mut self, g: GroupId, entries: &[LogEntry]) {
        let Some(first) = entries.first() else { return };
        let log = self.store.group(g).expect("a group of this core");
        let last = log.last_index();
        if first.index > last {
            return;
        }
        // Appended entries are above the snapshot, so the log has those they replace.
        let old = log.entries(first.index, last + 1, u64::MAX).expect("entries above the snapshot");
        let replaced = old.iter().filter(|o| {
            let new = o.index.checked_sub(first.index).and_then(|k| entries.get(k as usize));
            new.is_none_or(|n| n.term != o.term)
        });
        let writes = replaced.filter(|o| o.kind == WalKind::Normal && !o.data.is_empty());
        let writes = writes.cloned().collect();
        self.note_rolled(g, writes);
    }

    /// Ends with `ProposalDropped` the proposals of `g` from `index` on of a term below `term`, the
    /// term of the committed entry at `index`. Every later leader's log has that entry, and the
    /// terms of a log never go down, so none of them has an entry of an older term after it: those
    /// proposals can no longer commit. They end now, also those past the new leader's last entry,
    /// which no entry of its may reach for a long time, rather than at their deadline.
    fn drop_proposals_after(&mut self, g: GroupId, index: u64, term: u64) {
        let grp = self.groups.get(&g).expect("group");
        let lost: Vec<OpId> = grp
            .proposals
            .range(index..)
            .filter(|(_, (t, _))| *t < term)
            .map(|(_, (_, op))| *op)
            .collect();
        for op in lost {
            self.finish(op, Err(OpError::ProposalDropped));
        }
    }

    /// Ends the proposals of `g` the installed snapshot at `index` of term `term` contradicts:
    /// those up to `index` whose term is not the committed log's at their index, and those after it
    /// of an older term ([`MultiRaftCore::drop_proposals_after`]). Those whose entry the snapshot
    /// holds have no answer to give: they end at their deadline.
    fn drop_proposals_under_snapshot(&mut self, g: GroupId, index: u64, term: u64) {
        let grp = self.groups.get(&g).expect("group");
        let lost: Vec<OpId> = grp
            .proposals
            .range(..=index)
            .filter(|(i, (t, _))| grp.terms.term_of(**i).is_some_and(|c| c != *t))
            .map(|(_, (_, op))| *op)
            .collect();
        for op in lost {
            self.finish(op, Err(OpError::ProposalDropped));
        }
        self.drop_proposals_after(g, index + 1, term);
    }

    /// Keeps the entries of `g`'s log up to the installed snapshot's `index` whose term is not the
    /// committed log's term at their index, as the snapshot's terms give it: the store drops them
    /// when the snapshot compacts the log, and they were never committed. Those whose term
    /// matches are the committed entries. Entries above `index` stay in the log until a later
    /// leader's entries replace them ([`MultiRaftCore::note_overwritten`]).
    fn note_superseded(&mut self, g: GroupId, index: u64) {
        let log = self.store.group(g).expect("a group of this core");
        let last = log.last_index().min(index);
        // The entries a group with no other replica shed once applied keep no data and are no
        // longer given (`GroupLog::shed`): applied, they were committed and nothing supersedes
        // them. Asked for from the first index, the log refused, and the core panicked when such
        // a replica got a snapshot right after a node joined (`tests/split.rs`, one run in two).
        let from = log.first_index().max(log.shed_index() + 1);
        let old = log.entries(from, last + 1, u64::MAX).expect("the log's entries");
        let terms = &self.groups[&g].terms;
        let superseded = old.iter().filter(|o| {
            o.kind == WalKind::Normal
                && !o.data.is_empty()
                && terms.term_of(o.index).is_some_and(|t| t != o.term)
        });
        let superseded = superseded.cloned().collect();
        self.note_rolled(g, superseded);
    }

    /// Hands `entries` of `g` to [`MultiRaftCore::take_rolled_back`].
    fn note_rolled(&mut self, g: GroupId, entries: Vec<LogEntry>) {
        self.rolled_counts.0 += entries.len() as u64;
        self.rolled_back.extend(entries.into_iter().map(|o| (g, o)));
    }

    /// Persists a `Ready`'s entries and hard state; `after` leaves once they are durable. `false`
    /// if the store refused them (the group stops). `sync_commit`: the `Ready` applied a
    /// configuration change, and the commit that covers it is synced with it.
    fn persist(
        &mut self,
        g: GroupId,
        number: u64,
        entries: Vec<LogEntry>,
        hs: Option<teseladb_raftlog::HardState>,
        after: Vec<Message>,
        sync_commit: bool,
    ) -> bool {
        // Faulty variant (005 T033): the entries another leader's log replaces leave no record.
        #[cfg(not(teseladb_bug = "rollback_unrecorded"))]
        self.note_overwritten(g, &entries);
        #[cfg(teseladb_bug = "rollback_unrecorded")]
        let _unrecorded = (Self::note_overwritten, Self::note_rolled);
        // Raft keeps the commit index as volatile state: a hard state that only moves it stays in
        // the store's memory and goes to disk with the next batch that is synced, never with a
        // sync of its own (H-008 of the native tests: the next write waited for that sync, and
        // with the load spread over many ranges each commit took one). The term, the vote and the
        // entries are synced before anything that depends on them leaves.
        // The commit of a configuration change is the exception. A replica opens with the
        // configuration of its last snapshot and the changes up to the commit it has on disk:
        // with the commit of a change left in memory, a group that went quiet after it opened,
        // on every replica that restarted, with the configuration of before, and when that one
        // had no majority among them the group had no leader (005 FR-040).
        let on_disk = self.store.hard_state(g);
        let grp = self.groups.get_mut(&g).expect("group");
        let latest = grp.unwritten_hs.or(on_disk);
        let commit_only = !sync_commit
            && entries.is_empty()
            && hs.is_some_and(|h| latest.is_some_and(|d| d.term == h.term && d.vote == h.vote));
        // A batch with entries carries the commit left out of the log, and so does the batch of
        // a configuration change.
        let hs = match hs {
            None if !entries.is_empty() || sync_commit => grp.unwritten_hs,
            hs => hs,
        };
        let hs = match grp.commit_cap {
            Some(cap) => hs.map(|h| teseladb_raftlog::HardState { commit: h.commit.min(cap), ..h }),
            None => hs,
        };
        if commit_only {
            grp.unwritten_hs = hs;
            self.nothing_to_persist(g, number, after);
        } else if !entries.is_empty() || hs.is_some() {
            grp.unwritten_hs = None;
            let t = match self.store.append_raft(g, &entries, hs, Durability::Strict) {
                Ok(t) => t,
                // Disk full or store stopped: nothing is persisted or answered, and the group
                // stops before an answer that depends on these entries can leave. The reason
                // goes with it: the drivers' battery saw a range stop so (C#, 7-12-2026) with
                // nothing in the node's log to tell a full disk from entries that do not follow.
                Err(e) => {
                    let why = refused_why(&e, &entries, self.store.group(g));
                    self.stop(g, why);
                    return false;
                }
            };
            let grp = self.groups.get_mut(&g).expect("group");
            let log = self.store.group(g).expect("group");
            let last = log.last_index();
            let last_term = log.term(last).unwrap_or(0);
            grp.persisting.push_back((t, after));
            let since = self.now;
            self.waits.insert(t, Wait::Persist { group: g, number, last, last_term, since });
        } else {
            self.nothing_to_persist(g, number, after);
        }
        true
    }

    /// A `Ready` of `g` with nothing that has to be synced: its answers leave behind what is
    /// still being persisted, or now.
    fn nothing_to_persist(&mut self, g: GroupId, number: u64, after: Vec<Message>) {
        let grp = self.groups.get_mut(&g).expect("group");
        if let Some((_, queued)) = grp.persisting.back_mut() {
            // Answers that depend on what is still being persisted.
            queued.extend(after);
        } else {
            let log = self.store.group(g).expect("group");
            let last = log.last_index();
            let last_term = log.term(last).unwrap_or(0);
            grp.raw.on_persisted(number, last, last_term, &GroupStore::new(&self.store, g));
            self.outbox.extend(after.into_iter().map(|m| (g, m)));
        }
    }

    /// Applies a committed entry; `false` if the group stopped.
    fn apply(&mut self, g: GroupId, e: &Entry) -> bool {
        // Every mark the node receives moves its clock past it (005 FR-003); the faulty variant
        // `hlc_regress_restart` skips it.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        let clock = self.cfg.clock.0.clone();
        if self.cfg.observe {
            let crc = teseladb_hash::crc32c(&e.data);
            self.observations.push(Observation::Applied {
                group: g,
                index: e.index,
                term: e.term,
                crc,
            });
        }
        let grp = self.groups.get_mut(&g).expect("group");
        let op = match grp.proposals.get(&e.index) {
            Some(&(t, op)) if t == e.term => {
                grp.proposals.remove(&e.index);
                Some(op)
            }
            _ => None,
        };
        // Another leader's entry ended up at that index: the proposal there was lost, and so were
        // those after it of an older term.
        self.drop_proposals_after(g, e.index, e.term);
        let grp = self.groups.get_mut(&g).expect("group");
        if e.kind == EntryKind::ConfChange {
            // Raft applied the change when it handed the entry out.
            grp.sm.skip(e.index);
            if let Some(op) = op {
                let conf = grp.raw.conf().clone();
                self.finish(op, Ok(Done::ConfChanged(conf)));
            }
            return true;
        }
        if e.data.is_empty() {
            // The `Noop` of a new leader.
            grp.sm.skip(e.index);
            return true;
        }
        let applied = envelope::decode(&e.data)
            .map_err(|err| format!("entry {} could not be decoded: {err:?}", e.index))
            .and_then(|env| {
                grp.last_mark = grp.last_mark.max(env.ts);
                grp.marked = Some((e.index, env.ts));
                // An entry another node proposed carries that node's clock.
                #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
                match teseladb_hlc::node_of(env.ts) == clock.node() {
                    true => clock.update(env.ts),
                    false => clock.hear(env.ts),
                }
                let ctx = ApplyCtx { group: g, index: e.index, term: e.term, ts: env.ts };
                grp.sm.apply(env.payload, &ctx).map_err(|err| err.to_string())
            });
        match applied {
            Ok(out) => {
                if let Some(op) = op {
                    self.finish(op, Ok(Done::Applied(out)));
                }
                true
            }
            // An entry this version cannot apply: the group stops instead of guessing.
            Err(why) => {
                self.stop(g, why);
                false
            }
        }
    }

    /// Stops a group: no ticks, messages, proposals or reads until the node restarts. Why goes
    /// to [`Self::take_stops`], for the embedder's log.
    fn stop(&mut self, g: GroupId, why: String) {
        self.groups.get_mut(&g).expect("a group of this core").stopped = true;
        self.stops.push((g, why));
        self.fail_group(g, OpError::Unavailable);
    }

    /// The groups that stopped since the last call, with why each one did.
    pub fn take_stops(&mut self) -> Vec<(GroupId, String)> {
        std::mem::take(&mut self.stops)
    }

    fn end_sending(&mut self, g: GroupId, to: NodeId) {
        if let Some(s) = self.sending.get_mut(&g) {
            s.remove(&to);
        }
    }

    // ----- snapshots -----

    /// Takes a snapshot at the last applied entry (`index`, `term`) once enough entries were applied
    /// past the latest one; the store compacts the log when it is durable.
    /// The log learns what a state machine that holds it still needs (004 FR-011): before a
    /// snapshot, so that one never covers entries it has not made durable.
    fn declare_floor(&mut self, g: GroupId) {
        let grp = self.groups.get(&g).expect("group");
        let held = if S::HOLDS_LOG { grp.sm.release_floor() } else { None };
        // An export taken while the group runs needs the entries above its index (007 FR-011).
        let floor = match (held, grp.export_hold) {
            (Some(sm), Some(export)) => Some(sm.min(export)),
            (sm, export) => sm.or(export),
        };
        if S::HOLDS_LOG || grp.export_hold.is_some() {
            self.store.set_release_floor(g, ReleaseProvider::Lsm, floor);
        }
    }

    /// The snapshot is the state at `index`. A state machine that holds the log has that entry in
    /// memory still (under continuous writes the floor never reaches the entry just applied): the
    /// snapshot waits, taken at `index`, until the floor passes it, and no new one is taken
    /// meanwhile.
    /// A state machine's snapshot floor above the latest snapshot, waiting or saved, takes one
    /// now: the one that waits is replaced.
    fn maybe_snapshot(&mut self, g: GroupId, index: u64, term: u64) {
        self.save_pending_snapshot(g);
        let grp = self.groups.get_mut(&g).expect("group");
        let latest = grp.pending_snap.as_ref().map_or(grp.snap_state, |_| grp.pending_state);
        let below_floor = latest < grp.sm.snapshot_floor();
        let due = grp.pending_snap.is_none() && index >= grp.snap_index + self.cfg.snapshot_entries;
        if below_floor || due {
            self.take_snapshot(g, index, term);
        }
        if self.groups[&g].sm.wants_freeze() {
            self.freeze_with_snapshots(g);
        }
    }

    /// The storage under `g` filled what it freezes next (012 FR-042): before it does, each
    /// group of one replica that takes its snapshots there has its snapshot taken at its last
    /// applied entry. Everything those entries wrote is in what freezes or in a file already,
    /// so the flush of what freezes lets the snapshots be saved and the log let go of every
    /// entry that filled it. Taken at any other moment, a snapshot is of an entry in the middle
    /// of a memtable: saved by that memtable's flush, it leaves the entries after it in memory
    /// until the next one, a whole memtable of them (the one-node load held 666 MiB of entries
    /// against 265 MiB of memtables, run d32f of 002).
    ///
    /// A snapshot that already waits gives way to the new one only when nothing frozen before
    /// waits for its flush: both then wait for the same flush. With a flush behind, the one
    /// that waits may be that flush's, and stays, so that a core whose flushes lag still saves
    /// one for each.
    ///
    /// A group with more replicas keeps its snapshots where they were: letting its entries go
    /// sooner would send a snapshot to a replica a few seconds behind.
    ///
    /// Every such group that applied an entry since its last snapshot takes one, whatever
    /// `snapshot_entries` says: a group of the one-node load applies some 700 entries while a
    /// memtable fills, far from the 4,096 that ask for one, and with only the groups that were
    /// due taking theirs the log kept its entries as before (series s14 of 002). The save of a
    /// snapshot is maintenance of its core's log store, beside the batches of the log: the
    /// writes do not wait for it.
    fn freeze_with_snapshots(&mut self, g: GroupId) {
        let behind = self.groups[&g].sm.flushes_pending();
        let alone = |conf: &ConfState| conf.voters.len() == 1 && conf.learners.is_empty();
        let timed: Vec<GroupId> = self
            .groups
            .iter()
            .filter(|(_, grp)| {
                !grp.stopped && grp.sm.snapshots_at_freeze() && alone(grp.raw.conf())
            })
            .map(|(id, _)| *id)
            .collect();
        for id in timed {
            self.save_pending_snapshot(id);
            let grp = self.groups.get_mut(&id).expect("group");
            // The index `take_snapshot_now` takes the new one at.
            let applied = grp.sm.applied_index().min(grp.raw.applied());
            let waits_below = grp.pending_snap.as_ref().is_some_and(|(m, _)| m.index < applied);
            if !behind && waits_below && !grp.loading && grp.own.is_none() {
                grp.pending_snap = None;
            }
            self.take_snapshot_now(id);
        }
        self.groups.get_mut(&g).expect("group").sm.freeze();
    }

    /// A group whose latest snapshot is older than `snapshot_age` takes one if it applied entries
    /// since (001 FR-005): otherwise a group
    /// with little traffic holds the core's shared WAL from its oldest segment on. Without forcing
    /// a flush: a snapshot past the LSM's floor waits for it as any other does.
    fn snapshot_by_age(&mut self, g: GroupId, now: Nanos) {
        let grp = &self.groups[&g];
        if now.0 < grp.snap_at.0.saturating_add(self.cfg.snapshot_age.0) {
            return;
        }
        self.take_snapshot_now(g);
        self.groups.get_mut(&g).expect("group").snap_at = now;
    }

    /// Takes the snapshot of `g` at its applied entry `index` of term `term`.
    fn take_snapshot(&mut self, g: GroupId, index: u64, term: u64) {
        let grp = self.groups.get_mut(&g).expect("group");
        grp.snap_at = self.now;
        // The terms of the entries since the last snapshot join those below it; the log has them
        // all, since it is only compacted up to a snapshot.
        let mut terms = grp.terms.clone();
        let log = self.store.group(g).expect("group");
        terms.extend(index, |i| log.term(i).expect("an entry above the last snapshot"));
        let meta = SnapshotMeta { index, term, conf: encode_conf(grp.raw.conf()) };
        let data = wrap_snapshot(grp.last_mark.physical, &terms, &grp.sm.snapshot());
        grp.terms = terms;
        grp.pending_state = grp.sm.snapshot_state_index().max(index);
        grp.pending_snap = Some((meta, data));
        if self.floor_waits.contains(&g) {
            // A newer snapshot of a group waited for: what was flushed for the old one may not
            // reach it.
            self.floor_wait_mark += 1;
        }
        self.save_pending_snapshot(g);
    }

    /// Saves the snapshot of `g` that waits for the release floor once the floor reaches it; one
    /// that an installed snapshot passed is dropped.
    fn save_pending_snapshot(&mut self, g: GroupId) {
        let floor = self.store.release_floor_of(g);
        let grp = self.groups.get_mut(&g).expect("group");
        let Some((meta, _)) = &grp.pending_snap else { return };
        if meta.index > grp.snap_index && floor.is_some_and(|f| meta.index > f) {
            return;
        }
        let (meta, data) = grp.pending_snap.take().expect("checked");
        self.floor_waits.remove(&g);
        if meta.index <= grp.snap_index {
            return;
        }
        let index = meta.index;
        // Refused only if the store stopped or a newer one is being written: a later applied
        // entry takes another.
        if let Ok(t) = self.store.save_snapshot(g, meta, data) {
            grp.snap_index = index;
            grp.snap_state = grp.pending_state;
            self.waits.insert(t, Wait::Saved { group: g });
        }
    }

    /// Hands Raft the log floor, which an applied entry or a restored snapshot may have moved:
    /// the state machine's, or the index up to which the log shed its entries' data if that is
    /// higher. A replica below it is rebuilt by a snapshot past it.
    fn note_log_floor(&mut self, g: GroupId) {
        let shed = self.store.shed_index(g);
        let grp = self.groups.get_mut(&g).expect("group");
        grp.raw.set_log_floor(grp.sm.log_floor().max(shed));
    }

    /// Lets the log of `g` go of the data of the entries the group applied, while it has no
    /// other replica (012 FR-043). Such a group is its own leader and sends its entries to
    /// nobody; they stayed in memory until its next snapshot was saved, a second copy of what
    /// its memtable holds (269 to 467 MiB in the one-node load, series s15 of 002). The WAL
    /// keeps them on disk for a restart, and the log keeps their terms. An export taken while
    /// the group runs holds the entries past its start, which go with it.
    ///
    /// Once the group has another replica nothing more is shed, and what was shed past its
    /// latest snapshot asks for a snapshot now: the new replica is below the log floor until
    /// one past it is saved. A group whose state machine keeps its entries
    /// ([`StateMachine::sheds_applied`]) sheds nothing.
    fn shed_applied(&mut self, g: GroupId) {
        if !self.cfg.shed_applied {
            return;
        }
        let grp = &self.groups[&g];
        if !grp.sm.sheds_applied() {
            return;
        }
        let conf = grp.raw.conf();
        let alone = conf.voters.len() == 1 && conf.learners.is_empty();
        if !alone {
            if self.store.shed_index(g) > 0 {
                self.snapshot_now(g);
            }
            return;
        }
        if grp.stopped || grp.loading || grp.installing {
            return;
        }
        // Up to the entry Raft applied, never past it, as for a snapshot taken now: a state
        // machine that reports more as applied (reopened over storage that holds them) would
        // have the data of entries Raft has still to hand out shed, those written to the log
        // while the ones before them were applied, and the group would stop.
        let applied = grp.sm.applied_index().min(grp.raw.applied());
        let upto = applied.min(grp.export_hold.unwrap_or(u64::MAX));
        self.store.shed(g, upto);
    }

    /// Restores a group's state machine from a snapshot file; `false` if it stopped.
    fn restore(&mut self, g: GroupId, data: &[u8]) -> bool {
        let grp = self.groups.get_mut(&g).expect("a group of this core");
        let restored = unwrap_snapshot(data)
            .map_err(|e| format!("its snapshot could not be unwrapped: {e:?}"))
            .and_then(|(ms, terms, sm)| {
                grp.sm.restore(sm).map(|()| (ms, terms)).map_err(|e| format!("{e:?}"))
            });
        match restored {
            Ok((ms, terms)) => {
                grp.terms = terms;
                // The snapshot restored is the latest one (at open, or the one being installed).
                grp.snap_state = grp.sm.snapshot_state_index();
                grp.raw.set_log_floor(grp.sm.log_floor());
                // The snapshot keeps the milliseconds: the last mark of that millisecond bounds
                // every mark of the entries it covers.
                let bound = Hlc { physical: ms, logical: (1 << LOGICAL_BITS) - 1 };
                grp.last_mark = grp.last_mark.max(bound);
                self.cfg.clock.0.hear(bound);
                true
            }
            // A snapshot this version cannot restore: the group stops instead of guessing.
            Err(why) => {
                self.stop(g, why);
                false
            }
        }
    }

    /// The state machine of `g` is restored from its own snapshot: the entries held back go out.
    fn restored_own(&mut self, g: GroupId) {
        let grp = self.groups.get_mut(&g).expect("restored");
        grp.loading = false;
        grp.own_stale = false;
    }

    fn install(&mut self, g: GroupId, snap: Snapshot, d: Deferred) -> bool {
        // The leader's own copy may be one it once kept without its data: this replica's is not.
        let snap = match kept_without_data(&snap.data) {
            true => Snapshot { data: marked(&snap.data, false), ..snap },
            false => snap,
        };
        let grp = self.groups.get_mut(&g).expect("a group of this core");
        if let Ok((_, _, sm)) = unwrap_snapshot(&snap.data)
            && !grp.sm.has_data_for(sm)
        {
            // The data comes another way: nothing is applied until it is here.
            grp.installing = true;
            let wanted = grp.sm.data_index(sm, snap.meta.index);
            self.snapshot_data.push((g, wanted));
            grp.parked = Some((snap, d));
            return false;
        }
        if !self.restore(g, &snap.data) {
            let (node, total) = d.from;
            let ack = PeerFrame::SnapshotAck {
                group: g,
                index: snap.meta.index,
                offset: total,
                ok: false,
            };
            self.frames.push((node, ack));
            return false;
        }
        // The leader's snapshot replaces the own one whose data was missing.
        let grp = self.groups.get_mut(&g).expect("restored");
        (grp.own, grp.own_stale) = (None, false);
        self.save_installed(g, snap, d)
    }

    /// Makes the snapshot Raft took durable, with the rest of its `Ready`: its state machine is
    /// restored, or it is held as the replica's own snapshot without its data.
    fn save_installed(&mut self, g: GroupId, snap: Snapshot, mut d: Deferred) -> bool {
        d.index = snap.meta.index;
        // Faulty variant (005 T033): the entries the snapshot contradicts leave no record.
        #[cfg(not(teseladb_bug = "rollback_unrecorded"))]
        self.note_superseded(g, d.index);
        #[cfg(teseladb_bug = "rollback_unrecorded")]
        let _unrecorded = Self::note_superseded;
        self.drop_proposals_under_snapshot(g, snap.meta.index, snap.meta.term);
        let meta = SnapshotMeta {
            index: snap.meta.index,
            term: snap.meta.term,
            conf: encode_conf(&snap.meta.conf),
        };
        // The restored state machine may hold the log differently now (005: an ingested range
        // has nothing in memory): the log learns it before the snapshot is saved. It has the data
        // of the whole snapshot (`has_data_for`), so nothing up to the snapshot's index is held
        // back, whatever entries below it it still keeps in memory: a range applies again after
        // a restart the entries its LSM had already flushed, and its floor counts them.
        if S::HOLDS_LOG {
            let floor = self.groups.get(&g).expect("group").sm.release_floor();
            let floor = floor.map(|f| f.max(d.index));
            self.store.set_release_floor(g, ReleaseProvider::Lsm, floor);
        }
        let Ok(t) = self.store.save_snapshot(g, meta, snap.data) else {
            self.stop(g, "its snapshot could not be saved".to_owned());
            return false;
        };
        let grp = self.groups.get_mut(&g).expect("group");
        grp.installing = true;
        grp.snap_index = d.index;
        self.waits.insert(t, Wait::Install { group: g, deferred: Box::new(d) });
        true
    }

    /// The data the parked snapshot of `g` needed is now here (one from the leader, or its own
    /// after a restart): it is installed or restored, or asked for again if it is still missing.
    pub fn snapshot_data_ready(&mut self, g: GroupId, now: Nanos) {
        self.now = now;
        let Some(grp) = self.groups.get_mut(&g) else { return };
        if let Some((snap, d)) = grp.parked.take() {
            grp.installing = false;
            self.install(g, snap, d);
            return;
        }
        let Some((index, data)) = grp.own.take() else { return };
        if self.missing_data(g, &data) {
            let wanted = self.data_index(g, &data, index);
            self.snapshot_data.push((g, wanted));
            self.groups.get_mut(&g).expect("checked").own = Some((index, data));
        } else if self.restore(g, &data) {
            self.restored_own(g);
            self.drive(g);
        }
    }

    /// The state machine's part of the snapshot of `g` that waits for its data
    /// (`Actions::snapshot_data`), if one does.
    pub fn awaited_snapshot(&self, g: GroupId) -> Option<&[u8]> {
        let data = self.awaited_bytes(g)?;
        unwrap_snapshot(data).ok().map(|(_, _, sm)| sm)
    }

    /// Whether `g` waits for the data of a snapshot, without decoding it: the layer above asks it
    /// of its groups at every step, and decoding the snapshot's term runs each time, one per
    /// leader the group had, held the cores of a node whose ranges changed leaders often for
    /// hundreds of milliseconds at a time. A parked snapshot was decoded when it came, and the
    /// replica's own one is a parked one or one this node wrote, so this is
    /// [`MultiRaftCore::awaited_snapshot`]`.is_some()`.
    pub fn awaits_snapshot(&self, g: GroupId) -> bool {
        self.awaited_bytes(g).is_some()
    }

    /// The stored bytes of the snapshot `g` waits for: the parked one, or its own.
    fn awaited_bytes(&self, g: GroupId) -> Option<&[u8]> {
        let grp = self.groups.get(&g)?;
        let parked = grp.parked.as_ref().map(|(snap, _)| &snap.data[..]);
        parked.or_else(|| grp.own.as_ref().map(|(_, data)| &data[..]))
    }

    /// The layer above learnt that no replica will serve the data of the snapshot `g` waits for
    /// (007: the range split past it, or its data would land over another range of the core): the
    /// replica keeps it as its own snapshot without its data, and asks the leader for its newest
    /// snapshot (index 0) with each round of entries; it installs that one even below its commit
    /// index. Meanwhile it votes, appends and commits, but applies nothing and does not campaign:
    /// a leader that can only send a snapshot from before a split gets the vote it needs to commit
    /// that split, and then sends the snapshot it takes once it applies it (D-067).
    pub fn reject_awaited(&mut self, g: GroupId) {
        let Some(grp) = self.groups.get_mut(&g) else { return };
        // A parked snapshot whose data will not come is kept as the replica's own snapshot
        // without its data: durable, with the rest of its `Ready`, so that the replica votes,
        // appends and commits again while it waits, and asks the leader for a newer one with each
        // round of entries (007 T016). Parked, it answered nothing, and a leader that needs its
        // vote to commit past the snapshot (the split that would make a newer one) never got it.
        if let Some((snap, d)) = grp.parked.take() {
            // Durable with its mark: a restart does not take it for a snapshot with its data.
            let snap = Snapshot { data: marked(&snap.data, true), ..snap };
            grp.own = Some((snap.meta.index, snap.data.clone()));
            grp.sync_awaiting();
            if !self.save_installed(g, snap, d) {
                return;
            }
        }
        // Its own snapshot: it asks the leader for its snapshot, now and with each round of the
        // leader's entries (007 T016).
        let Some(grp) = self.groups.get_mut(&g).filter(|grp| grp.own.is_some()) else { return };
        grp.own_stale = true;
        // The leader it last heard of may have lost the leadership while it waited: every voter
        // hears it, and only the leader acts on it.
        let me = self.cfg.node_id;
        let to: BTreeSet<NodeId> =
            grp.raw.conf().voters.iter().copied().filter(|n| *n != me).collect();
        for node in to {
            let ack = PeerFrame::SnapshotAck { group: g, index: 0, offset: 0, ok: false };
            self.frames.push((node, ack));
        }
    }

    /// The index the data of snapshot `data` of `g`, taken at `index`, reaches
    /// ([`StateMachine::data_index`]).
    fn data_index(&self, g: GroupId, data: &[u8], index: u64) -> u64 {
        let grp = self.groups.get(&g).expect("a group of this core");
        unwrap_snapshot(data).map_or(index, |(_, _, sm)| grp.sm.data_index(sm, index))
    }

    /// Whether the state machine of `g` lacks the data of snapshot `data`.
    fn missing_data(&self, g: GroupId, data: &[u8]) -> bool {
        let grp = self.groups.get(&g).expect("a group of this core");
        unwrap_snapshot(data).is_ok_and(|(_, _, sm)| !grp.sm.has_data_for(sm))
    }

    /// Raft asked to send a snapshot to `to`: its file is read and sent in chunks.
    /// `false` if the snapshot is below the state machine's floor or not on the disk yet: it is
    /// not sent, and Raft asks again until the newer one, taken when the floor passed it, is
    /// saved.
    fn start_snapshot_send(&mut self, g: GroupId, to: NodeId) -> bool {
        let grp = self.groups.get_mut(&g).expect("a group of this core");
        // Raft asks for one once the log was compacted, which needs one, or for a follower below
        // the log floor, whose snapshot past it may still be on its way to the disk.
        let loaded = if grp.snap_state < grp.sm.snapshot_floor() {
            None
        } else {
            self.store.load_snapshot(g)
        };
        let Some((_, token)) = loaded else {
            grp.raw.report_snapshot(to, false);
            self.refused.insert((g, to));
            return false;
        };
        self.loads.insert(token, Load::Send { group: g, to });
        self.sending.entry(g).or_default().insert(to, (self.now, 0));
        true
    }

    // ----- state -----

    /// `provider` still needs the log of `g` above `floor` (`None`: nothing held back): the log
    /// keeps those entries and periodic snapshots stay at or below the floor (004 FR-011).
    pub fn set_release_floor(&mut self, g: GroupId, provider: ReleaseProvider, floor: Option<u64>) {
        self.store.set_release_floor(g, provider, floor);
    }

    /// Reads of group `g` this core answered `(with the lease, with ReadIndex)` (005 FR-022).
    pub fn read_counts(&self, g: GroupId) -> Option<(u64, u64)> {
        self.groups.get(&g).map(|grp| grp.read_counts)
    }

    /// This node's clock minus the median clock of the voters it heard in the last second, if it
    /// heard any (005 FR-006, FR-022).
    pub fn clock_offset(&self, now: Nanos) -> Option<i64> {
        self.clock_rule.offset(now)
    }

    /// Wakes group `g` from quiescence when this replica leads it: a quiescent leader holds no
    /// lease, so the reads served on other threads with it (005 FR-028) would go back to the core.
    /// `true` if it was quiescent.
    pub fn wake_leader(&mut self, g: GroupId) -> bool {
        let Some(grp) = self.groups.get_mut(&g) else { return false };
        let view = GroupStore::new(&self.store, g);
        if !grp.raw.is_quiesced() || grp.raw.status(&view).role != Role::Leader {
            return false;
        }
        grp.raw.wake(&view);
        self.drive(g);
        true
    }

    /// Whether group `g` is quiescent: idle, its leader sends no heartbeats.
    pub fn is_quiesced(&self, g: GroupId) -> bool {
        self.groups.get(&g).is_some_and(|grp| grp.raw.is_quiesced())
    }

    /// Whether a snapshot a replica waits for is held back by the release floor (a state machine
    /// that holds the log, its memtable not flushed yet): the layer above flushes now rather than
    /// when the core is next idle, since the replica may be what the group needs to commit.
    pub fn snapshot_awaits_flush(&self) -> bool {
        self.floor_waits
            .iter()
            .any(|g| self.groups.get(g).is_some_and(|grp| grp.pending_snap.is_some()))
    }

    /// The snapshots a replica or the layer above waits for that the release floor holds back
    /// ([`MultiRaftCore::snapshot_awaits_flush`]), each with the index it was taken at: the
    /// layer above flushes for them only when what is not flushed yet reaches down to one.
    pub fn snapshots_awaiting_flush(&self) -> impl Iterator<Item = (GroupId, u64)> + '_ {
        self.floor_waits.iter().filter_map(|g| {
            let waits = self.groups.get(g)?.pending_snap.as_ref()?;
            Some((*g, waits.0.index))
        })
    }

    /// While [`MultiRaftCore::snapshot_awaits_flush`], a mark that changes each time a snapshot
    /// begins to wait: the layer above flushes once per mark, so a snapshot that starts waiting
    /// while an earlier one still waits gets its own flush (on a busy core, the one flush owed for
    /// the earlier one may not reach it, and the core is never idle long enough).
    pub fn snapshot_flush_mark(&self) -> Option<u64> {
        self.snapshot_awaits_flush().then_some(self.floor_wait_mark)
    }

    /// Whether this replica leads `g` and has committed and applied the first entry of its term
    /// ([`RawNode::leader_ready`]): its commit index covers every entry committed before.
    pub fn leader_ready(&self, g: GroupId) -> bool {
        self.groups.get(&g).is_some_and(|grp| !grp.stopped && grp.raw.leader_ready())
    }

    /// As leader of `g`, the send time of the latest heartbeat round of its term a majority of
    /// the voters acknowledged ([`RawNode::quorum_heard_at`]): no later leader of `g` was elected
    /// before it. `None` if it does not lead `g` or no round of its term was acknowledged yet.
    pub fn quorum_heard_at(&self, g: GroupId) -> Option<Nanos> {
        let grp = self.groups.get(&g).filter(|grp| !grp.stopped)?;
        let raft = grp.raw.quorum_heard_at();
        // A round its sole voter answered, while it still leads alone in that term.
        let alone = grp.alone_heard.filter(|(term, _)| self.leads_alone(g, grp, *term));
        raft.max(alone.map(|(_, at)| at))
    }

    /// Whether group `g` (`grp`) is led by this replica, its only voter, in term `term`.
    fn leads_alone(&self, g: GroupId, grp: &Group<S>, term: u64) -> bool {
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        st.role == Role::Leader
            && st.hard_state.term == term
            && grp.raw.conf().voters == [self.cfg.node_id]
    }

    /// As leader of `g`, sends a heartbeat round now (waking `g` if it is quiet): once a majority
    /// answers it, [`MultiRaftCore::quorum_heard_at`] reaches the time it left.
    pub fn send_confirm_round(&mut self, g: GroupId, now: Nanos) {
        self.now = now;
        // Alone in its group the leader is the majority: the round is answered as it leaves,
        // and the quiet group is not woken for it (013 FR-012, H-039).
        if let Some(grp) = self.groups.get(&g).filter(|grp| !grp.stopped && !grp.installing) {
            let term = grp.raw.status(&GroupStore::new(&self.store, g)).hard_state.term;
            if self.leads_alone(g, grp, term) {
                let at = grp.alone_heard.map_or(now, |(_, at)| at.max(now));
                self.groups.get_mut(&g).expect("just read").alone_heard = Some((term, at));
                return;
            }
        }
        let Ok(grp) = usable(&mut self.groups, g) else { return };
        if grp.installing {
            return;
        }
        grp.raw.send_confirm_round(&GroupStore::new(&self.store, g), now);
        self.drive(g);
    }

    /// The number of this core in its node.
    pub fn core_index(&self) -> u16 {
        self.cfg.core
    }

    /// What the core holds of `g` that decides whether it applies its committed entries, in words
    /// for a trace: stopped, loading or installing a snapshot, a snapshot parked or its own one
    /// waiting for data, the commit cap, and Raft's handed and allowed indexes for application.
    pub fn apply_state(&self, g: GroupId) -> Option<String> {
        let grp = self.groups.get(&g)?;
        let (handed, upto) = grp.raw.apply_progress();
        Some(format!(
            "stopped {} loading {} installing {} parked {:?} own {:?} own_stale {} commit_cap {:?} \
             handed_apply {handed} apply_upto {upto} has_ready {} rollback_pending {}",
            grp.stopped,
            grp.loading,
            grp.installing,
            grp.parked.as_ref().map(|(s, _)| s.meta.index),
            grp.own.as_ref().map(|(i, _)| *i),
            grp.own_stale,
            grp.commit_cap,
            grp.raw.has_ready(),
            self.rollback_pending(),
        ))
    }

    /// Raft status of a group.
    pub fn status(&self, g: GroupId) -> Option<Status> {
        self.groups.get(&g).map(|grp| grp.raw.status(&GroupStore::new(&self.store, g)))
    }

    /// The last index of the log of `g`, without building its [`Status`], which allocates the
    /// progress of every peer: what a caller that runs on every poll asks (025 FR-084).
    pub fn last_index(&self, g: GroupId) -> Option<u64> {
        self.groups.get(&g).map(|grp| grp.raw.last_index(&GroupStore::new(&self.store, g)))
    }

    /// The cluster time at which this replica won the term of `g` it leads, for a state machine
    /// with a read cache: the node's clock went then to it plus
    /// [`StateMachine::read_cache_margin_ms`] (005 FR-005). `None` if it does not lead `g`.
    pub fn lease_mark(&self, g: GroupId) -> Option<Hlc> {
        let grp = self.groups.get(&g)?;
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        grp.lease_mark
            .filter(|(term, _)| st.role == Role::Leader && *term == st.hard_state.term)
            .map(|(_, lease)| lease)
    }

    /// As leader of `g`, closes mark `c` (007 FR-012): the layer above writes nothing more at `c`
    /// or below, and every write at or below it was proposed already. The heartbeats of this term
    /// carry `c` with the last index of the log now. `false` if this replica does not lead `g` or
    /// its lease ran out.
    pub fn set_closed(&mut self, g: GroupId, c: Hlc) -> bool {
        let Some(grp) = self.groups.get_mut(&g) else { return false };
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        // Only within its lease: a follower elects another leader only once it ran out, and that
        // one writes above its own clock, past what this one closed (plan «Marcas cerradas»).
        if st.role != Role::Leader || !grp.raw.can_lease_read(self.now) {
            return false;
        }
        grp.closed_out = Some((st.hard_state.term, c, st.last_index));
        true
    }

    /// The highest mark a leader of `g` closed that this replica heard, with the index up to which
    /// it has to apply to read at it (007 FR-012). A closed mark holds for good: no leader of a
    /// later term writes at or below it either.
    /// `None` while the replica waits for a snapshot's data: its state machine is behind the
    /// log Raft holds, and it serves no read until the data is here (D-067).
    pub fn closed(&self, g: GroupId) -> Option<(Hlc, u64)> {
        let grp = self.groups.get(&g)?;
        if grp.parked.is_some() || grp.own.is_some() {
            return None;
        }
        grp.closed_in
    }

    /// Takes the closed marks of the heartbeats `beats`.
    fn hear_closed(&mut self, beats: &[GroupHeartbeat]) {
        for b in beats {
            let (Some((c, index)), Some(grp)) = (b.closed, self.groups.get_mut(&b.group)) else {
                continue;
            };
            if grp.closed_in.is_none_or(|(known, _)| known < c) {
                grp.closed_in = Some((c, index));
            }
        }
    }

    /// The term of entry `index` of `g` once it is on this node's disk (005 FR-036): from the log,
    /// or below its snapshot from the terms the snapshot carries. `None` if `g` is unknown or the
    /// entry is not on disk.
    pub fn durable_term(&self, g: GroupId, index: u64) -> Option<u64> {
        let grp = self.groups.get(&g)?;
        let store = GroupStore::new(&self.store, g);
        if index == 0 || index > grp.raw.status(&store).persisted {
            return None;
        }
        store.term(index).ok().or_else(|| grp.terms.term_of(index))
    }

    /// The index of the last entry `g` applied and the terms of its log up to it, as runs
    /// `(first index, term)`: what a range merged away keeps of its log for the barriers that
    /// still name its entries (005 FR-036). `None` if `g` is unknown or its terms have a gap.
    pub fn applied_terms(&self, g: GroupId) -> Option<(u64, Vec<(u64, u64)>)> {
        let grp = self.groups.get(&g)?;
        let applied = grp.sm.applied_index();
        let log = self.store.group(g)?;
        if grp.terms.upto() < log.snapshot_index || applied > log.last_index() {
            return None;
        }
        let mut terms = grp.terms.clone();
        let gap = std::cell::Cell::new(false);
        terms.extend(applied, |i| {
            log.term(i).unwrap_or_else(|| {
                gap.set(true);
                0
            })
        });
        (!gap.get()).then(|| (applied, terms.runs().to_vec()))
    }

    /// Index of the last snapshot of a group (0: none, its log starts at its first entry).
    pub fn snapshot_index(&self, g: GroupId) -> Option<u64> {
        self.groups.get(&g).map(|grp| grp.snap_index)
    }

    /// Data entered `g`'s state machine without an entry (018: a restore's ingest): `enter`
    /// records it there, Raft takes the state machine's new log floor, and a snapshot past it is
    /// taken now (see [`MultiRaftCore::snapshot_now`]). `false` if `g` is unknown or no snapshot
    /// was taken.
    pub fn data_entered(&mut self, g: GroupId, enter: impl FnOnce(&mut S)) -> bool {
        let Some(grp) = self.groups.get_mut(&g) else { return false };
        enter(&mut grp.sm);
        self.snapshot_now(g)
    }

    /// Takes a snapshot of `g` at its last applied entry now, however few entries passed since
    /// the last one (007: a range born from a split compacts its log at once, so that a replica
    /// added later receives the data the split left in the core's LSM as a snapshot and never the
    /// log from its first entry, which does not have it). It is saved like any other, once the
    /// release floor passes it. While the floor holds back the snapshot that waits, this one or
    /// one the core took before, a flush is owed ([`MultiRaftCore::snapshot_awaits_flush`]):
    /// whoever asks waits for it (a split or a replica change of the range, a replica that needs
    /// it), and a busy core is never idle long enough to flush by itself. `false` if `g` is
    /// unknown, applied nothing past its last snapshot, or a snapshot is already waiting.
    pub fn snapshot_now(&mut self, g: GroupId) -> bool {
        let taken = self.take_snapshot_now(g);
        if self.groups.get(&g).is_some_and(|grp| grp.pending_snap.is_some())
            && self.floor_waits.insert(g)
        {
            self.floor_wait_mark += 1;
        }
        taken
    }

    fn take_snapshot_now(&mut self, g: GroupId) -> bool {
        let Some(grp) = self.groups.get_mut(&g) else { return false };
        // An ingest just before may have raised it (018).
        grp.raw.set_log_floor(grp.sm.log_floor());
        self.save_pending_snapshot_if_any(g);
        let grp = &self.groups[&g];
        // At the entry Raft applied, never past it: a state machine reopened over storage that
        // already holds later entries (a range over an LSM flushed past the snapshot Raft restarts
        // from) reports those as applied, and a snapshot there lets the log go of entries Raft
        // has still to hand out. Raft then finds them compacted, hands out nothing more, and the
        // group commits without applying (seed 574 of `range-docs`: Raft at 5, the range at 6,
        // a snapshot at 6 by age, and the leader applied nothing for the five seconds after the
        // heal). The state past the index goes with the snapshot as `snapshot_state_index` says.
        let index = grp.sm.applied_index().min(grp.raw.applied());
        // A stopped group applies nothing more, and its terms may stop below its log (one stopped
        // because the leader's snapshot it restored could not be saved): the node's log pressure
        // still asks it for one, since it holds its WAL segment for good. Nor while a leader's
        // snapshot is on its way in (taken by Raft, parked for its data or being saved): Raft
        // counts its index as applied, and one taken there made the leader's no longer newer than
        // the latest, so that it could not be saved and the group stopped.
        if grp.stopped
            || grp.installing
            || grp.parked.is_some()
            || grp.raw.has_snapshot_to_apply()
            || grp.pending_snap.is_some()
            || index <= grp.snap_index
            || grp.loading
            || grp.own.is_some()
        {
            return false;
        }
        let Ok(term) = GroupStore::new(&self.store, g).term(index) else { return false };
        self.take_snapshot(g, index, term);
        true
    }

    fn save_pending_snapshot_if_any(&mut self, g: GroupId) {
        if self.groups.contains_key(&g) {
            self.save_pending_snapshot(g);
        }
    }

    /// The state machine of a group.
    pub fn state_machine(&self, g: GroupId) -> Option<&S> {
        self.groups.get(&g).map(|grp| &grp.sm)
    }

    /// Configuration of a group.
    pub fn conf(&self, g: GroupId) -> Option<&ConfState> {
        self.groups.get(&g).map(|grp| grp.raw.conf())
    }

    /// Whether a group stopped (the log refused a write, or an entry or snapshot could not be
    /// applied): only a restart brings it back.
    pub fn has_stopped_group(&self) -> bool {
        self.groups.values().any(|g| g.stopped)
    }

    /// The clock part of a tick (H-044): the time and the wall clock read now, checked for a jump
    /// (005 FR-007), the HLC raised to the highest time read in margin and the lease's clock. A
    /// core that wakes from rest runs it before its work instead of a whole tick, so that every
    /// mark still comes from a wall clock read and checked in that instant, and the groups' duties
    /// wait for the next tick.
    pub fn on_wake(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        self.wall_ms = wall_ms;
        self.clock_rule.tick(now, wall_ms);
        // The HLC is not below the highest time the node read while in margin (005 FR-005,
        // FR-006), so the bound on disk covers that time across a restart: a node whose wall
        // clock went back waits to pass it also after a restart.
        self.cfg.clock.0.update(Hlc { physical: self.clock_rule.peak_ms(), logical: 0 });
        self.say_clock(now);
        self.apply_clock_rule(now);
        self.keep_lease_clock();
    }

    /// Leaves what the rule says of the wall clock where the node's other threads find it (005 FR-006).
    fn say_clock(&self, now: Nanos) {
        let others = self.groups.values().any(|g| g.raw.conf().voters.len() > 1);
        let says = self.clock_rule.says(now, others);
        self.cfg.clock.0.say(self.cfg.core, says, now, self.wall_ms);
    }

    /// The node's clock.
    pub fn node_clock(&self) -> &crate::NodeClock {
        &self.cfg.clock
    }

    /// The wall clock read at the start of a turn with work (005 FR-032): what the turn stamps,
    /// and what it compares the marks of its reads with, comes from this reading and not from
    /// the last tick's, up to a tick old. The marks of a node come from an HLC that its other
    /// threads move with the wall clock they read; a read at one of them waited here for the
    /// core's next tick. The rule checks the reading as a tick does, so a jump is seen at once
    /// (FR-007); the groups follow a verdict that changed, and the rest of their duties and the
    /// lease's clock wait for the tick.
    pub fn on_clock(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        // The log store counts the waits of its batches from its own clock (012 FR-015):
        // without the turn's reading it kept that of its last poll, a turn earlier.
        self.store.on_tick(now);
        let was = self.clock_rule.in_margin(now);
        self.wall_ms = wall_ms;
        self.clock_rule.tick(now, wall_ms);
        self.cfg.clock.0.update(Hlc { physical: self.clock_rule.peak_ms(), logical: 0 });
        if self.clock_rule.in_margin(now) != was {
            self.say_clock(now);
            self.apply_clock_rule(now);
        }
    }

    /// Whether every group of the core is quiescent or stopped: nothing moves until something
    /// arrives (H-037).
    pub fn all_quiesced(&self) -> bool {
        self.groups.values().all(|grp| grp.stopped || grp.raw.is_quiesced())
    }

    /// Groups with a state machine.
    pub fn group_ids(&self) -> Vec<GroupId> {
        self.groups.keys().copied().collect()
    }

    /// The core's log.
    pub fn store(&self) -> &CoreStore {
        &self.store
    }
}
