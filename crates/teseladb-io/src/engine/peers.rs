//! Connections between nodes on the engine's POSIX network stack (023 FR-015): one outbound
//! connection per node, dialed by the core that has frames for it and redialed with a backoff of
//! 10 ms to 1 s with jitter after a failure, and never once its node stops; up to [`MAX_PENDING`] bytes of frames wait for a
//! node that is not connected; the inbound connections come from the node's listening socket,
//! which the engine hands to the shard of the core that the dialer's source port names.
//!
//! The protocol does not change: the handshake of [`crate::handshake`], over TLS 1.3 with the
//! streams of [`tls_stream`] between nodes with a PKI, and the frames of [`crate::peer`]. Each connection has a reader task, which hands
//! what it reads to the core's turn, and a writer task, which sends in one write what the turn
//! queued for it. A connection that reaches a shard other than its core's (a NAT that changed its
//! source port) is relayed: its shard reads it and hands the bytes to the core's shard.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{ExceptionPtr, SystemError};
use teseladb::engine::core::iostream::{InputStream, OutputStream};
use teseladb::engine::core::reactor::{listen_with, make_socket};
use teseladb::engine::core::temporary_buffer::TemporaryBuffer;
use teseladb::engine::core::timer::{Clock, SteadyClockType, Timer};
use teseladb::engine::core::with_timeout::with_timeout;
use teseladb::engine::net::api::{
    ConnectedSocket, ConnectedSocketInputStreamConfig, ListenOptions, LoadBalancingAlgorithm,
    ServerSocket,
};
use teseladb::engine::net::socket_defs::{SocketAddress, Transport};
use teseladb_tls::ClientConfig;
use teseladb_types::{Nanos, NodeId, Rng};

use super::accept::listen_concrete;
use super::blocking;
use super::connect::socket_address;
use super::core_loop::{BACKOFF_MAX_MS, BACKOFF_MIN_MS, CoreLogic, LinkDown, MAX_PENDING};
use super::post::{CoreIo, Gate, ShardPost, Wake};
use super::tls_stream::{self, TlsSession};
use crate::file_send::FileSend;
use crate::handshake::{
    AcceptorOptions, HANDSHAKE_TIMEOUT, HandshakeError, Handshaked, JOIN_TIMEOUT, validate,
};
use crate::peer::{
    Hello, PeerMsg, carries, decode_frame, encode_frame, encode_frame_for, version_for,
};
use crate::secure::PeerTls;

/// Bytes an output stream of a peer connection buffers before it writes.
const OUTPUT_BUFFER: usize = 64 * 1024;
/// Source ports of its core a dial tries while each is taken (see [`source_port`]); then the
/// system picks one, and the connection is relayed to the core.
const SOURCE_PORT_TRIES: u32 = 16;
/// The ports a dial picks its source port from: above the system's ephemeral ports (Linux
/// gives `32768..61000` to the connections that do not bind one), so that no connection the
/// kernel numbered holds the port the dial binds.
const SOURCE_PORTS: std::ops::Range<u32> = 61_000..65_536;

/// What happens on a core's connections, handed from their tasks to the core's turn.
pub(crate) enum NetEvent {
    /// Bytes read from connection `token`.
    Data(u64, TemporaryBuffer<u8>),
    /// Connection `token` ended (read or write failed, or the peer closed), and why.
    Closed(u64, LinkDown),
    /// A dial this core asked for ended.
    Dialed(NodeId, Result<Established, HandshakeError>),
    /// A connection of a node to this core passed its handshake on this shard.
    Accepted(Established),
    /// An event of a connection that another shard holds for this core.
    Relayed(Relayed),
}

/// What another shard tells a core about a connection it relays to it.
pub(crate) enum Relayed {
    /// A node's connection to the core passed its handshake on shard `.0` as relay `.1`.
    Open { from: (u32, u64), got: Handshaked },
    /// Its decrypted bytes.
    Data((u32, u64), Vec<u8>),
    /// It ended.
    Closed((u32, u64)),
}

/// An engine connection (plaintext: over TLS, the stream of [`tls_stream`]) and its two streams.
pub(crate) struct Stream {
    sock: Rc<RefCell<ConnectedSocket>>,
    input: InputStream<u8>,
    output: OutputStream<u8>,
}

impl Stream {
    fn new(mut sock: ConnectedSocket) -> Stream {
        let input = sock.input(ConnectedSocketInputStreamConfig::default());
        let output = sock.output(OUTPUT_BUFFER);
        Stream { sock: Rc::new(RefCell::new(sock)), input, output }
    }

    /// Closes the connection: what its output holds goes first (over TLS, then `close_notify`).
    async fn close(mut self) {
        let _ = self.output.close().await;
        Stream::shutdown(&self.sock);
    }

    /// Ends both directions: a pending read returns the end of the stream.
    fn shutdown(sock: &RefCell<ConnectedSocket>) {
        if let Ok(mut s) = sock.try_borrow_mut() {
            s.shutdown_input();
            s.shutdown_output();
        }
    }
}

/// A connection past its handshake.
pub(crate) struct Established {
    stream: Stream,
    got: Handshaked,
}

/// Shuts a socket down when a handshake takes longer than its limit.
struct Deadline {
    timer: Pin<Box<Timer>>,
}

impl Deadline {
    fn new(sock: &Rc<RefCell<ConnectedSocket>>, limit: Duration) -> Deadline {
        let sock = Rc::downgrade(sock);
        let mut timer = Box::pin(Timer::with_callback(move || {
            if let Some(s) = sock.upgrade() {
                Stream::shutdown(&s);
            }
        }));
        timer.as_mut().arm_in(limit);
        Deadline { timer }
    }

    fn cancel(mut self) {
        self.timer.as_mut().cancel();
    }
}

fn io_error(e: ExceptionPtr) -> HandshakeError {
    HandshakeError::Io(std::io::Error::other(e.to_string()))
}

fn eof() -> HandshakeError {
    HandshakeError::Io(std::io::ErrorKind::UnexpectedEof.into())
}

/// Reads one frame (`buf` holds bytes already received); returns it and what followed it.
async fn read_frame(
    s: &mut Stream,
    mut buf: Vec<u8>,
) -> Result<(PeerMsg, Vec<u8>), HandshakeError> {
    loop {
        if let Some((msg, used)) = decode_frame(&buf).map_err(HandshakeError::Frame)? {
            return Ok((msg, buf.split_off(used)));
        }
        let b = s.input.read().await.map_err(io_error)?;
        if b.empty() {
            return Err(eof());
        }
        buf.extend_from_slice(b.as_slice());
    }
}

async fn send_frame(s: &mut Stream, msg: &PeerMsg) -> Result<(), HandshakeError> {
    let mut frame = Vec::new();
    encode_frame(msg, false, &mut frame).map_err(HandshakeError::Frame)?;
    s.output.write(&frame).await.map_err(io_error)?;
    s.output.flush().await.map_err(io_error)
}

async fn read_hello(s: &mut Stream) -> Result<Handshaked, HandshakeError> {
    match read_frame(s, Vec::new()).await? {
        (PeerMsg::Hello(hello), rest) => {
            Ok(Handshaked { version: hello.versions.max, hello, rest })
        }
        _ => Err(HandshakeError::NotHello),
    }
}

/// Over TLS every peer but one that enrolls shows a certificate of the cluster's CA (the TLS
/// layer checked its chain).
fn certified(tls: Option<&TlsSession>) -> Result<(), HandshakeError> {
    match tls {
        Some(t) if t.peer_certificates().is_empty() => Err(HandshakeError::NoCertificate),
        _ => Ok(()),
    }
}

/// The address of `addr`: a host name is resolved off the shard.
async fn resolve(addr: &str) -> Result<SocketAddr, HandshakeError> {
    if let Ok(a) = addr.parse::<SocketAddr>() {
        return Ok(a);
    }
    let not_found = || {
        HandshakeError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "address without results",
        ))
    };
    let (host, port) = addr.rsplit_once(':').ok_or_else(not_found)?;
    let port = port.parse::<u16>().map_err(|_| not_found())?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let found = blocking::resolve(host, port, HANDSHAKE_TIMEOUT).await.map_err(io_error)?;
    found.into_iter().next().ok_or_else(not_found)
}

/// A source port for a dial of core `core` of a node with `cores` cores: the listener of a node
/// with several cores hands each connection to the shard its source port names (the port modulo
/// the cores), and a node's core `k` runs on shard `k`.
fn source_port(rng: &mut Rng, core: u16, cores: u16) -> u16 {
    let n = u32::from(cores.max(1));
    let p = rng.range(u64::from(SOURCE_PORTS.start), u64::from(SOURCE_PORTS.end)) as u32;
    let p = p - p % n + u32::from(core) % n;
    let p = match p {
        p if p < SOURCE_PORTS.start => p + n,
        p if p >= SOURCE_PORTS.end => p - n,
        p => p,
    };
    u16::try_from(p).unwrap_or(u16::MAX)
}

/// What a dial does after a try from a source port failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterTry {
    /// The port was taken: another port of the core.
    OtherPort,
    /// The core's ports tried were all taken: a port the system picks.
    SystemPort,
    /// The dial failed (refused, unreachable, past its deadline): it ends, and the link waits
    /// for its backoff.
    GiveUp,
}

/// What follows try `tried` (from 1) of a dial from a port of its core, which failed with `kind`.
/// Only a taken port (or one whose connection to the peer exists) is tried again: a refused dial
/// tried sixteen ports before, one connection attempt each.
fn after_failed_try(kind: Option<std::io::ErrorKind>, tried: u32) -> AfterTry {
    use std::io::ErrorKind::{AddrInUse, AddrNotAvailable};
    match kind {
        Some(AddrInUse | AddrNotAvailable) if tried < SOURCE_PORT_TRIES => AfterTry::OtherPort,
        Some(AddrInUse | AddrNotAvailable) => AfterTry::SystemPort,
        _ => AfterTry::GiveUp,
    }
}

/// The system's kind of a failed connection attempt, if it is a system error.
fn error_kind(e: &ExceptionPtr) -> Option<std::io::ErrorKind> {
    match e.downcast_ref::<SystemError>() {
        Some(s) => Some(std::io::Error::from_raw_os_error(s.code()).kind()),
        None => e.downcast_ref::<std::io::Error>().map(std::io::Error::kind),
    }
}

/// One connection attempt to `target` from `local`, until `deadline`. The socket sets
/// `SO_REUSEADDR`: a port the node's own connections to other peers hold, or one left in
/// `TIME_WAIT` by an earlier link, serves a connection to another address. It lives until the
/// attempt ends, as the engine's socket API requires.
async fn connect_once(
    target: SocketAddr,
    local: SocketAddress,
    deadline: <SteadyClockType as Clock>::TimePoint,
) -> Result<ConnectedSocket, ExceptionPtr> {
    let sock = Rc::new(RefCell::new(make_socket()));
    sock.borrow_mut().set_reuseaddr(true)?;
    let keep = Rc::clone(&sock);
    let attempt = sock
        .borrow_mut()
        .connect(socket_address(target), local, Transport::TCP)
        .finally(move || drop(keep));
    let r = with_timeout::<SteadyClockType, _>(deadline, attempt).await;
    if r.is_err() {
        // Cancels an attempt still in flight.
        let _ = sock.borrow_mut().shutdown();
    }
    r
}

/// The wildcard address of `target`'s family with `port`.
fn wildcard(target: SocketAddr, port: u16) -> SocketAddr {
    match target {
        SocketAddr::V4(_) => SocketAddr::from(([0, 0, 0, 0], port)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], port)),
    }
}

/// Connects to `target` from a source port of core `hello.core` when the node has several cores:
/// another one while the port is taken, then one the system picks.
async fn connect(
    target: SocketAddr,
    hello: &Hello,
    rng: &mut Rng,
) -> Result<ConnectedSocket, HandshakeError> {
    let deadline = SteadyClockType::add(SteadyClockType::now(), HANDSHAKE_TIMEOUT);
    let mut core_port = hello.cores > 1;
    let mut tried = 0;
    loop {
        let local = match core_port {
            true => socket_address(wildcard(target, source_port(rng, hello.core, hello.cores))),
            false => SocketAddress::default(),
        };
        let e = match connect_once(target, local, deadline).await {
            Ok(s) => return Ok(s),
            Err(e) => e,
        };
        tried += 1;
        let next = match core_port && SteadyClockType::now() < deadline {
            true => after_failed_try(error_kind(&e), tried),
            false => AfterTry::GiveUp,
        };
        match next {
            AfterTry::OtherPort => {}
            AfterTry::SystemPort => core_port = false,
            AfterTry::GiveUp => return Err(io_error(e)),
        }
    }
}

/// Dials `node` at `addr` as `hello` and runs the handshake, over TLS with `client`.
async fn dial(
    node: NodeId,
    addr: String,
    hello: Hello,
    client: Option<Arc<ClientConfig>>,
    seed: u64,
) -> Result<Established, HandshakeError> {
    let target = resolve(&addr).await?;
    let mut rng = Rng::new(seed);
    let mut sock = connect(target, &hello, &mut rng).await?;
    // Frames are small and latency-bound; Nagle would hold them (on the TCP socket, under TLS).
    let _ = sock.set_nodelay(true);
    if let Some(c) = client {
        // No name is checked: the peer is whoever holds a certificate of the cluster's CA.
        let t = tls_stream::client(sock, c, None, None, Some(HANDSHAKE_TIMEOUT)).await;
        sock = t.map_err(io_error)?.socket;
    }
    let mut s = Stream::new(sock);
    let deadline = Deadline::new(&s.sock, HANDSHAKE_TIMEOUT);
    let got = async {
        send_frame(&mut s, &PeerMsg::Hello(hello.clone())).await?;
        let got = read_hello(&mut s).await?;
        let version = validate(&hello, &got.hello)?;
        if got.hello.node_id != node {
            return Err(HandshakeError::UnexpectedNode { expected: node, got: got.hello.node_id });
        }
        Ok::<_, HandshakeError>(Handshaked { version, ..got })
    }
    .await;
    deadline.cancel();
    match got {
        Ok(got) => Ok(Established { stream: s, got }),
        Err(e) => {
            s.close().await;
            Err(e)
        }
    }
}

/// What the acceptor of one shard needs.
pub(crate) struct AcceptCtx {
    /// The node's `Hello` (its `core` is set to the one each peer asks for).
    pub(crate) local: Hello,
    pub(crate) opts: AcceptorOptions,
    /// The shard of the node's core 0: core `k` runs on shard `base + k`.
    pub(crate) base: u32,
    pub(crate) gate: Arc<Gate>,
    /// This shard.
    pub(crate) shard: u32,
}

thread_local! {
    /// The listening sockets of this shard, to stop them.
    static LISTENERS: RefCell<Vec<(SocketAddr, Rc<RefCell<ServerSocket>>)>> = const { RefCell::new(Vec::new()) };
    /// The connections this shard relays to other shards, by relay number.
    static RELAYS: RefCell<HashMap<u64, Rc<RefCell<ConnectedSocket>>>> = RefCell::new(HashMap::new());
    static NEXT_RELAY: Cell<u64> = const { Cell::new(0) };
}

thread_local! {
    /// The peer port this shard reserved before the node's cores ran, by the address it took.
    static RESERVED: RefCell<Vec<(SocketAddr, ServerSocket)>> = const { RefCell::new(Vec::new()) };
}

/// How the node's peer port listens: spread by the dialer's source port over `cores` shards from
/// `base`, or all on `base` with one core.
fn peer_listen_options(cores: u16, base: u32) -> ListenOptions {
    let mut opts = ListenOptions { reuse_address: true, ..ListenOptions::default() };
    if cores > 1 {
        opts.lba = LoadBalancingAlgorithm::Port;
    } else {
        opts.set_fixed_cpu(base);
    }
    opts
}

/// The [`std::io::Error`] of a listen that failed, with the system's kind when it has one (an
/// address in use reads as [`std::io::ErrorKind::AddrInUse`]).
fn listen_error(e: &ExceptionPtr) -> std::io::Error {
    match e.downcast_ref::<SystemError>() {
        Some(s) => {
            let kind = std::io::Error::from_raw_os_error(s.code()).kind();
            std::io::Error::new(kind, s.to_string())
        }
        None => match e.downcast_ref::<std::io::Error>() {
            Some(io) => std::io::Error::new(io.kind(), io.to_string()),
            None => std::io::Error::other(e.to_string()),
        },
    }
}

/// Reserves the node's peer port at `at` on this shard (shard 0, which owns the listening
/// socket) before the node's cores run (023 FR-015, T055): the socket listens, so its address
/// (a port 0 picks one) names the node when it joins, but nothing accepts until
/// [`listen_here`] takes it; a peer that calls meanwhile waits in the backlog. Returns the
/// address it took.
pub(crate) fn reserve_here(at: SocketAddr, cores: u16, base: u32) -> std::io::Result<SocketAddr> {
    // On a concrete port: the shard that accepts hands connections over by that address.
    let (ss, addr) =
        listen_concrete(at, &peer_listen_options(cores, base)).map_err(|e| listen_error(&e))?;
    RESERVED.with(|r| r.borrow_mut().push((addr, ss)));
    Ok(addr)
}

/// Lets go of the ports this shard reserved and no listener took.
pub(crate) fn release_here() {
    let gone = RESERVED.with(|r| std::mem::take(&mut *r.borrow_mut()));
    for (_, mut ss) in gone {
        ss.abort_accept();
    }
}

/// Listens for the node's peers on this shard: the shard that owns the listening socket (the
/// first, `owner`) accepts and the engine hands each connection to a shard of the node's cores;
/// every one of them accepts its own. The owner takes the socket it reserved at `at`
/// ([`reserve_here`]) if it did, or listens on `at` on a concrete port ([`listen_concrete`]);
/// the others listen on `on`, the address the owner listens on, which is the one it hands their
/// connections over by. The listeners are known by `at`. Returns the address listened on (the
/// owner's).
pub(crate) fn listen_here(
    at: SocketAddr,
    on: Option<SocketAddr>,
    cores: u16,
    ctx: AcceptCtx,
) -> std::io::Result<Option<SocketAddr>> {
    let opts = peer_listen_options(cores, ctx.base);
    let (ss, addr) = match on {
        Some(on) => (listen_with(socket_address(on), opts).map_err(|e| listen_error(&e))?, None),
        None => {
            let reserved = RESERVED.with(|r| {
                let mut r = r.borrow_mut();
                let i = r.iter().position(|(a, _)| *a == at)?;
                Some(r.swap_remove(i))
            });
            let (ss, addr) = match reserved {
                Some((addr, ss)) => (ss, addr),
                None => listen_concrete(at, &opts).map_err(|e| listen_error(&e))?,
            };
            (ss, Some(addr))
        }
    };
    let ss = Rc::new(RefCell::new(ss));
    LISTENERS.with(|l| l.borrow_mut().push((at, ss.clone())));
    drop(make_coroutine(accept_loop(ss, Rc::new(ctx))));
    Ok(addr)
}

/// Stops this shard's listeners on `at` (all of them with `None`): their accept loops end.
pub(crate) fn stop_listening_here(at: Option<SocketAddr>) {
    let gone: Vec<_> = LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        let (gone, kept) =
            std::mem::take(&mut *l).into_iter().partition(|(a, _)| at.is_none_or(|x| x == *a));
        *l = kept;
        gone
    });
    for (_, ss) in gone {
        ss.borrow_mut().abort_accept();
    }
}

async fn accept_loop(
    ss: Rc<RefCell<ServerSocket>>,
    ctx: Rc<AcceptCtx>,
) -> Result<(), ExceptionPtr> {
    loop {
        let f = ss.borrow_mut().accept();
        // An aborted listener ends the loop; a failed accept only loses that connection.
        match f.await {
            Ok(a) => drop(make_coroutine(answer(a.connection, ctx.clone()))),
            Err(_) if LISTENERS.with(|l| !l.borrow().iter().any(|(_, x)| Rc::ptr_eq(x, &ss))) => {
                return Ok(());
            }
            Err(_) => {}
        }
    }
}

/// The acceptor's side of a connection: validates the peer's `Hello` and hands the connection to
/// the core it names, or answers a node that joins or enrolls.
async fn answer(mut sock: ConnectedSocket, ctx: Rc<AcceptCtx>) -> Result<(), ExceptionPtr> {
    let _ = sock.set_nodelay(true);
    let (sock, tls) = match ctx.opts.tls.as_ref() {
        None => (sock, None),
        Some(t) => match tls_stream::server(sock, t.server(), Some(HANDSHAKE_TIMEOUT)).await {
            Ok(t) => (t.socket, Some(t.session)),
            // A failed TLS handshake closes the connection.
            Err(_) => return Ok(()),
        },
    };
    let mut s = Stream::new(sock);
    let deadline = Deadline::new(&s.sock, HANDSHAKE_TIMEOUT);
    let r = handshake_inbound(&mut s, tls.as_ref(), &ctx).await;
    deadline.cancel();
    match r {
        Ok(Some(got)) => route(Established { stream: s, got }, &ctx),
        // A join or enrollment that was answered, or a failed handshake, closes the connection.
        _ => s.close().await,
    }
    Ok(())
}

async fn handshake_inbound(
    s: &mut Stream,
    tls: Option<&TlsSession>,
    ctx: &AcceptCtx,
) -> Result<Option<Handshaked>, HandshakeError> {
    let got = read_hello(s).await?;
    let newcomer = ctx.opts.join.is_some() || ctx.opts.enroll.is_some();
    let local = &ctx.local;
    if got.hello.node_id != NodeId(0) || !newcomer {
        let version = validate(local, &got.hello)?;
        certified(tls)?;
        send_frame(s, &PeerMsg::Hello(Hello { core: got.hello.core, ..local.clone() })).await?;
        return Ok(Some(Handshaked { version, ..got }));
    }
    send_frame(s, &PeerMsg::Hello(Hello { core: 0, ..local.clone() })).await?;
    // The cluster may take a while (a proposal and a configuration change).
    let deadline = Deadline::new(&s.sock, JOIN_TIMEOUT + HANDSHAKE_TIMEOUT);
    let r = newcomer_request(s, tls, got.rest, ctx).await;
    deadline.cancel();
    r.map(|()| None)
}

async fn newcomer_request(
    s: &mut Stream,
    tls: Option<&TlsSession>,
    rest: Vec<u8>,
    ctx: &AcceptCtx,
) -> Result<(), HandshakeError> {
    let answer = match (read_frame(s, rest).await?.0, &ctx.opts.join, &ctx.opts.enroll) {
        (PeerMsg::JoinRequest(req), Some(j), _) => {
            certified(tls)?;
            let req = *req;
            let j = j.clone();
            // The handler waits for Group 0: in an engine thread, which parks meanwhile.
            let r = in_engine_thread(move || j(req)).await;
            PeerMsg::JoinResponse(r.unwrap_or_else(|| Err("the node is stopping".into())))
        }
        (PeerMsg::EnrollRequest(req), _, Some(e)) => {
            let e = e.clone();
            let r = in_engine_thread(move || e(req)).await;
            PeerMsg::EnrollResponse(r.unwrap_or_else(|| Err("the node is stopping".into())))
        }
        _ => return Err(HandshakeError::UnexpectedFrame),
    };
    send_frame(s, &answer).await
}

/// Runs `f`, which waits on the cores (a join, an enrollment), in an engine thread of this shard
/// (023 FR-026): its waits park the thread and the shard goes on. `None` when no engine thread
/// could be made or `f` panicked.
async fn in_engine_thread<T: 'static>(f: impl FnOnce() -> T + 'static) -> Option<T> {
    let out = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&out);
    let ran = super::stacks::run(Box::new(move || *slot.borrow_mut() = Some(f()))).await;
    ran.ok().and_then(|()| out.borrow_mut().take())
}

/// Hands an accepted connection to the core it names: on this shard, or relayed to the core's.
fn route(e: Established, ctx: &AcceptCtx) {
    let target = ctx.base + u32::from(e.got.hello.core);
    if target == ctx.shard {
        super::post::with_io(|io| io.push_net(NetEvent::Accepted(e)));
        return;
    }
    let id = NEXT_RELAY.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let Established { mut stream, got } = e;
    RELAYS.with(|r| r.borrow_mut().insert(id, stream.sock.clone()));
    let to = ShardPost::new(target, ctx.gate.clone());
    let from = (ctx.shard, id);
    to.post_relay(Relayed::Open { from, got });
    drop(make_coroutine(async move {
        loop {
            match stream.input.read().await {
                Ok(b) if !b.empty() => {
                    if !to.post_relay(Relayed::Data(from, b.as_slice().to_vec())) {
                        break;
                    }
                }
                _ => break,
            }
        }
        RELAYS.with(|r| r.borrow_mut().remove(&id));
        to.post_relay(Relayed::Closed(from));
        stream.close().await;
        Ok::<(), ExceptionPtr>(())
    }));
}

/// Closes relay `id` of this shard (its core closed it).
fn close_relay(id: u64) {
    if let Some(s) = RELAYS.with(|r| r.borrow_mut().remove(&id)) {
        Stream::shutdown(&s);
    }
}

/// What a connection's writer task sends.
#[derive(Default)]
struct OutQueue {
    buf: RefCell<Vec<u8>>,
    wake: Wake,
    closed: Cell<bool>,
}

async fn reader(
    mut input: InputStream<u8>,
    token: u64,
    io: Rc<CoreIo>,
) -> Result<(), ExceptionPtr> {
    let why = loop {
        match input.read().await {
            Ok(b) if !b.empty() => io.push_net(NetEvent::Data(token, b)),
            Ok(_) => break LinkDown::PeerClosed,
            Err(e) => break LinkDown::Read(e.to_string()),
        }
    };
    io.push_net(NetEvent::Closed(token, why));
    Ok(())
}

async fn writer(
    q: Rc<OutQueue>,
    mut out: OutputStream<u8>,
    token: u64,
    io: Rc<CoreIo>,
) -> Result<(), ExceptionPtr> {
    let mut batch = Vec::new();
    while !q.closed.get() {
        if q.buf.borrow().is_empty() {
            q.wake.wait().await;
            continue;
        }
        std::mem::swap(&mut *q.buf.borrow_mut(), &mut batch);
        let sent = async {
            out.write(&batch).await?;
            out.flush().await
        }
        .await;
        batch.clear();
        if let Err(e) = sent {
            io.push_net(NetEvent::Closed(token, LinkDown::Write(e.to_string())));
            break;
        }
    }
    let _ = out.close().await;
    Ok(())
}

/// An open connection of the core.
struct Conn {
    peer: NodeId,
    outbound: bool,
    rbuf: Vec<u8>,
    /// What its writer sends; none for a relayed connection.
    out: Option<Rc<OutQueue>>,
    sock: Option<Rc<RefCell<ConnectedSocket>>>,
    /// The shard and number of the relay that holds it.
    relay: Option<(u32, u64)>,
    /// The protocol version both nodes agreed on in its handshake: an SQL frame on a connection
    /// below [`crate::peer::SQL_FRAMES_VERSION`] closes it.
    version: u16,
}

enum LinkState {
    /// Not connected; the next frame dials.
    Idle,
    /// Waiting for the backoff.
    Backoff,
    /// Dial in progress.
    Dialing,
    /// Connected through this token.
    Up(u64),
}

struct Link {
    state: LinkState,
    pending: Vec<u8>,
    backoff_ms: u64,
    /// The protocol version both nodes spoke on the last connection (0: none yet).
    version: u16,
}

impl Link {
    fn new() -> Link {
        Link { state: LinkState::Idle, pending: Vec::new(), backoff_ms: 0, version: 0 }
    }
}

/// A core's connections to the other nodes.
pub(crate) struct Net {
    hello: Hello,
    tls: Option<PeerTls>,
    rng: Rng,
    io: Rc<CoreIo>,
    gate: Arc<Gate>,
    origin: Instant,
    conns: BTreeMap<u64, Conn>,
    links: BTreeMap<NodeId, Link>,
    /// Inter-node addresses announced in the `Hello` of incoming connections: used when the logic
    /// does not know a node's address yet (a node that just joined answers whoever reached it).
    learned: BTreeMap<NodeId, String>,
    /// The end of each link's backoff, in milliseconds of the core's clock.
    backoffs: BTreeSet<(u64, NodeId)>,
    relays: HashMap<(u32, u64), u64>,
    next_token: u64,
    events: VecDeque<NetEvent>,
    frame: Vec<u8>,
    /// The node stops: no dial any more ([`Net::leave`]).
    leaving: bool,
}

/// The wait before the next dial after a failure, from the last wait (0 after a dial that
/// succeeded): twice it, from [`BACKOFF_MIN_MS`] to [`BACKOFF_MAX_MS`] (023 FR-015).
fn next_backoff(last_ms: u64) -> u64 {
    last_ms.saturating_mul(2).clamp(BACKOFF_MIN_MS, BACKOFF_MAX_MS)
}

/// When the dial after a wait of `backoff` ms from `now_ms` is due, with `draw` (from
/// `0..=backoff / 2`) for a jitter of ±25 %, so that the nodes of a restarted cluster do not dial
/// in lockstep.
fn redial_at(now_ms: u64, backoff: u64, draw: u64) -> u64 {
    now_ms + backoff - backoff / 4 + draw
}

impl Net {
    pub(crate) fn new(
        hello: Hello,
        tls: Option<PeerTls>,
        seed: u64,
        io: Rc<CoreIo>,
        gate: Arc<Gate>,
        origin: Instant,
    ) -> Net {
        Net {
            hello,
            tls,
            rng: Rng::new(seed),
            io,
            gate,
            origin,
            conns: BTreeMap::new(),
            links: BTreeMap::new(),
            learned: BTreeMap::new(),
            backoffs: BTreeSet::new(),
            relays: HashMap::new(),
            next_token: 1,
            events: VecDeque::new(),
            frame: Vec::new(),
            leaving: false,
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Takes the events that arrived. Returns whether any did.
    pub(crate) fn collect(&mut self) -> bool {
        self.io.take_net(&mut self.events);
        !self.events.is_empty()
    }

    /// Delivers what was read on open connections (before the turn's clock, as the reads of a
    /// poller came first) and closes those that ended. Returns whether there was any.
    pub(crate) fn read<L: CoreLogic>(&mut self, logic: &mut L, now: Nanos) -> bool {
        let mut worked = false;
        let mut rest = VecDeque::new();
        while let Some(ev) = self.events.pop_front() {
            match ev {
                NetEvent::Data(token, buf) => {
                    worked = true;
                    self.on_data(token, buf.as_slice(), logic, now);
                }
                NetEvent::Closed(token, why) => {
                    worked = true;
                    if self.conns.contains_key(&token) {
                        self.close(token, why, logic);
                    }
                }
                other => rest.push_back(other),
            }
        }
        self.events = rest;
        worked
    }

    /// Whether events that come after the turn's clock wait.
    pub(crate) fn has_inputs(&self) -> bool {
        !self.events.is_empty()
    }

    /// Takes the dials, accepted and relayed connections that arrived, in order.
    pub(crate) fn inputs<L: CoreLogic>(&mut self, logic: &mut L, now: Nanos) {
        while let Some(ev) = self.events.pop_front() {
            match ev {
                NetEvent::Data(token, buf) => self.on_data(token, buf.as_slice(), logic, now),
                NetEvent::Closed(token, why) => {
                    if self.conns.contains_key(&token) {
                        self.close(token, why, logic);
                    }
                }
                NetEvent::Accepted(e) => {
                    self.learned.insert(e.got.hello.node_id, e.got.hello.peer_addr.clone());
                    let peer = e.got.hello.node_id;
                    let token = self.add_conn(e.stream, peer, false, e.got.version, e.got.rest);
                    self.deliver(token, logic, now);
                }
                NetEvent::Dialed(node, Ok(e)) => {
                    let version = e.got.version;
                    let token = self.add_conn(e.stream, node, true, version, e.got.rest);
                    let link = self.links.entry(node).or_insert_with(Link::new);
                    link.state = LinkState::Up(token);
                    link.backoff_ms = 0;
                    link.version = version;
                    let pending = std::mem::take(&mut link.pending);
                    // Frames that came with the handshake go first; garbage there closes it.
                    if self.deliver(token, logic, now) {
                        self.queue_on(token, &pending);
                    }
                }
                NetEvent::Dialed(node, Err(e)) => {
                    self.link_failed(node, LinkDown::Dial(e.to_string()), logic);
                }
                NetEvent::Relayed(r) => self.on_relayed(r, logic, now),
            }
        }
    }

    fn on_relayed<L: CoreLogic>(&mut self, r: Relayed, logic: &mut L, now: Nanos) {
        match r {
            Relayed::Open { from, got } => {
                self.learned.insert(got.hello.node_id, got.hello.peer_addr.clone());
                let token = self.next_token;
                self.next_token += 1;
                let conn = Conn {
                    peer: got.hello.node_id,
                    outbound: false,
                    rbuf: got.rest,
                    out: None,
                    sock: None,
                    relay: Some(from),
                    version: got.version,
                };
                self.conns.insert(token, conn);
                self.relays.insert(from, token);
                self.deliver(token, logic, now);
            }
            Relayed::Data(from, bytes) => {
                if let Some(&token) = self.relays.get(&from) {
                    self.on_data(token, &bytes, logic, now);
                }
            }
            Relayed::Closed(from) => {
                if let Some(&token) = self.relays.get(&from) {
                    self.close(token, LinkDown::PeerClosed, logic);
                }
            }
        }
    }

    fn add_conn(
        &mut self,
        stream: Stream,
        peer: NodeId,
        outbound: bool,
        version: u16,
        rest: Vec<u8>,
    ) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        let Stream { sock, input, output } = stream;
        let out = Rc::new(OutQueue::default());
        drop(make_coroutine(reader(input, token, self.io.clone())));
        drop(make_coroutine(writer(out.clone(), output, token, self.io.clone())));
        let conn = Conn {
            peer,
            outbound,
            rbuf: rest,
            out: Some(out),
            sock: Some(sock),
            relay: None,
            version,
        };
        self.conns.insert(token, conn);
        token
    }

    fn on_data<L: CoreLogic>(&mut self, token: u64, raw: &[u8], logic: &mut L, now: Nanos) {
        let Some(conn) = self.conns.get_mut(&token) else { return };
        conn.rbuf.extend_from_slice(raw);
        self.deliver(token, logic, now);
    }

    /// Delivers what is buffered on `token` and closes it if a frame is invalid. Returns whether
    /// it is still open.
    fn deliver<L: CoreLogic>(&mut self, token: u64, logic: &mut L, now: Nanos) -> bool {
        let valid = self.read_frames(token, logic, now);
        if !valid {
            self.close(token, LinkDown::InvalidFrame, logic);
        }
        valid
    }

    /// Delivers the complete frames buffered on `token`. Returns `false` at an invalid one
    /// (nothing after it is delivered; the contract closes the connection).
    fn read_frames<L: CoreLogic>(&mut self, token: u64, logic: &mut L, now: Nanos) -> bool {
        let conn = self.conns.get_mut(&token).expect("open connection");
        let mut pos = 0;
        let valid = loop {
            match decode_frame(&conn.rbuf[pos..]) {
                // A frame of a protocol the connection's nodes did not agree on is invalid there.
                Ok(Some((msg, _))) if !carries(conn.version, &msg) => break false,
                Ok(Some((msg, used))) => {
                    pos += used;
                    logic.on_peer(conn.peer, msg, now);
                }
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        conn.rbuf.drain(..pos);
        valid
    }

    /// Closes connection `token`, which ended for `why`; an outbound one takes its link down.
    fn close<L: CoreLogic>(&mut self, token: u64, why: LinkDown, logic: &mut L) {
        let conn = self.conns.remove(&token).expect("open connection");
        self.drop_conn(&conn);
        if conn.outbound {
            self.link_failed(conn.peer, why, logic);
        }
    }

    fn drop_conn(&mut self, conn: &Conn) {
        if let Some(q) = &conn.out {
            q.closed.set(true);
            q.wake.wake();
        }
        if let Some(s) = &conn.sock {
            Stream::shutdown(s);
        }
        if let Some(from) = conn.relay {
            self.relays.remove(&from);
            ShardPost::new(from.0, self.gate.clone()).post(move || close_relay(from.1));
        }
    }

    /// Closes every connection (a stopping core).
    pub(crate) fn close_all(&mut self) {
        for (_, conn) in std::mem::take(&mut self.conns) {
            self.drop_conn(&conn);
        }
    }

    /// The outbound link to `node` is down for `why`: drop what was queued, tell the logic and
    /// redial later.
    fn link_failed<L: CoreLogic>(&mut self, node: NodeId, why: LinkDown, logic: &mut L) {
        crate::counters::record_peer_link_failed();
        let link = self.links.entry(node).or_insert_with(Link::new);
        link.pending.clear();
        // An announced address that fails is forgotten: the next dial uses the logic's, which may
        // be newer (the node moved again without dialing us).
        self.learned.remove(&node);
        if self.leaving {
            // A node that stops dials no one again: the link stays down.
            link.state = LinkState::Idle;
        } else {
            let backoff = next_backoff(link.backoff_ms);
            link.backoff_ms = backoff;
            link.state = LinkState::Backoff;
            let draw = self.rng.range(0, backoff / 2 + 1);
            self.backoffs.insert((redial_at(self.now_ms(), backoff, draw), node));
        }
        logic.peer_unreachable(node, &why);
    }

    /// The node stops (its clients and statements end before its cores do): the core dials no
    /// other node any more, and frames for a node it has no connection to are dropped. Its open
    /// connections stay until the core stops.
    pub(crate) fn leave(&mut self) {
        self.leaving = true;
        self.backoffs.clear();
        for link in self.links.values_mut() {
            if !matches!(link.state, LinkState::Up(_)) {
                link.state = LinkState::Idle;
                link.pending.clear();
            }
        }
    }

    /// When the next backoff ends, in nanoseconds of the core's clock.
    pub(crate) fn next_deadline(&self) -> Option<Nanos> {
        self.backoffs.first().map(|(ms, _)| Nanos::from_millis(*ms))
    }

    /// Ends the backoffs that are due: a link with frames waiting dials again.
    pub(crate) fn backoffs_done<L: CoreLogic>(&mut self, logic: &L) {
        let now = self.now_ms();
        while let Some(&(at, node)) = self.backoffs.first() {
            if at > now {
                break;
            }
            self.backoffs.pop_first();
            let link = self.links.get_mut(&node).expect("link of a backoff");
            link.state = LinkState::Idle;
            if !link.pending.is_empty() {
                self.dial(node, logic);
            }
        }
    }

    fn dial<L: CoreLogic>(&mut self, node: NodeId, logic: &L) {
        if self.leaving {
            self.links.get_mut(&node).expect("link").pending.clear();
            return;
        }
        // The address the node itself announced in its last `Hello` is newer than the logic's
        // (a node that came back on another port); the logic's serves nodes that never dialed us.
        let Some(addr) = self.learned.get(&node).cloned().or_else(|| logic.peer_addr(node)) else {
            // Unknown address: nothing to dial; frames are dropped (Raft resends).
            self.links.get_mut(&node).expect("link").pending.clear();
            return;
        };
        self.links.get_mut(&node).expect("link").state = LinkState::Dialing;
        let hello = self.hello.clone();
        let client = self.tls.as_ref().map(PeerTls::client);
        let io = self.io.clone();
        let seed = self.rng.next_u64();
        drop(make_coroutine(async move {
            let r = dial(node, addr, hello, client, seed).await;
            io.push_net(NetEvent::Dialed(node, r));
            Ok::<(), ExceptionPtr>(())
        }));
    }

    /// Queues `msg` for `node`: on its connection, or waiting for one (dialed if idle).
    pub(crate) fn send_to<L: CoreLogic>(&mut self, node: NodeId, msg: &PeerMsg, logic: &mut L) {
        let mut frame = std::mem::take(&mut self.frame);
        frame.clear();
        // A forwarded request or answer larger than a frame goes in pieces to a node that reads
        // them (protocol 6). A frame that cannot be encoded even so is the logic's bug; it is
        // dropped like a lost message rather than taking the core down.
        let version = version_for(self.links.get(&node).map_or(0, |l| l.version), msg);
        if encode_frame_for(msg, false, version, &mut frame).is_ok() {
            self.send_bytes(node, &frame, logic);
        }
        self.frame = frame;
    }

    fn send_bytes<L: CoreLogic>(&mut self, node: NodeId, frame: &[u8], logic: &mut L) {
        let link = self.links.entry(node).or_insert_with(Link::new);
        match link.state {
            LinkState::Up(token) => self.queue_on(token, frame),
            // A node that stops keeps no frame for a link it will not dial.
            LinkState::Idle | LinkState::Backoff | LinkState::Dialing if self.leaving => {}
            LinkState::Idle | LinkState::Backoff | LinkState::Dialing => {
                if link.pending.len() + frame.len() <= MAX_PENDING {
                    link.pending.extend_from_slice(frame);
                }
                if matches!(link.state, LinkState::Idle) {
                    self.dial(node, logic);
                }
            }
        }
    }

    /// Whether the links to other nodes are plaintext: only then does the task send the bytes of
    /// files itself (023 FR-017).
    pub(crate) fn plaintext(&self) -> bool {
        self.tls.is_none()
    }

    /// An answer that ends with `data`, the bytes of a file the disk executor read (023 FR-017):
    /// its head and the bytes go as one frame; one that would pass the frame's limit goes as its
    /// fallback.
    pub(crate) fn send_file_bytes<L: CoreLogic>(
        &mut self,
        node: NodeId,
        send: &FileSend,
        data: &[u8],
        logic: &mut L,
    ) {
        let version = self.links.get(&node).map_or(0, |l| l.version);
        match send.frame_head(version) {
            Some(head) if data.len() == send.len as usize => {
                let mut frame = head;
                frame.extend_from_slice(data);
                self.send_bytes(node, &frame, logic);
            }
            _ => self.send_to(node, &send.fallback(), logic),
        }
    }

    /// Queues `bytes` on connection `token`: its writer sends what a turn queued in one write.
    fn queue_on(&mut self, token: u64, bytes: &[u8]) {
        let conn = self.conns.get(&token).expect("connection of an up link");
        let Some(q) = &conn.out else { return };
        q.buf.borrow_mut().extend_from_slice(bytes);
        q.wake.wake();
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    /// Dials refused one after another wait 10, 20, 40… ms, up to 1 s (023 FR-015).
    #[test]
    fn refused_dials_wait_twice_as_long_each_time_up_to_a_second() {
        let mut waits = Vec::new();
        let mut last = 0;
        for _ in 0..10 {
            last = next_backoff(last);
            waits.push(last);
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 320, 640, 1_000, 1_000, 1_000]);
        // ±25 %: from three quarters of the wait to five quarters.
        assert_eq!(redial_at(5_000, 160, 0), 5_120);
        assert_eq!(redial_at(5_000, 160, 80), 5_200);
    }

    #[test]
    fn a_dial_tries_another_port_of_its_core_only_while_the_port_is_taken() {
        assert_eq!(after_failed_try(Some(ErrorKind::AddrInUse), 1), AfterTry::OtherPort);
        assert_eq!(after_failed_try(Some(ErrorKind::AddrNotAvailable), 15), AfterTry::OtherPort);
        // The core's ports all taken: the system picks one, and the connection is relayed.
        let last = SOURCE_PORT_TRIES;
        assert_eq!(after_failed_try(Some(ErrorKind::AddrInUse), last), AfterTry::SystemPort);
        // A refused dial ends at once: the link's backoff decides when it is tried again.
        assert_eq!(after_failed_try(Some(ErrorKind::ConnectionRefused), 1), AfterTry::GiveUp);
        assert_eq!(after_failed_try(None, 1), AfterTry::GiveUp);
    }

    #[test]
    fn the_system_error_of_a_taken_port_reads_as_address_in_use() {
        let e = ExceptionPtr::from(SystemError::new(98, "bind"));
        assert_eq!(error_kind(&e), Some(ErrorKind::AddrInUse));
        let e = ExceptionPtr::from(std::io::Error::from(ErrorKind::ConnectionRefused));
        assert_eq!(error_kind(&e), Some(ErrorKind::ConnectionRefused));
    }

    /// The source port names the dialer's core and lies above the system's ephemeral ports, where
    /// no connection the kernel numbered holds it.
    #[test]
    fn a_source_port_names_its_core_above_the_system_s_ephemeral_ports() {
        let mut rng = Rng::new(7);
        for cores in [2u16, 3, 7, 64] {
            for core in 0..cores {
                for _ in 0..200 {
                    let p = u32::from(source_port(&mut rng, core, cores));
                    assert!(SOURCE_PORTS.contains(&p), "{p} of core {core} of {cores}");
                    assert_eq!(p % u32::from(cores), u32::from(core), "{p}");
                }
            }
        }
    }
}
