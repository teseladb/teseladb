//! Start-up of a node (001 FR-018, 005 FR-015 and FR-016, 007 FR-003): the data directory's
//! `LOCK`, `node.meta`, the recovery of every core's log, Group 0 on core 0 (created by the
//! founder, received by a node that joins), every core's LSM and data ranges, the engine of the
//! node with one shard per core, each running its core's task (023 FR-008), and the listener of
//! the inter-node port on the engine (023 FR-015).
//!
//! A core's state lives on its shard: the shard recovers its log and its LSM, and only then runs
//! its task; the data ranges Group 0 places on the core open there as core 0 hands them over
//! ([`crate::ranges`]). The node talks to the ranges through [`Node::put`], [`Node::get`] and
//! [`Node::data_status`], each request sent to the core of its range (006 brings the reference
//! server's protocol).

use crate::authz_lease::AuthGate;
use crate::clustertime_keys::{KeyDriver, KeySlot};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use teseladb_auth::clustertime::KeySealer;

use teseladb_hlc::Hlc;
use teseladb_io::device_log::{DeviceLog, LogPort, PortDisk};
use teseladb_io::engine::disk::{DiskPlace, ShardDisk};
use teseladb_io::engine::{
    CoreConfig as EngineCoreConfig, CoreHandle, CoreInput, CoreSender, CoreSenders, NodeEngine,
};
use teseladb_io::handshake::{
    AcceptorOptions, EnrollHandler, JOIN_TIMEOUT, JoinHandler, JoinRequest, request_join_with,
};
use teseladb_io::peer::{EnrollAccepted, EnrollRequest, Hello, JoinAccepted};
use teseladb_io::secure::PeerTls;
use teseladb_lsm::{Lsm, LsmConfig, LsmError};
use teseladb_meta::bootstrap::{DATA_RANGE, data_range_core};
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState};
use teseladb_meta::enroll_tokens::TOKEN_ID_LEN;
use teseladb_meta::group0::{GROUP0, Group0Error, Group0Sm};
use teseladb_multiraft::{CoreConfig, GroupDesc, MultiRaftCore, NodeClock, SNAPSHOT_ENTRIES};
use teseladb_raftlog::paths::core_dir;
use teseladb_raftlog::{
    CoreStore, Disk, FileId, IoDone, IoErrno, IoOp, StorageConfig, StorageError, open_node,
    read_node_meta, write_atomic, write_node_meta,
};
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::view::RangeViews;
use teseladb_sys::FileLock;
use teseladb_sys::process::Cpus;
use teseladb_types::{Bytes, GroupId, NodeId};
use teseladb_wire::commands::{NodeSessions, Shared};

use crate::admin::{NodeAdmin, answer};
use crate::admin_http::Handler;
use crate::backend::NodeHandle;
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::client_listener::{ClientConfig, ClientListener, NodeClockState, NodePresence};
use crate::clock::{ClockKeeper, start_clock};
use crate::coresm::CoreSm;
use crate::data::{DataCore, DataError, DataReply, DataReq, DataStatus};
use crate::enroll::{Enroller, SECRET_LEN, Token};
use crate::hosting::Hosting;
use crate::liveness::{DataPlace, Group0Place, NodeRoles, SharedLoads};
use crate::logic::{Group0View, NodeLogic, NodeMsg};
use crate::pressure::NodePressure;
use crate::ranges::SPLIT_BYTES;
use crate::routes::SharedRoutes;
use crate::transfer::{Transfers, transfer_dir};

/// The node that creates the cluster: the first node `Bootstrap` adds.
pub const FOUNDER: NodeId = NodeId(1);

/// File with the Group 0 voters a node received when it joined (one `NodeId` per line).
pub const JOIN_VOTERS: &str = "join.voters";

/// File with the format of the data the node keeps: the commands of its ranges' logs, their
/// snapshots and their local keys.
pub const DATA_FORMAT_FILE: &str = "data.format";

/// The data format this version writes and the only one it reads. 1: before D-068. 2: `Write`
/// carries `live_delta`, `Split` `right_live` and `SplitGenesis` the new range's end; a range's
/// snapshot carries its end and live bytes, which the local key `07` counts (D-067, D-068). 3:
/// merges (007 FR-009): `MergeFreeze` and `Merge`, the local keys `08` to `0A` and their state in
/// a range's snapshot, and Group 0's snapshot format 5. 4: Group 0's `$clusterTime` signing
/// keys, kinds 44 and 45 and its snapshot format 6 (013 FR-014). 5: Group 0's snapshot format 7,
/// whose catalog keeps the databases left without collections (D-077). 6: Group 0's node
/// enrollment tokens, kinds 46 and 47 and its snapshot format 8 (013 FR-005). 7: the range commands
/// of transactions (008): `PutIntents`, `EndTxn`, `ResolveIntents` and `PushTxn`, kinds 8, 9, 10
/// and 12, with intents and records in the range's data. 8: the cores' Raft logs in the node's
/// device log, `raftlog/` (012 FR-035, D-154); a directory of format 7 has its cores' WAL segments
/// moved there when it starts. 9: the device log's records carry the HLC bound in a `BOUND`
/// frame (005 FR-003, D-172), which a node of format 8 would take for the end of its log; a
/// directory of format 8 has none and starts as it is. 10: the device log's records of version 2,
/// whose `FILL` frames stand for the padding of the cores' WAL batches, which a node of format 9
/// would take for the end of its log; a directory of format 8 or 9 has none and starts as it is.
/// 11: the regions of the cores' WALs go compressed as one LZ4 block when that makes them shorter,
/// which a node of format 10 would take for the end of its log; a directory of format 8, 9 or 10
/// has none and starts as it is.
pub const DATA_FORMAT: u32 = 11;

/// The format before the device log, which a node moves to [`DATA_FORMAT`] when it starts.
const PER_CORE_LOG_FORMAT: u32 = 7;

/// The device log without the HLC bound in its records, which a node moves to [`DATA_FORMAT`]
/// when it starts by writing the format.
const DEVICE_LOG_FORMAT: u32 = 8;

/// The device log of version 1, without `FILL` frames, which a node moves to [`DATA_FORMAT`] when
/// it starts by writing the format.
const BOUND_LOG_FORMAT: u32 = 9;

/// The device log of version 2, without compressed WAL regions, which a node moves to
/// [`DATA_FORMAT`] when it starts by writing the format.
const FILL_LOG_FORMAT: u32 = 10;

/// Bytes of system randomness that seed the generator of the `$clusterTime` signing keys.
const KEY_ENTROPY: usize = 48;

/// The format of a data directory written before [`DATA_FORMAT_FILE`] existed.
const FIRST_DATA_FORMAT: u32 = 1;

/// Longest a new node keeps trying to join before giving up.
pub const JOIN_DEADLINE: Duration = Duration::from_secs(60);

/// The size of a segment of a core's log (012 FR-017).
pub const WAL_SEGMENT_BYTES: u64 = 8 << 20;

/// Pause between two rounds of join attempts.
const JOIN_RETRY: Duration = Duration::from_millis(200);

/// Least time between two log lines about failed join rounds.
const JOIN_REPORT: Duration = Duration::from_secs(5);

/// Least time between two log lines about a node that is not ready yet.
pub const READY_REPORT: Duration = Duration::from_secs(10);

/// Receives the steps of a node's start, for its log: a start that hangs shows where.
type StepFn = dyn Fn(&str, &[(&str, &dyn fmt::Display)]) + Send + Sync;

/// Where a node's start writes its steps (`teseladb start`: the node's log); by default nowhere.
#[derive(Clone, Default)]
pub struct StartupLog(Option<Arc<StepFn>>);

impl StartupLog {
    /// Steps go to `f`, with their message and fields.
    pub fn new(f: impl Fn(&str, &[(&str, &dyn fmt::Display)]) + Send + Sync + 'static) -> Self {
        StartupLog(Some(Arc::new(f)))
    }

    /// Whether the steps go somewhere.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.0.is_some()
    }

    /// Logs step `msg` with `fields`.
    pub fn step(&self, msg: &str, fields: &[(&str, &dyn fmt::Display)]) {
        if let Some(f) = &self.0 {
            f(msg, fields);
        }
    }
}

impl fmt::Debug for StartupLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "StartupLog(on)" } else { "StartupLog(off)" })
    }
}

/// What a node that is not ready lacks, from core 0's view of Group 0 (`None`: core 0 did not
/// answer).
pub fn not_ready(view: Option<&Group0View>) -> String {
    let Some(v) = view else {
        return "core 0 does not answer".to_owned();
    };
    let mut missing = Vec::new();
    if !v.bootstrapped {
        missing.push("Group 0 has not reached this node");
    }
    if !v.addrs_current {
        missing.push("Group 0 lacks this node's addresses");
    }
    if v.root_pending {
        missing.push("the root user is not in Group 0 yet");
    }
    format!("{} (leader {})", missing.join(", "), v.leader.0)
}

/// `not_leader` hints a round follows at most.
const JOIN_HOPS: usize = 3;

/// Why a node could not start.
#[derive(Debug)]
pub enum NodeError {
    /// Another process holds the data directory.
    Locked,
    /// Invalid configuration.
    Config(String),
    /// The data on disk is corrupt or of another format.
    Storage(StorageError),
    /// System error.
    Io(io::Error),
    /// Joining an existing cluster failed.
    Join(String),
    /// The LSM of the data range's core could not be opened.
    Lsm(LsmError),
    /// The data directory holds data of another format than this version reads.
    DataFormat {
        /// The directory's format.
        found: u32,
    },
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NodeError::Locked => f.write_str("another process is using the data directory"),
            NodeError::Config(m) | NodeError::Join(m) => f.write_str(m),
            NodeError::Storage(StorageError::CoreCountMismatch { meta, requested }) => write!(
                f,
                "the data directory was created with {meta} cores and {requested} were requested; \
                 start with --cores {meta}"
            ),
            NodeError::Storage(e) => write!(f, "storage: {e:?}"),
            NodeError::Io(e) => write!(f, "{e}"),
            NodeError::Lsm(e) => write!(f, "LSM: {e}"),
            NodeError::DataFormat { found } => write!(
                f,
                "the data directory holds data format {found} and this version of TeselaDB reads \
                 only format {DATA_FORMAT}: start the version that wrote it, or start this one on \
                 an empty directory and add the node to the cluster again"
            ),
        }
    }
}

impl std::error::Error for NodeError {}

impl From<io::Error> for NodeError {
    fn from(e: io::Error) -> Self {
        NodeError::Io(e)
    }
}

impl From<StorageError> for NodeError {
    fn from(e: StorageError) -> Self {
        NodeError::Storage(e)
    }
}

/// Parameters of a node.
#[derive(Clone, Debug)]
pub struct NodeConfig {
    /// Cores (`None` = the data directory's, or the machine's for a new one).
    pub cores: Option<u16>,
    /// Inter-node address to listen on (port 0 = any).
    pub listen_peer: SocketAddr,
    /// Host the other nodes dial (`None` = the listening address).
    pub advertise: Option<String>,
    /// Administration address announced to the cluster.
    pub admin_addr: String,
    /// Client address announced to the cluster.
    pub native_addr: String,
    /// Inter-node addresses of nodes of an existing cluster.
    pub join: Vec<String>,
    /// How long a new node keeps trying to join ([`JOIN_DEADLINE`]).
    pub join_deadline: Duration,
    /// Configuration of the log.
    pub storage: StorageConfig,
    /// Tick of the cores.
    pub tick: Duration,
    /// Seed of the elections (`None` = random).
    pub seed: Option<u64>,
    /// Configuration of each core's LSM (its directory is the core's `lsm`).
    pub lsm: LsmConfig,
    /// Live bytes at which a range splits; on disk, eight times as many (007 FR-005, D-068).
    pub split_bytes: u64,
    /// Entries applied past a group's latest snapshot that trigger a new one.
    pub snapshot_entries: u64,
    /// The clients' port (006); `None`: the node does not open it.
    pub client: Option<ClientConfig>,
    /// The `root` user document to create while the cluster has no user (013 FR-004).
    pub root_user: Option<Vec<u8>>,
    /// Seals the `$clusterTime` signing keys with the master key; `None` signs with zeros and
    /// takes any signature, as the reference server without authentication (013 FR-014).
    pub clustertime_sealer: Option<KeySealer>,
    /// TLS 1.3 between nodes with the node's certificate (013 FR-006); `None` in clear.
    pub peer_tls: Option<PeerTls>,
    /// Accepts node enrollments with the CA and the master key (013 FR-005).
    pub enroller: Option<Enroller>,
    /// Where the administration port listens (`--admin-listen`, 007 FR-020); `None`: the node
    /// does not open it.
    pub admin_listen: Option<SocketAddr>,
    /// The HTTP port of the REST API and MCP (019 FR-002); `None`: the node does not open it.
    pub http: Option<crate::http_listener::HttpPortConfig>,
    /// The `host:port` clients reach the HTTP port by, of which `/mcp`'s resource URI is made
    /// when `mcpOptions.resourceUri` is not set (019 FR-027); `None`: the first address the port
    /// listens on that is not a wildcard, and without one the node does not know it.
    pub http_advertise: Option<String>,
    /// The port of the BI tools (`--sql-port`, 025 FR-070); `None`: the node does not open it.
    pub sql: Option<crate::sql::listener::SqlPortConfig>,
    /// The port of Flight SQL (`--flight-port`, 025 FR-076); `None`: the node does not open it.
    pub flight: Option<crate::sql::flight::FlightPortConfig>,
    /// TLS on the administration port, on a node with a PKI (013 FR-017).
    pub admin_tls: Option<crate::admin_http::AdminTls>,
    /// The issuer of the clients' certificate when it names an OCSP responder: the node keeps
    /// its staple fresh on shard 0 while it runs (013 FR-031, 023 FR-023).
    pub ocsp_issuer: Option<teseladb_x509::Certificate>,
    /// The data directory, whose disk space the heartbeats carry (007 FR-010); `None`: unknown.
    pub data_dir: Option<std::path::PathBuf>,
    /// The node's tags (`--tags`), sorted by name (007 FR-013).
    pub tags: Vec<(String, String)>,
    /// `--non-voting` (025 FR-080): the node records at start that it holds learner replicas
    /// only.
    pub non_voting: bool,
    /// Bytes of memory the node may use (`--memory-limit`, 012 FR-013), the engine's memory split
    /// evenly between its shards (023 FR-028); `None`: three quarters of the memory the process
    /// has.
    pub memory_limit: Option<u64>,
    /// Where the cores' shards run (`--cpu-list`, 012 FR-006, 023 FR-027).
    pub placement: teseladb_io::engine::Placement,
    /// The mode of the engine's files (`--direct-io`, 012 FR-003, 023 FR-010, FR-033).
    pub files: teseladb_io::engine::DirectIo,
    /// How long an idle shard polls before it sleeps, in microseconds (`--idle-poll-us`);
    /// `None`: the node's default.
    pub idle_poll_us: Option<u32>,
    /// The node's fold threads (012 FR-037); `None`: those `TESELADB_FOLD_THREADS` says, none
    /// without it. With none every part of an aggregation folds on its core.
    pub fold_threads: Option<usize>,
    /// In how many pieces the ranges of an aggregation with a filter fold as tasks of the
    /// reactors (012 FR-039); `None`: what `TESELADB_FOLD_PIECES` says, two for each reactor
    /// without it. With `Some(0)` each range folds on its core.
    pub fold_pieces: Option<usize>,
    /// Whether the spans of an index scan's documents fold on the reactors too, on a node that
    /// folds in pieces; `None`: what `TESELADB_FOLD_SPANS` says, on their cores without it.
    pub fold_spans: Option<bool>,
    /// Whether each core keeps its own device log on its shard (012 FR-038); `None`: what
    /// `TESELADB_LOG_PER_CORE` says, the node's one log without it. Only on a new data
    /// directory on files.
    pub log_per_core: Option<bool>,
    /// Whether the writer of the node's one device log runs on a thread of its own, off the
    /// shards (012 FR-041); `None`: what `TESELADB_LOG_WRITER` says, on shard 0 without it.
    /// Only on files.
    pub log_on_thread: Option<bool>,
    /// The disks of the node's cores are one file system (the data directory): a range that
    /// changes core hands over its whole files as hard links (004 FR-033). A disk per core,
    /// as in memory, does not share its files.
    pub shared_files: bool,
    /// How the clients' port starts its executors and runs the TTL monitor; a test changes them.
    #[doc(hidden)]
    pub client_hooks: crate::client_listener::Hooks,
    /// Where the start logs its steps.
    pub startup_log: StartupLog,
    /// What the node announces of its inference (026 `data-model.md` §12), in Group 0 and with its join: what this
    /// binary has ([`crate::node_versions::inference`]).
    pub inference: teseladb_meta::embedding_models::NodeInference,
    /// The inference threads of the node (026 FR-082, `--inference-*`): none by default.
    pub inference_pool: crate::inference_pool::PoolOpts,
    /// The built-in models of this binary with the fields of their descriptors (026 FR-012): as Group 0's leader, the
    /// node registers each once every node announces it.
    pub builtin_models: Vec<teseladb_meta::embedding_models::ModelEntry>,
    /// How long a load of an embedding model waits for its next portion before it is deleted with its portions (026
    /// FR-014): an hour; the tests shorten it.
    pub embed_load_abandon: Duration,
}

impl Default for NodeConfig {
    fn default() -> Self {
        NodeConfig {
            cores: None,
            listen_peer: SocketAddr::from(([127, 0, 0, 1], 0)),
            advertise: None,
            admin_addr: String::new(),
            native_addr: String::new(),
            join: Vec::new(),
            join_deadline: JOIN_DEADLINE,
            // A batch is written while the ones before wait for their syncs (D-159, H-048).
            // Segments of 8 MiB (012 FR-017): a core keeps a few whole segments of its log, and
            // with larger ones the logs of a node with many cores took gigabytes at rest.
            storage: StorageConfig {
                wal_segment_size: WAL_SEGMENT_BYTES,
                max_inflight_batches: teseladb_multiraft::INFLIGHT_BATCHES,
                ..StorageConfig::default()
            },
            tick: Duration::from_millis(10),
            seed: None,
            // A core freezes its full memtable once its groups' snapshots are taken (012 FR-042).
            lsm: LsmConfig { freeze_at_boundary: true, ..LsmConfig::default() },
            split_bytes: SPLIT_BYTES,
            snapshot_entries: SNAPSHOT_ENTRIES,
            client: None,
            root_user: None,
            clustertime_sealer: None,
            peer_tls: None,
            enroller: None,
            admin_listen: None,
            http: None,
            http_advertise: None,
            sql: None,
            flight: None,
            admin_tls: None,
            ocsp_issuer: None,
            data_dir: None,
            tags: Vec::new(),
            non_voting: false,
            memory_limit: None,
            placement: teseladb_io::engine::Placement::Unpinned,
            files: teseladb_io::engine::DirectIo::Off,
            idle_poll_us: None,
            fold_threads: None,
            fold_pieces: None,
            fold_spans: None,
            log_per_core: None,
            log_on_thread: None,
            shared_files: false,
            client_hooks: crate::client_listener::Hooks::default(),
            startup_log: StartupLog::default(),
            inference: crate::node_versions::inference(
                &[],
                crate::cli::EmbedOpts::default().model_memory_bytes,
            ),
            inference_pool: crate::inference_pool::PoolOpts::default(),
            builtin_models: Vec::new(),
            embed_load_abandon: Duration::from_millis(
                teseladb_wire::commands::embedding_models::ABANDON_MS,
            ),
        }
    }
}

/// Asks the nodes of `seeds` to join, following `not_leader` hints, until one accepts, one refuses
/// for what the node lacks of the catalog of embedding models (026 FR-017), or `deadline` passes.
pub fn join_cluster(
    seeds: &[String],
    req: &JoinRequest,
    deadline: Duration,
) -> Result<JoinAccepted, NodeError> {
    join_cluster_with(seeds, req, deadline, None, &StartupLog::default())
}

/// [`join_cluster`] over TLS with `tls` (`None` in clear); the failed rounds go to `log`, the
/// first at once and then one every [`JOIN_REPORT`].
pub fn join_cluster_with(
    seeds: &[String],
    req: &JoinRequest,
    deadline: Duration,
    tls: Option<&PeerTls>,
    log: &StartupLog,
) -> Result<JoinAccepted, NodeError> {
    let start = Instant::now();
    let end = start + deadline;
    let mut last = String::from("no node answered");
    let mut next_report = start;
    loop {
        let mut queue: VecDeque<String> = seeds.iter().cloned().collect();
        let mut hops = 0;
        while let Some(addr) = queue.pop_front() {
            let client = tls.map(PeerTls::client);
            match request_join_with(&addr, req, client.as_ref()) {
                Ok(Ok(a)) => return Ok(a),
                // What the node lacks of the catalog of embedding models does not change by asking
                // again (026 FR-017): it stops here and says what it lacks.
                Ok(Err(reason)) if reason.starts_with(teseladb_meta::group0::JOIN_REFUSED) => {
                    return Err(NodeError::Join(format!("could not join the cluster: {reason}")));
                }
                Ok(Err(reason)) => {
                    // The leader's address goes first; a bounded number of hints per round.
                    if let Some(leader) = reason.strip_prefix("not_leader ")
                        && hops < JOIN_HOPS
                    {
                        hops += 1;
                        queue.push_front(leader.to_owned());
                    }
                    last = format!("{addr}: {reason}");
                }
                Err(e) => last = format!("{addr}: {e}"),
            }
        }
        // The round is reported before the deadline is looked at: a first round that outlasts the
        // deadline (a seed that takes the connection and never answers, a loaded machine) is
        // logged too.
        let now = Instant::now();
        if now >= next_report {
            let ms = now.duration_since(start).as_millis();
            log.step("join attempt failed", &[("last", &last), ("ms", &ms)]);
            next_report = now + JOIN_REPORT;
        }
        if now >= end {
            return Err(NodeError::Join(format!("could not join the cluster: {last}")));
        }
        thread::sleep(JOIN_RETRY);
    }
}

/// The voters of [`JOIN_VOTERS`], if the node joined a cluster.
/// Checks the data format of the directory, which a new one takes: one with `node.meta` and no
/// [`DATA_FORMAT_FILE`] was written before the file existed. A node never reads a format it does
/// not know: it would stop its ranges at the first entry it cannot decode and hang its writes.
fn check_data_format(disk: &mut dyn Disk, existing: bool) -> Result<bool, NodeError> {
    let found = match disk.read_all(Path::new(DATA_FORMAT_FILE)) {
        Ok(b) => String::from_utf8_lossy(&b).trim().parse::<u32>().map_err(|_| {
            NodeError::Config(format!("{DATA_FORMAT_FILE}: not a data format number"))
        })?,
        Err(IoErrno::NotFound) if existing => FIRST_DATA_FORMAT,
        Err(IoErrno::NotFound) => {
            let text = DATA_FORMAT.to_string().into_bytes();
            write_atomic(disk, Path::new(DATA_FORMAT_FILE), text, FileId(u32::MAX - 2))?;
            DATA_FORMAT
        }
        Err(e) => {
            return Err(NodeError::Io(io::Error::other(format!("{DATA_FORMAT_FILE}: {e:?}"))));
        }
    };
    match found {
        DATA_FORMAT => Ok(false),
        PER_CORE_LOG_FORMAT => Ok(true),
        // Before its log writes a `BOUND` frame (D-172), a `FILL` frame or a compressed region.
        DEVICE_LOG_FORMAT | BOUND_LOG_FORMAT | FILL_LOG_FORMAT => {
            let text = DATA_FORMAT.to_string().into_bytes();
            write_atomic(disk, Path::new(DATA_FORMAT_FILE), text, FileId(u32::MAX - 2))?;
            Ok(false)
        }
        _ => Err(NodeError::DataFormat { found }),
    }
}

/// Moves the WAL segments a node of format 7 kept in `core-NN/wal` into the device log, through
/// `port`, and deletes them once the log has them durable. A segment the log already has (a
/// move cut short) is written again with the same bytes.
fn import_wal<D: Disk>(port: &mut LogPort, disk: &mut D) -> Result<(), NodeError> {
    let dir = teseladb_raftlog::paths::wal_dir(port.core());
    let found = match disk.list(&dir) {
        Ok(v) => v,
        Err(IoErrno::NotFound) => return Ok(()),
        Err(e) => return Err(io_failed(&dir, e)),
    };
    let segments: Vec<PathBuf> =
        found.into_iter().filter(|p| teseladb_raftlog::paths::classify_wal(p).is_some()).collect();
    if segments.is_empty() {
        return Ok(());
    }
    let mut log = port.disk(disk);
    for (k, path) in segments.iter().enumerate() {
        let bytes = log_inner_read(&mut log, path)?;
        let file = FileId(u32::MAX - 16 - u32::try_from(k).unwrap_or(0));
        let created = IoOp::Create { file, path: path.clone(), prealloc: bytes.len() as u64 };
        if let IoDone::Err { errno: IoErrno::AlreadyExists, .. } = log.execute(created) {
            check(log.execute(IoOp::Open { file, path: path.clone() }), path)?;
        }
        let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
        let data = Bytes::from_vec(bytes[..end].to_vec());
        check(log.execute(IoOp::WriteAt { file, offset: 0, data, batch: 0 }), path)?;
        check(log.execute(IoOp::Sync { file, batch: 0 }), path)?;
        check(log.execute(IoOp::Close { file }), path)?;
    }
    for path in &segments {
        check(disk.execute(IoOp::Remove { path: path.clone() }), path)?;
    }
    check(disk.execute(IoOp::SyncDir { path: dir.clone() }), &dir)
}

/// Reads a WAL segment of format 7 from the core's own disk, under the log's view.
fn log_inner_read<D: Disk>(log: &mut PortDisk<'_, D>, path: &Path) -> Result<Vec<u8>, NodeError> {
    log.inner_read_all(path).map_err(|e| io_failed(path, e))
}

fn io_failed(path: &Path, e: IoErrno) -> NodeError {
    NodeError::Io(io::Error::other(format!("{}: {e:?}", path.display())))
}

fn check(done: IoDone, path: &Path) -> Result<(), NodeError> {
    match done {
        IoDone::Err { errno, .. } => Err(io_failed(path, errno)),
        _ => Ok(()),
    }
}

fn read_join_voters(disk: &mut dyn Disk) -> Result<Option<Vec<NodeId>>, NodeError> {
    let text = match disk.read_all(Path::new(JOIN_VOTERS)) {
        Ok(b) => b,
        Err(IoErrno::NotFound) => return Ok(None),
        Err(e) => return Err(NodeError::Io(io::Error::other(format!("{JOIN_VOTERS}: {e:?}")))),
    };
    let voters = String::from_utf8_lossy(&text)
        .lines()
        .map(|l| l.parse::<u64>().map(NodeId))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| NodeError::Config(format!("{JOIN_VOTERS}: not a list of node ids")))?;
    Ok(Some(voters))
}

/// Random bytes from the hasher keys the standard library seeds from the system (enough for an
/// identifier; secrets come from 013's generator).
fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish()
}

/// Answers the HTTP requests other nodes forward to this node's port (019 FR-008): each in an
/// engine thread of core 0's shard, where core 0 hands it, and the answer goes back to core 0.
fn answer_http_forwards(
    slot: &crate::logic::HttpForwardSlot,
    service: Arc<crate::http_service::NodeHttp>,
    backend: crate::backend::ServerBackend,
) {
    // Locked only to post the answer to core 0, which never waits.
    let backend = Arc::new(Mutex::new(backend));
    let _ = slot.set(Box::new(move |from, req, body| {
        let (service, backend) = (service.clone(), backend.clone());
        crate::engine_jobs::spawn_or_run(move || {
            let answer = service.answer_forwarded(&body);
            backend.lock().unwrap_or_else(PoisonError::into_inner).answer_http(from, req, answer);
        });
    }));
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Takes the data directory's lock (created if missing).
pub fn lock_dir(dir: &Path) -> Result<FileLock, NodeError> {
    fs::create_dir_all(dir)?;
    let file =
        OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("LOCK"))?;
    FileLock::try_lock(file).map_err(|e| match e.kind() {
        io::ErrorKind::WouldBlock => NodeError::Locked,
        _ => NodeError::Io(e),
    })
}

/// A core on its shard.
type CoreRun = CoreHandle<NodeMsg, ()>;

/// What core 0 adds: Group 0.
struct Group0Spec {
    /// Group 0's description (only used for a new replica).
    desc: GroupDesc,
    /// The founder's `Bootstrap`: the cluster and the first node.
    founder: Option<([u8; 16], NodeAddrs)>,
    /// This node's name and addresses.
    addrs: NodeAddrs,
    /// This start's `boot_epoch`.
    boot_epoch: u32,
    /// This node's tags (`--tags`, 007 FR-013).
    tags: Vec<(String, String)>,
    /// This node's archive: `--archive-url` (025 FR-060), encryption at rest and the PKI (FR-066).
    archive: crate::node_versions::ArchiveFlags,
    /// `--non-voting` (025 FR-080).
    non_voting: bool,
    /// What this node announces of its inference (026 `data-model.md` §12).
    inference: teseladb_meta::embedding_models::NodeInference,
    /// The built-in models of this binary (026 FR-012).
    builtin_models: Vec<teseladb_meta::embedding_models::ModelEntry>,
}

/// What a core needs to build its state on its shard.
struct CoreSpec {
    core: u16,
    /// Its part of the node's device log, where its WAL is (012 FR-035).
    log: Option<LogPort>,
    /// The node's cores, among which a split by load spreads its new half (007 FR-040).
    node_cores: u16,
    node_id: NodeId,
    clock: NodeClock,
    storage: StorageConfig,
    lsm: LsmConfig,
    /// The cores' disks are one file system (004 FR-033).
    shared_files: bool,
    /// What the node's cores hold together (012 FR-018, FR-019).
    pressure: Arc<NodePressure>,
    snapshot_entries: u64,
    seed: u64,
    /// Core 0's part.
    group0: Option<Group0Spec>,
    /// Size at which a range splits.
    split_bytes: u64,
    /// The routing table (core 0 writes it).
    routes: Option<SharedRoutes>,
    hello: Hello,
    tick: Duration,
    /// The node's cursors and sessions (core 0, for the kills of other nodes).
    sessions: Option<Arc<Shared>>,
    /// The node's search indexes, whose segment files travel with the snapshots of the core's
    /// ranges (011 FR-013).
    search: Arc<Shared>,
    /// Where core 0 publishes the node's authorization lease (013).
    auth: Option<Arc<AuthGate>>,
    /// The `root` user core 0 creates while the cluster has none (013).
    root_user: Option<Vec<u8>>,
    /// Core 0's `$clusterTime` signing keys: their sealer and where it publishes them (013).
    clustertime_keys: Option<(KeySealer, Arc<KeySlot>)>,
    /// TLS for the connections the core dials (013).
    peer_tls: Option<PeerTls>,
    /// Where every core publishes its load for core 0's heartbeat (007 FR-010).
    loads: Arc<SharedLoads>,
    /// Where the cores publish the roles the node logs (H-039).
    roles: Arc<NodeRoles>,
    /// Where core 0 tells the clients' port the node's state in Group 0 (007 FR-015).
    presence: Option<Arc<NodePresence>>,
    /// Where core 0 hands the HTTP requests other nodes forward (019 FR-008).
    http_forwards: Option<crate::logic::HttpForwards>,
    /// Which cores of the node hold each range (007 FR-011).
    hosting: Hosting,
    /// Where the core publishes the views of the ranges it leads (005 FR-028).
    views: RangeViews,
    /// Where the monotonic time of every core of the node starts (005 FR-028).
    origin: Instant,
}

/// The data ranges of a core: its LSM recovered. Its ranges open as Group 0 gives them, each from
/// the LSM's flushed index (the log replays the rest, FR-015).
fn open_data<D: Disk>(spec: &CoreSpec, disk: &mut D) -> Result<DataCore, NodeError> {
    let dir = core_dir(spec.core);
    let cfg = LsmConfig { dir: dir.join("lsm"), ..spec.lsm.clone() };
    // The core's blocks are the engine's memory, on huge pages where the system has them
    // reserved (023 FR-014).
    let (lsm, _) = Lsm::recover(&cfg, disk).map_err(NodeError::Lsm)?;
    let lsm = Rc::new(RefCell::new(lsm));
    // What an earlier life left of its transfers goes before this one starts its own.
    let left = transfer_dir(&dir);
    crate::transfer::clear(disk, &left).map_err(|e| {
        NodeError::Io(io::Error::other(format!("clearing {}: {e:?}", left.display())))
    })?;
    let transfers =
        Transfers::new(spec.node_id, left, random_u64()).with_segments(spec.search.clone());
    let clock = spec.clock.clone();
    let data = DataCore::new(spec.node_id, spec.core, lsm, clock, transfers, spec.split_bytes)
        .with_cores(spec.node_cores);
    let data = data.with_backups(dir.join("backup"), random_u64(), spec.search.clone());
    let data = data.with_views(spec.views.clone()).with_pressure(spec.pressure.clone());
    Ok(data.with_relocations(dir.join("relocate"), spec.hosting.clone(), spec.shared_files))
}

/// A core's state, built on its shard.
fn build_core<D: Disk>(
    spec: &CoreSpec,
    port: &mut LogPort,
    disk: &mut D,
) -> Result<NodeLogic, NodeError> {
    let (store, _) = CoreStore::recover(&spec.storage, spec.core, &mut port.disk(disk))?;
    // The ranges of its log, before core 0 hands out Group 0's (007 FR-011).
    for g in store.group_ids().into_iter().filter(|g| *g != GROUP0) {
        spec.hosting.add(g, spec.core);
    }
    // A new instance on every start, even with a fixed seed (`CoreConfig::instance`).
    let ccfg = CoreConfig {
        instance: random_u64(),
        clock: spec.clock.clone(),
        snapshot_entries: spec.snapshot_entries,
        shed_applied: shed_applied_from(std::env::var(SHED_APPLIED_ENV).ok().as_deref()),
        ..CoreConfig::new(spec.node_id, spec.core)
    };
    let mut core = MultiRaftCore::new(ccfg, store, spec.seed);
    let mut node0 = None;
    if let Some(g) = &spec.group0 {
        // A restarted node recovers Group 0 from its log; `desc` only describes a new one.
        core.create_group(g.desc.clone(), CoreSm::Group0(Group0Sm::default()))
            .map_err(|e| NodeError::Config(format!("Group 0: {e:?}")))?;
        node0 = Some((g.founder.clone(), (spec.node_id, g.addrs.clone()), g));
    }
    let data = open_data(spec, disk)?;
    let mut logic = match node0 {
        Some((founder, me, g)) => NodeLogic::new(core, founder, Some(me))
            .with_boot_epoch(g.boot_epoch)
            .with_tags(g.tags.clone())
            .with_archive(g.archive)
            .with_non_voting(g.non_voting)
            .with_inference(g.inference.clone())
            .with_builtins(g.builtin_models.clone())
            .with_zone(crate::local_zone::local_zone()),
        None => NodeLogic::new(core, None, None),
    };
    logic = logic.with_data(data);
    if let Some(r) = &spec.routes {
        logic = logic.with_routes(r.clone());
    }
    if let Some(g) = &spec.auth {
        logic = logic.with_auth_gate(g.clone());
    }
    if let Some(r) = &spec.root_user {
        logic = logic.with_root_user(r.clone());
    }
    if let Some((sealer, slot)) = &spec.clustertime_keys {
        let mut entropy = [0u8; KEY_ENTROPY];
        teseladb_sys::fill_random(&mut entropy).map_err(NodeError::Io)?;
        let driver = KeyDriver::new(sealer.clone(), slot.clone(), &entropy);
        entropy = [0; KEY_ENTROPY];
        std::hint::black_box(&entropy);
        logic = logic.with_clustertime_keys(driver);
    }
    if let Some(s) = &spec.sessions {
        logic = logic.with_sessions(s.clone());
    }
    logic = logic.with_loads(spec.core, spec.loads.clone()).with_roles(spec.roles.clone());
    if let Some(p) = &spec.presence {
        logic = logic.with_presence(p.clone());
    }
    if let Some(h) = &spec.http_forwards {
        logic = logic.with_http_forwards(h.clone());
    }
    Ok(logic)
}

/// What a core's task takes from its spec (023 FR-009).
/// The environment variable that keeps in memory the entries a range with no other replica
/// applied, with the value `off`, for a diagnosis run that measures what letting them go saves
/// (012 FR-043). Not an option of the node.
pub const SHED_APPLIED_ENV: &str = "TESELADB_SHED_APPLIED";

/// Whether a range with no other replica lets its log go of the entries it applied, given
/// [`SHED_APPLIED_ENV`]'s value `env`: always, unless it is `off`.
fn shed_applied_from(env: Option<&str>) -> bool {
    env.map(str::trim) != Some("off")
}

fn task_config(spec: &CoreSpec) -> EngineCoreConfig {
    EngineCoreConfig {
        hello: spec.hello.clone(),
        tick: spec.tick,
        seed: spec.seed ^ 0x5eed,
        tls: spec.peer_tls.clone(),
        origin: spec.origin,
    }
}

/// A core on its shard (023 FR-008): recovers its log and its LSM there and gives its task the
/// logic, the executor of its disk and its part of the node's device log.
fn open_core(
    mut spec: CoreSpec,
    place: &DiskPlace,
) -> Result<(NodeLogic, ShardDisk, Option<LogPort>), NodeError> {
    let Some(mut port) = spec.log.take() else {
        return Err(NodeError::Config(format!("core {}: no raft log", spec.core)));
    };
    // The executor of the core's disk on its shard (023 FR-010): the recovery waits on it.
    let mut disk = place.on_shard()?;
    let logic = build_core(&spec, &mut port, &mut disk)?;
    Ok((logic, disk, Some(port)))
}

/// A running node.
pub struct Node {
    node_id: NodeId,
    cluster_id: [u8; 16],
    cores: u16,
    peer_addr: SocketAddr,
    /// The inter-node address the other nodes call, and the node's name in the cluster.
    advertised_peer: String,
    /// What makes senders of the cores' mailboxes: the node is shared between threads, and each
    /// call makes its own sender (012 FR-005).
    senders: Vec<CoreSenders<NodeMsg>>,
    cores_run: Vec<CoreRun>,
    client: Option<ClientListener>,
    /// What opens and closes the replica set port as Group 0 says (018 FR-016).
    replica_port: Option<crate::replica_port::PortKeeper>,
    /// The keeper of this node's copies of the loaded embedding models (026 FR-014).
    embed_models: Option<crate::client_tasks::Task>,
    /// The administration port (007 FR-020).
    admin: Option<crate::node_ports::AdminPort>,
    http: Option<crate::node_ports::HttpPort>,
    /// The port of the BI tools (025 FR-070).
    sql: Option<crate::node_ports::SqlListener>,
    /// The port of Flight SQL (025 FR-076).
    flight: Option<crate::node_ports::FlightListener>,
    clock: ClockKeeper,
    routes: SharedRoutes,
    /// Issues enrollment tokens, on a node with a PKI.
    enroller: Option<Enroller>,
    /// Its memory and the split between its cores (012 FR-013).
    memory: Option<crate::memory::MemoryBudget>,
    /// The CPU of each core (012 FR-006).
    cpus: Vec<Option<usize>>,
    /// Each core's LSM configuration.
    lsm: LsmConfig,
    /// Set by a client's `shutdown` (007 FR-018).
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// The node's state as the clients' port shows it, with its quiesce period.
    presence: Arc<NodePresence>,
    /// The roles the cores publish (H-039).
    roles: Arc<NodeRoles>,
    /// The node's cursors and sessions: a stop ends the statements its SQL cursors keep (025 FR-025).
    sessions: Arc<Shared>,
    /// The Raft log of the node's cores (012 FR-035), or the log of each one (FR-038).
    device_logs: Vec<DeviceLog>,
    /// Whether the OCSP stapler runs on shard 0.
    stapling: bool,
    _lock: Option<FileLock>,
    /// The engine its cores run on, one shard each (023 FR-008); dropped last, once nothing
    /// talks to its shards.
    engine: Option<NodeEngine>,
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("node_id", &self.node_id)
            .field("cores", &self.cores)
            .field("peer_addr", &self.peer_addr)
            .finish()
    }
}

/// How long a member waits for Group 0 to take an enrollment token.
pub(crate) const ENROLL_WAIT: Duration = Duration::from_secs(10);

/// Issues an enrollment token valid for `ttl` with `enroller`'s CA (013 FR-005): Group 0, through
/// `core0`, records it, and the returned text starts a node with
/// `--join <addr> --enroll-token <text>`.
pub(crate) fn enroll_token(
    enroller: &Enroller,
    core0: &CoreSender<NodeMsg>,
    ttl: Duration,
) -> Result<String, String> {
    let mut raw = [0u8; TOKEN_ID_LEN + SECRET_LEN];
    teseladb_sys::fill_random(&mut raw).map_err(|e| e.to_string())?;
    let mut token = Token {
        fingerprint: enroller.fingerprint(),
        id: [0; TOKEN_ID_LEN],
        secret: [0; SECRET_LEN],
    };
    token.id.copy_from_slice(&raw[..TOKEN_ID_LEN]);
    token.secret.copy_from_slice(&raw[TOKEN_ID_LEN..]);
    raw.fill(0);
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let expires = u64::try_from(now_ms + ttl.as_millis()).unwrap_or(u64::MAX);
    let cmd = Group0Command::CreateEnrollToken(token.record(expires));
    match group0_ask(core0, cmd, ENROLL_WAIT)? {
        (Ok(()), _) => Ok(token.to_text()),
        // The identifier is random: Group 0 already has it only if an earlier attempt, which got
        // no answer, created it.
        (Err(Group0Error::EnrollTokenUnknown), true) => Ok(token.to_text()),
        (Err(e), _) => Err(refusal_text(&e)),
    }
}

/// Pause before asking Group 0 again for a change it could not take.
const GROUP0_RETRY: Duration = Duration::from_millis(50);
/// How long a core may take to show its copy of Group 0.
const GROUP0_WAIT: Duration = Duration::from_secs(5);

/// Runs `cmd` on Group 0 through core 0 and waits for the outcome.
pub(crate) fn group0_change(core0: &CoreSender<NodeMsg>, cmd: Group0Command) -> Result<(), String> {
    group0_change_within(core0, cmd, ENROLL_WAIT)
}

/// [`group0_change`] waiting at most `wait`.
fn group0_change_within(
    core0: &CoreSender<NodeMsg>,
    cmd: Group0Command,
    wait: Duration,
) -> Result<(), String> {
    group0_ask(core0, cmd, wait)?.0.map_err(|e| refusal_text(&e))
}

/// Runs `cmd` on Group 0 within `wait`, asking again while core 0 answers `Unavailable` ("try
/// again": the proposal was refused, there is no leader yet, or it ended without an answer).
/// Group 0's verdict, and whether an earlier attempt went unanswered (its change may have gone in
/// all the same).
fn group0_ask(
    core0: &CoreSender<NodeMsg>,
    cmd: Group0Command,
    wait: Duration,
) -> Result<(Result<(), Group0Error>, bool), String> {
    let deadline = Instant::now() + wait;
    let mut retried = false;
    loop {
        let (tx, rx) = teseladb_io::engine::answer::channel();
        let req = CatalogReq::Security(cmd.clone());
        core0
            .send_waiting(CoreInput::App(NodeMsg::Catalog(req, tx)))
            .map_err(|_| "the node is stopping".to_owned())?;
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(CatalogAnswer::Done(_)) => return Ok((Ok(()), retried)),
            Ok(CatalogAnswer::Refused(e)) => return Ok((Err(e), retried)),
            Ok(_) | Err(_) => {}
        }
        if Instant::now() + GROUP0_RETRY >= deadline {
            return Err("the cluster did not answer".to_owned());
        }
        retried = true;
        // Parks an engine thread (a handler that asked), sleeps any other.
        teseladb_io::engine::wait::sleep(GROUP0_RETRY);
    }
}

/// What a refusal of Group 0 means to whoever asked.
fn refusal_text(e: &Group0Error) -> String {
    match e {
        Group0Error::EnrollTokenUsed => "the enrollment token was already used".to_owned(),
        Group0Error::EnrollTokenExpired => "the enrollment token expired".to_owned(),
        Group0Error::EnrollTokenUnknown => {
            "the enrollment token is not known to the cluster".to_owned()
        }
        e => format!("Group 0 refused it: {e:?}"),
    }
}

/// Whether node `me` is an active member as its copy of Group 0 sees it. A node that drains or was
/// removed no longer hears from Group 0: a change it asked for could be taken without its knowing.
fn active_member(core0: &CoreSender<NodeMsg>, me: NodeId) -> bool {
    let (tx, rx) = teseladb_io::engine::answer::channel();
    if core0.send_waiting(CoreInput::App(NodeMsg::View(tx))).is_err() {
        return false;
    }
    rx.recv_timeout(GROUP0_WAIT).is_ok_and(|v| {
        v.node_states.iter().any(|(id, state)| *id == me && *state == NodeState::Active)
    })
}

/// A member's answer to an enrollment: the key is checked, Group 0 takes the token, and the node
/// gets its certificate and the sealed keys. A node that leaves the cluster refuses before Group 0
/// takes the token, which then enrolls the node through another seed.
fn enroll_one(
    e: &Enroller,
    core0: &CoreSender<NodeMsg>,
    me: NodeId,
    req: &EnrollRequest,
) -> Result<EnrollAccepted, String> {
    Enroller::public_key(req)?;
    if !active_member(core0, me) {
        return Err("this node is not an active member of the cluster".to_owned());
    }
    let secret_hash = crate::enroll::secret_hash(&req.secret);
    group0_change(core0, Group0Command::ConsumeEnrollToken { id: req.token_id, secret_hash })?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    e.accept(req, now, &mut |b| teseladb_sys::fill_random(b))
}

/// The inter-node address the other nodes call: `advertise` or the IP the node listens on, with
/// the port it listens on (001 T052). An unspecified address (0.0.0.0, `::`) is refused: no node
/// can call it, and a second node would join with the name of the first.
fn advertised(advertise: Option<&str>, peer_addr: SocketAddr) -> Result<String, NodeError> {
    let port = peer_addr.port();
    let host = advertise.map_or_else(|| peer_addr.ip().to_string(), str::to_owned);
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) if ip.is_unspecified() => Err(NodeError::Config(format!(
            "the inter-node address {} cannot be called by another node: give the address of \
             this node with --advertise",
            SocketAddr::new(ip, port)
        ))),
        Ok(ip) => Ok(SocketAddr::new(ip, port).to_string()),
        Err(_) => Ok(format!("{host}:{port}")),
    }
}

/// A node's engine as [`start_engine`] started it.
struct StartedEngine {
    engine: NodeEngine,
    cfg: teseladb_io::engine::EngineConfig,
    /// Why its memory is in ordinary pages, if it is.
    ordinary_pages: Option<String>,
    /// The peer address it reserved.
    peer_addr: SocketAddr,
}

/// Starts the node's engine for `cores` and reserves its peer port at `at` on shard 0 (023
/// FR-015, T055): a shard per core where `--cpu-list` says, the node's memory split evenly between
/// the shards, on huge pages when the system has them (023 FR-027, FR-028, FR-014).
fn start_engine(cfg: &NodeConfig, cores: u16, at: SocketAddr) -> Result<StartedEngine, NodeError> {
    let (mut engine_cfg, ordinary_pages) = teseladb_io::engine::resources::engine_config(
        cores,
        &cfg.placement,
        cfg.memory_limit,
        cfg.files,
    )
    .map_err(NodeError::Config)?;
    engine_cfg.idle_poll_us = cfg.idle_poll_us;
    let engine = NodeEngine::start(&engine_cfg)?;
    // A port that cannot be opened names itself and its address, as before the engine started.
    let peer_addr = engine
        .reserve_peers(at, 0, cores)
        .map_err(|e| crate::node_ports::port_error(crate::node_ports::PEERS, at, &e))?;
    Ok(StartedEngine { engine, cfg: engine_cfg, ordinary_pages, peer_addr })
}

/// What a new node learns before it creates anything: the cluster it joined, if any.
fn join_first(
    cfg: &NodeConfig,
    meta_disk: &mut dyn Disk,
    advertised_peer: &str,
) -> Result<Option<JoinAccepted>, NodeError> {
    let req = JoinRequest {
        name: advertised_peer.to_owned(),
        peer_addr: advertised_peer.to_owned(),
        http_addr: cfg.admin_addr.clone(),
        native_addr: cfg.native_addr.clone(),
        cores: cfg.cores.unwrap_or(0),
        inference: cfg.inference.to_bytes(),
    };
    let seeds = cfg.join.join(",");
    cfg.startup_log.step("joining the cluster", &[("seeds", &seeds)]);
    let a = join_cluster_with(
        &cfg.join,
        &req,
        cfg.join_deadline,
        cfg.peer_tls.as_ref(),
        &cfg.startup_log,
    )?;
    cfg.startup_log.step("joined the cluster", &[("node_id", &a.node_id.0), ("cores", &a.cores)]);
    if cfg.cores.is_some_and(|c| c != a.cores) {
        return Err(NodeError::Join(format!(
            "CoreCountMismatch: the cluster has {} cores and --cores is {}",
            a.cores, req.cores
        )));
    }
    // The voters go to disk before `node.meta`: a restart before Group 0 arrives creates the same
    // Group 0 replica.
    let text: Vec<String> = a.voters.iter().map(|(n, _)| n.0.to_string()).collect();
    write_atomic(
        meta_disk,
        Path::new(JOIN_VOTERS),
        text.join("\n").into_bytes(),
        FileId(u32::MAX - 1),
    )?;
    Ok(Some(a))
}

impl Node {
    /// Starts a node with its disks at `place` (its data directory, or in memory); `lock` is the
    /// data directory's lock, held while the node runs.
    pub fn start(
        cfg: NodeConfig,
        place: DiskPlace,
        lock: Option<FileLock>,
    ) -> Result<Node, NodeError> {
        // Every node's JavaScript reads the deadline of its command and waits in `sleep`, also
        // one a test or a tool starts without `teseladb start` (016 FR-007).
        crate::install_js_host();
        let log = cfg.startup_log.clone();
        // The node's CPUs, for its fold threads (012 FR-037) and for the thread of its log's
        // writer (012 FR-041): those of `--cpu-list`, or those this thread may use, read before
        // the engine starts and pins its own.
        let fold_cpus = match &cfg.placement {
            teseladb_io::engine::Placement::List(cpus) => Some(Cpus::of(cpus)),
            _ => Cpus::of_this_thread().ok(),
        };
        // The inference threads' own CPUs may not be the reactors' (026 FR-082): the node does not start.
        let reactor_cpus = match &cfg.placement {
            teseladb_io::engine::Placement::List(cpus) => cpus.clone(),
            _ => Vec::new(),
        };
        crate::inference_pool::check_cpu_list(&cfg.inference_pool.cpu_list, &reactor_cpus)
            .map_err(NodeError::Config)?;
        // `node.meta` and the data format size the engine: read before it starts.
        let mut meta_disk = place.startup_disk()?;
        let existing = read_node_meta(&mut meta_disk)?;
        let import_logs = check_data_format(&mut meta_disk, existing.is_some())?;
        let machine = || thread::available_parallelism().map_or(1, |n| n.get().min(256) as u16);
        // The cores it runs with, unless the cluster it joins says otherwise.
        let first_cores = match (cfg.cores, &existing) {
            (Some(c), _) => c,
            (None, Some(m)) => m.cores as u16,
            (None, None) => machine(),
        };
        // The engine starts first and reserves the peer port on shard 0, so that its address (a
        // port 0 picks one) names the node before it joins; its listener takes the socket over
        // once the cores run (023 FR-015, T055).
        let mut started = start_engine(&cfg, first_cores, cfg.listen_peer)?;
        let peer_addr = started.peer_addr;
        let advertised_peer = advertised(cfg.advertise.as_deref(), peer_addr)?;
        log.step("peer port open", &[("addr", &peer_addr)]);
        // A node without an identifier (a new directory, or one that stopped between `node.meta`
        // and the write of its identifier) joins with `--join` before creating anything: it adopts
        // the cluster's identifier and cores. One that had started joining never founds a cluster.
        let unassigned = existing.as_ref().is_none_or(|m| m.node_id == 0);
        let started_joining = read_join_voters(&mut meta_disk)?.is_some();
        let joined = match unassigned && !cfg.join.is_empty() {
            true => join_first(&cfg, &mut meta_disk, &advertised_peer)?,
            false => None,
        };
        if unassigned && joined.is_none() && started_joining {
            return Err(NodeError::Config(
                "the node stopped while joining a cluster, before it got its identifier; start it \
                 again with --join"
                    .into(),
            ));
        }
        let cluster_id = match &joined {
            Some(a) => a.cluster_id,
            None => {
                let mut id = [0u8; 16];
                id[..8].copy_from_slice(&random_u64().to_le_bytes());
                id[8..].copy_from_slice(&random_u64().to_le_bytes());
                id
            }
        };
        let cores = match (cfg.cores, &existing, &joined) {
            (None, None, Some(a)) => a.cores,
            _ => first_cores,
        };
        if cores != first_cores {
            // The cluster it joined has another number of cores: an engine of as many shards,
            // listening where the first one did.
            log.step("engine restarted for the cluster's cores", &[("cores", &cores)]);
            started.engine.stop();
            started = start_engine(&cfg, cores, peer_addr)?;
        }
        let StartedEngine { engine, cfg: engine_cfg, ordinary_pages, .. } = started;
        // Its memory, split between its cores the way the engine splits it (012 FR-013).
        let memory = engine_cfg.memory.map(|total| crate::memory::MemoryBudget::new(total, cores));
        let lsm = memory.map_or_else(|| cfg.lsm.clone(), |m| m.lsm(&cfg.lsm));
        // The memtables and the logs of every core, counted together (012 FR-018, FR-019).
        let memtables = memory.map_or(u64::MAX, |m| {
            m.part(crate::memory::Component::Memtables).saturating_mul(u64::from(cores))
        });
        // The entries of a core's log live in its memory (023 FR-028).
        let core_memory = memory.map_or(u64::MAX, |m| m.per_core());
        let log_budget = crate::pressure::log_budget_from(
            std::env::var(crate::pressure::LOG_BUDGET_ENV).ok().as_deref(),
        );
        let pressure = Arc::new(NodePressure::with_log_budget(
            cores,
            cfg.storage.wal_segment_size,
            memtables,
            core_memory,
            log_budget,
        ));
        // Where each core runs (012 FR-006): shard k on the k-th CPU of the engine's cpuset.
        let cpus: Vec<Option<usize>> = match engine_cfg.cpus.is_empty() {
            true => vec![None; usize::from(cores)],
            false => engine_cfg.cpus.iter().copied().map(Some).collect(),
        };
        let mut meta = open_node(&mut meta_disk, u32::from(cores), cluster_id, now_ms())?;
        // A node that joins gets its identifier and cluster from the cluster; the node that creates
        // the cluster is node 1 (Group 0 `Bootstrap`).
        if let Some(a) = &joined {
            meta.node_id = a.node_id.0;
            meta.cluster_id = a.cluster_id;
            write_node_meta(&mut meta_disk, &meta)?;
        } else if meta.node_id == 0 {
            meta.node_id = FOUNDER.0;
            write_node_meta(&mut meta_disk, &meta)?;
        }
        let node_id = NodeId(meta.node_id);
        let group0 = match read_join_voters(&mut meta_disk)? {
            Some(voters) => GroupDesc { group: GROUP0, voters, learners: vec![node_id] },
            None if node_id == FOUNDER => {
                GroupDesc { group: GROUP0, voters: vec![FOUNDER], learners: Vec::new() }
            }
            None => {
                return Err(NodeError::Config(format!(
                    "node {node_id:?} joined a cluster but {JOIN_VOTERS} is missing"
                )));
            }
        };
        // One clock for the node's cores, under the bound in `node.meta` (005 FR-003).
        let (clock, mut clock_keeper) = start_clock(&mut meta_disk, &meta)?;
        let addrs = NodeAddrs {
            // The name identifies the node in the cluster: its advertised inter-node address.
            name: advertised_peer.clone().into_bytes(),
            peer_addr: advertised_peer.clone().into_bytes(),
            http_addr: cfg.admin_addr.clone().into_bytes(),
            native_addr: cfg.native_addr.clone().into_bytes(),
            cores,
        };
        let hello = Hello {
            cluster_id: meta.cluster_id,
            node_id,
            core: 0,
            cores,
            peer_addr: advertised_peer.clone(),
            http_addr: cfg.admin_addr.clone(),
            native_addr: cfg.native_addr.clone(),
            versions: teseladb_io::peer::Versions::OWN,
        };
        let seed = cfg.seed.unwrap_or_else(random_u64);

        let hosting = Hosting::default();
        let routes = SharedRoutes::default().with_hosting(hosting.clone());
        // A node without an identifier never served a client: it let no write of a tenant through
        // before this start (007 FR-031).
        if unassigned {
            routes.limiter().count_from_start();
        }
        let mut tables =
            cfg.client.as_ref().map_or_else(NodeSessions::default, ClientConfig::sessions);
        if let Some(dir) = &cfg.data_dir {
            // What the host has of the settings of a data node (012 FR-036).
            crate::host_settings::HostSettings::read(dir).log();
            // The segments of the search indexes, one file per index (011 FR-012).
            crate::search_segments::open(dir, &mut tables.search)?;
            // What aggregation stages write past their memory (010 FR-010).
            // The runs a previous process left go now, before the engine runs; from then on each
            // shard's disk executor writes them (023 FR-010).
            let root = dir.join(crate::spill::SPILL_DIR);
            let mut disk = teseladb_io::files::BlockingDisk::open(root.clone())?;
            crate::spill::clear(&mut disk).map_err(|e| io::Error::other(e.message))?;
            // The aggregations' runs and the SQL's files share the store: sealed with the node's
            // ring when it encrypts at rest, and counted together against the volume (025 FR-035).
            let temp = Arc::new(crate::spill::TempStore::new(
                root.clone(),
                dir.clone(),
                cfg.storage.encryption.clone(),
            ));
            let shards = crate::spill::ShardSpillDisk::new(root);
            tables.spill.store =
                Some(Arc::new(crate::spill::DiskSpill::in_temp(shards, Arc::clone(&temp))));
            tables.spill.sql_temp = Some(temp as Arc<dyn std::any::Any + Send + Sync>);
        }
        // The SQL's statements of a core hold at most a quarter of its memory (025 FR-034).
        tables.spill.sql_share_bytes =
            memory.map(|m| usize::try_from(m.sql_ceiling()).unwrap_or(usize::MAX));
        // The search segments in memory stay within the cores' parts for them (D-105): past
        // them, indexes go to their files until a query needs them again.
        tables.search.set_memory_limit(
            memory.map(|m| m.part(crate::memory::Component::SearchSegments) * u64::from(cores)),
        );
        // The open cursors' computed results stay within the cores' parts for cursors (D-105).
        tables.spill.cursor_bytes = memory.map(|m| {
            let part = m.part(crate::memory::Component::Cursors) * u64::from(cores);
            usize::try_from(part).unwrap_or(usize::MAX)
        });
        // A stage holds at most the core's part for aggregations (D-105).
        tables.spill.stage_bytes = memory.map(|m| {
            usize::try_from(m.part(crate::memory::Component::Aggregations)).unwrap_or(usize::MAX)
        });
        let sessions: Arc<Shared> = Arc::new(Mutex::new(tables));
        // Created before the cores' runtimes start: see `AuthGate`.
        let auth = Arc::new(AuthGate::default());
        let keys =
            cfg.clustertime_sealer.as_ref().map(|s| (s.clone(), Arc::new(KeySlot::default())));
        let loads = Arc::new(SharedLoads::new(usize::from(cores), cfg.data_dir.clone()));
        let presence = Arc::new(NodePresence::default());
        let roles = Arc::new(NodeRoles::default());
        // One origin for the monotonic time of every core, and where each core publishes the
        // views of its ranges: the client workers read both (005 FR-028).
        let origin = Instant::now();
        let views: Vec<RangeViews> = (0..cores).map(|_| RangeViews::default()).collect();
        // The HTTP requests other nodes forward to this node's port; without a port core 0
        // answers them empty.
        let http_forwards = Arc::new(crate::logic::HttpForwardSlot::default());
        let mut senders = Vec::new();
        let mut threads = Vec::new();
        log.step("starting the cores", &[("node_id", &node_id.0), ("cores", &cores)]);
        // The Raft logs of every core, in one log of the device (012 FR-035, D-154).
        // Its records carry the HLC bound (005 FR-003, D-172): no core gives a mark before the
        // clock passes the highest bound the log kept.
        let log_bound = clock_keeper.log_bound();
        // The engine of the node (started above): one shard per core, core k on shard k (023
        // FR-008), and the line that says how it runs (`contracts/cli-engine.md`); the log's
        // writer runs on shard 0 (023 FR-013).
        // Server-side JavaScript of every port runs on stacks of its own (016 A016-3-18).
        crate::client_listener::set_deep_stack();
        // The keeper of the clock's bound, a task of shard 0 on the engine's disk executor.
        let keeper_place = place.clone();
        clock_keeper.run_on(
            0,
            Box::new(move || {
                let disk = keeper_place
                    .on_shard()
                    .map_err(|_| StorageError::Io { op: "open", errno: IoErrno::Io })?;
                Ok(Box::new(disk) as Box<dyn Disk>)
            }),
        )?;
        // From here on what runs on the shards stops if the start fails, before the engine stops.
        let mut undo = crate::node_undo::StartUndo::new(clock_keeper);
        let backend = teseladb_io::engine::resources::backend_name();
        log.step(&engine_cfg.describe(&backend).to_string(), &[("shards", &engine.shards())]);
        if let Some(why) = &ordinary_pages {
            log.step("engine memory in ordinary pages", &[("why", why)]);
        }
        let log_per_core = cfg.log_per_core.unwrap_or_else(|| {
            crate::log_place::per_core(
                std::env::var(crate::log_place::LOG_PER_CORE_ENV).ok().as_deref(),
            )
        });
        let log_on_thread = cfg.log_on_thread.unwrap_or_else(|| {
            crate::log_place::on_thread(
                std::env::var(crate::log_place::LOG_WRITER_ENV).ok().as_deref(),
            )
        });
        let log_run = crate::log_place::LogRun {
            per_core: log_per_core,
            on_thread: log_on_thread,
            cpus: fold_cpus,
        };
        let (device_logs, mut ports) =
            crate::log_place::start(&engine, &place, cores, log_run, &log_bound)?;
        undo.device_logs = device_logs;
        crate::clock::wait_past(&clock, log_bound.durable());
        let recovered: usize = undo.device_logs.iter().map(DeviceLog::recovered_files).sum();
        log.step("raft log", &[("files", &recovered), ("logs", &undo.device_logs.len())]);
        if import_logs {
            let mut disk = place.startup_disk()?;
            for port in &mut ports {
                import_wal(port, &mut disk)?;
            }
            let text = DATA_FORMAT.to_string().into_bytes();
            write_atomic(&mut disk, Path::new(DATA_FORMAT_FILE), text, FileId(u32::MAX - 2))?;
            log.step("raft logs moved to the device log", &[("cores", &cores)]);
        }
        // The outbound clients (LDAP, KMIP, HTTPS) run on it from now on (023 FR-024).
        crate::outbound::install(Arc::new(crate::outbound::NodeRunner(engine.poster())));
        undo.outbound = true;
        // The OCSP stapler of the clients' certificate, as a task of shard 0 (023 FR-023).
        let certs = cfg.client.as_ref().and_then(|c| c.certificates.clone());
        undo.stapling = match (&cfg.ocsp_issuer, certs) {
            (Some(issuer), Some(certs)) => crate::ocsp_staple::start_for(certs, issuer),
            _ => false,
        };
        let mut ports = ports.into_iter();
        for k in 0..cores {
            let began = Instant::now();
            let group0 = (k == 0).then(|| Group0Spec {
                desc: group0.clone(),
                founder: (node_id == FOUNDER).then(|| (meta.cluster_id, addrs.clone())),
                addrs: addrs.clone(),
                boot_epoch: meta.boot_epoch,
                tags: cfg.tags.clone(),
                archive: crate::node_versions::ArchiveFlags {
                    url: cfg.client.as_ref().is_some_and(|c| c.archive.is_some()),
                    encrypts: cfg.storage.encryption.is_some()
                        || cfg
                            .client
                            .as_ref()
                            .and_then(|c| c.archive.as_ref())
                            .is_some_and(|a| a.encryption.is_some()),
                    pki: cfg.peer_tls.is_some()
                        || cfg
                            .client
                            .as_ref()
                            .and_then(|c| c.archive.as_ref())
                            .is_some_and(|a| a.shared.is_some()),
                },
                non_voting: cfg.non_voting,
                inference: cfg.inference.clone(),
                builtin_models: cfg.builtin_models.clone(),
            });
            let spec = CoreSpec {
                core: k,
                log: ports.next(),
                node_cores: cores,
                node_id,
                clock: clock.clone(),
                storage: cfg.storage.clone(),
                lsm: lsm.clone(),
                shared_files: cfg.shared_files,
                pressure: pressure.clone(),
                snapshot_entries: cfg.snapshot_entries,
                seed: seed.wrapping_add(u64::from(k)),
                group0,
                split_bytes: cfg.split_bytes,
                routes: (k == 0).then(|| routes.clone()),
                hello: Hello { core: k, ..hello.clone() },
                tick: cfg.tick,
                sessions: (k == 0).then(|| sessions.clone()),
                search: sessions.clone(),
                auth: (k == 0).then(|| auth.clone()),
                root_user: if k == 0 { cfg.root_user.clone() } else { None },
                clustertime_keys: if k == 0 { keys.clone() } else { None },
                peer_tls: cfg.peer_tls.clone(),
                loads: loads.clone(),
                roles: roles.clone(),
                presence: (k == 0).then(|| presence.clone()),
                http_forwards: (k == 0).then(|| http_forwards.clone()),
                hosting: hosting.clone(),
                views: views[usize::from(k)].clone(),
                origin,
            };
            // Its log and its LSM recover on its shard, where its state lives.
            let task = task_config(&spec);
            let built = engine.start_core(
                k,
                task,
                {
                    let place = place.clone();
                    // A core that dies while it opens fails the start as that core, not as an
                    // engine that stopped: the engine goes on and the node stops its cores.
                    move || {
                        let opened = std::panic::AssertUnwindSafe(|| open_core(spec, &place));
                        std::panic::catch_unwind(opened)
                            .unwrap_or_else(|_| Err(NodeError::Config(format!("core {k} failed"))))
                    }
                },
                |_logic, _disk: ShardDisk, _gone| (),
            );
            match built {
                Ok(core) => {
                    let ms = began.elapsed().as_millis();
                    log.step("core started", &[("core", &k), ("ms", &ms)]);
                    senders.push(core.sender());
                    threads.push(core);
                }
                Err(e) => {
                    stop_cores(&senders, threads);
                    return Err(e);
                }
            }
        }
        for s in &senders {
            // A core that already stopped is noticed by whoever talks to it.
            let _ = s.send_waiting(CoreInput::App(NodeMsg::Cores(senders.clone())));
        }
        // The acceptors of the shards share these handlers, which run in their engine threads.
        let core0 = senders[0].senders();
        let join: JoinHandler = Arc::new(move |req| {
            let (tx, rx) = teseladb_io::engine::answer::channel();
            core0
                .sender()
                .send_waiting(CoreInput::App(NodeMsg::Join(req, tx)))
                .map_err(|_| "the node is stopping".to_owned())?;
            rx.recv_timeout(JOIN_TIMEOUT).map_err(|_| "timeout".to_owned())?
        });
        let enroll = cfg.enroller.clone().map(|e| {
            let core0 = senders[0].senders();
            let handler: EnrollHandler =
                Arc::new(move |req| enroll_one(&e, &core0.sender(), node_id, &req));
            handler
        });
        let opts = AcceptorOptions { join: Some(join), enroll, tls: cfg.peer_tls.clone() };
        // Shard 0 takes over the socket it reserved: the engine hands each connection to the
        // shard of the core it is for (023 FR-015).
        if let Err(e) = engine.listen_peers(peer_addr, &hello, &opts, 0, cores) {
            stop_cores(&senders, threads);
            return Err(NodeError::Io(crate::node_ports::port_error(
                crate::node_ports::PEERS,
                peer_addr,
                &e,
            )));
        }
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // The fold threads (012 FR-037), with a handle of their own to the node.
        let folds = crate::fold_pool::FoldPool::start(
            &NodeHandle {
                node: node_id,
                senders: senders.iter().map(CoreSender::senders).collect(),
                clock: clock.clone(),
                sessions: sessions.clone(),
                routes: routes.clone(),
                auth: auth.clone(),
                shutdown: shutdown.clone(),
                views: views.clone(),
                origin,
                data_dir: cfg.data_dir.clone(),
                folds: None,
                fold_pieces: 0,
                fold_spans: false,
            },
            cfg.fold_threads.unwrap_or_else(|| {
                crate::fold_pool::fold_threads(
                    std::env::var(crate::fold_pool::FOLD_THREADS_ENV).ok().as_deref(),
                )
            }),
            random_u64(),
            fold_cpus,
        );
        // The inference threads (026 FR-082), outside the engine like the fold threads.
        crate::inference_pool::set_node_pool(crate::inference_pool::InferencePool::start(
            &cfg.inference_pool,
            fold_cpus,
        ));
        // The two diagnosis switches of the index scans, which their crate cannot read by itself.
        teseladb_wire::commands::index_runs::configure(
            std::env::var(teseladb_wire::commands::index_runs::RUNS_ENV).ok().as_deref(),
            std::env::var(teseladb_wire::commands::index_runs::ENTRIES_ENV).ok().as_deref(),
        );
        let fold_pieces = cfg.fold_pieces.unwrap_or_else(|| {
            crate::fold_pool::fold_pieces(
                std::env::var(crate::fold_pool::FOLD_PIECES_ENV).ok().as_deref(),
                senders.len(),
            )
        });
        let fold_spans = cfg.fold_spans.unwrap_or_else(|| {
            crate::fold_pool::fold_spans(
                std::env::var(crate::fold_pool::FOLD_SPANS_ENV).ok().as_deref(),
            )
        });
        // The leaf fragments of SQL statements that reach the node run with a handle of their own (025 FR-044).
        crate::sql_host::serve(NodeHandle {
            node: node_id,
            senders: senders.iter().map(CoreSender::senders).collect(),
            clock: clock.clone(),
            sessions: sessions.clone(),
            routes: routes.clone(),
            auth: auth.clone(),
            shutdown: shutdown.clone(),
            views: views.clone(),
            origin,
            data_dir: cfg.data_dir.clone(),
            folds: folds.clone(),
            fold_pieces,
            fold_spans,
        });
        // The built-in models' tables are paged in and locked before any port takes a client, and the copies of the
        // loaded models have their keeper (026 FR-014).
        crate::embed_models::pin_builtin_tables(&crate::embed_models::builtin_files());
        crate::embed_models::hold_builtins();
        // The instructions of the CPU, the math kernels and the second-level cache are read once, at the start: the
        // models are prepared for them and every job of the graph executor gets the cache's size (026 FR-009).
        let cpu = crate::embed_prepare::node_machine();
        crate::log::defer(crate::log::Pending {
            id: crate::embed_models::CPU_READ_ID,
            msg: "The node read its CPU for the math kernels".to_owned(),
            attr: format!(
                "{{\"instructions\":{:?},\"floatKernel\":{:?},\"quantKernel\":{:?},\"l2CacheBytes\":{}}}",
                cpu.instructions.join(","),
                cpu.target.float_kernel(),
                cpu.target.quant_kernel(),
                cpu.l2_cache_size
            ),
        });
        undo.embed_models = crate::embed_models::spawn(
            NodeHandle {
                node: node_id,
                senders: senders.iter().map(CoreSender::senders).collect(),
                clock: clock.clone(),
                sessions: sessions.clone(),
                routes: routes.clone(),
                auth: auth.clone(),
                shutdown: shutdown.clone(),
                views: views.clone(),
                origin,
                data_dir: cfg.data_dir.clone(),
                folds: folds.clone(),
                fold_pieces,
                fold_spans,
            },
            crate::embed_models::Keep {
                budget: cfg.inference.model_memory_free,
                abandon: cfg.embed_load_abandon,
            },
        );
        let client = match &cfg.client {
            None => None,
            Some(c) => {
                let handle = NodeHandle {
                    node: node_id,
                    senders: senders.iter().map(CoreSender::senders).collect(),
                    clock: clock.clone(),
                    sessions: sessions.clone(),
                    routes: routes.clone(),
                    auth: auth.clone(),
                    shutdown: shutdown.clone(),
                    views: views.clone(),
                    origin,
                    data_dir: cfg.data_dir.clone(),
                    folds: folds.clone(),
                    fold_pieces,
                    fold_spans,
                };
                let mut state = NodeClockState::new(clock.clone(), random_u64())
                    .with_handle(handle)
                    .with_presence(presence.clone());
                if let Some((_, slot)) = &keys {
                    state = state.with_keys(slot.clone());
                }
                let port_state = Arc::new(NodeClockState::clone(&state).on_replica_set_port());
                undo.replica_port = Some(crate::replica_port::PortKeeper::spawn(
                    c.clone(),
                    port_state,
                    presence.clone(),
                    cfg.client_hooks,
                ));
                let state = Arc::new(state);
                match ClientListener::spawn_with(c, state, cfg.client_hooks) {
                    Ok(l) => {
                        for a in l.addrs() {
                            log.step("listening for clients", &[("addr", a)]);
                        }
                        Some(l)
                    }
                    Err(e) => {
                        engine.stop_peers(None);
                        stop_cores(&senders, threads);
                        return Err(NodeError::Io(e));
                    }
                }
            }
        };
        // The HTTP port counts its requests where `/metrics` of the administration port reads
        // them (019 FR-030).
        let http_metrics =
            Arc::new(std::sync::Mutex::new(teseladb_http::metrics::HttpMetrics::default()));
        let admin = match cfg.admin_listen {
            None => None,
            Some(at) => {
                let backend = NodeAdmin {
                    handle: NodeHandle {
                        node: node_id,
                        senders: senders.iter().map(CoreSender::senders).collect(),
                        clock: clock.clone(),
                        sessions: sessions.clone(),
                        routes: routes.clone(),
                        auth: auth.clone(),
                        shutdown: shutdown.clone(),
                        views: views.clone(),
                        origin,
                        data_dir: cfg.data_dir.clone(),
                        folds: folds.clone(),
                        fold_pieces,
                        fold_spans,
                    },
                    enroller: cfg.enroller.clone(),
                    certificates: cfg.client.as_ref().and_then(|c| c.certificates.clone()),
                    memory,
                    http_metrics: Some(http_metrics.clone()),
                    data_dir: cfg.data_dir.clone(),
                    engine: Some(engine.probe()),
                };
                let handler: Handler = Arc::new(move |req, caller| answer(req, caller, &backend));
                let certs = cfg.client.as_ref().and_then(|c| c.certificates.as_deref());
                match crate::node_ports::start_admin(at, handler, cfg.admin_tls.clone(), certs) {
                    Ok(l) => Some(l),
                    Err(e) => {
                        if let Some(c) = client {
                            c.stop();
                        }
                        engine.stop_peers(None);
                        stop_cores(&senders, threads);
                        return Err(NodeError::Io(e));
                    }
                }
            }
        };
        let http = match cfg.http {
            None => None,
            Some(h) => {
                let handle = NodeHandle {
                    node: node_id,
                    senders: senders.iter().map(CoreSender::senders).collect(),
                    clock: clock.clone(),
                    sessions: sessions.clone(),
                    routes: routes.clone(),
                    auth: auth.clone(),
                    shutdown: shutdown.clone(),
                    views: views.clone(),
                    origin,
                    data_dir: cfg.data_dir.clone(),
                    folds: folds.clone(),
                    fold_pieces,
                    fold_spans,
                };
                let mut state = NodeClockState::new(clock.clone(), random_u64())
                    .with_handle(handle.clone())
                    .with_presence(presence.clone());
                if let Some((_, slot)) = &keys {
                    state = state.with_keys(slot.clone());
                }
                let auth = cfg.client.as_ref().is_some_and(|c| c.auth);
                let oidc = cfg.client.as_ref().and_then(|c| c.oidc.clone());
                let mechanisms =
                    cfg.client.as_ref().map(|c| c.mechanisms.clone()).unwrap_or_default();
                let backend = crate::backend::ServerBackend::new(handle.clone(), random_u64())
                    .with_oidc(oidc.clone());
                let service = Arc::new(
                    crate::http_service::NodeHttp::new(handle, Arc::new(state), auth)
                        .with_auth(oidc, mechanisms),
                );
                answer_http_forwards(&http_forwards, service.clone(), backend);
                let advertise = service.clone();
                let certs = cfg.client.as_ref().and_then(|c| c.certificates.as_deref());
                match crate::node_ports::start_http(h, service, http_metrics.clone(), certs) {
                    Ok(l) => {
                        let listening = l.addrs().iter().find(|a| !a.ip().is_unspecified());
                        let authority = cfg
                            .http_advertise
                            .clone()
                            .or_else(|| listening.map(ToString::to_string));
                        if let Some(a) = authority {
                            advertise.advertise(a);
                        }
                        Some(l)
                    }
                    Err(e) => {
                        if let Some(a) = admin {
                            a.stop();
                        }
                        if let Some(c) = client {
                            c.stop();
                        }
                        engine.stop_peers(None);
                        stop_cores(&senders, threads);
                        return Err(NodeError::Io(e));
                    }
                }
            }
        };
        // A non-voting node tagged `workload=analytics` is dedicated to reads (025 FR-082).
        crate::sql::driver::set_dedicated(crate::sql::driver::is_dedicated(
            cfg.non_voting,
            &cfg.tags,
        ));
        // The port of the BI tools (025 FR-070): its connections count among the clients' port's.
        let sql = match cfg.sql.clone() {
            None => None,
            Some(s) => {
                let handle = NodeHandle {
                    node: node_id,
                    senders: senders.iter().map(CoreSender::senders).collect(),
                    clock: clock.clone(),
                    sessions: sessions.clone(),
                    routes: routes.clone(),
                    auth: auth.clone(),
                    shutdown: shutdown.clone(),
                    views: views.clone(),
                    origin,
                    data_dir: cfg.data_dir.clone(),
                    folds: folds.clone(),
                    fold_pieces,
                    fold_spans,
                };
                let mut state = NodeClockState::new(clock.clone(), random_u64())
                    .with_handle(handle.clone())
                    .with_presence(presence.clone());
                if let Some((_, slot)) = &keys {
                    state = state.with_keys(slot.clone());
                }
                let open = client.as_ref().map_or_else(
                    || Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                    ClientListener::connection_count,
                );
                let max = cfg
                    .client
                    .as_ref()
                    .map_or(crate::client_listener::DEFAULT_MAX_CONNECTIONS, |c| c.max_connections);
                let service = Arc::new(crate::sql::listener::SqlService::new(
                    handle,
                    Arc::new(state),
                    s.tls.clone(),
                    open,
                    max,
                ));
                match crate::node_ports::start_sql(s, service) {
                    Ok(l) => {
                        for a in l.addrs() {
                            log.step("listening for the BI tools", &[("addr", a)]);
                        }
                        Some(l)
                    }
                    Err(e) => {
                        if let Some(h) = http {
                            h.stop();
                        }
                        if let Some(a) = admin {
                            a.stop();
                        }
                        if let Some(c) = client {
                            c.stop();
                        }
                        engine.stop_peers(None);
                        stop_cores(&senders, threads);
                        return Err(NodeError::Io(e));
                    }
                }
            }
        };
        // The port of Flight SQL (025 FR-076): the credentials of the HTTP port, its connections among the clients'.
        let flight = match cfg.flight.clone() {
            None => None,
            Some(f) => {
                let handle = NodeHandle {
                    node: node_id,
                    senders: senders.iter().map(CoreSender::senders).collect(),
                    clock: clock.clone(),
                    sessions: sessions.clone(),
                    routes: routes.clone(),
                    auth: auth.clone(),
                    shutdown: shutdown.clone(),
                    views: views.clone(),
                    origin,
                    data_dir: cfg.data_dir.clone(),
                    folds: folds.clone(),
                    fold_pieces,
                    fold_spans,
                };
                let mut state = NodeClockState::new(clock.clone(), random_u64())
                    .with_handle(handle.clone())
                    .with_presence(presence.clone());
                if let Some((_, slot)) = &keys {
                    state = state.with_keys(slot.clone());
                }
                let open = client.as_ref().map_or_else(
                    || Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                    ClientListener::connection_count,
                );
                let max = cfg
                    .client
                    .as_ref()
                    .map_or(crate::client_listener::DEFAULT_MAX_CONNECTIONS, |c| c.max_connections);
                let auth_on = cfg.client.as_ref().is_some_and(|c| c.auth);
                let oidc = cfg.client.as_ref().and_then(|c| c.oidc.clone());
                let mechanisms =
                    cfg.client.as_ref().map(|c| c.mechanisms.clone()).unwrap_or_default();
                let node = Arc::new(crate::sql::flight::FlightNode::new(
                    handle,
                    Arc::new(state),
                    auth_on,
                    (oidc, mechanisms),
                    (open, max),
                ));
                let certs = cfg.client.as_ref().and_then(|c| c.certificates.as_deref());
                match crate::node_ports::start_flight(f, node, certs) {
                    Ok(l) => {
                        for a in l.addrs() {
                            log.step("listening for Flight SQL", &[("addr", a)]);
                        }
                        Some(l)
                    }
                    Err(e) => {
                        if let Some(s) = sql {
                            s.stop();
                        }
                        if let Some(h) = http {
                            h.stop();
                        }
                        if let Some(a) = admin {
                            a.stop();
                        }
                        if let Some(c) = client {
                            c.stop();
                        }
                        engine.stop_peers(None);
                        stop_cores(&senders, threads);
                        return Err(NodeError::Io(e));
                    }
                }
            }
        };
        let kept = undo.keep();
        Ok(Node {
            node_id,
            cluster_id: meta.cluster_id,
            cores,
            peer_addr,
            advertised_peer,
            senders: senders.iter().map(CoreSender::senders).collect(),
            cores_run: threads,
            client,
            replica_port: kept.replica_port,
            embed_models: kept.embed_models,
            admin,
            http,
            sql,
            flight,
            clock: kept.clock,
            routes,
            enroller: cfg.enroller.clone(),
            memory,
            cpus,
            lsm,
            shutdown,
            presence,
            roles,
            sessions: Arc::clone(&sessions),
            device_logs: kept.device_logs,
            stapling: kept.stapling,
            _lock: lock,
            engine: Some(engine),
        })
    }

    /// The node's memory and the split between its cores (012 FR-013); `None` when none was given
    /// and the system did not say how much there is.
    pub fn memory(&self) -> Option<crate::memory::MemoryBudget> {
        self.memory
    }

    /// A way to the engine's metrics and allocator counters (023 FR-028, FR-030); `None` once the
    /// node stopped.
    pub fn engine_probe(&self) -> Option<teseladb_io::engine::EngineProbe> {
        self.engine.as_ref().map(NodeEngine::probe)
    }

    /// The CPU each core is pinned to, by core (012 FR-006); `None` for a core left unpinned.
    pub fn cpus(&self) -> &[Option<usize>] {
        &self.cpus
    }

    /// The LSM configuration of each core: the node's with the memtables and the block cache in
    /// their parts of the node's memory.
    pub fn core_lsm(&self) -> &LsmConfig {
        &self.lsm
    }

    /// Issues an enrollment token valid for `ttl` (013 FR-005): Group 0 records it and the
    /// returned text starts a node with `--join <addr> --enroll-token <text>`.
    pub fn create_enroll_token(&self, ttl: Duration) -> Result<String, String> {
        let e = self.enroller.as_ref().ok_or("this node has no PKI (--insecure)")?;
        enroll_token(e, &self.senders[0].sender(), ttl)
    }

    /// Whether a client asked the node to stop (`shutdown`, 007 FR-018).
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Enters the quiesce period of a stop (007 FR-027): every `hello` answers
    /// `ShutdownInProgress`, the waiting ones at once, and the other commands still run.
    pub fn quiesce(&self) {
        self.presence.quiesce();
    }

    /// How long no client has started a command other than the handshake since the quiesce
    /// period began.
    pub fn quiet_for(&self) -> Duration {
        self.presence.quiet_for()
    }

    /// The addresses the HTTP port listens on; none if the node did not open it.
    pub fn http_addrs(&self) -> Vec<SocketAddr> {
        self.http.as_ref().map(|h| h.addrs().to_vec()).unwrap_or_default()
    }

    /// The addresses the port of the BI tools listens on; none if the node did not open it.
    pub fn sql_addrs(&self) -> Vec<SocketAddr> {
        self.sql.as_ref().map(|s| s.addrs().to_vec()).unwrap_or_default()
    }

    /// The addresses the port of Flight SQL listens on; none if the node did not open it.
    pub fn flight_addrs(&self) -> Vec<SocketAddr> {
        self.flight.as_ref().map(|f| f.addrs().to_vec()).unwrap_or_default()
    }

    /// Where the administration port listens, if the node opened it.
    pub fn admin_addr(&self) -> Option<SocketAddr> {
        self.admin.as_ref().map(crate::node_ports::AdminPort::local_addr)
    }

    /// This node.
    pub fn node_id(&self) -> NodeId {
        self.node_id
    }

    /// Cluster.
    pub fn cluster_id(&self) -> [u8; 16] {
        self.cluster_id
    }

    /// Cores.
    pub fn cores(&self) -> u16 {
        self.cores
    }

    /// Address the inter-node port listens on.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// The inter-node address the other nodes call (`--advertise` with the port it listens on).
    pub fn advertised_peer(&self) -> &str {
        &self.advertised_peer
    }

    /// Addresses the clients' port listens on (none if the node does not open it).
    pub fn client_addrs(&self) -> &[SocketAddr] {
        self.client.as_ref().map_or(&[], |c| c.addrs())
    }

    /// Whether this node votes in Group 0 with the leader it knows, and its replica's role and
    /// term in the data range, as the cores published them at their last tick: no message (H-039).
    pub fn roles(&self) -> (Option<Group0Place>, Option<DataPlace>) {
        (self.roles.group0(), self.roles.data())
    }

    /// Core 0's view of Group 0; `None` if it does not answer within `timeout`.
    pub fn view(&self, timeout: Duration) -> Option<Group0View> {
        let (tx, rx) = teseladb_io::engine::answer::channel();
        self.senders[0].sender().send(CoreInput::App(NodeMsg::View(tx))).ok()?;
        rx.recv_timeout(timeout).ok()
    }

    /// Waits until Group 0 has the cluster created, this node's current addresses and the `root`
    /// user this node creates, if any ([`Group0View::ready`]; `false` if `timeout` passes first).
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        self.wait_ready_reporting(timeout, timeout, |_| {})
    }

    /// [`Node::wait_ready`] that hands `report` what core 0 saw (`None`: it did not answer) every
    /// `every` while the node is not ready. A view is asked for at most until `timeout` ends.
    pub fn wait_ready_reporting(
        &self,
        timeout: Duration,
        every: Duration,
        mut report: impl FnMut(Option<&Group0View>),
    ) -> bool {
        let start = Instant::now();
        let deadline = start + timeout;
        let mut next_report = start + every;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let view = self.view(deadline - now);
            if view.as_ref().is_some_and(Group0View::ready) {
                return true;
            }
            if Instant::now() >= next_report {
                report(view.as_ref());
                next_report = Instant::now() + every;
            }
            teseladb_io::engine::wait::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the gates of the cluster this node's SQL needs are open (025 FR-056, `serverStatus.sql.ready` without
    /// the node's switch): every node that is not removed recorded a protocol with the SQL frames and the chained
    /// keyed stages. Right after this node or another starts or joins they stay shut until its versions record is
    /// applied, on its first ticks with Group 0.
    pub fn sql_gates_open(&self) -> bool {
        self.routes.sql_frames() && self.routes.stage_chains()
    }

    /// Waits until [`Node::sql_gates_open`] (`false` if `timeout` passes first): what a caller that just started or
    /// joined a node waits for before its first SQL statement.
    pub fn wait_sql_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.sql_gates_open() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            teseladb_io::engine::wait::sleep(Duration::from_millis(5));
        }
    }

    /// The last failed write of the clock bound, while writing it keeps failing.
    pub fn clock_error(&self) -> Option<StorageError> {
        self.clock.error()
    }

    /// A request for a data range, answered within `timeout` by the core that holds the range:
    /// the range of `key` for a put or a get, range `g` otherwise.
    pub fn data(&self, req: DataReq, timeout: Duration) -> Result<DataReply, DataError> {
        let g = match &req {
            DataReq::Put { key, .. } | DataReq::Get { key } => {
                self.routes.lookup(key).map(|e| e.group)
            }
            DataReq::Status(g)
            | DataReq::Cut(g)
            | DataReq::Remote(g, _)
            | DataReq::At(_, g, _)
            | DataReq::Partial(g, ..)
            | DataReq::Folds(g, ..)
            | DataReq::FoldsByIndex(g, ..) => Some(*g),
            DataReq::Lsm | DataReq::Replicas | DataReq::FoldsNext(_) => None,
        };
        let (tx, rx) = teseladb_io::engine::answer::channel();
        let core = usize::from(self.core_of(g.unwrap_or(DATA_RANGE)));
        self.senders[core]
            .sender()
            .send(CoreInput::App(NodeMsg::Data(req, tx)))
            .map_err(|_| DataError::NoAnswer)?;
        match rx.recv_timeout(timeout) {
            Ok(r) => r.map_err(DataError::Range),
            Err(_) => Err(DataError::NoAnswer),
        }
    }

    /// The core that holds range `g` on every node; for a range the table does not know yet,
    /// where Group 0 places the first data range.
    fn core_of(&self, g: GroupId) -> u16 {
        self.routes.entry(g).map_or_else(|| data_range_core(self.cores), |e| e.core)
    }

    /// The ranges the node's routing table knows, in key order.
    pub fn ranges(&self) -> Vec<teseladb_router::table::RouteEntry> {
        self.routes.entries()
    }

    /// Writes `value` at `key` in the data range with `w: "majority"` and `j: true`; the mark of
    /// the write once confirmed. Only the range's leader takes it (`NotLeader` names the leader it
    /// knows).
    pub fn put(&self, key: &[u8], value: &[u8], timeout: Duration) -> Result<Hlc, DataError> {
        self.put_with(key, value, WriteConcern { w: W::Majority, j: true }, timeout)
    }

    /// [`Node::put`] with write concern `wc` (FR-010: `w: 1` is confirmed once the entry is in the
    /// leader's log, and lost if that leader falls before the majority has it).
    pub fn put_with(
        &self,
        key: &[u8],
        value: &[u8],
        wc: WriteConcern,
        timeout: Duration,
    ) -> Result<Hlc, DataError> {
        let req = DataReq::Put { key: key.to_vec(), value: value.to_vec(), wc };
        match self.data(req, timeout)? {
            DataReply::Put(ts) => Ok(ts),
            other => Err(DataError::Unexpected(format!("{other:?}"))),
        }
    }

    /// Reads `key` in the data range on its leader (`linearizable`).
    pub fn get(&self, key: &[u8], timeout: Duration) -> Result<Option<Vec<u8>>, DataError> {
        match self.data(DataReq::Get { key: key.to_vec() }, timeout)? {
            DataReply::Get(v) => Ok(v),
            other => Err(DataError::Unexpected(format!("{other:?}"))),
        }
    }

    /// This node's replica of the first data range; `None` if its core does not answer in
    /// `timeout`.
    pub fn data_status(&self, timeout: Duration) -> Option<DataStatus> {
        self.range_status(DATA_RANGE, timeout)
    }

    /// This node's replica of range `g`; `None` if its core does not answer in `timeout`.
    pub fn range_status(&self, g: GroupId, timeout: Duration) -> Option<DataStatus> {
        match self.data(DataReq::Status(g), timeout) {
            Ok(DataReply::Status(s)) => Some(s),
            _ => None,
        }
    }

    /// Stops the cores, the peers' listener, the device log and the engine.
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// [`Node::stop`] once: a node dropped without a stop stops the same way, as its engine
    /// would otherwise wait for its cores and ports forever.
    fn shutdown(&mut self) {
        let Some(engine) = self.engine.take() else { return };
        // From here the cores dial no other node: the nodes stopped before this one were redialed
        // once a second for as long as the commands and statements below took to end (seconds
        // with a range without its quorum). The links that are up stay until the cores stop.
        for s in &self.senders {
            let _ = s.sender().send_waiting(CoreInput::Leaving);
        }
        if let Some(p) = self.replica_port.take() {
            p.stop();
        }
        if let Some(t) = self.embed_models.take() {
            t.stop();
        }
        // A command still running keeps its connection's task, and so the stop of the clients' port, waiting: a SQL
        // statement whose fragments never answer (a test that held them and failed before it let them go) waited
        // forever. Every operation is marked killed first and stops at its next step, as `killOp` stops it.
        interrupt_operations(&self.sessions);
        if let Some(c) = self.client.take() {
            c.stop();
        }
        if let Some(a) = self.admin.take() {
            a.stop();
        }
        if let Some(f) = self.flight.take() {
            f.stop();
        }
        if let Some(s) = self.sql.take() {
            s.stop();
        }
        if let Some(h) = self.http.take() {
            h.stop();
        }
        // No client reaches the node any more: the statements its SQL cursors keep end while the engine, the cores
        // and the links to the other nodes still run, so their threads, memory and files go and their fragments on
        // other nodes hear the end.
        end_sql_cursors(&self.sessions);
        engine.stop_peers(None);
        let senders: Vec<_> = self.senders.iter().map(CoreSenders::sender).collect();
        stop_cores(&senders, std::mem::take(&mut self.cores_run));
        // Once the cores stopped, the log's writer has nothing more to make durable.
        for l in std::mem::take(&mut self.device_logs) {
            l.stop();
        }
        if self.stapling {
            crate::ocsp_staple::stop_node_stapler();
        }
        // Once the cores stopped, nothing asks for marks: the exact bound is written (D-158), by
        // the keeper on its shard, before the engine stops.
        self.clock.stop();
        // Nothing reaches the shards any more.
        crate::outbound::uninstall();
        // The log lines and audit messages the shards handed to their writers are written
        // before the engine stops; later ones are written at once (023 FR-018).
        crate::outlet::flush_all();
        engine.stop();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Marks every operation of `sessions` in progress for interruption, as `killOp` does: a stopping node waits for no
/// command that would otherwise run on, such as a statement waiting for fragments.
fn interrupt_operations(sessions: &Shared) {
    let hot = teseladb_wire::commands::hot::of(sessions);
    for (id, _) in hot.ops.snapshot() {
        hot.ops.kill(id);
    }
}

/// How long a stopping node waits for the statements of its SQL cursors to end.
const SQL_CURSORS_END: Duration = Duration::from_secs(5);

/// Kills the SQL cursors of `sessions` (025 FR-025): each statement's thread sees its cursor gone, ends its operators,
/// clears its spill files and ends its fragments; waits for them, at most [`SQL_CURSORS_END`].
fn end_sql_cursors(sessions: &Shared) {
    let suffix = format!(".{}", teseladb_wire::commands::sql::CURSOR_COLLECTION);
    let killed =
        teseladb_wire::commands::lock(sessions).cursors.kill_namespaces(|ns| ns.ends_with(&suffix));
    if killed.is_empty() && crate::sql::cursor::open_statements() == 0 {
        return;
    }
    let end = Instant::now() + SQL_CURSORS_END;
    while crate::sql::cursor::open_statements() > 0 && Instant::now() < end {
        thread::sleep(Duration::from_millis(10));
    }
}

/// Stops the cores of `senders` and waits for their tasks.
fn stop_cores(senders: &[CoreSender<NodeMsg>], cores: Vec<CoreRun>) {
    for s in senders {
        let _ = s.send_waiting(CoreInput::Stop);
    }
    for c in cores {
        let _ = c.join();
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::sync::Arc;

    use teseladb_io::engine::core_channel;

    use super::*;

    #[test]
    fn the_applied_entries_are_shed_unless_the_variable_says_off() {
        assert!(shed_applied_from(None));
        assert!(shed_applied_from(Some("on")));
        assert!(!shed_applied_from(Some(" off ")));
        assert_eq!(SHED_APPLIED_ENV, "TESELADB_SHED_APPLIED");
    }

    /// The name a node gives the cluster (001 T052): the advertised host with the port it listens
    /// on, an IPv6 in brackets, and never an unspecified address, which would name every node the
    /// same.
    #[test]
    fn advertised_is_the_host_the_others_call_with_the_port_it_listens_on() {
        let any = |port| SocketAddr::from(([0, 0, 0, 0], port));
        assert_eq!(advertised(Some("tdb-n1"), any(27100)).ok().as_deref(), Some("tdb-n1:27100"));
        assert_eq!(advertised(Some("fd00::5"), any(1)).ok().as_deref(), Some("[fd00::5]:1"));
        let local = SocketAddr::from(([127, 0, 0, 1], 7));
        assert_eq!(advertised(None, local).ok().as_deref(), Some("127.0.0.1:7"));
        for (host, addr) in [(None, any(27100)), (Some("::"), local)] {
            let Err(NodeError::Config(m)) = advertised(host, addr) else { panic!("{host:?}") };
            assert!(m.contains("--advertise"), "{m}");
        }
    }

    /// A core 0 that answers the first catalog request it gets with `answer`.
    fn answering(answer: fn() -> CatalogAnswer) -> CoreSender<NodeMsg> {
        answering_in_turn(vec![answer])
    }

    /// A core 0 that answers its catalog requests with `answers`, one each, in turn.
    fn answering_in_turn(answers: Vec<fn() -> CatalogAnswer>) -> CoreSender<NodeMsg> {
        let (tx, mut mailbox) = core_channel::<NodeMsg>();
        thread::spawn(move || {
            let mut got = Vec::new();
            let mut answers = answers.into_iter();
            let deadline = Instant::now() + ENROLL_WAIT;
            while Instant::now() < deadline {
                mailbox.drain_into(&mut got);
                if let Some(CoreInput::App(NodeMsg::Catalog(_, reply))) = got.pop() {
                    let Some(answer) = answers.next() else { return };
                    let _ = reply.send(answer());
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
        tx
    }

    #[test]
    fn group0s_refusals_of_a_token_say_why() {
        let tick = || Group0Command::ClusterTick { cluster_time_ms: 1 };
        let cases: [(fn() -> CatalogAnswer, &str); 5] = [
            (|| CatalogAnswer::Done(None), ""),
            (|| CatalogAnswer::Refused(Group0Error::EnrollTokenUsed), "already used"),
            (|| CatalogAnswer::Refused(Group0Error::EnrollTokenExpired), "expired"),
            (|| CatalogAnswer::Refused(Group0Error::EnrollTokenUnknown), "not known"),
            (|| CatalogAnswer::Refused(Group0Error::NoSuchNode), "Group 0 refused it"),
        ];
        for (answer, says) in cases {
            let core0 = answering(answer);
            match group0_change(&core0, tick()) {
                Ok(()) => assert!(says.is_empty()),
                Err(e) => assert!(!says.is_empty() && e.contains(says), "{e}"),
            }
        }
    }

    /// A Group 0 that cannot take a change now (a proposal refused under load, no leader yet)
    /// answers `Unavailable`, which means "try again": the change is asked again until it is
    /// taken or the wait ends.
    #[test]
    fn a_change_group0_cannot_take_now_is_asked_again() {
        let tick = || Group0Command::ClusterTick { cluster_time_ms: 1 };
        let busy: fn() -> CatalogAnswer = || CatalogAnswer::Unavailable;
        let core0 = answering_in_turn(vec![busy, busy, || CatalogAnswer::Done(None)]);
        assert_eq!(group0_change(&core0, tick()), Ok(()));
        let core0 = answering_in_turn(vec![busy; 1000]);
        let wait = Duration::from_millis(300);
        let e = group0_change_within(&core0, tick(), wait).unwrap_err();
        assert!(e.contains("did not answer"), "{e}");
    }

    /// A token whose first proposal answered `Unavailable` but went in anyway is refused as known
    /// when asked again: it was created.
    #[test]
    fn a_token_created_by_an_earlier_attempt_counts_as_created() {
        let core0 = answering_in_turn(vec![|| CatalogAnswer::Unavailable, || {
            CatalogAnswer::Refused(Group0Error::EnrollTokenUnknown)
        }]);
        let dir = std::env::temp_dir().join(format!("teseladb-node-token-{}", std::process::id()));
        let pki = crate::pki::load_or_create(
            &dir,
            &crate::pki::PkiParams { now: 1_800_000_000, node_names: Vec::new() },
            &mut |b| teseladb_sys::fill_random(b),
        )
        .unwrap();
        let token = enroll_token(&Enroller::new(&pki), &core0, Duration::from_secs(60)).unwrap();
        assert!(token.starts_with("tdbe1_"), "{token}");
        // Asked once, without an earlier attempt, the same refusal is a refusal.
        let core0 = answering(|| CatalogAnswer::Refused(Group0Error::EnrollTokenUnknown));
        let e = enroll_token(&Enroller::new(&pki), &core0, Duration::from_secs(60)).unwrap_err();
        assert!(e.contains("not known"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The lines a [`StartupLog`] received, as `msg field=value...`.
    fn captured() -> (StartupLog, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let into = lines.clone();
        let log = StartupLog::new(move |msg, fields| {
            let mut line = msg.to_owned();
            for (k, v) in fields {
                line.push_str(&format!(" {k}={v}"));
            }
            into.lock().unwrap().push(line);
        });
        (log, lines)
    }

    #[test]
    fn a_join_nobody_answers_logs_its_failed_attempts() {
        // In its turn: a node's start-up takes the pending log lines of the whole process.
        let _turn = crate::outbound::test_engine::exclusive();
        // A port nothing listens on: bound, then released.
        let dead =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
        let (log, lines) = captured();
        let cfg = NodeConfig {
            cores: Some(1),
            join: vec![dead.clone()],
            join_deadline: Duration::from_millis(1500),
            startup_log: log,
            ..NodeConfig::default()
        };
        let Err(NodeError::Join(e)) = Node::start(cfg, DiskPlace::Memory, None) else {
            panic!("the join should fail");
        };
        assert!(e.contains(&dead), "{e}");
        let lines = lines.lock().unwrap();
        assert!(lines[0].starts_with("peer port open addr=127.0.0.1:"), "{lines:?}");
        assert_eq!(lines[1], format!("joining the cluster seeds={dead}"));
        // The first failed round is logged at once, the next ones at most every JOIN_REPORT.
        let failed: Vec<_> =
            lines.iter().filter(|l| l.starts_with("join attempt failed")).collect();
        assert_eq!(failed.len(), 1, "{lines:?}");
        assert!(failed[0].contains(&dead), "{lines:?}");
    }

    /// The first failed round is logged even when the deadline passes during it: under load, or
    /// with a seed that takes the connection and never answers, the first round alone outlasts
    /// the deadline, and the join gave up without one line about its attempts.
    #[test]
    fn a_first_round_that_outlasts_the_deadline_is_logged() {
        // Bound and kept: the connection waits in its backlog and the handshake gets no answer.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = silent.local_addr().unwrap().to_string();
        let req = JoinRequest {
            name: "joining".to_owned(),
            peer_addr: "127.0.0.1:1".to_owned(),
            http_addr: String::new(),
            native_addr: String::new(),
            cores: 1,
            inference: Vec::new(),
        };
        let (log, lines) = captured();
        let deadline = Duration::from_millis(100);
        let Err(NodeError::Join(e)) =
            join_cluster_with(std::slice::from_ref(&addr), &req, deadline, None, &log)
        else {
            panic!("the join should fail");
        };
        assert!(e.contains(&addr), "{e}");
        let lines = lines.lock().unwrap();
        let failed: Vec<_> =
            lines.iter().filter(|l| l.starts_with("join attempt failed")).collect();
        assert_eq!(failed.len(), 1, "{lines:?}");
        assert!(failed[0].contains(&addr), "{lines:?}");
        drop(silent);
    }

    #[test]
    fn a_report_of_a_node_not_ready_says_what_is_missing() {
        assert_eq!(not_ready(None), "core 0 does not answer");
        let mut v = Group0View {
            bootstrapped: false,
            cluster_id: [0; 16],
            role: None,
            leader: NodeId(0),
            voters: Vec::new(),
            learners: Vec::new(),
            nodes: Vec::new(),
            node_states: Vec::new(),
            addrs_current: false,
            data_range: None,
            root_pending: true,
            non_voting: Vec::new(),
            embedding_models: 0,
        };
        assert_eq!(
            not_ready(Some(&v)),
            "Group 0 has not reached this node, Group 0 lacks this node's addresses, \
             the root user is not in Group 0 yet (leader 0)"
        );
        v.bootstrapped = true;
        v.addrs_current = true;
        v.leader = NodeId(1);
        assert_eq!(not_ready(Some(&v)), "the root user is not in Group 0 yet (leader 1)");
    }

    #[test]
    fn a_group0_change_to_a_core_that_stopped_says_so() {
        let (tx, mailbox) = core_channel::<NodeMsg>();
        drop(mailbox);
        let cmd = Group0Command::ClusterTick { cluster_time_ms: 1 };
        assert_eq!(group0_change(&tx, cmd), Err("the node is stopping".to_owned()));
    }

    #[test]
    fn an_entry_larger_than_a_segment_of_the_log_is_kept() {
        use teseladb_raftlog::format::wal::EntryKind;
        use teseladb_raftlog::{Disk, LogEntry, MemDisk};
        use teseladb_types::{Bytes, Durability, Nanos};
        let cfg = NodeConfig::default().storage;
        assert_eq!(cfg.wal_segment_size, WAL_SEGMENT_BYTES);
        cfg.validate().unwrap();
        let big = usize::try_from(WAL_SEGMENT_BYTES).unwrap() * 3 / 2;
        let entry = |index: u64, len: usize| LogEntry {
            index,
            term: 1,
            kind: EntryKind::Normal,
            data: Bytes::from_vec(vec![7; len]),
        };
        let mut disk = MemDisk::new();
        let g = GroupId(9);
        let mut store = CoreStore::recover(&cfg, 0, &mut disk).unwrap().0;
        store.create_group(g, Bytes::from("conf"), Durability::Strict).unwrap();
        // One and a half segments in one entry, with an entry on each side of it.
        for (index, len) in [(1, 100), (2, big), (3, 100)] {
            store.append_raft(g, &[entry(index, len)], None, Durability::Strict).unwrap();
            let mut now = Nanos::ZERO;
            for _ in 0..1_000 {
                store.run_io(&mut disk, now);
                match store.next_deadline() {
                    Some(d) if d > now => now = d,
                    Some(_) => {}
                    None => break,
                }
            }
        }
        // It is on disk whole: a store that recovers has the three.
        let dyn_disk: &mut dyn Disk = &mut disk;
        let again = CoreStore::recover(&cfg, 0, dyn_disk).unwrap().0;
        let log = again.group(g).unwrap();
        assert_eq!(log.last_index(), 3);
        let kept = log.entries(1, 4, u64::MAX).unwrap();
        assert_eq!(kept.iter().map(|e| e.data.len()).collect::<Vec<_>>(), [100, big, 100]);
    }
}
