//! The commands' [`Backend`] on a running node (006 FR-014, FR-027): the catalog through core 0's
//! copy of Group 0 and its leader, the data range through its core, which runs the request if it
//! leads the range and forwards it to the leader otherwise. A command waits for each answer
//! ([`teseladb_io::engine::answer`]): on a shard its engine thread parks and the shard serves its
//! other connections (023 FR-018); a request the range did not take (no leader yet, overloaded) is tried again until
//! [`REQUEST_DEADLINE`], and a write that may have been proposed only if it is retryable.

pub(crate) mod across;
pub mod archive;
mod barrier;
mod embed;
mod intent_wait;
mod leader_first;
mod linearizable;
mod lookups;
mod new_partitions;
mod out_of_range;
mod outside;
mod pace;
mod piece_queue;
mod pushed_scan;
mod released;
mod replica_at;
mod scatter;
mod span;
mod spans;
mod stats;
mod together;
mod txn_reaper;

pub(crate) use stats::{note_bounded_at_mark, note_counted_at_mark};
pub use stats::{pieces_bounded_at_mark, ranges_counted_at_mark};

pub use lookups::{
    lookup_batches_sent, lookup_keys_filtered, lookup_keys_here, lookup_keys_in_runs,
    lookup_keys_sent,
};
pub use new_partitions::{NEW_PARTITIONS_ENV, partitions_of_new};
pub use outside::{blocks_read_outside, declined_outside, served_outside, unchanged_outside};
pub use pushed_scan::{filtered_parts_sent, parts_taken_ahead};
pub(crate) use scatter::queue_piece;

/// Spans of collections whose documents and bytes the counts of their ranges gave
/// (`collStats`, 007 FR-039).
static TALLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Spans of collections whose documents and bytes the counts of their ranges gave since the
/// process started, instead of a read of their documents.
pub fn tallied_from_counts() -> u64 {
    TALLIED.load(std::sync::atomic::Ordering::Relaxed)
}
pub use scatter::{
    scattered_groups, scattered_parts_outside, scattered_parts_pool, scattered_parts_pool_declined,
    scattered_parts_sent_away,
};
pub use txn_reaper::Reapers;
pub(crate) use txn_reaper::SCAN_EVERY;

use crate::authz_lease::{AuthGate, DEADLINE_SKEW};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use teseladb_io::engine::answer::{self as mpsc, Receiver, RecvTimeoutError};
use teseladb_io::engine::wait;
use teseladb_keys::stored;
use teseladb_stages::Stage;

use teseladb_hlc::Hlc;
use teseladb_io::engine::{CoreInput, CoreSender, CoreSenders};
use teseladb_meta::bootstrap::{DATA_END, DATA_START};
use teseladb_meta::catalog::{Catalog, CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::command::Group0Command;
use teseladb_meta::group0::Group0Error;
use teseladb_meta::indexes::{IndexCommand, IndexEntry};
use teseladb_meta::request::RequestId;
use teseladb_meta::security::{Principal, SecurityError, SecurityOp};
use teseladb_multiraft::NodeClock;
use teseladb_range::command::DedupKey;
use teseladb_range::host::RangeError;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_router::read_pref::{Mode, ReadPreference, candidates};
use teseladb_router::table::RouteEntry;
use teseladb_types::NodeId;
use teseladb_wire::commands::session::KillScope;
use teseladb_wire::commands::{Backend, LdapLogin, Shared, WriteOp, lock, txn_stats};
use teseladb_wire::error::{
    CommandError, DATABASE_DIFFER_CASE, FAILED_TO_SATISFY_READ_PREFERENCE, INDEX_NOT_FOUND,
    INTERNAL_ERROR, INTERRUPTED_AT_SHUTDOWN, MAX_TIME_MS_EXPIRED, NAMESPACE_EXISTS,
    NAMESPACE_NOT_FOUND, NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT, NETWORK_TIMEOUT,
    NOT_WRITABLE_PRIMARY, RangeContext, from_range,
};

use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{Ahead, RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::routes::SharedRoutes;
use out_of_range::{OutOfRangeRun, log_out_of_range};

/// The reference server's identifier and message of a certificate rotation that finished (measured
/// on 9.0.4).
const ROTATION_LOG_ID: i32 = 4_988_500;
const ROTATION_DONE: &str = "Certificate rotation completed successfully";
/// Longest a command waits for the catalog or the range.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
/// How often who waits for another node's answer to a request looks whether its client left.
const FORWARD_LOOK: Duration = Duration::from_millis(200);
/// How long a read whose read preference no replica satisfies, without `maxTimeMS`, waits for one
/// before `FailedToSatisfyReadPreference`: a reference router 9.0.4's server selection limit
/// (measured, D-093).
pub const SELECTION_LIMIT: Duration = Duration::from_secs(15);
/// Pause before trying a request again.
const RETRY_PAUSE: Duration = Duration::from_millis(20);
/// The most times a request goes again to one range that refuses its key as outside it (`OutOfRange`) while the
/// routing table names that range at the same generation. A table behind a split or a move gets the new descriptors
/// from Group 0 within a few ticks; a range that still refuses the key with the table unchanged refuses what was
/// asked of it (a collection it holds no documents of), and waiting out the command's time would hide that.
pub const OUT_OF_RANGE_MOST: u32 = 100;
/// The longest a request waits for the table to change while one range at one generation refuses its key, when
/// Group 0 records no cut of that range in progress.
pub const OUT_OF_RANGE_WAIT: Duration = Duration::from_secs(2);
/// How often the wait for a core's compaction looks at the order's time limit (007 FR-018).
const COMPACTION_LOOK: Duration = Duration::from_millis(50);
/// Most documents a scan asks a core for at once.
pub(crate) const CORE_SCAN_PART: usize = 1024;

/// Sleeps until the wall clock reaches `until_ms`, or until `deadline` if that comes first: whether
/// the clock got there, for a commit that answers once the clock is at its mark (008 FR-008).
fn wait_clock(until_ms: u64, deadline: Instant) -> bool {
    let wall = crate::clock::wall_ms();
    if wall >= until_ms {
        return true;
    }
    let left = deadline.saturating_duration_since(Instant::now());
    wait::sleep(Duration::from_millis(until_ms - wall).min(left));
    crate::clock::wall_ms() >= until_ms
}

/// What a client worker needs to reach the node's cores.
#[derive(Clone, Debug)]
pub struct NodeHandle {
    /// This node.
    pub node: NodeId,
    /// What makes senders of the cores' mailboxes, in core order: each thread makes its own.
    pub senders: Vec<CoreSenders<NodeMsg>>,
    /// The node's clock.
    pub clock: NodeClock,
    /// The node's cursors and sessions, shared by its client workers and core 0.
    pub sessions: Arc<Shared>,
    /// The node's routing table (core 0 writes it).
    pub routes: SharedRoutes,
    /// The node's authorization lease, which core 0 renews (013 FR-012).
    pub auth: Arc<AuthGate>,
    /// Set by `shutdown` (007 FR-018): the node stops once its loop sees it.
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// Where each core, in core order, publishes the views of the ranges it leads: a read of one
    /// key is served from them on the worker's thread when it can (005 FR-028, H-013).
    pub views: Vec<teseladb_range::view::RangeViews>,
    /// Where the monotonic time of the node's cores starts, which the views' times count from.
    pub origin: Instant,
    /// The node's data directory, whose files a read outside the cores reads its blocks from;
    /// `None` for a node in memory, whose reads all go to the cores.
    pub data_dir: Option<std::path::PathBuf>,
    /// The node's fold threads (012 FR-037), where the ranges it leads are folded for the
    /// aggregations away from their cores; `None` for a node without them.
    pub folds: Option<Arc<crate::fold_pool::FoldPool>>,
    /// In how many pieces the ranges of an aggregation are folded as tasks of the node's
    /// reactors (012 FR-039); 0: each range on its core.
    pub fold_pieces: usize,
    /// Whether the spans of an index scan's documents fold on the reactors too, on a node that
    /// folds in pieces ([`crate::fold_pool::FOLD_SPANS_ENV`]).
    pub fold_spans: bool,
}

/// The [`Backend`] of one client worker.
#[derive(Debug)]
pub struct ServerBackend {
    h: NodeHandle,
    /// This backend's own senders to the cores (012 FR-005: one ring per thread and core).
    cores: Vec<CoreSender<NodeMsg>>,
    rng: u64,
    deadline: Duration,
    /// When the running command's `maxTimeMS` ends.
    max_until: Option<Instant>,
    /// What the diagnostic commands report; `None` for a backend without a client port.
    diag: Option<Arc<crate::diag::Diag>>,
    /// The identity providers of OIDC authentication of a backend without a client port (the HTTP
    /// port's); a backend with one reads them from [`Diag`](crate::diag::Diag).
    oidc: Option<Arc<crate::oidc_client::Oidc>>,
    /// The port its statements of the SQL come by, as `teseladb_sql_statements_total{port}` counts them (025
    /// FR-086): the drivers' port unless the port of the BI tools, REST, MCP or Flight SQL says otherwise.
    sql_port: crate::sql::metrics::Port,
    /// The pins of the running operation's reads of the indexes (009 FR-006).
    pins: Vec<u64>,
    /// When the running operation took its first pin and the collections it pinned, for the log
    /// of one that holds them too long.
    pinned_since: Option<(Instant, Vec<u32>)>,
    /// The latest wait end of a write of the running operation that got no answer: a leader may
    /// still evaluate it until its deadline, so the pins wait for it (009 FR-006).
    unsettled: Option<Instant>,
    /// The running command's read preference (007 FR-013); `None`: the leader.
    read_pref: Option<ReadPreference>,
    /// While a scan with a read preference runs without `maxTimeMS`: when it gives up finding a
    /// replica, and the preference as the error writes it (D-093).
    selection: Option<(Instant, String)>,
    /// The mark the running command's reads are served at (008 FR-012, FR-013).
    read_mark: Option<teseladb_txn::causal::ReadMark>,
    /// Whether a scan at `read_mark` without a window of uncertainty may be served by the views of
    /// its ranges ([`ServerBackend::set_view_reads_at_mark`]): only the fragments of SQL
    /// statements set it (025 FR-023).
    view_at_mark: bool,
    /// Whether the running command fixed `read_mark` itself, reading several ranges (005
    /// FR-044, [`ServerBackend::fix_command_mark`]): the next command's mark clears it.
    fixed_mark: bool,
    /// Whether `read_mark` is the running command's own, taken from the node's clock for all its ranges (005
    /// FR-044): no other command reads at it, so a view serves it above its closed mark once it holds every
    /// transactional entry at or below it ([`teseladb_range::view::At::command`]), and its aggregations fold
    /// where those of a command without a mark do. A mark its cursor kept for a `getMore` is not: the views
    /// serve it up to their closed marks, which have passed it by then.
    own_mark: bool,
    /// Whether the running command fixes one mark once it reads several ranges (005 FR-044): a
    /// read command outside a transaction without a mark of its own
    /// ([`teseladb_wire::commands::Backend::set_fixes_marks`]).
    fixes_marks: bool,
    /// Whether a scan at `read_mark` reads the replica of this node ([`ServerBackend::set_replica_reads_at_mark`]),
    /// and whether the leader may serve it when that replica cannot: only the fragments of a SQL statement with a read
    /// preference other than `primary` set it (025 T074b).
    replica_at_mark: Option<bool>,
    /// The command reads `linearizable` with a preference that picks a node per range (`secondaryPreferred`,
    /// `nearest`): each range is read on its leader when the preference picks it, and refused with
    /// `NotWritablePrimary` otherwise ([`ServerBackend::linearizable_leaders`]).
    linearizable_on_chosen: bool,
    /// The highest commit mark this backend's transactions got: the clock takes a received mark
    /// with its own node number, which in the same millisecond and sequence sorts below another
    /// node's, so the cluster time this backend reads at is never below it (017 SC-002).
    committed: Hlc,
    /// When set, what ends this backend's waits at once: a task of the clients' port that
    /// stops (023 FR-019).
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The marks the views of the ranges of the session's transactions have to reach before it
    /// reads them outside the cores (005 FR-028).
    pub(crate) across: outside::AcrossMarks,
    /// What its reads served without the cores keep (005 FR-028).
    outside: outside::Outside,
    /// The entries of the statements of the running command, which wait for one barrier
    /// (005 FR-036); `None` while no such command runs.
    statements: Option<barrier::Statements>,
    /// The parts of a filtered scan asked for ahead from the leaders of their ranges (010 FR-027).
    ahead: pushed_scan::ReadAhead,
    /// Whether it yields before each part of a scan ([`ServerBackend::yielding_reads`]).
    yield_reads: bool,
    /// Whether a read that meets an intent fails instead of pushing its transaction
    /// ([`ServerBackend::waiting_intents`]).
    wait_intents: bool,
    /// The audit events of the commands it runs outside a connection, kept for their caller
    /// ([`ServerBackend::capturing_audit`], 025 lane R47); `None`: dropped, as a connection's
    /// operation wrapper keeps them itself.
    audit_events: Option<teseladb_wire::commands::audit::Pending>,
}

impl ServerBackend {
    /// A backend over the same node, for work on another thread, with its own random numbers.
    #[must_use]
    pub fn fresh(&mut self) -> ServerBackend {
        let seed = teseladb_wire::commands::Backend::random(self);
        ServerBackend::new(self.h.clone(), seed)
    }

    /// The node's routing table and what it publishes for the workers.
    pub fn routes(&self) -> &SharedRoutes {
        &self.h.routes
    }

    /// The node this backend runs on.
    pub fn node_id(&self) -> NodeId {
        self.h.node
    }

    /// The node's handle: its sessions, with the segments of its search indexes, and its routes.
    pub(crate) fn handle(&self) -> &NodeHandle {
        &self.h
    }

    /// A backend over `h`, with `seed` for its random numbers.
    pub fn new(h: NodeHandle, seed: u64) -> ServerBackend {
        let cores = h.senders.iter().map(CoreSenders::sender).collect();
        ServerBackend {
            h,
            cores,
            rng: seed | 1,
            deadline: REQUEST_DEADLINE,
            max_until: None,
            diag: None,
            oidc: None,
            sql_port: crate::sql::metrics::Port::Wire,
            pins: Vec::new(),
            pinned_since: None,
            unsettled: None,
            read_pref: None,
            selection: None,
            read_mark: None,
            view_at_mark: false,
            fixed_mark: false,
            own_mark: false,
            fixes_marks: false,
            replica_at_mark: None,
            linearizable_on_chosen: false,
            committed: Hlc { physical: 0, logical: 0 },
            cancel: None,
            across: outside::AcrossMarks::default(),
            outside: outside::Outside::default(),
            statements: None,
            ahead: pushed_scan::ReadAhead::default(),
            yield_reads: false,
            wait_intents: false,
            audit_events: None,
        }
    }

    /// The backend that keeps the audit events of the commands it runs, for a caller without a
    /// connection (the administration port, 025 lane R47) to write them with its own client.
    #[must_use]
    pub fn capturing_audit(self) -> ServerBackend {
        let mut b = self;
        b.audit_events = Some(Vec::new());
        b
    }

    /// The audit events kept since it began capturing them, taken.
    pub fn take_audit(&mut self) -> teseladb_wire::commands::audit::Pending {
        self.audit_events.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The backend reporting the facts of `diag` to the diagnostic commands.
    pub fn with_diag(self, diag: Arc<crate::diag::Diag>) -> ServerBackend {
        let mut b = self;
        b.diag = Some(diag);
        b
    }

    /// The backend that gives its shard back, when the reactor asks for it, before each part of
    /// a scan (023 FR-012): a part read on this thread from the range's view waits for no core,
    /// so a long read of a background task (the statistics of a range, 010 FR-029) would hold
    /// the shard from one end to the other.
    pub fn yielding_reads(self) -> ServerBackend {
        let mut b = self;
        b.yield_reads = true;
        b
    }

    /// Sends the write `op` with its evaluation `prepared` to the core of its first key's range:
    /// its route and where its answer comes, or `None` when no range holds the key or the core
    /// is gone, and the write goes the usual way.
    fn send_write(
        &self,
        op: &WriteOp,
        prepared: Ahead,
        deadline: u64,
    ) -> Option<(RouteEntry, mpsc::Receiver<Result<DataReply, RangeError>>)> {
        let entry = self.h.routes.lookup(op.keys.first()?)?;
        let dedup = op.dedup.map(|k| DedupKey {
            lsid: k.lsid,
            txn_number: k.txn_number,
            stmt_id: k.stmt_id,
        });
        let req = RemoteReq::Write {
            keys: op.keys.clone(),
            mutation: op.mutation.clone(),
            dedup,
            wc: op.wc,
            deadline: Some(deadline),
            prepared,
        };
        let (tx, rx) = mpsc::channel();
        let msg = NodeMsg::Data(DataReq::Remote(entry.group, req), tx);
        let core = self.cores.get(usize::from(entry.core))?;
        core.send(CoreInput::App(msg)).ok()?;
        Some((entry, rx))
    }

    fn yield_between_reads(&self) {
        use teseladb::engine::core::thread::Thread;
        if self.yield_reads && Thread::running_in_thread() {
            Thread::maybe_yield();
        }
    }

    /// The backend with the identity providers `oidc` (the HTTP port's, 019 FR-015).
    #[must_use]
    pub fn with_oidc(self, oidc: Option<Arc<crate::oidc_client::Oidc>>) -> ServerBackend {
        let mut b = self;
        b.oidc = oidc;
        b
    }

    /// The backend whose statements of the SQL count under `port` (025 FR-086).
    #[must_use]
    pub fn with_sql_port(self, port: crate::sql::metrics::Port) -> ServerBackend {
        let mut b = self;
        b.sql_port = port;
        b
    }

    /// The node's identity providers: this backend's, or its client port's.
    fn oidc(&self) -> Option<&crate::oidc_client::Oidc> {
        self.oidc.as_deref().or_else(|| self.diag.as_ref().and_then(|d| d.oidc()))
    }

    /// The backend with another deadline for each request.
    pub fn with_deadline(self, deadline: Duration) -> ServerBackend {
        let mut b = self;
        b.deadline = deadline;
        b
    }

    /// The backend whose waits end once `flag` is set: each request that starts then has no
    /// time left, and gives up at its first look. A periodic task of the clients' port reads
    /// with one (023 FR-019): a pass that waited the whole request deadline for ranges without
    /// a leader, with the node stopping, kept the engine from ending, which waits for its
    /// background work.
    #[must_use]
    pub fn cancelled_by(self, flag: Arc<std::sync::atomic::AtomicBool>) -> ServerBackend {
        let mut b = self;
        b.cancel = Some(flag);
        b
    }

    /// The end of a wait that starts now: the request deadline, or the command's `maxTimeMS` if
    /// it ends first.
    /// Range by range in key order, until the limit or the end (007 FR-003).
    /// A scan at the command's mark (008 FR-012, FR-013): a version in the mark's uncertainty
    /// window makes the command read again above it (FR-008), transparently, and the reply gives
    /// the mark it read at.
    fn scan_at(
        &mut self,
        (start, end, limit): (&[u8], &[u8], usize),
        mut mark: teseladb_txn::causal::ReadMark,
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let view = TxnView::default();
        let mut restarts = 0;
        loop {
            let rows = match backward {
                true => self.txn_scan_back(start, end, limit, mark.at, &view, mark.uncertain_to),
                false => self.txn_scan(start, end, limit, mark.at, &view, mark.uncertain_to),
            };
            match rows {
                Err(mut e) => match e.take_uncertain() {
                    Some(ts) if restarts < teseladb_txn::uncertainty::MAX_RESTARTS => {
                        txn_stats::uncertainty_restart(&mut lock(&self.h.sessions));
                        restarts += 1;
                        mark.at = mark.at.max(ts);
                        self.read_mark = Some(mark);
                    }
                    Some(_) | None => return Err(e),
                },
                rows => return rows,
            }
        }
    }

    fn scan_ranges(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        // Range by range in key order, until the limit or the end (007 FR-003).
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let prefer = (self.read_pref.clone(), self.h.node, self.h.routes.tags());
        let mut from = start.to_vec();
        // Each range's part on this thread when its view serves it (005 FR-028), for a read at
        // the latest mark on the leaders.
        let outside = self.read_mark.is_none()
            && self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        while from.as_slice() < end && rows.len() < limit {
            self.yield_between_reads();
            let began = Instant::now();
            let want = limit - rows.len();
            if outside
                && let Some((boundary, more)) =
                    self.scan_outside((&from, end), (want, false), concern)
            {
                stage_since(Stage::ScanOutside, began);
                from = next_from(boundary, &more, want);
                rows.extend(more);
                continue;
            }
            let began = Instant::now();
            // The core reads a bounded part at a time: a scan of a whole collection there would
            // hold its writes behind it (H-051 of the native tests).
            let part = (limit - rows.len()).min(CORE_SCAN_PART);
            let left = u32::try_from(part).unwrap_or(u32::MAX);
            let stop = |e: &RouteEntry| match e.end.is_empty() || end <= e.end.as_slice() {
                true => end.to_vec(),
                false => e.end.clone(),
            };
            let build = |e: &RouteEntry, _| {
                scan_req(&prefer, e, (from.clone(), stop(e), left), (concern, false))
            };
            match self.data(&from, true, build)? {
                (e, RemoteReply::Rows(more)) => {
                    stage_since(Stage::ScanCore, began);
                    crate::slow_scans::note(began, (&from, end), more.len(), outside);
                    // A full part may stop before the range's end: the next one starts after it.
                    from = next_from(stop(&e), &more, part);
                    rows.extend(more);
                }
                (
                    _,
                    RemoteReply::Written { .. }
                    | RemoteReply::Value { .. }
                    | RemoteReply::Intents { .. }
                    | RemoteReply::IntentsApplied { .. }
                    | RemoteReply::Record(_)
                    | RemoteReply::SqlRows(_)
                    | RemoteReply::Piece { .. }
                    | RemoteReply::Restored { .. }
                    | RemoteReply::Changes { .. }
                    | RemoteReply::Fenced { .. }
                    | RemoteReply::Live { .. }
                    | RemoteReply::ArchiveState { .. }
                    | RemoteReply::DocCount { .. }
                    | RemoteReply::DocTally { .. }
                    | RemoteReply::Pushed(_)
                    | RemoteReply::Pieces(_)
                    | RemoteReply::RowsWorked(_)
                    | RemoteReply::RowsChanged(_)
                    | RemoteReply::Settled
                    | RemoteReply::Looked(_),
                ) => {
                    return Err(CommandError::new(INTERNAL_ERROR, "a scan answered with no rows"));
                }
            }
        }
        Ok(rows)
    }

    /// Range by range from the last one down, until the limit or the start (H-003): each range
    /// is asked for its part of `[start, to)` from its last key down, and `to` moves to where
    /// that part begins. `make` builds the request of a range for its part and the documents
    /// still missing. A range that ends below `to` (it split since the table was read) is routed
    /// again, without taking its rows.
    fn scan_ranges_back(
        &mut self,
        (start, end, limit): (&[u8], &[u8], usize),
        make: &PartRequest<'_>,
        outside: Option<ReadConcern>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut to = end.to_vec();
        let until = self.until();
        // Each range's part on this thread when its view serves it (005 FR-028), for a read at
        // the latest mark on the leaders (`outside`: its concern).
        let outside = outside.filter(|_| {
            self.read_mark.is_none()
                && self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary)
        });
        while start < to.as_slice() && rows.len() < limit {
            if let Some(concern) = outside
                && let Some((lo, more)) =
                    self.scan_outside((start, &to), (limit - rows.len(), true), concern)
            {
                rows.extend(more);
                to = lo;
                continue;
            }
            let left = u32::try_from(limit - rows.len()).unwrap_or(u32::MAX);
            let part = |e: &RouteEntry| {
                let lo = e.start.as_slice().max(start).to_vec();
                let hi = match e.end.is_empty() || to.as_slice() <= e.end.as_slice() {
                    true => to.clone(),
                    false => e.end.clone(),
                };
                (lo, hi)
            };
            let key =
                self.h.routes.lookup_below(&to).map_or_else(|| start.to_vec(), |e| part(&e).0);
            let build = |e: &RouteEntry, _| {
                let (lo, hi) = part(e);
                make(e, (lo, hi, left))
            };
            match self.data(&key, true, build)? {
                (e, RemoteReply::Rows(more)) => {
                    let (lo, hi) = part(&e);
                    if hi != to {
                        if Instant::now() >= until {
                            return Err(self.range_timeout());
                        }
                        wait::sleep(RETRY_PAUSE);
                        continue;
                    }
                    rows.extend(more);
                    to = lo;
                }
                _ => return Err(CommandError::new(INTERNAL_ERROR, "a scan answered with no rows")),
            }
        }
        Ok(rows)
    }

    /// The answer of node `node` to an HTTP request forwarded to it (019 FR-008), or `None`
    /// when it cannot be reached or has no HTTP port.
    pub fn forward_http(
        &self,
        node: u64,
        body: Vec<u8>,
        given_up: &std::sync::atomic::AtomicBool,
    ) -> Option<Vec<u8>> {
        let until = self.until();
        let (tx, rx) = mpsc::channel();
        let ask = self.to_core(NodeMsg::ForwardHttp(NodeId(node), body, tx));
        self.cores.first()?.send(CoreInput::App(ask)).ok()?;
        loop {
            let now = Instant::now();
            match rx.recv_deadline(until.min(now + FORWARD_LOOK)) {
                Ok(answers) => return answers?.into_iter().next().filter(|a| !a.is_empty()),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    let left = given_up.load(std::sync::atomic::Ordering::Relaxed);
                    if left || Instant::now() >= until {
                        return None;
                    }
                }
            }
        }
    }

    /// Sends node `to` the answer to the HTTP request it forwarded as its request `req`.
    pub fn answer_http(&self, to: NodeId, req: u64, body: Vec<u8>) {
        if let Some(core) = self.cores.first() {
            let _ = core.send(CoreInput::App(NodeMsg::HttpAnswer(to, req, body)));
        }
    }

    /// The ranges' time-out once the operation's deadline passed waiting for the routing table.
    fn range_timeout(&self) -> CommandError {
        let max_time_expired = self.max_until.is_some_and(|m| Instant::now() >= m);
        let ctx = RangeContext { retryable_write: false, max_time_expired };
        from_range(&RangeError::Timeout, ctx)
    }

    fn until(&self) -> Instant {
        let cancelled =
            self.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire));
        if cancelled {
            return Instant::now();
        }
        let own = Instant::now() + self.deadline;
        self.max_until.map_or(own, |m| m.min(own))
    }

    /// The bytes a core freed with the compaction `compact` asked it for, once it ends: the
    /// wait looks every [`COMPACTION_LOOK`] at the order's `maxTimeMS` and at the node stopping.
    fn compacted(&self, rx: &Receiver<u64>) -> Result<u64, CommandError> {
        loop {
            match rx.recv_timeout(COMPACTION_LOOK) {
                Ok(bytes) => return Ok(bytes),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let msg = "a core of the node stopped before it ended its compaction";
                    return Err(CommandError::new(INTERRUPTED_AT_SHUTDOWN, msg));
                }
            }
            if self.max_until.is_some_and(|m| Instant::now() >= m) {
                return Err(CommandError::new(
                    MAX_TIME_MS_EXPIRED,
                    "operation exceeded time limit",
                ));
            }
            if self.h.shutdown.load(std::sync::atomic::Ordering::Acquire) {
                let msg = "the node is stopping";
                return Err(CommandError::new(INTERRUPTED_AT_SHUTDOWN, msg));
            }
        }
    }

    /// `msg` as this backend sends it to a core: a request for a range of a fragment of a SQL statement (a backend
    /// that reads at its statement's mark through the views, [`ServerBackend::set_view_reads_at_mark`]) goes as
    /// [`NodeMsg::AdmittedData`], which the core never refuses for its queue wait (012 FR-029).
    fn to_core(&self, msg: NodeMsg) -> NodeMsg {
        match msg {
            NodeMsg::Data(req, reply) if self.view_at_mark => NodeMsg::AdmittedData(req, reply),
            other => other,
        }
    }

    /// The scan `scan` of range `e` on the followers the command's read preference picks, once a `primaryPreferred`
    /// read finds no leader (007 FR-013); any other request as it is.
    fn on_followers(&self, e: &RouteEntry, scan: RemoteReq) -> RemoteReq {
        match (scan, self.read_pref.as_ref()) {
            (RemoteReq::Scan { start, end, limit, backward, .. }, Some(pref)) => {
                let tags = self.h.routes.tags();
                follower_scan_req((pref, self.h.node, &tags), e, (start, end, limit), backward)
            }
            (other, _) => other,
        }
    }

    fn ask<T: Send + 'static>(
        &self,
        core: usize,
        msg: impl FnOnce(mpsc::Sender<T>) -> NodeMsg,
        until: Instant,
    ) -> Option<T> {
        let (tx, rx): (mpsc::Sender<T>, Receiver<T>) = mpsc::channel();
        self.cores.get(core)?.send(CoreInput::App(self.to_core(msg(tx)))).ok()?;
        // On a shard the command's engine thread parks until the answer comes back as one
        // message (023 FR-018); the shard runs its other connections meanwhile.
        rx.recv_deadline(until).ok()
    }

    fn catalog(&mut self) -> Result<Arc<Catalog>, CommandError> {
        // Core 0 publishes its copy before it answers any change of it (H-017); before the
        // cluster exists there is none and core 0 answers that.
        if let Some(c) = self.h.routes.catalog() {
            return Ok(c);
        }
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Catalog(c)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Read, tx), until)
            {
                return Ok(c);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// The catalog changes of this node's copy above `from` (014 FR-014).
    fn read_ddl(&mut self, from: Hlc) -> Result<teseladb_wire::commands::DdlBatch, CommandError> {
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Ddl(records, floor, resolved)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Ddl(from), tx), until)
            {
                return Ok(teseladb_wire::commands::DdlBatch { records, floor, resolved });
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// Runs a change of Group 0 (the catalog, a setting, the users and roles) and waits until
    /// this node's copy applied it; what Group 0 refused, if it refused it.
    fn group0_change(
        &mut self,
        req: CatalogReq,
    ) -> Result<Result<Option<CollectionEntry>, Group0Error>, CommandError> {
        let until = self.until();
        // Whether the last answer of core 0 was that Group 0 has no leader.
        let mut no_leader = false;
        loop {
            match self.ask(0, |tx| NodeMsg::Catalog(req.clone(), tx), until) {
                Some(CatalogAnswer::Done(e)) => return Ok(Ok(e)),
                Some(CatalogAnswer::Refused(e)) => return Ok(Err(e)),
                Some(CatalogAnswer::Unavailable) => no_leader = true,
                Some(
                    CatalogAnswer::Catalog(_)
                    | CatalogAnswer::Settings(_)
                    | CatalogAnswer::Indexes(..)
                    | CatalogAnswer::SearchIndexes(_)
                    | CatalogAnswer::EmbedCatalog(_)
                    | CatalogAnswer::EmbedModels(_)
                    | CatalogAnswer::Principals(_)
                    | CatalogAnswer::Documents(_)
                    | CatalogAnswer::Dump(_)
                    | CatalogAnswer::Backup(_)
                    | CatalogAnswer::Tenants(..)
                    | CatalogAnswer::Ddl(..),
                ) => no_leader = false,
                None => {}
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, no_leader));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// Releases the pins of the running operation's reads of the indexes: at once, or once the
    /// deadline of a write that got no answer has passed (009 FR-006).
    fn release_pins(&mut self) {
        let late = self.unsettled.take();
        if let Some((since, collections)) = self.pinned_since.take() {
            log_long_pin(since.elapsed(), &collections, late.is_some());
        }
        for pin in self.pins.drain(..) {
            match late {
                Some(until) => self.h.auth.release_pin_after(pin, until),
                None => self.h.auth.pins.release(pin),
            }
        }
    }

    /// The deadline a write whose wait ends at `until` carries (009 FR-006): the node's clock
    /// then, in the milliseconds of its marks, plus [`DEADLINE_SKEW`].
    /// The document under `key` read by its leader's core as a point read, which skips the files
    /// whose filters rule the key out (H-013); none for a key without one.
    fn point_on_leader(
        &mut self,
        key: &[u8],
        concern: ReadConcern,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        let build = |_: &RouteEntry, _| RemoteReq::ReadWith {
            key: key.to_vec(),
            scan: None,
            backward: false,
            at: None,
            concern,
            view: TxnView::default(),
            uncertain_to: None,
        };
        match self.data(key, true, build)? {
            // A version that only serves the history is no document, as in a scan.
            (_, RemoteReply::Value { value, .. }) => {
                Ok(value.filter(|(t, _)| *t != teseladb_range::HISTORY_VALUE).map(|(_, v)| v))
            }
            _ => Err(CommandError::new(INTERNAL_ERROR, "a read answered with no value")),
        }
    }

    fn deadline_of(&self, until: Instant) -> u64 {
        let left = (until.saturating_duration_since(Instant::now()) + DEADLINE_SKEW).as_millis();
        let now = self.h.clock.0.peek().physical.max(crate::clock::wall_ms());
        now.saturating_add(u64::try_from(left).unwrap_or(u64::MAX))
    }

    /// A write sent with wait end `until` got no answer it can trust: the range may still
    /// evaluate it.
    fn note_unsettled(&mut self, until: Instant) {
        self.unsettled = Some(self.unsettled.map_or(until, |u| u.max(until)));
    }

    /// Runs a change of the catalog or of a setting with [`ServerBackend::group0_change`].
    fn catalog_change(&mut self, req: CatalogReq) -> Result<Option<CollectionEntry>, CommandError> {
        match self.group0_change(req)? {
            Ok(e) => Ok(e),
            Err(Group0Error::NamespaceExists) => {
                Err(CommandError::new(NAMESPACE_EXISTS, "the collection already exists"))
            }
            Err(Group0Error::NamespaceNotFound) => {
                Err(CommandError::new(NAMESPACE_NOT_FOUND, "ns does not exist"))
            }
            // The command names both databases (`commands::catalog::catalog_write`).
            Err(Group0Error::DatabaseDifferCase) => Err(CommandError::new(
                DATABASE_DIFFER_CASE,
                "can't have 2 databases that just differ on case",
            )),
            // The archive's records (025 FR-061): another field while the manifest has entries.
            Err(Group0Error::InvalidOptions) => Err(CommandError::new(
                teseladb_wire::error::INVALID_OPTIONS,
                "the archive rule cannot take another field while its manifest has entries",
            )),
            Err(e) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the change: {e:?}")))
            }
        }
    }

    /// Reads documents of users or roles from this node's copy of Group 0.
    fn principal_read(&mut self, req: CatalogReq) -> Result<Vec<Vec<u8>>, CommandError> {
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Principals(docs)) =
                self.ask(0, |tx| NodeMsg::Catalog(req.clone(), tx), until)
            {
                return Ok(docs);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    /// Runs on the range that holds `key` the request `build` makes for it: the range's entry
    /// and its answer, or the range's error. A range that refused the key (the routing table is
    /// behind a split) is looked up again.
    fn data(
        &mut self,
        key: &[u8],
        retryable: bool,
        build: impl Fn(&RouteEntry, u64) -> RemoteReq,
    ) -> Result<(RouteEntry, RemoteReply), CommandError> {
        self.data_again_if(key, (retryable, &|| retryable), build)
    }

    /// [`ServerBackend::data`] for a request that goes again after an unknown outcome when
    /// `resend` says so, asked only then: whether a write may go again costs the decoding of its
    /// mutation, which no write that is answered pays. `retryable_write`: the request is a
    /// retryable write, as its error says.
    fn data_again_if(
        &mut self,
        key: &[u8],
        (retryable_write, resend): (bool, &dyn Fn() -> bool),
        build: impl Fn(&RouteEntry, u64) -> RemoteReq,
    ) -> Result<(RouteEntry, RemoteReply), CommandError> {
        let until = self.until();
        let until = self.selection.as_ref().map_or(until, |(at, _)| until.min(*at));
        let deadline = self.deadline_of(until);
        let mut group = None;
        // A read that met intents goes again at the mark it had, knowing their transactions.
        let mut pinned: Option<(Hlc, TxnView)> = None;
        // The range and generation that refused the key as outside it, how often in a row, and since when.
        let mut refused: Option<OutOfRangeRun> = None;
        // The range and generation found ahead of the table, once a run of refusals reached its bound.
        let mut ahead: Option<(teseladb_types::GroupId, u64)> = None;
        // A `primaryPreferred` read tries the range's leader first (007 FR-013).
        let mut leader_first = leader_first::LeaderFirst::new(self.read_pref.as_ref());
        loop {
            let mut sent = true;
            let mut answered = true;
            let mut plain_write = false;
            let mut asked_of = None;
            let mut on_leader = None;
            let e = match self.h.routes.lookup(key) {
                Some(entry) => {
                    let (g, core) = (entry.group, usize::from(entry.core));
                    group = Some(g);
                    asked_of = Some((g, entry.generation));
                    let req = intent_wait::pin(build(&entry, deadline), pinned.as_ref());
                    let writes = matches!(
                        req,
                        RemoteReq::Write { .. } | RemoteReq::Txn { .. } | RemoteReq::TxnSoon { .. }
                    );
                    plain_write = matches!(req, RemoteReq::Write { .. });
                    let (request, leader) =
                        leader_first.route(&entry, req, |scan| self.on_followers(&entry, scan));
                    on_leader = leader.then_some(matches!(request, DataReq::At(..)));
                    let asked = Instant::now();
                    let answer = self.ask(core, |tx| NodeMsg::Data(request, tx), until);
                    if plain_write {
                        let took = u64::try_from(asked.elapsed().as_nanos()).unwrap_or(u64::MAX);
                        teseladb_stages::record(teseladb_stages::Stage::WriteAsk, took);
                    }
                    match answer {
                        Some(Ok(DataReply::Remote(r))) => return Ok((entry, r)),
                        Some(Ok(other)) => {
                            return Err(CommandError::new(
                                INTERNAL_ERROR,
                                format!("unexpected answer {other:?}"),
                            ));
                        }
                        Some(Err(e)) => {
                            if writes && unsettled(&e) {
                                self.note_unsettled(until);
                            }
                            e
                        }
                        None => {
                            if writes {
                                self.note_unsettled(until);
                            }
                            answered = false;
                            RangeError::Timeout
                        }
                    }
                }
                // The table does not have the key's range yet (the node is starting): nothing
                // was sent, and at the deadline nothing answered.
                None => {
                    sent = false;
                    RangeError::Timeout
                }
            };
            // A refusal before the proposal can always be tried again; after it, only a
            // retryable write or a read. An intent's round waits by itself only when its owner
            // is not known yet: once the intent is resolved, or the read knows its owner, it goes
            // again at once.
            let mut paused = false;
            let again = match &e {
                RangeError::NotLeader { .. } | RangeError::Overloaded | RangeError::OutOfRange => {
                    true
                }
                // In doubt after a change of leader (F025): the same as an unknown outcome.
                RangeError::Timeout | RangeError::Unavailable | RangeError::EntryLost => {
                    !sent || resend()
                }
                // A write outside a transaction waits for the intent's owner (008 FR-002).
                RangeError::IntentConflict(owner) if plain_write => {
                    let owner = owner.clone();
                    self.wait_for_intent(&owner);
                    paused = true;
                    true
                }
                // A write outside a transaction waits for the lock of a transaction that holds
                // its writes until its commit (008 FR-022); the lock goes with its commit or
                // abort, or when it stays idle.
                RangeError::KeyLocked if plain_write => {
                    wait::sleep(RETRY_PAUSE);
                    paused = true;
                    true
                }
                // The archive job's read of a window never pushes an intent (025 FR-065): it
                // stops, waits for the transaction and reads again at a later mark.
                RangeError::ReadIntent { .. } if self.wait_intents => {
                    return Err(archive::intent_pending());
                }
                // A read pushes the owner above its mark and reads again knowing it (008 FR-003).
                RangeError::ReadIntent { owner, at } => {
                    let (owner, at) = (owner.clone(), *at);
                    let known = self.push_for_read(&owner, at, until);
                    let (mark, view) = pinned.get_or_insert_with(|| (at, TxnView::default()));
                    *mark = at;
                    match known {
                        Some(k) => {
                            view.known.insert(owner.txn, k);
                        }
                        None => wait::sleep(RETRY_PAUSE),
                    }
                    paused = true;
                    true
                }
                _ => false,
            };
            if let (RangeError::OutOfRange, Some(at)) = (&e, asked_of) {
                let run = OutOfRangeRun::after(refused, at, Instant::now());
                log_out_of_range(&run, key);
                // A range with a cut Group 0 has not completed refuses the keys past it until this node's copy
                // completes the cut: the table is behind, so the request waits for it up to its deadline (007 FR-007).
                // A range that applied a cut this node's table does not have yet refuses the key the table still
                // gives it: the table is behind, and the request waits for it up to its deadline too. Asked once per
                // run, only when the bound is reached.
                if run.exhausted(Instant::now()) && !self.h.routes.cut_pending(at.0) {
                    if ahead != Some(at) && !self.range_ahead_of_table(at, key) {
                        return Err(run.error(key));
                    }
                    ahead = Some(at);
                }
                refused = Some(run);
            }
            if again {
                count_retry(&e, paused, answered);
            }
            // The leader's attempt refused: a leader it named, or the followers once none is reachable, go at once.
            let at_once = on_leader.is_some_and(|at| leader_first.after(&e, at, Instant::now()));
            // Past the deadline while it waited for an intent's owner, it timed out.
            let e = match e {
                RangeError::IntentConflict(_) | RangeError::KeyLocked if plain_write => {
                    RangeError::Timeout
                }
                e => e,
            };
            // Past the selection limit no candidate served it: refused, or no answer in time.
            if let (RangeError::NotLeader { .. } | RangeError::Timeout, Some((at, pref)), Some(g)) =
                (&e, &self.selection, group)
                && Instant::now() >= *at
            {
                let msg = format!(
                    "Could not find host matching read preference {pref} for set range-{}",
                    g.0
                );
                return Err(CommandError::new(FAILED_TO_SATISFY_READ_PREFERENCE, msg));
            }
            if !again || Instant::now() >= until {
                let max_time_expired = self.max_until.is_some_and(|m| Instant::now() >= m);
                if again && !max_time_expired {
                    log_gave_up(group, &e, key);
                }
                let ctx = RangeContext { retryable_write, max_time_expired };
                return Err(from_range(&e, ctx));
            }
            if !paused && !at_once {
                wait::sleep(RETRY_PAUSE);
            }
        }
    }
}

/// Where a scan goes on after a part that gave `rows`, with at most `want` asked for, of a range
/// that ends at `boundary`: past its last key when the part is full (the range may hold more), at
/// the range's end otherwise.
fn next_from(boundary: Vec<u8>, rows: &[(Vec<u8>, Vec<u8>)], want: usize) -> Vec<u8> {
    match (rows.len() >= want, rows.last()) {
        (true, Some((k, _))) => [k.as_slice(), &[0]].concat(),
        _ => boundary,
    }
}

/// Why requests to a range went again, by [`RETRY_REASONS`], since the process started.
static RETRIES: [std::sync::atomic::AtomicU64; RETRY_REASONS.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; RETRY_REASONS.len()];

/// The labels of [`retry_counts`].
pub const RETRY_REASONS: [&str; 9] = [
    "not_leader",
    "overloaded",
    "out_of_range",
    "timeout",
    "intent_wait",
    "read_intent",
    "other",
    "unavailable",
    "no_answer",
];

/// Counts a request that goes to its range again after `e` (`paused`: it already waited for an
/// intent's owner; `answered`: its range answered `e`, which is otherwise a request that got no
/// answer before its wait ended).
fn count_retry(e: &RangeError, paused: bool, answered: bool) {
    let i = match e {
        _ if !answered => 8,
        RangeError::NotLeader { .. } => 0,
        RangeError::Overloaded => 1,
        RangeError::OutOfRange => 2,
        RangeError::Timeout => 3,
        RangeError::Unavailable => 7,
        RangeError::IntentConflict(_) | RangeError::KeyLocked if paused => 4,
        RangeError::ReadIntent { .. } => 5,
        _ => 6,
    };
    RETRIES[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// How many requests went to their range again for each reason of [`RETRY_REASONS`].
pub fn retry_counts() -> [u64; RETRY_REASONS.len()] {
    std::array::from_fn(|i| RETRIES[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// Logs a request that tried range `group` again until its deadline: the range and the last
/// refusal tell an operator which range stopped answering and why.
fn log_gave_up(group: Option<teseladb_types::GroupId>, e: &RangeError, key: &[u8]) {
    crate::log::defer(crate::log::Pending {
        id: 0,
        msg: "a request gave up on its range at the deadline".to_owned(),
        attr: format!(
            "{{\"range\":{},\"lastError\":{:?},\"key\":{:?}}}",
            group.map_or(0, |g| g.0),
            format!("{e:?}"),
            hex(key)
        ),
    });
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The mark of a commit a transaction's request answered: a committed record's, or a one-phase
/// commit's.
fn committed_mark(reply: &teseladb_range::host::Reply) -> Option<Hlc> {
    use teseladb_range::host::Reply;
    use teseladb_range::intents::TxnStatus;
    match reply {
        Reply::Record(rec) if rec.status == TxnStatus::Committed => Some(rec.commit_ts),
        Reply::Intents { ts } | Reply::IntentsApplied { ts } => Some(*ts),
        _ => None,
    }
}

/// Prefix of the Group 0 settings that hold the cluster parameters (`setClusterParameter`).
pub const PARAMETER_PREFIX: &[u8] = teseladb_meta::command::CLUSTER_PARAMETER_PREFIX;

/// The cluster parameters among Group 0's settings, by name: the settings under
/// [`PARAMETER_PREFIX`], which the ordered map keeps together.
pub fn parameters_of(settings: &BTreeMap<Vec<u8>, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    settings
        .range(PARAMETER_PREFIX.to_vec()..)
        .take_while(|(k, _)| k.starts_with(PARAMETER_PREFIX))
        .filter_map(|(k, v)| {
            let name = k.strip_prefix(PARAMETER_PREFIX)?;
            Some((String::from_utf8(name.to_vec()).ok()?, v.clone()))
        })
        .collect()
}

/// The instant the process first read the monotonic clock, the origin of
/// [`Backend::now_micros`].
pub(crate) fn process_start() -> Instant {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Whether write `op` may go again after an unknown outcome. A retryable write goes again with
/// its statement's number, which the range answers once; an index build's backfill goes again
/// as it is, since it writes the same entries (026 T192: a unique `createIndexes` failed on a
/// forward that did not answer in 5 s while its range moved between cores).
fn sends_again(op: &WriteOp) -> bool {
    op.dedup.is_some() || sends_again_alike(&op.mutation)
}

/// Whether encoded mutation `mutation` writes the same when it goes again.
fn sends_again_alike(mutation: &[u8]) -> bool {
    teseladb_wire::commands::mutation::Bound::encoded_sends_again_alike(mutation)
}

/// Whether a write that ended with `e` may still be evaluated by a leader: it timed out, or its
/// forwarded request lost its answer.
fn unsettled(e: &RangeError) -> bool {
    matches!(e, RangeError::Timeout | RangeError::Unavailable | RangeError::EntryLost)
}

/// Makes the search functions of `job` read at `mark`, the statement's, as its ranges do: their rows are those of the
/// equivalent stages at the same mark (026 FR-054).
fn searches_at(job: &mut teseladb_wire::commands::sql::SqlJob, mark: Hlc) {
    if let Some(searcher) = job.searcher.as_mut() {
        searcher.read_at((mark.physical, mark.logical));
    }
}

/// What a read or a change of the catalog answers once its wait for core 0 ends without an
/// answer it can use (009 FR-006): `MaxTimeMSExpired` past the command's `maxTimeMS`,
/// `NotWritablePrimary` when Group 0 said it has no leader, and otherwise a time limit of the
/// node, `NetworkInterfaceExceededTimeLimit`. A `NotWritablePrimary` makes the driver drop the
/// server for its next 30 s of server selection, which a change held back by the fence of the
/// indexes does not deserve.
fn catalog_gave_up(max_until: Option<Instant>, no_leader: bool) -> CommandError {
    if max_until.is_some_and(|m| Instant::now() >= m) {
        return CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit");
    }
    if no_leader {
        return CommandError::new(
            NOT_WRITABLE_PRIMARY,
            "Group 0 has no leader to take the catalog change",
        );
    }
    CommandError::new(
        NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT,
        "the catalog did not answer within the time limit",
    )
}

/// How far behind the node's clock Group 0's last mark may be before a change stream's read
/// asks for an empty entry (014 FR-014): well inside the 500 ms of SC-002.
const DDL_TICK_AFTER_MS: u64 = 100;
/// The wall clock of the last empty entry this node asked for, in milliseconds.
static LAST_DDL_TICK_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// By range, how far behind the wall clock its resolved mark was at the last change stream read
/// of it, in milliseconds, and when that read was (014 FR-018).
static RANGE_LAG: std::sync::Mutex<BTreeMap<u64, (u64, u64)>> =
    std::sync::Mutex::new(BTreeMap::new());
/// A range whose streams stopped reading it this long ago leaves the metrics.
const RANGE_LAG_HOLD_MS: u64 = 10_000;

/// Notes the lag of range `g`'s resolved mark `mark` at wall clock `now_ms`.
fn note_range_lag(g: u64, mark: Hlc, now_ms: u64) {
    let mut lags = RANGE_LAG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    lags.retain(|_, (_, at)| now_ms.saturating_sub(*at) < RANGE_LAG_HOLD_MS);
    lags.insert(g, (now_ms.saturating_sub(mark.physical), now_ms));
}

/// The lag of each range change streams read in the last [`RANGE_LAG_HOLD_MS`], in
/// milliseconds, by range (014 FR-018).
pub fn range_lags(now_ms: u64) -> Vec<(u64, u64)> {
    let lags = RANGE_LAG.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    lags.iter()
        .filter(|(_, (_, at))| now_ms.saturating_sub(*at) < RANGE_LAG_HOLD_MS)
        .map(|(g, (lag, _))| (*g, *lag))
        .collect()
}

/// Whether this read may ask for an empty entry now: none was asked for in the last
/// [`DDL_TICK_AFTER_MS`] / 2.
fn take_ddl_tick(now_ms: u64) -> bool {
    use std::sync::atomic::Ordering;
    let last = LAST_DDL_TICK_MS.load(Ordering::Relaxed);
    now_ms.saturating_sub(last) >= DDL_TICK_AFTER_MS / 2
        && LAST_DDL_TICK_MS
            .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// Logs an operation that held its reads of the indexes longer than
/// [`PIN_STALL`](crate::authz_lease::PIN_STALL), with its thread: while it ran, no change of the
/// indexes could pass the fence (009 FR-006).
fn log_long_pin(held: Duration, collections: &[u32], late: bool) {
    if held < crate::authz_lease::PIN_STALL {
        return;
    }
    let thread = thread::current().name().unwrap_or("unnamed").to_owned();
    // TeselaDB's own line: it has no identifier of the reference server.
    crate::log::defer(crate::log::Pending {
        id: 0,
        msg: "an operation held the catalog changes of the indexes".to_owned(),
        attr: format!(
            "{{\"thread\":{thread:?},\"heldMillis\":{},\"collections\":{collections:?},\"late\":{late}}}",
            held.as_millis()
        ),
    });
}

impl Drop for ServerBackend {
    fn drop(&mut self) {
        self.release_pins();
        self.report_outside();
    }
}

/// The commands over several ranges every one of whose views served their mark when they took
/// it (005 FR-044).
static MARKS_ON_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The commands over several ranges, outside a transaction, whose one mark the views of all their
/// ranges served when they took it, since the node started.
pub fn commands_marked_on_views() -> u64 {
    MARKS_ON_VIEWS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The commands over several ranges with a range whose view did not serve their mark when they
/// took it (005 FR-044): the reads of that range go to its core, at the mark.
static MARKS_ON_CORES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The commands over several ranges, outside a transaction, with a range whose view did not serve
/// their mark when they took it, since the node started: it lacked a transactional entry at or
/// below the mark or a write answered before, or the range had no view on this node.
pub fn commands_marked_on_cores() -> u64 {
    MARKS_ON_CORES.load(std::sync::atomic::Ordering::Relaxed)
}

/// The parts of scans at a fixed mark the views of their ranges served (025 FR-023).
static VIEW_READS_AT_MARK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The parts of scans at a SQL statement's mark the views of their ranges served on the
/// reading thread since the node started, instead of the ranges' cores.
pub fn view_reads_at_mark() -> u64 {
    VIEW_READS_AT_MARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// The filtered parts of scans at a fixed mark the views declined and the ranges' leaders read
/// on their cores with the filter and its zone maps (025 FR-052).
static CORE_READS_AT_MARK_PRUNED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The filtered parts of scans at a SQL statement's mark that the views of their ranges did not
/// serve and their leaders read on their cores, passing over the blocks the filter's zone maps
/// rule out, since the node started.
pub fn core_reads_at_mark_pruned() -> u64 {
    CORE_READS_AT_MARK_PRUNED.load(std::sync::atomic::Ordering::Relaxed)
}

impl ServerBackend {
    /// Lets this backend's scans at its read mark (one without a window of uncertainty) be
    /// served by the views of their ranges when those applied the mark (025 FR-023): what a
    /// fragment of a SQL statement sets; every other command reads at its mark through the cores.
    pub fn set_view_reads_at_mark(&mut self, on: bool) {
        self.view_at_mark = on;
    }

    /// The mark this backend's scans read at through the views of their ranges, when they may
    /// (a SQL fragment's, [`ServerBackend::set_view_reads_at_mark`], or the one a command over
    /// several ranges fixed, [`ServerBackend::fix_command_mark`]): one without a window of
    /// uncertainty, on the leaders, not on this node's replica. `None`: the scans read as
    /// [`ServerBackend::scan_stored`] says.
    fn view_mark(&self) -> Option<Hlc> {
        let mark = self.read_mark?;
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        let served = (self.view_at_mark || self.fixed_mark)
            && primary
            && mark.uncertain_to.is_none()
            && self.replica_at_mark.is_none();
        served.then_some(mark.at)
    }

    /// The one mark the rest of the running command reads at, now that it reads `spans`, the
    /// partitions of a collection in ranges of their own (005 FR-044): the last mark the node's
    /// clock gave, at or above the session's last commit. Read each at the mark of its own range,
    /// the partitions showed one side of a transaction across them (F004 of the 026 tester).
    ///
    /// The mark is the clock's and not the lowest closed mark of the ranges' views, as a SQL
    /// statement's is (025 FR-023): a range with a write in flight closes at what it applied,
    /// below a write another range applied meanwhile, so under a steady flow of writes the views
    /// have no closed mark in common, and every read of the command went to the cores, its
    /// aggregations out of their folds and each of its documents to a scan of its own. The
    /// one-node load of 0.3.0 did a third of the operations of the version before it (002, series
    /// s31). What the command must not read is one side of a transaction, and only a
    /// transactional entry in flight can show it: a write outside a transaction that is in
    /// flight had no answer when the command began. So each read asks the view of its range
    /// whether it holds every transactional entry at or below the mark
    /// ([`teseladb_range::view::At::command`]) and the writes answered before the read; a read
    /// its view does not serve goes to the range's core, at the mark, as one without a mark does.
    ///
    /// A command that reads at a mark of its own already, with a read preference, or
    /// `linearizable`, keeps its reads, and so does a write or a command inside a transaction
    /// ([`ServerBackend::fixes_marks`]).
    pub(crate) fn fix_command_mark(&mut self, spans: &[(Vec<u8>, Vec<u8>)], concern: ReadConcern) {
        let plain =
            matches!(concern, ReadConcern::Local | ReadConcern::Majority | ReadConcern::Available);
        if !self.fixes_marks || !plain || !self.plain_reads() || self.linearizable_on_chosen {
            return;
        }
        let mut ranges: Option<Vec<(teseladb_types::GroupId, usize)>> = Some(Vec::new());
        for (start, end) in spans {
            let mut from = start.clone();
            while from < *end {
                let Some(e) = self.h.routes.lookup(&from) else {
                    ranges = None;
                    break;
                };
                if let Some(r) = ranges.as_mut() {
                    r.push((e.group, usize::from(e.core)));
                }
                if e.end.is_empty() || e.end >= *end {
                    break;
                }
                from = e.end;
            }
        }
        // The session's last commit is at or below the mark, and every mark the clock gives from now on above it.
        self.h.clock.0.update(self.committed);
        let at = self.cluster_mark();
        // Each read asks its view again; here they are only counted.
        let served = ranges.is_some_and(|r| self.views_hold_command(&r, at) == Some(true));
        let counter = if served { &MARKS_ON_VIEWS } else { &MARKS_ON_CORES };
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.read_mark =
            Some(teseladb_txn::causal::ReadMark { at, learned: false, uncertain_to: None });
        self.fixed_mark = true;
        self.own_mark = true;
    }

    /// The command's own mark as a view reads it, when the command has one
    /// ([`ServerBackend::own_mark`]); else `mark` as a statement's.
    pub(super) fn at_of(&self, mark: Hlc) -> teseladb_range::view::At {
        teseladb_range::view::At { mark, command: self.own_mark }
    }

    /// The mark the parts of the running command's aggregations are folded at away from this thread: its own
    /// mark, which the views serve where the folds run (005 FR-044). `None` for a command without one.
    pub(super) fn own_at(&self) -> Option<Hlc> {
        self.view_mark().filter(|_| self.own_mark)
    }

    /// [`ServerBackend::fix_command_mark`] for a read of `[start, end)` that goes past the end of
    /// the range of `start`: a collection of one partition split in several ranges (005 FR-044).
    /// A command that fixes no mark, or fixed one already, looks at no route.
    fn fix_mark_over(&mut self, (start, end): (&[u8], &[u8]), concern: ReadConcern) {
        if !self.fixes_marks || self.read_mark.is_some() {
            return;
        }
        let crosses = self
            .range_end_of(start)
            .is_some_and(|range_end| !range_end.is_empty() && range_end.as_slice() < end);
        if crosses {
            self.fix_command_mark(&[(start.to_vec(), end.to_vec())], concern);
        }
    }

    /// The documents of `[start, end)` at `mark`, at most `limit`, range by range: from the
    /// range's view on this thread when it applied the mark, else, for the rest, through the
    /// cores as [`ServerBackend::scan_at`] reads them.
    fn scan_at_from_views(
        &mut self,
        (start, end, limit): (&[u8], &[u8], usize),
        mark: teseladb_txn::causal::ReadMark,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut from = start.to_vec();
        while from.as_slice() < end && rows.len() < limit {
            self.yield_between_reads();
            let began = Instant::now();
            let want = limit - rows.len();
            let Some((boundary, more)) =
                self.scan_outside_at((&from, end), (want, false), concern, Some(mark.at))
            else {
                let rest = self.scan_at((&from, end, want), mark, false)?;
                rows.extend(rest);
                return Ok(rows);
            };
            stage_since(Stage::ScanOutside, began);
            VIEW_READS_AT_MARK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            from = next_from(boundary, &more, want);
            rows.extend(more);
        }
        Ok(rows)
    }
}

/// The provider of `tenant` with rerank model `model` among `providers`, if any.
fn rerank_provider_of<'a>(
    providers: &'a teseladb_meta::embedding_providers::EmbeddingProviders,
    tenant: u32,
    model: &str,
) -> Option<&'a teseladb_meta::embedding_providers::ProviderConfig> {
    providers.with_model(tenant, model).filter(|p| p.rerank_models.iter().any(|m| m == model))
}

/// `$rerank` with a rerank model of the tenant's provider (026 FR-078, FR-086, FR-088, `contracts/rerank.md`).
impl ServerBackend {
    /// The scores the provider of `config` gives the texts of `ask`: the tenant's `embedTokensPerSecond` checked
    /// before and the tokens the answers declare counted after, the request within the provider's `timeoutMillis` and
    /// the operation's `maxTimeMS`. The command's operation writes the audit line of the texts that leave: `$rerank`
    /// with [`Backend::rerank_provider`], `rerank()` of the SQL through the statement's audited embedder.
    fn provider_rerank(
        &mut self,
        tenant: u32,
        config: &teseladb_meta::embedding_providers::ProviderConfig,
        ask: &teseladb_exec::pipeline::rerank::RerankAsk<'_>,
    ) -> Result<Vec<f64>, CommandError> {
        let rings = self.h.routes.provider_keys();
        crate::embed_providers::take_for(self, rings.as_ref(), config)?;
        let keys = rings.as_ref().map(|r| &r.keys);
        let rate =
            self.routes().tenants().get(&tenant).map_or(0, |s| s.limits.embed_tokens_per_second);
        let routes = self.routes().clone();
        let limiter = routes.limiter();
        if limiter.embed_query(tenant, rate, limiter.now()).is_err() {
            let name = routes.tenant_name(tenant).unwrap_or_else(|| tenant.to_string());
            return Err(crate::tenant_limits::embed_refusal(&name, rate));
        }
        let mut deadline = Duration::from_millis(u64::from(config.timeout_ms));
        if let Some(m) = self.max_until {
            deadline = deadline.min(m.saturating_duration_since(Instant::now()));
        }
        let provider = crate::embed_provider::ProviderAsk {
            tenant,
            config,
            model: ask.model,
            dimensions: 1,
            mode: teseladb_embed::provider::Mode::Query,
        };
        let got = crate::embed_provider::rerank(keys, &provider, ask.query, ask.texts, deadline)?;
        limiter.embed_spend(tenant, rate, got.tokens, limiter.now());
        Ok(got.scores)
    }

    /// The scores of the texts of `ask` for `tenant`: with the tenant's provider of a rerank model
    /// ([`Self::provider_rerank`]), or with a cross encoder of the catalog on this node's inference threads, within the
    /// operation's `maxTimeMS` and the tenant's `embedTokensPerSecond` (026 FR-086, FR-087, FR-088). `$rerank` and
    /// `rerank()` of the SQL ([`crate::sql_rerank`]) both score here.
    pub(crate) fn rerank_pairs(
        &mut self,
        tenant: u32,
        ask: &teseladb_exec::pipeline::rerank::RerankAsk<'_>,
    ) -> Result<Vec<f64>, CommandError> {
        let view = self.embed_models()?;
        if let Some(config) = rerank_provider_of(&view.providers, tenant, ask.model) {
            return self.provider_rerank(tenant, config, ask);
        }
        let entry = crate::embed_rerank::catalog_entry(&view.models, ask.model)?;
        let model = crate::embed_rerank::held(entry)?;
        let pool = crate::inference_pool::node_pool().ok_or_else(|| {
            CommandError::new(
                teseladb_wire::error::EMBEDDING_INFERENCE_UNAVAILABLE,
                format!(
                    "rerank model {} needs inference threads, which this node does not run",
                    ask.model
                ),
            )
        })?;
        let limits = crate::embed_rerank::Limits {
            max_until: self.max_until,
            until: self.until(),
            cancel: self.cancel.clone(),
        };
        let rate =
            self.routes().tenants().get(&tenant).map_or(0, |s| s.limits.embed_tokens_per_second);
        let routes = self.routes().clone();
        let name = routes.tenant_name(tenant).unwrap_or_else(|| tenant.to_string());
        let limiter = routes.limiter();
        let quota = crate::embed_rerank::Quota { limiter, rate, tenant_name: &name };
        let pairs = (ask.query, ask.texts);
        crate::embed_rerank::score_within_quota(&pool, tenant, &model, pairs, &limits, &quota)
            .map(|s| s.scores)
    }
}

/// The reads of documents as the node stores them: the trait's methods hand the commands their
/// BSON (003 FR-021), cut from the table of offsets each stored document carries.
impl ServerBackend {
    fn scan_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        // A read over several ranges fixes the command's one mark first (005 FR-044).
        self.fix_mark_over((start, end), concern);
        // At the command's mark: on the leaders, which serve it once their clock gets there.
        if let Some(mark) = self.read_mark {
            // A SQL fragment placed on a replica reads it at the statement's mark (025 T074b).
            if let Some(leader_ok) = self.replica_at_mark {
                return self.scan_replica_at((start, end, limit), mark.at, leader_ok);
            }
            let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
            if (self.view_at_mark || self.fixed_mark) && primary && mark.uncertain_to.is_none() {
                return self.scan_at_from_views((start, end, limit), mark, concern);
            }
            return self.scan_at((start, end, limit), mark, false);
        }
        // `linearizable` with `secondaryPreferred` or `nearest`: on the leaders the preference picks, as `primary`.
        if self.linearizable_leaders(&[(start, end)])? {
            let pref = self.read_pref.take();
            let rows = self.scan_stored(start, end, limit, concern);
            self.read_pref = pref;
            return rows;
        }
        // A scan of one key on its leader, on this thread when its range's view serves it (005
        // FR-028): a find by `_id` asks for one.
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        let one_key = end.len() == start.len() + 1 && end.starts_with(start) && end.ends_with(&[0]);
        // Its core reads it as a point read too: a key the filters of a file rule out costs no
        // block there, where a scan reads one from each file (H-010 of the native tests).
        if primary && one_key && limit > 0 {
            let value = match self.read_outside(start, concern) {
                Some(value) => value,
                None => self.point_on_leader(start, concern)?,
            };
            return Ok(value.map(|v| (start.to_vec(), v)).into_iter().collect());
        }
        // Without `maxTimeMS`, a reference router looks for a replica for its selection limit
        // (D-093).
        self.selection = self
            .read_pref
            .as_ref()
            .filter(|p| p.mode != Mode::Primary && self.max_until.is_none())
            .map(|p| (Instant::now() + SELECTION_LIMIT, p.describe()));
        let rows = self.scan_ranges(start, end, limit, concern);
        self.selection = None;
        rows
    }

    fn scan_back_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        // As `scan`, from the last key down (H-003).
        self.fix_mark_over((start, end), concern);
        if let Some(mark) = self.read_mark {
            return self.scan_at((start, end, limit), mark, true);
        }
        if self.linearizable_leaders(&[(start, end)])? {
            let pref = self.read_pref.take();
            let rows = self.scan_back_stored(start, end, limit, concern);
            self.read_pref = pref;
            return rows;
        }
        self.selection = self
            .read_pref
            .as_ref()
            .filter(|p| p.mode != Mode::Primary && self.max_until.is_none())
            .map(|p| (Instant::now() + SELECTION_LIMIT, p.describe()));
        let prefer = (self.read_pref.clone(), self.h.node, self.h.routes.tags());
        let make = |e: &RouteEntry, part| scan_req(&prefer, e, part, (concern, true));
        let rows = self.scan_ranges_back((start, end, limit), &make, Some(concern));
        self.selection = None;
        rows
    }

    fn scan_spans_stored(
        &mut self,
        spans: &[teseladb_wire::commands::Span],
        concern: ReadConcern,
    ) -> Result<Vec<teseladb_wire::commands::Rows>, CommandError> {
        // The spans' keys are listed only for a `linearizable` read on a chosen node (MQLR row 11):
        // every other multi-span read allocates nothing here.
        if !self.linearizable_on_chosen {
            return self.spans_together(spans, concern);
        }
        let keys: Vec<(&[u8], &[u8])> =
            spans.iter().map(|s| (s.start.as_slice(), s.end.as_slice())).collect();
        if self.linearizable_leaders(&keys)? {
            let pref = self.read_pref.take();
            let rows = self.spans_together(spans, concern);
            self.read_pref = pref;
            return rows;
        }
        self.spans_together(spans, concern)
    }

    fn points_stored(
        &mut self,
        keys: &[Vec<u8>],
        concern: ReadConcern,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        // A read at the command's mark or with a read preference goes as a scan of each key,
        // which those paths serve; otherwise each key is a point read on its leader, which skips
        // the files its filters rule out (H-013).
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        if self.read_mark.is_some() || !primary {
            // A mark the command fixed over several ranges is one their views serve (005 FR-044):
            // each key is a point read on its view at that mark. As a scan of its own, each
            // document opened every source of its range (one-node load of 0.3.0: 236 million
            // scans a run where the version before opened 2.7).
            let fixed = self.view_mark();
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(at) = fixed
                    && let Some(value) = self.read_outside_at(k, concern, at)
                {
                    out.push(value);
                    continue;
                }
                let rows = self.scan(k, &[k.as_slice(), &[0]].concat(), 1, concern)?;
                out.push(rows.into_iter().next().map(|(_, v)| v));
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            // On this thread when the key's range published a view that serves it (005 FR-028).
            let value = match self.read_outside(key, concern) {
                Some(value) => value,
                None => self.point_on_leader(key, concern)?,
            };
            out.push(value);
        }
        Ok(out)
    }

    fn txn_get_stored(
        &mut self,
        key: &[u8],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError> {
        let build = |_: &RouteEntry, _| RemoteReq::ReadWith {
            key: key.to_vec(),
            scan: None,
            backward: false,
            at: Some(at),
            concern: ReadConcern::Majority,
            view: view.clone(),
            uncertain_to,
        };
        match self.data(key, true, build)?.1 {
            RemoteReply::Value { value, .. } => Ok(value),
            _ => Err(CommandError::new(INTERNAL_ERROR, "a read answered with no value")),
        }
    }

    fn txn_scan_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        // Range by range in key order at one mark, until the limit or the end (008 FR-003).
        let mut rows: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let mut from = start.to_vec();
        while from.as_slice() < end && rows.len() < limit {
            let left = u32::try_from(limit - rows.len()).unwrap_or(u32::MAX);
            let stop = |e: &RouteEntry| match e.end.is_empty() || end <= e.end.as_slice() {
                true => end.to_vec(),
                false => e.end.clone(),
            };
            let build = |e: &RouteEntry, _| RemoteReq::ReadWith {
                key: from.clone(),
                scan: Some((stop(e), left)),
                backward: false,
                at: Some(at),
                concern: ReadConcern::Majority,
                view: view.clone(),
                uncertain_to,
            };
            match self.data(&from, true, build)? {
                (e, RemoteReply::Rows(more)) => {
                    rows.extend(more);
                    from = stop(&e);
                }
                _ => return Err(CommandError::new(INTERNAL_ERROR, "a scan answered with no rows")),
            }
        }
        Ok(rows)
    }

    fn txn_scan_back_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        // As `txn_scan`, range by range from the last one down (H-003).
        let make = |_: &RouteEntry, (lo, hi, left): (Vec<u8>, Vec<u8>, u32)| RemoteReq::ReadWith {
            key: lo,
            scan: Some((hi, left)),
            backward: true,
            at: Some(at),
            concern: ReadConcern::Majority,
            view: view.clone(),
            uncertain_to,
        };
        self.scan_ranges_back((start, end, limit), &make, None)
    }

    fn txn_gets_stored(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<Hlc>,
    ) -> Result<Vec<Option<(u8, Vec<u8>)>>, CommandError> {
        self.gets_together(keys, (at, view, uncertain_to))
    }

    fn txn_points_stored(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<Hlc>,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        self.points_together(keys, (at, view, uncertain_to))
    }
}

/// A value of `key` of type `value_type` as the commands read it: a document's BSON.
fn document_value(value_type: u8, key: &[u8], value: Vec<u8>) -> Vec<u8> {
    if value_type == teseladb_wire::commands::mutation::DOCUMENT {
        stored::document_value(key, value)
    } else {
        value
    }
}

/// [`stored::document_value`] on the point reads of `keys`.
fn point_documents(keys: &[Vec<u8>], found: Vec<Option<Vec<u8>>>) -> Vec<Option<Vec<u8>>> {
    keys.iter().zip(found).map(|(k, v)| v.map(|v| stored::document_value(k, v))).collect()
}

impl Backend for ServerBackend {
    fn collection(&mut self, ns: &Namespace) -> Result<Option<CollectionEntry>, CommandError> {
        Ok(self.catalog()?.get(ns).cloned())
    }

    fn audit_event(
        &mut self,
        atype: teseladb_auth::audit::AuditType,
        param: teseladb_bson::Document,
    ) {
        if let Some(events) = self.audit_events.as_mut() {
            events.push((atype, param));
        }
    }

    fn field_numbers(
        &mut self,
        collection: u32,
    ) -> Option<Arc<teseladb_keys::fields::FieldNumbers>> {
        self.catalog().ok()?.fields_of(collection).cloned()
    }

    fn new_partitions(&mut self) -> u8 {
        let cores = u8::try_from(self.cores.len()).unwrap_or(u8::MAX);
        match self.h.routes.partitions() {
            true => partitions_of_new(std::env::var(NEW_PARTITIONS_ENV).ok().as_deref(), cores),
            false => 1,
        }
    }

    fn partitions_at(
        &mut self,
        tenant: u32,
        number: u32,
    ) -> Option<teseladb_keys::partition::Partitions> {
        let most = u32::from(teseladb_keys::partition::MAX_PARTITIONS);
        let catalog = self.catalog().ok()?;
        // Only an entry whose numbers could reach `number` has its options read (D-186).
        catalog
            .collections
            .values()
            .filter(|c| c.tenant == tenant && c.id <= number && number < c.id.saturating_add(most))
            .filter_map(|c| c.partitions().ok())
            .find(|p| p.count() > 1 && p.contains(number))
    }

    fn marks_signal(
        &mut self,
        tenant: u32,
        collection: u32,
    ) -> Option<teseladb_wire::commands::MarksSignal> {
        // The marks of a collection spread over partitions are under each one's number.
        match self.partitions_at(tenant, collection) {
            Some(parts) => self.marks_signal_outside(tenant, parts.numbers()),
            None => self.marks_signal_outside(tenant, std::iter::once(collection)),
        }
    }

    fn collections(&mut self) -> Result<Vec<(Namespace, CollectionEntry)>, CommandError> {
        Ok(self.catalog()?.collections.iter().map(|(n, e)| (n.clone(), e.clone())).collect())
    }

    fn databases(&mut self) -> Result<Vec<String>, CommandError> {
        Ok(self.catalog()?.databases_by_creation())
    }

    fn database_mark(&mut self, db: &str) -> Result<Option<Hlc>, CommandError> {
        Ok(self.catalog()?.db_marks.get(db).copied())
    }

    fn catalog_write(
        &mut self,
        cmd: CatalogCommand,
    ) -> Result<Option<CollectionEntry>, CommandError> {
        // A forwarded change's answer has no tenant: the namespace's qualified name gives it.
        let tenant = match &cmd {
            CatalogCommand::Create { ns, .. } => teseladb_meta::tenants::split_db(&ns.db).0,
            _ => teseladb_meta::tenants::DEFAULT_TENANT,
        };
        // A change every node applies before it answers waits for the fence, which this
        // operation's own reads of the indexes would hold back (a `bulkWrite` that wrote into one
        // collection and makes the next one): what it wrote with them is sent, as for a change of
        // the indexes.
        if cmd.waits_for_every_node() {
            self.release_pins();
        }
        let entry = self.catalog_change(CatalogReq::Write(cmd))?;
        Ok(entry.map(|c| CollectionEntry { tenant, ..c }))
    }

    fn tenant_named(&mut self, name: &str) -> Result<Option<u32>, CommandError> {
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Tenants(all, _)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Tenants, tx), until)
            {
                return Ok(all.into_iter().find(|(_, n, _)| n == name).map(|(id, _, _)| id));
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn write_unchanged(&mut self, op: &WriteOp) -> Option<Vec<u8>> {
        self.write_outside(op)
    }

    fn begin_statements(&mut self) -> bool {
        self.statements = Some(barrier::Statements::default());
        true
    }

    fn statement_barrier(
        &mut self,
        wc: teseladb_range::ack::WriteConcern,
    ) -> Result<(), CommandError> {
        match self.statements.take() {
            Some(s) => self.barriers(s, wc),
            None => Ok(()),
        }
    }

    fn write_all(&mut self, ops: Vec<WriteOp>) -> Vec<Result<Vec<u8>, CommandError>> {
        if ops.len() < 2 {
            return ops.into_iter().map(|op| self.write(op)).collect();
        }
        let until = self.until();
        let deadline = self.deadline_of(until);
        // Each part's evaluation on the versions this thread sees, as a single write's (005
        // FR-035): its core only checks them and proposes, instead of evaluating every part.
        // Every write goes to its range's core before any answer is awaited (D-186): the parts
        // of an unordered insert in a collection's partitions run on their cores at once. Each
        // part goes as soon as it is prepared, so its core works on it while this thread
        // prepares the next, and the shard gets its other tasks between two parts once the
        // engine asks: the parts of a multi update of hundreds of documents, prepared in one
        // go, held the shard for milliseconds (002 run p68s: three stall reports in four).
        let sent: Vec<_> = ops
            .iter()
            .map(|op| {
                let prepared = Ahead(self.prepare_outside(op).map(Box::new));
                let sent = self.send_write(op, prepared, deadline);
                wait::yield_if_asked();
                sent
            })
            .collect();
        ops.into_iter()
            .zip(sent)
            .map(|(op, sent)| {
                // Not sent: the write goes the usual way.
                let Some((route, rx)) = sent else { return self.write(op) };
                let ctx =
                    RangeContext { retryable_write: op.dedup.is_some(), max_time_expired: false };
                match rx.recv_deadline(until) {
                    Ok(Ok(DataReply::Remote(RemoteReply::Written { ts, result, entry }))) => {
                        self.h.clock.0.update(ts);
                        self.committed = self.committed.max(ts);
                        if let (Some(s), Some(e)) = (self.statements.as_mut(), entry) {
                            s.note(route.group, e);
                        }
                        Ok(result)
                    }
                    // Refused before it was proposed: the usual way, which retries and waits.
                    Ok(Err(
                        RangeError::NotLeader { .. }
                        | RangeError::Overloaded
                        | RangeError::OutOfRange
                        | RangeError::IntentConflict(_)
                        | RangeError::KeyLocked,
                    )) => self.write(op),
                    // An unknown outcome of a part that may go again, as a single write's (F025:
                    // the parts of an index build failed it with 89 or 11600 when their leader
                    // handed its leadership over or their range moved).
                    Ok(Err(
                        RangeError::Timeout | RangeError::Unavailable | RangeError::EntryLost,
                    )) if sends_again(&op) => self.write(op),
                    Ok(Err(e)) => {
                        let e = from_range(&e, ctx);
                        // A part refused below a release cut counts as a single write's (025 FR-086).
                        if crate::archive_metrics::is_frozen(&e)
                            && let Some(first) = op.keys.first()
                        {
                            crate::archive_metrics::note_frozen_write(first);
                        }
                        Err(e)
                    }
                    Ok(Ok(other)) => Err(CommandError::new(
                        INTERNAL_ERROR,
                        format!("unexpected answer {other:?}"),
                    )),
                    Err(_) => Err(from_range(&RangeError::Timeout, ctx)),
                }
            })
            .collect()
    }

    fn write(&mut self, op: WriteOp) -> Result<Vec<u8>, CommandError> {
        let dedup = op.dedup.map(|k| DedupKey {
            lsid: k.lsid,
            txn_number: k.txn_number,
            stmt_id: k.stmt_id,
        });
        // A write is routed by its first key; without keys no range holds it.
        let Some(first) = op.keys.first().cloned() else {
            return Err(CommandError::new(INTERNAL_ERROR, "a write without keys has no range"));
        };
        // Its evaluation on the versions this thread sees, for the range's core to take if
        // they are still the versions in force (005 FR-035).
        let prepared = Ahead(self.prepare_outside(&op).map(Box::new));
        let (keys, mutation, wc) = (op.keys, op.mutation, op.wc);
        let build = |_: &RouteEntry, deadline| RemoteReq::Write {
            keys: keys.clone(),
            mutation: mutation.clone(),
            dedup,
            wc,
            deadline: Some(deadline),
            prepared: prepared.clone(),
        };
        let resend = || dedup.is_some() || sends_again_alike(&mutation);
        let (route, reply) = match self.data_again_if(&first, (dedup.is_some(), &resend), build) {
            Ok(answer) => answer,
            Err(e) => {
                // A write refused below a release cut, counted by collection (025 FR-086).
                if crate::archive_metrics::is_frozen(&e) {
                    crate::archive_metrics::note_frozen_write(&first);
                }
                return Err(e);
            }
        };
        match reply {
            // The write's mark comes into the node's clock, as a commit's does (`txn_send`): a
            // leader just elected writes above the clocks, and the node's next transaction reads
            // at or above the write instead of writing under it (008 FR-008).
            RemoteReply::Written { ts, result, entry } => {
                self.h.clock.0.update(ts);
                self.committed = self.committed.max(ts);
                if let (Some(s), Some(e)) = (self.statements.as_mut(), entry) {
                    s.note(route.group, e);
                }
                Ok(result)
            }
            RemoteReply::Rows(_)
            | RemoteReply::Value { .. }
            | RemoteReply::Intents { .. }
            | RemoteReply::IntentsApplied { .. }
            | RemoteReply::Record(_)
            | RemoteReply::SqlRows(_)
            | RemoteReply::Piece { .. }
            | RemoteReply::Restored { .. }
            | RemoteReply::Changes { .. }
            | RemoteReply::Fenced { .. }
            | RemoteReply::Live { .. }
            | RemoteReply::ArchiveState { .. }
            | RemoteReply::DocCount { .. }
            | RemoteReply::DocTally { .. }
            | RemoteReply::Pushed(_)
            | RemoteReply::Pieces(_)
            | RemoteReply::RowsWorked(_)
            | RemoteReply::RowsChanged(_)
            | RemoteReply::Settled
            | RemoteReply::Looked(_) => {
                Err(CommandError::new(INTERNAL_ERROR, "a write answered with no result"))
            }
        }
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        if let Some(r) = self.released_for(start)? {
            let local = released::Local::Plain(concern);
            return self
                .released_scan(&r, (start, end, limit), false, local)
                .map(stored::document_rows);
        }
        if let Some(ix) = self.released_index_for(start)? {
            let local = released::Local::Plain(concern);
            return self.released_index_scan(ix, (start, end, limit), false, local);
        }
        self.scan_stored(start, end, limit, concern).map(stored::document_rows)
    }

    fn scan_matching(
        &mut self,
        start: &[u8],
        end: &[u8],
        examine: usize,
        concern: ReadConcern,
        keep: &mut teseladb_wire::commands::Keep<'_>,
        block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
        sent: Option<&[u8]>,
    ) -> Result<teseladb_wire::commands::Matching, CommandError> {
        // A collection with released windows: the union of its local documents and its files,
        // filtered here (025 T157).
        if self.released_for(start)?.is_some() {
            let range = (start, end);
            return teseladb_wire::commands::matching_by_scan(self, range, examine, concern, keep);
        }
        // A read over several ranges fixes the command's one mark first (005 FR-044).
        self.fix_mark_over((start, end), concern);
        // On this thread when the range's view serves it, for a read at the latest mark on the
        // leaders (005 FR-028, FR-031): the filter runs on the stored bytes (010 FR-027).
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        // A SQL fragment's read at its statement's mark, on this thread when the range's view
        // applied it: its dynamic filters run on the stored bytes and their zone maps pass over
        // blocks (025 FR-023, FR-052). What the view does not serve goes through the cores.
        if let Some(at) = self.view_mark()
            && start < end
        {
            let began = Instant::now();
            let ask = (concern, Some(at));
            use crate::sql_filter_trace::{Step, note};
            if let Some(found) =
                self.scan_matching_outside((start, end), examine, ask, (keep, block))
            {
                stage_since(Stage::ScanOutside, began);
                VIEW_READS_AT_MARK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if sent.is_some() {
                    note(Step::PartByView, 1);
                }
                return Ok(found);
            }
            // The view declined: the range's leader reads the part at the mark on its core, with
            // the filter, and passes over the blocks its zone maps rule out (025 FR-052).
            if let Some(filter) = sent
                && let Some(found) =
                    self.scan_matching_sent((start, end), examine, (concern, Some(at)), filter)
            {
                CORE_READS_AT_MARK_PRUNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                note(Step::PartByCore, 1);
                return Ok(found);
            }
            if sent.is_some() {
                note(Step::PartByPlainScan, 1);
            }
        }
        let outside = self.read_mark.is_none() && primary;
        if outside && start < end {
            let began = Instant::now();
            if let Some(found) =
                self.scan_matching_outside((start, end), examine, (concern, None), (keep, block))
            {
                stage_since(Stage::ScanOutside, began);
                return Ok(found);
            }
            // A range led elsewhere evaluates the filter on its leader (010 FR-027).
            if let Some(filter) = sent
                && let Some(found) =
                    self.scan_matching_sent((start, end), examine, (concern, None), filter)
            {
                return Ok(found);
            }
        }
        // The plain scan filters on this thread too, at the pace that lets the shard's other
        // work run (023 FR-044): it held the shard for the whole part, and the `killOp` sent to
        // stop a filter that costs each document a script waited for the read's end.
        let mut pace = self.outside.pace;
        let mut paced = |batch: &[&[u8]]| pace.run(batch, keep);
        let found = teseladb_wire::commands::matching_by_scan(
            self,
            (start, end),
            examine,
            concern,
            &mut paced,
        );
        self.outside.pace = pace;
        found
    }

    fn scatter_groups(
        &mut self,
        span: (&[u8], &[u8]),
        program: &Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<Option<teseladb_wire::commands::Scattered>, CommandError> {
        if self.any_released([span.0])? {
            return Ok(None);
        }
        // A collection split in several ranges folds them at the command's one mark (005 FR-044).
        self.fix_mark_over(span, concern);
        Ok(self.scatter_together(span, program, concern))
    }

    fn scatter_groups_spans(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        program: &Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<Option<teseladb_wire::commands::Scattered>, CommandError> {
        if self.any_released(spans.iter().map(|(s, _)| s.as_slice()))? {
            return Ok(None);
        }
        Ok(self.scatter_spans(spans, program, concern))
    }

    fn folds_runs(&self) -> bool {
        self.plain_reads()
    }

    fn scatter_groups_index(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        keys: &teseladb_wire::commands::EntryKeys,
        program: &Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<teseladb_wire::commands::RunsFold, CommandError> {
        // The cores read only local entries and documents (025 T157): the caller reads them.
        if self.any_released(spans.iter().map(|(s, _)| s.as_slice()))? {
            return Ok(teseladb_wire::commands::RunsFold::Declined);
        }
        let began = Instant::now();
        let folded = self.scatter_index(spans, keys, program, concern);
        // The trip that reads the entries and folds their documents, when the cores made it.
        if matches!(folded, teseladb_wire::commands::RunsFold::Folded(_)) {
            stage_since(Stage::AggRunsFold, began);
        }
        Ok(folded)
    }

    fn scatter_groups_runs(
        &mut self,
        runs: &[teseladb_wire::commands::Run],
        program: &Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<teseladb_wire::commands::RunsFold, CommandError> {
        if self.any_released(runs.iter().map(|r| r.start.as_slice()))? {
            return Ok(teseladb_wire::commands::RunsFold::Declined);
        }
        let began = Instant::now();
        let folded = self.scatter_runs(runs, program, concern);
        stage_since(Stage::AggRunsFold, began);
        Ok(folded)
    }

    fn fetch_documents(
        &mut self,
        keys: &[Vec<u8>],
        filter: Option<&[u8]>,
        concern: ReadConcern,
    ) -> Result<Option<Vec<teseladb_wire::commands::Fetched>>, CommandError> {
        // Key by key through `scan`, which takes the files (025 T157).
        if self.any_released(keys.iter().map(Vec::as_slice))? {
            return Ok(None);
        }
        let began = Instant::now();
        let fetched = self.fetch_together(keys, filter, concern);
        stage_since(Stage::DocumentsFetch, began);
        fetched
    }

    fn points(
        &mut self,
        keys: &[Vec<u8>],
        concern: ReadConcern,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        if self.any_released(keys.iter().map(Vec::as_slice))? {
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                let end = teseladb_wire::commands::point_end(k);
                out.push(self.scan(k, &end, 1, concern)?.pop().map(|(_, v)| v));
            }
            return Ok(out);
        }
        self.points_stored(keys, concern).map(|found| point_documents(keys, found))
    }

    fn scan_back(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        if let Some(r) = self.released_for(start)? {
            let local = released::Local::Plain(concern);
            return self
                .released_scan(&r, (start, end, limit), true, local)
                .map(stored::document_rows);
        }
        if let Some(ix) = self.released_index_for(start)? {
            let local = released::Local::Plain(concern);
            return self.released_index_scan(ix, (start, end, limit), true, local);
        }
        self.scan_back_stored(start, end, limit, concern).map(stored::document_rows)
    }

    fn scan_spans(
        &mut self,
        spans: &[teseladb_wire::commands::Span],
        concern: ReadConcern,
    ) -> Result<Vec<teseladb_wire::commands::Rows>, CommandError> {
        if self.any_released(spans.iter().map(|s| s.start.as_slice()))? {
            return spans
                .iter()
                .map(|s| match s.backward {
                    true => self.scan_back(&s.start, &s.end, s.limit, concern),
                    false => self.scan(&s.start, &s.end, s.limit, concern),
                })
                .collect();
        }
        let began = Instant::now();
        let rows = self
            .scan_spans_stored(spans, concern)
            .map(|all| all.into_iter().map(stored::document_rows).collect());
        stage_since(Stage::SpansRead, began);
        rows
    }

    fn kill_everywhere(&mut self, scope: &KillScope) -> Result<(), CommandError> {
        let until = Instant::now() + self.deadline;
        let scope = scope.clone();
        match self.ask(0, |tx| NodeMsg::KillSessions(scope, tx), until) {
            Some(true) => Ok(()),
            Some(false) | None => Err(CommandError::new(
                NETWORK_TIMEOUT,
                "a node of the cluster did not answer the kill of the sessions",
            )),
        }
    }

    fn other_operations(&mut self) -> Result<Vec<teseladb_bson::Document>, CommandError> {
        let until = Instant::now() + self.deadline;
        let Some(Some(answers)) = self.ask(0, NodeMsg::CurrentOps, until) else {
            return Err(CommandError::new(
                NETWORK_TIMEOUT,
                "a node of the cluster did not answer the list of its operations",
            ));
        };
        let mut ops = Vec::new();
        for a in answers {
            let doc = teseladb_bson::RawDoc::from_bytes(&a)
                .map(teseladb_bson::Document::from)
                .map_err(|_| CommandError::new(NETWORK_TIMEOUT, "a node answered a bad list"))?;
            if let Some(teseladb_bson::Value::Array(items)) = doc.get("ops") {
                ops.extend(items.iter().filter_map(|v| match v {
                    teseladb_bson::Value::Document(d) => Some(d.clone()),
                    _ => None,
                }));
            }
        }
        Ok(ops)
    }

    fn voters(&mut self, start: &[u8], end: &[u8]) -> Result<usize, CommandError> {
        // A node that is starting fills its routing table after it is ready: it waits for the
        // span's ranges as a write waits for its key's (`data`).
        let until = self.until();
        loop {
            if let Some(n) = span::fewest_voters(&self.h.routes.entries(), start, end) {
                return Ok(n);
            }
            if Instant::now() >= until {
                return Err(self.range_timeout());
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    // The dispatcher's wrapper keeps the plan of the operation it runs.
    fn note_plan(&mut self, _: teseladb_bson::Document) {}

    // The dispatcher's wrapper keeps it.
    fn note_plan_lazy(&mut self, _: teseladb_wire::ops::PendingPlan) {}

    // The dispatcher's wrapper counts what the operation examines.
    // The dispatcher's wrapper counts what the operation examines.
    fn not_examined(&mut self, _docs: u64) {}

    fn op_reads(&mut self) -> teseladb_wire::ops::OpReads {
        teseladb_wire::ops::OpReads::default()
    }

    fn op_client(&mut self) -> Option<teseladb_bson::Document> {
        None
    }

    fn op_plan(&mut self) -> Option<teseladb_bson::Document> {
        None
    }

    fn end_operation(&mut self) {
        self.ahead.clear();
        self.release_pins();
        self.release_outside();
    }

    fn changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: Hlc,
    ) -> Result<teseladb_wire::commands::ChangeBatch, CommandError> {
        // The batch is resolved up to the lowest resolved mark of its ranges (FR-004, FR-005).
        let mut read = teseladb_changestream::read::IntervalRead::new(start, end, from);
        for r in self.range_changes(start, end, from, None)? {
            read.answered(r.end, r.rows, r.resolved, None);
        }
        Ok(read.finish(|r: &teseladb_range::changes::Versioned| r.ts))
    }

    fn fence(&mut self, start: &[u8], end: &[u8], on: bool) -> Result<Hlc, CommandError> {
        // Range by range in key order, each on its leader; a range that answers no mark has
        // nothing of the span.
        let mut mark = Hlc { physical: 0, logical: 0 };
        let mut walk = teseladb_changestream::read::IntervalRead::<()>::new(start, end, mark);
        while let Some(at) = walk.next().map(<[u8]>::to_vec) {
            let key = at.clone();
            let build = |e: &RouteEntry, _| RemoteReq::Fence {
                start: key.clone(),
                end: walk.stop(&e.end),
                on,
            };
            match self.data(&at, true, build)? {
                (e, RemoteReply::Fenced { ts }) => {
                    mark = mark.max(ts);
                    let next = walk.stop(&e.end);
                    walk.answered(next, Vec::new(), ts, None);
                }
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a fence answered with something else",
                    ));
                }
            }
        }
        Ok(mark)
    }

    fn holds_data_in(&mut self, start: &[u8], end: &[u8]) -> bool {
        self.h.routes.holds_data_in(self.h.node, start, end)
    }

    fn data_nodes_in(&mut self, start: &[u8], end: &[u8]) -> Vec<u64> {
        self.h.routes.data_nodes_in(start, end).into_iter().map(|n| n.0).collect()
    }

    fn range_changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: Hlc,
        at: Option<Hlc>,
    ) -> Result<Vec<teseladb_wire::commands::RangeBatch>, CommandError> {
        // Range by range in key order, each read on its leader (014 FR-003, FR-010) and kept up
        // to its own resolved mark; with `at`, past the closed marks up to it (011 FR-010).
        let mut out = Vec::new();
        let wanted = at;
        let mut walk = teseladb_changestream::read::IntervalRead::<()>::new(start, end, from);
        while let Some(at) = walk.next().map(<[u8]>::to_vec) {
            let key = at.clone();
            let build = |e: &RouteEntry, _| RemoteReq::Changes {
                start: key.clone(),
                end: walk.stop(&e.end),
                from,
                at: wanted,
            };
            match self.data(&at, false, build)? {
                (e, RemoteReply::Changes { mut rows, to, oldest_intent }) => {
                    let mark = teseladb_changestream::resolved::resolved(to, oldest_intent);
                    note_range_lag(e.group.0, mark, crate::clock::wall_ms());
                    let resolved = mark.max(from);
                    rows.retain(|r| r.ts <= resolved);
                    let next = walk.stop(&e.end);
                    out.push(teseladb_wire::commands::RangeBatch {
                        start: at,
                        end: next.clone(),
                        rows,
                        resolved,
                    });
                    walk.answered(next, Vec::new(), to, oldest_intent);
                }
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a change stream's read answered with something else",
                    ));
                }
            }
        }
        Ok(out)
    }

    fn catalog_changes(
        &mut self,
        from: Hlc,
    ) -> Result<teseladb_wire::commands::DdlBatch, CommandError> {
        let batch = self.read_ddl(from)?;
        // A quiet Group 0 leaves this copy's last mark behind: an empty entry moves it, at most
        // one at a time for the whole node.
        // Against the node's clock, which is at least the wall clock once it gave a mark.
        let wall = crate::clock::wall_ms();
        let behind =
            self.h.clock.0.peek().physical.max(wall).saturating_sub(batch.resolved.physical);
        if behind < DDL_TICK_AFTER_MS || !take_ddl_tick(wall) {
            return Ok(batch);
        }
        self.group0_change(CatalogReq::Tick)?.map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("Group 0 refused an empty entry: {e:?}"))
        })?;
        self.read_ddl(from)
    }

    /// An empty entry of Group 0, answered once this node's copy applied it (`catalog_ops`): the
    /// copy then holds every change committed before it (013 T058).
    fn catalog_barrier(&mut self) -> Result<(), CommandError> {
        self.group0_change(CatalogReq::Tick)?.map(drop).map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("Group 0 refused an empty entry: {e:?}"))
        })
    }

    fn interrupted(&self) -> Result<(), CommandError> {
        // Long work on this thread asks as it goes (the stages of an aggregation between two
        // batches): the shard runs its other tasks once the engine asks for it, so its core,
        // its log's writer and its other connections do not wait for the end of a pipeline
        // (002 run p69s: 96 of 236 stall reports at 2 ms named it).
        wait::yield_if_asked();
        Ok(())
    }

    fn txn_pause(&mut self) -> bool {
        wait::sleep(RETRY_PAUSE);
        Instant::now() < self.until()
    }

    fn off_shard(&mut self, work: Box<dyn FnOnce() + Send>) {
        // An engine thread parks while the process's threads that are not shards run it, and the shard answers
        // its other commands meanwhile; any other thread runs it itself.
        if !wait::in_engine_thread() {
            return work();
        }
        // It fails only when `work` panicked or the engine stopped: the caller sees that its result never came.
        let _ = wait::off_shard(work);
    }

    fn txn_wait_clock(&mut self, until_ms: u64) -> bool {
        wait_clock(until_ms, self.until())
    }

    fn txn_route(&self, key: &[u8]) -> Option<teseladb_types::GroupId> {
        self.h.routes.lookup(key).map(|e| e.group)
    }

    fn txn_ranges(&self) -> Vec<(teseladb_types::GroupId, Vec<u8>)> {
        self.h.routes.entries().into_iter().map(|e| (e.group, e.start)).collect()
    }

    fn txn_memory_budget(&self) -> usize {
        teseladb_txn::coordinator::MEMORY_BUDGET
    }

    fn txn_send(
        &mut self,
        g: teseladb_types::GroupId,
        op: teseladb_range::host::TxnOp,
    ) -> Result<teseladb_range::host::Reply, RangeError> {
        if matches!(op, teseladb_range::host::TxnOp::PushTxn { .. }) {
            txn_stats::pushed(&mut lock(&self.h.sessions));
        }
        // The collection of what the request writes: a range refuses intents or a one-phase
        // commit below a release cut as it refuses a plain write (025 FR-065).
        let writes_in = match &op {
            teseladb_range::host::TxnOp::PutIntents { writes, .. }
            | teseladb_range::host::TxnOp::OnePhase { writes, .. } => {
                writes.first().and_then(|(key, _)| teseladb_keys::space::collection_id_of(key))
            }
            _ => None,
        };
        let reply = self.ask_range(g, op).and_then(across::reply_of);
        // A refusal below the cut counts as a plain write's does (025 FR-086).
        if let (Err(e), Some(collection)) = (&reply, writes_in)
            && crate::archive_metrics::is_frozen_range(e)
        {
            crate::archive_metrics::note_frozen_in(collection);
        }
        let reply = reply?;
        // A commit's mark comes into the node's clock, as a received mark does: the node's next
        // transaction reads at or above it, so it neither misses the commit nor writes under it
        // and fails with a write conflict (017 SC-002).
        if let Some(ts) = committed_mark(&reply) {
            self.h.clock.0.update(ts);
            self.committed = self.committed.max(ts);
            match &reply {
                teseladb_range::host::Reply::Record(_) => self.across.committed(g, ts),
                _ => self.across.wrote(g, ts),
            }
        }
        Ok(reply)
    }

    fn txn_get(
        &mut self,
        key: &[u8],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError> {
        if let Some(r) = self.released_for(key)? {
            let local = released::Local::Txn(at, view, uncertain_to);
            let found = self.released_point(&r, key, local)?;
            let doc = teseladb_wire::commands::mutation::DOCUMENT;
            return Ok(found.map(|v| (doc, stored::document_value(key, v))));
        }
        self.txn_get_stored(key, at, view, uncertain_to)
            .map(|found| found.map(|(t, v)| (t, document_value(t, key, v))))
    }

    fn txn_scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        if let Some(r) = self.released_for(start)? {
            let local = released::Local::Txn(at, view, uncertain_to);
            let span = (start, end, limit);
            return self.released_scan(&r, span, false, local).map(stored::document_rows);
        }
        if let Some(ix) = self.released_index_for(start)? {
            let local = released::Local::Txn(at, view, uncertain_to);
            return self.released_index_scan(ix, (start, end, limit), false, local);
        }
        self.txn_scan_stored(start, end, limit, at, view, uncertain_to).map(stored::document_rows)
    }

    fn txn_scan_back(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        if let Some(r) = self.released_for(start)? {
            let local = released::Local::Txn(at, view, uncertain_to);
            let span = (start, end, limit);
            return self.released_scan(&r, span, true, local).map(stored::document_rows);
        }
        if let Some(ix) = self.released_index_for(start)? {
            let local = released::Local::Txn(at, view, uncertain_to);
            return self.released_index_scan(ix, (start, end, limit), true, local);
        }
        self.txn_scan_back_stored(start, end, limit, at, view, uncertain_to)
            .map(stored::document_rows)
    }

    fn txn_gets(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<Hlc>,
    ) -> Result<Vec<Option<(u8, Vec<u8>)>>, CommandError> {
        if self.any_released(keys.iter().map(Vec::as_slice))? {
            return keys.iter().map(|k| self.txn_get(k, at, view, uncertain_to)).collect();
        }
        self.txn_gets_stored(keys, at, view, uncertain_to).map(|found| {
            keys.iter()
                .zip(found)
                .map(|(k, v)| v.map(|(t, v)| (t, document_value(t, k, v))))
                .collect()
        })
    }

    fn txn_points(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &TxnView,
        uncertain_to: Option<Hlc>,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        if self.any_released(keys.iter().map(Vec::as_slice))? {
            let mut out = Vec::with_capacity(keys.len());
            for k in keys {
                let end = teseladb_wire::commands::point_end(k);
                out.push(self.txn_scan(k, &end, 1, at, view, uncertain_to)?.pop().map(|(_, v)| v));
            }
            return Ok(out);
        }
        self.txn_points_stored(keys, at, view, uncertain_to)
            .map(|found| point_documents(keys, found))
    }

    fn read_versions(
        &mut self,
        keys: &[Vec<u8>],
    ) -> Result<teseladb_wire::commands::Versions, CommandError> {
        self.versions(keys)
    }

    fn read_values(&mut self, keys: &[Vec<u8>]) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        // On this thread, from the views of the keys' ranges, which hold every write already
        // answered (005 FR-028). A key its view does not serve, an intent on it or a write in
        // flight, sends them all to their leaders at one mark, as before. On the one-node load
        // each retryable write asked a core for the result of an earlier send first: 670,796
        // point reads of the cores for 648,448 write commands (002 run n12r).
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        let from_views = self.read_mark.is_none() && primary;
        let mut values = Vec::with_capacity(keys.len());
        for key in keys.iter().filter(|_| from_views) {
            match self.read_outside(key, ReadConcern::Local) {
                Some(value) => values.push(value),
                None => break,
            }
        }
        if values.len() == keys.len() {
            return Ok(values);
        }
        let (_, versions) = self.versions(keys)?;
        Ok(versions.into_iter().map(|v| v.map(|(_, value)| value)).collect())
    }

    fn transact(
        &mut self,
        read_ts: Hlc,
        writes: Vec<(Vec<u8>, teseladb_range::intents::IntentOp)>,
        txn: Option<teseladb_range::intents::TxnId>,
    ) -> Result<Hlc, CommandError> {
        self.run_txn(read_ts, writes, txn)
    }

    fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError> {
        // Core 0's published copy, pinned here without a message (009 FR-021); before anything
        // is published, core 0 answers and pins it.
        if let Some((all, pin)) = self.h.auth.pins.pin_published(collection) {
            self.pins.push(pin);
            let (_, collections) =
                self.pinned_since.get_or_insert_with(|| (Instant::now(), Vec::new()));
            if !collections.contains(&collection) {
                collections.push(collection);
            }
            return Ok(all);
        }
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Indexes(all, pin)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Indexes(collection), tx), until)
            {
                self.pins.push(pin);
                let (_, collections) =
                    self.pinned_since.get_or_insert_with(|| (Instant::now(), Vec::new()));
                if !collections.contains(&collection) {
                    collections.push(collection);
                }
                return Ok(all);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn search_indexes(
        &mut self,
        collection: u32,
    ) -> Result<Vec<teseladb_meta::indexes::SearchIndexEntry>, CommandError> {
        // Core 0 publishes them with the indexes before it answers any change of them (009
        // FR-021, H-039): no message, so the search builder's look every 250 ms no longer keeps
        // core 0 awake.
        if let Some(all) = self.h.auth.pins.published_search(collection) {
            return Ok(all);
        }
        let until = self.until();
        loop {
            let ask = |tx| NodeMsg::Catalog(CatalogReq::SearchIndexes(collection), tx);
            if let Some(CatalogAnswer::SearchIndexes(all)) = self.ask(0, ask, until) {
                return Ok(all);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn embed_catalog(
        &mut self,
        tenant: u32,
    ) -> Result<teseladb_wire::commands::search_indexes::EmbedCatalog, CommandError> {
        // Core 0 builds it from its copy of Group 0's catalog of models (026 FR-017, FR-030).
        let until = self.until();
        loop {
            let ask = |tx| NodeMsg::Catalog(CatalogReq::EmbedCatalog(tenant), tx);
            if let Some(CatalogAnswer::EmbedCatalog(catalog)) = self.ask(0, ask, until) {
                return Ok(*catalog);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn embed_query(
        &mut self,
        ask: &teseladb_wire::commands::QueryToEmbed<'_>,
    ) -> Result<teseladb_wire::commands::EmbeddedQuery, CommandError> {
        // Embedded here, on the core that coordinates the query, or taken from its cache (026
        // FR-039, FR-040); the catalog of models is read only when the cache misses. On a miss, a tenant that owes
        // the tokens of its `embedTokensPerSecond` is refused, and the tokens of a query embedded here count (FR-071).
        let tenant = ask.tenant;
        let rate =
            self.routes().tenants().get(&tenant).map_or(0, |s| s.limits.embed_tokens_per_second);
        // Only a tenant with the limit pays for the copy of the routes the check reads.
        let routes = (rate > 0).then(|| self.routes().clone());
        let admit = || {
            let Some(routes) = &routes else { return Ok(()) };
            let limiter = routes.limiter();
            limiter.embed_query(tenant, rate, limiter.now()).map_err(|_| {
                let name = routes.tenant_name(tenant).unwrap_or_else(|| tenant.to_string());
                crate::tenant_limits::embed_refusal(&name, rate)
            })
        };
        let embedded = if crate::embed_query::is_provided(ask) {
            // A model of the tenant's provider: its configuration names the key of the cache (FR-072).
            let view = self.embed_models()?;
            let rings = self.h.routes.provider_keys();
            let provider = view.providers.with_model(tenant, ask.field.catalog_name());
            if let Some(config) = provider {
                crate::embed_providers::take_for(self, rings.as_ref(), config)?;
            }
            let keys = rings.as_ref().map(|r| &r.keys);
            crate::embed_query::embed_provided(ask, provider, admit, |p, text| {
                crate::embed_provider::query(keys, p, text)
            })?
        } else {
            // A model of level 2 waits for the inference threads within the operation's deadline (FR-085).
            let deadline = self.max_until.unwrap_or_else(|| Instant::now() + self.deadline);
            crate::embed_query::embed_until(
                ask,
                || self.embed_models().map(|v| v.models),
                admit,
                deadline,
            )?
        };
        if rate > 0 && !embedded.cache_hit {
            let tokens = crate::embed_query::tokens_of(ask);
            let limiter = self.routes().limiter();
            limiter.embed_spend(tenant, rate, tokens, limiter.now());
        }
        Ok(embedded)
    }

    fn rerank(
        &mut self,
        tenant: u32,
        ask: &teseladb_exec::pipeline::rerank::RerankAsk<'_>,
    ) -> Result<Vec<f64>, CommandError> {
        self.rerank_pairs(tenant, ask)
    }

    fn rerank_provider(&mut self, tenant: u32, model: &str) -> Option<String> {
        let view = self.embed_models().ok()?;
        rerank_provider_of(&view.providers, tenant, model).map(|p| p.name.clone())
    }

    fn embed_documents(
        &mut self,
        tenant: u32,
        pins: &[teseladb_meta::indexes::SearchModelPin],
        apply: &mut teseladb_wire::commands::ApplyEmbedded<'_>,
    ) -> Result<(), CommandError> {
        // On the core that applies the versions, with this process's copies of the pinned models (026 FR-028), within
        // the tenant's limits of the embeddings (FR-071).
        let limits = self
            .routes()
            .tenants()
            .get(&tenant)
            .map(|s| (s.limits.embed_tokens_per_second, s.limits.max_passages_per_index));
        let budget = match limits {
            Some((rate, cap)) if rate > 0 || cap > 0 => Some(crate::search_builder::TenantBudget {
                limiter: self.routes().limiter(),
                tenant,
                rate,
                cap: (cap > 0).then_some(cap),
            }),
            _ => None,
        };
        crate::search_builder::with_embedder(budget, pins, apply)
    }

    fn derived_vectors(
        &mut self,
        span: (&[u8], &[u8]),
        index: u64,
        wanted: &[(Vec<u8>, Hlc)],
    ) -> Result<Vec<teseladb_search::vector_indexer::DerivedVectors>, CommandError> {
        // Read back by version from the leaders of the documents' ranges (026 FR-065).
        let rows = self.derived_rows(span, index, 0, wanted)?;
        Ok(rows.into_iter().filter_map(crate::embed_driver::vectors_of).collect())
    }

    fn derived_terms(
        &mut self,
        span: (&[u8], &[u8]),
        index: u64,
        wanted: &[(Vec<u8>, Hlc)],
    ) -> Result<Vec<teseladb_search::indexer::DerivedTerms>, CommandError> {
        // Read back by version from the leaders of the documents' ranges (026 FR-065, FR-095).
        let rows = self.derived_rows(span, index, 0, wanted)?;
        Ok(rows.into_iter().filter_map(crate::embed_driver::terms_of).collect())
    }

    fn sparse_query(
        &mut self,
        ask: &teseladb_wire::commands::QueryToEmbed<'_>,
    ) -> Result<Vec<(String, f32)>, CommandError> {
        // On the core that coordinates the query, from this node's copy of the model file: no model runs (026
        // FR-095).
        let models = self.embed_models()?.models;
        crate::embed_query::sparse_terms(&models, ask)
    }

    fn passage_cap(&mut self, tenant: u32) -> Option<u64> {
        let cap =
            self.routes().tenants().get(&tenant).map_or(0, |s| s.limits.max_passages_per_index);
        (cap > 0).then_some(cap)
    }

    fn embed_models(
        &mut self,
    ) -> Result<teseladb_wire::commands::embedding_models::EmbedModelsView, CommandError> {
        let until = self.until();
        loop {
            let ask = |tx| NodeMsg::Catalog(CatalogReq::EmbedModels, tx);
            if let Some(CatalogAnswer::EmbedModels(view)) = self.ask(0, ask, until) {
                return Ok(*view);
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn embed_model_change(
        &mut self,
        cmd: Group0Command,
    ) -> Result<Result<(), teseladb_meta::embedding_models::ModelError>, CommandError> {
        match self.group0_change(CatalogReq::Security(cmd))? {
            Ok(_) => Ok(Ok(())),
            Err(Group0Error::EmbeddingModel(e)) => Ok(Err(e)),
            Err(other) => Err(CommandError::new(
                teseladb_wire::error::INTERNAL_ERROR,
                format!("Group 0 refused the change of the catalog of models: {other:?}"),
            )),
        }
    }

    fn embed_provider_change(
        &mut self,
        cmd: Group0Command,
    ) -> Result<Result<(), Group0Error>, CommandError> {
        Ok(self.group0_change(CatalogReq::Security(cmd))?.map(drop))
    }

    fn seal_provider_key(
        &mut self,
        tenant: u32,
        provider: &str,
        key: teseladb_meta::embedding_providers::KeyUse,
        plain: &[u8],
    ) -> Result<teseladb_meta::embedding_providers::SealedSecret, CommandError> {
        let rings = self.h.routes.provider_keys();
        crate::embed_providers::seal(self, rings.as_ref(), (tenant, provider, key), plain)
    }

    fn embed_copy_put(
        &mut self,
        sha: &[u8; 32],
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CommandError> {
        crate::embed_models::put_part(self.h.data_dir.as_deref(), self.h.node.0, sha, offset, bytes)
            .map_err(|e| CommandError::new(teseladb_wire::error::INTERNAL_ERROR, e))
    }

    fn embed_copy_check(
        &mut self,
        sha: &[u8; 32],
        total: u64,
    ) -> Result<Result<teseladb_meta::embedding_models::ModelEntry, String>, CommandError> {
        Ok(crate::embed_models::check_part(self.h.data_dir.as_deref(), self.h.node.0, sha, total))
    }

    fn release_index_reads(&mut self) {
        self.release_pins();
    }

    fn index_write(&mut self, cmd: IndexCommand) -> Result<(), CommandError> {
        // The change waits until no operation that read the indexes before it runs: this one
        // writes nothing more with what it read (an index build names its own indexes).
        self.release_pins();
        match self.group0_change(CatalogReq::Index(cmd))? {
            Ok(_) => Ok(()),
            Err(Group0Error::NamespaceNotFound) => {
                Err(CommandError::new(NAMESPACE_NOT_FOUND, "ns does not exist"))
            }
            Err(Group0Error::IndexNotFound) => {
                Err(CommandError::new(INDEX_NOT_FOUND, "index not found"))
            }
            // Another request created an index of that name first: the command looks again at
            // the indexes it finds (F020).
            Err(Group0Error::IndexExists) => Err(CommandError::new(
                teseladb_wire::error::INDEX_ALREADY_EXISTS,
                teseladb_wire::commands::indexes::INDEX_EXISTS_MESSAGE,
            )),
            Err(e) => Err(CommandError::new(INTERNAL_ERROR, format!("{e:?}"))),
        }
    }

    fn config_documents(
        &mut self,
        coll: &str,
    ) -> Result<Vec<teseladb_bson::Document>, CommandError> {
        let until = self.until();
        loop {
            let req = CatalogReq::Config(coll.to_owned());
            if let Some(CatalogAnswer::Documents(docs)) =
                self.ask(0, |tx| NodeMsg::Catalog(req, tx), until)
            {
                let raw = docs.iter().map(|b| teseladb_bson::RawDoc::from_bytes(b));
                return raw
                    .map(|d| d.map(teseladb_bson::Document::from).map_err(Into::into))
                    .collect();
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn config_settings_write(
        &mut self,
        writes: Vec<teseladb_wire::commands::config_settings::SettingsWrite>,
    ) -> Result<bool, CommandError> {
        let changes =
            writes.iter().map(crate::config_db::setting_change).collect::<Result<_, _>>()?;
        match self.group0_change(CatalogReq::SetSettings(changes))? {
            Ok(_) => Ok(true),
            Err(Group0Error::SettingConflict) => Ok(false),
            Err(e) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the change: {e:?}")))
            }
        }
    }

    fn group0_settings(
        &mut self,
        prefix: &[u8],
    ) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, CommandError> {
        // Core 0 publishes its copy before it answers any change of it (H-017).
        if let Some(all) = self.h.routes.settings() {
            return Ok(all
                .range(prefix.to_vec()..)
                .take_while(|(k, _)| k.starts_with(prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect());
        }
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Settings(all)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Settings, tx), until)
            {
                return Ok(all.into_iter().filter(|(k, _)| k.starts_with(prefix)).collect());
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn route_entries(&mut self) -> Result<Vec<teseladb_router::table::RouteEntry>, CommandError> {
        // A node that is starting fills its routing table after it is ready: the commands that
        // report it (shards, chunks, `getShardVersion`) wait until it holds the whole data space,
        // as `voters` waits for a span's, instead of answering with a part of the cluster.
        let until = self.until();
        loop {
            let entries = self.h.routes.entries();
            if span::fewest_voters(&entries, &DATA_START, &DATA_END).is_some() {
                return Ok(entries);
            }
            if Instant::now() >= until {
                return Err(self.range_timeout());
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn doc_count(&mut self, tenant: u32, collection: u32) -> Result<Option<u64>, CommandError> {
        // At the command's mark, with a read preference or inside a transaction, the documents
        // are read as before; otherwise each range of the collection answers from its leader's
        // counts (007 FR-039), and one that is estimated sends the count back to the read.
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        if self.read_mark.is_some() || !primary || self.released_number(collection) {
            return Ok(None);
        }
        let docs = teseladb_keys::space::KeyBuilder::index_prefix(tenant, collection, 0);
        let start = docs.as_bytes().to_vec();
        let end = teseladb_keys::space::KeyBuilder::index_prefix(tenant, collection, 1);
        let end = end.as_bytes().to_vec();
        // A range that holds intents of a transaction that answered and is not resolved yet
        // counts its documents short of them: the documents are read, which sees each intent
        // by its transaction's record (007 FR-039).
        if self.unresolved_over(&start, &end) {
            return Ok(None);
        }
        if let Some(n) = self.count_outside((tenant, collection), (&start, &end)) {
            return Ok(Some(n));
        }
        if let Some(n) = self.doc_count_together((tenant, collection), (&start, &end)) {
            return Ok(Some(n));
        }
        let mut total = 0u64;
        let mut from = start;
        let spanned = self.h.routes.spanned_counts();
        while from < end {
            let req = |e: &RouteEntry, _| RemoteReq::DocCount {
                tenant,
                collection,
                span: crate::routes::count_span(spanned, e),
            };
            match self.data(&from, true, req)? {
                (e, RemoteReply::DocCount { n: Some(n) }) => {
                    total = total.saturating_add(n);
                    if e.end.is_empty() || e.end >= end {
                        break;
                    }
                    from = e.end;
                }
                (_, RemoteReply::DocCount { n: None }) => return Ok(None),
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a count came with something else",
                    ));
                }
            }
        }
        Ok(Some(total))
    }

    fn doc_tally(
        &mut self,
        (tenant, collection): (u32, u32),
        (start, end): (&[u8], &[u8]),
    ) -> Result<Option<(u64, u64, u64)>, CommandError> {
        // As `doc_count`: at the latest mark on the leaders, each range of the span from its
        // leader's counts and their bytes (007 FR-039). A range that cannot say, or a node of the
        // version before that does not read the request, sends `collStats` to the documents.
        let primary = self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary);
        if self.read_mark.is_some()
            || !primary
            || self.unresolved_over(start, end)
            || self.released_number(collection)
        {
            return Ok(None);
        }
        let mut total = (0u64, 0u64, 0u64);
        let mut from = start.to_vec();
        let spanned = self.h.routes.spanned_counts();
        while from.as_slice() < end {
            let req = |e: &RouteEntry, _| RemoteReq::DocTally {
                tenant,
                collection,
                span: crate::routes::count_span(spanned, e),
            };
            let Ok((e, RemoteReply::DocTally { t: Some((n, bytes, keys)) })) =
                self.data(&from, true, req)
            else {
                return Ok(None);
            };
            total = (total.0 + n, total.1 + bytes, total.2 + keys);
            if e.end.is_empty() || e.end.as_slice() >= end {
                break;
            }
            from = e.end;
        }
        TALLIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(total))
    }

    fn range_live_bytes(&mut self, e: &RouteEntry) -> Result<u64, CommandError> {
        // Asked of the range that holds its first key, which answers from its state machine.
        match self.data(&e.start, true, |_, _| RemoteReq::Live)?.1 {
            RemoteReply::Live { bytes } => Ok(bytes),
            _ => Err(CommandError::new(INTERNAL_ERROR, "a range's size came with something else")),
        }
    }

    fn range_order(
        &mut self,
        cmd: teseladb_meta::command::Group0Command,
    ) -> Result<(), CommandError> {
        match self.group0_change(CatalogReq::Security(cmd))? {
            Ok(_) => Ok(()),
            Err(e) => Err(CommandError::new(
                teseladb_wire::error::CONFLICTING_OPERATION_IN_PROGRESS,
                format!("Group 0 refused the change of the ranges: {e:?}"),
            )),
        }
    }

    fn group0_settings_write(
        &mut self,
        changes: Vec<teseladb_meta::command::SettingChange>,
    ) -> Result<bool, CommandError> {
        match self.group0_change(CatalogReq::SetSettings(changes))? {
            Ok(_) => Ok(true),
            Err(Group0Error::SettingConflict) => Ok(false),
            Err(e) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the change: {e:?}")))
            }
        }
    }

    fn request_shutdown(&mut self) -> Result<(), CommandError> {
        self.h.shutdown.store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    /// Every core of the node compacts its LSM at once; the bytes they freed, added up, once all
    /// answered (DV-017, H-054). It waits for them however long they take: the deadline of a
    /// request does not bound a compaction of everything, only the order's `maxTimeMS` and the
    /// node stopping do (007 FR-018).
    fn compact(&mut self) -> Result<u64, CommandError> {
        let waits: Vec<Receiver<u64>> = self
            .cores
            .iter()
            .filter_map(|core| {
                let (tx, rx) = mpsc::channel();
                core.send(CoreInput::App(NodeMsg::Compact(tx))).ok().map(|()| rx)
            })
            .collect();
        let mut freed = 0u64;
        for rx in waits {
            freed = freed.saturating_add(self.compacted(&rx)?);
        }
        Ok(freed)
    }

    /// Every core of the node answers what its LSM no longer uses; their sum (DV-017).
    fn compact_estimate(&mut self) -> Result<u64, CommandError> {
        let waits: Vec<Receiver<u64>> = self
            .cores
            .iter()
            .filter_map(|core| {
                let (tx, rx) = mpsc::channel();
                core.send(CoreInput::App(NodeMsg::CompactEstimate(tx))).ok().map(|()| rx)
            })
            .collect();
        let mut bytes = 0u64;
        for rx in waits {
            bytes = bytes.saturating_add(self.compacted(&rx)?);
        }
        Ok(bytes)
    }

    fn cluster_parameters(&mut self) -> Result<BTreeMap<String, Vec<u8>>, CommandError> {
        // Core 0 publishes its copy before it answers any change of it (H-017): every
        // `aggregate` reads the presentation from here, without a message to core 0.
        if let Some(all) = self.h.routes.settings() {
            return Ok(parameters_of(&all));
        }
        let until = self.until();
        loop {
            if let Some(CatalogAnswer::Settings(all)) =
                self.ask(0, |tx| NodeMsg::Catalog(CatalogReq::Settings, tx), until)
            {
                return Ok(parameters_of(&all));
            }
            if Instant::now() >= until {
                return Err(catalog_gave_up(self.max_until, false));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn write_gate(
        &mut self,
    ) -> Result<teseladb_wire::commands::write_block::WriteGate, CommandError> {
        Ok(self.h.routes.gate())
    }

    fn gate_everywhere(
        &mut self,
        want: teseladb_wire::commands::write_block::WriteGate,
    ) -> Result<bool, CommandError> {
        let until = self.until();
        Ok(self.ask(0, |tx| NodeMsg::GateEverywhere(want, tx), until) == Some(true))
    }

    fn fcv_limit(&mut self) -> Result<Option<String>, CommandError> {
        Ok(self.h.routes.fcv_limit())
    }

    fn wait_column_pieces_rewritten(&mut self) -> Result<(), CommandError> {
        let until = self.until();
        loop {
            let left = self.h.routes.piece_holders();
            if left == 0 {
                return Ok(());
            }
            if Instant::now() >= until {
                let msg = format!(
                    "{left} node(s) still hold data files with column pieces that the version before does not read; their compactions write them again without them: run setFeatureCompatibilityVersion again"
                );
                return Err(CommandError::new(
                    teseladb_wire::error::CONFLICTING_OPERATION_IN_PROGRESS,
                    msg,
                ));
            }
            wait::sleep(RETRY_PAUSE);
        }
    }

    fn ordered_ids(&mut self) -> Result<bool, CommandError> {
        Ok(self.h.routes.ordered_ids())
    }

    fn archive_state(&mut self, collection: u32) -> Option<teseladb_meta::archive::ArchiveState> {
        self.catalog().ok()?.archive_of(collection).cloned()
    }

    fn archive_status(&mut self) -> Option<teseladb_bson::Document> {
        // With the node's cache of the files' footers and page indexes the SQL scans read (025 FR-067).
        self.h.routes.archive_files().map(|files| {
            crate::archive_metrics::document().with("footerCache", files.footer_cache_document())
        })
    }

    fn sql_schema(&mut self, collection: u32) -> Option<teseladb_meta::catalog::SqlSchemaEntry> {
        self.catalog().ok()?.sql_schema(collection).cloned()
    }

    fn sql_run(
        &mut self,
        mut job: teseladb_wire::commands::sql::SqlJob,
    ) -> Result<teseladb_wire::commands::sql::SqlAnswer, CommandError> {
        let placement = crate::sql_dist::placement(self, &job)?;
        searches_at(&mut job, placement.mark());
        let node = {
            let s = teseladb_wire::commands::lock(&self.h.sessions);
            crate::sql::statement::NodeSql::of(&s.spill, s.params.operation_memory)
        };
        crate::sql::statement::run(job, self.max_until, (placement, node), self.sql_port)
    }

    fn sql_open(
        &mut self,
        mut job: teseladb_wire::commands::sql::SqlJob,
    ) -> Result<teseladb_wire::commands::sql::SqlOpened, CommandError> {
        let placement = crate::sql_dist::placement(self, &job)?;
        searches_at(&mut job, placement.mark());
        let node = {
            let s = teseladb_wire::commands::lock(&self.h.sessions);
            crate::sql::statement::NodeSql::of(&s.spill, s.params.operation_memory)
        };
        // The statement's own backend asks the ranges' GC thresholds from its thread at each ask of its cursor.
        let horizon = crate::sql::horizon::Horizon::new(
            ServerBackend::new(self.h.clone(), self.random()),
            placement.mark(),
            placement.range_keys(),
        );
        crate::sql::statement::open(job, self.max_until, placement, (node, horizon), self.sql_port)
    }

    fn sql_more(
        &mut self,
        rows: &teseladb_wire::commands::sql::SqlRows,
        want: teseladb_wire::commands::sql::SqlWant,
        limits: teseladb_wire::commands::sql::SqlLimits,
    ) -> Result<teseladb_wire::commands::sql::SqlPart, CommandError> {
        // The deadline of the command that asks: a `getMore`'s, or the tenant's `maxTimeMS` (007 FR-036).
        let time_left = limits
            .time_left
            .or_else(|| self.max_until.map(|m| m.saturating_duration_since(Instant::now())));
        rows.more(want, teseladb_wire::commands::sql::SqlLimits { time_left, ..limits })
    }

    fn sql_frames(&mut self) -> bool {
        self.h.routes.sql_frames()
    }

    fn sql_ready(&mut self) -> bool {
        self.h.routes.sql_frames() && self.h.routes.stage_chains()
    }

    fn sql_status(&mut self) -> Option<teseladb_bson::Document> {
        Some(crate::sql::metrics::status())
    }

    fn sql_shares_changed(&mut self, params: &teseladb_wire::commands::server_params::SqlParams) {
        crate::sql::driver::apply_shares(params);
    }

    fn sql_place(
        &mut self,
        params: &teseladb_wire::commands::server_params::SqlParams,
    ) -> Result<Option<teseladb_wire::commands::sql::SqlPlace>, CommandError> {
        // A thread that is not the engine's (a command-line tool, a unit test) has no queue to wait in.
        if !teseladb_io::engine::wait::in_engine_thread() {
            return Ok(None);
        }
        let limit = crate::sql::admission::limit_of(params);
        let permit = crate::sql::admission::acquire(limit, self.max_until)
            .map_err(|e| teseladb_wire::commands::sql::command_error(&e))?;
        Ok(Some(Box::new(permit)))
    }

    fn propose_sql_schema(
        &mut self,
        collection: u32,
        expected_version: u64,
        schema: Option<teseladb_meta::sql_schema::SqlSchemaRecord>,
        request: u64,
    ) -> Result<(), CommandError> {
        // The same request on every node (a fixed origin and the proposal's digest): statements of several nodes
        // that compute the record at once propose one change, which Group 0 applies once.
        let req = RequestId { origin: NodeId(0), id: request };
        let cmd = CatalogCommand::SetSqlSchema { collection, expected_version, schema };
        match self.group0_change(CatalogReq::WriteOnce { req, cmd }) {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(Group0Error::NotEveryNodeRunsIt)) => Err(CommandError::new(
                teseladb_wire::error::COMMAND_NOT_SUPPORTED,
                "a node of the cluster does not read the SQL schema records yet",
            )),
            Ok(Err(e)) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the schema: {e:?}")))
            }
            // The statement waited for Group 0 as long as it may: the error of its time.
            Err(e)
                if [NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT, NOT_WRITABLE_PRIMARY]
                    .contains(&e.code) =>
            {
                Err(CommandError::new(
                    MAX_TIME_MS_EXPIRED,
                    "the SQL schema was not applied in time",
                ))
            }
            Err(e) => Err(e),
        }
    }

    fn sql_reader(&mut self) -> Option<Box<dyn teseladb_wire::commands::sql::scan::TableRead>> {
        // A backend of the statement's own, for the engine thread it runs in on this shard, as a fold on a reactor
        // has: it reads at the command's mark and ends at its deadline.
        let seed = self.random();
        let mut reader = ServerBackend::new(self.h.clone(), seed);
        reader.read_mark = self.read_mark;
        reader.max_until = self.max_until;
        Some(Box::new(teseladb_wire::commands::sql::scan::BackendRead(reader)))
    }

    fn sql_passage_models(&mut self) -> Option<Box<dyn teseladb_sql::table_chunks::PassageModels>> {
        // The catalog of models is read from core 0 at the statement's first `chunks()`, with a backend of the
        // statement's own and the command's deadline (026 FR-057).
        let mut catalog = ServerBackend::new(self.h.clone(), self.random());
        catalog.max_until = self.max_until;
        Some(Box::new(crate::sql_passages::NodePassages::new(Box::new(move || {
            let models = catalog.embed_models().map(|v| v.models);
            catalog.end_operation();
            models
        }))))
    }

    fn sql_embedder(
        &mut self,
        tenant: u32,
        database: &str,
        privileges: Option<Vec<teseladb_auth::privileges::Privilege>>,
    ) -> Option<Box<dyn teseladb_sql::embed::SqlEmbedder>> {
        // The catalog of models is read from core 0 at the statement's first `embed()`, with a backend of the
        // statement's own made then and the command's deadline, so that a statement without the function pays for
        // none; the tenant's account reads the node's routes (026 FR-056, FR-071).
        let (h, seed, max_until) = (self.h.clone(), self.random(), self.max_until);
        // `rerank()` of the statement scores through a backend of its own too (026 FR-087).
        let rerank_privileges = privileges.clone();
        let caller = crate::sql_embed::Caller { tenant, database: database.to_owned(), privileges };
        let account = crate::sql_embed::TenantAccount::new(self.routes().clone(), tenant);
        let (h2, seed2) = (h.clone(), seed.wrapping_add(1));
        // The tenant's providers, for a provider's model: a backend of their own, made at the first one.
        let providers = crate::sql_embed::NodeProviders::new(
            tenant,
            Box::new(move || {
                let mut b = ServerBackend::new(h2.clone(), seed2);
                b.max_until = max_until;
                b
            }),
        );
        let (h3, seed3) = (h.clone(), seed.wrapping_add(2));
        let embedder = crate::sql_embed::NodeEmbedder::new(
            Box::new(move || {
                let mut catalog = ServerBackend::new(h.clone(), seed);
                catalog.max_until = max_until;
                let models = catalog.embed_models().map(|v| v.models);
                catalog.end_operation();
                models
            }),
            Box::new(account),
            caller,
            Box::new(providers),
        )
        .with_deadline(max_until);
        Some(Box::new(crate::sql_rerank::NodeReranking::new(
            Box::new(embedder),
            Box::new(move || {
                let mut b = ServerBackend::new(h3.clone(), seed3);
                b.max_until = max_until;
                b
            }),
            tenant,
            database.to_owned(),
            rerank_privileges,
        )))
    }

    fn sql_searcher(&mut self) -> Option<Box<dyn teseladb_sql::table_search::TableSearcher>> {
        // As the reader: a backend of the statement's own, at the command's mark until the node chooses the
        // statement's (`sql_run`), with its deadline, over the node's search indexes (026 FR-054, FR-055).
        let seed = self.random();
        let mut searcher = ServerBackend::new(self.h.clone(), seed);
        searcher.read_mark = self.read_mark;
        searcher.max_until = self.max_until;
        let shared = Arc::clone(&self.h.sessions);
        Some(Box::new(teseladb_wire::commands::sql::search::SqlSearch::new(searcher, shared)))
    }

    fn scan_columns(
        &mut self,
        span: (&[u8], &[u8]),
        examine: usize,
        concern: ReadConcern,
        filter: (
            &mut teseladb_wire::commands::Keep<'_>,
            &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
        ),
        want: &Arc<[String]>,
    ) -> Result<Option<teseladb_wire::commands::sql::scan::Part>, CommandError> {
        // The published views serve a read at the latest mark on the leaders, as `scan_matching`'s,
        // and a SQL fragment's read at its statement's mark when they applied it: its column
        // blocks come whole under its filter, past the blocks the filter's zone maps rule out (025
        // FR-023, FR-052).
        let at = self.view_mark();
        let outside = at.is_some()
            || (self.read_mark.is_none()
                && self.read_pref.as_ref().is_none_or(|p| p.mode == Mode::Primary));
        if !outside || span.0 >= span.1 {
            return Ok(None);
        }
        // A collection with released windows (025 FR-064): its column blocks hold the local copies of released
        // documents and none of the files' rows, so its parts are read as documents, through the union of
        // `scan_matching`.
        if self.released_for(span.0)?.is_some() {
            return Ok(None);
        }
        let ask = (concern, at);
        let read = self.scan_pieces_outside(span, examine, ask, filter, Arc::clone(want));
        // A part at a statement's mark that a view served counts as the document parts do
        // (`view_reads_at_mark`): a fragment that reads columns is served by the views too.
        if at.is_some() && read.is_some() {
            VIEW_READS_AT_MARK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(read.map(crate::sql::scan::part_of))
    }

    fn archive_bytes(&mut self, tenant: u32) -> u64 {
        self.catalog().map_or(0, |c| c.archive_bytes(tenant))
    }

    fn archive_ready(&mut self) -> bool {
        self.h.routes.archive_ready()
    }

    fn archive_keys_unshared(&mut self) -> Option<String> {
        // The cluster's view (every node's versions record: some node encrypts at rest and some
        // node has no PKI), and this node's own, which holds before its record is published.
        let here = self.h.routes.archive_files().is_some_and(|f| f.keys_unshared());
        (here || self.h.routes.archive_unshared()).then(|| crate::archive_keys::UNSHARED.to_owned())
    }

    fn archive_rotate_key(&mut self) -> Result<u16, CommandError> {
        let Some(files) = self.h.routes.archive_files() else {
            return Err(CommandError::new(
                teseladb_wire::error::ILLEGAL_OPERATION,
                "this node has no archive (--archive-url) to rotate the key of",
            ));
        };
        let c = files.config();
        crate::archive_keys::rotate(self, (c.encryption.as_ref(), c.shared.as_ref()), &c.keys)
    }

    fn non_voting_hosts(&mut self) -> Result<Vec<String>, CommandError> {
        let nodes = self.h.routes.non_voting();
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let shards = self.config_documents(teseladb_wire::commands::config_db::SHARDS)?;
        Ok(crate::node_voting::hosts_of(&shards, &nodes))
    }

    fn set_host_voting(&mut self, host: &str, voting: bool) -> Result<(), CommandError> {
        let shards = self.config_documents(teseladb_wire::commands::config_db::SHARDS)?;
        let Some(node) = crate::node_voting::node_of(&shards, host) else {
            return Err(CommandError::new(
                teseladb_wire::error::INVALID_OPTIONS,
                format!("{host} is not a node of the cluster"),
            ));
        };
        match self.group0_change(CatalogReq::SetNodeVoting { node, voting })? {
            Ok(_) => Ok(()),
            Err(teseladb_meta::group0::Group0Error::NotEveryNodeRunsIt) => Err(CommandError::new(
                teseladb_wire::error::ILLEGAL_OPERATION,
                "a non-voting node needs every node of the cluster on this version",
            )),
            Err(e) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the change: {e:?}")))
            }
        }
    }

    fn tenant_state(&mut self, tenant: u32) -> Option<teseladb_meta::tenants::TenantState> {
        self.h.routes.tenants().get(&tenant).cloned()
    }

    fn tenant_begin(
        &mut self,
        tenant: u32,
        user: &teseladb_auth::users::UserName,
        bytes: u64,
        grows: bool,
    ) -> Result<Option<u64>, CommandError> {
        let routes = self.h.routes.clone();
        let mut read = || crate::tenant_limits::storage_of(self, tenant).ok();
        crate::tenant_limits::begin(&routes, tenant, user, (bytes, grows), &mut read)
    }

    fn tenant_end(&mut self, tenant: u32) {
        self.h.routes.limiter().end(tenant);
    }

    fn tenant_name(&mut self, tenant: u32) -> Option<String> {
        self.h.routes.tenant_name(tenant)
    }

    fn set_cluster_parameter(&mut self, name: &str, value: Vec<u8>) -> Result<(), CommandError> {
        let key = [PARAMETER_PREFIX, name.as_bytes()].concat();
        let req = CatalogReq::SetSetting { key, value };
        self.catalog_change(req).map(|_| ())
    }

    fn set_read_preference(&mut self, pref: Option<ReadPreference>) {
        self.read_pref = pref;
        self.selection = None;
    }

    fn set_linearizable_on_chosen(&mut self, on: bool) {
        self.linearizable_on_chosen = on;
    }

    fn set_read_mark(&mut self, at: Option<teseladb_txn::causal::ReadMark>) {
        // A mark the node fixed itself (no reply gives it and it has no window of uncertainty:
        // a command's over several ranges, which its cursor keeps for its `getMore`s, 005 FR-044)
        // is read from the views that applied it; the next command's mark ends it.
        self.fixed_mark = at.is_some_and(|m| !m.learned && m.uncertain_to.is_none());
        self.own_mark = false;
        self.read_mark = at;
    }

    fn read_mark(&self) -> Option<teseladb_txn::causal::ReadMark> {
        self.read_mark
    }

    fn fix_read_mark(&mut self, spans: &[(Vec<u8>, Vec<u8>)], concern: ReadConcern) {
        self.fix_command_mark(spans, concern);
    }

    fn set_fixes_marks(&mut self, on: bool) {
        self.fixes_marks = on;
    }

    fn set_deadline(&mut self, at_ms: Option<u64>) {
        self.max_until = at_ms.map(|at| {
            let left = at.saturating_sub(self.now_micros() / 1000);
            Instant::now() + Duration::from_millis(left)
        });
    }

    fn now_ms(&self) -> u64 {
        self.h.clock.0.peek().physical
    }

    fn wall_ms(&self) -> u64 {
        crate::clock::wall_ms()
    }

    fn cluster_mark(&self) -> Hlc {
        self.h.clock.0.peek().max(self.committed)
    }

    fn observe_mark(&mut self, mark: Hlc) {
        self.h.clock.0.update(mark);
    }

    fn last_commit(&self) -> Option<Hlc> {
        Some(self.committed).filter(|c| *c > Hlc { physical: 0, logical: 0 })
    }

    fn now_micros(&self) -> u64 {
        u64::try_from(process_start().elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn authorization_lease(&self) -> bool {
        self.h.auth.valid()
    }

    fn random(&mut self) -> u64 {
        // xorshift64*.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn node(&self) -> u64 {
        self.h.node.0
    }

    fn principal(
        &mut self,
        kind: Principal,
        db: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        let req = CatalogReq::Principal { kind, db: db.to_owned(), name: name.to_owned() };
        Ok(self.principal_read(req)?.into_iter().next())
    }

    fn principal_by_id(
        &mut self,
        kind: Principal,
        id: &[u8],
    ) -> Result<Option<Vec<u8>>, CommandError> {
        let req = CatalogReq::PrincipalById { kind, id: id.to_vec() };
        Ok(self.principal_read(req)?.into_iter().next())
    }

    fn principals(
        &mut self,
        kind: Principal,
        db: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, CommandError> {
        self.principal_read(CatalogReq::Principals { kind, db: db.map(str::to_owned) })
    }

    fn security_write(
        &mut self,
        ops: Vec<SecurityOp>,
    ) -> Result<Result<(), SecurityError>, CommandError> {
        // A change that takes privileges away waits for the fence, which this operation's own
        // reads of the indexes would hold back; it writes no document after it.
        self.release_pins();
        // Idempotent, so that a retry after a lost answer gets the first result instead of
        // failing on the change it made.
        let req = RequestId { origin: NodeId(self.h.node.0), id: self.random() };
        let cmd = Group0Command::Idempotent { req, cmd: Box::new(Group0Command::Security(ops)) };
        match self.group0_change(CatalogReq::Security(cmd))? {
            Ok(_) => Ok(Ok(())),
            Err(Group0Error::PrincipalExists(p)) => Ok(Err(SecurityError::Exists(p))),
            Err(Group0Error::PrincipalNotFound(p)) => Ok(Err(SecurityError::NotFound(p))),
            Err(Group0Error::SecurityConflict) => Ok(Err(SecurityError::Conflict)),
            Err(e) => {
                Err(CommandError::new(INTERNAL_ERROR, format!("Group 0 refused the change: {e:?}")))
            }
        }
    }

    fn kerberos_keys(&self) -> Vec<teseladb_auth::kerberos::ServiceKey> {
        self.diag.as_ref().map(|d| d.kerberos().to_vec()).unwrap_or_default()
    }

    fn oidc_providers(&self) -> teseladb_auth::oidc::Providers {
        self.oidc().map(|o| o.providers.clone()).unwrap_or_default()
    }

    fn oidc_keys(
        &mut self,
        issuer: &str,
        refresh: bool,
    ) -> Result<teseladb_auth::oidc::KeySet, CommandError> {
        let failed = |m: &str| CommandError::new(teseladb_wire::error::OPERATION_FAILED, m);
        let (own, diag) = (self.oidc.clone(), self.diag.clone());
        let Some(oidc) = own.as_deref().or_else(|| diag.as_ref().and_then(|d| d.oidc())) else {
            return Err(failed("no identity provider"));
        };
        oidc.keys(issuer, refresh).map_err(|e| {
            let attr = teseladb_bson::Document::new().with("issuer", issuer).with("error", e);
            self.log_warning(7070200, "Failed to load JWKS", &attr);
            failed("Failed to load JWKS")
        })
    }

    fn aws_sts_url(&self) -> String {
        let configured = self.diag.as_ref().and_then(|d| d.sts()).map(|s| s.url.clone());
        configured.unwrap_or_else(|| teseladb_auth::aws::DEFAULT_STS_URL.to_owned())
    }

    fn aws_sts(
        &mut self,
        req: &teseladb_auth::aws::StsRequest,
    ) -> Result<(u16, Vec<u8>), CommandError> {
        let unreachable = |m: &str| CommandError::new(teseladb_wire::error::OPERATION_FAILED, m);
        let Some(sts) = self.diag.as_ref().and_then(|d| d.sts()).cloned() else {
            return Err(unreachable("no STS"));
        };
        sts.send(req).map_err(|e| {
            // The reference server's log line when the STS does not answer (measured on 9.0.4).
            let attr =
                teseladb_bson::Document::new().with("awsSTSURL", sts.url.as_str()).with("error", e);
            self.log_warning(4690900, "Failed connecting to AWS STS", &attr);
            unreachable("Failed connecting to AWS STS")
        })
    }

    fn invalidate_user_cache(&mut self) {
        if let Some(ldap) = self.diag.as_ref().and_then(|d| d.ldap()) {
            ldap.invalidate();
        }
    }

    fn ldap_login(&mut self, user: &str, password: &[u8]) -> Result<LdapLogin, CommandError> {
        let Some(ldap) = self.diag.as_ref().and_then(|d| d.ldap()) else {
            return Ok(LdapLogin::Refused);
        };
        // The reference server answers `Authentication failed.` whatever the LDAP server did; the
        // reason goes to the log.
        ldap.login(user, password).or_else(|e| {
            self.log_warning(
                24055,
                "Failed to bind to LDAP",
                &teseladb_bson::Document::new().with("error", e),
            );
            Ok(LdapLogin::Refused)
        })
    }

    fn ldap_groups(
        &mut self,
        user: &str,
    ) -> Result<Option<Vec<teseladb_auth::users::RoleName>>, CommandError> {
        let Some(ldap) = self.diag.as_ref().and_then(|d| d.ldap()) else { return Ok(None) };
        // An LDAP server that does not answer fails the login, with the reason in the log.
        ldap.groups(user).map_err(|e| {
            self.log_warning(
                24055,
                "Failed to bind to LDAP",
                &teseladb_bson::Document::new().with("error", e),
            );
            CommandError::new(teseladb_wire::error::AUTHENTICATION_FAILED, "Authentication failed.")
        })
    }

    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), CommandError> {
        teseladb_sys::fill_random(out).map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("the system gave no random bytes: {e}"))
        })
    }

    fn log_slow_query(&mut self, attr: &teseladb_bson::Document) {
        let attr = attr
            .to_bytes()
            .ok()
            .and_then(|b| {
                teseladb_bson::RawDoc::from_bytes(&b).ok().map(teseladb_bson::extjson::to_relaxed)
            })
            .unwrap_or_default();
        let line = crate::log::Pending {
            id: teseladb_wire::commands::profile::SLOW_QUERY_ID,
            msg: "Slow query".to_owned(),
            attr,
        };
        crate::log::defer_at(crate::log::Level::Info, line);
    }

    fn log_warning(&mut self, id: i32, msg: &str, attr: &teseladb_bson::Document) {
        // A line that does not encode says so instead of its attributes.
        let attr = match attr.to_bytes() {
            Ok(b) => match teseladb_bson::RawDoc::from_bytes(&b) {
                Ok(raw) => teseladb_bson::extjson::to_relaxed(raw),
                Err(e) => e.to_string(),
            },
            Err(e) => e.to_string(),
        };
        crate::log::defer(crate::log::Pending { id, msg: msg.to_owned(), attr });
    }

    fn thread_cpu_nanos(&mut self) -> Option<u64> {
        // As the reference server 9.0.4, whose operation CPU timers exist on Linux alone: elsewhere
        // no operation reports `cpuNanos`, and none pays the system calls that read a thread's CPU
        // time (four per operation, H-013 of the native tests on macOS).
        if cfg!(target_os = "linux") { teseladb_sys::host::thread_cpu_nanos().ok() } else { None }
    }

    fn host_port(&mut self) -> String {
        self.diag.as_ref().map_or_else(|| ":0".to_owned(), |d| d.host_port().to_owned())
    }

    fn process(&mut self) -> teseladb_wire::commands::diagnostics::ProcessFacts {
        self.diag.as_ref().map(|d| d.facts()).unwrap_or_default()
    }

    fn rotate_certificates(&mut self, message: Option<&str>) -> Result<(), CommandError> {
        let Some(certs) = self.diag.as_ref().and_then(|d| d.certificates()) else {
            return Ok(());
        };
        certs
            .reload()
            .map_err(|e| CommandError::new(teseladb_wire::error::INVALID_SSL_CONFIGURATION, e))?;
        // The reference server's line, with the operator's note.
        let attr = match message {
            Some(m) => {
                let mut text = String::from("{\"message\":");
                crate::log::json_string(&mut text, m);
                text.push('}');
                text
            }
            None => String::from("{}"),
        };
        let line = crate::log::Pending { id: ROTATION_LOG_ID, msg: ROTATION_DONE.to_owned(), attr };
        crate::log::defer_at(crate::log::Level::Info, line);
        Ok(())
    }
}

/// The request of a range for its part `(start, end, documents still missing)` of a backward
/// read (H-003).
type PartRequest<'a> = dyn Fn(&RouteEntry, (Vec<u8>, Vec<u8>, u32)) -> RemoteReq + 'a;

/// The scan of `[start, end)` of at most `limit` documents in range `e`, from its last key down
/// if `backward` (H-003): on the leader, or, with a read preference other than `primary`
/// (`prefer`: the preference, this node and the nodes' tags), on its candidates in turn (007
/// FR-013).
pub(crate) fn scan_req(
    (pref, me, tags): &(Option<ReadPreference>, NodeId, Arc<crate::routes::NodeTags>),
    e: &RouteEntry,
    (start, end, limit): (Vec<u8>, Vec<u8>, u32),
    (concern, backward): (ReadConcern, bool),
) -> RemoteReq {
    // `primaryPreferred` reads the leader first, as `primary` (007 FR-013): `ServerBackend::data` sends it to the
    // followers ([`follower_scan_req`]) only once no leader is reachable.
    let Some(pref) =
        pref.as_ref().filter(|p| !matches!(p.mode, Mode::Primary | Mode::PrimaryPreferred))
    else {
        return RemoteReq::Scan { start, end, limit, concern, backward };
    };
    follower_scan_req((pref, *me, tags), e, (start, end, limit), backward)
}

/// The scan of `[start, end)` of at most `limit` documents in range `e`, from its last key down if `backward`, on the
/// candidates `pref` picks among its replicas (seen from node `me` with the nodes' tags), each at its closed mark or
/// as the leader (007 FR-013).
pub(crate) fn follower_scan_req(
    (pref, me, tags): (&ReadPreference, NodeId, &crate::routes::NodeTags),
    e: &RouteEntry,
    (start, end, limit): (Vec<u8>, Vec<u8>, u32),
    backward: bool,
) -> RemoteReq {
    let replicas = linearizable::replicas_of(e, me, tags);
    // Each candidate goes with whether the leader may serve the read, should it turn out to lead
    // the range: `secondary` never reads the primary, whatever the router knows of the leader.
    let leader_ok = pref.mode != Mode::Secondary;
    let nodes = candidates(pref, &replicas).into_iter().map(|n| (n, leader_ok)).collect();
    let max_stale_ms = pref.max_staleness_ms;
    RemoteReq::FollowerScan { start, end, limit, max_stale_ms, nodes, backward, at: None }
}

/// Counts in `stage` the time since `began` (012 FR-015).
fn stage_since(stage: Stage, began: Instant) {
    let nanos = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
    teseladb_stages::record(stage, nanos);
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod part_tests {
    use super::next_from;

    fn rows(keys: &[&[u8]]) -> Vec<(Vec<u8>, Vec<u8>)> {
        keys.iter().map(|k| (k.to_vec(), Vec::new())).collect()
    }

    /// A full part of a scan goes on past its last key, not at the range's end: a part smaller
    /// than the whole scan that took the range's end as where it stopped skipped the rest of the
    /// range (H-051 of the native tests: 27,190 documents read as lost in the sustained load).
    #[test]
    fn a_full_part_goes_on_past_its_last_key_and_a_short_one_at_the_end() {
        let end = b"\x02".to_vec();
        assert_eq!(next_from(end.clone(), &rows(&[b"\x01a", b"\x01b"]), 2), b"\x01b\x00".to_vec());
        assert_eq!(next_from(end.clone(), &rows(&[b"\x01a"]), 2), end);
        assert_eq!(next_from(end.clone(), &[], 2), end);
    }
}
