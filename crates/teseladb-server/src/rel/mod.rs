//! The relational layer on a node (036): its port, the threads of its messages, what its sessions ask of the cluster and
//! what the node keeps for all of them.
//!
//! What the sessions of the node leave for the others is behind one lock, which a shard takes for an instant and never
//! while it waits. Each shard has the services of its sessions ([`side::Side`]).

mod cluster;
mod config;
mod conn;
mod dial;
mod listener;
mod network;
mod outside;
mod peers;
mod ranges;
pub mod requests;
pub(crate) mod roles;
mod side;
mod site;

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use teseladb_io::engine::wait;
use teseladb_rel_core::{SqlError, states};
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::node::leases::TABLE;
use teseladb_rel_session::node::shared::Settings;
use teseladb_rel_session::node::{Ask, Reach, Sessions};
use teseladb_sqlwire::rel::hba::Rule;
use teseladb_types::NodeId;

pub use config::{Access, DEFAULT_PORT, RelPortConfig};
pub use listener::{PORT_NAME, RelPort};

use crate::backend::NodeHandle;
use crate::client_listener::NodeState;
use crate::logic::HttpForwards;
use crate::oidc_client::Oidc;
use crate::published::Published;
use crate::spill::TempStore;
use crate::tls_port::TlsPort;

/// 2000-01-01, which the times of the relational layer count from, in seconds since 1970.
const EPOCH: i64 = 946_684_800;

/// Microseconds since 2000-01-01.
fn now() -> i64 {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros());
    i64::try_from(unix).unwrap_or(i64::MAX) - EPOCH * 1_000_000
}

/// Random bytes good for keys. Nothing goes on without them.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    while teseladb_sys::fill_random(&mut bytes).is_err() {
        wait::sleep(Duration::from_millis(10));
    }
    bytes
}

/// What the sessions of the node do and did, as `/metrics` writes it; `None` on a node without the port of SQL.
pub(crate) fn metrics() -> Option<String> {
    side::here().map(|side| side.node.sessions().metrics())
}

/// How the node reaches a session of one of its shards.
#[derive(Clone, Copy, Debug)]
struct Handle {
    shard: u32,
    /// Its connection in the shard.
    conn: u64,
}

impl Handle {
    fn with(self, act: impl FnOnce(&conn::Conn) + Send + 'static) {
        let act = move || {
            if let Some(conn) = side::here().and_then(|side| side.conn(self.conn)) {
                act(&conn);
            }
        };
        wait::post(self.shard, Box::new(act));
    }

    /// Tells it that there are notifications for it.
    fn wake(&self) {
        self.with(conn::Conn::wake);
    }
}

impl Reach for Handle {
    fn stop(&self, why: Stop) {
        self.with(move |conn| conn.stop(why));
    }

    fn look_again(&self) {
        self.with(conn::Conn::look_again);
    }
}

/// What the shards of the node share.
pub struct RelNode {
    handle: NodeHandle,
    state: Arc<dyn NodeState>,
    tls: Option<TlsPort>,
    access: Access,
    oidc: Option<Arc<Oidc>>,
    /// The connections open in the port of the drivers and in this one, and how many the node takes.
    open: Arc<AtomicUsize>,
    max: usize,
    /// Makes up the salt of the roles that are not there.
    decoy_key: [u8; 32],
    /// Where the sessions leave what does not fit in their memory.
    temp: Option<Arc<TempStore>>,
    /// Where the keys that the nodes share begin.
    root: Vec<u8>,
    sessions: Mutex<Sessions<Handle>>,
    /// The settings of the cluster when the node started, and the last time they were read.
    started: OnceLock<Settings>,
    reloaded: Published<Settings>,
    /// The time zone the cluster was created with.
    zone: OnceLock<String>,
    rules: Published<Vec<Rule>>,
    /// Whether the cluster is made and the node takes connections.
    ready: AtomicBool,
    /// The cluster waits for a backup (039 FR-006).
    waits: AtomicBool,
    /// Whether the node has the locks that every node has, which it does only while it is there for the others.
    knows: AtomicBool,
    there_until: AtomicI64,
    /// How many of its shards wait for numbers for their transactions.
    reserving: AtomicUsize,
    stopping: AtomicBool,
    /// How many times a session that waited for others went on because the node heard that one of them ended.
    woken: AtomicU64,
    /// How many workers of subscriptions it started.
    workers: AtomicU64,
    /// When it started, and when its settings were read.
    started_at: i64,
    loaded_at: AtomicI64,
}

impl std::fmt::Debug for RelNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelNode").field("node", &self.handle.node).finish_non_exhaustive()
    }
}

/// What the node gives to its relational layer.
pub struct NodeParts {
    /// The cores of the node.
    pub handle: NodeHandle,
    /// The state of the node in the cluster.
    pub state: Arc<dyn NodeState>,
    /// The connections open in the port of the drivers.
    pub open: Arc<AtomicUsize>,
    /// The most connections of the node.
    pub max: usize,
    /// The issuers of tokens.
    pub oidc: Option<Arc<Oidc>>,
    /// Where the sessions leave what does not fit in their memory, if the node has a folder.
    pub temp: Option<Arc<TempStore>>,
}

impl RelNode {
    /// The layer of a node.
    ///
    /// # Errors
    ///
    /// Its rules of access cannot be read.
    pub fn new(
        parts: NodeParts,
        tls: Option<TlsPort>,
        mut access: Access,
    ) -> Result<RelNode, String> {
        access.read_password()?;
        let rules = access.rules()?;
        let NodeParts { handle, state, open, max, oidc, temp } = parts;
        // A number that grows from one start to the next.
        let first = crate::clock::wall_ms();
        Ok(RelNode {
            sessions: Mutex::new(Sessions::new(handle.node.0, first)),
            root: teseladb_keys::rel::TableSpace { database: 0, table: TABLE }.prefix(),
            handle,
            state,
            tls,
            access,
            oidc,
            open,
            max,
            decoy_key: random(),
            temp,
            started: OnceLock::new(),
            reloaded: Published::default(),
            zone: OnceLock::new(),
            rules: Published::new(rules),
            ready: AtomicBool::new(false),
            waits: AtomicBool::new(false),
            knows: AtomicBool::new(false),
            there_until: AtomicI64::new(i64::MIN),
            reserving: AtomicUsize::new(0),
            stopping: AtomicBool::new(false),
            woken: AtomicU64::new(0),
            workers: AtomicU64::new(0),
            started_at: now(),
            loaded_at: AtomicI64::new(now()),
        })
    }

    /// What the sessions of the node tell. Nobody waits for anything while it has them.
    fn sessions(&self) -> MutexGuard<'_, Sessions<Handle>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many times one of its sessions stopped waiting for others because it heard that one of them ended, and not because
    /// it looked.
    #[must_use]
    pub fn woken(&self) -> u64 {
        self.woken.load(Ordering::Relaxed)
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn knows_locks(&self) -> bool {
        self.knows.load(Ordering::Acquire) && now() < self.there_until.load(Ordering::Acquire)
    }

    /// Why the node takes no session now, if it does not.
    fn refusal(&self) -> Option<SqlError> {
        if self.is_stopping() || self.state.closed() {
            let message = "the database system is shutting down";
            return Some(listener::fatal(states::CANNOT_CONNECT_NOW, message));
        }
        if !self.ready.load(Ordering::Acquire) {
            let message = match self.waits.load(Ordering::Acquire) {
                true => "the database system is waiting for a backup to be restored",
                false => "the database system is starting up",
            };
            return Some(listener::fatal(states::CANNOT_CONNECT_NOW, message));
        }
        (self.open.load(Ordering::Acquire) > self.max).then(|| {
            listener::fatal(states::TOO_MANY_CONNECTIONS, "sorry, too many clients already")
        })
    }

    fn is_reserving(&self) -> bool {
        self.reserving.load(Ordering::Acquire) > 0
    }

    /// Answers what the other nodes ask, which core 0 leaves in `slot`.
    pub fn answer_others(slot: &HttpForwards) {
        let _ = slot.set(Box::new(move |from: NodeId, request: u64, body: Vec<u8>| {
            crate::engine_jobs::spawn_or_run(move || {
                let Some(side) = side::here() else { return };
                // One from a version that this node does not know has an answer that says nothing.
                let answer = Ask::decode(&body)
                    .map(|ask| peers::answer_here(&side, &ask).encode())
                    .unwrap_or_default();
                side.answer(from, request, answer);
            });
        }));
    }
}

/// Runs something on every shard of the node that has the layer.
fn on_every_shard(act: impl Fn(Rc<side::Side>) + Clone + Send + 'static) {
    for shard in 0..teseladb::engine::core::smp::Smp::count() {
        let act = act.clone();
        let run = move || {
            if let Some(side) = side::here() {
                act(side);
            }
        };
        wait::post(shard, Box::new(run));
    }
}
