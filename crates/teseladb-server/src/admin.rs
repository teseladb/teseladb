//! `teseladb admin` (007 FR-020, contract `admin-cli.md`): the routes of the administration port
//! ([`route`], over [`AdminBackend`]), what a node answers on them ([`NodeAdmin`]) and the
//! command line that calls them ([`parse`], [`run`]). Answers are relaxed Extended JSON; `/metrics`
//! is Prometheus' text format and `/healthz` has no body.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use teseladb_io::engine::answer as mpsc;

use teseladb_auth::users::{EXTERNAL_DB, UserName};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::{CoreInput, CoreSender, CoreSenders};
use teseladb_meta::command::Group0Command;
use teseladb_meta::drain::DrainError;
use teseladb_rest::media::{self, Format};
use teseladb_tls::{CertifiedKey, ClientConfig, Trust};
use teseladb_types::{GroupId, NodeId};
use teseladb_x509::{Certificate, PrivateKey};

use crate::admin_http::{self, Caller, HttpRequest, HttpResponse, JSON, Method, PROMETHEUS};
use crate::admin_roles::Needs;
use crate::backup::Task;
use crate::cli::{TLS_CA_FILE, TLS_CERTIFICATE_KEY_FILE};
use crate::cluster_parameters;
use crate::data::{DataReply, DataReq};
use crate::enroll::Enroller;
use crate::logic::NodeMsg;
use crate::node_client::NodeClient;
use crate::node_handle::NodeHandle;

/// `GET`: 200 if the node serves, 503 if not; no body.
pub const HEALTHZ: &str = "/healthz";
/// `GET`: the node's metrics.
pub const METRICS: &str = "/metrics";
/// `GET`: the engine's sampled heap profile; `?rate=<bytes>` turns the sampling on (0: off).
pub const HEAP: &str = "/debug/heap";
/// `GET`: the report of each shard's allocator, its small pools by size and its page spans.
pub const MEMORY: &str = "/debug/memory";
/// `GET`: the nodes of the cluster.
pub const NODES: &str = "/admin/nodes";
/// `GET`: the ranges (`?table=db.schema.table` for those of a table).
pub const RANGES: &str = "/admin/ranges";
/// `POST /admin/ranges/<id>/split`, `/merge` and `/relocate?core=<n>`.
pub const RANGE: &str = "/admin/ranges/";
/// `GET` or `POST /admin/config/<parameter>`.
pub const CONFIG: &str = "/admin/config/";
/// `POST`: a node enrollment token (`?ttl=<seconds>`).
pub const TOKENS: &str = "/admin/tokens";
/// `POST`: a new key and certificate for the node, loaded without a restart (013 FR-006).
pub const CERT_ROTATE: &str = "/admin/certificates/rotate";
/// Last part of the path that splits a range.
pub const SPLIT: &str = "split";
/// Last part of the path that merges a range with its right neighbour.
pub const MERGE: &str = "merge";
/// Last part of the path that moves a range to another core (007 FR-011).
pub const RELOCATE: &str = "relocate";
/// `POST /admin/nodes/<id>/drain` and `/remove` (007 FR-015).
pub const NODE: &str = "/admin/nodes/";
/// Last part of the path that drains a node.
pub const DRAIN: &str = "drain";
/// Last part of the path that removes a node.
pub const REMOVE: &str = "remove";
/// How long a token lives without `--ttl`.
pub const DEFAULT_TTL: Duration = Duration::from_secs(3600);
/// How long a node's core may take to answer the port.
pub const CORE_WAIT: Duration = Duration::from_secs(5);
// The client waits for the longest handler: a core's answer and then a Group 0 change.
const _: () = assert!(
    admin_http::ANSWER_WAIT.as_secs() > CORE_WAIT.as_secs() + crate::node::ENROLL_WAIT.as_secs()
);

/// Why the port could not do what it was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminError {
    /// HTTP status.
    pub status: u16,
    /// What went wrong.
    pub message: String,
}

impl AdminError {
    /// A request that cannot be done as asked (400).
    pub fn bad(message: impl Into<String>) -> AdminError {
        AdminError { status: 400, message: message.into() }
    }

    /// Something the request names does not exist (404).
    pub fn not_found(message: impl Into<String>) -> AdminError {
        AdminError { status: 404, message: message.into() }
    }

    /// The node cannot do it now (503).
    pub fn unavailable(message: impl Into<String>) -> AdminError {
        AdminError { status: 503, message: message.into() }
    }
}

/// The answer of an administration route.
pub type Answer = Result<Document, AdminError>;

/// What a node does for the administration port.
pub trait AdminBackend: Send + Sync {
    /// Whether the node serves: the cluster exists and Group 0 has its addresses.
    fn healthy(&self) -> bool;
    /// The node's metrics in Prometheus' text format.
    fn metrics(&self) -> String;
    /// The engine's sampled heap profile (`/debug/heap`): with `rate`, the sampling turned on
    /// every `rate` bytes (0: off); without it, the live allocation sites of each shard. A
    /// backend without an engine has none.
    fn heap_profile(&self, _rate: Option<usize>) -> String {
        String::new()
    }
    /// The report of each shard's allocator (`/debug/memory`): what its pools and spans hold
    /// beyond the live objects. A backend without an engine has none.
    fn memory_report(&self) -> String {
        String::new()
    }
    /// `{nodes: [{_id, voter, learner, state}], group0Leader, self}`, `state` being `active`, `draining` or `removed`, and
    /// `self` the node that answers (whoever runs the node ties its address to its number with it, to drain it, 021
    /// FR-040).
    fn nodes(&self) -> Answer;
    /// `{ranges: [{_id, start, end, core, voters, leaderHint}]}`.
    fn ranges(&self) -> Answer;
    /// Asks Group 0 to split `range` where a split by size would cut it.
    fn split(&self, range: GroupId) -> Answer;
    /// Asks Group 0 to merge `range` with its right neighbour.
    fn merge(&self, range: GroupId) -> Answer;
    /// Asks Group 0 to move `range` to core `core` of every node (007 FR-011).
    fn relocate(&self, range: GroupId, core: u16) -> Answer;
    /// Drains node `node` (`true`) or removes it (007 FR-015).
    fn drain(&self, node: NodeId, drain: bool) -> Answer;
    /// `getClusterParameter: name`.
    fn parameter(&self, name: &str) -> Answer;
    /// `setClusterParameter: {name: value}`.
    /// Audited with `caller`, the port's user (`None`: a node of the cluster or without TLS).
    fn set_parameter(&self, name: &str, value: Document, caller: Option<&UserName>) -> Answer;
    /// A node enrollment token valid for `ttl` (013 FR-005): `{token}`.
    fn create_token(&self, ttl: Duration) -> Answer;
    /// A new node key and certificate of the cluster's CA, in use at once (013 FR-006).
    fn rotate_certificates(&self) -> Answer;
    /// Whether the role of SQL `role` has what `needs` asks; one that does not exist has nothing.
    fn allows(&self, role: &str, needs: Needs) -> Result<bool, AdminError>;
    /// A step of a backup or a restore (039 FR-006). The log names `caller`, the port's user (`None`: a node of the
    /// cluster or without TLS).
    fn backup(&self, op: crate::backup::Op, caller: Option<&UserName>) -> Answer;
    /// The ranges and the zone of a table (039, D-265). The log names `caller`, the port's user (`None`: a node of the
    /// cluster or without TLS).
    fn tables(&self, op: crate::admin_zones::TableOp, caller: Option<&UserName>) -> Answer;
    /// Reads or changes the catalog of the embedding models (026 FR-014, FR-101) for `caller`, whom the audit names.
    fn embedding_models(
        &self,
        request: crate::admin_models::ModelRequest<'_>,
        caller: Option<&UserName>,
    ) -> Answer;
    /// Reads or changes the embedding providers (026 FR-062, FR-101) for `caller`, whom the audit names.
    fn embedding_providers(
        &self,
        request: crate::admin_providers::ProviderRequest<'_>,
        caller: Option<&UserName>,
    ) -> Answer;
}

fn refused(status: u16, message: String) -> HttpResponse {
    json(Err(AdminError { status, message }))
}

/// The answer of the port to `req` from `caller`: `/healthz` for anyone; for a user, what its role of SQL may
/// ([`crate::admin_roles`]); and anything for a node of the cluster or on a node without TLS.
pub fn answer(req: &HttpRequest, caller: &Caller, b: &dyn AdminBackend) -> HttpResponse {
    if req.path == HEALTHZ {
        return route(req, b);
    }
    let subject = match caller {
        Caller::Open | Caller::Member => return route(req, b),
        Caller::Anonymous => {
            return refused(
                401,
                "the administration port needs a client certificate over TLS".to_owned(),
            );
        }
        Caller::User(name) => name,
    };
    let needs = crate::admin_roles::needs(&req.path);
    let allowed = match crate::admin_roles::common_name(subject) {
        Some(role) if needs != Needs::Node => b.allows(&role, needs),
        _ => Ok(false),
    };
    match allowed {
        Ok(true) => route_as(req, b, Some(&UserName::new(subject.clone(), EXTERNAL_DB))),
        Ok(false) => {
            refused(403, format!("{subject} is not authorized: {} needs {needs}", req.path))
        }
        Err(e) => json(Err(e)),
    }
}

/// The answer of the port to `req`, for a node of the cluster or a node without TLS.
pub fn route(req: &HttpRequest, b: &dyn AdminBackend) -> HttpResponse {
    route_as(req, b, None)
}

/// The answer of the port to `req` from `caller`, the user of its client certificate (`None`:
/// a node of the cluster or a node without TLS), whom the audit events of a restore and of a
/// change of a parameter name (025 lane R47).
pub fn route_as(
    req: &HttpRequest,
    b: &dyn AdminBackend,
    caller: Option<&UserName>,
) -> HttpResponse {
    let path = req.path.as_str();
    let get = req.method == Method::Get;
    let wrong_method = || HttpResponse::text(405, "");
    if let Some(answer) = crate::admin_zones::route(req, |op| b.tables(op, caller)) {
        return answer;
    }
    match path {
        HEALTHZ if get => HttpResponse::text(if b.healthy() { 200 } else { 503 }, ""),
        METRICS if get => {
            HttpResponse { status: 200, content_type: PROMETHEUS, body: b.metrics().into_bytes() }
        }
        HEAP if get => match req.param("rate").map(str::parse::<usize>) {
            None => HttpResponse::text(200, &b.heap_profile(None)),
            Some(Ok(rate)) => HttpResponse::text(200, &b.heap_profile(Some(rate))),
            Some(Err(_)) => HttpResponse::text(400, "rate: bytes"),
        },
        MEMORY if get => HttpResponse::text(200, &b.memory_report()),
        NODES if get => json(b.nodes()),
        RANGES if get => json(b.ranges()),
        TOKENS if !get => match req.param("ttl").map(str::parse::<u64>) {
            None => json(b.create_token(DEFAULT_TTL)),
            Some(Ok(secs)) => json(b.create_token(Duration::from_secs(secs))),
            Some(Err(_)) => json(Err(AdminError::bad("ttl: seconds"))),
        },
        CERT_ROTATE if !get => json(b.rotate_certificates()),
        HEALTHZ | METRICS | HEAP | MEMORY | NODES | RANGES | TOKENS | CERT_ROTATE => wrong_method(),
        _ => {
            if let Some(answer) = crate::backup::route(req, |op| b.backup(op, caller)) {
                return answer;
            }
            if let Some(answer) = crate::admin_models::route(path, req, b, caller) {
                return answer;
            }
            if let Some(answer) = crate::admin_providers::route(path, req, b, caller) {
                return answer;
            }
            if let Some(rest) = path.strip_prefix(RANGE) {
                return range_route(rest, req, b);
            }
            if let Some(rest) = path.strip_prefix(NODE) {
                return node_route(rest, req, b);
            }
            if let Some(name) = path.strip_prefix(CONFIG) {
                return match req.method {
                    Method::Get => json(b.parameter(name)),
                    Method::Post => json(body_doc(req).and_then(|d| match d {
                        Some(d) => b.set_parameter(name, d, caller),
                        None => Err(AdminError::bad("the parameter's value is missing")),
                    })),
                };
            }
            HttpResponse::text(404, "")
        }
    }
}

/// `POST /admin/ranges/<id>/split`, `/merge` and `/relocate?core=<n>`.
fn range_route(rest: &str, req: &HttpRequest, b: &dyn AdminBackend) -> HttpResponse {
    let Some((id, op)) = rest.split_once('/') else { return HttpResponse::text(404, "") };
    if op != SPLIT && op != MERGE && op != RELOCATE {
        return HttpResponse::text(404, "");
    }
    if req.method != Method::Post {
        return HttpResponse::text(405, "");
    }
    let Ok(range) = id.parse::<u64>().map(GroupId) else {
        return json(Err(AdminError::bad(format!("not a range: {id}"))));
    };
    if op == MERGE {
        return json(b.merge(range));
    }
    if op == RELOCATE {
        return match req.param("core").map(str::parse::<u16>) {
            Some(Ok(core)) => json(b.relocate(range, core)),
            _ => json(Err(AdminError::bad("core: the number of a core"))),
        };
    }
    json(b.split(range))
}

/// The state of node `node` as the port names it: `active`, `draining` or `removed` (007 FR-015).
fn node_state(
    states: &[(NodeId, teseladb_meta::command::NodeState)],
    node: NodeId,
) -> &'static str {
    use teseladb_meta::command::NodeState;
    match states.iter().find(|(id, _)| *id == node).map(|(_, s)| *s) {
        Some(NodeState::Draining) => "draining",
        Some(NodeState::Removed) => "removed",
        Some(NodeState::Active) | None => "active",
    }
}

/// Node `n` as `GET /admin/nodes` lists it: `{_id, voter, learner, nonVoting, state}`, with
/// `nonVoting` true for a node Group 0 holds as non-voting (025 FR-080), a learner that never
/// becomes a voter, unlike one that is still joining.
fn node_entry(v: &crate::logic::Group0View, n: NodeId) -> Value {
    Value::Document(
        Document::new()
            .with("_id", node_value(n))
            .with("voter", v.voters.contains(&n))
            .with("learner", v.learners.contains(&n))
            .with("nonVoting", v.non_voting.contains(&n))
            .with("state", node_state(&v.node_states, n)),
    )
}

/// `POST /admin/nodes/<id>/drain` and `/remove`.
fn node_route(rest: &str, req: &HttpRequest, b: &dyn AdminBackend) -> HttpResponse {
    let Some((id, op)) = rest.split_once('/') else { return HttpResponse::text(404, "") };
    if op != DRAIN && op != REMOVE {
        return HttpResponse::text(404, "");
    }
    if req.method != Method::Post {
        return HttpResponse::text(405, "");
    }
    match id.parse::<u64>() {
        Ok(n) => json(b.drain(NodeId(n), op == DRAIN)),
        Err(_) => json(Err(AdminError::bad(format!("not a node: {id}")))),
    }
}

/// The request's body as a document (`None` if it is empty).
pub(crate) fn body_doc(req: &HttpRequest) -> Result<Option<Document>, AdminError> {
    if req.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    media::decode(&req.body, Format::Relaxed)
        .map(Some)
        .map_err(|e| AdminError::bad(format!("the body is not an Extended JSON document: {e:?}")))
}

/// An answer as relaxed Extended JSON: the document, or `{error}` with its status.
pub(crate) fn json(a: Answer) -> HttpResponse {
    let (status, doc) = match a {
        Ok(d) => (200, d),
        Err(e) => (e.status, Document::new().with("error", e.message)),
    };
    match media::encode(&doc, Format::Relaxed) {
        Ok(body) => HttpResponse { status, content_type: JSON, body },
        Err(e) => HttpResponse::text(500, &format!("{e:?}")),
    }
}

/// What a node answers on the administration port: its cores through their mailboxes.
#[derive(Clone)]
pub struct NodeAdmin {
    /// The node's handle (cores, routes, sessions, clock, authorization).
    pub handle: NodeHandle,
    /// Issues enrollment tokens, on a node with a PKI.
    pub enroller: Option<Enroller>,
    /// What `cert rotate` renews, on a node with a PKI.
    pub certificates: Option<std::sync::Arc<crate::certs::Certificates>>,
    /// The node's memory and its split (012 FR-013); `None` when the system did not say how much
    /// there is and none was given.
    pub memory: Option<crate::memory::MemoryBudget>,
    /// The metrics of the HTTP port (019 FR-030), when the node opened it.
    pub http_metrics: Option<std::sync::Arc<std::sync::Mutex<teseladb_http::metrics::HttpMetrics>>>,
    /// The data directory, whose file system `/metrics` measures (FR-038); `None` for a node kept
    /// in memory.
    pub data_dir: Option<std::path::PathBuf>,
    /// The node's engine, whose metrics and allocator `/metrics` shows (023 FR-028, FR-030,
    /// `contracts/metrics.md`); `None` for a backend without one.
    pub engine: Option<teseladb_io::engine::EngineProbe>,
}

/// Writes the state of the machine (007 FR-038): the disk of `data_dir`, the process's resident
/// memory and how long the clients' commands took; with `engine`, the memory its allocator holds
/// (`teseladb_memory_allocated_bytes`) and its own metrics.
fn machine_metrics(
    out: &mut String,
    data_dir: Option<&std::path::Path>,
    engine: Option<&teseladb_io::engine::EngineProbe>,
) {
    // `statvfs` and the process's status file, off the shard that serves the port.
    let dir = data_dir.map(std::path::Path::to_path_buf);
    let (usage, memory) = teseladb_io::engine::wait::off_shard(move || {
        (dir.and_then(|d| teseladb_sys::host::fs_usage(&d).ok()), teseladb_sys::host::memory().ok())
    })
    .unwrap_or((None, None));
    if let Some((used, total)) = usage {
        let rows = [
            (
                "teseladb_disk_used_bytes",
                "Bytes used on the file system of the data directory.",
                used,
            ),
            ("teseladb_disk_total_bytes", "Bytes of the file system of the data directory.", total),
        ];
        for (name, help, n) in rows {
            let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {n}");
        }
    }
    if let Some(m) = memory {
        let name = "teseladb_process_resident_memory_bytes";
        let _ = writeln!(out, "# HELP {name} Resident bytes of the node's process.");
        let _ = writeln!(out, "# TYPE {name} gauge\n{name} {}", m.resident);
    }
    // The node's memory by component (012 FR-016), next to each core's memtables and caches.
    let mut parts = vec![(
        "teseladb_memory_frozen_memtables_bytes",
        "Bytes of the frozen memtables alive in the process, those only a reader's view holds included.",
        teseladb_lsm::frozen_alive_bytes(),
    )];
    if let Some(e) = engine {
        let help = "Bytes the engine's allocator holds for the shards.";
        parts.push(("teseladb_memory_allocated_bytes", help, e.allocated_bytes()));
    }
    for (name, help, n) in parts {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {n}");
    }
    if let Some(e) = engine {
        out.push_str(&e.metrics());
    }
}

impl NodeAdmin {
    /// Sends `msg` to core `core` and waits for its answer, as long as [`CORE_WAIT`].
    pub fn ask<T: Send + 'static>(
        &self,
        core: usize,
        msg: impl FnOnce(mpsc::Sender<T>) -> NodeMsg,
    ) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.handle.senders.get(core)?.sender().send(CoreInput::App(msg(tx))).ok()?;
        rx.recv_timeout(CORE_WAIT).ok()
    }

    /// A sender to core 0 for this request (the port's threads share this backend).
    fn core0(&self) -> Result<CoreSender<NodeMsg>, AdminError> {
        let senders = self.handle.senders.first();
        senders
            .map(CoreSenders::sender)
            .ok_or_else(|| AdminError::unavailable("the node has no cores"))
    }

    /// This node's replica of range `g`, asked of the core that holds it.
    fn status(&self, g: GroupId) -> Option<crate::data::DataStatus> {
        let core = usize::from(self.handle.routes.entry(g)?.core);
        match self.ask(core, |tx| NodeMsg::Data(DataReq::Status(g), tx))? {
            Ok(DataReply::Status(s)) => Some(s),
            _ => None,
        }
    }

    /// Every replica of a data range on this node's cores, by range, with the core it is on: each
    /// core is asked once, so a replica on another core than its descriptor's shows too.
    fn replicas(&self) -> BTreeMap<GroupId, Vec<(usize, crate::data::DataStatus)>> {
        let mut out: BTreeMap<GroupId, Vec<(usize, crate::data::DataStatus)>> = BTreeMap::new();
        for core in 0..self.handle.senders.len() {
            let Some(Ok(DataReply::Replicas(all))) =
                self.ask(core, |tx| NodeMsg::Data(DataReq::Replicas, tx))
            else {
                continue;
            };
            for (g, s) in all {
                out.entry(g).or_default().push((core, s));
            }
        }
        out
    }

    /// Where a split by size would cut this node's replica of range `g`.
    fn cut(&self, g: GroupId) -> Option<Vec<u8>> {
        let core = usize::from(self.handle.routes.entry(g)?.core);
        match self.ask(core, |tx| NodeMsg::Data(DataReq::Cut(g), tx))? {
            Ok(DataReply::Cut(cut)) => cut,
            _ => None,
        }
    }

    pub(crate) fn group0(&self, cmd: Group0Command) -> Result<(), AdminError> {
        crate::node::group0_change(&self.core0()?, cmd).map_err(AdminError::unavailable)
    }

    /// Does `run` with a client of the node, and writes the events of the audit it leaves with `caller`, the port's user.
    pub(crate) fn audited(
        &self,
        caller: Option<&UserName>,
        run: impl FnOnce(&mut NodeClient) -> Result<Document, crate::error::CommandError>,
    ) -> Answer {
        let mut client = NodeClient::new(self.handle.clone(), self.handle.node.0);
        let ran = run(&mut client);
        let result = ran.as_ref().err().map_or(0, |e| e.code.code);
        let who = crate::audit_log::on_account_of(caller);
        let (now, events) = (crate::clock::wall_ms(), client.take_audited());
        if let Some(log) = &self.handle.audit {
            log.record(&who, now, &events, result);
        }
        ran.map_err(|e| AdminError::bad(e.errmsg))
    }
}

/// `bytes` in hexadecimal.
/// What each core's LSM wrote since it opened: the bytes its callers gave it, and the bytes of the
/// files it wrote into each level (level 0 by its flushes, the others by compactions) and of its
/// value files, to tell the disk's bytes per operation apart by source.
fn lsm_written_metrics(out: &mut String, cores: &[(usize, crate::data::LsmSizes)]) {
    let name = "teseladb_lsm_user_bytes_total";
    let _ = writeln!(out, "# HELP {name} Bytes of the keys and values each core's LSM was given.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (core, s) in cores {
        let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", s.user_bytes);
    }
    let name = "teseladb_lsm_written_bytes_total";
    let _ = writeln!(
        out,
        "# HELP {name} Bytes of the files each core's LSM wrote into each level: level 0 by its flushes, the others by compactions."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (core, s) in cores {
        for (level, bytes) in s.level_written.iter().enumerate() {
            let _ = writeln!(out, "{name}{{core=\"{core}\",level=\"{level}\"}} {bytes}");
        }
    }
    let name = "teseladb_lsm_value_written_bytes_total";
    let _ = writeln!(out, "# HELP {name} Bytes of the value files each core's LSM wrote.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (core, s) in cores {
        let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", s.value_written);
    }
}

/// The shape of each core's LSM: the versions and the data blocks of the files of each level
/// and of their history files, and the bytes of the blocks it wrote before and after
/// compression. With the documents the node holds they say how many versions of a key a read
/// walks past and how much of the block cache is versions no read wants (002, memory of the
/// one-node load).
fn lsm_shape(out: &mut String, cores: &[(usize, crate::data::LsmSizes)]) {
    type Level = (&'static str, &'static str, fn(&crate::data::LsmSizes) -> &[u64]);
    let by_level: [Level; 2] = [
        (
            "teseladb_lsm_level_versions",
            "Versions in the files of each level of each core's LSM, history files left out.",
            |s| &s.level_versions,
        ),
        (
            "teseladb_lsm_level_blocks",
            "Data blocks of the files of each level of each core's LSM, history files left out.",
            |s| &s.level_blocks,
        ),
    ];
    for (name, help, of) in by_level {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} gauge");
        for (core, s) in cores {
            for (level, n) in of(s).iter().enumerate() {
                let _ = writeln!(out, "{name}{{core=\"{core}\",level=\"{level}\"}} {n}");
            }
        }
    }
    let name = "teseladb_core_flushes_asked_total";
    let _ = writeln!(
        out,
        "# HELP {name} Memtables each core asked its storage to flush before they were full, by \
         cause (012 FR-042)."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (core, s) in cores {
        for (cause, n) in crate::data::FLUSH_CAUSES.iter().zip(s.flushes_asked) {
            let _ = writeln!(out, "{name}{{core=\"{core}\",cause=\"{cause}\"}} {n}");
        }
    }
    type PerCore = (&'static str, &'static str, &'static str, fn(&crate::data::LsmSizes) -> u64);
    let per_core: [PerCore; 5] = [
        (
            "teseladb_lsm_value_blocks_dropped_total",
            "counter",
            "Blocks of value files each core's caches let go of for a newer version of their key.",
            |s| s.value_blocks_dropped,
        ),
        ("teseladb_lsm_history_versions", "gauge", "Versions in each core's history files.", |s| {
            s.history_shape.0
        }),
        (
            "teseladb_lsm_history_blocks",
            "gauge",
            "Data blocks of each core's history files.",
            |s| s.history_shape.1,
        ),
        (
            "teseladb_lsm_block_raw_bytes_total",
            "counter",
            "Bytes of the data blocks each core's LSM wrote, before compression.",
            |s| s.block_bytes_written[0],
        ),
        (
            "teseladb_lsm_block_stored_bytes_total",
            "counter",
            "Bytes of the data blocks each core's LSM wrote, as stored.",
            |s| s.block_bytes_written[1],
        ),
    ];
    for (name, kind, help, of) in per_core {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} {kind}");
        for (core, s) in cores {
            let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", of(s));
        }
    }
}

/// The sizes of each core's LSM (004 FR-019): its files by level and what it holds in memory.
fn lsm_metrics(out: &mut String, cores: &[(usize, crate::data::LsmSizes)]) {
    let series: [(&str, &str); 4] = [
        ("teseladb_lsm_level_bytes", "Bytes of the files of each level of each core's LSM."),
        ("teseladb_lsm_level_files", "Files of each level of each core's LSM."),
        ("teseladb_lsm_memtable_bytes", "Bytes in each core's memtables, frozen ones included."),
        ("teseladb_lsm_cache_bytes", "Bytes in each core's block cache."),
    ];
    for (i, (name, help)) in series.iter().enumerate() {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} gauge");
        for (core, s) in cores {
            match i {
                0 => {
                    for (level, bytes) in s.level_bytes.iter().enumerate() {
                        let _ =
                            writeln!(out, "{name}{{core=\"{core}\",level=\"{level}\"}} {bytes}");
                    }
                }
                1 => {
                    for (level, files) in s.level_files.iter().enumerate() {
                        let _ =
                            writeln!(out, "{name}{{core=\"{core}\",level=\"{level}\"}} {files}");
                    }
                }
                2 => {
                    let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", s.memtable_bytes);
                }
                _ => {
                    let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", s.cache_bytes);
                }
            }
        }
    }
    lsm_shape(out, cores);
    // The Raft log of each core, on disk and in memory, and what its LSM writes (012 FR-016).
    type Gauge = (&'static str, &'static str, fn(&crate::data::LsmSizes) -> f64);
    let per_core: [Gauge; 11] = [
        (
            "teseladb_lsm_history_bytes",
            "Bytes of each core's history files, which its levels count too.",
            |s| s.history_bytes as f64,
        ),
        (
            "teseladb_raft_log_disk_bytes",
            "Bytes the segments of each core's Raft log take on disk.",
            |s| s.log_disk_bytes as f64,
        ),
        (
            "teseladb_raft_log_memory_bytes",
            "Bytes of the Raft entries each core holds in memory.",
            |s| s.log_memory_bytes as f64,
        ),
        (
            "teseladb_lsm_write_amplification",
            "Bytes each core's LSM wrote to files per byte its callers wrote.",
            |s| s.write_amp_milli as f64 / 1000.0,
        ),
        (
            "teseladb_lsm_stalls_total",
            "Writes that came while each core's LSM asked to slow down.",
            |s| s.stalls as f64,
        ),
        (
            "teseladb_lsm_cache_hits_total",
            "Block lookups each core's block cache answered (004 FR-013).",
            |s| s.cache_hits as f64,
        ),
        (
            "teseladb_lsm_cache_misses_total",
            "Block lookups each core's block cache read from the disk (004 FR-013).",
            |s| s.cache_misses as f64,
        ),
        (
            "teseladb_lsm_rejects_total",
            "Writes that came while each core's LSM rejected proposals.",
            |s| s.rejects as f64,
        ),
        (
            "teseladb_lsm_shared_cache_bytes",
            "Bytes in the block cache each core shares with the reads on other threads.",
            |s| s.shared_cache_bytes as f64,
        ),
        (
            "teseladb_lsm_retired_cache_bytes",
            "Bytes of blocks in either cache of each core whose files left its current version.",
            |s| s.retired_cache_bytes as f64,
        ),
        (
            "teseladb_lsm_unused_file_bytes",
            "Bytes of each core's files no version uses that stay until their readers let them go.",
            |s| s.unused_file_bytes as f64,
        ),
    ];
    for (name, help, value) in per_core {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge");
        for (core, s) in cores {
            let _ = writeln!(out, "{name}{{core=\"{core}\"}} {}", value(s));
        }
    }
    lsm_written_metrics(out, cores);
    let _ = writeln!(
        out,
        "# HELP teseladb_range_latch_waits_total Reads and writes of each core's ranges that waited for a latch."
    );
    let _ = writeln!(out, "# TYPE teseladb_range_latch_waits_total counter");
    for (core, s) in cores {
        let _ =
            writeln!(out, "teseladb_range_latch_waits_total{{core=\"{core}\"}} {}", s.latch_waits);
    }
    teseladb_stages::render(out);
    let _ = writeln!(
        out,
        "# HELP teseladb_reads_outside_declined_by_reason_total Reads outside the cores sent back to them, by reason."
    );
    let _ = writeln!(out, "# TYPE teseladb_reads_outside_declined_by_reason_total counter");
    let counts = teseladb_range::view::decline_counts();
    for (reason, n) in teseladb_range::view::Decline::ALL.iter().zip(counts) {
        let _ = writeln!(
            out,
            "teseladb_reads_outside_declined_by_reason_total{{reason=\"{}\"}} {n}",
            reason.label()
        );
    }
    let name = "teseladb_sql_range_requests_total";
    let _ = writeln!(
        out,
        "# HELP {name} Requests the sessions of SQL made of the cores of the ranges, by what they ask for.\n\
         # TYPE {name} counter"
    );
    for (kind, asked) in crate::rel::asked::Asked::ALL.iter().zip(crate::rel::asked::counts()) {
        let _ = writeln!(out, "{name}{{kind=\"{}\"}} {asked}", kind.label());
    }
    let name = "teseladb_sql_range_requests_avoided_total";
    let _ = writeln!(
        out,
        "# HELP {name} Requests of rows the sessions of SQL did without the cores, by what they were for.\n\
         # TYPE {name} counter"
    );
    for (kind, avoided) in crate::rel::asked::avoided() {
        let _ = writeln!(out, "{name}{{kind=\"{}\"}} {avoided}", kind.label());
    }
    let name = "teseladb_sql_range_requests_not_avoided_total";
    let _ = writeln!(
        out,
        "# HELP {name} Requests of rows the sessions of SQL left to the cores, by reason.\n\
         # TYPE {name} counter"
    );
    let counts = teseladb_range::view::writes::asks_counts();
    for (reason, n) in teseladb_range::view::writes::Asks::ALL.iter().zip(counts) {
        let _ = writeln!(out, "{name}{{reason=\"{}\"}} {n}", reason.label());
    }
    let name = "teseladb_sql_commits_total";
    let _ = writeln!(
        out,
        "# HELP {name} Transactions of SQL that committed, by the way they did.\n# TYPE {name} counter"
    );
    let ways = teseladb_rel_txn::port::CommitWay::ALL;
    for (way, n) in ways.iter().zip(crate::rel::commits::ways()) {
        let _ = writeln!(out, "{name}{{way=\"{}\"}} {n}", way.label());
    }
    let name = "teseladb_sql_joint_commits_refused_total";
    let _ = writeln!(
        out,
        "# HELP {name} Commits of several ranges that a leader refused, by why the first one did.\n\
         # TYPE {name} counter"
    );
    let reasons = teseladb_range::host::JoinRefusal::ALL;
    for (reason, n) in reasons.iter().zip(crate::rel::commits::refusals()) {
        let _ = writeln!(out, "{name}{{reason=\"{}\"}} {n}", reason.label());
    }
    let name = "teseladb_row_reads_outside_total";
    let _ = writeln!(
        out,
        "# HELP {name} Parts of intervals of rows the sessions read without the cores."
    );
    let served = crate::rel::here::row_reads_outside();
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {served}");
    let reads = crate::data::core_reads();
    let name = "teseladb_core_reads_total";
    let _ = writeln!(out, "# HELP {name} Reads the cores took, by kind.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (kind, (n, _)) in crate::data::CoreRead::ALL.iter().zip(reads) {
        let _ = writeln!(out, "{name}{{kind=\"{}\"}} {n}", kind.label());
    }
    let name = "teseladb_core_read_rows_total";
    let _ = writeln!(out, "# HELP {name} Rows that the reads the cores took gave, by kind.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (kind, (_, rows)) in crate::data::CoreRead::ALL.iter().zip(reads) {
        let _ = writeln!(out, "{name}{{kind=\"{}\"}} {rows}", kind.label());
    }
    let name = "teseladb_pushed_row_scans_for_other_nodes_total";
    let _ = writeln!(
        out,
        "# HELP {name} Scans of rows of SQL that sessions of other nodes asked this node for."
    );
    let _ =
        writeln!(out, "# TYPE {name} counter\n{name} {}", crate::data::row_scans_for_other_nodes());
    let scans = teseladb_range::push::core_scan_totals();
    let rows = [
        ("entries", "Entries the cores' scans took from their sources.", scans.entries),
        ("items", "Items the storage gave the cores' scans.", scans.items),
        ("documents", "Documents the cores' scans gave their readers.", scans.documents),
        (
            "metas",
            "Versions that only serve the history the cores' scans passed over.",
            scans.metas,
        ),
    ];
    for (what, help, n) in rows {
        let name = format!("teseladb_core_scan_{what}_total");
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} counter");
        let _ = writeln!(out, "{name} {n}");
    }
    let name = "teseladb_lsm_column_blocks_total";
    let _ = writeln!(out, "# HELP {name} Data blocks at which a scan that asks for columns chose.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (choice, n) in teseladb_lsm::ColumnChoice::ALL.iter().zip(teseladb_lsm::column_choices()) {
        let _ = writeln!(out, "{name}{{choice=\"{}\"}} {n}", choice.label());
    }
    let name = "teseladb_lsm_scan_plans_total";
    let _ = writeln!(
        out,
        "# HELP {name} Scans with a filter that looked for the spans of keys where a source may hold a match, by what they found."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (plan, n) in teseladb_lsm::ScanPlan::ALL.iter().zip(teseladb_lsm::scan_plans()) {
        let _ = writeln!(out, "{name}{{plan=\"{}\"}} {n}", plan.label());
    }
    let (gets, probes) = teseladb_lsm::outside_probes();
    let (busy_readers, busy_cores) = teseladb_lsm::shared_cache_busy();
    let scans = teseladb_lsm::scan_totals();
    let took = teseladb_lsm::scan_breakdown();
    let rows = [
        ("teseladb_lsm_outside_gets_total", "Point reads served on connections' threads.", gets),
        (
            "teseladb_lsm_shared_cache_busy_readers_total",
            "Lookups of the shared block caches by readers on other threads that found their shard held and took the block as not cached.",
            busy_readers,
        ),
        (
            "teseladb_lsm_shared_cache_busy_cores_total",
            "Lookups of the shared block caches by the cores that found their shard held and took the block as not cached.",
            busy_cores,
        ),
        (
            "teseladb_lsm_outside_probes_total",
            "Files those point reads searched past their filters.",
            probes,
        ),
        ("teseladb_lsm_scans_total", "Scans of the storage ended.", scans.scans),
        (
            "teseladb_lsm_scan_entries_total",
            "Entries those scans took from their sources: versions, deletions and intents included.",
            scans.entries,
        ),
        (
            "teseladb_lsm_scan_skipped_blocks_total",
            "Data blocks those scans passed over by their zone maps.",
            scans.skipped,
        ),
        ("teseladb_lsm_scan_items_total", "Items those scans gave.", scans.items),
        (
            "teseladb_lsm_scan_history_passed_total",
            "Versions that only serve the history those scans' cursors passed over.",
            scans.passed,
        ),
        ("teseladb_lsm_scan_newer_total", "Scan entries above the read's mark.", took.newer),
        ("teseladb_lsm_scan_older_total", "Scan entries of keys already decided.", took.older),
        (
            "teseladb_lsm_scan_older_memtable_total",
            "Scan entries of keys already decided that came from memtables.",
            took.older_memtable,
        ),
        (
            "teseladb_lsm_scan_older_history_total",
            "Scan entries of keys already decided that came from history files.",
            took.older_history,
        ),
        (
            "teseladb_lsm_scan_older_level0_total",
            "Scan entries of keys already decided that came from files of level 0.",
            took.older_level0,
        ),
        (
            "teseladb_lsm_scan_older_deeper_under_memtable_total",
            "Scan entries of levels under level 0 whose key a memtable's version decided.",
            took.older_deeper_under_memtable,
        ),
        (
            "teseladb_lsm_scan_older_deeper_under_level0_total",
            "Scan entries of levels under level 0 whose key a version of level 0 decided.",
            took.older_deeper_under_level0,
        ),
        (
            "teseladb_lsm_scan_source_memtables_total",
            "Memtables those scans opened a cursor on.",
            took.source_memtables,
        ),
        (
            "teseladb_lsm_scan_source_level0_total",
            "Files of level 0 those scans opened a cursor on.",
            took.source_level0,
        ),
        (
            "teseladb_lsm_scan_source_deeper_total",
            "Files of deeper levels those scans opened a cursor on.",
            took.source_deeper,
        ),
        ("teseladb_lsm_scan_decided_total", "Scan entries that decided their key.", took.decided),
        ("teseladb_lsm_scan_memtable_total", "Scan entries from memtables.", took.memtable),
        ("teseladb_lsm_scan_tables_total", "Scan entries from files of levels.", took.tables),
        ("teseladb_lsm_scan_history_total", "Scan entries from history files.", took.history),
        ("teseladb_lsm_scan_deleted_total", "Deletions that decided a scan's key.", took.deleted),
        (
            "teseladb_lsm_scan_retracted_total",
            "Retracted versions a scan passed over.",
            took.retracted,
        ),
        (
            "teseladb_lsm_scan_history_opened_total",
            "History files scans opened at their start.",
            took.history_opened,
        ),
        (
            "teseladb_lsm_scan_history_woken_total",
            "History files scans opened at a key.",
            took.history_woken,
        ),
    ];
    for (name, help, n) in rows {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} counter\n{name} {n}");
    }
    let name = "teseladb_lsm_shared_cache_kind_bytes";
    let _ = writeln!(
        out,
        "# HELP {name} Bytes in the block cache each core shares with the reads on other threads, by the kind of block: data blocks ready to read, as their writer left them, column blocks and the meta bytes of open files."
    );
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (core, s) in cores {
        for (kind, bytes) in teseladb_lsm::CACHE_KINDS.iter().zip(s.shared_cache_kind_bytes) {
            let _ = writeln!(out, "{name}{{core=\"{core}\",kind=\"{kind}\"}} {bytes}");
        }
    }
    let _ = writeln!(out, "# HELP teseladb_lsm_live_bytes Live bytes of each core's ranges.");
    let _ = writeln!(out, "# TYPE teseladb_lsm_live_bytes gauge");
    for (core, s) in cores {
        let _ = writeln!(out, "teseladb_lsm_live_bytes{{core=\"{core}\"}} {}", s.live_bytes);
    }
    let _ = writeln!(
        out,
        "# HELP teseladb_lsm_full_after_bytes Bytes of each core's files after its last full compaction."
    );
    let _ = writeln!(out, "# TYPE teseladb_lsm_full_after_bytes gauge");
    for (core, s) in cores {
        let _ = writeln!(out, "teseladb_lsm_full_after_bytes{{core=\"{core}\"}} {}", s.full_after);
    }
    let _ = writeln!(out, "# HELP teseladb_lsm_compactions_total Compactions each core's LSM ran.");
    let _ = writeln!(out, "# TYPE teseladb_lsm_compactions_total counter");
    for (core, s) in cores {
        let _ =
            writeln!(out, "teseladb_lsm_compactions_total{{core=\"{core}\"}} {}", s.compactions);
    }
    let name = "teseladb_lsm_freezes_total";
    let _ = writeln!(
        out,
        "# HELP {name} Memtables each core's LSM froze, by cause: full, or asked by its core (for \
         its log, for the node's memory, at rest or at its stop; 012 FR-042)."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (core, s) in cores {
        let (full, asked) = s.freezes;
        let _ = writeln!(out, "{name}{{core=\"{core}\",cause=\"full\"}} {full}");
        let _ = writeln!(out, "{name}{{core=\"{core}\",cause=\"asked\"}} {asked}");
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn node_value(n: NodeId) -> Value {
    Value::Int64(i64::try_from(n.0).unwrap_or(i64::MAX))
}

/// A Raft role as `admin ranges` names it.
fn role_name(role: Option<teseladb_raft::Role>) -> &'static str {
    use teseladb_raft::Role;
    match role {
        Some(Role::Leader) => "leader",
        Some(Role::Follower) => "follower",
        Some(Role::PreCandidate) => "pre-candidate",
        Some(Role::Candidate) => "candidate",
        Some(Role::Learner) => "learner",
        None => "none",
    }
}

/// A replica of a range on core `core` of this node, as `admin ranges` gives it (007 contract
/// `admin-cli.md`).
fn replica_value(core: usize, s: &crate::data::DataStatus) -> Value {
    let int = |n: u64| Value::Int64(i64::try_from(n).unwrap_or(i64::MAX));
    Value::Document(
        Document::new()
            .with("core", int(core as u64))
            .with("role", role_name(s.role))
            .with("leader", node_value(s.leader))
            .with("term", int(s.term))
            .with("applied", int(s.applied))
            .with("commit", int(s.commit))
            .with("lastIndex", int(s.last_index))
            .with("snapshotIndex", int(s.snapshot_index))
            .with("awaitingSnapshot", Value::Boolean(s.awaiting_snapshot))
            .with("waitingData", Value::Boolean(s.waiting_data))
            .with("open", Value::Boolean(s.open))
            .with("moving", s.moving.map_or(Value::Null, |m| Value::String(m.to_owned())))
            .with("lingering", Value::Boolean(s.lingering))
            .with("wantedIndex", s.wanted.map_or(Value::Null, int)),
    )
}

/// The text of the replicas of a range in `admin ranges`: one `replica core …` part each.
fn replicas_text(r: &Document) -> String {
    let Some(Value::Array(replicas)) = r.get("replicas") else { return String::new() };
    let mut out = String::new();
    for x in replicas {
        let Value::Document(x) = x else { continue };
        let num = |k: &str| match x.get(k) {
            Some(Value::Int64(n)) => n.to_string(),
            Some(Value::Int32(n)) => n.to_string(),
            Some(Value::Double(n)) => n.to_string(),
            _ => "?".to_owned(),
        };
        let role = match x.get("role") {
            Some(Value::String(s)) => s.as_str(),
            _ => "?",
        };
        let _ = write!(
            out,
            "\treplica core {} {role} applied {}/{} snapshot {}",
            num("core"),
            num("applied"),
            num("commit"),
            num("snapshotIndex")
        );
        let flags = [
            ("awaitingSnapshot", "awaiting-snapshot"),
            ("waitingData", "waiting-data"),
            ("lingering", "lingering"),
        ];
        for (flag, word) in flags {
            if x.get(flag) == Some(&Value::Boolean(true)) {
                let _ = write!(out, " {word}");
            }
        }
        if let Some(Value::String(step)) = x.get("moving") {
            let _ = write!(out, " moving {step}");
        }
        if x.get("wantedIndex").is_some_and(|v| *v != Value::Null) {
            let _ = write!(out, " wants {}", num("wantedIndex"));
        }
    }
    out
}

/// The syncs of the node's Raft log. The disk's own syncs are the engine's (`fsyncs` of its
/// reactor, 023 FR-042).
fn log_metrics(out: &mut String, log_syncs: u64, thread_cpu_nanos: u64) {
    let name = "teseladb_raftlog_syncs_total";
    let _ = writeln!(
        out,
        "# HELP {name} Syncs of the node's Raft log, each for the writes of every core that were \
         waiting (012 FR-035)."
    );
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {log_syncs}");
    let name = "teseladb_raftlog_writer_thread_cpu_ms";
    let _ = writeln!(
        out,
        "# HELP {name} CPU time the threads of the Raft log's writer used off the shards, in \
         milliseconds: the reactors' steal time counts what of it they waited for (012 FR-041)."
    );
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {}", thread_cpu_nanos / 1_000_000);
}

/// What the node's Raft log wrote (012 FR-035): its records and their bytes, the zeros after each
/// record up to its block, the WAL bytes that `FILL` frames stood for, what it copied forward from
/// its oldest file, the files it made (and those a record waited for), and the cores' syncs its
/// syncs answered.
fn log_write_metrics(out: &mut String, s: &teseladb_io::counters::LogStats) {
    let rows = [
        ("records", "Records the node's Raft log wrote.", s.records),
        ("record_bytes", "Bytes of those records, with their padding.", s.record_bytes),
        ("padding_bytes", "Zeros after each record up to its 4 KiB block.", s.padding_bytes),
        ("filled_bytes", "Bytes of the cores' WAL that FILL frames stood for.", s.filled_bytes),
        ("copied_bytes", "Bytes copied forward from the oldest file of the log.", s.copied_bytes),
        ("copy_read_bytes", "Bytes read from the log to copy them forward.", s.copy_read_bytes),
        ("files_made", "Files of the log made.", s.files_made),
        (
            "files_made_waiting",
            "Files of the log made while a record waited.",
            s.files_made_waiting,
        ),
        ("synced_requests", "Syncs of the cores answered by the log's syncs.", s.synced_requests),
        (
            "files_recycled",
            "Files of the log made from a file that went, their space not written again.",
            s.files_recycled,
        ),
    ];
    for (what, help, v) in rows {
        let name = format!("teseladb_raftlog_{what}_total");
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} counter\n{name} {v}");
    }
}

/// The links to other nodes: how many of this node's outbound links went down, whose queued
/// frames were dropped and wait for the next connection (012 FR-015).
fn peer_metrics(out: &mut String, links_failed: u64) {
    let name = "teseladb_peer_links_failed_total";
    let _ = writeln!(
        out,
        "# HELP {name} Outbound links to other nodes that went down; their queued frames were \
         dropped (012 FR-015)."
    );
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {links_failed}");
}

/// The clients' connections that work on each shard, and those that left the shard that took
/// them for the one with the fewest when they started to work (023 FR-054).
fn client_metrics(out: &mut String, working: &[u32], moved: u64) {
    let name = "teseladb_client_working_connections";
    let _ = writeln!(out, "# HELP {name} Clients' connections that work, by their shard.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (shard, n) in working.iter().enumerate() {
        let _ = writeln!(out, "{name}{{shard=\"{shard}\"}} {n}");
    }
    let name = "teseladb_client_connections_moved_total";
    let _ = writeln!(
        out,
        "# HELP {name} Clients' connections that changed shard when they started to work."
    );
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {moved}");
}

/// Writes the node's clock against its wall clock and its bound on disk (005 FR-003): how far
/// ahead of the wall clock it runs, how far its bound is ahead of it, and the marks it refused at
/// the bound, which waited for the next one to be written.
fn clock_metrics(out: &mut String, clock: &teseladb_multiraft::NodeClock) {
    let wall = i128::from(crate::clock::wall_ms());
    let mark = i128::from(clock.0.peek().physical);
    let bound = clock.0.bound().map_or(mark, i128::from);
    let rows = [
        (
            "teseladb_hlc_ahead_of_wall_ms",
            "Milliseconds the node's clock runs ahead of its wall clock.",
            "gauge",
            mark - wall,
        ),
        (
            "teseladb_hlc_bound_ahead_ms",
            "Milliseconds the bound on disk is ahead of the node's clock.",
            "gauge",
            bound - mark,
        ),
        (
            "teseladb_hlc_refused_at_bound_total",
            "Marks refused at the bound on disk, each waiting for the next one.",
            "counter",
            i128::from(clock.0.refused_at_bound()),
        ),
    ];
    for (name, help, kind, n) in rows {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {n}");
    }
}

impl AdminBackend for NodeAdmin {
    fn healthy(&self) -> bool {
        self.ask(0, NodeMsg::View).is_some_and(|v| v.ready())
    }

    fn heap_profile(&self, rate: Option<usize>) -> String {
        self.engine.as_ref().map_or_else(String::new, |e| e.heap_profile(rate))
    }

    fn memory_report(&self) -> String {
        self.engine.as_ref().map_or_else(String::new, |e| e.memory_report())
    }

    fn metrics(&self) -> String {
        let mut out = String::new();
        let up = u8::from(self.healthy());
        let entries = self.handle.routes.entries();
        clock_metrics(&mut out, &self.handle.clock);
        let _ = writeln!(out, "# HELP teseladb_up Whether the node serves (1) or not (0).");
        let _ = writeln!(out, "# TYPE teseladb_up gauge\nteseladb_up {up}");
        let _ = writeln!(out, "# HELP teseladb_ranges Ranges in the node's routing table.");
        let _ = writeln!(out, "# TYPE teseladb_ranges gauge\nteseladb_ranges {}", entries.len());
        let mine: Vec<(GroupId, crate::data::DataStatus)> = entries
            .iter()
            .filter_map(|e| Some((e.group, self.status(e.group).filter(|s| s.role.is_some())?)))
            .collect();
        let _ = writeln!(
            out,
            "# HELP teseladb_range_applied_index Highest entry this node's replica of the range applied."
        );
        let _ = writeln!(out, "# TYPE teseladb_range_applied_index gauge");
        for (g, s) in &mine {
            let _ =
                writeln!(out, "teseladb_range_applied_index{{range=\"{}\"}} {}", g.0, s.applied);
        }
        let _ = writeln!(out, "# HELP teseladb_range_leader Whether this node leads the range.");
        let _ = writeln!(out, "# TYPE teseladb_range_leader gauge");
        for (g, s) in &mine {
            let leads = u8::from(s.leader == self.handle.node);
            let _ = writeln!(out, "teseladb_range_leader{{range=\"{}\"}} {leads}", g.0);
        }
        log_metrics(
            &mut out,
            teseladb_io::counters::log_syncs(),
            teseladb_io::counters::log_thread_cpu_nanos(),
        );
        log_write_metrics(&mut out, &teseladb_io::counters::log_stats());
        peer_metrics(&mut out, teseladb_io::counters::peer_links_failed());
        client_metrics(
            &mut out,
            &teseladb_io::engine::client_port::working(),
            teseladb_io::engine::client_port::moved_total(),
        );
        if let Some(m) = &self.memory {
            m.metrics(&mut out);
        }
        let lsm: Vec<(usize, crate::data::LsmSizes)> = (0..self.handle.senders.len())
            .filter_map(|core| match self.ask(core, |tx| NodeMsg::Data(DataReq::Lsm, tx))? {
                Ok(DataReply::Lsm(sizes)) => Some((core, *sizes)),
                _ => None,
            })
            .collect();
        lsm_metrics(&mut out, &lsm);
        if let Some(text) = crate::rel::metrics() {
            out.push_str(&text);
        }
        crate::embed_metrics::render(&mut out);
        machine_metrics(&mut out, self.data_dir.as_deref(), self.engine.as_ref());
        if let Some(h) = &self.http_metrics {
            out.push_str(&h.lock().unwrap_or_else(std::sync::PoisonError::into_inner).render());
        }
        out
    }

    fn nodes(&self) -> Answer {
        let v = self
            .ask(0, NodeMsg::View)
            .ok_or_else(|| AdminError::unavailable("Group 0 did not answer"))?;
        let nodes: Vec<Value> = v.nodes.iter().map(|n| node_entry(&v, *n)).collect();
        Ok(Document::new()
            .with("nodes", Value::Array(nodes))
            .with("group0Leader", node_value(v.leader))
            .with("self", node_value(self.handle.node)))
    }

    fn ranges(&self) -> Answer {
        let mut replicas = self.replicas();
        let ranges: Vec<Value> = self
            .handle
            .routes
            .entries()
            .into_iter()
            .map(|e| {
                let voters = e.voters.iter().map(|n| node_value(*n)).collect();
                let here = replicas.remove(&e.group).unwrap_or_default();
                let here = here.iter().map(|(core, s)| replica_value(*core, s)).collect();
                Value::Document(
                    Document::new()
                        .with("_id", Value::Int64(i64::try_from(e.group.0).unwrap_or(i64::MAX)))
                        .with("start", hex(&e.start))
                        .with("end", hex(&e.end))
                        .with("core", i32::from(e.core))
                        .with("voters", Value::Array(voters))
                        .with("leaderHint", e.leader_hint.map_or(Value::Null, node_value))
                        .with("replicas", Value::Array(here)),
                )
            })
            .collect();
        Ok(Document::new().with("ranges", Value::Array(ranges)))
    }

    fn split(&self, range: GroupId) -> Answer {
        let entry = self
            .handle
            .routes
            .entry(range)
            .ok_or_else(|| AdminError::not_found(format!("no range {}", range.0)))?;
        let key = self.cut(range).ok_or_else(|| {
            AdminError::unavailable(
                "this node has no data of the range to cut it by size: ask a node with a replica, or split a table at a key",
            )
        })?;
        if !strictly_inside(&key, &entry.start, &entry.end) {
            return Err(AdminError::bad(format!("the key is not inside range {}", range.0)));
        }
        self.group0(Group0Command::SplitRange { group: range, at: key.clone() })?;
        Ok(Document::new().with("ok", 1.0).with("at", hex(&key)))
    }

    fn merge(&self, range: GroupId) -> Answer {
        let entries = self.handle.routes.entries();
        let left = entries
            .iter()
            .find(|e| e.group == range)
            .ok_or_else(|| AdminError::not_found(format!("no range {}", range.0)))?;
        let right = entries
            .iter()
            .find(|e| e.start == left.end)
            .ok_or_else(|| AdminError::bad(format!("range {} has no right neighbour", range.0)))?;
        self.group0(Group0Command::MergeRanges { left: range, right: right.group })?;
        let right = Value::Int64(i64::try_from(right.group.0).unwrap_or(i64::MAX));
        Ok(Document::new().with("ok", 1.0).with("right", right))
    }

    fn relocate(&self, range: GroupId, core: u16) -> Answer {
        if self.handle.routes.entry(range).is_none() {
            return Err(AdminError::not_found(format!("no range {}", range.0)));
        }
        self.group0(Group0Command::RelocateRange { group: range, core })?;
        Ok(Document::new().with("ok", 1.0).with("core", Value::Int32(i32::from(core))))
    }

    fn tables(&self, op: crate::admin_zones::TableOp, caller: Option<&UserName>) -> Answer {
        crate::rel::zones::run(self, &op, caller.map(|c| c.user.as_str()))
    }

    fn embedding_models(
        &self,
        request: crate::admin_models::ModelRequest<'_>,
        caller: Option<&UserName>,
    ) -> Answer {
        use crate::admin_models::ModelRequest;
        self.audited(caller, |node| match request {
            ModelRequest::List => crate::model_catalog::list(node),
            ModelRequest::Load(portion) => crate::model_catalog::load(node, portion),
            ModelRequest::Drop(name) => crate::model_catalog::drop_model(node, name),
        })
    }

    fn embedding_providers(
        &self,
        request: crate::admin_providers::ProviderRequest<'_>,
        caller: Option<&UserName>,
    ) -> Answer {
        use crate::admin_providers::ProviderRequest;
        self.audited(caller, |node| match request {
            ProviderRequest::Get(name) => crate::model_providers::get(node, name),
            ProviderRequest::Set(name, body) => crate::model_providers::set(node, name, body),
            ProviderRequest::Clear(name) => crate::model_providers::clear(node, name),
        })
    }

    fn drain(&self, node: NodeId, drain: bool) -> Answer {
        let cmd = match self.ask(0, |tx| NodeMsg::Drain(node, drain, tx)).flatten() {
            None => return Err(AdminError::unavailable("Group 0 did not answer")),
            Some(Err(e @ DrainError::UnknownNode(_))) => {
                return Err(AdminError::not_found(e.to_string()));
            }
            Some(Err(e)) => return Err(AdminError::bad(e.to_string())),
            Some(Ok(cmd)) => cmd,
        };
        self.group0(cmd)?;
        Ok(Document::new().with("ok", 1.0).with("node", node_value(node)))
    }

    fn parameter(&self, name: &str) -> Answer {
        self.audited(None, |node| cluster_parameters::value(&*node.settings()?, name))
    }

    fn set_parameter(&self, name: &str, value: Document, caller: Option<&UserName>) -> Answer {
        let log = self.handle.audit.as_ref();
        self.audited(caller, |node| cluster_parameters::set(node, log, name, &value))
    }

    fn create_token(&self, ttl: Duration) -> Answer {
        let e = self
            .enroller
            .as_ref()
            .ok_or_else(|| AdminError::bad("this node has no PKI (--insecure)"))?;
        let token =
            crate::node::enroll_token(e, &self.core0()?, ttl).map_err(AdminError::unavailable)?;
        Ok(Document::new().with("token", token))
    }

    fn rotate_certificates(&self) -> Answer {
        let c = self
            .certificates
            .as_ref()
            .ok_or_else(|| AdminError::bad("this node has no PKI (--insecure)"))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        // The new key and certificate are written and synced: off the shard that serves the port.
        let c = std::sync::Arc::clone(c);
        teseladb_io::engine::wait::off_shard(move || {
            c.renew(now, &mut |b| teseladb_sys::fill_random(b))
        })
        .map_err(|e| AdminError::unavailable(e.to_string()))?
        .map_err(AdminError::unavailable)?;
        Ok(Document::new().with("rotated", true))
    }

    fn backup(&self, op: crate::backup::Op, caller: Option<&UserName>) -> Answer {
        crate::backup::run_op(self, op, caller.map(|u| u.user.as_str()))
    }

    fn allows(&self, role: &str, needs: Needs) -> Result<bool, AdminError> {
        crate::rel::roles::allows(role, needs).map_err(AdminError::unavailable)
    }
}

/// What `teseladb admin` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminAction {
    /// `help` (or `--help`, `-h`): the usage, on standard output, with exit code 0.
    Help,
    /// `nodes`.
    Nodes,
    /// `metrics`: the node's metrics in Prometheus' text format (the battery scans them for
    /// secrets, 013 FR-023).
    Metrics,
    /// `ranges`.
    Ranges,
    /// `range split <id>`.
    Split {
        /// Range.
        range: u64,
    },
    /// `range merge <id>`.
    Merge {
        /// Range.
        range: u64,
    },
    /// `range relocate <id> --core <n>` (007 FR-011).
    Relocate {
        /// Range.
        range: u64,
        /// The core it moves to.
        core: u16,
    },
    /// `node drain <id>` (`drain`) or `node remove <id>` (007 FR-015).
    Node {
        /// Node.
        node: u64,
        /// Drain it; else remove it.
        drain: bool,
    },
    /// `config get <parameter>`.
    ConfigGet {
        /// Parameter.
        name: String,
    },
    /// `config set <parameter> <Extended JSON document>`.
    ConfigSet {
        /// Parameter.
        name: String,
        /// Its value.
        value: String,
    },
    /// `cert rotate`.
    CertRotate,
    /// `token create [--ttl 1h]`.
    TokenCreate {
        /// How long it lives.
        ttl: Duration,
    },
    /// `backup --at <mark|now|date> --out <dir>` (039 FR-006).
    Backup {
        /// The mark (`seconds.increment`), or `now`.
        at: Option<String>,
        /// Where the backup goes.
        out: String,
    },
    /// `restore --from <dir> [--resume]` (039 FR-006).
    Restore {
        /// Where the backup is.
        from: String,
        /// Goes on with a restore of the same backup that was cut.
        resume: bool,
    },
    /// `ranges --table`, `range split --table` and `zone set|unset|list` (039, D-265).
    Table(crate::admin_zones::TableOp),
    /// `model list|load|drop` (026 FR-014, FR-101).
    Model(crate::admin_models::ModelAction),
    /// `embedding provider set|show|clear` (026 FR-101).
    Provider(crate::admin_providers::ProviderAction),
}

/// Options of `teseladb admin`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminOpts {
    /// The node's administration port (`--node`, by default `127.0.0.1:27200`).
    pub node: String,
    /// `--format json`: the answer as it comes.
    pub json: bool,
    /// What to do.
    pub action: AdminAction,
    /// The credentials it presents (013 FR-017).
    pub tls: AdminCredentials,
}

/// What `teseladb admin` presents to the port (013 FR-017): the certificate of
/// `--tlsCertificateKeyFile` trusting `--tlsCAFile`, or else the node's own certificate and
/// CA from the PKI of `--dbpath`; with neither, plain HTTP for a node without a PKI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminCredentials {
    /// `--dbpath`, `./teseladb-data` as in `teseladb start`.
    pub dbpath: std::path::PathBuf,
    /// `--tlsCertificateKeyFile`: the client certificate and its key, PEM.
    pub certificate_key_file: Option<std::path::PathBuf>,
    /// `--tlsCAFile`: the CA that signed the node's certificate, PEM.
    pub ca_file: Option<std::path::PathBuf>,
}

/// `--dbpath` by default.
pub const DEFAULT_DBPATH: &str = "./teseladb-data";

fn read_pem(path: &std::path::Path, option: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("--{option} {}: {e}", path.display()))
}

/// The certificates of `--tlsCAFile`. A file without any would trust nothing, and every handshake would fail later with an
/// unknown issuer instead of naming the option.
pub(crate) fn ca_anchors(path: &std::path::Path) -> Result<Vec<Certificate>, String> {
    let anchors = Certificate::from_pem_all(&read_pem(path, TLS_CA_FILE)?)
        .map_err(|e| format!("--{TLS_CA_FILE} {}: {e}", path.display()))?;
    if anchors.is_empty() {
        return Err(format!("--{TLS_CA_FILE} {}: no certificate in the file", path.display()));
    }
    Ok(anchors)
}

impl AdminCredentials {
    /// The client side of TLS; `None` for plain HTTP.
    pub fn client(&self) -> Result<Option<Arc<ClientConfig>>, String> {
        let (identity, anchors) = match &self.certificate_key_file {
            Some(path) => {
                let text = read_pem(path, TLS_CERTIFICATE_KEY_FILE)?;
                let bad =
                    |e: String| format!("--{TLS_CERTIFICATE_KEY_FILE} {}: {e}", path.display());
                let chain = Certificate::from_pem_all(&text).map_err(|e| bad(e.to_string()))?;
                let key = PrivateKey::from_pem(&text, None).map_err(|e| bad(e.to_string()))?;
                let ca = self
                    .ca_file
                    .as_ref()
                    .ok_or_else(|| format!("--{TLS_CERTIFICATE_KEY_FILE} needs --{TLS_CA_FILE}"))?;
                (CertifiedKey { chain, key }, ca_anchors(ca)?)
            }
            None if crate::pki::absent(&self.dbpath) => return Ok(None),
            None => {
                let pki = crate::pki::load(&self.dbpath).map_err(|e| e.to_string())?;
                let identity = CertifiedKey { chain: pki.node_chain, key: pki.node_key };
                (identity, vec![pki.ca])
            }
        };
        let mut config = ClientConfig::new(Trust::anchors(anchors));
        config.identity = Some(identity);
        Ok(Some(Arc::new(config)))
    }
}

/// The administration port of a node started without `--admin-listen`.
pub const DEFAULT_NODE: &str = "127.0.0.1:27200";

/// Parses the arguments after `admin`.
pub fn parse(args: &[String]) -> Result<AdminOpts, String> {
    let mut node = DEFAULT_NODE.to_owned();
    let mut json = false;
    let mut tls = AdminCredentials {
        dbpath: DEFAULT_DBPATH.into(),
        certificate_key_file: None,
        ca_file: None,
    };
    let mut words = Vec::new();
    let mut opts: Vec<(String, String)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let Some(name) = a.strip_prefix("--") else {
            words.push(a.as_str());
            continue;
        };
        // `--help` is `help`, which `teseladb --help` points to.
        if name == "help" {
            words.push("help");
            continue;
        }
        // `--normalize` of `model import` and `--resume` of `restore` take no value.
        if ["resume", crate::admin_model_import::NORMALIZE].contains(&name) {
            opts.push((name.to_owned(), String::new()));
            continue;
        }
        let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?.clone();
        match name {
            "node" => node = value,
            "dbpath" => tls.dbpath = value.into(),
            TLS_CERTIFICATE_KEY_FILE => tls.certificate_key_file = Some(value.into()),
            TLS_CA_FILE => tls.ca_file = Some(value.into()),
            "format" => {
                json = match value.as_str() {
                    "json" => true,
                    "text" => false,
                    other => return Err(format!("--format: text or json, not {other}")),
                }
            }
            "at" | "ttl" | "core" | "out" | "from" | "name" | "api" | "table" | "zone"
            | "endpoint" | "model" | "rerank-model" | "indexing-key-file" | "query-key-file" => {
                opts.push((name.to_owned(), value));
            }
            import if crate::admin_model_import::VALUE_OPTIONS.contains(&import) => {
                opts.push((name.to_owned(), value));
            }
            other => return Err(format!("unknown option --{other}")),
        }
    }
    let opt = |n: &str| opts.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let allow = |allowed: &[&str]| match opts.iter().find(|(k, _)| !allowed.contains(&k.as_str())) {
        Some((k, _)) => Err(format!("--{k} does not go with this subcommand")),
        None => Ok(()),
    };
    let range_id = |s: &str| s.parse::<u64>().map_err(|_| format!("not a range: {s}"));
    let action = match words.as_slice() {
        ["help" | "-h", ..] => AdminAction::Help,
        words if crate::admin_zones::is_one(words, &opts) => {
            AdminAction::Table(crate::admin_zones::parse(words, &opts)?)
        }
        ["nodes"] => allow(&[]).map(|()| AdminAction::Nodes)?,
        ["metrics"] => allow(&[]).map(|()| AdminAction::Metrics)?,
        ["ranges"] => allow(&[]).map(|()| AdminAction::Ranges)?,
        ["range", "split", id] => {
            allow(&[])?;
            AdminAction::Split { range: range_id(id)? }
        }
        ["range", "merge", id] => {
            allow(&[])?;
            AdminAction::Merge { range: range_id(id)? }
        }
        ["range", "relocate", id] => {
            allow(&["core"])?;
            let core = opt("core").ok_or("range relocate needs --core")?;
            let core = core.parse::<u16>().map_err(|_| format!("not a core: {core}"))?;
            AdminAction::Relocate { range: range_id(id)?, core }
        }
        ["node", op @ ("drain" | "remove"), id] => {
            allow(&[])?;
            let node = id.parse::<u64>().map_err(|_| format!("not a node: {id}"))?;
            AdminAction::Node { node, drain: *op == DRAIN }
        }
        ["config", "get", name] => {
            allow(&[]).map(|()| AdminAction::ConfigGet { name: (*name).to_owned() })?
        }
        ["config", "set", name, value] => allow(&[]).map(|()| AdminAction::ConfigSet {
            name: (*name).to_owned(),
            value: (*value).to_owned(),
        })?,
        ["cert", "rotate"] => allow(&[]).map(|()| AdminAction::CertRotate)?,
        ["backup"] => {
            allow(&["at", "out"])?;
            let out = opt("out").ok_or("backup needs --out <dir>")?;
            // A mark that does not read is a usage error, before anything is asked of the node.
            let at = opt("at");
            if let Some(mark) = at.as_deref().filter(|m| *m != crate::backup::NOW) {
                crate::backup::parse_mark(mark)?;
            }
            AdminAction::Backup { at, out }
        }
        ["restore"] => {
            allow(&["from", "resume"])?;
            let from = opt("from").ok_or("restore needs --from <dir>")?;
            AdminAction::Restore { from, resume: opt("resume").is_some() }
        }
        ["token", "create"] => {
            allow(&["ttl"])?;
            let ttl = opt("ttl").map_or(Ok(DEFAULT_TTL), |t| duration(&t))?;
            AdminAction::TokenCreate { ttl }
        }
        words => {
            match (
                crate::admin_models::parse(words, &opts),
                crate::admin_providers::parse(words, &opts),
            ) {
                (Some(m), _) => AdminAction::Model(m?),
                (None, Some(p)) => AdminAction::Provider(p?),
                (None, None) => return Err((*ADMIN_USAGE).to_owned()),
            }
        }
    };
    Ok(AdminOpts { node, json, action, tls })
}

/// `90`, `90s`, `30m`, `1h` or `2d`.
fn duration(text: &str) -> Result<Duration, String> {
    let (n, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "s"),
    };
    let n: u64 = n.parse().map_err(|_| format!("not a duration: {text}"))?;
    let secs = match unit {
        "s" => n,
        "m" => n.saturating_mul(60),
        "h" => n.saturating_mul(3600),
        "d" => n.saturating_mul(86_400),
        _ => return Err(format!("not a duration: {text}")),
    };
    Ok(Duration::from_secs(secs))
}

/// Percent-encodes a path segment or query value.
pub(crate) fn component(text: &str) -> String {
    text.bytes().fold(String::new(), |mut s, b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            s.push(char::from(b));
        } else {
            let _ = write!(s, "%{b:02X}");
        }
        s
    })
}

/// Usage of `teseladb admin`.
pub static ADMIN_USAGE: std::sync::LazyLock<&'static str> =
    std::sync::LazyLock::new(|| teseladb_names::expand_static(ADMIN_USAGE_TEXT));

/// [`ADMIN_USAGE`] with a mark `${name:…}` for each name that [`teseladb_names`] holds.
const ADMIN_USAGE_TEXT: &str = "\
usage: teseladb admin [--node <ip:port>] [--format text|json] [--dbpath <dir>]
                      [--tlsCertificateKeyFile <pem> --tlsCAFile <pem>] <subcommand>
  nodes
  metrics
  ranges [--table <db.schema.table>]
  range split <range>
  range split --table <db.schema.table> --at '(<value>, ...)'
  range merge <range>
  range relocate <range> --core <n>
  zone set --table <db.schema.table> --zone <zone>
  zone unset --table <db.schema.table>
  zone list
  node drain <node>
  node remove <node>
  config get <parameter>
  config set <parameter> '<Extended JSON document>'
  token create [--ttl <90s|30m|1h|2d>]
  cert rotate
  backup [--at <now|seconds.increment|date>] --out <dir>
  restore --from <dir> [--resume]
  model list
  model load <file> | <name> --from <dir> | --from-onnx <file> <import options>
  model import --from-onnx <file> | --from-safetensors <dir> <import options> --out <file>
    import options: --name <organization>/<name> --license <licence> [--tokenizer <tokenizer.json>]
    [--kind embedding|cross-encoder|sparse] [--pooling none|mean|first|last] [--normalize]
    [--query-prefix <text>] [--document-prefix <text>] [--max-tokens <n>] [--matryoshka-dimensions <d1,d2,...>]
    [--input-ids <name>] [--attention-mask <name>] [--token-type-ids <name>] [--output <name>]
    [--score-activation identity|sigmoid] [--quantize none|dynamic]
    [--query-weights <model.safetensors>] [--sparse-activation relu|log1p_relu]
  model drop <name>
  embedding provider set --name <n> --api <form> --endpoint <url>
    [--model <name>:<dims>[:<d1,d2,...>]]... [--rerank-model <name>]...
    [--indexing-key-file <file|->] [--query-key-file <file|->]
  embedding provider show [--name <n>]
  embedding provider clear --name <n>";

/// Runs `teseladb admin` against the node's port; the exit code: 0 correct, 1 error.
pub fn run(o: &AdminOpts, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let (method, target, body) = match &o.action {
        AdminAction::Help => {
            // Help that could not be written (a closed output) is an error of the command, as any other output's.
            return i32::from(out.write_all(text(&o.action, None, b"").as_bytes()).is_err());
        }
        AdminAction::Nodes => (Method::Get, NODES.to_owned(), String::new()),
        AdminAction::Metrics => (Method::Get, METRICS.to_owned(), String::new()),
        AdminAction::Ranges => (Method::Get, RANGES.to_owned(), String::new()),
        AdminAction::Split { range } => {
            (Method::Post, format!("{RANGE}{range}/{SPLIT}"), String::new())
        }
        AdminAction::Merge { range } => {
            (Method::Post, format!("{RANGE}{range}/{MERGE}"), String::new())
        }
        AdminAction::Relocate { range, core } => {
            (Method::Post, format!("{RANGE}{range}/{RELOCATE}?core={core}"), String::new())
        }
        AdminAction::Node { node, drain } => {
            let op = if *drain { DRAIN } else { REMOVE };
            (Method::Post, format!("{NODE}{node}/{op}"), String::new())
        }
        AdminAction::ConfigGet { name } => {
            (Method::Get, format!("{CONFIG}{}", component(name)), String::new())
        }
        AdminAction::ConfigSet { name, value } => {
            (Method::Post, format!("{CONFIG}{}", component(name)), value.clone())
        }
        AdminAction::CertRotate => (Method::Post, CERT_ROTATE.to_owned(), String::new()),
        AdminAction::TokenCreate { ttl } => {
            (Method::Post, format!("{TOKENS}?ttl={}", ttl.as_secs()), String::new())
        }
        AdminAction::Backup { at, out: dir } => {
            let task = Task::Backup(at.as_deref(), std::path::Path::new(dir));
            return crate::backup::run(o, task, out, err);
        }
        AdminAction::Restore { from, resume } => {
            let task = Task::Restore(std::path::Path::new(from), *resume);
            return crate::backup::run(o, task, out, err);
        }
        AdminAction::Table(op) => crate::admin_zones::request(op),
        // A load takes one request per portion.
        AdminAction::Model(m) => return crate::admin_models::run(o, m, out, err),
        // The keys are read from their files or the standard input, never from the command line.
        AdminAction::Provider(p) => return crate::admin_providers::run(o, p, out, err),
    };
    let tls = match o.tls.client() {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            return 1;
        }
    };
    let sent = admin_http::request_with(&o.node, tls, method, &target, body.as_bytes());
    let (status, answer) = match sent {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: cannot reach {}: {e}", o.node);
            return 1;
        }
    };
    let doc = media::decode(&answer, Format::Relaxed).ok();
    if status != 200 {
        let why = match doc.as_ref().and_then(|d| d.get("error")) {
            Some(Value::String(m)) => m.clone(),
            _ => format!("HTTP {status}"),
        };
        let _ = writeln!(err, "teseladb admin: {why}");
        return 1;
    }
    if o.json {
        let _ = out.write_all(&answer);
        let _ = writeln!(out);
        return 0;
    }
    let _ = out.write_all(text(&o.action, doc.as_ref(), &answer).as_bytes());
    0
}

/// The answer as text: a line per node or range, the token alone, the rest as it comes.
fn text(action: &AdminAction, doc: Option<&Document>, raw: &[u8]) -> String {
    let list = |field: &str| match doc.and_then(|d| d.get(field)) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Document(d) => Some(d),
                _ => None,
            })
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let show = |v: Option<&Value>| v.map_or_else(String::new, crate::admin_fields::show);
    let mut out = String::new();
    match action {
        AdminAction::Help => {
            let _ = writeln!(out, "{}", *ADMIN_USAGE);
        }
        AdminAction::Nodes => {
            let leader = show(doc.and_then(|d| d.get("group0Leader")));
            for n in list("nodes") {
                let id = show(n.get("_id"));
                let yes = |k: &str| n.get(k) == Some(&Value::Boolean(true));
                let role = if yes("voter") {
                    "voter"
                } else if yes("learner") {
                    "learner"
                } else {
                    "-"
                };
                let voting = if yes("nonVoting") { "\tnon-voting" } else { "" };
                let lead = if id == leader { "\tGroup 0 leader" } else { "" };
                let state = match n.get("state") {
                    Some(Value::String(s)) if s != "active" => format!("\t{s}"),
                    _ => String::new(),
                };
                let _ = writeln!(out, "{id}\t{role}{voting}{lead}{state}");
            }
        }
        AdminAction::Ranges => {
            for r in list("ranges") {
                let _ = writeln!(
                    out,
                    "{}\t[{}, {})\tcore {}\tvoters {}{}",
                    show(r.get("_id")),
                    show(r.get("start")),
                    show(r.get("end")),
                    show(r.get("core")),
                    show(r.get("voters")),
                    replicas_text(r)
                );
            }
        }
        AdminAction::CertRotate => {
            let _ = writeln!(out, "certificates rotated");
        }
        AdminAction::TokenCreate { .. } => {
            // The bare token, so that `TOKEN=$(teseladb admin token create)` takes it (013
            // quickstart, contract `pki-and-enrollment.md`).
            match doc.and_then(|d| d.get("token")) {
                Some(Value::String(t)) => {
                    let _ = writeln!(out, "{t}");
                }
                other => {
                    let _ = writeln!(out, "{}", show(other));
                }
            }
        }
        AdminAction::Node { node, drain: true } => {
            let _ = writeln!(out, "node {node} draining");
        }
        AdminAction::Node { node, drain: false } => {
            let _ = writeln!(out, "node {node} removed");
        }
        AdminAction::Table(op) => out.push_str(&crate::admin_zones::text(op, doc)),
        AdminAction::Metrics => out.push_str(&String::from_utf8_lossy(raw)),
        AdminAction::Model(m) => out.push_str(&crate::admin_models::text(m, doc)),
        AdminAction::Provider(p) => {
            if let Some(d) = doc {
                out.push_str(&crate::admin_providers::text(p, d));
            }
        }
        AdminAction::Split { .. }
        | AdminAction::Merge { .. }
        | AdminAction::Relocate { .. }
        | AdminAction::ConfigGet { .. }
        | AdminAction::ConfigSet { .. }
        | AdminAction::Backup { .. }
        | AdminAction::Restore { .. } => {
            let _ = writeln!(out, "{}", String::from_utf8_lossy(raw));
        }
    }
    out
}

/// Whether `key` is inside `[start, end)` past its first key: a cut there leaves both sides
/// with keys.
fn strictly_inside(key: &[u8], start: &[u8], end: &[u8]) -> bool {
    key > start && (end.is_empty() || key < end)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    #[test]
    fn bounds_without_an_end_reach_every_key_past_the_start() {
        assert!(super::strictly_inside(b"q", b"m", b""), "no end");
        assert!(!super::strictly_inside(b"m", b"m", b""), "its first key");
        assert!(!super::strictly_inside(b"q", b"a", b"q"), "its end");
    }

    use super::*;

    #[test]
    fn the_log_metrics_give_the_syncs_of_the_raft_log() {
        let mut out = String::new();
        log_metrics(&mut out, 5, 7_900_000);
        assert!(out.lines().any(|l| l == "teseladb_raftlog_syncs_total 5"), "{out}");
        assert!(out.lines().any(|l| l == "teseladb_raftlog_writer_thread_cpu_ms 7"), "{out}");
        assert!(out.lines().any(|l| l == "# TYPE teseladb_raftlog_syncs_total counter"), "{out}");
        assert!(!out.contains("teseladb_disk_"), "the disk's syncs are the engine's: {out}");
    }

    #[test]
    fn the_log_write_metrics_give_each_counter_of_the_raft_log() {
        let mut out = String::new();
        let s = teseladb_io::counters::LogStats {
            records: 3,
            padding_bytes: 700,
            filled_bytes: 9000,
            copied_bytes: 11,
            synced_requests: 8,
            ..Default::default()
        };
        log_write_metrics(&mut out, &s);
        for line in [
            "teseladb_raftlog_records_total 3",
            "teseladb_raftlog_padding_bytes_total 700",
            "teseladb_raftlog_filled_bytes_total 9000",
            "teseladb_raftlog_copied_bytes_total 11",
            "teseladb_raftlog_synced_requests_total 8",
            "teseladb_raftlog_files_made_total 0",
            "teseladb_raftlog_files_recycled_total 0",
            "# TYPE teseladb_raftlog_record_bytes_total counter",
        ] {
            assert!(out.lines().any(|l| l == line), "{line}: {out}");
        }
    }

    #[test]
    fn the_lsm_metrics_give_the_block_cache_hits_and_misses() {
        let sizes =
            crate::data::LsmSizes { cache_hits: 90, cache_misses: 10, ..Default::default() };
        let mut out = String::new();
        lsm_metrics(&mut out, &[(2, sizes)]);
        assert!(out.lines().any(|l| l == "teseladb_lsm_cache_hits_total{core=\"2\"} 90"), "{out}");
        assert!(
            out.lines().any(|l| l == "teseladb_lsm_cache_misses_total{core=\"2\"} 10"),
            "{out}"
        );
    }

    #[test]
    fn the_lsm_metrics_give_the_shape_of_each_level_and_of_the_history() {
        let sizes = crate::data::LsmSizes {
            level_versions: vec![40, 900],
            level_blocks: vec![2, 30],
            history_shape: (5000, 70),
            block_bytes_written: [16_000, 1_500],
            value_blocks_dropped: 12,
            flushes_asked: [1, 2, 3, 4, 5, 6],
            ..Default::default()
        };
        let mut out = String::new();
        lsm_metrics(&mut out, &[(3, sizes)]);
        for line in [
            "teseladb_lsm_level_versions{core=\"3\",level=\"0\"} 40",
            "teseladb_lsm_level_versions{core=\"3\",level=\"1\"} 900",
            "teseladb_lsm_level_blocks{core=\"3\",level=\"1\"} 30",
            "teseladb_lsm_history_versions{core=\"3\"} 5000",
            "teseladb_lsm_history_blocks{core=\"3\"} 70",
            "teseladb_lsm_block_raw_bytes_total{core=\"3\"} 16000",
            "teseladb_lsm_block_stored_bytes_total{core=\"3\"} 1500",
            "teseladb_lsm_value_blocks_dropped_total{core=\"3\"} 12",
            "teseladb_core_flushes_asked_total{core=\"3\",cause=\"memory\"} 1",
            "teseladb_core_flushes_asked_total{core=\"3\",cause=\"log\"} 2",
            "teseladb_core_flushes_asked_total{core=\"3\",cause=\"snapshot\"} 5",
            "teseladb_core_flushes_asked_total{core=\"3\",cause=\"checkpoint\"} 6",
            "# TYPE teseladb_lsm_block_raw_bytes_total counter",
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    #[test]
    fn the_lsm_metrics_give_the_shared_cache_and_what_left_the_version() {
        let sizes = crate::data::LsmSizes {
            shared_cache_bytes: 300,
            shared_cache_kind_bytes: [200, 60, 30, 10],
            retired_cache_bytes: 7,
            unused_file_bytes: 4096,
            ..Default::default()
        };
        let mut out = String::new();
        lsm_metrics(&mut out, &[(1, sizes)]);
        for line in [
            "teseladb_lsm_shared_cache_bytes{core=\"1\"} 300",
            "teseladb_lsm_shared_cache_kind_bytes{core=\"1\",kind=\"ready\"} 200",
            "teseladb_lsm_shared_cache_kind_bytes{core=\"1\",kind=\"written\"} 60",
            "teseladb_lsm_shared_cache_kind_bytes{core=\"1\",kind=\"columns\"} 30",
            "teseladb_lsm_shared_cache_kind_bytes{core=\"1\",kind=\"meta\"} 10",
            "teseladb_lsm_retired_cache_bytes{core=\"1\"} 7",
            "teseladb_lsm_unused_file_bytes{core=\"1\"} 4096",
            "# TYPE teseladb_lsm_shared_cache_bytes gauge",
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    #[test]
    fn the_lsm_metrics_give_what_each_level_was_written() {
        let sizes = crate::data::LsmSizes {
            user_bytes: 1000,
            level_written: vec![400, 0, 900],
            value_written: 64,
            ..Default::default()
        };
        let mut out = String::new();
        lsm_metrics(&mut out, &[(3, sizes)]);
        for line in [
            "teseladb_lsm_user_bytes_total{core=\"3\"} 1000",
            "teseladb_lsm_written_bytes_total{core=\"3\",level=\"0\"} 400",
            "teseladb_lsm_written_bytes_total{core=\"3\",level=\"1\"} 0",
            "teseladb_lsm_written_bytes_total{core=\"3\",level=\"2\"} 900",
            "teseladb_lsm_value_written_bytes_total{core=\"3\"} 64",
            "# TYPE teseladb_lsm_written_bytes_total counter",
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    #[test]
    fn the_client_metrics_give_the_working_connections_of_each_shard() {
        let mut out = String::new();
        client_metrics(&mut out, &[2, 3], 7);
        for line in [
            "# TYPE teseladb_client_working_connections gauge",
            "teseladb_client_working_connections{shard=\"0\"} 2",
            "teseladb_client_working_connections{shard=\"1\"} 3",
            "# TYPE teseladb_client_connections_moved_total counter",
            "teseladb_client_connections_moved_total 7",
        ] {
            assert!(out.lines().any(|l| l == line), "{line} in {out}");
        }
    }

    #[test]
    fn the_peer_metrics_give_the_links_that_went_down() {
        let mut out = String::new();
        peer_metrics(&mut out, 4);
        assert!(out.lines().any(|l| l == "teseladb_peer_links_failed_total 4"), "{out}");
        assert!(
            out.lines().any(|l| l == "# TYPE teseladb_peer_links_failed_total counter"),
            "{out}"
        );
    }

    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        down: bool,
        calls: Mutex<Vec<String>>,
        /// The callers that reached a backup step or a parameter change.
        callers: Mutex<Vec<Option<String>>>,
    }

    impl Fake {
        fn called(&self, what: String) -> Answer {
            self.calls.lock().unwrap().push(what.clone());
            Ok(Document::new().with("did", what))
        }
    }

    impl AdminBackend for Fake {
        fn healthy(&self) -> bool {
            !self.down
        }
        fn metrics(&self) -> String {
            "teseladb_up 1\n".into()
        }
        fn tables(&self, op: crate::admin_zones::TableOp, _: Option<&UserName>) -> Answer {
            self.called(format!("{op:?}"))
        }
        fn nodes(&self) -> Answer {
            self.called("nodes".into())
        }
        fn ranges(&self) -> Answer {
            self.called("ranges".into())
        }
        fn split(&self, range: GroupId) -> Answer {
            if range == GroupId(99) {
                return Err(AdminError::not_found("no range 99"));
            }
            self.called(format!("split {}", range.0))
        }
        fn merge(&self, range: GroupId) -> Answer {
            self.called(format!("merge {}", range.0))
        }
        fn relocate(&self, range: GroupId, core: u16) -> Answer {
            self.called(format!("relocate {} {core}", range.0))
        }
        fn drain(&self, node: NodeId, drain: bool) -> Answer {
            if node == NodeId(99) {
                return Err(AdminError::not_found("node 99 is not in the cluster"));
            }
            self.called(format!("{} {}", if drain { DRAIN } else { REMOVE }, node.0))
        }
        fn parameter(&self, name: &str) -> Answer {
            self.called(format!("get {name}"))
        }
        fn set_parameter(&self, name: &str, value: Document, caller: Option<&UserName>) -> Answer {
            self.callers.lock().unwrap().push(caller.map(|u| u.user.clone()));
            self.called(format!("set {name} {}", value.len()))
        }
        fn create_token(&self, ttl: Duration) -> Answer {
            self.called(format!("token {}", ttl.as_secs()))
        }
        fn rotate_certificates(&self) -> Answer {
            self.called("rotate".into())
        }
        fn backup(&self, op: crate::backup::Op, caller: Option<&UserName>) -> Answer {
            self.callers.lock().unwrap().push(caller.map(|u| u.user.clone()));
            self.called(format!("backup {op:?}"))
        }
        fn embedding_models(
            &self,
            request: crate::admin_models::ModelRequest<'_>,
            caller: Option<&UserName>,
        ) -> Answer {
            use crate::admin_models::ModelRequest;
            self.callers.lock().unwrap().push(caller.map(|u| u.user.clone()));
            self.called(match request {
                ModelRequest::List => "models list".to_owned(),
                ModelRequest::Load(d) => format!("models load {:?}", d.get("name")),
                ModelRequest::Drop(name) => format!("models drop {name}"),
            })
        }
        fn embedding_providers(
            &self,
            request: crate::admin_providers::ProviderRequest<'_>,
            caller: Option<&UserName>,
        ) -> Answer {
            use crate::admin_providers::ProviderRequest;
            self.callers.lock().unwrap().push(caller.map(|u| u.user.clone()));
            self.called(match request {
                ProviderRequest::Get(name) => format!("providers get {name:?}"),
                ProviderRequest::Set(name, d) => {
                    let keys = ["indexingKey", "queryKey"];
                    let keys = keys.iter().filter(|k| d.get(k).is_some()).count();
                    format!("providers set {name} keys={keys}")
                }
                ProviderRequest::Clear(name) => format!("providers clear {name}"),
            })
        }

        fn allows(&self, role: &str, needs: Needs) -> Result<bool, AdminError> {
            match role {
                "broken" => Err(AdminError::unavailable("the database system is starting up")),
                "admin" => Ok(true),
                "monitor" => Ok(needs == Needs::Monitor),
                "backups" => Ok(needs == Needs::Backup),
                _ => Ok(false),
            }
        }
    }

    fn req(method: Method, target: &str, body: &str) -> HttpRequest {
        let text = format!(
            "{} {target} HTTP/1.1\r\nHost: node\r\nContent-Length: {}\r\n\r\n{body}",
            if method == Method::Get { "GET" } else { "POST" },
            body.len()
        );
        admin_http::parse_request(text.as_bytes()).unwrap().unwrap()
    }

    fn did(r: &HttpResponse) -> String {
        assert_eq!(
            (r.status, r.content_type),
            (200, JSON),
            "{:?}",
            String::from_utf8_lossy(&r.body)
        );
        let d = media::decode(&r.body, Format::Relaxed).unwrap();
        let Some(Value::String(s)) = d.get("did") else { panic!("{d:?}") };
        s.clone()
    }

    #[test]
    fn the_heap_profile_route_reads_its_rate() {
        // `/debug/heap` with no engine answers an empty profile; a rate that is no number is
        // refused before it reaches the engine, and a POST is no method of the route.
        let b = Fake::default();
        let r = route(&req(Method::Get, HEAP, ""), &b);
        assert_eq!((r.status, r.body.len()), (200, 0));
        assert_eq!(route(&req(Method::Get, "/debug/heap?rate=4096", ""), &b).status, 200);
        assert_eq!(route(&req(Method::Get, "/debug/heap?rate=many", ""), &b).status, 400);
        assert_eq!(route(&req(Method::Post, HEAP, ""), &b).status, 405);
    }

    #[test]
    fn the_memory_report_route_answers_a_get_alone() {
        // `/debug/memory` with no engine answers an empty report, and a POST is no method of
        // the route.
        let b = Fake::default();
        let r = route(&req(Method::Get, MEMORY, ""), &b);
        assert_eq!((r.status, r.body.len()), (200, 0));
        assert_eq!(route(&req(Method::Post, MEMORY, ""), &b).status, 405);
    }

    #[test]
    fn each_route_reaches_its_operation() {
        let b = Fake::default();
        assert_eq!(did(&route(&req(Method::Get, NODES, ""), &b)), "nodes");
        assert_eq!(did(&route(&req(Method::Get, RANGES, ""), &b)), "ranges");
        let r = route(&req(Method::Get, "/admin/ranges?table=db.public.t", ""), &b);
        assert_eq!(did(&r), "Ranges(\"db.public.t\")");
        let r = route(&req(Method::Post, "/admin/ranges/7/split", ""), &b);
        assert_eq!(did(&r), "split 7");
        assert_eq!(did(&route(&req(Method::Post, "/admin/ranges/7/merge", ""), &b)), "merge 7");
        let relocate = req(Method::Post, "/admin/ranges/7/relocate?core=3", "");
        assert_eq!(did(&route(&relocate, &b)), "relocate 7 3");
        let no_core = route(&req(Method::Post, "/admin/ranges/7/relocate", ""), &b);
        assert_eq!(no_core.status, 400);
        assert_eq!(did(&route(&req(Method::Get, "/admin/config/x", ""), &b)), "get x");
        let r = route(&req(Method::Post, "/admin/config/x", r#"{"a": 1}"#), &b);
        assert_eq!(did(&r), "set x 1");
        assert_eq!(did(&route(&req(Method::Post, TOKENS, ""), &b)), "token 3600");
        assert_eq!(did(&route(&req(Method::Post, "/admin/tokens?ttl=60", ""), &b)), "token 60");
        assert_eq!(did(&route(&req(Method::Post, CERT_ROTATE, ""), &b)), "rotate");
        assert_eq!(did(&route(&req(Method::Post, "/admin/nodes/3/drain", ""), &b)), "drain 3");
        assert_eq!(did(&route(&req(Method::Post, "/admin/nodes/3/remove", ""), &b)), "remove 3");
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let drain = parse(&words(&["node", "drain", "3"])).map(|o| o.action);
        assert_eq!(drain, Ok(AdminAction::Node { node: 3, drain: true }));
        let remove = parse(&words(&["node", "remove", "3"])).map(|o| o.action);
        assert_eq!(remove, Ok(AdminAction::Node { node: 3, drain: false }));
        assert_eq!(parse(&words(&["node", "drain", "x"])).unwrap_err(), "not a node: x");
        assert!(parse(&words(&["node", "stop", "3"])).is_err());
        assert_eq!(route(&req(Method::Get, CERT_ROTATE, ""), &b).status, 405);
        let args: Vec<String> = ["cert", "rotate"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&args).map(|o| o.action), Ok(AdminAction::CertRotate));
    }

    #[test]
    fn health_and_metrics_have_their_formats() {
        let up = Fake::default();
        let r = route(&req(Method::Get, HEALTHZ, ""), &up);
        assert_eq!((r.status, r.body.len()), (200, 0));
        let down = Fake { down: true, ..Fake::default() };
        assert_eq!(route(&req(Method::Get, HEALTHZ, ""), &down).status, 503);
        let r = route(&req(Method::Get, METRICS, ""), &up);
        assert_eq!(
            (r.status, r.content_type, r.body.as_slice()),
            (200, PROMETHEUS, &b"teseladb_up 1\n"[..])
        );
    }

    #[test]
    fn unreadable_certificate_files_name_their_option() {
        let dir = std::env::temp_dir().join(format!("teseladb-admin-pem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.pem");
        std::fs::write(&bad, "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n")
            .unwrap();
        let creds = |key: &std::path::Path, ca: &std::path::Path| AdminCredentials {
            dbpath: dir.clone(),
            certificate_key_file: Some(key.to_path_buf()),
            ca_file: Some(ca.to_path_buf()),
        };
        let e = creds(&bad, &bad).client().unwrap_err();
        assert!(e.starts_with(&format!("--{TLS_CERTIFICATE_KEY_FILE} ")), "{e}");
        // A good certificate and key, with a CA file that does not parse.
        let key = teseladb_x509::PrivateKey::ed25519(&[4; 32]);
        let name = teseladb_x509::Name::build(&[(teseladb_x509::oid::COMMON_NAME, "ops")]);
        let params = teseladb_x509::generate::CertificateParams::node([6; 16], name, 0, 1 << 40);
        let cert = teseladb_x509::generate::self_signed(&params, &key).unwrap();
        let good = dir.join("good.pem");
        let pem = teseladb_x509::pem::encode("PRIVATE KEY", &key.to_pkcs8());
        std::fs::write(&good, format!("{}{pem}", cert.to_pem())).unwrap();
        let e = creds(&good, &bad).client().unwrap_err();
        assert!(e.starts_with(&format!("--{TLS_CA_FILE} ")), "{e}");
        assert!(creds(&good, &good).client().unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_requests_get_their_status() {
        let b = Fake::default();
        let status = |m, t: &str, body: &str| route(&req(m, t, body), &b).status;
        assert_eq!(status(Method::Get, "/nothing", ""), 404);
        assert_eq!(status(Method::Post, NODES, ""), 405);
        assert_eq!(status(Method::Post, HEALTHZ, ""), 405);
        assert_eq!(status(Method::Post, METRICS, ""), 405);
        assert_eq!(status(Method::Post, RANGES, ""), 405);
        assert_eq!(status(Method::Get, TOKENS, ""), 405);
        assert_eq!(status(Method::Get, CERT_ROTATE, ""), 405);
        assert_eq!(status(Method::Post, "/admin/ranges/7", ""), 404);
        assert_eq!(status(Method::Get, "/admin/ranges/7/split", ""), 405);
        assert_eq!(status(Method::Post, "/admin/ranges/x/split", ""), 400);
        assert_eq!(status(Method::Post, "/admin/ranges/7/cut", ""), 404);
        assert_eq!(status(Method::Get, "/admin/nodes/3/drain", ""), 405);
        assert_eq!(status(Method::Post, "/admin/nodes/3/stop", ""), 404);
        assert_eq!(status(Method::Post, "/admin/nodes/3", ""), 404);
        assert_eq!(status(Method::Post, "/admin/nodes/x/drain", ""), 400);
        assert_eq!(status(Method::Post, "/admin/nodes/99/drain", ""), 404);
        assert_eq!(status(Method::Post, "/admin/config/x", "[1]"), 400);
        assert_eq!(status(Method::Post, "/admin/tokens?ttl=x", ""), 400);
        let r = route(&req(Method::Post, "/admin/ranges/99/split", ""), &b);
        assert_eq!(r.status, 404);
        let d = media::decode(&r.body, Format::Relaxed).unwrap();
        assert_eq!(d.get("error"), Some(&Value::String("no range 99".into())));
        assert!(b.calls.lock().unwrap().is_empty(), "no operation ran");
    }

    #[test]
    fn each_caller_reaches_what_its_privileges_allow() {
        let b = Fake::default();
        let status = |c: &Caller, t: &str| answer(&req(Method::Get, t, ""), c, &b).status;
        let user = |n: &str| Caller::User(n.to_owned());
        for c in [Caller::Open, Caller::Member, user("CN=admin")] {
            assert_eq!((status(&c, METRICS), status(&c, NODES)), (200, 200), "{c:?}");
        }
        assert_eq!(
            (status(&user("CN=monitor"), METRICS), status(&user("CN=monitor"), NODES)),
            (200, 200)
        );
        let tokens = "/admin/config/x";
        assert_eq!(
            (status(&user("CN=monitor"), tokens), status(&user("CN=admin"), tokens)),
            (403, 200)
        );
        assert_eq!(
            (status(&user("CN=nobody"), METRICS), status(&user("CN=nobody"), NODES)),
            (403, 403)
        );
        assert_eq!(
            (status(&Caller::Anonymous, METRICS), status(&Caller::Anonymous, NODES)),
            (401, 401)
        );
        assert_eq!(status(&user("CN=broken"), NODES), 503);
        // `/healthz` needs nothing.
        assert_eq!(status(&Caller::Anonymous, HEALTHZ), 200);
        let r = answer(&req(Method::Get, tokens, ""), &user("CN=monitor"), &b);
        let d = media::decode(&r.body, Format::Relaxed).unwrap();
        assert_eq!(
            d.get("error"),
            Some(&Value::String(
                "CN=monitor is not authorized: /admin/config/x needs a superuser".into()
            ))
        );
        assert_eq!(b.calls.lock().unwrap().len(), 5, "only the allowed requests ran");
    }

    #[test]
    fn the_caller_goes_down_to_a_backup_and_a_parameter_change() {
        let b = Fake::default();
        let user = Caller::User("CN=admin".to_owned());
        let set = req(Method::Post, "/admin/config/x", r#"{"a": 1}"#);
        let begin = req(Method::Post, "/admin/backup", "");
        assert_eq!(answer(&set, &user, &b).status, 200);
        assert_eq!(answer(&begin, &user, &b).status, 200);
        assert_eq!(answer(&set, &Caller::Open, &b).status, 200);
        assert_eq!(answer(&begin, &Caller::Member, &b).status, 200);
        let admin = Some("CN=admin".to_owned());
        assert_eq!(*b.callers.lock().unwrap(), vec![admin.clone(), admin, None, None]);
    }

    #[test]
    fn a_backup_needs_its_roles_and_a_restore_the_certificate_of_a_node() {
        let b = Fake::default();
        let user = |n: &str| Caller::User(n.to_owned());
        let status = |m: Method, c: &Caller, t: &str| answer(&req(m, t, ""), c, &b).status;
        let fetch = "/admin/backup/7/0?at=1.1&start=06&end=07";
        for (who, may) in [("CN=backups", true), ("CN=admin", true), ("CN=monitor", false)] {
            assert_eq!(status(Method::Post, &user(who), "/admin/backup") == 200, may, "{who}");
            assert_eq!(status(Method::Get, &user(who), fetch) == 200, may, "{who}");
        }
        // Not even a superuser restores: a cluster that waits has no roles, and one that has them does not wait.
        let held = "/admin/restore/7/1";
        assert_eq!(status(Method::Get, &user("CN=admin"), held), 403);
        assert_eq!(status(Method::Get, &Caller::Anonymous, held), 401);
        for c in [Caller::Member, Caller::Open] {
            assert_eq!(status(Method::Get, &c, held), 200, "{c:?}");
        }
        let r = answer(&req(Method::Post, "/admin/backup", ""), &user("CN=monitor"), &b);
        let d = media::decode(&r.body, Format::Relaxed).unwrap();
        let says = "CN=monitor is not authorized: /admin/backup needs a member of pg_read_all_data and pg_checkpoint";
        assert_eq!(d.get("error"), Some(&Value::String(says.into())));
    }

    #[test]
    fn the_text_form_has_a_line_per_node_or_range_and_the_bare_token() {
        let node = |id: i64, voter: bool, learner: bool, state: &str| {
            Value::Document(
                Document::new()
                    .with("_id", id)
                    .with("voter", voter)
                    .with("learner", learner)
                    .with("state", state),
            )
        };
        let nodes = Document::new().with("group0Leader", 2i64).with(
            "nodes",
            Value::Array(vec![
                node(1, true, false, "active"),
                node(2, true, false, "active"),
                node(3, false, true, "active"),
                node(4, false, false, "draining"),
                node(5, false, false, "removed"),
                7i64.into(),
            ]),
        );
        assert_eq!(
            text(&AdminAction::Nodes, Some(&nodes), b""),
            "1\tvoter\n2\tvoter\tGroup 0 leader\n3\tlearner\n4\t-\tdraining\n5\t-\tremoved\n"
        );
        let range = Document::new()
            .with("_id", 4i64)
            .with("start", "a")
            .with("end", "b")
            .with("core", 1i64)
            .with("voters", Value::Array(vec![1i64.into()]));
        let ranges = Document::new().with("ranges", Value::Array(vec![Value::Document(range)]));
        let line = text(&AdminAction::Ranges, Some(&ranges), b"");
        assert!(line.starts_with("4\t[") && line.contains("core 1"), "{line}");
        assert_eq!(text(&AdminAction::Ranges, None, b""), "");
        // Each replica of the node shows its role, applied and commit index and snapshot state,
        // also one on another core than the descriptor's (025 drivers' battery, 2-12-2026).
        let stuck = crate::data::DataStatus {
            role: Some(teseladb_raft::Role::Follower),
            commit: 12,
            awaiting_snapshot: true,
            waiting_data: true,
            wanted: Some(0),
            ..crate::data::DataStatus::default()
        };
        let led = crate::data::DataStatus {
            role: Some(teseladb_raft::Role::Leader),
            applied: 9,
            commit: 9,
            snapshot_index: 4,
            moving: Some("read-running"),
            lingering: true,
            ..crate::data::DataStatus::default()
        };
        let range = Document::new().with("_id", 34i64).with("core", 10i64).with(
            "replicas",
            Value::Array(vec![replica_value(10, &stuck), replica_value(9, &led)]),
        );
        let ranges = Document::new().with("ranges", Value::Array(vec![Value::Document(range)]));
        let line = text(&AdminAction::Ranges, Some(&ranges), b"");
        assert!(
            line.contains(
                "\treplica core 10 follower applied 0/12 snapshot 0 awaiting-snapshot waiting-data \
                 wants 0\t"
            ),
            "{line}"
        );
        assert!(
            line.ends_with(
                "\treplica core 9 leader applied 9/9 snapshot 4 lingering moving read-running\n"
            ),
            "{line}"
        );
        let ttl = Duration::from_secs(60);
        let token = Document::new().with("token", "abc");
        assert_eq!(text(&AdminAction::TokenCreate { ttl }, Some(&token), b""), "abc\n");
        let odd = Document::new().with("token", 5i64);
        assert_eq!(text(&AdminAction::TokenCreate { ttl }, Some(&odd), b""), "5\n");
        assert_eq!(text(&AdminAction::CertRotate, None, b""), "certificates rotated\n");
        let words = |w: &[&str]| parse(&w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert!(words(&["topology", "set", "replicaset"]).is_err());
        // `metrics` prints Prometheus' text as the port gives it.
        let metrics = parse(&["metrics".to_owned()]).map(|o| o.action);
        assert_eq!(metrics, Ok(AdminAction::Metrics));
        assert_eq!(text(&AdminAction::Metrics, None, b"a 1\nb 2\n"), "a 1\nb 2\n");
        let drain = AdminAction::Node { node: 3, drain: true };
        assert_eq!(text(&drain, None, b""), "node 3 draining\n");
        let remove = AdminAction::Node { node: 3, drain: false };
        assert_eq!(text(&remove, None, b""), "node 3 removed\n");
        assert_eq!(text(&AdminAction::Merge { range: 3 }, None, b"{\"ok\": 1}"), "{\"ok\": 1}\n");
        let relocate = AdminAction::Relocate { range: 3, core: 1 };
        assert_eq!(text(&relocate, None, b"{\"ok\": 1}"), "{\"ok\": 1}\n");
    }

    #[test]
    fn the_nodes_route_and_its_text_tell_a_non_voting_node_from_a_joining_learner() {
        let v = crate::logic::Group0View {
            voters: vec![NodeId(1)],
            learners: vec![NodeId(2), NodeId(3)],
            nodes: vec![NodeId(1), NodeId(2), NodeId(3)],
            non_voting: vec![NodeId(3)],
            ..Default::default()
        };
        let entries: Vec<Value> = v.nodes.iter().map(|n| node_entry(&v, *n)).collect();
        let Value::Document(third) = &entries[2] else { panic!("{entries:?}") };
        assert_eq!(third.get("nonVoting"), Some(&Value::Boolean(true)));
        assert_eq!(third.get("learner"), Some(&Value::Boolean(true)));
        assert_eq!(third.get("state"), Some(&Value::from("active")));
        let Value::Document(second) = &entries[1] else { panic!("{entries:?}") };
        assert_eq!(second.get("nonVoting"), Some(&Value::Boolean(false)));
        let answer = Document::new()
            .with("group0Leader", node_value(NodeId(1)))
            .with("nodes", Value::Array(entries));
        assert_eq!(
            text(&AdminAction::Nodes, Some(&answer), b""),
            "1\tvoter\tGroup 0 leader\n2\tlearner\n3\tlearner\tnon-voting\n"
        );
    }

    #[test]
    fn help_prints_the_usage_and_a_mark_that_does_not_read_is_a_usage_error() {
        let words = |w: &[&str]| parse(&w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let all: [&[&str]; 4] = [&["help"], &["--help"], &["-h"], &["--node", "h:1", "help"]];
        for asked in all {
            assert_eq!(words(asked).map(|o| o.action), Ok(AdminAction::Help), "{asked:?}");
        }
        let o = words(&["help"]).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run(&o, &mut out, &mut err), 0);
        assert_eq!(String::from_utf8(out).unwrap(), format!("{}\n", *ADMIN_USAGE));
        assert!(err.is_empty());
        // An unknown subcommand is still the usage as an error (exit code 2 in `crate::run`).
        assert_eq!(words(&["nothing"]).map(|o| o.action), Err((*ADMIN_USAGE).to_owned()));
        // `backup --at`: a mark, `now`, or nothing; anything else before the node is asked.
        let backup = |at: &str| words(&["backup", "--at", at, "--out", "d"]).map(|o| o.action);
        assert_eq!(
            backup("12.3"),
            Ok(AdminAction::Backup { at: Some("12.3".into()), out: "d".into() })
        );
        assert_eq!(
            backup("now"),
            Ok(AdminAction::Backup { at: Some("now".into()), out: "d".into() })
        );
        let bad = backup("yesterday").unwrap_err();
        assert!(bad.starts_with("not a mark: yesterday"), "{bad}");
        assert!(words(&["backup", "--at", "1.2"]).unwrap_err().contains("--out"));
    }

    #[test]
    fn run_reports_what_keeps_it_from_the_node() {
        // Its exchanges run on an engine of its own, in its turn.
        let _engine = crate::outbound::test_engine::scoped();
        let dir = std::env::temp_dir().join(format!("teseladb-admin-run-{}", std::process::id()));
        let tls = AdminCredentials {
            dbpath: dir.join("none"),
            certificate_key_file: None,
            ca_file: None,
        };
        // A port nobody listens on: a listener bound and dropped leaves it free.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let mut o =
            AdminOpts { node: free.to_string(), json: false, action: AdminAction::Nodes, tls };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(run(&o, &mut out, &mut err), 1);
        let e = String::from_utf8(err).unwrap();
        assert!(e.starts_with(&format!("teseladb admin: cannot reach {free}")), "{e}");
        o.tls.certificate_key_file = Some(dir.join("missing.pem"));
        let mut err = Vec::new();
        assert_eq!(run(&o, &mut out, &mut err), 1);
        let e = String::from_utf8(err).unwrap();
        assert!(e.contains("--tlsCertificateKeyFile") && e.contains("missing.pem"), "{e}");
        assert!(out.is_empty());
    }
}
