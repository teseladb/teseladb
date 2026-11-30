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
//! `maxTimeMS`; a stream the client resets stops and its cursor is killed, and so does a `DoGet` of the connection
//! whose ticket a `CancelFlightInfo` names.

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
use teseladb_http::grpc::{self, Code, Status};
use teseladb_http::http1::Request;
use teseladb_http::http2::Protocol;
use teseladb_http::server::{Conn, Incoming, Settings};
use teseladb_sqlwire::flight::service::{Answer, FlightService, FlightStream};

use super::flight_auth::{
    Fetching, Signer, count_connection, counts_as_failed, may_cancel, presents_credential, refused,
};
use super::flight_engine::NodeFlight;
use super::ports::NO_DATABASE;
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
    /// The ticket of each `DoGet` streaming and who signed it in, by stream, which `CancelFlightInfo` of the same
    /// user stops by its tickets ([`may_cancel`]).
    tickets: RefCell<BTreeMap<u32, Fetching>>,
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

/// Stops each `DoGet` of the connection whose ticket is among `tickets` (`CancelFlightInfo`): its stream ends with
/// `CANCELLED` at its next message and its cursor is killed.
fn cancel_tickets(ctx: &Ctx, tickets: &[Vec<u8>], caller: &Signer) {
    let cancels = ctx.cancels.borrow();
    for (id, fetching) in ctx.tickets.borrow().iter() {
        if may_cancel(fetching, tickets, caller)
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

/// Answers call `id` in an engine thread: its credential, then the service. A `DoGet` that streams keeps its ticket
/// on the connection until it ends, for `CancelFlightInfo`.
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
    if let Err(status) = count_connection(&ctx.counted, &ctx.node.handle, &mut exec) {
        return Answered::Failed(status);
    }
    let db = teseladb_rest::api::header(request, DATABASE_HEADER).unwrap_or(NO_DATABASE).to_owned();
    let signer = exec.signed_in();
    let mut engine = NodeFlight::new(exec, db, call.timeout_ms);
    let answered = ctx.service.borrow_mut().call(&call.method, &call.messages, &mut engine);
    match answered {
        Ok(Answer::Messages(m)) => Answered::Messages(m),
        Ok(Answer::Cancel { tickets, reply }) => {
            // The reply is `CANCELLED` whether a `DoGet` was stopped or not: once none of the caller's runs, nothing
            // of the flight is left, and the answer tells nothing of other users' statements.
            cancel_tickets(ctx, &tickets, &signer);
            Answered::Messages(reply)
        }
        Ok(Answer::Stream(stream)) => {
            if let Some(ticket) = ticket_of(&call) {
                ctx.tickets.borrow_mut().insert(id, (ticket, signer));
            }
            Answered::Stream(Rc::new(RefCell::new(Some(Streaming { stream, _engine: engine }))))
        }
        Err(status) => Answered::Failed(status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
