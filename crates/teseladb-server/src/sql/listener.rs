//! The port of the BI tools (025 FR-070, FR-071, FR-079): `--sql-port` (27300) on the addresses of `--sql-bind`, with
//! the version 3 of the protocol the BI tools speak as `teseladb-sqlwire`'s state machine. A connection is a task of the
//! shard that accepted it, as every port of the node (023 FR-022); its statements run in engine threads of that shard
//! ([`crate::engine_jobs`]) as the `sql` command of the drivers' port ([`super::bi`]).
//!
//! The protocol asks for TLS in clear (`SSLRequest`): the port answers `S` and runs the handshake of the node's TLS
//! over the same socket, with the certificate and the rules of the clients' port (013 FR-007, FR-034); with
//! `requireTLS` a start without TLS is refused. The hash of the certificate served binds SCRAM-SHA-256-PLUS
//! (`tls-server-end-point`, RFC 5929).
//!
//! Each connection counts among the open connections of the clients' port (`net.maxIncomingConnections`) and, once
//! its user signed in, among those of its tenant (`maxConnections`). A cancellation names its connection by the key
//! of 64 random bits the node gave it, compared in constant time over every open connection of the node.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::iostream::{DataSink, DataSource};
use teseladb::engine::net::api::{ConnectedSocket, ConnectedSocketInputStreamConfig};
use teseladb_auth::throttle::{FailedLogins, user_key};
use teseladb_crypto::HashAlgorithm;
use teseladb_io::engine::accept::{AcceptConfig, Acceptor, MakeSide, Side, Taken};
use teseladb_io::engine::tls_stream::{self, Sniff, TlsSession};
use teseladb_sqlwire::cancel::CancelKey;
use teseladb_sqlwire::connection::{Config, Connection, START_DEADLINE_MS, Step};
use teseladb_sqlwire::errors::{SqlError, sqlstate};
use teseladb_tls::ServerConfig;
use teseladb_x509::SignatureAlgorithm;

use super::bi::BiEngine;
use crate::backend::{NodeHandle, ServerBackend};
use crate::client_listener::NodeState;
use crate::rest_executor::NodeExecutor;
use crate::shard_port::{bounded, packet};
use crate::tls_port::{TlsMode, TlsPort};

/// The default `--sql-port`.
pub const DEFAULT_SQL_PORT: u16 = 27_300;
/// The name of the port in its errors.
pub const PORT_NAME: &str = "SQL port";
/// The time zone the start announces.
const TIME_ZONE: &str = "UTC";
/// What the reader asks of the socket at a time.
const INPUT: ConnectedSocketInputStreamConfig = ConnectedSocketInputStreamConfig {
    buffer_size: 16 << 10,
    min_buffer_size: 512,
    max_buffer_size: 128 << 10,
};
/// The output stream's buffer: unused, the sink is detached before any write.
const OUTPUT: usize = 8 << 10;

/// What the port of the BI tools needs.
#[derive(Clone, Debug)]
pub struct SqlPortConfig {
    /// Addresses to listen on (`--sql-bind` with `--sql-port`).
    pub addrs: Vec<SocketAddr>,
    /// TLS: the clients' port's (`None` with `--insecure`, which takes plain connections only).
    pub tls: Option<TlsPort>,
}

/// What every connection of the port shares.
pub struct SqlService {
    handle: NodeHandle,
    state: Arc<dyn NodeState>,
    tls: Option<TlsPort>,
    /// The open connections of the clients' port, which this port's count in (`net.maxIncomingConnections`).
    open: Arc<AtomicUsize>,
    /// `--maxConns`.
    max: usize,
    /// The node's key of the salts of users that do not exist (FR-071).
    decoy_key: [u8; 32],
}

impl SqlService {
    /// The server side of TLS of the port, offering the protocol's ALPN, or `None` without TLS: the same for a TLS
    /// started after `SSLRequest` and for one started at once (direct TLS), which must agree on that ALPN.
    fn tls_config(&self) -> Option<Arc<ServerConfig>> {
        let port = self.tls.as_ref().filter(|t| t.mode != TlsMode::Disabled)?;
        port.with_alpn(&[teseladb_names::SQL_WIRE_ALPN.as_bytes().to_vec()]).config()
    }

    /// The service of the node of `handle`, counting its connections in `open` up to `max` with the clients' port.
    #[must_use]
    pub fn new(
        handle: NodeHandle,
        state: Arc<dyn NodeState>,
        tls: Option<TlsPort>,
        open: Arc<AtomicUsize>,
        max: usize,
    ) -> SqlService {
        let mut decoy_key = [0u8; 32];
        fill(&mut decoy_key);
        SqlService { handle, state, tls, open, max, decoy_key }
    }
}

/// Random bytes of the system, mixed with the clock so that a failing generator still varies them.
fn fill(out: &mut [u8]) {
    let _filled = teseladb_sys::fill_random(out);
    let clock = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    for (x, y) in out.iter_mut().zip(clock.to_le_bytes().iter().cycle()) {
        *x ^= *y;
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Runs `f` on the node's failed password attempts, by source address and by user, which the drivers' port, the BI
/// port and Flight SQL share on every shard (013, FR-071, FR-076).
pub(crate) fn with_failed_logins<T>(
    exec: &NodeExecutor,
    f: impl FnOnce(&mut FailedLogins) -> T,
) -> T {
    let table = exec.failed_logins();
    let mut guard = table.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut guard)
}

/// The open connections of the node's port of the BI tools, by key, for the cancellations (FR-025).
static CANCELS: Mutex<Vec<(CancelKey, Weak<AtomicBool>)>> = Mutex::new(Vec::new());

/// A connection's place among those a cancellation may name; it leaves when dropped.
struct Registered(CancelKey);

impl Registered {
    fn new(key: CancelKey, flag: &Arc<AtomicBool>) -> Registered {
        let mut all = CANCELS.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, f)| f.strong_count() > 0);
        all.push((key, Arc::downgrade(flag)));
        Registered(key)
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut all = CANCELS.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(k, f)| *k != self.0 && f.strong_count() > 0);
    }
}

/// Cuts the statement of the connection whose key `key` is: every open connection is compared, in constant time and
/// without stopping at the first that matches, so how long a cancellation takes says nothing of the keys.
pub fn cancel(key: CancelKey) {
    let all = CANCELS.lock().unwrap_or_else(PoisonError::into_inner);
    for (mine, flag) in all.iter() {
        let hit = mine.matches(key.process_id, key.secret_key);
        if let Some(flag) = flag.upgrade()
            && hit
        {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// The data of the channel binding `tls-server-end-point` (RFC 5929, 4.1) of a session served with `config`: the hash
/// of the certificate served, with the hash of its signature, SHA-256 for MD5 and SHA-1 and for the signatures without
/// one (Ed25519).
#[must_use]
pub fn end_point(config: &ServerConfig, session: &TlsSession) -> Vec<u8> {
    let name = session.server_name();
    let Some(leaf) = config.identity_for(name.as_deref()).chain.first() else {
        return Vec::new();
    };
    let hash = match leaf.signature_algorithm {
        SignatureAlgorithm::RsaPkcs1(h)
        | SignatureAlgorithm::Ecdsa(h)
        | SignatureAlgorithm::RsaPss { hash: h, .. } => h,
        SignatureAlgorithm::Ed25519 => HashAlgorithm::Sha256,
    };
    let hash = match hash {
        HashAlgorithm::Sha1 => HashAlgorithm::Sha256,
        other => other,
    };
    hash.hash(leaf.der()).as_ref().to_vec()
}

/// The port running on every shard.
#[derive(Clone, Debug)]
pub struct SqlPort(Acceptor);

impl SqlPort {
    /// Listens on the addresses of `cfg` on every shard and serves the connections with `service`. Runs on shard 0.
    ///
    /// # Errors
    ///
    /// A failed future when an address does not listen.
    pub fn start(cfg: SqlPortConfig, service: Arc<SqlService>) -> Future<SqlPort> {
        let accept = AcceptConfig {
            name: PORT_NAME,
            addrs: cfg.addrs,
            // The start and the authentication have their own 10 s, kept by each connection.
            handshake: Duration::from_millis(START_DEADLINE_MS),
            max_connections: None,
            local_address: false,
        };
        let make: MakeSide<SqlSide> = Arc::new(move |_| {
            Rc::new(SqlSide {
                service: service.clone(),
                next: Cell::new(0),
                open: RefCell::new(Vec::new()),
            })
        });
        Acceptor::start(accept, make).then(|a| -> Result<SqlPort, ExceptionPtr> { Ok(SqlPort(a)) })
    }

    /// The addresses it listens on.
    #[must_use]
    pub fn addrs(&self) -> &[SocketAddr] {
        self.0.addrs()
    }

    /// Stops accepting, closes the open connections and resolves once they ended.
    pub fn stop(&self) -> Future<()> {
        self.0.stop()
    }
}

/// The port on one shard.
struct SqlSide {
    service: Arc<SqlService>,
    next: Cell<u64>,
    open: RefCell<Vec<(u64, Rc<RefCell<ConnectedSocket>>)>>,
}

/// The connections of the port open on the node now, and those it took since it started (FR-086).
static OPEN: AtomicUsize = AtomicUsize::new(0);
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The meter of the port's connections: those open now and those taken since the node started
/// (`teseladb_sql_connections{port="sql"}`, `teseladb_sql_connections_total{port="sql"}`, written by
/// [`super::metrics::render`]).
#[must_use]
pub fn connections() -> (usize, usize) {
    (OPEN.load(Ordering::Relaxed), TAKEN.load(Ordering::Relaxed))
}

/// A connection counted among the open ones while it lives.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        OPEN.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Side for SqlSide {
    fn sniff(&self) -> Sniff {
        // The protocol asks for TLS in clear (`SSLRequest`), or starts it at once (direct TLS, the clients of the
        // protocol's version 17 with `sslnegotiation=direct`): a first byte that opens a TLS handshake is that.
        match self.service.tls_config() {
            Some(config) => Sniff::Either(config),
            None => Sniff::Plain,
        }
    }

    async fn serve(self: Rc<Self>, conn: Taken) {
        let svc = self.service.clone();
        // Past `--maxConns` (with the clients' port's) a connection closes at once, as there.
        if svc.state.closed() || svc.open.load(Ordering::Acquire) >= svc.max {
            return;
        }
        svc.open.fetch_add(1, Ordering::AcqRel);
        OPEN.fetch_add(1, Ordering::Relaxed);
        TAKEN.fetch_add(1, Ordering::Relaxed);
        let _counted = Counted(svc.open.clone());
        let socket = Rc::new(RefCell::new(conn.socket));
        let key = self.next.get();
        self.next.set(key + 1);
        self.open.borrow_mut().push((key, socket.clone()));
        let peer = conn.peer.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
        let direct = conn.tls;
        // A connection ends badly most often because its client went away (a reset, a broken TLS record): logged
        // for diagnosis at debug, and the socket is shut either way.
        if let Err(e) = serve_connection(&svc, &socket, peer, direct).await {
            crate::log::defer_failure(
                crate::log::Level::Debug,
                "A connection of the SQL port ended with an error",
                &e,
            );
        }
        self.open.borrow_mut().retain(|(k, _)| *k != key);
        shut(&socket);
    }

    fn stop(&self) {
        for (_, s) in self.open.borrow().iter() {
            shut(s);
        }
    }
}

/// Shuts a socket down both ways, unless it is being handed to TLS.
fn shut(socket: &Rc<RefCell<ConnectedSocket>>) {
    let mut s = socket.borrow_mut();
    if s.is_valid() {
        s.shutdown_input();
        s.shutdown_output();
    }
}

/// The streams of a socket: what it reads and where it writes.
struct Streams {
    input: DataSource,
    output: DataSink,
}

fn streams(socket: &Rc<RefCell<ConnectedSocket>>) -> Result<Streams, ExceptionPtr> {
    let mut s = socket.borrow_mut();
    let input = s.input(INPUT).detach()?;
    let output = s.output(OUTPUT).detach()?;
    Ok(Streams { input, output })
}

/// One connection's state: the protocol's machine, its engine, and what it counts.
struct Session {
    conn: Connection,
    engine: BiEngine,
    /// The tenant the connection counts for once its user signed in.
    counted: Option<u32>,
    handle: NodeHandle,
}

impl Session {
    /// Gives the protocol the bytes that came at `now`; the step and the bytes to send. Runs in an engine thread.
    fn receive(&mut self, bytes: &[u8], now: u64) -> (Step, Vec<u8>) {
        let was_ready = self.conn.is_ready();
        let step = self.conn.receive(bytes, now, &mut self.engine);
        if !was_ready && self.conn.is_ready() {
            if let Err(fatal) = self.signed_in() {
                // The protocol had answered the proof: the answer is replaced by the refusal.
                drop(self.conn.take_output());
                let mut out = Vec::new();
                fatal.response().write(&mut out);
                return (Step::Close, out);
            }
        } else if !was_ready && step == Step::Close {
            self.failed();
        }
        (step, self.conn.take_output())
    }

    /// The user proved its password: it signs in on the executor as on the drivers' port (restrictions, the tenant's
    /// state and access list, the audit), and counts among its tenant's connections (FR-079).
    fn signed_in(&mut self) -> Result<(), SqlError> {
        let refused =
            || SqlError::fatal(sqlstate::INVALID_PASSWORD, "password authentication failed");
        let Some((user, db)) = self.engine.asked().cloned() else { return Err(refused()) };
        let exec = self.engine.executor().clone();
        let mut exec = exec.borrow_mut();
        exec.login_proven(&user, &db, true).map_err(|_| refused())?;
        // The password was right: the user's failed attempts are forgotten.
        with_failed_logins(&exec, |f| f.succeeded(&user_key(&user, &db)));
        let Some((tenant, name)) = exec.signed_in() else { return Ok(()) };
        if tenant == 0 {
            return Ok(());
        }
        let limits = exec.tenant_state(tenant).map(|s| s.limits).unwrap_or_default();
        if crate::tenant_limits::is_service_user(&limits, &name) {
            return Ok(());
        }
        let routes = &self.handle.routes;
        if !routes.limiter().connect(tenant, limits.max_connections, crate::clock::wall_ms()) {
            return Err(SqlError::fatal(
                sqlstate::TOO_MANY_CONNECTIONS,
                "too many connections for the tenant",
            ));
        }
        self.counted = Some(tenant);
        Ok(())
    }

    /// The start ended without a session: a failed authentication goes to the audit log and counts for the client's
    /// address and the user in the limit of failed password attempts.
    fn failed(&mut self) {
        if let Some((user, db)) = self.engine.asked().cloned() {
            // Only a user that exists counts for itself: a made-up name would take the room of the users followed
            // (security review R54); the address counts either way.
            let key = self.engine.asked_exists().then(|| user_key(&user, &db));
            let (address, now) = (self.engine.address().to_owned(), crate::clock::wall_ms());
            let exec = self.engine.executor().clone();
            let mut exec = exec.borrow_mut();
            with_failed_logins(&exec, |f| f.failed(Some(&address), key.as_deref(), now));
            // Run for the audit of the failed attempt it writes: with `proved` false it always answers
            // `AuthenticationFailed`, which the connection already sent the client.
            let _ = exec.login_proven(&user, &db, false);
        }
    }

    /// The connection ended: its tenant's count goes down; the cursors of its statements are killed as its
    /// portals and engine drop. Runs in an engine thread.
    fn end(self) {
        if let Some(tenant) = self.counted {
            self.handle.routes.limiter().disconnect(tenant);
        }
        drop(self.conn);
        drop(self.engine);
    }
}

/// Serves one connection until it ends.
async fn serve_connection(
    svc: &Arc<SqlService>,
    socket: &Rc<RefCell<ConnectedSocket>>,
    peer: SocketAddr,
    direct: Option<TlsSession>,
) -> Result<(), ExceptionPtr> {
    // Direct TLS is taken only with the protocol's ALPN agreed, as the protocol's servers require: a client of
    // another protocol that reached this port over TLS gets nothing.
    let direct_binding = match (&direct, svc.tls_config()) {
        (None, _) => None,
        (Some(session), Some(config))
            if session.alpn().as_deref() == Some(teseladb_names::SQL_WIRE_ALPN.as_bytes()) =>
        {
            Some(end_point(&config, session))
        }
        (Some(_), _) => return Ok(()),
    };
    let started = Instant::now();
    let start_left = || {
        Duration::from_millis(START_DEADLINE_MS)
            .saturating_sub(started.elapsed())
            .max(Duration::from_millis(1))
    };
    let mut random = [0u8; 8 + 18 + 16];
    fill(&mut random);
    let mut key_bits = [0u8; 8];
    key_bits.copy_from_slice(&random[..8]);
    let cancel_key = CancelKey::from_random(u64::from_le_bytes(key_bits));
    let mut lsid = [0u8; 16];
    lsid.copy_from_slice(&random[26..42]);
    let tls_config =
        svc.tls.as_ref().filter(|t| t.mode != TlsMode::Disabled).and_then(TlsPort::config);
    let config = Config {
        tls_available: tls_config.is_some(),
        tls_required: tls_config.is_some()
            && svc.tls.as_ref().is_some_and(|t| t.mode == TlsMode::RequireTls),
        node_version: crate::VERSION.to_owned(),
        time_zone: TIME_ZONE.to_owned(),
        server_nonce: teseladb_x509::pem::base64_encode(&random[8..26]),
        decoy_key: svc.decoy_key,
        cancel_key,
    };
    let flag = Arc::new(AtomicBool::new(false));
    let _registered = Registered::new(cancel_key, &flag);
    let seed = u64::from_le_bytes(key_bits).rotate_left(17);
    let mut exec = NodeExecutor::new(
        &svc.handle,
        ServerBackend::new(svc.handle.clone(), seed).with_sql_port(super::metrics::Port::Sql),
        svc.state.clone(),
    );
    exec.set_peer(&peer.to_string(), true);
    let engine = BiEngine::new(Rc::new(RefCell::new(exec)), lsid, flag, peer.ip().to_string());
    let mut conn = Connection::new(config, now_ms());
    if let Some(binding) = direct_binding {
        // The start comes inside the TLS the client opened: it is that of an `SSLRequest` answered `S`.
        conn.tls_established(binding);
    }
    let session = Rc::new(RefCell::new(Some(Session {
        conn,
        engine,
        counted: None,
        handle: svc.handle.clone(),
    })));
    let mut io = streams(socket)?;
    let result = run(svc, socket, &session, &mut io, start_left).await;
    // The connection's statements end in an engine thread: their cursors are killed there.
    let ending = session.clone();
    let ended = crate::engine_jobs::run(move || {
        if let Some(s) = ending.borrow_mut().take() {
            s.end();
        }
    })
    .await;
    // Cursors that could not be killed end at the cursors' idle timeout; the log says why.
    if let Err(e) = ended {
        crate::log::defer_failure(
            crate::log::Level::Warn,
            "The statements of an ended SQL connection were not ended",
            &e,
        );
    }
    result
}

/// Reads, answers and writes until the connection ends.
async fn run(
    svc: &Arc<SqlService>,
    socket: &Rc<RefCell<ConnectedSocket>>,
    session: &Rc<RefCell<Option<Session>>>,
    io: &mut Streams,
    start_left: impl Fn() -> Duration,
) -> Result<(), ExceptionPtr> {
    loop {
        let (ready, pending, due) = session.borrow().as_ref().map_or((false, false, 0), |s| {
            (s.conn.is_ready(), s.conn.has_pending(), s.conn.deadline_ms())
        });
        // A result paused at a full output goes on once its output was sent, before anything more is read: the
        // connection never holds a whole result in memory.
        let bytes = if pending {
            Vec::new()
        } else {
            // Every read has the connection's deadline: the start's 10 s, then its idle limit once the user is in.
            let read = io.input.get();
            let read = if ready {
                let left = Duration::from_millis(due.saturating_sub(now_ms()).max(1));
                bounded(socket, left, "the connection stayed idle past its limit", read)
            } else {
                bounded(socket, start_left(), "the start took longer than 10 s", read)
            };
            match read.await {
                Ok(b) if !b.empty() => b.as_slice().to_vec(),
                _ => return Ok(()),
            }
        };
        let s = session.clone();
        let (step, out) = crate::engine_jobs::run(move || {
            let mut s = s.borrow_mut();
            match s.as_mut() {
                Some(s) => s.receive(&bytes, now_ms()),
                None => (Step::Close, Vec::new()),
            }
        })
        .await?;
        if !out.is_empty() {
            io.output.put(packet(out)).await?;
        }
        match step {
            Step::Continue => {}
            Step::Close => return Ok(()),
            Step::Cancel(key) => {
                cancel(key);
                return Ok(());
            }
            Step::StartTls => {
                let Some(config) = svc.tls_config() else {
                    return Ok(());
                };
                *io = upgrade(socket, config, start_left(), session).await?;
            }
        }
    }
}

/// Runs the TLS handshake over the connection's socket after its `S`, and gives the protocol the binding of the
/// certificate served; the streams of the TLS socket.
async fn upgrade(
    socket: &Rc<RefCell<ConnectedSocket>>,
    config: Arc<ServerConfig>,
    left: Duration,
    session: &Rc<RefCell<Option<Session>>>,
) -> Result<Streams, ExceptionPtr> {
    // The plain streams are dropped with the old value of the caller's `io` once these replace it; the socket moves to
    // the handshake, and the slot holds an empty socket (not valid) until it comes back.
    let plain = std::mem::take(&mut *socket.borrow_mut());
    let tls = tls_stream::server(plain, config.clone(), Some(left)).await?;
    let binding = end_point(&config, &tls.session);
    *socket.borrow_mut() = tls.socket;
    if let Some(s) = session.borrow_mut().as_mut() {
        s.conn.tls_established(binding);
    }
    streams(socket)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A key no other test of the process registers.
    fn key(n: u64) -> CancelKey {
        CancelKey::from_random(0x5ee0_0000_0000_0000 | n)
    }

    #[test]
    fn a_cancellation_with_the_connection_s_key_raises_its_flag() {
        let flag = Arc::new(AtomicBool::new(false));
        let _registered = Registered::new(key(1), &flag);
        cancel(key(1));
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn a_cancellation_with_another_key_raises_nothing() {
        let flag = Arc::new(AtomicBool::new(false));
        let _registered = Registered::new(key(2), &flag);
        cancel(key(3));
        let half = key(2);
        cancel(CancelKey { process_id: half.process_id, secret_key: half.secret_key ^ 1 });
        assert!(!flag.load(Ordering::Relaxed), "a key right only in part is wrong");
    }

    #[test]
    fn a_connection_that_ended_is_no_longer_cancelled() {
        let flag = Arc::new(AtomicBool::new(false));
        drop(Registered::new(key(4), &flag));
        cancel(key(4));
        assert!(!flag.load(Ordering::Relaxed));
        let left = CANCELS.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(!left.iter().any(|(k, _)| *k == key(4)), "its place left with it");
    }

    #[test]
    fn a_flag_already_dropped_is_passed_over_and_cleared_at_the_next_registration() {
        let gone = Arc::new(AtomicBool::new(false));
        let stale = Registered::new(key(5), &gone);
        drop(gone);
        cancel(key(5));
        let flag = Arc::new(AtomicBool::new(false));
        let _registered = Registered::new(key(6), &flag);
        {
            let all = CANCELS.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(!all.iter().any(|(k, _)| *k == key(5)), "a dead flag leaves the table");
        }
        drop(stale);
        cancel(key(6));
        assert!(flag.load(Ordering::Relaxed), "the others are still cancelled");
    }

    #[test]
    fn two_connections_with_their_own_keys_are_cancelled_apart() {
        let (a, b) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let _ra = Registered::new(key(7), &a);
        let _rb = Registered::new(key(8), &b);
        cancel(key(8));
        assert!(!a.load(Ordering::Relaxed));
        assert!(b.load(Ordering::Relaxed));
    }
}
