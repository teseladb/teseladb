//! The port of Flight SQL (025 FR-076, FR-078, FR-079): `--flight-port` (27310) on the addresses of `--sql-bind`,
//! gRPC over the HTTP/2 of `teseladb-http` with the node's TLS (ALPN `h2`), or HTTP/2 by prior knowledge with
//! `--insecure`. Its service is `teseladb-sqlwire`'s state machine ([`teseladb_sqlwire::flight::service`]); its
//! statements run as the `sql` command of the drivers' port with the call's user ([`super::ports`]).
//!
//! Each call carries its credential as a request of the HTTP port does (019 FR-015): an API key or an OIDC token in
//! `authorization`, or the client's certificate; nothing else (`Handshake` answers `UNIMPLEMENTED`). A user of a
//! tenant with `httpEnabled` off gets `UNAUTHENTICATED`. The connection counts among the clients' port's
//! (`net.maxIncomingConnections`) and, from its first call that signs in, among its tenant's (`maxConnections`).
//!
//! A connection is a task of the shard that accepted it: its reader feeds HTTP/2 and starts each call as a task, its
//! writer sends what HTTP/2 has to send. A call's work runs in an engine thread of the shard ([`crate::engine_jobs`]);
//! the calls of a connection take its service (its prepared statements) one at a time, and a `DoGet` then sends its
//! messages as the statement's batches come, each read in an engine thread. `grpc-timeout` is the statement's
//! `maxTimeMS`; a stream the client resets stops and its cursor is killed.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use teseladb::engine::core::condition_variable::ConditionVariable;
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{
    ExceptionPtr, Future, make_exception_future, make_ready_future,
};
use teseladb::engine::core::iostream::DataSink;
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::timer::{Clock, SteadyClockType, SteadyTimePoint};
use teseladb::engine::net::api::ConnectedSocketInputStreamConfig;
use teseladb_auth::audit_param::Transport;
use teseladb_bson::{Document, Value};
use teseladb_columns::array::RecordBatch;
use teseladb_columns::schema::{Schema, SchemaRef};
use teseladb_http::grpc::{self, Code, Status};
use teseladb_http::http1::Request;
use teseladb_http::http2::Protocol;
use teseladb_http::server::{Conn, Incoming, Settings};
use teseladb_rest::api::Executor;
use teseladb_sqlwire::flight::service::{
    Answer, Batches, FlightEngine, FlightService, FlightStream, InfoValue, PATTERN_ESCAPE,
    TableEntry,
};

use super::ports::{
    self, ArrowRows, Cursor, Failure, NO_DATABASE, Started, describe_text, is_query,
};
use crate::backend::{NodeHandle, ServerBackend};
use crate::client_listener::NodeState;
use crate::http_listener::Caller;
use crate::rest_executor::{
    Credential, NodeExecutor, Surface, authenticate, tenant_switch, touch_later,
};
use crate::shard_port::{Link, Port, PortConfig, packet};
use crate::shard_tls::{Policy, ShardTls};
use crate::tls_port::TlsPort;

/// The default `--flight-port`.
pub const DEFAULT_FLIGHT_PORT: u16 = 27_310;
/// The name of the port in its errors.
pub const PORT_NAME: &str = "Flight SQL port";
/// The service of Flight.
pub const SERVICE: &str = "arrow.flight.protocol.FlightService";
/// The metadata of a call that names the database of the names without one.
pub const DATABASE_HEADER: &str = "database";
/// The node's one catalog, as Flight SQL lists it.
pub const CATALOG: &str = "teseladb";
/// The protocols the port offers by ALPN.
const ALPN_H2: &[u8] = b"h2";
/// How long a connection may take to send its first bytes and end its TLS handshake.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Most connections open at once on the port before `--maxConns` counts them.
const MAX_CONNECTIONS: usize = 10_000;
/// The identifiers of Flight SQL's own information (`SqlInfo` of its definition).
const INFO_SERVER_NAME: u32 = 0;
const INFO_SERVER_VERSION: u32 = 1;
const INFO_FORMAT_VERSION: u32 = 2;
const INFO_READ_ONLY: u32 = 3;
const INFO_SQL: u32 = 4;
const INFO_SUBSTRAIT: u32 = 5;
const INFO_TRANSACTION: u32 = 8;
const INFO_CANCEL: u32 = 9;
const INFO_BULK_INGESTION: u32 = 10;
const INFO_INGEST_TRANSACTIONS: u32 = 11;
const INFO_DDL_CATALOG: u32 = 500;
const INFO_DDL_SCHEMA: u32 = 501;
const INFO_DDL_TABLE: u32 = 502;
const INFO_IDENTIFIER_QUOTE: u32 = 504;
const INFO_ALL_TABLES_SELECTABLE: u32 = 506;
const INFO_SEARCH_STRING_ESCAPE: u32 = 513;
const INFO_EXTRA_NAME_CHARACTERS: u32 = 514;
const INFO_COLUMN_ALIASING: u32 = 515;
const INFO_NULL_PLUS_NULL_IS_NULL: u32 = 516;
const INFO_TABLE_CORRELATION_NAMES: u32 = 518;
const INFO_DIFFERENT_TABLE_CORRELATION_NAMES: u32 = 519;
const INFO_EXPRESSIONS_IN_ORDER_BY: u32 = 520;
const INFO_ORDER_BY_UNRELATED: u32 = 521;
const INFO_SCHEMA_TERM: u32 = 529;
const INFO_CATALOG_TERM: u32 = 531;
const INFO_CATALOG_AT_START: u32 = 532;
const INFO_SELECT_FOR_UPDATE: u32 = 536;
const INFO_STORED_PROCEDURES: u32 = 537;
const INFO_CORRELATED_SUBQUERIES: u32 = 539;
const INFO_DEFAULT_ISOLATION: u32 = 562;
const INFO_TRANSACTIONS_SUPPORTED: u32 = 563;
const INFO_DDL_COMMITS_TRANSACTION: u32 = 565;
const INFO_DDL_IN_TRANSACTION_IGNORED: u32 = 566;
const INFO_BATCH_UPDATES: u32 = 572;
const INFO_SAVEPOINTS: u32 = 573;
const INFO_NAMED_PARAMETERS: u32 = 574;
const INFO_STORED_FUNCTIONS_CALL_SYNTAX: u32 = 576;
/// `SQL_SUPPORTED_TRANSACTION_NONE` and `SQL_TRANSACTION_NONE`: the SQL of the node reads outside transactions.
const NO_TRANSACTIONS: i32 = 0;
/// The version of the columnar format's library the node's columns crate was brought from (FR-002), which clients
/// show as the server's version of the format.
const FORMAT_VERSION: &str = "60.1.0";
/// What the reader asks of the socket at a time.
const INPUT: ConnectedSocketInputStreamConfig = ConnectedSocketInputStreamConfig {
    buffer_size: 16 << 10,
    min_buffer_size: 512,
    max_buffer_size: 128 << 10,
};
/// The output stream's buffer: unused, the sink is detached before any write.
const OUTPUT: usize = 8 << 10;

/// What the port of Flight SQL needs.
#[derive(Clone, Debug)]
pub struct FlightPortConfig {
    /// Addresses to listen on (`--sql-bind` with `--flight-port`).
    pub addrs: Vec<SocketAddr>,
    /// TLS, with HTTP/2 by ALPN; `None` with `--insecure`.
    pub tls: Option<TlsPort>,
    /// The settings of each HTTP/2 connection.
    pub settings: Settings,
}

/// What every connection of the port shares: the node and its credentials.
pub struct FlightNode {
    handle: NodeHandle,
    state: Arc<dyn NodeState>,
    /// Calls need a credential (a node started without `--insecure`).
    auth: bool,
    oidc: Option<Arc<crate::oidc_client::Oidc>>,
    mechanisms: Vec<teseladb_auth::sasl::SaslMechanism>,
    /// The open connections of the clients' port, which this port's count in.
    open: Arc<AtomicUsize>,
    /// `--maxConns`.
    max: usize,
}

impl FlightNode {
    /// The node of `handle`; `auth` asks each call for a credential, which the OIDC providers `oidc` and the
    /// mechanisms `mechanisms` take as on the HTTP port; its connections count in `open` up to `max`.
    #[must_use]
    pub fn new(
        handle: NodeHandle,
        state: Arc<dyn NodeState>,
        auth: bool,
        (oidc, mechanisms): (
            Option<Arc<crate::oidc_client::Oidc>>,
            Vec<teseladb_auth::sasl::SaslMechanism>,
        ),
        (open, max): (Arc<AtomicUsize>, usize),
    ) -> FlightNode {
        FlightNode { handle, state, auth, oidc, mechanisms, open, max }
    }

    fn executor(&self) -> NodeExecutor {
        let seed = random_seed();
        let backend = ServerBackend::new(self.handle.clone(), seed)
            .with_oidc(self.oidc.clone())
            .with_sql_port(super::metrics::Port::Flight);
        let mut exec = NodeExecutor::new(&self.handle, backend, self.state.clone());
        exec.auth_state().mechanisms.clone_from(&self.mechanisms);
        exec
    }
}

fn random_seed() -> u64 {
    let mut b = [0u8; 8];
    let _filled = teseladb_sys::fill_random(&mut b);
    let clock = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    u64::from_le_bytes(b) ^ clock
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The port running on every shard.
#[derive(Clone, Debug)]
pub struct FlightPort {
    port: Port,
    tls: ShardTls,
}

impl FlightPort {
    /// Listens on the addresses of `cfg` on every shard and serves the calls with `node`. Runs on shard 0.
    ///
    /// # Errors
    ///
    /// A failed future when an address does not listen.
    pub fn start(cfg: FlightPortConfig, node: Arc<FlightNode>) -> Future<FlightPort> {
        let tls = match &cfg.tls {
            Some(port) => ShardTls::new(port, Some(vec![ALPN_H2.to_vec()]), Policy::ByMode),
            None => ShardTls::plain(),
        };
        let settings = cfg.settings;
        let make: crate::shard_port::MakeHandler = Arc::new(move || {
            let node = node.clone();
            let h: crate::shard_port::Handler =
                Rc::new(move |link: Link| serve(link, node.clone(), settings));
            h
        });
        let port_cfg = PortConfig {
            name: PORT_NAME,
            addrs: cfg.addrs,
            tls: tls.clone(),
            handshake: HANDSHAKE,
            max_connections: MAX_CONNECTIONS,
        };
        Port::start(port_cfg, make)
            .then(move |port| -> Result<FlightPort, ExceptionPtr> { Ok(FlightPort { port, tls }) })
    }

    /// The addresses it listens on.
    #[must_use]
    pub fn addrs(&self) -> &[SocketAddr] {
        self.port.addrs()
    }

    /// Its TLS on the shards, which a rotation publishes to.
    #[must_use]
    pub fn tls(&self) -> &ShardTls {
        &self.tls
    }

    /// Stops listening and closes the open connections; resolves once they ended.
    pub fn stop(&self) -> Future<()> {
        self.port.stop()
    }
}

/// The open connections of the port on the node now, and those it took since it started.
static OPEN: AtomicUsize = AtomicUsize::new(0);
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The lines of `/metrics` of the port's connections (FR-086).
pub fn metrics(out: &mut String) {
    use std::fmt::Write;
    let (open, taken) = (OPEN.load(Ordering::Relaxed), TAKEN.load(Ordering::Relaxed));
    let _ = writeln!(out, "teseladb_sql_connections{{port=\"flight\"}} {open}");
    let _ = writeln!(out, "teseladb_sql_connections_total{{port=\"flight\"}} {taken}");
}

/// A connection counted among the open ones while it lives.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        OPEN.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One connection's state, shared by its tasks and its calls.
struct Ctx {
    node: Arc<FlightNode>,
    caller: Caller,
    link: Link,
    conn: RefCell<Conn>,
    /// Its prepared statements.
    service: RefCell<FlightService>,
    /// A call holds the service.
    busy: Cell<bool>,
    /// Wakes a call waiting for the service.
    free: Pin<Rc<ConditionVariable>>,
    /// The cancellation of each call running, by stream.
    cancels: RefCell<BTreeMap<u32, Arc<AtomicBool>>>,
    /// The ticket of each `DoGet` streaming, by stream, which `CancelFlightInfo` stops by its tickets.
    tickets: RefCell<BTreeMap<u32, Vec<u8>>>,
    /// The tenants the connection counts for: each call's credential counts it in its own tenant once (FR-079).
    counted: RefCell<BTreeSet<u32>>,
    ended: Cell<bool>,
    dirty: Cell<bool>,
    write: Pin<Rc<ConditionVariable>>,
    /// Wakes the task that closes the connection once it stays idle past its deadline.
    deadline: Pin<Rc<ConditionVariable>>,
    /// The most bytes of a message of a call ([`max_incoming`]).
    max_incoming: usize,
}

/// The most bytes of a message of a call: what a body of the HTTP port takes (019 FR-003), as the contract of HTTP
/// and Flight of 025 says, and not the 4 MiB gRPC takes by default: a long statement or the parameters of `DoPut`
/// may pass that.
fn max_incoming(settings: &Settings) -> usize {
    settings.http2.max_body
}

impl Ctx {
    fn kick(&self) {
        self.dirty.set(true);
        self.write.signal();
    }

    fn end(&self) {
        if self.ended.replace(true) {
            return;
        }
        for (_, c) in std::mem::take(&mut *self.cancels.borrow_mut()) {
            c.store(true, Ordering::Relaxed);
        }
        self.write.signal();
        self.free.broadcast();
        self.deadline.signal();
        let mut s = self.link.socket.borrow_mut();
        s.shutdown_input();
        s.shutdown_output();
    }

    /// Starts the answer of call `id`: status 200 and the media type of gRPC.
    fn head(&self, id: u32) {
        if self.ended.get() {
            return;
        }
        self.conn.borrow_mut().start_stream(id, 200, &grpc::response_headers());
        self.kick();
    }

    /// Sends message `payload` of call `id` with its prefix.
    fn message(&self, id: u32, payload: &[u8]) {
        if self.ended.get() {
            return;
        }
        let mut framed = Vec::with_capacity(grpc::PREFIX + payload.len());
        grpc::write_message(payload, &mut framed);
        let mut c = self.conn.borrow_mut();
        c.touch(now_ms());
        c.stream(id, &framed);
        drop(c);
        self.kick();
    }

    /// Ends call `id` with `status`.
    fn finish(&self, id: u32, status: &Status) {
        self.cancels.borrow_mut().remove(&id);
        self.tickets.borrow_mut().remove(&id);
        if self.ended.get() {
            return;
        }
        self.conn.borrow_mut().end_stream_with_trailers(id, &status.trailers());
        self.kick();
    }
}

/// One connection.
fn serve(link: Link, node: Arc<FlightNode>, settings: Settings) -> Future<()> {
    // Past `--maxConns` (with the clients' port's) a connection closes at once, as there.
    if node.state.closed() || node.open.load(Ordering::Acquire) >= node.max {
        let mut s = link.socket.borrow_mut();
        s.shutdown_input();
        s.shutdown_output();
        return make_ready_future(());
    }
    node.open.fetch_add(1, Ordering::AcqRel);
    OPEN.fetch_add(1, Ordering::Relaxed);
    TAKEN.fetch_add(1, Ordering::Relaxed);
    let counted = Counted(node.open.clone());
    // gRPC is HTTP/2: by ALPN over TLS, by prior knowledge in clear.
    let protocol = link.tls.as_ref().map(|_| Protocol::Http2);
    let caller = Caller {
        peer: link.peer,
        certificates: link.tls.as_ref().map(|t| t.peer_certificates()).unwrap_or_default(),
        tls: link.tls.is_some(),
    };
    let streams = {
        let mut s = link.socket.borrow_mut();
        s.input(INPUT).detach().and_then(|i| Ok((i, s.output(OUTPUT).detach()?)))
    };
    let (mut input, output) = match streams {
        Ok(s) => s,
        Err(e) => return make_exception_future(e),
    };
    let ctx = Rc::new(Ctx {
        node,
        caller,
        link,
        conn: RefCell::new(Conn::new(protocol, settings, now_ms())),
        service: RefCell::new(FlightService::default()),
        busy: Cell::new(false),
        free: Rc::pin(ConditionVariable::new()),
        cancels: RefCell::new(BTreeMap::new()),
        tickets: RefCell::new(BTreeMap::new()),
        counted: RefCell::new(BTreeSet::new()),
        ended: Cell::new(false),
        dirty: Cell::new(true),
        write: Rc::pin(ConditionVariable::new()),
        deadline: Rc::pin(ConditionVariable::new()),
        max_incoming: max_incoming(&settings),
    });
    let writer = writer(ctx.clone(), output);
    let deadline = deadline(ctx.clone());
    make_coroutine(async move {
        let _counted = counted;
        while !ctx.ended.get() {
            let bytes = match input.get().await {
                Ok(b) if !b.empty() => b,
                _ => break,
            };
            let incoming = ctx.conn.borrow_mut().feed(bytes.as_slice(), now_ms());
            for i in incoming {
                start(&ctx, i);
            }
            ctx.kick();
            // The bytes move the deadline (the header timeout of a request not whole yet starts at its first
            // byte): the deadline task looks at it again.
            ctx.deadline.signal();
        }
        ctx.end();
        let _ = writer.await;
        let _ = deadline.await;
        for tenant in std::mem::take(&mut *ctx.counted.borrow_mut()) {
            ctx.node.handle.routes.limiter().disconnect(tenant);
        }
        Ok(())
    })
}

/// Sends what HTTP/2 has to send until the connection ends.
fn writer(ctx: Rc<Ctx>, mut sink: DataSink) -> Future<()> {
    make_coroutine(async move {
        loop {
            if !ctx.dirty.get() && !ctx.ended.get() {
                let _ = ctx.write.as_ref().wait().await;
            }
            if ctx.ended.get() {
                break;
            }
            ctx.dirty.set(false);
            let out = ctx.conn.borrow_mut().take_output();
            if !out.is_empty() && sink.put(packet(out)).await.is_err() {
                ctx.end();
                break;
            }
            if ctx.conn.borrow().is_closed() && ctx.cancels.borrow().is_empty() && !ctx.dirty.get()
            {
                ctx.end();
                break;
            }
        }
        Ok(())
    })
}

/// How often the deadline task looks again at a connection past its deadline with a call still running.
const RECHECK: Duration = Duration::from_secs(1);

/// Whether a connection whose deadline is `due_ms` closes at `now_ms`: past it with no call running. The deadline is
/// the HTTP port's (`teseladb_http::limits`): `IDLE_TIMEOUT_MS` after the last activity, `HEADER_TIMEOUT_MS` after
/// the first byte of a request not whole yet, so a Flight SQL session idles out and a slow sender is cut as on the
/// HTTP port.
fn idle_past(due_ms: u64, calls_running: bool, now_ms: u64) -> bool {
    !calls_running && now_ms >= due_ms
}

/// Ends the connection when it stays idle past its deadline with no call running.
fn deadline(ctx: Rc<Ctx>) -> Future<()> {
    make_coroutine(async move {
        while !ctx.ended.get() {
            let due = ctx.conn.borrow().deadline_ms();
            let running = !ctx.cancels.borrow().is_empty();
            let now = now_ms();
            if idle_past(due, running, now) {
                ctx.end();
                break;
            }
            let wait = if now >= due { RECHECK } else { Duration::from_millis(due - now) };
            let nanos = i64::try_from(wait.as_nanos()).unwrap_or(i64::MAX);
            let until = SteadyTimePoint(SteadyClockType::now().0.saturating_add(nanos));
            // Woken early when the connection ends or reads; a timeout is the deadline to look at.
            let _ = ctx.deadline.as_ref().wait_until::<SteadyClockType>(until).await;
        }
        Ok(())
    })
}

/// Starts what `incoming` asks for: a call as a task of the shard, or the cancellation of one.
fn start(ctx: &Rc<Ctx>, incoming: Incoming) {
    match incoming {
        Incoming::Cancelled { id } => {
            if let Some(c) = ctx.cancels.borrow_mut().remove(&id) {
                c.store(true, Ordering::Relaxed);
            }
        }
        Incoming::Request { id, request } => {
            let cancel = Arc::new(AtomicBool::new(false));
            ctx.cancels.borrow_mut().insert(id, cancel.clone());
            run_in_background(call(ctx.clone(), id, request, cancel));
        }
    }
}

/// What a call answered, from its engine thread.
enum Answered {
    /// Its messages, then `OK`.
    Messages(Vec<Vec<u8>>),
    /// A stream of `FlightData`, read message by message.
    Stream(Rc<RefCell<Option<Streaming>>>),
    /// Its status.
    Failed(Status),
}

/// A stream of a `DoGet` and the engine whose executor its batches read with.
struct Streaming {
    stream: FlightStream,
    _engine: NodeFlight,
}

/// One call: its answer, whole or as a stream, delivered to the connection.
fn call(ctx: Rc<Ctx>, id: u32, request: Request, cancel: Arc<AtomicBool>) -> Future<()> {
    make_coroutine(async move {
        // The calls of a connection take its prepared statements one at a time.
        while ctx.busy.get() && !ctx.ended.get() {
            let _ = ctx.free.as_ref().wait().await;
        }
        if ctx.ended.get() {
            return Ok(());
        }
        ctx.busy.set(true);
        let c = ctx.clone();
        let answered = crate::engine_jobs::run(move || answer(&c, id, &request)).await;
        ctx.busy.set(false);
        ctx.free.signal();
        let answered = match answered {
            Ok(a) => a,
            Err(_) => Answered::Failed(Status::new(Code::Internal, "the call failed")),
        };
        ctx.head(id);
        match answered {
            Answered::Failed(status) => ctx.finish(id, &status),
            Answered::Messages(messages) => {
                for m in &messages {
                    ctx.message(id, m);
                }
                ctx.finish(id, &Status::ok());
            }
            Answered::Stream(slot) => {
                let status = loop {
                    if cancel.load(Ordering::Relaxed) || ctx.ended.get() {
                        break Status::new(Code::Cancelled, "the client cancelled the call");
                    }
                    let s = slot.clone();
                    let next = crate::engine_jobs::run(move || {
                        s.borrow_mut().as_mut().and_then(|s| s.stream.next_message())
                    })
                    .await;
                    match next {
                        Ok(Some(Ok(m))) => ctx.message(id, &m),
                        Ok(Some(Err(status))) => break status,
                        Ok(None) => break Status::ok(),
                        Err(_) => break Status::new(Code::Internal, "the stream failed"),
                    }
                };
                // The statement's cursor is killed in an engine thread, as its engine drops.
                let _ = crate::engine_jobs::run(move || drop(slot.borrow_mut().take())).await;
                ctx.finish(id, &status);
            }
        }
        Ok(())
    })
}

/// The status of a refused credential of the HTTP port.
fn refused(status: u16) -> Status {
    match status {
        401 => Status::new(Code::Unauthenticated, "the call carries no credential the node takes"),
        403 => Status::new(Code::PermissionDenied, "the credential may not use this port"),
        _ => Status::new(Code::Unavailable, "the node cannot sign the call in now"),
    }
}

/// Stops each `DoGet` of the connection whose ticket is among `tickets` (`CancelFlightInfo`): its stream ends with
/// `CANCELLED` at its next message and its cursor is killed.
fn cancel_tickets(ctx: &Ctx, tickets: &[Vec<u8>]) {
    let cancels = ctx.cancels.borrow();
    for (id, ticket) in ctx.tickets.borrow().iter() {
        if tickets.contains(ticket)
            && let Some(cancel) = cancels.get(id)
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The ticket a `DoGet` call carries, kept while it streams so that `CancelFlightInfo` finds it.
fn ticket_of(call: &grpc::Call) -> Option<Vec<u8>> {
    if call.method != "DoGet" {
        return None;
    }
    let [message] = call.messages.as_slice() else { return None };
    teseladb_sqlwire::flight::messages::Ticket::decode(message).ok().map(|t| t.ticket)
}

/// Answers call `id` in an engine thread: its credential, then the service.
fn answer(ctx: &Ctx, id: u32, request: &Request) -> Answered {
    let call = match grpc::call_of(request, ctx.max_incoming) {
        Ok(c) => c,
        Err(status) => return Answered::Failed(status),
    };
    if call.service != SERVICE {
        let msg = format!("the service {} is not served", call.service);
        return Answered::Failed(Status::new(Code::Unimplemented, msg));
    }
    if call.method == "Handshake" {
        return Answered::Failed(Status::new(
            Code::Unimplemented,
            "the port takes no user and password: each call carries its credential",
        ));
    }
    let mut exec = ctx.node.executor();
    let who = Credential::of(&ctx.caller);
    // An address past its failed attempts is refused before its credential is verified (FR-076).
    let address = ctx.caller.peer.ip().to_string();
    let now = crate::clock::wall_ms();
    let throttled = ctx.node.auth
        && super::listener::with_failed_logins(&exec, |f| f.refuses(Some(&address), None, now));
    if throttled {
        return Answered::Failed(Status::new(
            Code::Unauthenticated,
            "too many failed attempts from this address: try again later",
        ));
    }
    // The credentials of the HTTP port and nothing else; a tenant with `httpEnabled` off does not get in (FR-079).
    let login = authenticate(&mut exec, request, &who, ctx.node.auth);
    if let Err(r) = &login
        && counts_as_failed(r.status, presents_credential(request, &who))
    {
        super::listener::with_failed_logins(&exec, |f| f.failed(Some(&address), None, now));
    }
    let login = login.and_then(|key| tenant_switch(&mut exec, Surface::Rest).map(|()| key));
    match login {
        Err(r) => return Answered::Failed(refused(r.status)),
        Ok(Some(key)) => touch_later(&mut exec, key),
        Ok(None) => {}
    }
    if let Err(status) = count_connection(ctx, &mut exec) {
        return Answered::Failed(status);
    }
    let db = teseladb_rest::api::header(request, DATABASE_HEADER).unwrap_or(NO_DATABASE).to_owned();
    let mut engine = NodeFlight {
        exec: Rc::new(RefCell::new(exec)),
        db,
        max_time_ms: call.timeout_ms,
        kept: None,
    };
    let answered = ctx.service.borrow_mut().call(&call.method, &call.messages, &mut engine);
    match answered {
        Ok(Answer::Messages(m)) => Answered::Messages(m),
        Ok(Answer::Cancel { tickets, reply }) => {
            cancel_tickets(ctx, &tickets);
            Answered::Messages(reply)
        }
        Ok(Answer::Stream(stream)) => {
            if let Some(ticket) = ticket_of(&call) {
                ctx.tickets.borrow_mut().insert(id, ticket);
            }
            Answered::Stream(Rc::new(RefCell::new(Some(Streaming { stream, _engine: engine }))))
        }
        Err(status) => Answered::Failed(status),
    }
}

/// Whether a call signed in to `tenant` must count the connection among that tenant's: the default tenant counts
/// nothing, and a tenant the connection already counts for is not counted twice.
fn needs_count(counted: &BTreeSet<u32>, tenant: u32) -> bool {
    tenant != 0 && !counted.contains(&tenant)
}

/// Whether the call presents a credential: an `authorization` field or a client certificate.
fn presents_credential(request: &Request, who: &Credential) -> bool {
    teseladb_rest::api::header(request, "authorization").is_some() || who.x509_user.is_some()
}

/// Whether a refused sign-in counts as a failed attempt of its address: a credential that was presented and did
/// not verify (`401`). A call with no credential at all guesses nothing and is not counted.
fn counts_as_failed(status: u16, presented: bool) -> bool {
    status == 401 && presented
}

/// Counts the connection among the connections of the tenant of each call's own credential, once per tenant
/// (FR-079): a connection whose calls carry credentials of several tenants counts in each of them, so a second
/// tenant's credential cannot ride a connection the first one paid for.
fn count_connection(ctx: &Ctx, exec: &mut NodeExecutor) -> Result<(), Status> {
    let Some((tenant, name)) = exec.signed_in() else { return Ok(()) };
    if !needs_count(&ctx.counted.borrow(), tenant) {
        return Ok(());
    }
    let limits = exec.tenant_state(tenant).map(|s| s.limits).unwrap_or_default();
    if crate::tenant_limits::is_service_user(&limits, &name) {
        return Ok(());
    }
    if !ctx.node.handle.routes.limiter().connect(
        tenant,
        limits.max_connections,
        crate::clock::wall_ms(),
    ) {
        return Err(Status::new(Code::ResourceExhausted, "too many connections for the tenant"));
    }
    ctx.counted.borrow_mut().insert(tenant);
    Ok(())
}

fn status_of(f: &Failure) -> Status {
    Status::new(f.grpc(), f.message.clone())
}

fn internal(e: impl std::fmt::Display) -> Status {
    Status::new(Code::Internal, e.to_string())
}

/// What the port says of itself by `CommandGetSqlInfo`: the server, and what its SQL takes. The drivers of the BI
/// tools read these to answer their own questions of metadata (a quoting character, whether there are
/// transactions), and some take a value that is missing as an error, so each one the node can answer truly is here:
/// read only, no transactions and no DDL, `CancelFlightInfo` served, identifiers quoted with `"`.
fn server_info() -> Vec<(u32, InfoValue)> {
    let text = |s: &str| InfoValue::Text(s.to_owned());
    vec![
        (INFO_SERVER_NAME, text("TeselaDB")),
        (INFO_SERVER_VERSION, text(crate::VERSION)),
        (INFO_FORMAT_VERSION, text(FORMAT_VERSION)),
        (INFO_READ_ONLY, InfoValue::Bool(true)),
        (INFO_SQL, InfoValue::Bool(true)),
        (INFO_SUBSTRAIT, InfoValue::Bool(false)),
        (INFO_TRANSACTION, InfoValue::Int32(NO_TRANSACTIONS)),
        (INFO_CANCEL, InfoValue::Bool(true)),
        (INFO_BULK_INGESTION, InfoValue::Bool(false)),
        (INFO_INGEST_TRANSACTIONS, InfoValue::Bool(false)),
        (INFO_DDL_CATALOG, InfoValue::Bool(false)),
        (INFO_DDL_SCHEMA, InfoValue::Bool(false)),
        (INFO_DDL_TABLE, InfoValue::Bool(false)),
        (INFO_IDENTIFIER_QUOTE, text("\"")),
        (INFO_ALL_TABLES_SELECTABLE, InfoValue::Bool(true)),
        (INFO_SEARCH_STRING_ESCAPE, text(&PATTERN_ESCAPE.to_string())),
        (INFO_EXTRA_NAME_CHARACTERS, text("")),
        (INFO_COLUMN_ALIASING, InfoValue::Bool(true)),
        (INFO_NULL_PLUS_NULL_IS_NULL, InfoValue::Bool(true)),
        (INFO_TABLE_CORRELATION_NAMES, InfoValue::Bool(true)),
        (INFO_DIFFERENT_TABLE_CORRELATION_NAMES, InfoValue::Bool(false)),
        (INFO_EXPRESSIONS_IN_ORDER_BY, InfoValue::Bool(true)),
        (INFO_ORDER_BY_UNRELATED, InfoValue::Bool(true)),
        (INFO_SCHEMA_TERM, text("database")),
        (INFO_CATALOG_TERM, text("catalog")),
        (INFO_CATALOG_AT_START, InfoValue::Bool(true)),
        (INFO_SELECT_FOR_UPDATE, InfoValue::Bool(false)),
        (INFO_STORED_PROCEDURES, InfoValue::Bool(false)),
        (INFO_CORRELATED_SUBQUERIES, InfoValue::Bool(true)),
        (INFO_DEFAULT_ISOLATION, InfoValue::Int32(NO_TRANSACTIONS)),
        (INFO_TRANSACTIONS_SUPPORTED, InfoValue::Bool(false)),
        (INFO_DDL_COMMITS_TRANSACTION, InfoValue::Bool(false)),
        (INFO_DDL_IN_TRANSACTION_IGNORED, InfoValue::Bool(false)),
        (INFO_BATCH_UPDATES, InfoValue::Bool(false)),
        (INFO_SAVEPOINTS, InfoValue::Bool(false)),
        (INFO_NAMED_PARAMETERS, InfoValue::Bool(false)),
        (INFO_STORED_FUNCTIONS_CALL_SYNTAX, InfoValue::Bool(false)),
    ]
}

/// The node as the service of one call sees it.
struct NodeFlight {
    exec: Rc<RefCell<NodeExecutor>>,
    /// The database of the names without one (the call's `database` metadata).
    db: String,
    /// The call's `grpc-timeout`, the statements' `maxTimeMS`.
    max_time_ms: Option<u64>,
    /// A statement that ran to be described, kept for its run in the same call.
    kept: Option<(String, Started)>,
}

impl NodeFlight {
    /// Runs `text` with the values of its parameters and its cursor asked for as Arrow (FR-076): the statement's
    /// batches come with its types.
    fn start(&mut self, text: &str, parameters: Vec<Value>) -> Result<Started, Failure> {
        let first = Some(ports::ARROW_FIRST_BATCH);
        let mut command = ports::arrow_command(text, parameters, first, None);
        if let Some(ms) = self.max_time_ms {
            command.push("maxTimeMS", i64::try_from(ms).unwrap_or(i64::MAX));
        }
        let mut exec = self.exec.borrow_mut();
        let started = ports::start(&mut *exec, &self.db, command)?;
        Ok(Started { cursor: started.cursor.with_batch(ports::ARROW_NEXT_BATCH), ..started })
    }

    fn run_admin(&mut self, db: &str, command: Document) -> Document {
        self.exec.borrow_mut().run(db, command)
    }

    /// The schema of the result of `text`, which takes `parameters`, from the message its cursor gives first,
    /// without reading a table when it is a query: its parameters are NULL there, as the BI port describes one. A
    /// statement that is not a query and takes parameters cannot run without them: its rows are described when it
    /// runs.
    fn schema_of(&mut self, text: &str, parameters: usize) -> Result<SchemaRef, Failure> {
        let unreadable = |e: teseladb_columns::error::ArrowError| Failure {
            code: teseladb_wire::error::INTERNAL_ERROR.code,
            message: e.to_string(),
            sql_state: None,
            labels: Vec::new(),
        };
        if is_query(text)
            && let Ok(mut started) = self.start(&describe_text(text), vec![Value::Null; parameters])
        {
            let schema = ports::arrow_schema_of(&started.cursor);
            started.cursor.close(&mut *self.exec.borrow_mut());
            return schema.map_err(unreadable);
        }
        if parameters > 0 {
            return Ok(Rc::new(Schema::empty()));
        }
        let started = self.start(text, Vec::new())?;
        let schema = ports::arrow_schema_of(&started.cursor);
        self.drop_kept();
        self.kept = Some((text.to_owned(), started));
        schema.map_err(unreadable)
    }

    fn drop_kept(&mut self) {
        if let Some((_, mut started)) = self.kept.take()
            && let Ok(mut exec) = self.exec.try_borrow_mut()
        {
            started.cursor.close(&mut *exec);
        }
    }

    /// The columns of table `name` of database `db`, from a statement of no rows on it; none when it cannot be
    /// described.
    fn table_columns(&mut self, db: &str, name: &str) -> SchemaRef {
        let text = format!("SELECT * FROM {}.{}", quoted(db), quoted(name));
        match self.start(&describe_text(&text), Vec::new()) {
            Ok(mut started) => {
                let schema = ports::arrow_schema_of(&started.cursor);
                started.cursor.close(&mut *self.exec.borrow_mut());
                schema.unwrap_or_else(|_| Rc::new(Schema::empty()))
            }
            Err(_) => Rc::new(Schema::empty()),
        }
    }

    /// The names of the first batch of a listing command's reply.
    fn listed(reply: &Document) -> Vec<Document> {
        let batch = match reply.get("cursor").and_then(Value::as_document) {
            Some(c) => c.get("firstBatch"),
            None => reply.get("databases"),
        };
        match batch {
            Some(Value::Array(items)) => {
                items.iter().filter_map(Value::as_document).cloned().collect()
            }
            _ => Vec::new(),
        }
    }
}

impl Drop for NodeFlight {
    fn drop(&mut self) {
        self.drop_kept();
    }
}

fn text_of(d: &Document, key: &str) -> String {
    match d.get(key) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// `name` quoted as an identifier.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl FlightEngine for NodeFlight {
    fn describe(&mut self, sql: &str) -> Result<SchemaRef, Status> {
        let parameters = self.parameters(sql)?;
        self.schema_of(sql, parameters).map_err(|f| status_of(&f))
    }

    fn parameters(&self, sql: &str) -> Result<usize, Status> {
        // The count is the highest `$n` of the client's text: checked before anything of its size is made.
        let count = ports::parameter_count(sql);
        teseladb_sqlwire::connection::check_parameters(count)
            .map_err(|e| Status::new(Code::InvalidArgument, e.message))?;
        Ok(count)
    }

    fn run(
        &mut self,
        sql: &str,
        parameters: &[teseladb_sqlwire::types::Value],
    ) -> Result<(SchemaRef, Batches), Status> {
        let values = || parameters.iter().map(ports::bson_param).collect::<Vec<_>>();
        let ran = match self.kept.take() {
            Some((text, started)) if text == sql && parameters.is_empty() => Ok(started),
            Some((_, mut started)) => {
                started.cursor.close(&mut *self.exec.borrow_mut());
                self.start(sql, values())
            }
            None => self.start(sql, values()),
        };
        // Each statement goes to the audit log with the port's transport (FR-078).
        let failed = ran.as_ref().err().map(Failure::sqlstate);
        let db = self.db.clone();
        self.exec.borrow_mut().audit_statement(Transport::Flight, &db, sql, failed);
        let mut started = ran.map_err(|f| status_of(&f))?;
        // The stream's schema is the one the statement's cursor gives first, the schema of its batches.
        let schema = match ports::arrow_schema_of(&started.cursor) {
            Ok(schema) => schema,
            Err(e) => {
                started.cursor.close(&mut *self.exec.borrow_mut());
                return Err(internal(e));
            }
        };
        let batches: Batches = Box::new(BatchIter {
            exec: self.exec.clone(),
            rows: ArrowRows::default(),
            cursor: started.cursor,
            ready: std::collections::VecDeque::new(),
            done: false,
        });
        Ok((schema, batches))
    }

    fn catalog(&self) -> String {
        CATALOG.to_owned()
    }

    fn schemas(&mut self) -> Vec<String> {
        let list = Document::new()
            .with("listDatabases", 1)
            .with("nameOnly", true)
            .with("authorizedDatabases", true);
        let reply = self.run_admin(NO_DATABASE, list);
        NodeFlight::listed(&reply)
            .iter()
            .map(|d| text_of(d, "name"))
            .filter(|n| !n.is_empty() && n != "local" && n != "config")
            .collect()
    }

    fn tables(
        &mut self,
        schema: &dyn Fn(&str) -> bool,
        table: &dyn Fn(&TableEntry) -> bool,
        columns: bool,
    ) -> Vec<TableEntry> {
        let mut out = Vec::new();
        // Only the databases and tables the command keeps are listed and, when it asks, described: describing a
        // table plans a statement on it (and may sample its documents).
        for db in self.schemas().into_iter().filter(|db| schema(db.as_str())) {
            let list =
                Document::new().with("listCollections", 1).with("authorizedCollections", true);
            let reply = self.run_admin(&db, list);
            for listed in NodeFlight::listed(&reply) {
                let name = text_of(&listed, "name");
                if name.is_empty() || name.starts_with("system.") {
                    continue;
                }
                let kind = if text_of(&listed, "type") == "view" { "VIEW" } else { "TABLE" };
                let mut entry = TableEntry {
                    schema: db.clone(),
                    name,
                    kind: kind.to_owned(),
                    columns: Rc::new(Schema::empty()),
                };
                if !table(&entry) {
                    continue;
                }
                if columns {
                    entry.columns = self.table_columns(&db, &entry.name);
                }
                out.push(entry);
            }
        }
        out
    }

    fn info(&self) -> Vec<(u32, InfoValue)> {
        server_info()
    }
}

/// The batches of a statement as it made them (FR-076): read from the Arrow messages of its cursor, the first batch
/// of its cursor and then each `getMore`'s, which make the statement's next batches as the call reads them.
struct BatchIter {
    exec: Rc<RefCell<NodeExecutor>>,
    rows: ArrowRows,
    cursor: Cursor,
    /// Batches read and not given yet.
    ready: std::collections::VecDeque<RecordBatch>,
    done: bool,
}

impl Iterator for BatchIter {
    type Item = Result<RecordBatch, Status>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Some(Ok(batch));
            }
            if self.done {
                return None;
            }
            let documents = {
                let mut exec = self.exec.borrow_mut();
                self.cursor.next_batch(&mut *exec)
            };
            match documents {
                Err(f) => {
                    self.done = true;
                    return Some(Err(status_of(&f)));
                }
                Ok(documents) if documents.is_empty() => self.done = !self.cursor.is_open(),
                Ok(documents) => match self.rows.read(&documents) {
                    Ok(batches) => self.ready.extend(batches),
                    Err(e) => {
                        self.done = true;
                        return Some(Err(internal(e)));
                    }
                },
            }
        }
    }
}

impl Drop for BatchIter {
    fn drop(&mut self) {
        if let Ok(mut exec) = self.exec.try_borrow_mut() {
            self.cursor.close(&mut *exec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tenant_whose_credential_a_call_carries_counts_the_connection_once() {
        let mut counted = BTreeSet::new();
        assert!(needs_count(&counted, 7), "the first call of tenant 7 counts");
        counted.insert(7);
        assert!(!needs_count(&counted, 7), "its next calls do not count again");
        assert!(
            needs_count(&counted, 9),
            "a call of another tenant on the same connection counts in it"
        );
        assert!(!needs_count(&counted, 0), "the default tenant counts nothing");
    }

    #[test]
    fn only_a_presented_credential_that_does_not_verify_counts_as_a_failed_attempt() {
        assert!(counts_as_failed(401, true));
        assert!(!counts_as_failed(401, false), "no credential guesses nothing");
        assert!(
            !counts_as_failed(503, true),
            "the node could not sign it in: no guess was refused"
        );
        let mut r = Request::new("POST", "/arrow.flight.protocol.FlightService/DoGet");
        let nobody = Credential::default();
        assert!(!presents_credential(&r, &nobody));
        r.headers.push(("Authorization".to_owned(), "Bearer tdb_x".to_owned()));
        assert!(presents_credential(&r, &nobody));
        let certified =
            Credential { x509_user: Some("CN=ana".to_owned()), ..Credential::default() };
        assert!(presents_credential(&Request::new("POST", "/"), &certified));
    }

    /// 025 T187 (the contract of HTTP and Flight): a message of a call takes what a body of the HTTP port takes, not
    /// only the 4 MiB of gRPC by default.
    #[test]
    fn a_call_takes_a_message_as_large_as_a_body_of_the_http_port() {
        let mut request = Request::new("POST", "/arrow.flight.protocol.FlightService/DoPut");
        request.headers.push(("content-type".to_owned(), "application/grpc".to_owned()));
        let five_mib = vec![7u8; 5 << 20];
        grpc::write_message(&five_mib, &mut request.body);
        let limit = max_incoming(&Settings::default());
        assert_eq!(limit, teseladb_http::server1::MAX_REQUEST_BODY);
        assert!(limit > grpc::DEFAULT_MAX_INCOMING);
        let call = grpc::call_of(&request, limit).expect("taken");
        assert_eq!(call.messages[0].len(), 5 << 20);
        let refused =
            grpc::call_of(&request, grpc::DEFAULT_MAX_INCOMING).expect_err("the old limit");
        assert_eq!(refused.code, Code::ResourceExhausted);
    }

    /// What drivers read of `CommandGetSqlInfo` is there, once each: the server, the format's version, read only,
    /// no transactions (an enumeration as a 32-bit integer), cancellation served and the quoting character.
    #[test]
    fn the_port_says_what_its_sql_takes_once_per_identifier() {
        let info = server_info();
        let ids: BTreeSet<u32> = info.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), info.len(), "no identifier twice");
        let value = |id: u32| info.iter().find(|(i, _)| *i == id).map(|(_, v)| v.clone());
        assert_eq!(value(INFO_SERVER_NAME), Some(InfoValue::Text("TeselaDB".to_owned())));
        assert_eq!(value(INFO_FORMAT_VERSION), Some(InfoValue::Text(FORMAT_VERSION.to_owned())));
        assert_eq!(value(INFO_READ_ONLY), Some(InfoValue::Bool(true)));
        assert_eq!(value(INFO_TRANSACTION), Some(InfoValue::Int32(0)));
        assert_eq!(value(INFO_CANCEL), Some(InfoValue::Bool(true)));
        assert_eq!(value(INFO_TRANSACTIONS_SUPPORTED), Some(InfoValue::Bool(false)));
        assert_eq!(value(INFO_IDENTIFIER_QUOTE), Some(InfoValue::Text("\"".to_owned())));
        assert_eq!(value(INFO_DDL_TABLE), Some(InfoValue::Bool(false)));
        assert_eq!(value(INFO_SEARCH_STRING_ESCAPE), Some(InfoValue::Text("\\".to_owned())));
    }

    #[test]
    fn only_a_do_get_keeps_its_ticket_for_cancel_flight_info() {
        use teseladb_sqlwire::flight::messages::Ticket;
        let ticket = Ticket { ticket: b"t1".to_vec() };
        let call = |method: &str, messages: Vec<Vec<u8>>| grpc::Call {
            service: SERVICE.to_owned(),
            method: method.to_owned(),
            timeout_ms: None,
            messages,
        };
        assert_eq!(ticket_of(&call("DoGet", vec![ticket.encode()])), Some(b"t1".to_vec()));
        assert_eq!(ticket_of(&call("DoAction", vec![ticket.encode()])), None);
        assert_eq!(ticket_of(&call("DoGet", Vec::new())), None);
    }

    #[test]
    fn a_session_idle_past_its_deadline_closes_unless_a_call_runs() {
        use teseladb_http::limits::{IDLE_TIMEOUT_MS, deadline_ms};
        let due = deadline_ms(1_000, None);
        assert_eq!(due, 1_000 + IDLE_TIMEOUT_MS);
        assert!(!idle_past(due, false, due - 1));
        assert!(idle_past(due, false, due));
        assert!(!idle_past(due, true, due + 60_000), "a running call keeps it open");
        // A request whose fields are not whole closes at the header timeout of the HTTP port.
        let slow = deadline_ms(1_000, Some(2_000));
        assert_eq!(slow, 2_000 + teseladb_http::limits::HEADER_TIMEOUT_MS);
    }
}
