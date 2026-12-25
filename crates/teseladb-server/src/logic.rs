//! The logic of a core over the I/O runtime (001 FR-018, 005 FR-015 and FR-016, 007 FR-003): a
//! [`MultiRaftCore`] whose core 0 holds Group 0 and whose every core holds the data ranges Group 0
//! places on it ([`DataCore`]); core 0 hands them Group 0's ranges and publishes the routing
//! table the client workers read. The founder proposes `Bootstrap`; Group 0's leader takes the joins (`AddNode`,
//! then `AddLearner`) and promotes a learner to voter once it has caught up, up to
//! [`GROUP0_MAX_VOTERS`]. A node whose name or addresses changed updates them with `SetNodeAddrs`
//! (FR-023), and every node records its start with `NodeBoot`, forwarding them to the leader
//! when it does not lead. Group 0's leader creates the data range (`CreateRange`) and, every
//! [`BALANCE_EVERY`], runs the balancer, whose replica changes the range's leader carries out.
//!
//! The core's disk operations, the log's, the rollback files', the LSM's and the snapshot
//! transfers', go to one disk thread whose results come back in submission order: a queue
//! remembers whose each one is. The entries of a range this replica drops in a rollback go to
//! the rollback files ([`RollbackWriter`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;
use teseladb_io::engine::answer::Sender;

use teseladb_io::engine::SendError;
use teseladb_io::engine::{CoreInput, CoreLogic, CoreSender, LinkDown};
use teseladb_io::handshake::JoinRequest;
use teseladb_io::peer::{JoinAccepted, PeerMsg};
use teseladb_io::service::ServiceClass;
use teseladb_io::{IoClass, answered_apart};
use teseladb_meta::balancer::{BALANCE_EVERY, Decision, View, plan};
use teseladb_meta::bootstrap::{
    create_data_range, create_sql_range, data_range, needs_data_range, needs_sql_range,
};
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState};
use teseladb_meta::group0::{GROUP0, Group0Result, Group0Sm, RangeDesc};
use teseladb_meta::liveness::{DEAD_AFTER, DEAD_AFTER_SETTING, dead_after};
use teseladb_meta::meta2::Meta2Command;
use teseladb_multiraft::{Done, MultiRaftCore, OpError, OpId, PeerFrame, route_stray};
use teseladb_raft::{ConfChange, ConfChangeKind, Role};
use teseladb_raftlog::{IoDone, IoOp};
use teseladb_range::host::RangeError;
use teseladb_range::rollback::rollback_files;
use teseladb_stages::Stage;
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};
use teseladb_wire::commands::Shared;
use teseladb_wire::commands::session::{KillScope, kill_local};

use crate::authz_lease::{AuthGate, AuthLeaseDriver};
use crate::catalog_ops::{CatalogAnswer, CatalogOps, CatalogReq, CatalogSender};
use crate::clustertime_keys::KeyDriver;
use crate::coresm::{CoreOutput, CoreSm, Group0Holder};
use crate::data::{DataCore, DataReq, DataSender, Fold, IoOwner, RemoteTarget};
use crate::data_wire::RemoteReq;
use crate::forward::{Fetch, FetchReply, GATE_BEHIND, GATE_HELD, Request};
use crate::frames::{from_wire, to_wire};
use crate::liveness::{LivenessDriver, NodeRoles, SharedLoads, core_load};
use crate::node::FOUNDER;
use crate::ranges::Ranges;
use crate::relocations::RelocateMsg;
use crate::rollback::RollbackWriter;
use crate::rollback::reference_layout;
use crate::routes::SharedRoutes;
use crate::sessions_ops::{AnswersSender, KillSender, NodeQueries, SessionOps};
use teseladb_meta::drain::DrainError;
use teseladb_meta::liveness::NODE_HEARTBEAT;

use crate::client_listener::NodePresence;
use teseladb_meta::security::{Expect, Principal, SecurityOp};

/// Time between two proposals of the `root` user while the cluster has none (013).
const ROOT_RETRY: Nanos = Nanos::from_millis(2_000);
/// How soon the balancer looks again after a round that saw a replica change in progress.
const SETTLE_CHECK: Nanos = Nanos::from_millis(100);

/// Whose a disk operation in flight is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IoSlot {
    /// The log's.
    Log,
    /// The rollback files'.
    Rollback,
    /// The data range's (its LSM or its transfers).
    Data(IoOwner),
    /// The data range's background work: the LSM's flushes and compactions and the core
    /// changes (012 FR-028).
    Background(IoOwner),
}

impl IoSlot {
    /// The class of the executor's queue its operations go to (012 FR-023): the log's and the
    /// rollback's, which a write waits for, apart from the data's.
    fn class(&self) -> IoClass {
        match self {
            IoSlot::Log | IoSlot::Rollback => IoClass::Log,
            IoSlot::Data(_) => IoClass::Data,
            IoSlot::Background(_) => IoClass::Background,
        }
    }
}

/// Group 0 voters at most; the other nodes stay learners.
pub const GROUP0_MAX_VOTERS: usize = 5;
/// The states a node's `topologyVersion` counter tells apart (active, draining, removed); the
/// presentation's changes count in multiples of it.
const TOPOLOGY_STATES: i64 = 3;

/// Passes over the reads at the end of a turn: a pass can answer reads that register more; what
/// is left goes at the next turn.
const READ_ROUND_PASSES: usize = 4;

/// Certificate fingerprint of a node in `--insecure` mode: derived from its inter-node address, so
/// that joining again from the same address gives back the same node.
pub fn insecure_fingerprint(peer_addr: &str) -> [u8; 32] {
    teseladb_hash::sha256(peer_addr.as_bytes())
}

/// What a core's copy of Group 0 shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group0View {
    /// The cluster exists (`Bootstrap` applied).
    pub bootstrapped: bool,
    /// Cluster identifier.
    pub cluster_id: [u8; 16],
    /// Role of this replica (`None` if this core has no Group 0).
    pub role: Option<Role>,
    /// Known leader (0 = none).
    pub leader: NodeId,
    /// Voters.
    pub voters: Vec<NodeId>,
    /// Learners.
    pub learners: Vec<NodeId>,
    /// Nodes of the cluster.
    pub nodes: Vec<NodeId>,
    /// The state of each node of the cluster, removed ones too.
    pub node_states: Vec<(NodeId, NodeState)>,
    /// Group 0 has this node's current name and addresses (always true without them).
    pub addrs_current: bool,
    /// Group 0's descriptor of the data range, once created (005 FR-016).
    pub data_range: Option<RangeDesc>,
    /// The `root` user this node creates on a secure cluster's first start is not in Group 0
    /// yet: a client that logs in with its credentials would fail (013).
    pub root_pending: bool,
    /// The nodes Group 0 holds as non-voting and not removed (025 FR-080).
    pub non_voting: Vec<NodeId>,
    /// The models of Group 0's catalog of embedding models (026 FR-011).
    pub embedding_models: usize,
}

impl Group0View {
    /// The node serves clients: the cluster exists, Group 0 has this node's addresses and the
    /// `root` user this node creates, if any.
    pub fn ready(&self) -> bool {
        self.bootstrapped && self.addrs_current && !self.root_pending
    }
}

/// Messages a core takes from the rest of the process.
#[derive(Debug)]
pub enum NodeMsg {
    /// A node asks to join the cluster (core 0, which holds Group 0).
    Join(JoinRequest, Sender<Result<JoinAccepted, String>>),
    /// This core's view of Group 0.
    View(Sender<Group0View>),
    /// The Group 0 command that drains (`true`) or removes a node, from core 0's Group 0 (007
    /// FR-015); the port proposes it. `None`: this core has no Group 0.
    Drain(NodeId, bool, Sender<Option<Result<Group0Command, DrainError>>>),
    /// A request of the node's handle for a data range (on the range's core).
    Data(DataReq, DataSender),
    /// A [`NodeMsg::Data`] of a SQL statement that already runs, a read of one of its fragments: the core serves it
    /// whatever its queue wait (012 FR-029), as the statement was admitted and spent CPU already; refusing its reads
    /// for the queue it fills itself failed the whole statement once their retries reached its deadline.
    AdmittedData(DataReq, DataSender),
    /// A request for a range of this core that node `.0` forwarded as its request `.1`, put in
    /// the core's own mailbox when its frame was read, so the frames of Raft and of heartbeats read
    /// with it go first and it takes its service class like the node's own (012 FR-030).
    Forwarded((NodeId, u64), GroupId, RemoteReq),
    /// A [`NodeMsg::Forwarded`] that core `.3` of the node received for a range this core runs
    /// (007 FR-011: the range moved between cores): the answer goes back through that core
    /// ([`NodeMsg::FetchAnswer`]), whose connection the asker waits on.
    Relayed((NodeId, u64), GroupId, RemoteReq, u16),
    /// The mailboxes of the node's cores, in core order (sent once at start).
    Cores(Vec<CoreSender<NodeMsg>>),
    /// Group 0's ranges, from core 0 to the other cores.
    Ranges(Ranges),
    /// The nodes Group 0 holds as non-voting, from core 0 to the other cores, which give them to
    /// every group as permanent learners (025 FR-080).
    PermanentLearners(Vec<NodeId>),
    /// A Group 0 command of a range's core for core 0 (`ReplicasSettled`, `SplitRange`,
    /// `CompleteSplit`).
    Group0(Group0Command),
    /// The inter-node addresses of the cluster's nodes, from core 0 to the cores without Group 0.
    Peers(BTreeMap<NodeId, String>),
    /// A catalog request of the node's handle (core 0, 006 FR-027).
    Catalog(CatalogReq, CatalogSender),
    /// Sessions to kill on the other nodes (core 0, 006 FR-016).
    KillSessions(KillScope, KillSender),
    /// Whether every other node not removed applies write gates `want`; one that cannot be
    /// reached does not count (core 0, 007 FR-029).
    GateEverywhere(teseladb_wire::commands::write_block::WriteGate, KillSender),
    /// The operations in progress on every other node, each node's answer (core 0, 010
    /// FR-016).
    CurrentOps(AnswersSender),
    /// A request of the HTTP port for node `.0`, which opened its cursor or session (core 0,
    /// 019 FR-008): its answer, or none when the node cannot be reached.
    ForwardHttp(NodeId, Vec<u8>, AnswersSender),
    /// The other nodes of the cluster, those that do not answer too (core 0).
    OtherNodes(Sender<Vec<NodeId>>),
    /// A question about the relational sessions of node `.0` (core 0, 036 FR-009): its answer, or none when the node
    /// cannot be reached.
    AskRel(NodeId, Vec<u8>, AnswersSender),
    /// The answer to the request node `.0` forwarded as its request `.1`, of the HTTP port or of the relational sessions
    /// (core 0).
    HttpAnswer(NodeId, u64, Vec<u8>),
    /// A core change between two cores of the node (007 FR-011).
    Relocate(RelocateMsg),
    /// `compact` (DV-017): the core compacts its LSM and answers the bytes of files it freed.
    Compact(Sender<u64>),
    /// `compact` with `dryRun` (DV-017): the core answers the bytes of the files its LSM no longer
    /// uses that stay on disk, without compacting.
    CompactEstimate(Sender<u64>),
    /// A frame another core of the node received for a range this core runs (007 FR-011: the
    /// range moved between cores), with the node that sent it.
    Stray(NodeId, PeerFrame),
    /// The leader of a range told another core of the node that this node left the range (007
    /// FR-041): the core that has a replica of it lets go of it.
    RangeRetire(GroupId),
    /// A request of node `.0.0` (its number `.0.1`) for a piece of the export of a range this
    /// core runs, which core `.2` of the node received without running it (007 FR-011): the
    /// answers go back through that core ([`NodeMsg::FetchAnswer`]).
    FetchFor((NodeId, u64), Fetch, u16),
    /// The answer to request `.0.1` of node `.0.0` that this core received and another core of
    /// the node served: this core sends it on its connection.
    FetchAnswer((NodeId, u64), Bytes),
    /// A client worker served reads of this range of this core on its own thread (005 FR-028).
    OutsideReads(GroupId),
    /// A frame of the native SQL for node `.0` (025 FR-046): the core writes it on its connection.
    SqlOut(NodeId, PeerMsg),
}

/// What answers an HTTP request another node forwards to this node's port: the node that sent
/// it, its request number and the request (019 FR-008). Core 0 calls it on its shard; it starts
/// the answer and returns at once.
pub type HttpForwardAnswer = Box<dyn Fn(NodeId, u64, Vec<u8>) + Send + Sync>;

/// Where the node's HTTP port, once it runs, takes the requests other nodes forward (019 FR-008);
/// until then core 0 answers them empty.
#[derive(Default)]
pub struct HttpForwardSlot {
    answer: std::sync::OnceLock<HttpForwardAnswer>,
}

impl std::fmt::Debug for HttpForwardSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpForwardSlot").field("set", &self.answer.get().is_some()).finish()
    }
}

impl HttpForwardSlot {
    /// Sets what answers, once; `false` if it was already set.
    pub fn set(&self, answer: HttpForwardAnswer) -> bool {
        self.answer.set(answer).is_ok()
    }

    /// Hands `body` from `from` to the port; `false` while no port takes them.
    pub fn hand(&self, from: NodeId, req: u64, body: Vec<u8>) -> bool {
        let Some(answer) = self.answer.get() else { return false };
        answer(from, req, body);
        true
    }
}

/// The slot core 0 hands the forwarded HTTP requests to.
pub type HttpForwards = std::sync::Arc<HttpForwardSlot>;

/// Step of a join waiting for an operation.
#[derive(Debug)]
enum JoinStep {
    /// Waiting for `AddNode`.
    AddNode,
    /// Waiting for the `AddLearner` of this node.
    Learner(NodeId),
}

type JoinReply = Sender<Result<JoinAccepted, String>>;

/// What Group 0's ranges were built from: the index Group 0 had applied, and each `Meta2` range's
/// group, applied index and seed.
type RangesStamp = (u64, Vec<(GroupId, u64, bool)>);

/// Logic of one core.
pub struct NodeLogic {
    core: MultiRaftCore<CoreSm>,
    /// Pending `Bootstrap` of the founder: the cluster and the first node.
    founder: Option<([u8; 16], NodeAddrs)>,
    bootstrap: Option<OpId>,
    /// This node and its current name and addresses (core 0).
    me: Option<(NodeId, NodeAddrs)>,
    /// Pending `SetNodeAddrs`, proposed or forwarded.
    addr_update: Option<OpId>,
    /// Without a known leader, `SetNodeAddrs` goes to Group 0's voters in turn: the next one.
    addr_probe: usize,
    joins: BTreeMap<OpId, (JoinStep, JoinReply)>,
    promoting: Option<OpId>,
    outbound: Vec<(NodeId, PeerMsg)>,
    /// The peers this core held silent at its last tick ([`MultiRaftCore::silent_peers`]): one that turns silent counts
    /// as lost for the native SQL (025 FR-025).
    sql_silent: BTreeSet<NodeId>,
    /// Node heartbeats and clock reports (core 0).
    liveness: LivenessDriver,
    /// The authorization lease and fence (core 0, 013).
    authz: AuthLeaseDriver,
    /// The `root` user to create while the cluster has none, and when to try next (core 0, 013).
    root_user: Option<(Vec<u8>, Nanos)>,
    /// The `$clusterTime` signing keys (core 0 of a node with authentication, 013).
    clustertime_keys: Option<KeyDriver>,
    now: Nanos,
    /// Wall clock at the last tick (Unix ms).
    wall_ms: u64,
    /// The data ranges of this core.
    data: Option<DataCore>,
    /// Whose each disk operation in flight is.
    /// Who issued each disk operation in flight, in order; a sync of a log batch keeps its
    /// operation, since it may end after later operations (012 FR-014).
    io: VecDeque<(IoSlot, Option<IoOp>)>,
    /// Rollback files being written.
    rollback: RollbackWriter,
    /// The node's cores (empty until [`NodeMsg::Cores`]).
    cores: Vec<CoreSender<NodeMsg>>,
    /// This start's `boot_epoch` (core 0), recorded in Group 0 with `NodeBoot`.
    boot_epoch: Option<u32>,
    boot_op: Option<OpId>,
    /// The tags this node started with (`--tags`, core 0), recorded with `SetNodeTags` (007
    /// FR-013).
    tags: Vec<(String, String)>,
    tags_op: Option<OpId>,
    /// `--non-voting` and Group 0 has not applied this node's `SetNodeVoting` yet (core 0, 025
    /// FR-080): its `NodeBoot` waits for it.
    non_voting_pending: bool,
    voting_op: Option<OpId>,
    /// `--wait-for-restore` (core 0, 039 FR-006).
    wait_for_restore: bool,
    /// The permanent learners last given to this node's cores (core 0).
    sent_learners: Option<Vec<NodeId>>,
    /// The Group 0 index at which the permanent learners last went to every core: a tick at the same index does not
    /// list them again (025 FR-084).
    learners_at: Option<u64>,
    /// The record of this node's versions in Group 0 (007 FR-027), in flight.
    versions_op: Option<OpId>,
    /// This node's versions record (its key and value), built at the first tick that knows the node.
    versions_record: Option<(Vec<u8>, Vec<u8>)>,
    /// Whether the record says the node holds or writes column pieces (025 FR-056): it is built
    /// again only when that changes.
    versions_pieces: bool,
    /// This node's archive (025 FR-060, FR-066): `--archive-url`, encryption at rest and the PKI;
    /// its versions say so.
    archive: crate::node_versions::ArchiveFlags,
    /// What this node announces of its inference (026 `data-model.md` §12): it goes to Group 0 with `SetNodeInference`
    /// while Group 0 holds something else, and with its joins.
    inference: teseladb_meta::embedding_models::NodeInference,
    /// The announcement of the inference in Group 0, in flight.
    inference_op: Option<OpId>,
    /// The built-in models of this binary, with the fields of their files' descriptors: Group 0's leader registers
    /// each once every node announces it (026 FR-012).
    builtins: Vec<teseladb_meta::embedding_models::ModelEntry>,
    /// The registration of a built-in model, in flight.
    builtin_op: Option<OpId>,
    /// The nodes' tags last published for the client workers.
    sent_tags: Option<crate::routes::NodeTags>,
    /// The Group 0 index at which the cluster's flags of the archive and the SQL (025) were last published: they
    /// depend on Group 0's state alone, so a tick at the same index computes none of them (FR-084).
    flags_at: Option<u64>,
    /// The tenants' states last published for the client workers (007 FR-034), and the index of
    /// Group 0 they were read at: they are read again only after Group 0 applies something.
    sent_tenants: Option<(u64, crate::routes::TenantStates)>,
    create_op: Option<OpId>,
    balance_op: Option<OpId>,
    /// The balancer's orders Group 0 refused in a row, for the node's log (007 FR-010).
    balance_refusals: crate::balancer_refusals::Refusals,
    /// Group 0's automatic reassignment of the designated primary in flight (018 FR-007).
    reassign_op: Option<OpId>,
    balance_at: Nanos,
    /// The nodes the balancer last saw, with their state and whether they started: a change runs
    /// it before its next round.
    balanced_nodes: Vec<(NodeId, NodeState, bool)>,
    /// When the balancer looks again after a round that saw a replica change in progress.
    settle_check_at: Option<Nanos>,
    /// When the balancer last looked.
    balance_round: Nanos,
    /// Group 0 commands of the range's core, proposed or forwarded.
    group0_ops: BTreeSet<OpId>,
    /// Group 0's ranges last given to the cores (core 0).
    sent_ranges: Option<Ranges>,
    /// The index Group 0 had applied, and each `Meta2` range's, when `sent_ranges` was built.
    ranges_stamp: Option<RangesStamp>,
    /// The catalog last published in the routes (H-017).
    published_catalog: Option<Arc<teseladb_meta::catalog::Catalog>>,
    /// The Group 0 index at which the settings were last looked at, and the settings published.
    published_settings: (u64, Option<Arc<crate::routes::Settings>>),
    /// The Group 0 index of the indexes it published for the threads, and the copy (009 FR-021).
    published_indexes: (u64, Option<Arc<teseladb_meta::indexes::Indexes>>),
    /// The routing table the client workers read (core 0 writes it).
    routes: Option<SharedRoutes>,
    /// The nodes' inter-node addresses: given to the other cores by core 0, which has them in
    /// Group 0.
    peers: BTreeMap<NodeId, String>,
    /// Catalog requests in flight (core 0).
    catalog: CatalogOps,
    /// Kills of sessions sent to the other nodes (core 0).
    kills: SessionOps,
    /// Questions to the other nodes about the write gates they apply (core 0, 007 FR-029).
    gates: SessionOps,
    /// Questions to the other nodes about their operations in progress (core 0, 010 FR-016).
    op_lists: NodeQueries,
    /// The node's cursors and sessions, where the other nodes' kills land (core 0).
    sessions: Option<Arc<Shared>>,
    /// This core's index and where it publishes its load for core 0's heartbeat (007 FR-010).
    loads: Option<(usize, Arc<SharedLoads>)>,
    /// Where it publishes the roles the node logs (H-039).
    roles: Option<Arc<NodeRoles>>,
    /// Whether this core held the data range at its last publication.
    held_data: bool,
    /// When this core next publishes its load in `loads`.
    load_next: Nanos,
    /// Where core 0 tells the clients' port the node's state in Group 0 (007 FR-015).
    presence: Option<Arc<NodePresence>>,
    /// Where core 0 hands the HTTP requests other nodes forward to the node's HTTP port.
    http_forwards: Option<HttpForwards>,
    /// What answers the questions of other nodes about the relational sessions (036 FR-009).
    rel_forwards: Option<HttpForwards>,
    /// The duties of core 0 for the `Meta2` ranges (007 FR-014).
    meta2: crate::meta2_ops::Meta2Ops,
    /// The node's time zone, where the balancer reads its window (core 0, 007 FR-017).
    zone: Option<teseladb_tz::Zone>,
}

impl NodeLogic {
    /// Logic over `core`; `founder` is set on core 0 of the node that creates the cluster, and `me`
    /// on core 0 of every node.
    pub fn new(
        core: MultiRaftCore<CoreSm>,
        founder: Option<([u8; 16], NodeAddrs)>,
        me: Option<(NodeId, NodeAddrs)>,
    ) -> NodeLogic {
        let mut core = core;
        // The ReadIndex reads of a whole turn of the loop share one heartbeat round per range
        // (005 FR-009): `take_outbound`, at the end of the turn, sends it.
        core.hold_read_rounds(true);
        NodeLogic {
            core,
            founder,
            bootstrap: None,
            me,
            addr_update: None,
            addr_probe: 0,
            joins: BTreeMap::new(),
            promoting: None,
            outbound: Vec::new(),
            sql_silent: BTreeSet::new(),
            liveness: LivenessDriver::default(),
            authz: AuthLeaseDriver::default(),
            root_user: None,
            clustertime_keys: None,
            now: Nanos::ZERO,
            wall_ms: 0,
            data: None,
            io: VecDeque::new(),
            rollback: RollbackWriter::default(),
            cores: Vec::new(),
            boot_epoch: None,
            boot_op: None,
            tags: Vec::new(),
            tags_op: None,
            non_voting_pending: false,
            voting_op: None,
            wait_for_restore: false,
            sent_learners: None,
            learners_at: None,
            versions_op: None,
            versions_record: None,
            versions_pieces: false,
            archive: crate::node_versions::ArchiveFlags::default(),
            inference: crate::node_versions::inference(
                &[],
                crate::cli::EmbedOpts::default().model_memory_bytes,
            ),
            inference_op: None,
            builtins: Vec::new(),
            builtin_op: None,
            sent_tags: None,
            flags_at: None,
            sent_tenants: None,
            create_op: None,
            balance_op: None,
            balance_refusals: crate::balancer_refusals::Refusals::default(),
            reassign_op: None,
            balance_at: Nanos::ZERO,
            balanced_nodes: Vec::new(),
            settle_check_at: None,
            balance_round: Nanos::ZERO,
            meta2: crate::meta2_ops::Meta2Ops::default(),
            zone: None,
            group0_ops: BTreeSet::new(),
            sent_ranges: None,
            ranges_stamp: None,
            published_catalog: None,
            published_settings: (0, None),
            published_indexes: (0, None),
            routes: None,
            peers: BTreeMap::new(),
            catalog: CatalogOps::default(),
            kills: SessionOps::default(),
            gates: SessionOps::default(),
            op_lists: NodeQueries::default(),
            sessions: None,
            loads: None,
            roles: None,
            held_data: false,
            load_next: Nanos::ZERO,
            presence: None,
            http_forwards: None,
            rel_forwards: None,
        }
    }

    /// Core 0 publishes the node's state in Group 0 for the clients' port.
    pub fn with_presence(self, presence: Arc<NodePresence>) -> NodeLogic {
        NodeLogic { presence: Some(presence), ..self }
    }

    /// Where core 0 hands the HTTP requests other nodes forward (019 FR-008).
    pub fn with_http_forwards(self, forwards: HttpForwards) -> NodeLogic {
        NodeLogic { http_forwards: Some(forwards), ..self }
    }

    /// Hands the questions about the relational sessions to `forwards` (036 FR-009).
    pub fn with_rel_forwards(self, forwards: HttpForwards) -> NodeLogic {
        NodeLogic { rel_forwards: Some(forwards), ..self }
    }

    /// The node's `topologyVersion` counter, and whether it drained (it holds nothing and was
    /// asked to drain, or it is removed): then its clients' port closes (007 FR-015).
    fn publish_presence(&self) {
        let (Some(presence), Some((me, _)), Some(sm)) = (&self.presence, &self.me, self.group0())
        else {
            return;
        };
        let Some(state) = sm.nodes.get(me).map(|n| n.state) else { return };
        let voters = self.core.conf(GROUP0).map(|c| c.voters.clone()).unwrap_or_default();
        // A node that left Group 0 may never learn it: the port closes once its data is gone.
        let closed = match state {
            NodeState::Active => false,
            NodeState::Draining => teseladb_meta::drain::progress(sm, &voters, *me).replicas == 0,
            NodeState::Removed => true,
        };
        // Each change of the presentation raises its term or its `setVersion`, and each change of
        // a member's hold its version, all of which only grow: the counter grows with them and wakes the waiting `hello`s (018 FR-015).
        let shown = crate::config_db::presentation(sm);
        let version = shown.as_ref().map_or(0, |p| p.term.saturating_add(p.set_version));
        // A member that enters or leaves maintenance mode changes its `hello` too.
        let held: i64 = crate::config_db::holds(sm).iter().map(|(_, h)| h.version).sum();
        let version = version.saturating_add(held);
        let counter = teseladb_meta::drain::topology_counter(state)
            .saturating_add(version.saturating_mul(TOPOLOGY_STATES));
        if shown.is_some() {
            presence.set_replica(crate::config_db::replica_member(sm, *me));
            presence.set_replica_port(crate::config_db::replica_port_member(sm, *me));
        }
        presence.set(counter, closed);
    }

    /// Core `core` publishes its load in `loads` at every tick; core 0 sends the node's.
    pub fn with_loads(self, core: u16, loads: Arc<SharedLoads>) -> NodeLogic {
        NodeLogic { loads: Some((usize::from(core), loads)), ..self }
    }

    /// Publishes in `roles` what the node logs of its roles (H-039).
    pub fn with_roles(self, roles: Arc<NodeRoles>) -> NodeLogic {
        NodeLogic { roles: Some(roles), ..self }
    }

    /// Core 0's place in Group 0 and this core's role in the data range, if it holds it.
    fn publish_roles(&mut self) {
        let Some(roles) = self.roles.clone() else { return };
        if let Some((me, _)) = &self.me {
            let voter = self.core.conf(GROUP0).is_some_and(|c| c.voters.contains(me));
            let leader = self.core.status(GROUP0).map_or(NodeId(0), |s| s.leader);
            roles.publish_group0(voter, leader);
        }
        let data = teseladb_meta::bootstrap::DATA_RANGE;
        match self.core.status(data) {
            Some(st) => {
                roles.publish_data(Some(st.role), st.hard_state.term);
                self.held_data = true;
            }
            // The replica left this core: no replica, as the node used to log it.
            None if std::mem::take(&mut self.held_data) => roles.publish_data(None, 0),
            None => {}
        }
    }

    /// Publishes this core's load once per [`NODE_HEARTBEAT`] and, when core 0's heartbeat is due
    /// (`due`), returns the node's: the sum of the cores and the space of the disk. Each tick
    /// used to do both on every core, a `statvfs` and a walk of every group per tick and core
    /// (measured on 10-11-2026: 7 % of a core with the node idle), for a load read every 500 ms.
    fn node_load(&mut self, now: Nanos, due: bool) -> teseladb_meta::liveness::NodeLoad {
        let publish = self.loads.is_some() && now >= self.load_next;
        if !publish && !due {
            return teseladb_meta::liveness::NodeLoad::default();
        }
        let ops = self.data.as_ref().map_or(0, |d| d.ops(&self.core));
        let mine = core_load(&self.core, ops);
        match &self.loads {
            Some((core, loads)) => {
                if publish {
                    self.load_next = now + NODE_HEARTBEAT;
                    loads.publish(*core, mine);
                    let pieces = self.data.as_ref().map_or(0, DataCore::column_pieces_left);
                    loads.publish_pieces(*core, pieces);
                }
                if due { loads.node() } else { teseladb_meta::liveness::NodeLoad::default() }
            }
            None => mine,
        }
    }

    /// The node's cursors and sessions, for the kills other nodes send (core 0).
    pub fn with_sessions(self, sessions: Arc<Shared>) -> NodeLogic {
        NodeLogic { sessions: Some(sessions), ..self }
    }

    /// Sends the sessions of `scope` to every other node of the cluster (an operation, to its
    /// node); `reply` learns when all answered.
    fn kill_sessions(&mut self, scope: KillScope, reply: KillSender) {
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        // An operation goes to its node alone.
        let only = match &scope {
            KillScope::Op { node, .. } => Some(NodeId(*node)),
            KillScope::All | KillScope::Sessions(_) => None,
        };
        let body = Request::KillSessions(scope).encode();
        // A removed node holds no sessions and may answer nothing: as `currentOp`, the kill goes
        // to the nodes Group 0 has not removed.
        let others: Vec<NodeId> =
            self.live_others(me).into_iter().filter(|n| only.is_none_or(|o| o == *n)).collect();
        let ops = others
            .into_iter()
            .map(|to| self.core.forward(to, Bytes::from_vec(body.clone()), self.now))
            .collect();
        self.kills.start(ops, reply);
    }

    /// The nodes of Group 0 other than `me` that it has not removed: those a question or a kill
    /// for every node goes to.
    fn live_others(&self, me: NodeId) -> Vec<NodeId> {
        self.group0().map_or_else(Vec::new, |sm| {
            sm.nodes
                .values()
                .filter(|n| n.id != me && n.state != NodeState::Removed)
                .map(|n| n.id)
                .collect()
        })
    }

    /// Asks every other node for its operations in progress (010 FR-016).
    fn current_ops(&mut self, reply: AnswersSender) {
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let body = Request::CurrentOps.encode();
        let ops = self
            .live_others(me)
            .into_iter()
            .map(|to| self.core.forward(to, Bytes::from_vec(body.clone()), self.now))
            .collect();
        self.op_lists.start(ops, reply);
    }

    /// The node's operations in progress as `currentOp` describes them, in the answer to
    /// [`Request::CurrentOps`]: a document whose `ops` holds them.
    fn own_operations(&self) -> Vec<u8> {
        let (node, host) = self.me.as_ref().map_or((0, String::new()), |(id, a)| {
            (id.0, String::from_utf8_lossy(&a.native_addr).into_owned())
        });
        let ops: Vec<teseladb_bson::Value> = self.sessions.as_ref().map_or_else(Vec::new, |s| {
            teseladb_wire::commands::admin::node_operations(s, node, &host, crate::clock::wall_ms())
                .into_iter()
                .map(teseladb_bson::Value::Document)
                .collect()
        });
        teseladb_bson::Document::new()
            .with("ops", teseladb_bson::Value::Array(ops))
            .to_bytes()
            .unwrap_or_default()
    }

    /// Asks every other node not removed whether it applies write gates `want` (007 FR-029).
    fn gate_everywhere(
        &mut self,
        want: teseladb_wire::commands::write_block::WriteGate,
        reply: KillSender,
    ) {
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let body = Request::Gate(want).encode();
        let ops = self
            .live_others(me)
            .into_iter()
            .map(|to| self.core.forward(to, Bytes::from_vec(body.clone()), self.now))
            .collect();
        self.gates.start(ops, reply);
    }

    /// This core holds data ranges.
    pub fn with_data(self, data: DataCore) -> NodeLogic {
        NodeLogic { data: Some(data), ..self }
    }

    /// Core 0 writes the routing table the client workers read.
    pub fn with_routes(self, routes: SharedRoutes) -> NodeLogic {
        NodeLogic { routes: Some(routes), ..self }
    }

    /// This node started with `boot_epoch` (core 0): Group 0 records it (`NodeBoot`), which makes
    /// the node eligible for replicas.
    pub fn with_boot_epoch(self, boot_epoch: u32) -> NodeLogic {
        NodeLogic { boot_epoch: Some(boot_epoch), ..self }
    }

    /// This node started with `tags`, sorted by name (core 0): Group 0 records them
    /// (`SetNodeTags`), and reads with a `readPreference` match them (007 FR-013).
    pub fn with_tags(self, tags: Vec<(String, String)>) -> NodeLogic {
        NodeLogic { tags, ..self }
    }

    /// This node started with `--archive-url` (core 0): the versions it records in Group 0 say
    /// so, and a rule of the cold tier waits until every node's do (025 FR-060).
    pub fn with_archive(self, archive: crate::node_versions::ArchiveFlags) -> NodeLogic {
        NodeLogic { archive, ..self }
    }

    /// What this node announces of its inference (core 0, 026 FR-012, FR-017): in Group 0 and with its joins.
    pub fn with_inference(
        self,
        inference: teseladb_meta::embedding_models::NodeInference,
    ) -> NodeLogic {
        NodeLogic { inference, ..self }
    }

    /// The built-in models of this binary (core 0, 026 FR-012): as Group 0's leader, the node registers each once
    /// every node announces it.
    pub fn with_builtins(
        self,
        builtins: Vec<teseladb_meta::embedding_models::ModelEntry>,
    ) -> NodeLogic {
        NodeLogic { builtins, ..self }
    }

    /// This node started with `--non-voting` (core 0): it records `SetNodeVoting { voting:
    /// false }` in Group 0 before its start (025 FR-080).
    pub fn with_non_voting(self, non_voting: bool) -> NodeLogic {
        NodeLogic { non_voting_pending: non_voting, ..self }
    }

    /// This node started with `--wait-for-restore` (core 0): the cluster it founds waits for a backup.
    pub fn with_wait_for_restore(self, wait_for_restore: bool) -> NodeLogic {
        NodeLogic { wait_for_restore, ..self }
    }

    /// The node's time zone (core 0), where the balancer reads the window of `config.settings`
    /// (007 FR-017).
    pub fn with_zone(self, zone: Option<teseladb_tz::Zone>) -> NodeLogic {
        NodeLogic { zone, ..self }
    }

    /// Core 0 creates user `doc` (the BSON of `admin.system.users`) while the cluster has no
    /// user: the `root` of the first start (013 FR-004).
    pub fn with_root_user(self, doc: Vec<u8>) -> NodeLogic {
        NodeLogic { root_user: Some((doc, Nanos::ZERO)), ..self }
    }

    /// Proposes the `root` user while Group 0 is bootstrapped and has no user; a proposal that
    /// fails or races with another node's is tried again after [`ROOT_RETRY`].
    fn create_root(&mut self) {
        let Some((doc, at)) = &self.root_user else { return };
        let Some(sm) = self.group0() else { return };
        if !sm.bootstrapped() {
            return;
        }
        if !sm.security.list(Principal::User, None).is_empty() {
            self.root_user = None;
            return;
        }
        if self.now < *at {
            return;
        }
        let Ok(op) = SecurityOp::put(Principal::User, Expect::Absent, doc.clone()) else {
            self.root_user = None;
            return;
        };
        self.root_user = Some((doc.clone(), self.now + ROOT_RETRY));
        let (tx, _rx) = teseladb_io::engine::answer::channel();
        self.catalog_change(Group0Command::Security(vec![op]).encode(), tx);
    }

    /// Core 0 publishes the `$clusterTime` signing keys with `keys` and, while it leads Group 0,
    /// makes and drops them (013 FR-014).
    pub fn with_clustertime_keys(self, keys: KeyDriver) -> NodeLogic {
        NodeLogic { clustertime_keys: Some(keys), ..self }
    }

    /// Publishes Group 0's signing keys when they changed and, on its leader, proposes the keys
    /// due and the drops of the old ones; Group 0 takes a key only on the state it was made on,
    /// so a lost race is made again at the next look.
    fn clustertime_keys(&mut self) {
        let Some(mut driver) = self.clustertime_keys.take() else { return };
        let leads = self.is_leader();
        let (now, wall_ms) = (self.now, self.wall_ms);
        let mut proposals = Vec::new();
        if let Some(sm) = self.group0().filter(|sm| sm.bootstrapped()) {
            let unopened = driver.publish(&sm.clustertime_keys);
            if unopened > 0 {
                // TeselaDB's own line: it has no identifier of the reference server.
                crate::log::defer(crate::log::Pending {
                    id: 0,
                    msg: "$clusterTime signing keys that this node's master key does not open"
                        .to_owned(),
                    attr: format!("{{\"keys\":{unopened}}}"),
                });
            }
            if leads {
                proposals = driver.propose(&sm.clustertime_keys, now, wall_ms);
            }
        }
        for cmd in proposals {
            // A proposal that fails is made again at the next look.
            let _ = self.core.propose(GROUP0, &cmd.encode(), now);
        }
        self.clustertime_keys = Some(driver);
    }

    /// Core 0 publishes the node's authorization lease in `gate` for its client workers (013).
    pub fn with_auth_gate(self, gate: Arc<AuthGate>) -> NodeLogic {
        NodeLogic { authz: AuthLeaseDriver::with_gate(gate), ..self }
    }

    /// Group 0's state, on the core that holds it.
    fn group0(&self) -> Option<&Group0Sm> {
        self.core.state_machine(GROUP0).and_then(Group0Holder::group0)
    }

    /// This core's view of Group 0.
    pub fn view(&self) -> Group0View {
        let Some(sm) = self.group0() else { return Group0View::default() };
        let status = self.core.status(GROUP0);
        let conf = self.core.conf(GROUP0);
        Group0View {
            bootstrapped: sm.bootstrapped(),
            cluster_id: sm.cluster_id,
            role: status.as_ref().map(|s| s.role),
            leader: status.map_or(NodeId(0), |s| s.leader),
            voters: conf.map(|c| c.voters.clone()).unwrap_or_default(),
            learners: conf.map(|c| c.learners.clone()).unwrap_or_default(),
            nodes: sm.nodes.keys().copied().collect(),
            node_states: sm.nodes.iter().map(|(id, info)| (*id, info.state)).collect(),
            addrs_current: self.addrs_current(),
            data_range: data_range(sm).cloned(),
            root_pending: self.root_user.is_some(),
            non_voting: sm.permanent_learners(),
            embedding_models: sm.embedding_models.models.len(),
        }
    }

    /// Whether Group 0 has this node's current name and addresses (true without `me`).
    fn addrs_current(&self) -> bool {
        let Some((id, mine)) = &self.me else { return true };
        let Some(n) = self.group0().and_then(|sm| sm.nodes.get(id)) else {
            return false;
        };
        let a = &n.addrs;
        (&a.name, &a.peer_addr, &a.http_addr, &a.native_addr)
            == (&mine.name, &mine.peer_addr, &mine.http_addr, &mine.native_addr)
    }

    /// Proposes this node's `SetNodeAddrs` when Group 0 has other ones, or forwards it to the
    /// leader; one at a time, tried again on the next tick if it did not take. Without a known
    /// leader it goes to the voters in turn: a node back on another port that cannot be reached
    /// (a learner does not campaign) dials them, and the leader learns its port from the
    /// connection.
    fn update_addrs(&mut self) {
        let Some((id, mine)) = &self.me else { return };
        let known = self.group0().is_some_and(|sm| sm.nodes.contains_key(id));
        if self.addr_update.is_some() || !known || self.addrs_current() {
            return;
        }
        let cmd = Group0Command::SetNodeAddrs { node: *id, addrs: mine.clone() };
        self.addr_update = self.send_group0(cmd);
    }

    /// Proposes `cmd` on Group 0's leader, or forwards it there; without a known leader it goes to
    /// the voters in turn.
    fn send_group0(&mut self, cmd: Group0Command) -> Option<OpId> {
        // After the handoff, an order on a descriptor goes to the `Meta2` range that holds it.
        if let Some(g) = crate::meta2_ops::Meta2Ops::holder(&self.core, &cmd) {
            return self.send_meta2(g, Meta2Command::Descriptor(cmd));
        }
        if self.is_leader() {
            return self.core.propose(GROUP0, &cmd.encode(), self.now).ok();
        }
        let leader = self.core.status(GROUP0).map_or(NodeId(0), |s| s.leader);
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let to = if leader != NodeId(0) { Some(leader) } else { self.next_voter(me) };
        let body = Bytes::from_vec(Request::Group0(cmd).encode());
        to.map(|to| self.core.forward(to, body, self.now))
    }

    /// Sends `cmd` to the leader of `Meta2` range `g`: proposed here if this node leads it,
    /// forwarded to its leader or, without a known one, to a voter.
    fn send_meta2(&mut self, g: GroupId, cmd: Meta2Command) -> Option<OpId> {
        let status = self.core.status(g)?;
        if status.role == Role::Leader {
            return self.core.propose(g, &cmd.encode(), self.now).ok();
        }
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let voter = self.core.conf(g).and_then(|c| c.voters.iter().copied().find(|v| *v != me));
        let to = Some(status.leader).filter(|l| *l != NodeId(0) && *l != me).or(voter)?;
        let body = Request::Meta2 { group: g, entry: cmd.encode() }.encode();
        Some(self.core.forward(to, Bytes::from_vec(body), self.now))
    }

    /// The duties of core 0 for the `Meta2` ranges: their replicas, seeds, `Meta2Seeded`, cluster
    /// facts and the handoff (007 FR-014).
    fn meta2_step(&mut self) {
        if self.me.is_none() {
            return;
        }
        self.meta2.open(&mut self.core);
        for send in self.meta2.step(&mut self.core, self.now) {
            let op = match send {
                crate::meta2_ops::Send::Group0(cmd) => self.send_group0(cmd),
                crate::meta2_ops::Send::Meta2(g, cmd) => self.send_meta2(g, cmd),
            };
            if let Some(op) = op {
                self.group0_ops.insert(op);
            }
        }
    }

    /// Records this start in Group 0 (`NodeBoot`) once Group 0 knows the node; one at a time.
    fn announce_boot(&mut self) {
        // A non-voting node records its start only once Group 0 holds it as non-voting, so the
        // leader never promotes it in between (`node_voting`).
        if self.non_voting_pending {
            return;
        }
        let (Some(epoch), Some((id, _))) = (self.boot_epoch, &self.me) else { return };
        let id = *id;
        let behind =
            self.group0().and_then(|sm| sm.nodes.get(&id)).is_some_and(|n| n.boot_epoch < epoch);
        if behind && self.boot_op.is_none() {
            self.boot_op =
                self.send_group0(Group0Command::NodeBoot { node: id, boot_epoch: epoch });
        }
    }

    /// Records the versions this node runs in Group 0 while they differ there (007 FR-027); one
    /// at a time.
    fn announce_versions(&mut self) {
        let Some((id, _)) = &self.me else { return };
        // Built once: the record of this binary, its node and its archive never change while it runs, and a tick that
        // rebuilt it (a key and a BSON document) cost three allocations (025 FR-084).
        // Whether some core holds or writes column pieces, as the cores last published it: the
        // record says so, and leaving the latest feature version waits for it (025 FR-056).
        let pieces = self.loads.as_ref().is_some_and(|(_, loads)| loads.holds_pieces());
        if self.versions_record.is_none() || pieces != self.versions_pieces {
            let value = crate::node_versions::ours_holding(self.archive, pieces);
            self.versions_record = Some((crate::node_versions::key(*id), value));
            self.versions_pieces = pieces;
        }
        let Some((key, value)) = &self.versions_record else { return };
        let differ = self.group0().is_some_and(|sm| sm.settings.get(key) != Some(value));
        if differ && self.versions_op.is_none() {
            let cmd = Group0Command::SetSetting { key: key.clone(), value: value.clone() };
            self.versions_op = self.send_group0(cmd);
        }
    }

    /// Announces this node's inference in Group 0 (`SetNodeInference`, kind 60) while Group 0 holds something else of
    /// it and every node decodes the entry (026 FR-012); one at a time.
    fn announce_inference(&mut self) {
        let Some((id, _)) = &self.me else { return };
        let id = *id;
        if self.inference_op.is_some() {
            return;
        }
        let cmd = self
            .group0()
            .and_then(|sm| crate::node_versions::inference_to_announce(sm, id, &self.inference));
        if let Some(cmd) = cmd {
            self.inference_op = self.send_group0(cmd);
        }
    }

    /// As Group 0's leader, registers a built-in model of this binary once every node announces it with the same
    /// version and SHA-256 (026 FR-012); one at a time.
    /// As Group 0's leader, also moves a loaded model to `READY` once every node has its whole copy, and out of the
    /// catalog once a `RETIRING` one is on no node (026 FR-014, FR-015).
    fn register_builtins(&mut self) {
        if self.builtin_op.is_some() || !self.is_leader() {
            return;
        }
        let next = self
            .group0()
            .and_then(|sm| crate::node_versions::builtins_to_register(sm, &self.builtins).pop());
        if let Some(entry) = next {
            self.builtin_op =
                self.send_group0(Group0Command::RegisterEmbeddingModel(Box::new(entry)));
            return;
        }
        let change = self.group0().and_then(crate::embed_models::due_state_change);
        if let Some(cmd) = change {
            self.builtin_op = self.send_group0(cmd);
        }
    }

    /// A node started with `--non-voting` records it in Group 0 (`SetNodeVoting`) once Group 0
    /// knows the node, one at a time, until Group 0 applied it (025 FR-080); a refusal (a node of
    /// an earlier format runs) is tried again on the next tick, and the node does not record its
    /// start meanwhile. Once applied, the node leaves the state to `replSetReconfig`.
    fn announce_voting(&mut self) {
        if !self.non_voting_pending {
            return;
        }
        let Some((id, _)) = &self.me else { return };
        let id = *id;
        let Some(sm) = self.group0() else { return };
        if sm.is_non_voting(id) {
            self.non_voting_pending = false;
            return;
        }
        let want = crate::node_voting::to_record(sm, id, true);
        // A node of 0.2.2 does not decode the record (kind 34): it waits for every node to run
        // this binary instead of stopping that node's Group 0 (025 FR-056).
        let read = |voting| {
            teseladb_meta::node_versions::all_read_entry(
                sm,
                &Group0Command::SetNodeVoting { node: id, voting },
            )
        };
        if let Some(voting) = want.filter(|v| read(*v))
            && self.voting_op.is_none()
        {
            self.voting_op = self.send_group0(Group0Command::SetNodeVoting { node: id, voting });
        }
    }

    /// Gives the permanent learners (the non-voting nodes, 025 FR-080) to this core and the
    /// node's other cores when Group 0's change, and publishes them for the client workers (core
    /// 0). A core whose mailbox is full gets them again on the next turn.
    fn sync_learners(&mut self) {
        let Some(sm) = self.group0() else { return };
        let applied = sm.applied;
        // Every core has them as Group 0 held them at this index: nothing to list on this tick.
        if self.learners_at == Some(applied) {
            return;
        }
        let set = sm.permanent_learners();
        if self.sent_learners.as_ref() == Some(&set) {
            self.learners_at = Some(applied);
            return;
        }
        self.core.set_permanent_learners(&set);
        if let Some(routes) = &self.routes {
            routes.publish_non_voting(set.clone());
        }
        let full = self
            .cores
            .iter()
            .skip(1)
            .filter(|tx| {
                matches!(
                    tx.send(CoreInput::App(NodeMsg::PermanentLearners(set.clone()))),
                    Err(SendError::Full(_))
                )
            })
            .count();
        if full == 0 && !self.cores.is_empty() {
            self.sent_learners = Some(set);
            self.learners_at = Some(applied);
        }
    }

    /// Records this node's tags in Group 0 (`SetNodeTags`) while they differ there; one at a time.
    fn announce_tags(&mut self) {
        let Some((id, _)) = &self.me else { return };
        let id = *id;
        let differ =
            self.group0().and_then(|sm| sm.nodes.get(&id)).is_some_and(|n| n.tags != self.tags);
        if differ && self.tags_op.is_none() {
            let cmd = Group0Command::SetNodeTags { node: id, tags: self.tags.clone() };
            self.tags_op = self.send_group0(cmd);
        }
    }

    /// Group 0's leader creates the data range once the cluster exists (005 FR-016).
    fn create_range(&mut self) {
        let leads = self.is_leader() && self.create_op.is_none();
        if leads && self.group0().is_some_and(needs_data_range) {
            // Before any range, so that whoever knows of the one of SQL knows that the cluster waits.
            let says = |sm: &Group0Sm| teseladb_meta::bootstrap::waits_for_restore(&sm.settings);
            let cmd = match self.wait_for_restore && !self.group0().is_some_and(says) {
                true => teseladb_meta::bootstrap::wait_for_restore(),
                false => create_data_range(FOUNDER),
            }
            .encode();
            self.create_op = self.core.propose(GROUP0, &cmd, self.now).ok();
            return;
        }
        let ready = |sm: &Group0Sm| needs_sql_range(sm) && crate::node_versions::sql_rows(sm);
        if let (true, Some((me, _))) = (leads && self.group0().is_some_and(ready), &self.me) {
            let cmd = create_sql_range(*me).encode();
            self.create_op = self.core.propose(GROUP0, &cmd, self.now).ok();
        }
    }

    /// Every [`BALANCE_EVERY`], Group 0's leader runs the balancer and proposes its first replica,
    /// node-state or leader decision; the ranges' leaders carry out the leader moves (007 FR-010).
    /// Between two rounds it looks again for replicas only ([`NodeLogic::balance_due`]). Group 0's
    /// own membership stays with [`NodeLogic::promote`] (001), which also takes a draining node
    /// out of the voters.
    fn balance(&mut self) {
        let Some((regular, nodes)) = self.balance_due() else { return };
        self.balance_round = self.now;
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let now = self.now;
        let conf = self.core.conf(GROUP0).cloned().unwrap_or_default();
        let conf_in_flight = self.promoting.is_some();
        let sm = self
            .core
            .state_machine(GROUP0)
            .and_then(Group0Holder::group0)
            .expect("Group 0's leader holds it");
        let Some(table) = self.liveness.table_mut() else { return };
        let limit = dead_after(sm.settings.get(DEAD_AFTER_SETTING).map(Vec::as_slice), DEAD_AFTER);
        table.check(&nodes, now, limit);
        let states = table.states().into_iter().collect();
        let loads = nodes.iter().filter_map(|n| Some((*n, table.get(*n)?.load))).collect();
        // After the handoff the descriptors are in the `Meta2` ranges' copies too.
        let merged: BTreeMap<GroupId, RangeDesc>;
        let ranges = match sm.meta1 {
            None => &sm.ranges,
            Some(_) => {
                let all = Ranges::of_all(sm, &crate::meta2_ops::copies(&self.core));
                merged = all.descs.into_iter().map(|d| (d.group, d)).collect();
                &merged
            }
        };
        let view = View {
            group0: sm,
            ranges,
            voters: &conf.voters,
            learners: &conf.learners,
            leader: me,
            states: &states,
            loads: &loads,
            conf_in_flight,
            skewed: &[],
            local_offset_s: crate::local_zone::offset_s(self.zone, sm.cluster_time_ms),
        };
        let settling = ranges.values().any(|d| d.settling);
        let cmd = plan(&view).into_iter().find_map(|d| match d {
            Decision::Command(c @ Group0Command::SetReplicas { .. }) => Some(c),
            Decision::Command(
                c @ (Group0Command::SetNodeState { .. } | Group0Command::SetLeaderHint { .. }),
            ) if regular => Some(c),
            Decision::Command(_) | Decision::Group0Conf(_) => None,
        });
        self.settle_check_at = settling.then_some(now + SETTLE_CHECK);
        if let Some(cmd) = cmd {
            self.balance_refusals.sent(&cmd);
            self.balance_op = self.send_group0(cmd);
        }
    }

    /// Group 0's leader designates another primary of the replica set presentation when the
    /// designated one's node stops being alive in its heartbeat table (018 FR-007, T019,
    /// `PrimaryReassign.tla`): `Suspect` already, as a member of the reference server calls an
    /// election after `electionTimeoutMillis` without hearing from the primary.
    fn reassign_primary(&mut self) {
        if !self.is_leader() || self.reassign_op.is_some() {
            return;
        }
        let now = self.now;
        let Some(sm) = self.core.state_machine(GROUP0).and_then(Group0Holder::group0) else {
            return;
        };
        if crate::config_db::presentation(sm).is_none() {
            return;
        }
        let nodes: Vec<NodeId> =
            sm.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| n.id).collect();
        let Some(table) = self.liveness.table_mut() else { return };
        let limit = dead_after(sm.settings.get(DEAD_AFTER_SETTING).map(Vec::as_slice), DEAD_AFTER);
        table.check(&nodes, now, limit);
        let alive = |n: NodeId| {
            table.get(n).is_some_and(|e| e.state == teseladb_meta::liveness::LiveState::Alive)
        };
        let Some((key, value)) = crate::config_db::reassignment(sm, self.wall_ms, &alive) else {
            return;
        };
        self.reassign_op = self.send_group0(Group0Command::SetSetting { key, value });
    }

    /// Whether the balancer looks now: `Some(true)` at its round, `Some(false)` between two rounds
    /// when a node joined, started or left, or [`SETTLE_CHECK`] after a round that saw a replica
    /// change in progress, with the nodes not removed. A node changes the replication factor and
    /// the replicas wanted, and a change that settles lets the next one go: until they are done a
    /// range may keep its only voter on one node, and losing that node would leave the range
    /// without a leader for good (005 SC-004). Those looks only take replica changes, so the
    /// moves for balance and the leader moves keep the pace of the rounds.
    fn balance_due(&mut self) -> Option<(bool, Vec<NodeId>)> {
        if !self.is_leader() || self.balance_op.is_some() {
            return None;
        }
        let sm = self.group0()?;
        let seen: Vec<(NodeId, NodeState, bool)> =
            sm.nodes.values().map(|n| (n.id, n.state, n.boot_epoch > 0)).collect();
        let regular = self.now >= self.balance_at;
        let settle = self.settle_check_at.is_some_and(|at| self.now >= at);
        if !regular && !settle && seen == self.balanced_nodes {
            return None;
        }
        if regular {
            self.balance_at = self.now + BALANCE_EVERY;
        }
        let nodes =
            seen.iter().filter(|(_, st, _)| *st != NodeState::Removed).map(|(n, ..)| *n).collect();
        self.balanced_nodes = seen;
        Some((regular, nodes))
    }

    /// Gives the other cores the nodes' addresses when they change (core 0).
    fn sync_peers(&mut self) {
        let Some(sm) = self.group0() else { return };
        let peers: BTreeMap<NodeId, String> = sm
            .nodes
            .values()
            .map(|n| (n.id, String::from_utf8_lossy(&n.addrs.peer_addr).into_owned()))
            .collect();
        if peers == self.peers || self.cores.is_empty() {
            return;
        }
        // A core that is stopping drops it; one whose mailbox is full gets them again on the next
        // turn (012 FR-005: a core never waits for another one).
        let full = self.cores[1..]
            .iter()
            .filter(|tx| {
                matches!(
                    tx.send(CoreInput::App(NodeMsg::Peers(peers.clone()))),
                    Err(SendError::Full(_))
                )
            })
            .count();
        if full == 0 {
            self.peers = peers;
        }
    }

    /// Publishes the cluster's flags of the cold tier and of the SQL frames for the client workers (core 0, 025 FR-056,
    /// FR-060, FR-066), once per index Group 0 applied: each reads every node's versions record, so a tick at the same
    /// index, on a node that receives no SQL, computes none of them (FR-083, FR-084).
    fn sync_cluster_flags(&mut self) {
        let (Some(routes), Some(sm)) = (&self.routes, self.group0()) else { return };
        let applied = sm.applied;
        if self.flags_at == Some(applied) {
            return;
        }
        routes.publish_archive_ready(teseladb_meta::node_versions::all_archive(sm));
        routes.publish_piece_holders(crate::node_versions::piece_holders(sm));
        routes.publish_archive_unshared(teseladb_meta::node_versions::archive_keys_unshared(sm));
        routes.publish_archive_encrypts(teseladb_meta::node_versions::any_encrypts(sm));
        let sql_frames = crate::node_versions::sql_frames(sm);
        routes.publish_sql_frames(sql_frames);
        routes.publish_spanned_counts(sql_frames);
        routes.publish_stage_chains(crate::node_versions::stage_chains(sm));
        // The nodes that embed for this node's leaders and coordinators (026 FR-083).
        crate::embed_remote::publish(crate::node_versions::inference_view(
            sm,
            self.me.as_ref().map(|m| m.0),
        ));
        // `ClearedIndexes` is of the latest format of the archive's commands.
        let cleared = teseladb_range::command::Command::ClearedIndexes {
            start: Vec::new(),
            end: Vec::new(),
            from: Vec::new(),
            to: Vec::new(),
            low: 0,
            high: 0,
        };
        routes.publish_archive_commands(crate::node_versions::reads_range_command(sm, &cleared));
        if sm.bootstrapped() {
            routes.publish_cluster_id(sm.cluster_id);
        }
        self.flags_at = Some(applied);
    }

    /// Publishes the nodes' tags for the client workers when Group 0's change (core 0, FR-013),
    /// and the cluster's write gates (FR-029).
    fn sync_tags(&mut self) {
        let (Some(routes), Some(sm)) = (&self.routes, self.group0()) else { return };
        let all = crate::backend::parameters_of(&sm.settings);
        let gate = teseladb_wire::commands::write_block::gate_of(&all);
        if routes.gate() != gate {
            routes.publish_gate(gate);
        }
        let limit = crate::node_versions::fcv_limit(sm);
        if routes.fcv_limit() != limit {
            routes.publish_fcv_limit(limit);
        }
        routes.publish_ordered_ids(crate::node_versions::ordered_ids(sm));
        routes.publish_partitions(crate::node_versions::partitions(sm));
        let tags: crate::routes::NodeTags =
            sm.nodes.iter().map(|(id, n)| (*id, n.tags.clone())).collect();
        let applied = sm.applied;
        let stale = self.sent_tenants.as_ref().is_none_or(|(at, _)| *at != applied);
        let tenants: Option<crate::routes::TenantStates> = stale.then(|| {
            sm.tenants
                .list()
                .into_iter()
                .filter_map(|(id, _)| sm.tenants.state(id).map(|s| (id, s.clone())))
                .collect()
        });
        if self.sent_tags.as_ref() != Some(&tags) {
            routes.publish_tags(tags.clone());
            self.sent_tags = Some(tags);
        }
        if let Some(tenants) = tenants {
            if self.sent_tenants.as_ref().is_none_or(|(_, sent)| *sent != tenants) {
                routes.publish_tenants(Arc::new(tenants.clone()));
                // The connections' threads look at the new states now (007 FR-034).
                if let Some(p) = &self.presence {
                    p.wake();
                }
            }
            self.sent_tenants = Some((applied, tenants));
            if let Some(sm) = self.group0() {
                let names =
                    sm.tenants.list().into_iter().map(|(id, n)| (id, n.to_owned())).collect();
                routes.publish_tenant_names(Arc::new(names));
                let live = sm.nodes.values().filter(|n| n.state != NodeState::Removed).count();
                routes.publish_nodes(live);
            }
        }
    }

    /// Gives every core Group 0's ranges when they change, and publishes the routing table
    /// (core 0).
    fn sync_desc(&mut self) {
        let copies = crate::meta2_ops::copies(&self.core);
        // Group 0's ranges change only with an entry Group 0 or a `Meta2` range applies: built on
        // every tick, they cost core 0, which leads Group 0, a copy of every descriptor and a read of
        // every collection's options, ten times a second per hundred ranges (lane LOAD).
        let stamp = self.group0().map(|sm| {
            let meta2 = copies.iter().map(|m| (m.group, m.applied, m.seeded)).collect();
            (sm.applied, meta2)
        });
        if stamp.is_some() && self.sent_ranges.is_some() && stamp == self.ranges_stamp {
            return;
        }
        let Some(ranges) = self.group0().map(|sm| Ranges::of_all(sm, &copies)) else { return };
        if self.sent_ranges.as_ref() == Some(&ranges) {
            self.ranges_stamp = stamp;
            return;
        }
        if let Some(routes) = &self.routes {
            routes.publish(&ranges.descs);
            routes.publish_embed(Arc::clone(&ranges.embed));
        }
        if let Some(data) = &mut self.data {
            data.set_ranges(&ranges);
        }
        // As with the peers: sent again on the next turn to a core whose mailbox is full.
        let full = self
            .cores
            .iter()
            .skip(1)
            .filter(|tx| {
                matches!(
                    tx.send(CoreInput::App(NodeMsg::Ranges(ranges.clone()))),
                    Err(SendError::Full(_))
                )
            })
            .count();
        if full == 0 {
            self.sent_ranges = Some(ranges);
            self.ranges_stamp = stamp;
        }
    }

    /// The core changes' messages go to their cores; one whose mailbox is full goes on a later
    /// turn.
    fn forward_relocations(&mut self) {
        let Some(data) = &mut self.data else { return };
        for (to, msg) in data.take_relocate_msgs() {
            let Some(tx) = self.cores.get(usize::from(to)) else {
                data.requeue_relocate(to, msg);
                continue;
            };
            if let Err(SendError::Full(CoreInput::App(NodeMsg::Relocate(msg)))) =
                tx.send(CoreInput::App(NodeMsg::Relocate(msg)))
            {
                data.requeue_relocate(to, msg);
            }
        }
    }

    /// The answers this core gave to requests for pieces that other cores of the node received go
    /// back to those cores, which send them (007 FR-011).
    fn forward_fetch_answers(&mut self) {
        let Some(data) = &mut self.data else { return };
        for (via, from, body) in data.take_relayed() {
            self.relay_answer(via, from, body);
        }
    }

    /// Hands answer `body` to request `from` to core `via`, which received it; a core that is
    /// stopping or whose mailbox is full drops it, as the network may, and the asker asks again.
    fn relay_answer(&self, via: u16, from: (NodeId, u64), body: Bytes) {
        if let Some(tx) = self.cores.get(usize::from(via)) {
            let _ = tx.send(CoreInput::App(NodeMsg::FetchAnswer(from, body)));
        }
    }

    /// The frames this core received for ranges another core of the node runs go to that core;
    /// a core that is stopping or whose mailbox is full drops them, as the network may.
    fn forward_strays(&mut self) {
        let strays = self.core.take_strays();
        let Some(data) = &self.data else { return };
        for (from, frame) in strays {
            for (core, f) in route_stray(frame, |g| data.holder(g)) {
                if let Some(tx) = self.cores.get(usize::from(core)) {
                    let _ = tx.send(CoreInput::App(NodeMsg::Stray(from, f)));
                }
            }
        }
    }

    /// The leader of range `g` told this node that it left the range (007 FR-041): every core
    /// hears it, and the one with a replica of the range lets go of it.
    fn retire_range(&mut self, g: GroupId) {
        let own = usize::from(self.core.core_index());
        for (_, tx) in self.cores.iter().enumerate().filter(|(i, _)| *i != own) {
            // A full mailbox drops it: the leader tells it again while the replica campaigns.
            let _ = tx.send(CoreInput::App(NodeMsg::RangeRetire(g)));
        }
        if let Some(data) = &mut self.data {
            data.on_retire(g);
        }
        self.data_step();
    }

    /// The leaders of this core's ranges tell each node that reached one of them and left it that
    /// it left (007 FR-041).
    fn tell_retired(&mut self) {
        let Some(data) = &mut self.data else { return };
        for (to, group) in data.take_retires(&mut self.core, self.now) {
            self.outbound.push((to, PeerMsg::RangeRetire { group }));
        }
    }

    /// The data range's Group 0 commands go to Group 0: from here on core 0, or through core 0.
    fn forward_group0(&mut self) {
        let Some(data) = &mut self.data else { return };
        for cmd in data.take_group0() {
            if self.me.is_some() {
                if let Some(op) = self.send_group0(cmd) {
                    self.group0_ops.insert(op);
                }
            } else if let Some(tx) = self.cores.first() {
                // A core that is stopping or whose mailbox is full drops it; the range sends it
                // again.
                let _ = tx.send(CoreInput::App(NodeMsg::Group0(cmd)));
            }
        }
    }

    /// The peers this core's pings no longer hear (silent past the election timeout, a process that hangs with its
    /// connections open): each that turns silent counts once as lost for the native SQL, as a link that fails does.
    /// No message is added: the core already pings the peers of its groups.
    /// Runs on every tick: while the silent peers stay the same (none, or a peer that stays down) it walks them without
    /// allocating (025 FR-084).
    fn sql_silences(&mut self) {
        if !silences_changed(self.core.silent_peers_iter(self.now), &self.sql_silent) {
            return;
        }
        let silent: BTreeSet<NodeId> = self.core.silent_peers_iter(self.now).collect();
        for node in silent.difference(&self.sql_silent) {
            crate::sql::peers::lost(*node);
        }
        self.sql_silent = silent;
    }

    /// Moves the data range and sends what it produced.
    /// What the SQL's statements of this core hold (025 FR-034): the block cache gives it up while they hold it and
    /// takes it back once they free it, and the metrics show it. A core whose shard ran no statement does nothing.
    fn sql_memory(&mut self) {
        let Some((used, _)) = crate::sql::memory::shard_memory() else {
            return;
        };
        let shard = teseladb_io::engine::wait::this_shard().unwrap_or(0);
        crate::sql::metrics::shard_memory(shard, used);
        if let Some(bytes) = crate::sql::memory::ceded_changed()
            && let Some(data) = &self.data
        {
            data.lsm().borrow_mut().cede_cache(bytes);
        }
    }

    fn data_step(&mut self) {
        let began = Instant::now();
        if let Some(data) = &mut self.data {
            data.poll(&mut self.core, (self.now, self.wall_ms));
        }
        self.tell_retired();
        self.pump();
        self.send_folds_due();
        self.forward_group0();
        self.forward_relocations();
        self.forward_fetch_answers();
        let applied = self.group0().map_or(0, |sm| sm.applied);
        // Before any change of the catalog is answered, the workers can read it (H-017), and its
        // indexes, which they pin without a message (009 FR-021).
        self.publish_catalog();
        self.publish_indexes();
        // A change that waits for the fence does not wait for the core's tick (013 FR-012): the
        // node acknowledges its index and the leader's round goes now, with what was published
        // just above. An index build makes three such changes, and at a tick of 10 ms each
        // took 16 to 33 ms.
        // The node asks again until its answers carry the fence it waits for (013 FR-012).
        if let Some(index) = self.catalog.fence_wanted(applied, self.authz.fenced())
            && let Some((me, _)) = &self.me
        {
            self.authz.want_fenced(index);
            let out = self.authz.tick(&mut self.core, *me, self.now);
            self.outbound.extend(out);
        }
        self.catalog.poll(applied, self.authz.fenced());
        took(Stage::CoreDataStep, began);
    }

    /// Sends to this core's own mailbox the next parts of the aggregations' scans it goes on with
    /// (`DataReq::FoldsNext`), in the background class: they run when the document operations
    /// left the core nothing to do, as the coordinator's requests of each part did. Without a
    /// mailbox (before the node gives the cores theirs), or with a full one, the part runs now.
    fn send_folds_due(&mut self) {
        let Some(data) = &mut self.data else { return };
        let due = data.take_folds_due();
        if due.is_empty() {
            return;
        }
        let own = self.cores.get(usize::from(self.core.core_index())).cloned();
        for id in due {
            let (tx, _) = teseladb_io::engine::answer::channel();
            let msg = CoreInput::App(NodeMsg::Data(DataReq::FoldsNext(id), tx));
            let back = match &own {
                Some(mailbox) => match mailbox.send(msg) {
                    Ok(()) => None,
                    Err(SendError::Full(back) | SendError::Closed(back)) => Some(back),
                },
                None => Some(msg),
            };
            if let Some(CoreInput::App(NodeMsg::Data(req, reply))) = back {
                let at = (self.now, self.wall_ms);
                if let Some(data) = &mut self.data {
                    data.request(&mut self.core, req, reply, at);
                }
            }
        }
    }

    /// Publishes this node's copies of the catalog and of the cluster settings for the workers
    /// when they changed (H-017).
    fn publish_catalog(&mut self) {
        let (Some(routes), Some(sm)) = (self.routes.clone(), self.group0()) else { return };
        if !sm.bootstrapped() {
            return;
        }
        let same = self.published_catalog.as_ref().is_some_and(|c| Arc::ptr_eq(c, &sm.catalog));
        let catalog = (!same).then(|| Arc::clone(&sm.catalog));
        // The settings are compared only when Group 0 applied something since the last look.
        let applied = sm.applied;
        let settings = (self.published_settings.0 != applied
            && self.published_settings.1.as_deref() != Some(&sm.settings))
        .then(|| Arc::new(sm.settings.clone()));
        if let Some(catalog) = catalog {
            routes.publish_catalog(Arc::clone(&catalog));
            self.published_catalog = Some(catalog);
        }
        self.published_settings.0 = applied;
        if let Some(settings) = settings {
            routes.publish_settings(Arc::clone(&settings));
            self.published_settings.1 = Some(settings);
        }
    }

    /// Publishes this node's copy of the indexes at every Group 0 index it applies, for the
    /// threads to read and pin without a message (009 FR-021); the copy is made again only when
    /// they changed. The node acknowledges to the fence no index above it.
    fn publish_indexes(&mut self) {
        let Some(sm) = self.group0().filter(|sm| sm.bootstrapped()) else { return };
        let applied = sm.applied;
        if self.published_indexes.0 == applied {
            return;
        }
        let indexes = match &self.published_indexes.1 {
            Some(i) if **i == sm.indexes => Arc::clone(i),
            Some(_) | None => Arc::new(sm.indexes.clone()),
        };
        self.authz.pins().publish(applied, Arc::clone(&indexes));
        self.published_indexes = (applied, Some(indexes));
    }

    /// A catalog request of the handle: read the local copy, or change it through Group 0's
    /// leader.
    fn catalog_request(&mut self, req: CatalogReq, reply: CatalogSender) {
        match req {
            CatalogReq::Read => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => {
                        CatalogAnswer::Catalog(Arc::clone(&sm.catalog))
                    }
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Backup => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => {
                        CatalogAnswer::Backup(Box::new(crate::backup::Group0Part::of(sm)))
                    }
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Tenants => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Tenants(
                        sm.tenants
                            .list()
                            .into_iter()
                            .map(|(id, n)| {
                                let state = sm.tenants.state(id).cloned().unwrap_or_default();
                                (id, n.to_owned(), state)
                            })
                            .collect(),
                        teseladb_meta::node_versions::all_run(
                            sm,
                            teseladb_meta::group0::SNAPSHOT_VERSION_WITHOUT_ARCHIVE,
                        ),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Settings => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Settings(sm.settings.clone()),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Indexes(collection) => {
                let a = match self.group0() {
                    // The read is pinned here, before any acknowledgement can pass its index
                    // (009 FR-006).
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Indexes(
                        sm.indexes.of(collection).cloned().collect(),
                        self.authz.pins().pin_for(sm.applied, collection),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::SearchIndexes(collection) => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::SearchIndexes(
                        sm.indexes.search_of(collection).cloned().collect(),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::EmbedCatalog(tenant) => {
                use crate::embed_catalog::{chunker_version, inference_threads, of};
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::EmbedCatalog(Box::new(of(
                        &sm.embedding_models,
                        &sm.embedding_providers.of(tenant).collect::<Vec<_>>(),
                        tenant,
                        chunker_version(),
                        inference_threads(&sm.embedding_models),
                    ))),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::EmbedModels => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => {
                        CatalogAnswer::EmbedModels(Box::new(crate::embed_models::view_of(sm)))
                    }
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            // What the keeper of the copies has now goes in the next announcement (026 FR-014).
            CatalogReq::EmbedCopies { copies, free } => {
                self.inference.copies = copies;
                self.inference.model_memory_free = free;
                self.announce_inference();
                let _ = reply.send(CatalogAnswer::Done(None));
            }
            CatalogReq::Principal { kind, db, name } => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Principals(
                        sm.security.get(kind, &db, &name).map(<[u8]>::to_vec).into_iter().collect(),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::PrincipalById { kind, id } => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Principals(
                        sm.security.get_by_id(kind, &id).map(<[u8]>::to_vec).into_iter().collect(),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Principals { kind, db } => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Principals(
                        sm.security
                            .list(kind, db.as_deref())
                            .into_iter()
                            .map(<[u8]>::to_vec)
                            .collect(),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::Config(coll) => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => {
                        let copies = crate::meta2_ops::copies(&self.core);
                        let docs = crate::config_db::documents_with(sm, &copies, &coll);
                        CatalogAnswer::Documents(
                            docs.iter().filter_map(|d| d.to_bytes().ok()).collect(),
                        )
                    }
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            // The same rule for every other entry a format brought or changed (025 FR-056): the
            // tenant limits with the archive or SQL switch, a restore with the newer sections.
            CatalogReq::Security(cmd) if self.unread_entry(&cmd) => {
                let refused = teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt;
                let _ = reply.send(CatalogAnswer::Refused(refused));
            }
            CatalogReq::Security(cmd) => {
                let fence = changes_principals(&cmd);
                self.catalog_change(cmd.encode(), reply);
                if fence {
                    self.catalog.fence_last();
                }
            }
            // An entry that a node of an earlier version does not read is not proposed while
            // that node runs (007 FR-027): it would stop applying Group 0 at the entry, and stop
            // authorizing commands with it. Who asked goes on without the change.
            CatalogReq::Write(cmd)
                if self
                    .group0()
                    .is_some_and(|sm| !teseladb_meta::node_versions::all_read(sm, &cmd)) =>
            {
                let refused = teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt;
                let _ = reply.send(CatalogAnswer::Refused(refused));
            }
            // A change of which collection a name gives, or of a collection's options, answers once
            // every node applied it, as a change of the indexes (009 FR-006): the drivers send the
            // next command to any node, and one whose copy was behind wrote without the new
            // validator (the PHP driver's `findOneAndUpdate-errorResponse`), listed no collection
            // just made and wrote into one just dropped (007 FR-001).
            CatalogReq::Write(cmd) => {
                let fence = cmd.waits_for_every_node();
                self.catalog_change(CatalogOps::payload(cmd), reply);
                if fence {
                    self.catalog.fence_last();
                }
            }
            // A change every node proposes with the same request (025 FR-019): applied once, under the same rule
            // for the nodes of an earlier version.
            CatalogReq::WriteOnce { cmd, .. }
                if self
                    .group0()
                    .is_some_and(|sm| !teseladb_meta::node_versions::all_read(sm, &cmd)) =>
            {
                let refused = teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt;
                let _ = reply.send(CatalogAnswer::Refused(refused));
            }
            CatalogReq::WriteOnce { req, cmd } => {
                let once =
                    Group0Command::Idempotent { req, cmd: Box::new(Group0Command::Catalog(cmd)) };
                self.catalog_change(once.encode(), reply);
            }
            // Every change of the indexes waits for the barrier (009 FR-006): no node may still
            // run a write that read the indexes before it.
            CatalogReq::Index(cmd) => {
                self.catalog_change(Group0Command::Indexes(cmd).encode(), reply);
                self.catalog.fence_last();
            }
            CatalogReq::SetSettings(changes) => {
                self.catalog_change(Group0Command::SetSettings(changes).encode(), reply);
            }
            CatalogReq::SetSetting { key, value } => {
                self.catalog_change(Group0Command::SetSetting { key, value }.encode(), reply);
            }
            CatalogReq::Ddl(from) => {
                let zero = teseladb_hlc::Hlc { physical: 0, logical: 0 };
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => CatalogAnswer::Ddl(
                        sm.ddl.after(from),
                        sm.ddl.floor,
                        sm.ddl.applied_mark.unwrap_or(zero),
                    ),
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            // Kinds 34 and 35, which a node of 0.2.2 does not decode (025 FR-056).
            CatalogReq::SetNodeVoting { node, voting } => {
                let cmd = Group0Command::SetNodeVoting { node, voting };
                if self.unread_entry(&cmd) {
                    let refused = teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt;
                    let _ = reply.send(CatalogAnswer::Refused(refused));
                    return;
                }
                self.catalog_change(cmd.encode(), reply);
            }
            // The cluster's archive keys, wrapped (025 FR-066), as `ArchiveKeys::to_bytes`.
            CatalogReq::ArchiveKeys => {
                let a = match self.group0() {
                    Some(sm) if sm.bootstrapped() => {
                        CatalogAnswer::Dump(sm.archive_keys.to_bytes())
                    }
                    Some(_) | None => CatalogAnswer::Unavailable,
                };
                let _ = reply.send(a);
            }
            CatalogReq::ArchiveKey(cmd) if self.unread_entry(&cmd) => {
                let refused = teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt;
                let _ = reply.send(CatalogAnswer::Refused(refused));
            }
            CatalogReq::ArchiveKey(cmd) => self.catalog_change(cmd.encode(), reply),
            CatalogReq::Tick => {
                // `cluster_time_ms` 0 leaves the cluster time as it is.
                self.catalog_change(
                    Group0Command::ClusterTick { cluster_time_ms: 0 }.encode(),
                    reply,
                );
            }
        }
    }

    /// Whether some node that is not removed, in this node's copy of Group 0, does not decode the
    /// entry `cmd` (025 FR-056, `node_versions::all_read_entry`): it is then not proposed, nor
    /// forwarded to a leader that would propose it. Without a copy yet nothing is proposed either
    /// way.
    fn unread_entry(&self, cmd: &Group0Command) -> bool {
        self.group0().is_some_and(|sm| !teseladb_meta::node_versions::all_read_entry(sm, cmd))
    }

    /// A change of Group 0 of the handle (the catalog or a setting): proposed as its leader, or
    /// forwarded to it.
    fn catalog_change(&mut self, payload: Vec<u8>, reply: CatalogSender) {
        if self.is_leader() {
            let op = self.core.propose(GROUP0, &payload, self.now);
            self.catalog.local(op, false, reply);
            return;
        }
        let leader = self.core.status(GROUP0).map_or(NodeId(0), |s| s.leader);
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let to = if leader != NodeId(0) { Some(leader) } else { self.next_voter(me) };
        match to {
            Some(to) => {
                let body = Bytes::from_vec(Request::Catalog(payload).encode());
                let op = self.core.forward(to, body, self.now);
                self.catalog.local(Ok(op), true, reply);
            }
            None => drop(reply.send(CatalogAnswer::Unavailable)),
        }
    }

    /// The next voter of Group 0 other than `me`, in turn.
    fn next_voter(&mut self, me: NodeId) -> Option<NodeId> {
        let voters: Vec<NodeId> =
            self.core.conf(GROUP0)?.voters.iter().copied().filter(|v| *v != me).collect();
        let to = *voters.get(self.addr_probe % voters.len().max(1))?;
        self.addr_probe = self.addr_probe.wrapping_add(1);
        Some(to)
    }

    /// A forwarded Group 0 command: its leader takes a node's `SetNodeAddrs` and `NodeBoot` for
    /// that node only, and what a range's leader asks of Group 0, which checks it.
    fn take_forward(&mut self, from: NodeId, cmd: Group0Command) {
        if forward_allowed(&cmd, from) && self.is_leader() {
            // A failed proposal is sent again by the node on its next tick.
            let _ = self.core.propose(GROUP0, &cmd.encode(), self.now);
        }
    }

    fn is_leader(&self) -> bool {
        self.core.status(GROUP0).is_some_and(|s| s.role == Role::Leader)
    }

    /// Proposes the founder's `Bootstrap` until it is applied (a failed proposal is tried again on
    /// the next tick; applying it twice only answers `AlreadyBootstrapped`).
    fn bootstrap(&mut self) {
        let Some((cluster_id, first_node)) = &self.founder else { return };
        if self.group0().is_some_and(Group0Sm::bootstrapped) {
            self.founder = None;
            return;
        }
        if self.bootstrap.is_some() {
            return;
        }
        let cmd = Group0Command::Bootstrap {
            cluster_id: *cluster_id,
            first_node: first_node.clone(),
            cert_fingerprint: insecure_fingerprint(&String::from_utf8_lossy(&first_node.peer_addr)),
        };
        self.bootstrap = self.core.propose(GROUP0, &cmd.encode(), self.now).ok();
    }

    /// Group 0's leader promotes a learner that has caught up with the commit index.
    fn promote(&mut self) {
        if self.promoting.is_some() {
            return;
        }
        let Some(status) = self.core.status(GROUP0).filter(|s| s.role == Role::Leader) else {
            return;
        };
        let conf =
            self.core.conf(GROUP0).expect("a group with a status has a configuration").clone();
        if self.drain_vote(&conf.voters) || self.non_voting_change(&conf) {
            return;
        }
        if conf.voters.len() >= GROUP0_MAX_VOTERS {
            return;
        }
        let commit = status.hard_state.commit;
        // A non-voting learner is never promoted (025 FR-080); a real node's learner only once
        // its start is recorded, which a non-voting node does after its voting state.
        let needs_boot = self.me.is_some();
        let promotable = |n: &NodeId| {
            self.group0().is_some_and(|sm| crate::node_voting::promotable(sm, *n, needs_boot))
        };
        let ready = conf
            .learners
            .iter()
            .copied()
            .filter(|l| promotable(l))
            .find(|l| status.progress.iter().any(|(n, matched)| n == l && *matched >= commit));
        if let Some(node) = ready {
            let cc = ConfChange { kind: ConfChangeKind::PromoteLearner, node };
            self.promoting = self.core.propose_conf_change(GROUP0, cc, self.now).ok();
        }
    }

    /// A voter Group 0 now holds as non-voting leaves the voters (the leader hands its own
    /// leadership to a voting voter first), and a non-voting node outside the configuration comes
    /// back as a learner (025 FR-080). `true` if it did something.
    fn non_voting_change(&mut self, conf: &teseladb_raft::ConfState) -> bool {
        use crate::node_voting::Step;
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let Some(step) = self.group0().and_then(|sm| crate::node_voting::next_step(sm, conf))
        else {
            return false;
        };
        let cc = match step {
            Step::Demote(v, other) if v == me => return self.core.transfer_leader(GROUP0, other),
            Step::Demote(v, _) => ConfChange { kind: ConfChangeKind::Remove, node: v },
            Step::Readd(n) => ConfChange { kind: ConfChangeKind::AddLearner, node: n },
        };
        // A change Group 0 refuses is not under way (nothing is promoting); the log says why it was refused.
        self.promoting = match self.core.propose_conf_change(GROUP0, cc, self.now) {
            Ok(op) => Some(op),
            Err(e) => {
                crate::log::defer_failure(
                    crate::log::Level::Warn,
                    "Group 0 refused a change of a non-voting node's place",
                    &format!("{e:?}"),
                );
                None
            }
        };
        self.promoting.is_some()
    }

    /// A draining or removed node leaves Group 0's voters once it holds no range replica (007
    /// FR-015), if an active voter is left; Group 0's leader hands its own leadership to an active
    /// voter first. `true` if it did something.
    fn drain_vote(&mut self, voters: &[NodeId]) -> bool {
        let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
        let Some(sm) = self.group0() else { return false };
        let active = |n: &NodeId| sm.nodes.get(n).is_some_and(|i| i.state == NodeState::Active);
        let holds = |n: NodeId| teseladb_meta::drain::progress(sm, voters, n).replicas > 0;
        let leaving = voters.iter().copied().find(|v| !active(v) && !holds(*v));
        let Some(n) = leaving else { return false };
        let Some(&other) = voters.iter().find(|v| active(v)) else { return false };
        if n == me {
            return self.core.transfer_leader(GROUP0, other);
        }
        let cc = ConfChange { kind: ConfChangeKind::Remove, node: n };
        self.promoting = self.core.propose_conf_change(GROUP0, cc, self.now).ok();
        self.promoting.is_some()
    }

    /// Starts a join: only Group 0's leader takes it; the others answer `not_leader` with the
    /// leader's address when they know it.
    fn join(&mut self, req: JoinRequest, reply: JoinReply) {
        let Some(sm) = self.group0().filter(|_| self.is_leader()) else {
            let leader = self.core.status(GROUP0).map_or(NodeId(0), |s| s.leader);
            let hint = self
                .group0()
                .and_then(|sm| sm.nodes.get(&leader))
                .map(|n| String::from_utf8_lossy(&n.addrs.peer_addr).into_owned());
            let _ = reply.send(Err(match hint {
                Some(a) => format!("not_leader {a}"),
                None => "not_leader".to_owned(),
            }));
            return;
        };
        // A node that lacks what the catalog of embedding models and its indexes use does not join
        // (026 FR-017); one that sends no inference (an earlier binary) has none.
        let inference = match req.inference.is_empty() {
            true => Some(teseladb_meta::embedding_models::NodeInference::default()),
            false => teseladb_meta::embedding_models::NodeInference::from_bytes(&req.inference),
        };
        let Some(inference) = inference else {
            let _ = reply.send(Err("InvalidJoinRequest: its inference does not decode".to_owned()));
            return;
        };
        let gaps = sm.join_gaps(&inference);
        if !gaps.is_empty() {
            let _ = reply.send(Err(teseladb_meta::group0::join_refusal(&gaps)));
            return;
        }
        // Every node of a cluster has the founder's cores (data model §1).
        let cores = sm.nodes.values().next().map_or(req.cores, |n| n.addrs.cores);
        let node = NodeAddrs {
            name: req.name.into_bytes(),
            peer_addr: req.peer_addr.clone().into_bytes(),
            http_addr: req.http_addr.into_bytes(),
            native_addr: req.native_addr.into_bytes(),
            cores,
        };
        let cmd =
            Group0Command::AddNode { node, cert_fingerprint: insecure_fingerprint(&req.peer_addr) };
        match self.core.propose(GROUP0, &cmd.encode(), self.now) {
            Ok(op) => {
                self.joins.insert(op, (JoinStep::AddNode, reply));
            }
            Err(e) => {
                let _ = reply.send(Err(format!("{e:?}")));
            }
        }
    }

    /// Next step of a join once its operation ended.
    fn join_step(
        &mut self,
        step: JoinStep,
        reply: JoinReply,
        result: Result<Done<CoreOutput>, OpError>,
    ) {
        let node = match (step, result) {
            (JoinStep::AddNode, Ok(Done::Applied(CoreOutput::Group0(Group0Result::Node(n))))) => {
                let member = self.core.conf(GROUP0).is_some_and(|c| c.members().any(|m| m == n));
                if !member {
                    let cc = ConfChange { kind: ConfChangeKind::AddLearner, node: n };
                    match self.core.propose_conf_change(GROUP0, cc, self.now) {
                        Ok(op) => {
                            self.joins.insert(op, (JoinStep::Learner(n), reply));
                        }
                        Err(e) => {
                            let _ = reply.send(Err(format!("{e:?}")));
                        }
                    }
                    return;
                }
                n
            }
            (JoinStep::Learner(n), Ok(Done::ConfChanged(_))) => n,
            (_, other) => {
                let _ = reply.send(Err(format!("{other:?}")));
                return;
            }
        };
        let _ = reply.send(Ok(self.accepted(node)));
    }

    /// The answer to a node that joined: its identifier, the cluster and Group 0's voters.
    fn accepted(&self, node: NodeId) -> JoinAccepted {
        let sm = self.group0().expect("Group 0 on the leader of a join");
        let voters = self
            .core
            .conf(GROUP0)
            .map(|c| c.voters.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|v| (v, sm.nodes.get(&v).map_or([0; 32], |n| n.cert_fingerprint)))
            .collect();
        JoinAccepted {
            node_id: node,
            cluster_id: sm.cluster_id,
            cores: sm.nodes.get(&node).map_or(0, |n| n.addrs.cores),
            voters,
            denied: Vec::new(),
        }
    }

    /// Takes what the core produced: frames for other nodes and operations that ended. Handling an
    /// operation can produce more (the `AddLearner` of a join, the answer to a forward), so it
    /// goes on until the core has nothing left.
    fn pump(&mut self) {
        loop {
            let actions = self.core.drain_actions();
            let idle = actions.send.is_empty()
                && actions.done.is_empty()
                && actions.forwarded.is_empty()
                && actions.snapshot_data.is_empty();
            if idle {
                return;
            }
            self.outbound.extend(actions.send.into_iter().map(|(to, f)| (to, to_wire(f))));
            self.roll_back();
            // Only a range parks a snapshot (Group 0's data is its snapshot).
            if let Some(data) = &mut self.data {
                for (g, index) in actions.snapshot_data {
                    data.snapshot_data(&self.core, g, index, self.now);
                }
            }
            for (op, result) in actions.done {
                self.op_done(op, result);
            }
            for f in actions.forwarded {
                match (Request::decode(&f.body), &mut self.data) {
                    // The range's core answers once it has the piece.
                    // A range another core of the node runs: that core serves it, and its answers
                    // come back to go on this core's connection (007 FR-011). One whose mailbox
                    // is full or closed answers "not ready", and the replica asks again.
                    (Ok(Request::Fetch(fetch)), Some(data)) => {
                        let from = (f.from, f.req);
                        let to = data.fetch_holder(&self.core, fetch.group);
                        let tx = to.and_then(|c| self.cores.get(usize::from(c)));
                        match tx {
                            Some(tx) => {
                                let via = self.core.core_index();
                                if tx
                                    .send(CoreInput::App(NodeMsg::FetchFor(from, fetch, via)))
                                    .is_err()
                                {
                                    let body = Bytes::from_vec(FetchReply::NotReady.encode());
                                    self.core.answer_forward(from.0, from.1, body);
                                }
                            }
                            None => data.on_fetch(&mut self.core, from, fetch, self.now),
                        }
                    }
                    // An empty answer ends the sender's wait.
                    (Ok(Request::Group0(cmd)), _) => {
                        self.take_forward(f.from, cmd);
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                    (Ok(Request::Data(body)), Some(data)) => {
                        let from = (f.from, f.req);
                        let via = self.core.core_index();
                        let own = self.cores.get(usize::from(via));
                        let target = match data.remote_target(&mut self.core, from, &body) {
                            RemoteTarget::Answered => None,
                            RemoteTarget::Here(g, r) => Some((g, r)),
                            // A range another core of the node runs: that core serves it, and
                            // its answer comes back to go on this core's connection (007
                            // FR-011). One whose mailbox is full or closed refuses it as
                            // overloaded, and the asker tries again.
                            RemoteTarget::Core(c, g, r) => {
                                let msg = CoreInput::App(NodeMsg::Relayed(from, g, r, via));
                                let sent = match self.cores.get(usize::from(c)) {
                                    Some(tx) => tx.send(msg).is_ok(),
                                    None => false,
                                };
                                if !sent {
                                    let body = DataCore::overloaded_answer();
                                    self.core.answer_forward(from.0, from.1, body);
                                }
                                None
                            }
                        };
                        match (target, own) {
                            (None, _) => {}
                            // Into the core's own mailbox (012 FR-030).
                            (Some((g, r)), Some(tx)) => {
                                // A full or closed mailbox gives it back: it runs at once.
                                let msg = CoreInput::App(NodeMsg::Forwarded(from, g, r));
                                if let Err(SendError::Full(back) | SendError::Closed(back)) =
                                    tx.send(msg)
                                    && let CoreInput::App(NodeMsg::Forwarded(_, g, r)) = back
                                {
                                    let at = (self.now, self.wall_ms);
                                    data.run_remote(&mut self.core, from, (g, r), at);
                                }
                            }
                            // Before the node gives the cores their mailboxes: at once.
                            (Some(target), None) => {
                                let at = (self.now, self.wall_ms);
                                data.run_remote(&mut self.core, from, target, at);
                            }
                        }
                    }
                    (Ok(Request::Catalog(body)), _) => {
                        let op = match self.is_leader() {
                            true => self.core.propose(GROUP0, &body, self.now).ok(),
                            false => None,
                        };
                        if let Some(answer) = self.catalog.remote(op, (f.from, f.req)) {
                            self.core.answer_forward(f.from, f.req, Bytes::from_vec(answer));
                        }
                    }
                    (Ok(Request::KillSessions(scope)), _) => {
                        if let Some(sessions) = &self.sessions {
                            kill_local(sessions, &scope);
                        }
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                    (Ok(Request::Checksum(r)), Some(data)) => {
                        data.on_checksum_report(&r);
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                    (Ok(Request::Rebuild(g)), Some(data)) => {
                        data.rebuild(g);
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                    // An empty answer is a "no" (a core without the ranges).
                    (Ok(Request::MergeProbe { range, merge }), Some(data)) => {
                        data.on_merge_probe(
                            &mut self.core,
                            (f.from, f.req),
                            (range, merge),
                            self.now,
                        );
                    }
                    // A `Meta2` range's leader takes it; anyone else drops it and the sender
                    // tries again.
                    (Ok(Request::Meta2 { group, entry }), _) => {
                        if self.core.status(group).is_some_and(|s| s.role == Role::Leader)
                            && Meta2Command::decode(&entry).is_ok()
                        {
                            let _ = self.core.propose(group, &entry, self.now);
                        }
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                    // The node's HTTP port answers it, then core 0 sends the answer
                    // ([`NodeMsg::HttpAnswer`]); without a port, an empty answer.
                    // So does the port of the relational sessions.
                    (Ok(request @ (Request::Http(_) | Request::Rel(_))), _) => {
                        let (slot, body) = match request {
                            Request::Rel(body) => (&self.rel_forwards, body),
                            Request::Http(body) => (&self.http_forwards, body),
                            _ => (&None, Vec::new()),
                        };
                        let handed = slot.as_ref().is_some_and(|h| h.hand(f.from, f.req, body));
                        if !handed {
                            self.core.answer_forward(f.from, f.req, Bytes::new());
                        }
                    }
                    (Ok(Request::CurrentOps), _) => {
                        let answer = self.own_operations();
                        self.core.answer_forward(f.from, f.req, Bytes::from_vec(answer));
                    }
                    (Ok(Request::Gate(want)), _) => {
                        let held = self.routes.as_ref().is_some_and(|r| r.gate() == want);
                        let answer = vec![if held { GATE_HELD } else { GATE_BEHIND }];
                        self.core.answer_forward(f.from, f.req, Bytes::from_vec(answer));
                    }
                    (
                        Ok(
                            Request::Fetch(_)
                            | Request::Data(_)
                            | Request::Checksum(_)
                            | Request::Rebuild(_)
                            | Request::MergeProbe { .. },
                        )
                        | Err(_),
                        _,
                    ) => {
                        self.core.answer_forward(f.from, f.req, Bytes::new());
                    }
                }
            }
        }
    }

    /// Writes what the ranges of this core dropped in a rollback to their rollback files; Group 0
    /// has none (its entries are no data).
    fn roll_back(&mut self) {
        let rolled = self.core.take_rolled_back();
        if rolled.is_empty() {
            return;
        }
        let ranges: Vec<_> = rolled
            .into_iter()
            .filter(|(g, _)| self.core.state_machine(*g).and_then(CoreSm::range).is_some())
            .collect();
        let internal = rollback_files(&ranges, self.wall_ms);
        let empty = BTreeMap::new();
        let uuids = self.data.as_ref().map_or(&empty, DataCore::collections);
        self.rollback.add(reference_layout(internal, uuids));
    }

    /// An operation of the core ended.
    fn op_done(&mut self, op: OpId, result: Result<Done<CoreOutput>, OpError>) {
        // An order of the balancer that Group 0 refused goes out again at the next round: the
        // log says so, or nothing would (007 FR-010).
        if self.balance_op == Some(op) {
            let busy = self
                .balance_refusals
                .replicas_order()
                .and_then(|(g, epoch)| self.group0().map(|sm| sm.busy_causes(g, epoch)))
                .unwrap_or_default();
            if let Some((level, line)) = self.balance_refusals.answered(&result, &busy) {
                crate::log::defer_at(level, line);
            }
        }
        let mine = |slot: &mut Option<OpId>| {
            let hit = *slot == Some(op);
            if hit {
                *slot = None;
            }
            hit
        };
        if mine(&mut self.bootstrap)
            || mine(&mut self.promoting)
            || mine(&mut self.addr_update)
            || mine(&mut self.boot_op)
            || mine(&mut self.tags_op)
            || mine(&mut self.voting_op)
            || mine(&mut self.versions_op)
            || mine(&mut self.inference_op)
            || mine(&mut self.builtin_op)
            || mine(&mut self.create_op)
            || mine(&mut self.balance_op)
            || mine(&mut self.reassign_op)
            || self.group0_ops.remove(&op)
        {
            return;
        }
        if self.kills.owns(op) {
            self.kills.on_done(op, matches!(result, Ok(Done::Forwarded(_))));
            return;
        }
        if self.op_lists.owns(op) {
            let answer = match &result {
                Ok(Done::Forwarded(b)) => Some(b[..].to_vec()),
                _ => None,
            };
            self.op_lists.on_done(op, answer);
            return;
        }
        // A node that answers 0 is behind; one that does not answer is down, and one that answers
        // nothing speaks a protocol without the question: neither counts.
        if self.gates.owns(op) {
            let behind = matches!(&result, Ok(Done::Forwarded(b)) if b[..] == [GATE_BEHIND]);
            self.gates.on_done(op, !behind);
            return;
        }
        if let Some((step, reply)) = self.joins.remove(&op) {
            self.join_step(step, reply, result);
            return;
        }
        if self.catalog.owns(op) {
            let commit = self.core.status(GROUP0).map_or(0, |s| s.hard_state.commit);
            if let Some(Some((node, req, body))) = self.catalog.on_done(op, result, commit) {
                self.core.answer_forward(node, req, body);
            }
            return;
        }
        if let Some(data) = &mut self.data {
            data.on_done(&mut self.core, op, result, self.now);
        }
    }
}

/// Whether `cmd` changes users or roles (013 FR-012), so that it answers only once fenced: every
/// node applied it or lost its lease. One that takes privileges away must not answer while a node
/// still authorizes with the old ones; one that makes a user, or makes it again with another
/// password, must not answer while a node would still refuse its login. The drivers sign in through
/// any node: the Ruby driver's runner made its user through one node and got
/// `AuthenticationFailed` from another whose copy of Group 0 was behind (026 drivers' battery,
/// 7-12-2026).
fn changes_principals(cmd: &Group0Command) -> bool {
    match cmd {
        Group0Command::Idempotent { cmd, .. } => changes_principals(cmd),
        Group0Command::Security(ops) => !ops.is_empty(),
        _ => false,
    }
}

/// Whether the peers silent now (`now`, each once) are not exactly `known`, the ones silent at the last tick; read
/// without allocating, as every tick asks (025 FR-084).
fn silences_changed(now: impl Iterator<Item = NodeId>, known: &BTreeSet<NodeId>) -> bool {
    let mut count = 0_usize;
    for node in now {
        if !known.contains(&node) {
            return true;
        }
        count += 1;
    }
    count != known.len()
}

/// Whether Group 0's leader takes `cmd` forwarded by node `from`: a node's own `SetNodeAddrs`,
/// `NodeBoot` and `SetNodeTags`, what a range's leader asks for its range (`ReplicasSettled`,
/// the split, the core change and the merge with their completions: Group 0 checks the epoch,
/// the bounds and the intent it recorded), and a range leader's publication of itself
/// (`SetLeaderHint` with its term; a request, term 0, is the balancer's). A core change led from
/// a node that did not lead Group 0 was never completed, and its range stayed busy: no replica
/// could be added to it (007 FR-011).
fn forward_allowed(cmd: &Group0Command, from: NodeId) -> bool {
    match cmd {
        Group0Command::SetNodeAddrs { node, .. }
        | Group0Command::NodeBoot { node, .. }
        | Group0Command::SetNodeTags { node, .. }
        | Group0Command::SetNodeVoting { node, .. }
        | Group0Command::ArchiveKey { node, .. }
        | Group0Command::SetNodeInference { node, .. } => *node == from,
        // A node records its own versions only (007 FR-027).
        Group0Command::SetSetting { key, .. } => *key == crate::node_versions::key(from),
        Group0Command::SetLeaderHint { node, term, .. } => *node == from && *term > 0,
        Group0Command::ReplicasSettled { .. }
        | Group0Command::SplitRange { .. }
        | Group0Command::CompleteSplit { .. }
        | Group0Command::RelocateRange { .. }
        | Group0Command::CompleteRelocate { .. }
        | Group0Command::MergeRanges { .. }
        | Group0Command::CompleteMerge { .. }
        | Group0Command::AbortMerge { .. } => true,
        _ => false,
    }
}

/// Counts as `stage` the time since `began` (012 FR-015): a part of a core's turn.
fn took(stage: Stage, began: Instant) {
    let nanos = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    teseladb_stages::record(stage, nanos);
}

/// Documents past which a scan is long: more than a cursor's first batch.
const LONG_SCAN_DOCS: u32 = 101;

/// The service class of a request for a range (012 FR-030): scans of more than
/// [`LONG_SCAN_DOCS`] documents (the pages of aggregations and large finds) and backup pieces go
/// behind the document operations and transactions.
fn remote_class(req: &RemoteReq) -> ServiceClass {
    let long = |limit: u32| limit > LONG_SCAN_DOCS;
    match req {
        RemoteReq::Scan { limit, .. } | RemoteReq::FollowerScan { limit, .. } if long(*limit) => {
            ServiceClass::Background
        }
        RemoteReq::ReadWith { scan: Some((_, limit)), .. } if long(*limit) => {
            ServiceClass::Background
        }
        RemoteReq::ScanRows(scan) if long(scan.limit) => ServiceClass::Background,
        // A filtered part is a scan; an aggregation's part reads a whole range's part, behind
        // the document operations.
        RemoteReq::Pushed {
            work: crate::pushed::Work::Filter(_) | crate::pushed::Work::FilterAt(..),
            limit,
            ..
        } if !long(*limit) => ServiceClass::Foreground,
        RemoteReq::BackupFetch { .. } | RemoteReq::Pushed { .. } => ServiceClass::Background,
        _ => ServiceClass::Foreground,
    }
}

/// The service class of a request of the node's handle for a range (012 FR-030).
fn data_class(req: &DataReq) -> ServiceClass {
    match req {
        DataReq::Remote(_, req) | DataReq::At(_, _, req) => remote_class(req),
        // The span of the document keys of an index scan (a fold with a cap, 010 FR-034) is
        // the work of the batches of keys that scan would send, which run with the document
        // operations: in the background's queue the aggregation waited for the slowest of
        // its cores (002 run n2: 5.9 ms an aggregation, the parts' wait with a p90 of 1 ms).
        DataReq::Folds(_, _, Fold(_, Some(_))) | DataReq::FoldsAt(_, _, Fold(_, Some(_)), _) => {
            ServiceClass::Foreground
        }
        // The same span, with its entries read by the core first.
        DataReq::FoldsByIndex(..) => ServiceClass::Foreground,
        // An aggregation's part reads a whole range's part: behind the document operations.
        DataReq::Partial(..)
        | DataReq::Folds(..)
        | DataReq::FoldsAt(..)
        | DataReq::FoldsNext(_) => ServiceClass::Background,
        _ => ServiceClass::Foreground,
    }
}

impl CoreLogic for NodeLogic {
    type Msg = NodeMsg;

    fn tick(&mut self, now: Nanos, wall_ms: u64) {
        let began = Instant::now();
        self.now = now;
        self.wall_ms = wall_ms;
        self.core.on_tick(now, wall_ms);
        crate::leader_log::tell(self.core.node_id(), self.core.take_leader_changes());
        let silenced = self.core.take_silenced();
        if !silenced.is_empty() {
            crate::link_log::tell_silent(self.core.node_id(), self.core.core_index(), silenced);
        }
        let due = self.me.is_some() && self.liveness.due(now);
        let load = self.node_load(now, due);
        self.publish_presence();
        self.publish_roles();
        if let Some((me, _)) = &self.me {
            let out = self.liveness.tick_with(&mut self.core, (*me, load), now, wall_ms);
            self.outbound.extend(out);
            let out = self.authz.tick(&mut self.core, *me, now);
            self.outbound.extend(out);
        }
        self.bootstrap();
        self.create_root();
        self.clustertime_keys();
        self.update_addrs();
        self.announce_voting();
        self.announce_boot();
        self.announce_tags();
        self.announce_versions();
        self.announce_inference();
        self.register_builtins();
        self.sync_tags();
        self.sync_cluster_flags();
        self.create_range();
        self.balance();
        self.reassign_primary();
        self.promote();
        self.meta2_step();
        self.rollback.tick(now);
        self.data_step();
        self.sql_memory();
        self.sql_silences();
        self.sync_desc();
        self.sync_peers();
        self.sync_learners();
        took(Stage::CoreTick, began);
    }

    fn hold_background(&mut self, hold: bool) {
        if let Some(data) = &mut self.data {
            data.hold_background(hold);
        }
    }

    fn poll_io(&mut self, now: Nanos) -> Option<(IoOp, IoClass)> {
        self.now = now;
        // The log drops the entries of a rollback only once their files are durable (005
        // FR-010): until then the core issues no disk operation.
        if self.rollback.idle() {
            self.core.rollback_durable();
        }
        if let Some(op) = self.core.poll_io(now) {
            self.io.push_back((IoSlot::Log, Some(op.without_data())));
            return Some((op, IoClass::Log));
        }
        if let Some(op) = self.rollback.poll_io() {
            self.io.push_back((IoSlot::Rollback, Some(op.without_data())));
            return Some((op, IoClass::Log));
        }
        let data = self.data.as_mut()?;
        let began = Instant::now();
        let next = data.poll_io(&mut self.core, now);
        took(Stage::CoreLsmWork, began);
        // Completions that came with it (an export, an ingestion) may have moved the core.
        self.pump();
        let (op, owner, class) = next?;
        let slot = match class {
            IoClass::Background => IoSlot::Background(owner),
            IoClass::Log | IoClass::Data => IoSlot::Data(owner),
        };
        self.io.push_back((slot, apart(&op)));
        Some((op, class))
    }

    fn on_io_done(&mut self, done: IoDone, class: IoClass, now: Nanos) {
        self.now = now;
        let began = Instant::now();
        match take_slot(&mut self.io, &done, class) {
            IoSlot::Log => {
                self.core.on_io_done(done, now);
                took(Stage::CoreLogDone, began);
            }
            IoSlot::Rollback => self.rollback.on_io_done(&done, now),
            IoSlot::Data(owner) | IoSlot::Background(owner) => {
                let data = self.data.as_mut().expect("the owner of a data operation");
                data.on_io_done(&mut self.core, owner, done, now);
                took(Stage::CoreDataDone, began);
            }
        }
        self.data_step();
    }

    fn next_deadline(&self) -> Option<Nanos> {
        // Background work of the LSM that waits for no disk operation goes on in the next
        // turn, without sleeping (004 FR-030).
        if self.data.as_ref().is_some_and(DataCore::has_more) {
            return Some(self.now);
        }
        self.core.next_deadline()
    }

    fn io_settled(&self) -> bool {
        // The log waits for the rollback files (005 FR-010), so both go to disk before a stop.
        self.core.writes_settled() && self.rollback.idle()
    }

    fn wake(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        self.wall_ms = wall_ms;
        self.core.on_wake(now, wall_ms);
    }

    fn clock(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        self.wall_ms = wall_ms;
        self.core.on_clock(now, wall_ms);
    }

    fn runnable(&self) -> bool {
        self.data.as_ref().is_some_and(DataCore::runnable)
    }

    fn resume(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        self.wall_ms = wall_ms;
        if let Some(data) = &mut self.data {
            data.resume(&mut self.core, now);
        }
    }

    fn resting(&self) -> bool {
        // Every group at rest, nothing in the host and nothing on its way to the disk: the
        // node's own periodic duties are timed in `Nanos` and tolerate the longer tick (H-037).
        self.core.all_quiesced() && self.io_settled() && self.data.as_ref().is_none_or(|d| d.idle())
    }

    fn on_peer(&mut self, from: NodeId, msg: PeerMsg, now: Nanos) {
        self.now = now;
        // The native SQL's frames go to their statement's endpoints, on whichever shard they run (025 FR-046).
        let msg = match msg {
            PeerMsg::Sql(frame) => return crate::sql_exchange::deliver(from, frame),
            // Embedding on another node (026 FR-083): the requests go to the inference threads, the answers to the
            // request that waits for them.
            PeerMsg::Infer(frame) => return crate::embed_remote::deliver(from, frame),
            PeerMsg::RangeRetire { group } => return self.retire_range(group),
            other => other,
        };
        let msg = match &self.me {
            Some((me, _)) => {
                let me = *me;
                let msg = match self.authz.on_peer(&self.core, msg, now) {
                    Ok(out) => {
                        self.outbound.extend(out);
                        return self.pump();
                    }
                    Err(m) => m,
                };
                match self.liveness.on_peer(&mut self.core, me, msg, now, self.wall_ms) {
                    Some(m) => m,
                    None => return self.pump(),
                }
            }
            None => msg,
        };
        if let Some(frame) = from_wire(msg) {
            self.core.on_peer_message(from, frame, now);
            self.forward_strays();
            self.data_step();
        }
    }

    fn service_class(&self, msg: &NodeMsg) -> ServiceClass {
        match msg {
            NodeMsg::Data(req, _) | NodeMsg::AdmittedData(req, _) => data_class(req),
            NodeMsg::Forwarded(_, _, req) | NodeMsg::Relayed(_, _, req, _) => remote_class(req),
            _ => ServiceClass::Foreground,
        }
    }

    fn refuse_overloaded(&mut self, msg: NodeMsg) -> Option<NodeMsg> {
        // 012 FR-029: the clients' requests are refused while the core's queue wait stays high;
        // the node's own status, cut and size questions still run, and so do the reads of a SQL
        // statement already running (`AdmittedData`).
        match msg {
            NodeMsg::Data(
                DataReq::Put { .. }
                | DataReq::Get { .. }
                | DataReq::Remote(..)
                | DataReq::At(..)
                | DataReq::Partial(..)
                | DataReq::Folds(..)
                | DataReq::FoldsAt(..)
                | DataReq::FoldsByIndex(..),
                reply,
            ) => {
                let _ = reply.send(Err(RangeError::Overloaded));
                None
            }
            NodeMsg::Forwarded(from, _, _) => {
                DataCore::refuse_remote(&mut self.core, from);
                self.pump();
                None
            }
            NodeMsg::Relayed(from, _, _, via) => {
                self.relay_answer(via, from, DataCore::overloaded_answer());
                None
            }
            other => Some(other),
        }
    }

    fn on_message(&mut self, msg: NodeMsg, now: Nanos) {
        self.now = now;
        match msg {
            NodeMsg::Join(req, reply) => self.join(req, reply),
            NodeMsg::View(reply) => {
                let _ = reply.send(self.view());
            }
            NodeMsg::Drain(node, drain, reply) => {
                let voters = self.core.conf(GROUP0).map(|c| c.voters.clone()).unwrap_or_default();
                let cmd = self.group0().map(|sm| match drain {
                    true => teseladb_meta::drain::drain(sm, node),
                    false => teseladb_meta::drain::remove(sm, &voters, node),
                });
                let _ = reply.send(cmd);
            }
            NodeMsg::Data(req, reply) | NodeMsg::AdmittedData(req, reply) => match &mut self.data {
                Some(data) => {
                    let began = Instant::now();
                    data.request(&mut self.core, req, reply, (now, self.wall_ms));
                    took(Stage::CoreRequest, began);
                }
                None => {
                    let _ = reply.send(Err(RangeError::OutOfRange));
                }
            },
            NodeMsg::Forwarded(from, g, r) => match &mut self.data {
                Some(data) => {
                    let began = Instant::now();
                    data.run_remote(&mut self.core, from, (g, r), (now, self.wall_ms));
                    took(Stage::CoreRequest, began);
                }
                None => DataCore::refuse_remote(&mut self.core, from),
            },
            NodeMsg::Relayed(from, g, r, via) => match &mut self.data {
                Some(data) => {
                    let began = Instant::now();
                    data.run_relayed(&mut self.core, from, (g, r), via, (now, self.wall_ms));
                    took(Stage::CoreRequest, began);
                }
                None => self.relay_answer(via, from, DataCore::overloaded_answer()),
            },
            NodeMsg::Cores(cores) => {
                crate::sql_exchange::set_cores(&cores);
                self.cores = cores;
                self.sent_ranges = None;
                self.sync_desc();
                self.sync_peers();
            }
            NodeMsg::Peers(peers) => self.peers = peers,
            NodeMsg::SqlOut(to, msg) => self.outbound.push((to, msg)),
            NodeMsg::PermanentLearners(nodes) => self.core.set_permanent_learners(&nodes),
            NodeMsg::Catalog(req, reply) => self.catalog_request(req, reply),
            NodeMsg::KillSessions(scope, reply) => self.kill_sessions(scope, reply),
            NodeMsg::Compact(reply) => match &mut self.data {
                Some(data) => data.compact(reply),
                None => {
                    let _ = reply.send(0);
                }
            },
            NodeMsg::CompactEstimate(reply) => {
                let _ = reply.send(self.data.as_ref().map_or(0, DataCore::unused_file_bytes));
            }
            NodeMsg::GateEverywhere(want, reply) => self.gate_everywhere(want, reply),
            NodeMsg::CurrentOps(reply) => self.current_ops(reply),
            NodeMsg::ForwardHttp(to, body, reply) => {
                let b = Bytes::from_vec(crate::forward::Request::Http(body).encode());
                let op = self.core.forward(to, b, self.now);
                self.op_lists.start(vec![op], reply);
            }
            NodeMsg::OtherNodes(reply) => {
                let me = self.me.as_ref().map_or(NodeId(0), |(id, _)| *id);
                let _ = reply.send(self.live_others(me));
            }
            NodeMsg::AskRel(to, body, reply) => {
                let b = Bytes::from_vec(crate::forward::Request::Rel(body).encode());
                let op = self.core.forward(to, b, self.now);
                self.op_lists.start(vec![op], reply);
            }
            NodeMsg::HttpAnswer(to, req, body) => {
                self.core.answer_forward(to, req, Bytes::from_vec(body));
            }
            NodeMsg::Ranges(ranges) => {
                if let Some(data) = &mut self.data {
                    data.set_ranges(&ranges);
                }
            }
            NodeMsg::Group0(cmd) => {
                if let Some(op) = self.send_group0(cmd) {
                    self.group0_ops.insert(op);
                }
            }
            NodeMsg::Relocate(msg) => {
                if let Some(data) = &mut self.data {
                    data.on_relocate(&mut self.core, msg);
                }
            }
            NodeMsg::Stray(from, frame) => self.core.on_stray(from, frame, now),
            NodeMsg::RangeRetire(g) => {
                if let Some(data) = &mut self.data {
                    data.on_retire(g);
                }
            }
            NodeMsg::FetchFor(from, fetch, via) => match &mut self.data {
                Some(data) => data.on_fetch_for(&mut self.core, from, (fetch, via), now),
                None => {
                    self.relay_answer(via, from, Bytes::from_vec(FetchReply::NotReady.encode()))
                }
            },
            NodeMsg::FetchAnswer((to, req), body) => self.core.answer_forward(to, req, body),
            NodeMsg::OutsideReads(g) => {
                if let Some(data) = &mut self.data {
                    data.read_outside(g, now);
                }
                // The report only says when the range was last read outside the core, which keeps its group awake
                // (005 FR-028): the core looks at it at its next step, a tick away at most. A step of the core's
                // data after each report went over every range of the core and published all their views again,
                // and a scan reports about once for every ten milliseconds each of its ranges is read.
                return;
            }
        }
        self.data_step();
    }

    fn take_outbound(&mut self, out: &mut Vec<(NodeId, PeerMsg)>) {
        // End of the turn: one round per range for the reads its events registered. A single
        // voter answers them at once, and what that moves may register more.
        for _ in 0..READ_ROUND_PASSES {
            if !self.core.read_rounds_due() {
                break;
            }
            self.core.flush_read_rounds();
            self.data_step();
        }
        out.append(&mut self.outbound);
    }

    fn file_sends(&mut self, on: bool) {
        if let Some(data) = &mut self.data {
            data.set_file_sends(on);
        }
    }

    fn take_file_sends(&mut self, out: &mut Vec<(NodeId, teseladb_io::file_send::FileSend)>) {
        if let Some(data) = &mut self.data {
            data.take_file_sends(out);
        }
    }

    fn peer_addr(&self, node: NodeId) -> Option<String> {
        match self.group0() {
            Some(sm) => {
                let n = sm.nodes.get(&node)?;
                Some(String::from_utf8_lossy(&n.addrs.peer_addr).into_owned())
            }
            None => self.peers.get(&node).cloned(),
        }
    }

    fn peer_unreachable(&mut self, node: NodeId, why: &LinkDown) {
        // The node's log says why: a link between live nodes that drops is told from a node that
        // stopped.
        crate::link_log::tell(self.core.node_id(), self.core.core_index(), node, why);
        self.core.report_unreachable(node);
        // The SQL frames queued on the link went with it: the statements that exchange frames with it answer the loss
        // (025 FR-025, FR-055).
        crate::sql::peers::lost(node);
    }
}

/// Who issued the operation `done` answers: a log batch's sync ends when the drive's flush covering
/// it ends, and a log's maintenance runs on a thread of its own, maybe after later operations, so
/// each takes its own slot; anything else takes the oldest other one, as the disk thread answers it
/// in order.
fn take_slot(io: &mut VecDeque<(IoSlot, Option<IoOp>)>, done: &IoDone, class: IoClass) -> IoSlot {
    let at = match class {
        // The log's operations are matched by their value: the device log answers the WAL's
        // apart from the disk, which answers the snapshots' and the rollback's (012 FR-035).
        IoClass::Log => io.iter().position(|(slot, s)| {
            slot.class() == IoClass::Log && s.as_ref().is_some_and(|op| answers(op, done))
        }),
        // The data's and the background's by order, which the executor keeps in each class (012
        // FR-023), but those answered apart.
        IoClass::Data | IoClass::Background => {
            let synced = match done {
                IoDone::Ok(op) | IoDone::Err { op, .. } if answered_apart(op) => Some(op.clone()),
                _ => None,
            };
            io.iter().position(|(slot, s)| slot.class() == class && *s == synced)
        }
    };
    io.remove(at.expect("a disk operation in flight")).expect("found above").0
}

/// Whether `done` is the result of `op`.
fn answers(op: &IoOp, done: &IoDone) -> bool {
    match done {
        IoDone::Ok(o) | IoDone::Err { op: o, .. } => o == op,
        IoDone::Read { token, .. } => matches!(op, IoOp::ReadAt { token: t, .. } if t == token),
    }
}

/// The operation a slot keeps to be matched by, when its answer may come apart from the order
/// the disk thread runs in ([`answered_apart`]).
fn apart(op: &IoOp) -> Option<IoOp> {
    answered_apart(op).then(|| op.without_data())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use teseladb_io::engine::answer::{Receiver, channel};

    use teseladb_auth::fence::AUTH_LEASE_MS;
    use teseladb_meta::group0::{GROUP0, Group0Error};
    use teseladb_meta::indexes::{IndexCommand, IndexState};
    use teseladb_meta::liveness::NODE_HEARTBEAT;
    use teseladb_meta::security::{Expect, Principal, SecurityOp};
    use teseladb_multiraft::{CoreConfig, GroupDesc};
    use teseladb_raftlog::{CoreStore, Disk, MemDisk, StorageConfig};

    use super::*;

    const TICK: Nanos = Nanos::from_millis(10);

    fn addr(id: u64) -> String {
        format!("127.0.0.1:{}", 7000 + id)
    }

    fn addrs(id: u64) -> NodeAddrs {
        NodeAddrs {
            name: addr(id).into_bytes(),
            peer_addr: addr(id).into_bytes(),
            cores: 1,
            ..NodeAddrs::default()
        }
    }

    fn request(id: u64, name: &str) -> JoinRequest {
        JoinRequest {
            name: name.to_owned(),
            peer_addr: addr(id),
            http_addr: String::new(),
            native_addr: String::new(),
            cores: 0,
            inference: Vec::new(),
        }
    }

    /// How many ranges of documents there are: the relational space has its own.
    fn documents(sm: &Group0Sm) -> usize {
        let end = teseladb_meta::bootstrap::DATA_END;
        sm.ranges.values().filter(|r| r.start.as_slice() < &end[..]).count()
    }

    /// Nodes of one core each, over `MemDisk`, in logical time; frames go straight to their node,
    /// except to a node restarted on another port: as with the real transport, only a node that has
    /// its new address in Group 0, or that heard from it (its `Hello` on an incoming connection),
    /// reaches it.
    struct Cluster {
        nodes: Vec<(NodeId, NodeLogic, MemDisk)>,
        now: Nanos,
        /// Nodes restarted on another port, with that port.
        moved: BTreeMap<NodeId, String>,
        /// Nodes cut off from the rest: their frames, both ways, are dropped without closing any
        /// connection (a partition with iptables `DROP`).
        cut: BTreeSet<NodeId>,
        /// (who, whom): `who` has had a message from `whom`, so it knows where `whom` listens.
        heard: BTreeSet<(NodeId, NodeId)>,
    }

    impl Cluster {
        fn new() -> Cluster {
            Cluster {
                nodes: Vec::new(),
                now: Nanos::ZERO,
                moved: BTreeMap::new(),
                cut: BTreeSet::new(),
                heard: BTreeSet::new(),
            }
        }

        fn add(&mut self, id: u64, group0: Option<GroupDesc>, founder: bool) {
            let mut disk = MemDisk::new();
            let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
            let mut core = MultiRaftCore::new(CoreConfig::new(NodeId(id), 0), store, id);
            if let Some(desc) = group0 {
                core.create_group(desc, CoreSm::Group0(Group0Sm::default())).unwrap();
            }
            let founder = founder.then(|| ([7; 16], addrs(id)));
            self.nodes.push((NodeId(id), NodeLogic::new(core, founder, None), disk));
        }

        /// Adds node `id` with a data core over its disk (one core: Group 0 and the ranges).
        fn add_with_data(&mut self, id: u64, group0: GroupDesc, founder: bool) {
            use std::cell::RefCell;
            use std::rc::Rc;
            let mut disk = MemDisk::new();
            let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
            let cfg = CoreConfig::new(NodeId(id), 0);
            let clock = cfg.clock.clone();
            let mut core = MultiRaftCore::new(cfg, store, id);
            core.create_group(group0, CoreSm::Group0(Group0Sm::default())).unwrap();
            let lcfg = teseladb_lsm::LsmConfig { dir: "core-00/lsm".into(), ..Default::default() };
            let lsm =
                Rc::new(RefCell::new(teseladb_lsm::Lsm::recover(&lcfg, &mut disk).unwrap().0));
            let transfers = crate::transfer::Transfers::new(NodeId(id), "core-00/t".into(), id);
            let data = DataCore::new(NodeId(id), 0, lsm, clock, transfers, 1 << 30);
            let founder = founder.then(|| ([7; 16], addrs(id)));
            let logic = NodeLogic::new(core, founder, None).with_data(data);
            self.nodes.push((NodeId(id), logic, disk));
        }

        /// Asks node `id`'s data core and runs the cluster until it answers.
        fn data(&mut self, id: u64, req: DataReq) -> Result<crate::data::DataReply, RangeError> {
            let (tx, rx) = channel();
            let now = self.now;
            self.logic(id).on_message(NodeMsg::Data(req, tx), now);
            for _ in 0..500 {
                if let Ok(r) = rx.try_recv() {
                    return r;
                }
                self.step();
            }
            panic!("no answer");
        }

        /// Restarts node `id` from its disk, listening now at `peer` (`me` set, as in a node).
        fn restart(&mut self, id: u64, peer: &str) {
            let at = self.nodes.iter().position(|(n, ..)| n.0 == id).expect("a node");
            let (_, _, mut disk) = self.nodes.remove(at);
            let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
            let mut core = MultiRaftCore::new(CoreConfig::new(NodeId(id), 0), store, id + 50);
            let recovered = GroupDesc { group: GROUP0, voters: Vec::new(), learners: Vec::new() };
            core.create_group(recovered, CoreSm::Group0(Group0Sm::default())).unwrap();
            let me = NodeAddrs {
                name: addr(id).into_bytes(),
                peer_addr: peer.into(),
                cores: 1,
                ..NodeAddrs::default()
            };
            self.nodes.push((NodeId(id), NodeLogic::new(core, None, Some((NodeId(id), me))), disk));
            self.moved.insert(NodeId(id), peer.to_owned());
            self.heard.retain(|(_, whom)| whom.0 != id);
        }

        /// The inter-node address Group 0 has for `of`, as node `at` sees it.
        fn peer_of(&mut self, at: u64, of: u64) -> Option<String> {
            self.logic(at).peer_addr(NodeId(of))
        }

        fn found(&mut self) {
            let desc = GroupDesc { group: GROUP0, voters: vec![NodeId(1)], learners: Vec::new() };
            self.add(1, Some(desc), true);
        }

        fn logic(&mut self, id: u64) -> &mut NodeLogic {
            &mut self.nodes.iter_mut().find(|(n, ..)| n.0 == id).expect("a node").1
        }

        /// Delivers a message to a node and runs its I/O.
        fn deliver(&mut self, to: NodeId, msg: PeerMsg, from: NodeId) {
            if self.cut.contains(&to) || self.cut.contains(&from) {
                return;
            }
            if let Some(port) = self.moved.get(&to).cloned()
                && !self.heard.contains(&(from, to))
                && self.peer_of(from.0, to.0).as_deref() != Some(port.as_str())
            {
                return;
            }
            self.heard.insert((to, from));
            let now = self.now;
            if let Some((_, l, _)) = self.nodes.iter_mut().find(|(n, ..)| *n == to) {
                l.on_peer(from, msg, now);
            }
        }

        fn step(&mut self) {
            self.now = self.now + TICK;
            let now = self.now;
            let mut sent = Vec::new();
            for (id, l, disk) in &mut self.nodes {
                l.tick(now, now.0 / 1_000_000);
                while let Some((op, class)) = l.poll_io(now) {
                    let done = disk.execute(op);
                    l.on_io_done(done, class, now);
                }
                let mut out = Vec::new();
                l.take_outbound(&mut out);
                sent.extend(out.into_iter().map(|(to, m)| (*id, to, m)));
            }
            for (from, to, m) in sent {
                self.deliver(to, m, from);
            }
        }

        fn run_until(&mut self, mut ok: impl FnMut(&mut Cluster) -> bool) {
            for _ in 0..2_000 {
                if ok(self) {
                    return;
                }
                self.step();
            }
            panic!("never happened");
        }

        fn join(&mut self, at: u64, req: JoinRequest) -> Receiver<Result<JoinAccepted, String>> {
            let (tx, rx) = channel();
            let now = self.now;
            self.logic(at).on_message(NodeMsg::Join(req, tx), now);
            rx
        }

        fn answer(
            &mut self,
            rx: &Receiver<Result<JoinAccepted, String>>,
        ) -> Result<JoinAccepted, String> {
            let mut got = None;
            self.run_until(|_| {
                got = rx.try_recv().ok();
                got.is_some()
            });
            got.expect("an answer")
        }

        /// Joins node `id` through `at` and adds it with the voters it was given.
        fn join_node(&mut self, at: u64, id: u64) -> JoinAccepted {
            let rx = self.join(at, request(id, &addr(id)));
            let a = self.answer(&rx).expect("accepted");
            let voters = a.voters.iter().map(|(n, _)| *n).collect();
            self.add(
                id,
                Some(GroupDesc { group: GROUP0, voters, learners: vec![a.node_id] }),
                false,
            );
            a
        }
    }

    /// Core 0 never waits for another core (012 FR-005): when the other core's mailbox is full it
    /// keeps what did not go and sends it on a later turn.
    #[test]
    fn core_zero_sends_again_what_a_full_mailbox_gave_back() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        // Queues the test drains by hand.
        let (own, _own_rx) = teseladb_io::engine::core_channel();
        // Room for one message: the ranges go, the peers come back full.
        let (other, mut other_rx) = teseladb_io::engine::core_channel_with(1);
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Cores(vec![own, other]), now);
        let mut got = Vec::new();
        other_rx.drain_into(&mut got);
        assert!(matches!(got.as_slice(), [CoreInput::App(NodeMsg::Ranges(_))]), "{got:?}");
        got.clear();
        c.run_until(|_| {
            other_rx.drain_into(&mut got);
            got.iter().any(|m| matches!(m, CoreInput::App(NodeMsg::Peers(_))))
        });
    }

    /// 025 FR-084: a tick whose silent peers are those of the tick before (none, or a node that stays down) changes
    /// nothing and allocates nothing; one that gains or loses a silent peer does.
    #[test]
    fn the_silent_peers_change_only_when_one_turns_silent_or_is_heard_again() {
        let known: BTreeSet<NodeId> = [NodeId(2), NodeId(4)].into_iter().collect();
        let none = BTreeSet::new();
        assert!(!silences_changed(std::iter::empty(), &none), "nobody silent, as before");
        assert!(
            !silences_changed([NodeId(2), NodeId(4)].into_iter(), &known),
            "the same peers stay down"
        );
        assert!(
            silences_changed([NodeId(2), NodeId(3), NodeId(4)].into_iter(), &known),
            "one more"
        );
        assert!(silences_changed([NodeId(2)].into_iter(), &known), "one heard again");
        assert!(silences_changed([NodeId(2), NodeId(5)].into_iter(), &known), "one for another");
        assert!(silences_changed([NodeId(9)].into_iter(), &none), "the first one");
    }

    #[test]
    fn every_node_records_its_tags_in_group_0() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let east = vec![("dc".to_owned(), "east".to_owned())];
        // The harness starts nodes without knowing their own number, as a node that joins does
        // until it is accepted.
        c.logic(1).me = Some((NodeId(1), addrs(1)));
        c.logic(1).tags = east.clone();
        c.run_until(|c| c.logic(1).group0().is_some_and(|sm| sm.nodes[&NodeId(1)].tags == east));
        // A node that is not Group 0's leader forwards its own.
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let west = vec![("dc".to_owned(), "west".to_owned()), ("rack".to_owned(), "r2".to_owned())];
        c.logic(2).me = Some((NodeId(2), addrs(2)));
        c.logic(2).tags = west.clone();
        c.run_until(|c| {
            c.logic(1)
                .group0()
                .and_then(|sm| sm.nodes.get(&NodeId(2)))
                .is_some_and(|n| n.tags == west)
        });
    }

    #[test]
    fn the_founder_creates_the_cluster_and_nodes_join_and_become_voters() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let v = c.logic(1).view();
        assert_eq!((v.cluster_id, v.role, v.leader), ([7; 16], Some(Role::Leader), NodeId(1)));
        assert_eq!(c.logic(1).peer_addr(NodeId(1)), Some(addr(1)));
        assert_eq!(c.logic(1).peer_addr(NodeId(9)), None);

        let a = c.join_node(1, 2);
        assert_eq!((a.node_id, a.cluster_id, a.cores), (NodeId(2), [7; 16], 1));
        assert_eq!(a.voters, vec![(NodeId(1), insecure_fingerprint(&addr(1)))]);
        c.run_until(|c| c.logic(1).view().voters == [NodeId(1), NodeId(2)]);
        c.run_until(|c| c.logic(2).view().bootstrapped);

        // Joining again from the same address gives back the same node, already a member.
        let rx = c.join(1, request(2, &addr(2)));
        assert_eq!(c.answer(&rx).expect("accepted").node_id, NodeId(2));
    }

    /// 026 T080 (FR-012): each node announces its inference in Group 0, a node that does not lead through Group 0's
    /// leader, and the leader registers a built-in model of the binary once both nodes announce it.
    #[test]
    fn each_node_announces_its_inference_and_a_builtin_model_enters_once_both_carry_it() {
        use teseladb_meta::embedding_models::{ListedModel, ModelKey, ModelState};
        let name = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
        let row = ListedModel { name: name.to_owned(), version: 1, sha256: [3; 32], builtin: true };
        let carries = crate::node_versions::inference(
            std::slice::from_ref(&row),
            crate::cli::EmbedOpts::default().model_memory_bytes,
        );
        let entry = teseladb_meta::embedding_models::ModelEntry {
            name: name.to_owned(),
            version: 1,
            level: teseladb_meta::embedding_models::ModelLevel::Static,
            kind: teseladb_meta::embedding_models::ModelKind::Embedding,
            executor: teseladb_embed::executor::STATIC_NAME.to_owned(),
            architecture: Vec::new(),
            sha256: [3; 32],
            dimensions: 256,
            matryoshka_dimensions: Vec::new(),
            tokenizer: 0,
            tokenizer_version: 1,
            max_tokens: 512,
            pooling: 1,
            normalize: true,
            query_prefix: String::new(),
            document_prefix: String::new(),
            license: "MIT".to_owned(),
            origin: "origin@1".to_owned(),
            source: teseladb_meta::embedding_models::ModelSource::Builtin,
            state: ModelState::Ready,
            pinned_by: BTreeMap::new(),
            memory_bytes: 0,
            operator_set: 0,
        };
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.logic(1).me = Some((NodeId(1), addrs(1)));
        c.logic(1).inference = carries.clone();
        c.logic(1).builtins = vec![entry.clone()];
        let announced =
            |c: &mut Cluster, n: u64, i: &teseladb_meta::embedding_models::NodeInference| {
                c.logic(1).group0().and_then(|sm| sm.embedding_models.nodes.get(&NodeId(n)))
                    == Some(i)
            };
        c.run_until(|c| announced(c, 1, &carries));
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        c.restart(2, &addr(2));
        let without = c.logic(2).inference.clone();
        assert!(
            without.listed.is_empty(),
            "this binary's list is empty until its built-ins are written"
        );
        c.run_until(|c| announced(c, 2, &without));
        let key = ModelKey { name: name.to_owned(), version: 1 };
        let in_catalog = |c: &mut Cluster| {
            c.logic(1).group0().and_then(|sm| sm.embedding_models.get(&key).map(|e| e.state))
        };
        assert_eq!(in_catalog(&mut c), None, "node 2 does not carry it");
        c.logic(2).inference = carries.clone();
        c.run_until(|c| announced(c, 2, &carries));
        c.run_until(|c| in_catalog(c) == Some(ModelState::Ready));
        // 026 T102 (FR-017, FR-030): the search index commands of node 2 check against this catalog, with the pin
        // of the model at node 2's chunker version.
        c.run_until(|c| c.logic(2).group0().and_then(|sm| sm.embedding_models.get(&key)).is_some());
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::EmbedCatalog(0), tx), now);
        let Ok(crate::catalog_ops::CatalogAnswer::EmbedCatalog(seen)) = rx.try_recv() else {
            panic!("node 2 answers with its copy")
        };
        assert_eq!(seen.models.len(), 1);
        assert_eq!((seen.models[0].name.as_str(), seen.models[0].state), (name, ModelState::Ready));
        let pins: Vec<_> = crate::embed_catalog::chunker_version()
            .map(|v| teseladb_meta::indexes::SearchModelPin::of(&entry, v))
            .into_iter()
            .collect();
        assert_eq!(seen.pins, pins);
        assert!(!seen.provider_configured && !seen.inference_threads);
        let own = Group0Command::SetNodeInference {
            node: NodeId(2),
            inference: Box::new(carries.clone()),
        };
        assert!(forward_allowed(&own, NodeId(2)));
        assert!(!forward_allowed(&own, NodeId(3)), "a node announces only its own");

        // 026 T082 (FR-017): a node without the built-in model, or that sends no inference (an earlier binary),
        // does not join and hears what it lacks; one that carries it joins.
        let lacking = crate::node_versions::inference(&[], 0);
        for inference in [lacking.to_bytes(), Vec::new(), vec![1]] {
            let rx = c.join(1, JoinRequest { inference, ..request(3, &addr(3)) });
            let refused = c.answer(&rx).expect_err("refused");
            assert!(
                refused.starts_with(teseladb_meta::group0::JOIN_REFUSED)
                    || refused.starts_with("InvalidJoinRequest"),
                "{refused}"
            );
        }
        let rx = c.join(1, JoinRequest { inference: lacking.to_bytes(), ..request(3, &addr(3)) });
        let refused = c.answer(&rx).expect_err("refused");
        assert!(refused.contains(&format!("the built-in model {name} version 1")), "{refused}");
        assert!(c.logic(1).group0().is_some_and(|sm| !sm.nodes.contains_key(&NodeId(3))));
        let rx = c.join(1, JoinRequest { inference: carries.to_bytes(), ..request(3, &addr(3)) });
        assert_eq!(c.answer(&rx).expect("accepted").node_id, NodeId(3));
    }

    #[test]
    fn each_node_records_the_versions_it_runs_in_group0() {
        use crate::node_versions::{key, ours};
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let recorded = |c: &mut Cluster, n: u64| {
            let sm = c.logic(1).group0().cloned();
            sm.and_then(|sm| sm.settings.get(&key(NodeId(n))).cloned()) == Some(ours())
        };
        assert!(!recorded(&mut c, 2), "a node that does not know itself records nothing");
        // Started as a node does, knowing who it is: it records them through Group 0's leader.
        c.restart(2, &addr(2));
        c.run_until(|c| recorded(c, 2));
        // 025 FR-084: the record is built once and kept, not rebuilt on every tick.
        assert_eq!(c.logic(2).versions_record, Some((key(NodeId(2)), ours())));
        let built = c.logic(2).versions_record.as_ref().map(|(_, v)| v.as_ptr());
        c.step();
        assert_eq!(
            c.logic(2).versions_record.as_ref().map(|(_, v)| v.as_ptr()),
            built,
            "the same bytes, not a new copy"
        );
        assert!(forward_allowed(
            &Group0Command::SetSetting { key: key(NodeId(2)), value: ours() },
            NodeId(2)
        ));
        assert!(!forward_allowed(
            &Group0Command::SetSetting { key: key(NodeId(1)), value: ours() },
            NodeId(2)
        ));
    }

    #[test]
    fn an_entry_an_earlier_node_does_not_read_is_not_proposed_while_that_node_runs() {
        use crate::node_versions::{key, ours};
        use teseladb_meta::catalog::CatalogCommand;
        use teseladb_meta::group0::{SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_FIELD_NAMES};
        use teseladb_meta::node_versions::{FORMAT, all_run};
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let record = |c: &mut Cluster, value: Vec<u8>| {
            let set = Group0Command::SetSetting { key: key(NodeId(2)), value };
            let now = c.now;
            c.logic(1).core.propose(GROUP0, &set.encode(), now).unwrap();
        };
        let every_node_reads =
            |c: &mut Cluster| c.logic(1).group0().is_some_and(|sm| all_run(sm, SNAPSHOT_VERSION));
        let names = || {
            CatalogReq::Write(CatalogCommand::AddFieldNames {
                collection: 9,
                dictionary: 1,
                names: vec![b"a".to_vec()],
            })
        };
        // Node 2 runs the version before the dictionaries of field names, which does not decode
        // their entry: it would stop applying Group 0 at it.
        let earlier = teseladb_bson::Document::new()
            .with(FORMAT, i64::from(SNAPSHOT_VERSION_WITHOUT_FIELD_NAMES))
            .to_bytes()
            .unwrap();
        record(&mut c, earlier);
        c.run_until(|c| !every_node_reads(c));
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(names(), tx), now);
        // Refused at once, before any round of Group 0: nothing went to its log.
        assert_eq!(
            rx.try_recv().ok(),
            Some(CatalogAnswer::Refused(Group0Error::NotEveryNodeRunsIt))
        );
        // Once node 2 runs this version the entry is proposed, and Group 0 answers it.
        record(&mut c, ours());
        c.run_until(every_node_reads);
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(names(), tx), now);
        assert_eq!(rx.try_recv().ok(), None, "the answer waits for Group 0");
        let mut answered = None;
        c.run_until(|_| {
            answered = rx.try_recv().ok();
            answered.is_some()
        });
        assert_ne!(answered, Some(CatalogAnswer::Refused(Group0Error::NotEveryNodeRunsIt)));
    }

    /// 025 FR-056: with a node of 0.2.2 (Group 0's format 22) in the cluster, the entries of
    /// kinds it does not know (`SetNodeVoting`, `ArchiveKey`) and the tenant limits whose
    /// switches it refuses are refused before they reach Group 0's log, where they would stop
    /// that node; once it runs this binary they go.
    #[test]
    fn the_entries_a_released_node_does_not_decode_wait_for_it_to_run_this_binary() {
        use crate::node_versions::{key, ours};
        use teseladb_meta::group0::{SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE};
        use teseladb_meta::node_versions::{FORMAT, all_run};
        use teseladb_meta::tenants::TenantLimits;
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let record = |c: &mut Cluster, value: Vec<u8>| {
            let set = Group0Command::SetSetting { key: key(NodeId(2)), value };
            let now = c.now;
            c.logic(1).core.propose(GROUP0, &set.encode(), now).unwrap();
        };
        let every_node_reads =
            |c: &mut Cluster| c.logic(1).group0().is_some_and(|sm| all_run(sm, SNAPSHOT_VERSION));
        let requests = || {
            let limits = TenantLimits { archive_enabled: true, ..TenantLimits::default() };
            vec![
                CatalogReq::SetNodeVoting { node: NodeId(2), voting: true },
                CatalogReq::ArchiveKey(Group0Command::ArchiveKey {
                    key_id: 1,
                    node: NodeId(1),
                    wrapped: vec![1; 40],
                    shared: Some(Vec::new()),
                }),
                CatalogReq::Security(Group0Command::SetTenantLimits { tenant: 2, limits }),
            ]
        };
        let released = teseladb_bson::Document::new()
            .with(FORMAT, i64::from(SNAPSHOT_VERSION_WITHOUT_ARCHIVE))
            .to_bytes()
            .unwrap();
        record(&mut c, released);
        c.run_until(|c| !every_node_reads(c));
        for req in requests() {
            let (tx, rx) = channel();
            let now = c.now;
            c.logic(1).on_message(NodeMsg::Catalog(req, tx), now);
            assert_eq!(
                rx.try_recv().ok(),
                Some(CatalogAnswer::Refused(Group0Error::NotEveryNodeRunsIt)),
                "refused at once, before any round of Group 0"
            );
        }
        record(&mut c, ours());
        c.run_until(every_node_reads);
        for req in requests() {
            let (tx, rx) = channel();
            let now = c.now;
            c.logic(1).on_message(NodeMsg::Catalog(req, tx), now);
            assert_eq!(rx.try_recv().ok(), None, "proposed: the answer waits for Group 0");
            let mut answered = None;
            c.run_until(|_| {
                answered = rx.try_recv().ok();
                answered.is_some()
            });
            assert_ne!(answered, Some(CatalogAnswer::Refused(Group0Error::NotEveryNodeRunsIt)));
        }
    }

    #[test]
    fn the_catalog_is_published_for_the_workers_before_a_change_of_it_is_answered() {
        use crate::catalog_ops::CatalogAnswer;
        // The workers read the catalog from the node's slot instead of asking core 0 for it on
        // every command (H-017 of the native tests: a round trip between threads each time). A
        // change is answered only once the slot holds it, so a client that creates a database and
        // uses it at once never reads the catalog before it.
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let routes = SharedRoutes::default();
        c.logic(1).routes = Some(routes.clone());
        c.run_until(|_| routes.catalog().is_some());
        let own = Arc::clone(&c.logic(1).group0().unwrap().catalog);
        assert!(Arc::ptr_eq(&routes.catalog().unwrap(), &own));
        // The record of a database answers once the authorization fence passes it (007 FR-001),
        // which runs on core 0 of a node that knows itself, as every real node does; the nodes of
        // this harness do not.
        if c.logic(1).me.is_none() {
            c.logic(1).me = Some((NodeId(1), NodeAddrs::default()));
        }
        let (tx, rx) = channel();
        let create = CatalogReq::Write(teseladb_meta::catalog::CatalogCommand::CreateDatabase {
            db: "probe".into(),
        });
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(create, tx), now);
        let mut answered = None;
        c.run_until(|_| {
            answered = rx.try_recv().ok();
            if answered.is_some() {
                // At the moment the answer leaves, the slot already has the database.
                assert!(routes.catalog().unwrap().dbs.contains_key("probe"));
            }
            answered.is_some()
        });
        assert!(matches!(answered, Some(CatalogAnswer::Done(_))), "{answered:?}");
    }

    /// 025 FR-083, FR-084: the cluster's flags of the archive and of the SQL frames read every node's versions record,
    /// so core 0 computes them once per index Group 0 applies, not on every tick: a tick at the same index leaves what
    /// the workers read as it is, and the next change of Group 0 publishes them again.
    #[test]
    fn the_cluster_flags_are_published_once_per_change_of_group0_not_on_every_tick() {
        use crate::catalog_ops::CatalogAnswer;
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        // The founder of this harness does not know itself and records no versions, and a node without a record keeps
        // the SQL frames' gate shut: its record goes to Group 0 as a node's own would.
        let record = |c: &mut Cluster, set: CatalogReq| {
            let (tx, rx) = channel();
            let now = c.now;
            c.logic(1).on_message(NodeMsg::Catalog(set, tx), now);
            let mut answered = None;
            c.run_until(|_| {
                answered = rx.try_recv().ok();
                answered.is_some()
            });
            answered
        };
        let versions = CatalogReq::SetSetting {
            key: crate::node_versions::key(NodeId(1)),
            value: crate::node_versions::ours(),
        };
        let answered = record(&mut c, versions);
        assert!(matches!(answered, Some(CatalogAnswer::Done(_))), "{answered:?}");
        let routes = SharedRoutes::default();
        c.logic(1).routes = Some(routes.clone());
        c.run_until(|_| routes.sql_frames());
        let applied = |c: &mut Cluster| c.logic(1).group0().map(|sm| sm.applied);
        // A sync at the index the flags were published at leaves the flag a worker reads as it was put. The syncs are
        // called here, between two steps: a step whose Group 0 applies nothing is not certain while the node's own
        // proposals (liveness, versions, ranges) go on, and a step's applies land after its tick's sync.
        c.logic(1).sync_cluster_flags();
        let at = applied(&mut c);
        assert_eq!(c.logic(1).flags_at, at);
        routes.publish_sql_frames(false);
        c.logic(1).sync_cluster_flags();
        assert!(!routes.sql_frames(), "a sync at the same index published the flags again");
        let set = CatalogReq::SetSetting { key: b"probe".to_vec(), value: b"1".to_vec() };
        let answered = record(&mut c, set);
        assert!(matches!(answered, Some(CatalogAnswer::Done(_))), "{answered:?}");
        c.run_until(|_| routes.sql_frames());
    }

    /// 025 FR-080, FR-084: core 0 lists the permanent learners from Group 0 once per index it applies, not on every
    /// tick. A core whose learners were changed behind core 0's back keeps them through ticks at the same index (core 0
    /// did not look again) and gets Group 0's again at its next change.
    #[test]
    fn the_permanent_learners_are_listed_once_per_change_of_group0_not_on_every_tick() {
        use crate::catalog_ops::CatalogAnswer;
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let (own, _own_rx) = teseladb_io::engine::core_channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Cores(vec![own]), now);
        let applied = |c: &mut Cluster| c.logic(1).group0().map(|sm| sm.applied);
        c.run_until(|c| {
            let at = applied(c);
            c.logic(1).learners_at.is_some() && c.logic(1).learners_at == at
        });
        assert_eq!(c.logic(1).sent_learners, Some(Vec::new()), "no node is non-voting");
        let stale = vec![NodeId(9)];
        c.run_until(|c| {
            let before = applied(c);
            c.logic(1).core.set_permanent_learners(&stale);
            c.logic(1).sent_learners = Some(stale.clone());
            c.step();
            applied(c) == before && c.logic(1).core.permanent_learners() == stale.as_slice()
        });
        let (tx, rx) = channel();
        let set = CatalogReq::SetSetting { key: b"probe".to_vec(), value: b"1".to_vec() };
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(set, tx), now);
        let mut answered = None;
        c.run_until(|_| {
            answered = rx.try_recv().ok();
            answered.is_some()
        });
        assert!(matches!(answered, Some(CatalogAnswer::Done(_))), "{answered:?}");
        c.run_until(|c| c.logic(1).core.permanent_learners().is_empty());
    }

    #[test]
    fn the_settings_are_published_for_the_workers_before_a_change_of_them_is_answered() {
        use crate::catalog_ops::CatalogAnswer;
        // As the catalog (H-017): every command read the cluster settings from core 0 with a
        // round trip between threads; the workers read them from the node's slot.
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let routes = SharedRoutes::default();
        c.logic(1).routes = Some(routes.clone());
        c.run_until(|_| routes.settings().is_some());
        let (tx, rx) = channel();
        let set = CatalogReq::SetSetting { key: b"probe".to_vec(), value: b"1".to_vec() };
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(set, tx), now);
        let mut answered = None;
        c.run_until(|_| {
            answered = rx.try_recv().ok();
            if answered.is_some() {
                let settings = routes.settings().unwrap();
                assert_eq!(
                    settings.get(b"probe".as_slice()).map(Vec::as_slice),
                    Some(b"1".as_slice())
                );
            }
            answered.is_some()
        });
        assert!(matches!(answered, Some(CatalogAnswer::Done(_))), "{answered:?}");
    }

    #[test]
    fn catalog_requests_without_a_cluster_or_a_leader_and_forwards_to_the_leader() {
        use crate::catalog_ops::CatalogAnswer;
        // A replica of Group 0 that has not seen the cluster created answers that it cannot.
        let mut c = Cluster::new();
        let lone = GroupDesc {
            group: GROUP0,
            voters: vec![NodeId(1), NodeId(9)],
            learners: vec![NodeId(5)],
        };
        c.add(5, Some(lone), false);
        let now = c.now;
        let user = teseladb_meta::security::Principal::User;
        let unbootstrapped = [
            CatalogReq::Read,
            CatalogReq::Settings,
            CatalogReq::Indexes(1),
            CatalogReq::SearchIndexes(1),
            CatalogReq::EmbedCatalog(0),
            CatalogReq::Principal { kind: user, db: "admin".into(), name: "u".into() },
            CatalogReq::Principals { kind: user, db: None },
            CatalogReq::Config("shards".into()),
            CatalogReq::Ddl(teseladb_hlc::Hlc { physical: 0, logical: 0 }),
        ];
        for req in unbootstrapped {
            let (tx, rx) = channel();
            c.logic(5).on_message(NodeMsg::Catalog(req, tx), now);
            assert!(matches!(rx.try_recv(), Ok(CatalogAnswer::Unavailable)));
        }
        // Without a known leader a change goes to a voter in turn.
        let (tx, _rx) = channel();
        let set = CatalogReq::SetSetting { key: b"k".to_vec(), value: b"v".to_vec() };
        c.logic(5).on_message(NodeMsg::Catalog(set.clone(), tx), now);
        let mut out = Vec::new();
        c.logic(5).take_outbound(&mut out);

        // On a cluster, a change asked on another node is forwarded to the leader, which answers
        // once it applied it; sessions killed on a node without any are answered all the same.
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(2).on_message(NodeMsg::Catalog(set, tx), now);
        let mut done = None;
        c.run_until(|_| {
            done = rx.try_recv().ok();
            done.is_some()
        });
        assert!(matches!(done, Some(CatalogAnswer::Done(None))), "{done:?}");
        // A change stream's empty entry moves node 2's last mark, which its catalog changes give
        // (014 FR-014).
        let zero = teseladb_hlc::Hlc { physical: 0, logical: 0 };
        let mark_of = |c: &mut Cluster| {
            let (tx, rx) = channel();
            c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::Ddl(zero), tx), now);
            match rx.try_recv() {
                Ok(CatalogAnswer::Ddl(_, floor, mark)) => (floor, mark),
                other => panic!("{other:?}"),
            }
        };
        let (floor, before) = mark_of(&mut c);
        assert_eq!(floor, zero);
        let (tx, rx) = channel();
        c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::Tick, tx), now);
        let mut ticked = None;
        c.run_until(|_| {
            ticked = rx.try_recv().ok();
            ticked.is_some()
        });
        assert!(matches!(ticked, Some(CatalogAnswer::Done(None))), "{ticked:?}");
        assert!(mark_of(&mut c).1 > before);
        let (tx, rx) = channel();
        c.logic(1).on_message(NodeMsg::KillSessions(KillScope::All, tx), now);
        c.run_until(|_| rx.try_recv().is_ok());
        // An operation's kill goes to its node alone, which answers.
        let (tx, rx) = channel();
        c.logic(1).on_message(NodeMsg::KillSessions(KillScope::Op { node: 2, op: 7 }, tx), now);
        c.run_until(|_| rx.try_recv().is_ok());
        // `currentOp` asks every other node for its operations: node 2 answers with its own.
        let shared = Arc::new(Shared::default());
        teseladb_wire::commands::hot::of(&shared).ops.begin(teseladb_wire::ops::Op {
            conn: 4,
            client: None,
            metadata: None,
            app_name: None,
            op: "query",
            ns: "d.c".to_owned(),
            command: teseladb_bson::Document::new().with("find", "c"),
            started_ms: 0,
            deadline_ms: None,
            killed: false,
            interrupt: None,
            user: None,
            tenant: 0,
            privileges: None,
            roles: None,
            desc: None,
            progress: None,
            metrics: None,
        });
        c.logic(2).sessions = Some(shared);
        c.logic(2).me = Some((NodeId(2), addrs(2)));
        let (tx, rx) = channel();
        c.logic(1).on_message(NodeMsg::CurrentOps(tx), now);
        let mut answers = None;
        c.run_until(|_| {
            answers = rx.try_recv().ok();
            answers.is_some()
        });
        let answers = answers.flatten().expect("every node answered");
        let ops: Vec<teseladb_bson::Value> = answers
            .iter()
            .flat_map(|a| {
                let doc = teseladb_bson::Document::from(
                    teseladb_bson::RawDoc::from_bytes(a).expect("a document"),
                );
                match doc.get("ops") {
                    Some(teseladb_bson::Value::Array(ops)) => ops.clone(),
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        let [teseladb_bson::Value::Document(op)] = &ops[..] else { panic!("{ops:?}") };
        assert_eq!(op.get("opid"), Some(&teseladb_bson::Value::from("node2:1")));
        assert_eq!(op.get("op"), Some(&teseladb_bson::Value::from("query")));
        // Users and roles: a user created through Group 0 is read and listed on every node. Every
        // change of them waits for the authorization fence, which core 0 of every real node
        // runs knowing itself; the nodes of this harness do not.
        for id in [1, 2] {
            if c.logic(id).me.is_none() {
                c.logic(id).me = Some((NodeId(id), NodeAddrs::default()));
            }
        }
        let user_doc = |name: &str| {
            teseladb_bson::Document::new()
                .with("_id", format!("admin.{name}"))
                .with("user", name)
                .with("db", "admin")
                .to_bytes()
                .unwrap()
        };
        let user = SecurityOp::put(Principal::User, Expect::Absent, user_doc("ana")).unwrap();
        let (tx, rx) = channel();
        let create = CatalogReq::Security(Group0Command::Security(vec![user.clone()]));
        c.logic(1).on_message(NodeMsg::Catalog(create, tx), now);
        c.run_until(|_| rx.try_recv().is_ok());
        let one = || CatalogReq::Principal {
            kind: Principal::User,
            db: "admin".to_owned(),
            name: "ana".to_owned(),
        };
        let all = || CatalogReq::Principals { kind: Principal::User, db: None };
        c.run_until(|c| {
            let (tx, rx) = channel();
            let now = c.now;
            c.logic(2).on_message(NodeMsg::Catalog(all(), tx), now);
            matches!(rx.try_recv(), Ok(CatalogAnswer::Principals(d)) if d.len() == 1)
        });
        let (tx, rx) = channel();
        c.logic(2).on_message(NodeMsg::Catalog(one(), tx), now);
        assert_eq!(rx.try_recv().unwrap(), CatalogAnswer::Principals(vec![user_doc("ana")]));
        // Removing a user takes privileges away: its answer waits for the authorization fence,
        // proposed on the leader or forwarded to it (013 FR-012), as making one does.
        let start = c.now;
        for (node, name) in [(1, "bea"), (2, "ana")] {
            if name == "bea" {
                let add = SecurityOp::put(Principal::User, Expect::Absent, user_doc(name)).unwrap();
                let (tx, rx) = channel();
                let req = CatalogReq::Security(Group0Command::Security(vec![add]));
                c.logic(1).on_message(NodeMsg::Catalog(req, tx), now);
                c.run_until(|_| rx.try_recv().is_ok());
            }
            let drop = SecurityOp::remove(Principal::User, user_doc(name)).unwrap();
            let (tx, rx) = channel();
            let req = CatalogReq::Security(Group0Command::Security(vec![drop]));
            let now = c.now;
            c.logic(node).on_message(NodeMsg::Catalog(req, tx), now);
            let mut answer = None;
            c.run_until(|_| {
                answer = rx.try_recv().ok();
                answer.is_some()
            });
            assert!(matches!(answer, Some(CatalogAnswer::Done(None))), "{answer:?}");
        }
        // Both nodes acknowledge at their next request: no lease has to run out.
        assert!(c.now < start + Nanos::from_millis(2 * AUTH_LEASE_MS), "{:?}", c.now);
        // A change of the indexes waits for the fence too, and a node holds the fence back while
        // an operation that read the indexes of the same collection before the change still runs
        // (009 FR-006). The collection and its index first.
        let collection = {
            let (tx, rx) = channel();
            let ns = teseladb_meta::catalog::Namespace { db: "db".into(), coll: "c".into() };
            let create = teseladb_meta::catalog::CatalogCommand::Create {
                ns,
                uuid: [3; 16],
                options: vec![],
                if_absent: false,
            };
            let now = c.now;
            c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Write(create), tx), now);
            let mut answer = None;
            c.run_until(|_| {
                answer = rx.try_recv().ok();
                answer.is_some()
            });
            match answer {
                Some(CatalogAnswer::Done(Some(entry))) => entry.id,
                other => panic!("the collection: {other:?}"),
            }
        };
        let index_id = {
            let (tx, rx) = channel();
            let create = IndexCommand::Create {
                collection,
                name: "x_1".into(),
                spec: vec![1, 2, 3],
                buckets: 0,
            };
            let now = c.now;
            c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Index(create), tx), now);
            c.run_until(|_| rx.try_recv().is_ok());
            c.logic(1).group0().map(|sm| sm.indexes.indexes.keys().copied().max().unwrap()).unwrap()
        };
        c.run_until(|c| {
            c.logic(2).group0().is_some_and(|sm| sm.indexes.indexes.contains_key(&index_id))
        });
        let now = c.now;
        let (tx, rx) = channel();
        c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::Indexes(collection), tx), now);
        let Ok(CatalogAnswer::Indexes(_, pin)) = rx.try_recv() else { panic!("an answer") };
        // The search indexes are read from the same copy, without a pin (011).
        let (search_tx, search_rx) = channel();
        c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::SearchIndexes(1), search_tx), now);
        let search = search_rx.try_recv();
        assert!(
            matches!(&search, Ok(CatalogAnswer::SearchIndexes(v)) if v.is_empty()),
            "{search:?}"
        );
        let (tx, rx) = channel();
        let index = IndexCommand::SetState { id: index_id, state: IndexState::Ready };
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Index(index), tx), now);
        let held = c.now;
        while c.now < held + NODE_HEARTBEAT + NODE_HEARTBEAT + NODE_HEARTBEAT {
            c.step();
            assert!(rx.try_recv().is_err(), "answered while a read before it runs");
        }
        c.logic(2).authz.pins().release(pin);
        let mut answer = None;
        c.run_until(|_| {
            answer = rx.try_recv().ok();
            answer.is_some()
        });
        assert!(matches!(answer, Some(CatalogAnswer::Done(_))), "{answer:?}");
        // A read pinned on the published copy, without a message (009 FR-021), holds a later
        // change of its collection back the same way.
        let (entries, pin) =
            c.logic(2).authz.pins().pin_published(collection).expect("node 2 published its copy");
        assert!(entries.iter().any(|e| e.id == index_id));
        let (tx, rx) = channel();
        let index = IndexCommand::SetState { id: index_id, state: IndexState::Building };
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Index(index), tx), now);
        let held = c.now;
        while c.now < held + NODE_HEARTBEAT + NODE_HEARTBEAT + NODE_HEARTBEAT {
            c.step();
            assert!(rx.try_recv().is_err(), "answered while a published read before it runs");
        }
        c.logic(2).authz.pins().release(pin);
        let mut answer = None;
        c.run_until(|_| {
            answer = rx.try_recv().ok();
            answer.is_some()
        });
        assert!(matches!(answer, Some(CatalogAnswer::Done(_))), "{answer:?}");
        // A read taken after its collection's last change holds back nothing, and a change that
        // touches no collection's indexes (an index Group 0 does not know) does not wait for it.
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(2).on_message(NodeMsg::Catalog(CatalogReq::Indexes(collection), tx), now);
        let Ok(CatalogAnswer::Indexes(_, pin)) = rx.try_recv() else { panic!("an answer") };
        let (tx, rx) = channel();
        let other = IndexCommand::SetState { id: 999, state: IndexState::Ready };
        c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Index(other), tx), now);
        let mut answer = None;
        c.run_until(|_| {
            answer = rx.try_recv().ok();
            answer.is_some()
        });
        assert!(
            matches!(answer, Some(CatalogAnswer::Refused(_))),
            "answered with the read held: {answer:?}"
        );
        c.logic(2).authz.pins().release(pin);
        // A catalog change or a kill forwarded to a node that does not lead Group 0 (and has no
        // sessions) is answered at once.
        let l = c.logic(2);
        let change = Request::Catalog(Group0Command::ClusterTick { cluster_time_ms: 1 }.encode());
        for (req, body) in
            [(7, change.encode()), (8, Request::KillSessions(KillScope::All).encode())]
        {
            l.on_peer(
                NodeId(1),
                PeerMsg::Forward { req, deadline_ms: 100, hlc: None, body: Bytes::from_vec(body) },
                now,
            );
            let mut out = Vec::new();
            l.take_outbound(&mut out);
            assert!(
                out.iter().any(|(to, m)| *to == NodeId(1)
                    && matches!(m, PeerMsg::ForwardResp { req: r, .. } if *r == req)),
                "{out:?}"
            );
        }
        // Without a cluster, users and roles cannot be read.
        let mut c = Cluster::new();
        c.add(5, None, false);
        for req in [one(), all()] {
            let (tx, rx) = channel();
            c.logic(5).on_message(NodeMsg::Catalog(req, tx), now);
            assert_eq!(rx.try_recv().unwrap(), CatalogAnswer::Unavailable);
        }
    }

    #[test]
    fn a_balancer_decision_in_flight_holds_the_next_round() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let l = c.logic(1);
        l.balance_op = Some(OpId(4242));
        l.balance_at = Nanos::ZERO;
        l.balance();
        assert_eq!((l.balance_op, l.balance_at), (Some(OpId(4242)), Nanos::ZERO));
    }

    /// A node that joins or starts makes the balancer look at once, not at its next round: until
    /// then the founder may hold the only voter of every range, and losing it would leave them
    /// without a leader for good (007 FR-010, 005 SC-004).
    #[test]
    fn a_node_that_joins_or_starts_makes_the_balancer_look_before_its_round() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped && c.logic(1).balance_at > Nanos::ZERO);
        let looked = c.logic(1).balance_round;
        let rx = c.join(1, request(2, &addr(2)));
        let a = c.answer(&rx).expect("accepted");
        let soon = c.now + Nanos::from_millis(100);
        c.run_until(|c| c.logic(1).balance_round > looked);
        assert!(c.now < soon, "the balancer waited for its round after the join");
        // The node can take replicas once it records its start: the balancer looks again.
        let voters = a.voters.iter().map(|(n, _)| *n).collect();
        c.add(2, Some(GroupDesc { group: GROUP0, voters, learners: vec![NodeId(2)] }), false);
        c.logic(2).boot_epoch = Some(1);
        c.logic(2).me = Some((NodeId(2), addrs(2)));
        let booted = |c: &mut Cluster| {
            let sm = c.logic(1).group0().expect("Group 0");
            sm.nodes.get(&NodeId(2)).is_some_and(|n| n.boot_epoch > 0)
        };
        c.run_until(booted);
        let (started, soon) = (c.now, c.now + Nanos::from_millis(100));
        c.run_until(|c| c.logic(1).balance_round >= started);
        assert!(c.now < soon, "the balancer waited for its round after the start");
    }

    /// Between two rounds the balancer looks again [`SETTLE_CHECK`] after a round that saw a
    /// replica change in progress, and not before.
    #[test]
    fn a_replica_change_in_progress_makes_the_balancer_look_again_soon() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped && c.logic(1).balance_at > Nanos::ZERO);
        let l = c.logic(1);
        l.balance_at = l.now + BALANCE_EVERY;
        l.balanced_nodes.clear();
        assert_eq!(l.balance_due().map(|(regular, _)| regular), Some(false), "a node changed");
        l.settle_check_at = Some(l.now + SETTLE_CHECK);
        assert!(l.balance_due().is_none());
        l.settle_check_at = Some(l.now);
        assert_eq!(l.balance_due().map(|(regular, _)| regular), Some(false));
        l.settle_check_at = None;
        assert!(l.balance_due().is_none());
        l.balance_at = l.now;
        assert_eq!(l.balance_due(), Some((true, vec![NodeId(1)])));
    }

    #[test]
    fn long_scans_and_backup_pieces_run_behind_document_operations() {
        // 012 FR-030.
        use teseladb_range::read::ReadConcern;
        let scan = |limit| RemoteReq::Scan {
            start: vec![1],
            end: vec![2],
            limit,
            concern: ReadConcern::Local,
            backward: false,
        };
        let follower = RemoteReq::FollowerScan {
            start: vec![1],
            end: vec![2],
            limit: 10_000,
            max_stale_ms: None,
            nodes: Vec::new(),
            backward: false,
            at: None,
        };
        assert_eq!(remote_class(&scan(LONG_SCAN_DOCS)), ServiceClass::Foreground);
        assert_eq!(remote_class(&scan(LONG_SCAN_DOCS + 1)), ServiceClass::Background);
        assert_eq!(remote_class(&follower), ServiceClass::Background);
        let backup = RemoteReq::BackupFetch {
            at: teseladb_hlc::Hlc { physical: 0, logical: 0 },
            interval: (vec![6], vec![7]),
            file: 0,
            offset: 0,
        };
        assert_eq!(remote_class(&backup), ServiceClass::Background);
        assert_eq!(
            remote_class(&RemoteReq::Read { key: vec![1], at: None }),
            ServiceClass::Foreground
        );
        let mut c = Cluster::new();
        c.found();
        let l = c.logic(1);
        let (tx, _rx) = channel();
        let msg = NodeMsg::Data(DataReq::Remote(teseladb_types::GroupId(1), scan(1_000)), tx);
        assert_eq!(l.service_class(&msg), ServiceClass::Background);
        let (tx, _rx) = channel();
        let msg = NodeMsg::Data(DataReq::Get { key: vec![1] }, tx);
        assert_eq!(l.service_class(&msg), ServiceClass::Foreground);
        // An aggregation's parts of a range go behind the document operations; the span of an
        // index scan's document keys, which has a cap of documents, runs with them, and what it
        // leaves for later goes behind as any part (010 FR-034).
        // A program as it travels: no `$match`, one group, the classic engine and its limit.
        let group = teseladb_bson::Document::new().with("_id", teseladb_bson::Value::Null);
        let written = teseladb_bson::Document::new()
            .with("m", teseladb_bson::Value::Array(Vec::new()))
            .with("g", group)
            .with("s", false)
            .with("l", 1_i64 << 20)
            .to_bytes()
            .expect("small");
        let program = teseladb_exec::pipeline::Program::decode(&written).expect("a program");
        let program = std::sync::Arc::new(program);
        let folds = |most: Option<usize>| {
            let (tx, _rx) = channel();
            let fold = Fold(program.clone(), most);
            NodeMsg::Data(DataReq::Folds(teseladb_types::GroupId(1), scan(256), fold), tx)
        };
        assert_eq!(l.service_class(&folds(None)), ServiceClass::Background);
        assert_eq!(l.service_class(&folds(Some(300))), ServiceClass::Foreground);
        let (tx, _rx) = channel();
        let next = NodeMsg::Data(DataReq::FoldsNext(7), tx);
        assert_eq!(l.service_class(&next), ServiceClass::Background);
    }

    #[test]
    fn group0_takes_what_a_range_leader_on_another_node_asks() {
        let g = teseladb_types::GroupId(4);
        let split = Group0Command::SplitRange { group: g, at: vec![1, 5] };
        let complete = Group0Command::CompleteSplit { group: g, at: vec![1, 5], at_index: 9 };
        let settled = Group0Command::ReplicasSettled { group: g, epoch: 2 };
        // A range's core change and its merge are led by the range's leader too, wherever it
        // runs: Group 0 checks each against its descriptors and the intent it recorded.
        let right = teseladb_types::GroupId(5);
        let relocate = Group0Command::RelocateRange { group: g, core: 1 };
        let relocated = Group0Command::CompleteRelocate { group: g, core: 1 };
        let merge = Group0Command::MergeRanges { left: g, right };
        let merged = Group0Command::CompleteMerge { left: g, right };
        let unmerged = Group0Command::AbortMerge { left: g, right };
        for cmd in [split, complete, settled, relocate, relocated, merge, merged, unmerged] {
            assert!(forward_allowed(&cmd, NodeId(3)), "{cmd:?}");
        }
        let hint = Group0Command::SetLeaderHint { group: g, node: NodeId(3), term: 0 };
        assert!(!forward_allowed(&hint, NodeId(3)), "a request is the balancer's");
        let mine = Group0Command::SetLeaderHint { group: g, node: NodeId(3), term: 5 };
        assert!(forward_allowed(&mine, NodeId(3)), "a leader publishes itself");
        assert!(!forward_allowed(&mine, NodeId(2)), "only itself");
    }

    #[test]
    fn requests_reach_the_range_leader_from_a_node_without_a_replica() {
        use crate::data::DataReply;
        use crate::data_wire::{RemoteReply, RemoteReq};
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_range::read::ReadConcern;
        use teseladb_types::GroupId;
        let mut c = Cluster::new();
        let one = GroupDesc { group: GROUP0, voters: vec![NodeId(1)], learners: Vec::new() };
        c.add_with_data(1, one, true);
        c.run_until(|c| {
            let r = c.data(1, DataReq::Status(DATA_RANGE));
            matches!(r, Ok(DataReply::Status(s)) if s.role == Some(Role::Leader))
        });
        let wc =
            teseladb_range::ack::WriteConcern { w: teseladb_range::ack::W::Nodes(1), j: false };
        let put = DataReq::Put { key: vec![1, 7], value: vec![9], wc };
        assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        assert_eq!(c.data(1, DataReq::Get { key: vec![1, 7] }), Ok(DataReply::Get(Some(vec![9]))));
        // Keys outside every range of the core, and a range nobody holds.
        assert_eq!(c.data(1, DataReq::Get { key: vec![9] }), Err(RangeError::OutOfRange));
        let put = DataReq::Put { key: vec![9], value: vec![1], wc };
        assert_eq!(c.data(1, put), Err(RangeError::OutOfRange));
        let scan = RemoteReq::Scan {
            start: vec![1],
            end: vec![2],
            limit: 10,
            concern: ReadConcern::Local,
            backward: false,
        };
        let nobody = c.data(1, DataReq::Remote(GroupId(77), scan.clone()));
        assert_eq!(nobody, Err(RangeError::NotLeader { hint: NodeId(0) }));

        // A second node without a replica (one replica below three nodes) sends its requests to
        // the range's leader, and answers a forwarded request for a range it lacks with the
        // leader it knows.
        let rx = c.join(1, request(2, &addr(2)));
        let a = c.answer(&rx).expect("accepted");
        let voters = a.voters.iter().map(|(n, _)| *n).collect();
        let desc = GroupDesc { group: GROUP0, voters, learners: vec![NodeId(2)] };
        c.add_with_data(2, desc, false);
        c.run_until(|c| c.logic(2).sent_ranges.as_ref().is_some_and(|r| !r.descs.is_empty()));
        let rows = c.data(2, DataReq::Remote(DATA_RANGE, scan.clone()));
        assert_eq!(rows, Ok(DataReply::Remote(RemoteReply::Rows(vec![(vec![1, 7], vec![9])]))));
        // With its connection to the leader just dropped, node 2 sends nothing and says so at
        // once (005 SC-004); once it hears from node 1 again, the request goes.
        c.logic(2).core.report_unreachable(NodeId(1));
        let now = c.now;
        let (tx, rx) = channel();
        let req = DataReq::Remote(DATA_RANGE, scan.clone());
        c.logic(2).on_message(NodeMsg::Data(req, tx), now);
        c.step();
        assert_eq!(rx.try_recv(), Ok(Err(RangeError::NotLeader { hint: NodeId(0) })));
        for _ in 0..20 {
            c.step();
        }
        let rows = c.data(2, DataReq::Remote(DATA_RANGE, scan.clone()));
        assert_eq!(rows, Ok(DataReply::Remote(RemoteReply::Rows(vec![(vec![1, 7], vec![9])]))));
        // Forwarded requests node 2 cannot run: a range it lacks, and an undecodable body.
        let now = (c.now, 0);
        let l = c.logic(2);
        let data = l.data.as_mut().expect("a data core");
        let body = crate::data_wire::encode_for(DATA_RANGE, &scan);
        data.request_remote(&mut l.core, (NodeId(1), 900), &body, now);
        data.request_remote(&mut l.core, (NodeId(1), 901), &[0xff], now);
        c.step();

        // A request forwarded for a range of this core goes into the core's own mailbox when its
        // frame is read, with its service class, and is answered on its turn (012 FR-030).
        let answered = |out: &[(NodeId, PeerMsg)], req: u64| {
            out.iter().any(|(to, m)| {
                *to == NodeId(2) && matches!(m, PeerMsg::ForwardResp { req: r, .. } if *r == req)
            })
        };
        let (own, mut own_rx) = teseladb_io::engine::core_channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Cores(vec![own]), now);
        let mut ignored = Vec::new();
        own_rx.drain_into(&mut ignored);
        let forward = |req| PeerMsg::Forward {
            req,
            deadline_ms: 100,
            hlc: None,
            body: Bytes::from_vec(
                Request::Data(crate::data_wire::encode_for(DATA_RANGE, &scan)).encode(),
            ),
        };
        c.logic(1).on_peer(NodeId(2), forward(902), now);
        let mut out = Vec::new();
        c.logic(1).take_outbound(&mut out);
        assert!(!answered(&out, 902), "answered as its frame was read: {out:?}");
        for (to, m) in out {
            c.deliver(to, m, NodeId(1));
        }
        let mut queued = Vec::new();
        own_rx.drain_into(&mut queued);
        let Some(CoreInput::App(msg @ NodeMsg::Forwarded(..))) = queued.pop() else {
            panic!("no forwarded request in the core's mailbox: {queued:?}")
        };
        assert_eq!(c.logic(1).service_class(&msg), ServiceClass::Foreground);
        c.logic(1).on_message(msg, now);
        let mut seen = false;
        for _ in 0..50 {
            let now = c.now + TICK;
            c.now = now;
            let mut sent = Vec::new();
            for (id, l, disk) in &mut c.nodes {
                l.tick(now, now.0 / 1_000_000);
                while let Some((op, class)) = l.poll_io(now) {
                    let done = disk.execute(op);
                    l.on_io_done(done, class, now);
                }
                let mut out = Vec::new();
                l.take_outbound(&mut out);
                seen |= *id == NodeId(1) && answered(&out, 902);
                sent.extend(out.into_iter().map(|(to, m)| (*id, to, m)));
            }
            for (from, to, m) in sent {
                c.deliver(to, m, from);
            }
            if seen {
                break;
            }
        }
        assert!(seen, "the forwarded request was never answered");
        // An overloaded core refuses it before spending anything on it (012 FR-029).
        let refused = NodeMsg::Forwarded((NodeId(2), 903), DATA_RANGE, scan.clone());
        assert!(c.logic(1).refuse_overloaded(refused).is_none());
        let mut out = Vec::new();
        c.logic(1).take_outbound(&mut out);
        assert!(answered(&out, 903), "{out:?}");
    }

    /// The state of node `id`'s replica of the data range.
    fn range_status(c: &mut Cluster, id: u64) -> crate::data::DataStatus {
        use crate::data::DataReply;
        match c.data(id, DataReq::Status(teseladb_meta::bootstrap::DATA_RANGE)) {
            Ok(DataReply::Status(s)) => s,
            other => panic!("{other:?}"),
        }
    }

    /// Three nodes with data cores whose data range has a voter on each.
    fn three_with_data() -> Cluster {
        use teseladb_meta::bootstrap::DATA_RANGE;
        let mut c = Cluster::new();
        let one = GroupDesc { group: GROUP0, voters: vec![NodeId(1)], learners: Vec::new() };
        c.add_with_data(1, one, true);
        c.run_until(|c| range_status(c, 1).role == Some(Role::Leader));
        for id in [2, 3] {
            let rx = c.join(1, request(id, &addr(id)));
            let a = c.answer(&rx).expect("accepted");
            let voters = a.voters.iter().map(|(n, _)| *n).collect();
            let desc = GroupDesc { group: GROUP0, voters, learners: vec![NodeId(id)] };
            c.add_with_data(id, desc, false);
        }
        // The two new nodes join the range (as the balancer of a cluster whose nodes boot does).
        c.run_until(|c| c.logic(3).sent_ranges.as_ref().is_some_and(|r| !r.descs.is_empty()));
        let l = c.logic(1);
        let sm = l.core.state_machine(GROUP0).and_then(Group0Holder::group0).unwrap();
        let epoch = sm.ranges[&DATA_RANGE].replica_epoch;
        let add = vec![NodeId(2), NodeId(3)];
        let cmd = Group0Command::SetReplicas { group: DATA_RANGE, epoch, add, remove: Vec::new() };
        let now = c.now;
        c.logic(1).core.propose(GROUP0, &cmd.encode(), now).unwrap();
        c.run_until(|c| {
            let s = range_status(c, 1);
            s.voters.len() == 3 && s.learners.is_empty()
        });
        c
    }

    /// A worker tells the core now and then that it served reads of a range without it (005 FR-028), so that the
    /// range's group stays awake. The report moves nothing else, and each one ran a whole step of the core's data:
    /// every range of the core gone over and all their views published again (025 campaign, profiled pass t2-all:
    /// 928 steps and 79.6 ms in each run of a query of 420 ms, 14.7 % of the node's CPU).
    #[test]
    fn a_report_of_reads_served_outside_runs_no_step_of_the_cores_data() {
        use teseladb_meta::bootstrap::DATA_RANGE;
        let mut c = Cluster::new();
        let one = GroupDesc { group: GROUP0, voters: vec![NodeId(1)], learners: Vec::new() };
        c.add_with_data(1, one, true);
        c.run_until(|c| range_status(c, 1).role == Some(Role::Leader));
        let views = c.logic(1).data.as_ref().expect("a data core").views();
        c.run_until(|_| views.get(DATA_RANGE).is_some());
        // Every step of the core's data publishes the view of the range again: the same view says none ran.
        let published = views.get(DATA_RANGE).expect("the range's view");
        let now = c.now;
        for _ in 0..8 {
            c.logic(1).on_message(NodeMsg::OutsideReads(DATA_RANGE), now);
        }
        let after = views.get(DATA_RANGE).expect("the range's view");
        assert!(Arc::ptr_eq(&published, &after), "a report published the views again");
        // The core goes on with its steps at its ticks, where it sees what the reports said.
        c.run_until(|_| {
            !Arc::ptr_eq(&published, &views.get(DATA_RANGE).expect("the range's view"))
        });
    }

    #[test]
    fn group0_hands_the_descriptors_to_a_meta2_range_that_every_node_holds() {
        use crate::data::DataReply;
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_meta::meta2::SNAPSHOT_BYTES_SETTING;
        use teseladb_range::ack::{W, WriteConcern};
        let mut c = three_with_data();
        for id in 1..=3 {
            c.logic(id).me = Some((NodeId(id), addrs(id)));
        }
        let wc = WriteConcern { w: W::Majority, j: true };
        let put = DataReq::Put { key: vec![1, 1], value: vec![1], wc };
        assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        // A one-byte threshold: Group 0's leader hands its descriptors over at once.
        let set = Group0Command::SetSetting {
            key: SNAPSHOT_BYTES_SETTING.to_vec(),
            value: b"1".to_vec(),
        };
        let now = c.now;
        c.logic(1).core.propose(GROUP0, &set.encode(), now).unwrap();
        let handed = |c: &mut Cluster, id: u64| {
            c.logic(id)
                .group0()
                .and_then(|sm| sm.meta1.as_ref())
                .is_some_and(|m| !m.seeded.is_empty())
        };
        c.run_until(|c| (1..=3).all(|id| handed(c, id)));
        let m2 = c.logic(1).group0().unwrap().meta1.as_ref().unwrap().ranges[0].group;
        // Group 0 no longer has the descriptors; every node holds the Meta2 range, seeded, and
        // routes with it.
        c.run_until(|c| {
            (1..=3).all(|id| {
                let l = c.logic(id);
                let seeded =
                    l.core.state_machine(m2).and_then(CoreSm::meta2).is_some_and(|m| m.seeded);
                seeded
                    && l.group0().is_some_and(|sm| sm.ranges.is_empty())
                    && l.sent_ranges
                        .as_ref()
                        .is_some_and(|r| r.descs.iter().any(|d| d.group == DATA_RANGE))
            })
        });
        assert!(c.logic(2).sent_ranges.as_ref().unwrap().meta2_groups.contains(&m2));
        // An order on the descriptor goes to the Meta2 range: the range splits there.
        // As a range's leader does, the order is sent again until it is applied.
        let split = Group0Command::SplitRange { group: DATA_RANGE, at: vec![1, 4] };
        let halves = |c: &mut Cluster, id: u64| {
            c.logic(id).core.state_machine(m2).and_then(CoreSm::meta2).map_or(0, |m| m.ranges.len())
        };
        // SQL has a range of its own besides the one that splits.
        let before = halves(&mut c, 1);
        let mut turn = 0u32;
        c.run_until(|c| {
            turn += 1;
            if turn % 50 == 1 {
                c.logic(2).send_group0(split.clone());
            }
            (1..=3).all(|id| halves(c, id) == before + 1)
        });
        let all = before + 1;
        c.run_until(|c| c.logic(3).sent_ranges.as_ref().is_some_and(|r| r.descs.len() == all));
        // The split is in the history `config.changelog` shows.
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::Catalog(CatalogReq::Config("changelog".into()), tx), now);
        let Ok(crate::catalog_ops::CatalogAnswer::Documents(docs)) = rx.try_recv() else {
            panic!()
        };
        // The replica change of the start in Group 0, then the split in the Meta2 range.
        let what = |b: &Vec<u8>| {
            let d = teseladb_bson::Document::from(teseladb_bson::RawDoc::from_bytes(b).unwrap());
            d.get("what").cloned()
        };
        let whats: Vec<_> = docs.iter().map(what).collect();
        assert_eq!(whats.last(), Some(&Some(teseladb_bson::Value::from("split"))), "{whats:?}");
        assert_eq!(whats.len(), 2, "{whats:?}");
        // The data still reads, through the range's leader.
        let get = DataReq::Get { key: vec![1, 1] };
        c.run_until(|c| matches!(c.data(1, get.clone()), Ok(DataReply::Get(Some(_)))));
    }

    #[test]
    fn a_scan_with_a_read_preference_runs_on_its_candidates_in_turn() {
        use crate::data::DataReply;
        use crate::data_wire::{RemoteReply, RemoteReq};
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_range::ack::{W, WriteConcern};
        let mut c = three_with_data();
        let wc = WriteConcern { w: W::Majority, j: true };
        for k in 0..4u8 {
            let put = DataReq::Put { key: vec![1, k], value: vec![k], wc };
            assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        }
        // Past the lag and a mark the log carries: the followers read the writes.
        for _ in 0..1_000 {
            c.step();
        }
        let l = (1..=3).find(|id| range_status(&mut c, *id).role == Some(Role::Leader)).unwrap();
        let f = (1..=3).find(|id| *id != l).unwrap();
        let scan = |nodes: Vec<(u64, bool)>, max_stale_ms| {
            let nodes = nodes.into_iter().map(|(n, leads)| (NodeId(n), leads)).collect();
            let r = RemoteReq::FollowerScan {
                start: vec![1],
                end: vec![2],
                limit: 10,
                max_stale_ms,
                nodes,
                backward: false,
                at: None,
            };
            DataReq::Remote(DATA_RANGE, r)
        };
        let rows = |r: Result<DataReply, RangeError>| match r {
            Ok(DataReply::Remote(RemoteReply::Rows(rows))) => rows.len(),
            other => panic!("{other:?}"),
        };
        // On the follower that asks, and forwarded from the leader to it.
        assert_eq!(rows(c.data(f, scan(vec![(f, false)], None))), 4);
        assert_eq!(rows(c.data(l, scan(vec![(f, false)], None))), 4);
        // Its mark is older than a millisecond: the next candidate, the leader, scans.
        assert_eq!(rows(c.data(f, scan(vec![(f, false), (l, true)], Some(1)))), 4);
        assert_eq!(rows(c.data(l, scan(vec![(f, false), (l, true)], Some(1)))), 4);
        // No candidate left: the last refusal goes back.
        let refused = c.data(f, scan(vec![(f, false)], Some(1)));
        assert!(matches!(refused, Err(RangeError::NotLeader { .. })), "{refused:?}");
        assert!(matches!(c.data(f, scan(vec![], None)), Err(RangeError::NotLeader { .. })));
    }

    #[test]
    fn two_cold_neighbours_merge_and_the_right_ones_replicas_go() {
        use crate::data::DataReply;
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_range::ack::{W, WriteConcern};
        let mut c = three_with_data();
        // Ranges merge once no write reached them for 2 s; each node knows itself, as a started
        // node does, so that its data core's Group 0 commands go through core 0.
        for id in 1..=3 {
            let l = c.logic(id);
            l.data = l.data.take().map(|d| d.with_merges(16 << 20, Nanos::from_secs(2)));
            l.me = Some((NodeId(id), addrs(id)));
        }
        let wc = WriteConcern { w: W::Majority, j: true };
        for k in 0..8u8 {
            let put = DataReq::Put { key: vec![1, k], value: vec![k], wc };
            assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        }
        let ranges = |c: &mut Cluster| c.logic(1).group0().map_or(0, documents);
        let settled = |c: &mut Cluster| {
            c.logic(1).group0().is_some_and(|sm| sm.ranges.values().all(|d| !d.settling))
        };
        c.run_until(settled);
        let split = Group0Command::SplitRange { group: DATA_RANGE, at: vec![1, 4] };
        c.logic(1).send_group0(split);
        c.run_until(|c| ranges(c) == 2);
        let right = c.logic(1).group0().unwrap().range_for(&[1, 6]).unwrap().group;
        assert_ne!(right, DATA_RANGE);
        // Cold and small, the two halves merge back: Group 0 keeps the left one, every node
        // drops its replica of the right one, and both sides' documents are read from the left.
        c.run_until(|c| ranges(c) == 1);
        c.run_until(|c| (1..=3).all(|id| c.logic(id).core.state_machine(right).is_none()));
        c.run_until(|c| {
            (1..=3).all(|id| {
                let sm = c.logic(id).group0().unwrap();
                sm.merges.is_empty() && sm.range_for(&[1, 6]).unwrap().group == DATA_RANGE
            })
        });
        for id in 1..=3 {
            assert!(c.logic(id).core.recovered_groups().is_empty());
        }
        // Read and written through the merged range's leader.
        c.run_until(|c| (1..=3).any(|id| range_status(c, id).role == Some(Role::Leader)));
        let l = (1..=3).find(|id| range_status(&mut c, *id).role == Some(Role::Leader)).unwrap();
        for k in [1u8, 6] {
            let got = c.data(l, DataReq::Get { key: vec![1, k] });
            assert_eq!(got, Ok(DataReply::Get(Some(vec![k]))), "{k}");
        }
        let put = DataReq::Put { key: vec![1, 7], value: vec![70], wc };
        assert!(matches!(c.data(l, put), Ok(DataReply::Put(_))));
        assert_eq!(c.data(l, DataReq::Get { key: vec![1, 7] }), Ok(DataReply::Get(Some(vec![70]))));
    }

    #[test]
    fn a_merge_a_cut_off_node_cannot_confirm_is_given_up_and_retried_once_it_is_back() {
        use crate::data::DataReply;
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_range::ack::{W, WriteConcern};
        let mut c = three_with_data();
        for id in 1..=3 {
            let l = c.logic(id);
            l.data = l.data.take().map(|d| d.with_merges(16 << 20, Nanos::from_secs(2)));
            l.me = Some((NodeId(id), addrs(id)));
        }
        let wc = WriteConcern { w: W::Majority, j: true };
        let put = DataReq::Put { key: vec![1, 6], value: vec![6], wc };
        assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        let ranges = |c: &mut Cluster| c.logic(1).group0().map_or(0, documents);
        c.run_until(|c| {
            c.logic(1).group0().is_some_and(|sm| sm.ranges.values().all(|d| !d.settling))
        });
        c.logic(1).send_group0(Group0Command::SplitRange { group: DATA_RANGE, at: vec![1, 4] });
        c.run_until(|c| ranges(c) == 2);
        let right = c.logic(1).group0().unwrap().range_for(&[1, 6]).unwrap().group;
        // Node 3 is cut off: its replica of the right range never confirms the freeze, and the
        // left range's leader gives the merge up in its log; Group 0 aborts it and the right range
        // thaws.
        c.cut.insert(NodeId(3));
        let gave_up = |c: &mut Cluster| {
            (1..=2).any(|id| {
                let l = c.logic(id);
                l.core
                    .state_machine(DATA_RANGE)
                    .and_then(CoreSm::range)
                    .is_some_and(|sm| sm.abandoned() > 0)
            })
        };
        let thawed = |c: &mut Cluster| {
            (1..=2).all(|id| {
                let l = c.logic(id);
                l.core
                    .state_machine(right)
                    .and_then(CoreSm::range)
                    .is_some_and(|sm| sm.frozen_for().is_none())
            })
        };
        for _ in 0..3 {
            if gave_up(&mut c) {
                break;
            }
            for _ in 0..2_000 {
                if gave_up(&mut c) {
                    break;
                }
                c.step();
            }
        }
        assert!(gave_up(&mut c));
        c.run_until(|c| thawed(c) || ranges(c) == 1);
        assert_eq!(ranges(&mut c), 2);
        // Back, node 3 confirms the next intent, which the left leader asks for only once the
        // pause after a merge given up is over, and the ranges merge.
        c.cut.clear();
        let pause = (crate::merges::MERGE_RETRY.0 / TICK.0) as usize;
        for _ in 0..pause / 2 {
            c.step();
        }
        assert_eq!(ranges(&mut c), 2, "asked again before the pause ended");
        for _ in 0..pause {
            if ranges(&mut c) == 1 {
                break;
            }
            c.step();
        }
        c.run_until(|c| ranges(c) == 1);
        c.run_until(|c| (1..=3).all(|id| c.logic(id).core.state_machine(right).is_none()));
    }

    #[test]
    fn an_idle_range_whose_leader_is_cut_off_without_a_dropped_connection_elects_again() {
        use crate::data::DataReply;
        use teseladb_range::ack::{W, WriteConcern};
        let mut c = three_with_data();
        let wc = WriteConcern { w: W::Majority, j: true };
        let put = DataReq::Put { key: vec![1, 1], value: vec![1], wc };
        assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        // Idle long enough for the range and Group 0 to go quiet.
        for _ in 0..400 {
            c.step();
        }
        let leader = (1..=3).find(|id| range_status(&mut c, *id).role == Some(Role::Leader));
        let leader = leader.expect("a leader");
        c.cut.insert(NodeId(leader));
        let others: Vec<u64> = (1..=3).filter(|id| *id != leader).collect();
        // Within about a second (100 steps of 10 ms) one of the other two leads.
        let mut elected = None;
        for _ in 0..150 {
            c.step();
            elected = others
                .iter()
                .copied()
                .find(|id| range_status(&mut c, *id).role == Some(Role::Leader));
            if elected.is_some() {
                break;
            }
        }
        let n = elected.expect("the majority elects a new leader");
        let put = DataReq::Put { key: vec![1, 2], value: vec![2], wc };
        assert!(matches!(c.data(n, put), Ok(DataReply::Put(_))));
    }

    #[test]
    fn a_replica_whose_checksum_differs_is_rebuilt_from_the_others() {
        use crate::data::DataReply;
        use teseladb_hlc::Hlc;
        use teseladb_lsm::Lookup;
        use teseladb_meta::bootstrap::DATA_RANGE;
        use teseladb_range::ack::{W, WriteConcern};
        const STRAY: &[u8] = &[1, 99];
        let status = |c: &mut Cluster, id: u64| match c.data(id, DataReq::Status(DATA_RANGE)) {
            Ok(DataReply::Status(s)) => s,
            other => panic!("{other:?}"),
        };
        // The stray version, read straight from node `id`'s LSM.
        let stray = |c: &mut Cluster, id: u64| loop {
            let lsm = c.logic(id).data.as_ref().expect("a data core").lsm().clone();
            let view = lsm.borrow().view();
            let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
            match view.get(&mut lsm.borrow_mut(), STRAY, newest) {
                Lookup::Hit(_) => return true,
                Lookup::NotFound => return false,
                Lookup::Miss(_) => c.step(),
                Lookup::Failed(e) => panic!("{e:?}"),
            }
        };
        let mut c = three_with_data();
        let wc = WriteConcern { w: W::Majority, j: true };
        for k in 0..8u8 {
            let put = DataReq::Put { key: vec![1, k], value: vec![k], wc };
            assert!(matches!(c.data(1, put), Ok(DataReply::Put(_))));
        }
        let leader = (1..=3).find(|id| status(&mut c, *id).role == Some(Role::Leader)).unwrap();
        let victim = (1..=3).find(|id| *id != leader).unwrap();
        c.run_until(|c| status(c, victim).applied == status(c, leader).applied);
        // A version only the victim has: its sum differs from the other two.
        let applied = status(&mut c, victim).applied;
        let lsm = c.logic(victim).data.as_ref().unwrap().lsm().clone();
        let old = Hlc { physical: 1, logical: 0 };
        lsm.borrow_mut().put(DATA_RANGE, applied, STRAY, old, b"stray").unwrap();
        assert!(stray(&mut c, victim));
        let l = c.logic(leader);
        let data = l.data.as_mut().unwrap();
        data.check(&l.core, DATA_RANGE).expect("the leader takes a checksum");
        c.run_until(|c| {
            let s = status(c, victim);
            s.rebuilt == 1 && !s.rebuilding && s.role.is_some() && !s.waiting_data
        });
        c.run_until(|c| status(c, victim).applied >= status(c, leader).applied);
        assert!(!stray(&mut c, victim), "the stray version went with the rebuild");
        for k in 0..8u8 {
            let lsm = c.logic(victim).data.as_ref().unwrap().lsm().clone();
            let view = lsm.borrow().view();
            let newest = Hlc { physical: u64::MAX, logical: u32::MAX };
            assert!(matches!(view.get(&mut lsm.borrow_mut(), &[1, k], newest), Lookup::Hit(_)));
        }
        // The replicas agree now: another checksum rebuilds nothing, and the cluster still writes.
        let l = c.logic(leader);
        let data = l.data.as_mut().unwrap();
        data.check(&l.core, DATA_RANGE).expect("the leader takes a checksum");
        for _ in 0..300 {
            c.step();
        }
        assert!((1..=3).all(|id| status(&mut c, id).rebuilt == u64::from(id == victim)));
        let put = DataReq::Put { key: vec![1, 50], value: vec![1], wc };
        assert!(matches!(c.data(leader, put), Ok(DataReply::Put(_))));
        // The leader may be the one marked: it rebuilds its own replica, and the others elect.
        let applied = status(&mut c, leader).applied;
        let lsm = c.logic(leader).data.as_ref().unwrap().lsm().clone();
        lsm.borrow_mut().put(DATA_RANGE, applied, STRAY, old, b"stray").unwrap();
        let l = c.logic(leader);
        let data = l.data.as_mut().unwrap();
        data.check(&l.core, DATA_RANGE).expect("the leader takes a checksum");
        c.run_until(|c| {
            let s = status(c, leader);
            s.rebuilt == 1 && !s.rebuilding && s.role.is_some() && !s.waiting_data
        });
        assert!(!stray(&mut c, leader));
    }

    #[test]
    fn group0_keeps_five_voters_and_the_rest_learners() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        for id in 2..=6 {
            c.join_node(1, id);
            let want = (id as usize).min(GROUP0_MAX_VOTERS);
            c.run_until(|c| c.logic(1).view().voters.len() == want);
        }
        for _ in 0..200 {
            c.step();
        }
        let v = c.logic(1).view();
        assert_eq!(v.voters.len(), GROUP0_MAX_VOTERS);
        assert_eq!(v.learners, [NodeId(6)]);
        assert_eq!(v.nodes.len(), 6);
    }

    #[test]
    fn joins_are_refused_where_they_cannot_be_taken() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        // A follower that knows the leader but has not applied Group 0 yet has no address for it.
        c.run_until(|c| c.logic(2).view().leader == NodeId(1));
        if !c.logic(2).view().bootstrapped {
            let rx = c.join(2, request(3, &addr(3)));
            assert_eq!(rx.try_recv().unwrap(), Err("not_leader".to_owned()));
        }
        // Once applied, a follower names the leader.
        c.run_until(|c| c.logic(2).view().bootstrapped);
        let rx = c.join(2, request(3, &addr(3)));
        assert_eq!(rx.try_recv().unwrap(), Err(format!("not_leader {}", addr(1))));
        // A core without Group 0 knows no leader.
        c.add(9, None, false);
        assert_eq!(c.logic(9).view(), Group0View::default());
        assert_eq!(c.logic(9).peer_addr(NodeId(1)), None);
        let rx = c.join(9, request(3, &addr(3)));
        assert_eq!(rx.try_recv().unwrap(), Err("not_leader".to_owned()));
        // A name another node has is refused by Group 0.
        let rx = c.join(1, request(4, &addr(1)));
        let e = c.answer(&rx).unwrap_err();
        assert!(e.contains(&format!("{:?}", Group0Error::NameOrAddrTaken)), "{e}");
    }

    #[test]
    fn messages_outside_the_core_and_forwards_are_answered() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        let now = c.now;
        let l = c.logic(1);
        l.on_peer(NodeId(2), PeerMsg::RangeRetire { group: GROUP0 }, now);
        let (tx, rx) = channel();
        l.on_message(NodeMsg::View(tx), now);
        assert!(rx.try_recv().unwrap().bootstrapped);
        // An idle core waits for nothing.
        assert_eq!(l.next_deadline(), None);
        l.peer_unreachable(NodeId(2), &LinkDown::PeerClosed);
        // A forwarded request gets an empty answer.
        let fwd = PeerMsg::Forward { req: 3, deadline_ms: 100, hlc: None, body: Bytes::new() };
        l.on_peer(NodeId(2), fwd, now);
        let mut out = Vec::new();
        l.take_outbound(&mut out);
        assert!(
            out.iter().any(|(to, m)| *to == NodeId(2)
                && matches!(m, PeerMsg::ForwardResp { req: 3, body, .. } if body.is_empty())),
            "{out:?}"
        );
    }

    #[test]
    fn a_core_without_group0_or_the_range_drops_what_is_not_its() {
        let mut c = Cluster::new();
        c.add(9, None, false);
        let now = c.now;
        let l = c.logic(9);
        let desc = RangeDesc {
            group: teseladb_meta::bootstrap::DATA_RANGE,
            start: vec![1],
            end: vec![4],
            core: 0,
            replicas: Vec::new(),
            replica_epoch: 1,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: false,
            moved_ms: 0,
        };
        l.on_message(NodeMsg::Ranges(Ranges { descs: vec![desc], ..Ranges::default() }), now);
        // No leader and no voters to send it to.
        let cmd = Group0Command::ReplicasSettled { group: teseladb_types::GroupId(1), epoch: 1 };
        l.on_message(NodeMsg::Group0(cmd), now);
        assert!(l.group0_ops.is_empty());
        let (tx, rx) = channel();
        l.on_message(NodeMsg::Data(DataReq::Status(teseladb_types::GroupId(1)), tx), now);
        assert_eq!(rx.try_recv().unwrap(), Err(RangeError::OutOfRange));
        // An overloaded core refuses a client's request and still answers its own questions
        // (012 FR-029).
        let (tx, rx) = channel();
        let get = NodeMsg::Data(DataReq::Get { key: vec![1] }, tx);
        assert!(l.refuse_overloaded(get).is_none());
        assert_eq!(rx.try_recv().unwrap(), Err(RangeError::Overloaded));
        let (tx, _rx) = channel();
        let status = NodeMsg::Data(DataReq::Status(teseladb_types::GroupId(1)), tx);
        assert!(l.refuse_overloaded(status).is_some());
        // A read of a SQL statement already running is served whatever the queue wait: refusing
        // it for the queue the statement fills itself failed the statement with 262.
        let (tx, rx) = channel();
        let read = NodeMsg::AdmittedData(DataReq::Get { key: vec![1] }, tx);
        let read = l.refuse_overloaded(read).expect("an admitted read goes on");
        assert!(rx.try_recv().is_err(), "nothing refused it");
        l.on_message(read, now);
        assert_ne!(rx.try_recv().unwrap(), Err(RangeError::Overloaded));
        l.on_message(NodeMsg::Peers(BTreeMap::from([(NodeId(1), addr(1))])), now);
        assert_eq!(l.peer_addr(NodeId(1)), Some(addr(1)));
    }

    /// Three nodes whose Group 0 has every node as a voter.
    fn three_voters() -> Cluster {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.join_node(1, 3);
        let all = [NodeId(1), NodeId(2), NodeId(3)];
        c.run_until(|c| (1..=3).all(|i| c.logic(i).view().voters == all));
        c
    }

    /// A kill of the sessions goes to the nodes Group 0 has not removed, as `currentOp` does: a
    /// removed node that no longer answers does not hold the kill until its forward times out.
    #[test]
    fn a_kill_of_the_sessions_skips_the_removed_nodes() {
        let mut c = three_voters();
        c.logic(1).send_group0(Group0Command::SetNodeState {
            node: NodeId(3),
            state: NodeState::Removed,
        });
        let removed = |c: &mut Cluster| {
            c.logic(1)
                .group0()
                .and_then(|sm| sm.nodes.get(&NodeId(3)))
                .is_some_and(|n| n.state == NodeState::Removed)
        };
        c.run_until(removed);
        // Node 1 knows every node of Group 0 as a peer, as a node of several cores does, and the
        // removed node is gone.
        let peers = c.logic(1).group0().map(|sm| {
            sm.nodes
                .values()
                .map(|n| (n.id, String::from_utf8_lossy(&n.addrs.peer_addr).into_owned()))
                .collect()
        });
        c.logic(1).peers = peers.expect("Group 0");
        c.cut.insert(NodeId(3));
        let (tx, rx) = channel();
        let now = c.now;
        c.logic(1).on_message(NodeMsg::KillSessions(KillScope::All, tx), now);
        // Well inside the 5 s a forward to a node that does not answer waits.
        let mut all = None;
        for _ in 0..20 {
            all = rx.try_recv().ok();
            if all.is_some() {
                break;
            }
            c.step();
        }
        assert_eq!(all, Some(true), "every node not removed answered at once");
    }

    #[test]
    fn a_follower_back_on_another_port_updates_its_address_through_the_leader() {
        let mut c = three_voters();
        c.restart(2, "127.0.0.1:9002");
        assert!(!c.logic(2).view().addrs_current, "Group 0 still has the old port");
        c.run_until(|c| c.peer_of(1, 2).as_deref() == Some("127.0.0.1:9002"));
        c.run_until(|c| c.logic(2).view().addrs_current);
        assert_eq!(c.peer_of(3, 2).as_deref(), Some("127.0.0.1:9002"));
    }

    #[test]
    fn a_learner_back_on_another_port_that_knows_no_leader_finds_it() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        c.run_until(|c| (1..=2).all(|i| c.logic(i).view().voters == [NodeId(1), NodeId(2)]));
        c.join_node(1, 3);
        // Node 3 has applied Group 0 up to its own entry but stops before it applies its
        // promotion: it comes back a learner, on another port, without a leader; the leader still
        // dials the old port.
        c.run_until(|c| c.logic(3).view().nodes.contains(&NodeId(3)));
        assert_eq!(c.logic(3).view().role, Some(Role::Learner));
        c.restart(3, "127.0.0.1:9003");
        let v = c.logic(3).view();
        assert_eq!((v.role, v.leader, v.addrs_current), (Some(Role::Learner), NodeId(0), false));
        c.run_until(|c| c.logic(3).view().addrs_current);
        c.run_until(|c| (1..=3).all(|i| c.peer_of(i, 3).as_deref() == Some("127.0.0.1:9003")));
    }

    #[test]
    fn the_founder_back_on_another_port_updates_its_address() {
        let mut c = three_voters();
        c.restart(1, "127.0.0.1:9001");
        c.run_until(|c| (1..=3).all(|i| c.peer_of(i, 1).as_deref() == Some("127.0.0.1:9001")));
        assert!(c.logic(1).view().addrs_current);
    }

    #[test]
    fn a_node_only_changes_its_own_addresses() {
        let mut c = three_voters();
        let mut other = addrs(3);
        other.peer_addr = b"127.0.0.1:6666".to_vec();
        let cmd =
            Request::Group0(Group0Command::SetNodeAddrs { node: NodeId(3), addrs: other }).encode();
        let fwd =
            PeerMsg::Forward { req: 1, deadline_ms: 100, hlc: None, body: Bytes::from_vec(cmd) };
        c.deliver(NodeId(1), fwd, NodeId(2));
        for _ in 0..50 {
            c.step();
        }
        assert_eq!(c.peer_of(1, 3), Some(addr(3)));
    }

    #[test]
    fn core_zero_creates_root_while_the_cluster_has_no_user() {
        let mut c = Cluster::new();
        c.found();
        let doc = teseladb_bson::Document::new()
            .with("_id", "admin.root")
            .with("user", "root")
            .with("db", "admin")
            .to_bytes()
            .unwrap();
        c.logic(1).root_user = Some((doc.clone(), Nanos::ZERO));
        // Bootstrapped, the node is not ready while its `root` user is not in Group 0.
        let v = c.logic(1).view();
        assert!(v.root_pending && !v.ready(), "{v:?}");
        c.run_until(|c| {
            c.logic(1).group0().is_some_and(|sm| {
                sm.security.get(Principal::User, "admin", crate::pki::ROOT_USER).is_some()
            })
        });
        let users = |c: &mut Cluster| {
            c.logic(1).group0().map_or(0, |sm| sm.security.list(Principal::User, None).len())
        };
        c.run_until(|c| c.logic(1).root_user.is_none());
        assert_eq!(users(&mut c), 1);
        assert!(c.logic(1).view().ready());
        // With a user already there, another node's `root` is not created.
        c.logic(1).root_user = Some((doc, Nanos::ZERO));
        c.run_until(|c| c.logic(1).root_user.is_none());
        assert_eq!(users(&mut c), 1);
        // A document without `_id` is not proposed.
        let mut c = Cluster::new();
        c.found();
        c.logic(1).root_user = Some((vec![5, 0, 0, 0, 0], Nanos::ZERO));
        c.run_until(|c| c.logic(1).root_user.is_none());
        assert_eq!(users(&mut c), 0);
    }

    #[test]
    fn group0s_leader_makes_the_clustertime_keys_and_every_node_opens_them() {
        use crate::clustertime_keys::{KeyDriver, KeySlot};
        use teseladb_auth::clustertime::KeySealer;
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.join_node(1, 2);
        let slots = [Arc::new(KeySlot::default()), Arc::new(KeySlot::default())];
        for (id, slot) in [1u64, 2].into_iter().zip(&slots) {
            let sealer = KeySealer::new(&[4; 32]).unwrap();
            let driver = KeyDriver::new(sealer, slot.clone(), &[id as u8; 48]);
            c.logic(id).clustertime_keys = Some(driver);
        }
        c.run_until(|_| slots.iter().all(|s| s.ring().keys.len() == 2));
        // Two keys only, the same on both nodes, sealed in Group 0.
        for _ in 0..300 {
            c.step();
        }
        let sm_keys = c.logic(2).group0().map(|sm| sm.clustertime_keys.clone()).unwrap();
        assert_eq!(sm_keys.keys.len(), 2);
        assert_eq!(*slots[0].ring(), *slots[1].ring());
        let ring = slots[0].ring();
        for k in &ring.keys {
            let sealed = &sm_keys.keys[&k.id].sealed;
            assert!(!sealed.windows(4).any(|w| k.key.windows(4).any(|x| x == w)));
        }
        // A node with another master key opens none and signs with zeros.
        let stranger = Arc::new(KeySlot::default());
        let sealer = KeySealer::new(&[9; 32]).unwrap();
        c.logic(2).clustertime_keys = Some(KeyDriver::new(sealer, stranger.clone(), &[3; 48]));
        c.step();
        assert!(stranger.ring().keys.is_empty());
        assert_eq!(c.logic(1).group0().unwrap().clustertime_keys.keys.len(), 2);
    }

    #[test]
    fn a_node_not_in_group0_yet_proposes_nothing() {
        let mut c = Cluster::new();
        c.found();
        c.run_until(|c| c.logic(1).view().bootstrapped);
        c.restart(1, "127.0.0.1:9001");
        // A learner of a cluster it is not in: no record, no proposal, not current.
        let desc = GroupDesc { group: GROUP0, voters: vec![NodeId(1)], learners: vec![NodeId(8)] };
        c.add(8, Some(desc), false);
        let at = c.nodes.iter().position(|(n, ..)| n.0 == 8).unwrap();
        c.nodes[at].1.me = Some((NodeId(8), addrs(8)));
        for _ in 0..30 {
            c.step();
        }
        let v = c.logic(8).view();
        assert!(!v.addrs_current);
        assert_eq!(c.logic(8).addr_update, None);
    }

    #[test]
    fn a_log_result_takes_the_slot_of_its_operation() {
        // 012 FR-014, FR-035: a WAL sync answers after later operations, the device log answers
        // the WAL's operations apart from the disk's, and the rollback's go to the disk thread.
        use teseladb_raftlog::FileId;
        let (file, data) = (FileId(1), teseladb_types::Bytes::new());
        let write = |offset| IoOp::WriteAt { file, offset, data: data.clone(), batch: 1 };
        let sync = IoOp::Sync { file, batch: 1 };
        let rollback = IoOp::WriteAt { file: FileId(7), offset: 0, data: data.clone(), batch: 0 };
        let read = IoOp::ReadAt { file: FileId(3), offset: 0, len: 4, token: 9 };
        let mut io = VecDeque::from([
            (IoSlot::Log, Some(write(0))),
            (IoSlot::Log, Some(sync.clone())),
            (IoSlot::Rollback, Some(rollback.clone())),
            (IoSlot::Log, Some(read)),
            (IoSlot::Data(IoOwner::Lsm), None),
        ]);
        assert_eq!(take_slot(&mut io, &IoDone::Ok(rollback), IoClass::Log), IoSlot::Rollback);
        assert_eq!(take_slot(&mut io, &IoDone::Ok(sync), IoClass::Log), IoSlot::Log);
        let got = IoDone::Read { token: 9, data: Ok(teseladb_types::Bytes::new()) };
        assert_eq!(take_slot(&mut io, &got, IoClass::Log), IoSlot::Log);
        let failed = IoDone::Err { op: write(0), errno: teseladb_raftlog::IoErrno::Io };
        assert_eq!(take_slot(&mut io, &failed, IoClass::Log), IoSlot::Log);
        assert_eq!(io.len(), 1);
        assert!(answers(&IoOp::Close { file }, &IoDone::Ok(IoOp::Close { file })));
        assert!(!answers(&IoOp::Close { file }, &IoDone::Read { token: 1, data: Ok(data) }));
    }

    #[test]
    fn a_data_result_takes_the_oldest_slot_of_its_class() {
        // 012 FR-023: the executor answers each class in its order; one answered apart takes its
        // own slot.
        use teseladb_raftlog::FileId;
        let data = teseladb_types::Bytes::new();
        let write =
            |f, offset| IoOp::WriteAt { file: FileId(f), offset, data: data.clone(), batch: 0 };
        let owner = IoSlot::Data(IoOwner::Lsm);
        let sync_dir = IoOp::SyncDir { path: "core-02/snap".into() };
        let mut io = VecDeque::from([
            (IoSlot::Log, Some(write(1, 0))),
            (owner, None),
            (IoSlot::Data(IoOwner::Transfer), apart(&sync_dir)),
            (owner, None),
        ]);
        assert_eq!(take_slot(&mut io, &IoDone::Ok(write(9, 0)), IoClass::Data), owner);
        assert_eq!(
            take_slot(&mut io, &IoDone::Ok(sync_dir), IoClass::Data),
            IoSlot::Data(IoOwner::Transfer)
        );
        assert_eq!(take_slot(&mut io, &IoDone::Ok(write(9, 4)), IoClass::Data), owner);
        assert_eq!(take_slot(&mut io, &IoDone::Ok(write(1, 0)), IoClass::Log), IoSlot::Log);
        assert!(io.is_empty());
    }

    #[test]
    fn a_background_result_takes_the_oldest_slot_of_the_background() {
        // 012 FR-028: the executor answers the background's class in its own order, apart from
        // the data's.
        use teseladb_raftlog::FileId;
        let data = teseladb_types::Bytes::new();
        let write =
            |offset| IoOp::WriteAt { file: FileId(4), offset, data: data.clone(), batch: 0 };
        let mut io = VecDeque::from([
            (IoSlot::Data(IoOwner::Lsm), None),
            (IoSlot::Background(IoOwner::Lsm), None),
            (IoSlot::Background(IoOwner::Relocate), None),
        ]);
        let first = take_slot(&mut io, &IoDone::Ok(write(0)), IoClass::Background);
        assert_eq!(first, IoSlot::Background(IoOwner::Lsm));
        let second = take_slot(&mut io, &IoDone::Ok(write(8)), IoClass::Background);
        assert_eq!(second, IoSlot::Background(IoOwner::Relocate));
        assert_eq!(
            take_slot(&mut io, &IoDone::Ok(write(16)), IoClass::Data),
            IoSlot::Data(IoOwner::Lsm)
        );
        assert_eq!(IoSlot::Background(IoOwner::Lsm).class(), IoClass::Background);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod http_forward_tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_forwarded_request_waits_for_the_port_and_then_goes_to_it() {
        let slot = HttpForwardSlot::default();
        assert!(!slot.hand(NodeId(2), 1, b"early".to_vec()), "no port takes it yet");
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen = got.clone();
        assert!(slot.set(Box::new(move |from, req, body| {
            seen.lock().unwrap().push((from, req, body));
        })));
        assert!(!slot.set(Box::new(|_, _, _| {})), "set once");
        assert!(slot.hand(NodeId(3), 9, b"GET /".to_vec()));
        assert_eq!(*got.lock().unwrap(), vec![(NodeId(3), 9, b"GET /".to_vec())]);
        assert!(format!("{slot:?}").contains("set: true"));
    }
}
