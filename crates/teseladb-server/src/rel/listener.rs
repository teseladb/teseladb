//! The port of the relational layer (036 FR-001, FR-002, FR-012): it takes the connections, runs their TLS and reads their
//! start; [`Conn`] does the rest.

use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::iostream::{DataSink, DataSource};
use teseladb::engine::net::api::{ConnectedSocket, ConnectedSocketInputStreamConfig};
use teseladb_io::engine::accept::{AcceptConfig, Acceptor, MakeSide, Side as AcceptSide, Taken};
use teseladb_io::engine::tls_stream::{self, Sniff, TlsSession};
use teseladb_rel_core::{Severity, SqlError, SqlState, states};
use teseladb_rel_session::node::{Ask, Encryption, Peers};
use teseladb_rel_session::start::Client;
use teseladb_sqlwire::rel::auth::CertNames;
use teseladb_sqlwire::rel::frame::Frames;
use teseladb_sqlwire::rel::out;
use teseladb_sqlwire::rel::start::{ALPN, Start, Startup, Step};
use teseladb_tls::suites::CipherSuite;
use teseladb_tls::{ServerConfig, Version};

use super::conn::{Conn, LOGIN};
use super::peers::NodePeers;
use super::side::Side;
use super::{RelNode, RelPortConfig, now, random};
use crate::log::{Level, defer_failure};
use crate::shard_port::{bounded, packet};
use crate::sql::listener::end_point;
use crate::tls_port::TlsMode;

/// The name of the port in its errors.
pub const PORT_NAME: &str = "SQL port";
/// What is read of a socket at a time.
const INPUT: ConnectedSocketInputStreamConfig = ConnectedSocketInputStreamConfig {
    buffer_size: 16 << 10,
    min_buffer_size: 512,
    max_buffer_size: 128 << 10,
};
/// The buffer of the output, which nothing uses: what is written goes at once.
const OUTPUT: usize = 8 << 10;
/// The bytes of the random part of the node when a client proves its password.
const NONCE: usize = 18;

/// The port in every shard.
#[derive(Clone, Debug)]
pub struct RelPort(Acceptor);

impl RelPort {
    /// Listens on every shard and serves what comes. Runs on shard 0.
    ///
    /// # Errors
    ///
    /// A failed future when an address does not listen.
    pub fn start(cfg: &RelPortConfig, node: Arc<RelNode>) -> Future<RelPort> {
        let accept = AcceptConfig {
            name: PORT_NAME,
            addrs: cfg.addrs.clone(),
            handshake: LOGIN,
            max_connections: None,
            local_address: true,
        };
        let make: MakeSide<Shard> = Arc::new(move |_| {
            Rc::new(Shard { side: Side::start(node.clone()), open: RefCell::default() })
        });
        Acceptor::start(accept, make).then(|a| -> Result<RelPort, ExceptionPtr> { Ok(RelPort(a)) })
    }

    /// Its addresses.
    #[must_use]
    pub fn addrs(&self) -> &[SocketAddr] {
        self.0.addrs()
    }

    /// Takes no more, tells the sessions to end and resolves once they did.
    pub fn stop(&self) -> Future<()> {
        let (stopped, side) = (self.0.stop(), super::side::here());
        make_coroutine(async move {
            stopped.await?;
            // The sessions told what they counted when they ended.
            if let Some(side) = side
                && let Err(e) = crate::engine_jobs::run(move || side.keep_counted()).await?
            {
                defer_failure(Level::Warn, "What the node counted was not kept", &e);
            }
            Ok(())
        })
    }
}

type Socket = Rc<RefCell<ConnectedSocket>>;

/// The port in a shard.
struct Shard {
    side: Rc<Side>,
    /// The connections that have no session yet.
    open: RefCell<Vec<(u64, Socket)>>,
}

/// A connection that counts among those of the node.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Shuts a socket both ways, unless it is on its way to TLS.
pub(super) fn shut(socket: &Socket) {
    let mut s = socket.borrow_mut();
    if s.is_valid() {
        s.shutdown_input();
        s.shutdown_output();
    }
}

struct Streams {
    input: DataSource,
    output: DataSink,
}

fn streams(socket: &Socket) -> Result<Streams, ExceptionPtr> {
    let mut s = socket.borrow_mut();
    let input = s.input(INPUT).detach()?;
    let output = s.output(OUTPUT).detach()?;
    Ok(Streams { input, output })
}

fn fatal(code: SqlState, message: &str) -> SqlError {
    SqlError::message(Severity::Fatal, code, message)
}

/// Tells a client that has no session why it does not get one.
async fn refuse(output: &mut DataSink, e: &SqlError) -> Result<(), ExceptionPtr> {
    let mut bytes = Vec::new();
    out::error(&mut bytes, e, &|text| text.as_bytes().to_vec());
    output.put(packet(bytes)).await
}

/// The names of the certificate of a client. The handshake refuses one that is not good.
fn names(tls: &TlsSession) -> Option<CertNames> {
    let chain = tls.peer_certificates();
    let leaf = chain.first()?;
    let common = leaf.subject.values(teseladb_x509::oid::COMMON_NAME);
    Some(CertNames { common: common.last().cloned(), whole: Some(leaf.subject.x509_user_name()) })
}

/// A number of any size in decimal, from its bytes, the first the highest.
fn decimal(bytes: &[u8]) -> String {
    let mut digits = vec![0u8];
    for byte in bytes {
        let mut carry = u32::from(*byte);
        for digit in &mut digits {
            let value = u32::from(*digit) * 256 + carry;
            *digit = (value % 10) as u8;
            carry = value / 10;
        }
        while carry > 0 {
            digits.push((carry % 10) as u8);
            carry /= 10;
        }
    }
    digits.iter().rev().map(|d| char::from(b'0' + d)).collect()
}

/// What `pg_stat_ssl` says of a connection.
fn encryption(tls: &TlsSession) -> Encryption {
    let suite = tls.with_connection(|c| c.suite().ok());
    let new = tls.version() == Some(Version::Tls13);
    let cipher = match suite {
        Some(CipherSuite::Aes128GcmSha256) if new => "TLS_AES_128_GCM_SHA256",
        Some(CipherSuite::Aes256GcmSha384) if new => "TLS_AES_256_GCM_SHA384",
        Some(CipherSuite::ChaCha20Poly1305Sha256) if new => "TLS_CHACHA20_POLY1305_SHA256",
        Some(CipherSuite::Aes128GcmSha256) => "ECDHE-AES128-GCM-SHA256",
        Some(CipherSuite::Aes256GcmSha384) => "ECDHE-AES256-GCM-SHA384",
        Some(CipherSuite::ChaCha20Poly1305Sha256) => "ECDHE-CHACHA20-POLY1305",
        None => "",
    };
    let chain = tls.peer_certificates();
    let client = chain.first().map(|leaf| {
        [leaf.subject.x509_user_name(), decimal(&leaf.serial), leaf.issuer.x509_user_name()]
    });
    Encryption {
        version: if new { "TLSv1.3" } else { "TLSv1.2" }.into(),
        cipher: cipher.into(),
        bits: suite.map_or(0, |s| i32::try_from(s.key_len() * 8).unwrap_or(0)),
        client: client.unwrap_or_default(),
    }
}

/// The connection that a client asked for, before it has a session.
struct Asked {
    io: Streams,
    frames: Frames,
    tls: Option<TlsSession>,
    startup: Startup,
}

impl Shard {
    /// The server side of TLS, or nothing when the port has none.
    fn tls(&self) -> Option<Arc<ServerConfig>> {
        let port = self.side.node.tls.as_ref().filter(|t| t.mode != TlsMode::Disabled)?;
        port.with_alpn(&[ALPN.as_bytes().to_vec()]).config()
    }

    fn requires_tls(&self) -> bool {
        self.side.node.tls.as_ref().is_some_and(|t| t.mode == TlsMode::RequireTls)
    }

    /// Reads the start of a connection. Nothing when it ended there.
    async fn start(
        &self,
        socket: &Socket,
        tls: Option<TlsSession>,
        until: Instant,
    ) -> Result<Option<Asked>, ExceptionPtr> {
        let agreed = |tls: &TlsSession| tls.alpn().as_deref() == Some(ALPN.as_bytes());
        let mut io = streams(socket)?;
        let mut start = match &tls {
            None => Start::new(self.tls().is_some()),
            Some(session) => match Start::direct(agreed(session)) {
                Ok(start) => start,
                Err(e) => return refuse(&mut io.output, &e).await.map(|()| None),
            },
        };
        let (mut frames, mut tls) = (Frames::default(), tls);
        frames.authenticating = true;
        loop {
            let mut answer = Vec::new();
            let step = start.receive(&mut frames, &mut answer);
            if !answer.is_empty() {
                io.output.put(packet(answer)).await?;
            }
            let left = until.saturating_duration_since(Instant::now());
            match step {
                Ok(Step::Wait) => {
                    let read = bounded(socket, left, "the start took too long", io.input.get());
                    match read.await {
                        Ok(bytes) if !bytes.empty() => frames.push(bytes.as_slice()),
                        _ => return Ok(None),
                    }
                }
                Ok(Step::Tls) => {
                    let Some(config) = self.tls() else { return Ok(None) };
                    // The old streams go once the new ones take their place.
                    let plain = std::mem::take(&mut *socket.borrow_mut());
                    let made = tls_stream::server(plain, config, Some(left)).await?;
                    *socket.borrow_mut() = made.socket;
                    let went = start.encrypted(agreed(&made.session));
                    tls = Some(made.session);
                    io = streams(socket)?;
                    if let Err(e) = went {
                        return refuse(&mut io.output, &e).await.map(|()| None);
                    }
                }
                Ok(Step::Cancel(key)) => {
                    let peers = NodePeers { side: self.side.clone(), conn: None };
                    crate::engine_jobs::run(move || peers.tell(&Ask::Cancel(key))).await?;
                    return Ok(None);
                }
                Ok(Step::Started(startup)) => {
                    return Ok(Some(Asked { io, frames, tls, startup: *startup }));
                }
                Err(e) => return refuse(&mut io.output, &e).await.map(|()| None),
            }
        }
    }

    /// Why the node takes no session now, if it does not.
    fn refusal(&self, encrypted: bool) -> Option<SqlError> {
        let node = &self.side.node;
        if !encrypted && self.requires_tls() {
            let message = "the server only takes encrypted connections";
            return Some(fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message));
        }
        if node.is_stopping() || node.state.closed() {
            let message = "the database system is shutting down";
            return Some(fatal(states::CANNOT_CONNECT_NOW, message));
        }
        if !node.ready.load(Ordering::Acquire) {
            let message = "the database system is starting up";
            return Some(fatal(states::CANNOT_CONNECT_NOW, message));
        }
        (node.open.load(Ordering::Acquire) > node.max)
            .then(|| fatal(states::TOO_MANY_CONNECTIONS, "sorry, too many clients already"))
    }

    async fn talk(
        &self,
        id: u64,
        socket: &Socket,
        taken: (Option<SocketAddr>, Option<SocketAddr>, Option<TlsSession>),
    ) -> Result<(), ExceptionPtr> {
        let until = Instant::now() + LOGIN;
        let (peer, local, tls) = taken;
        let Some(asked) = self.start(socket, tls, until).await? else { return Ok(()) };
        let Asked { mut io, frames, tls, startup } = asked;
        if let Some(e) = self.refusal(tls.is_some()) {
            return refuse(&mut io.output, &e).await;
        }
        let side = self.side.clone();
        let core = match crate::engine_jobs::run(move || side.core()).await? {
            Ok(core) => core,
            Err(e) => {
                let e = SqlError { severity: Severity::Fatal, ..e };
                return refuse(&mut io.output, &e).await;
            }
        };
        let binding = match (&tls, self.tls()) {
            (Some(tls), Some(config)) => Some(end_point(&config, tls)),
            _ => None,
        };
        let client = Client {
            address: peer.map(|p| p.ip()),
            port: peer.map_or(0, |p| p.port()),
            server: local,
            encrypted: tls.is_some(),
            certificate: tls.as_ref().and_then(names),
            binding,
            nonce: teseladb_x509::pem::base64_encode(&random::<NONCE>()),
            decoy_key: self.side.node.decoy_key,
        };
        let conn = Conn::new(&self.side, socket.clone(), io.output, frames);
        let key = self.side.enter(&conn, startup.protocol);
        let encryption = tls.as_ref().map(encryption);
        self.side.node.sessions().note(conn.backend(), |a| {
            (a.address, a.encryption, a.started) = (peer, encryption, now());
        });
        // From here on the session closes the connection, after it tells its client why.
        self.open.borrow_mut().retain(|(k, _)| *k != id);
        conn.listen(io.input);
        conn.serve(core, key, startup, client, until).await
    }
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

impl AcceptSide for Shard {
    fn sniff(&self) -> Sniff {
        // A client can ask for TLS in clear, or start it at once.
        self.tls().map_or(Sniff::Plain, Sniff::Either)
    }

    async fn serve(self: Rc<Self>, taken: Taken) {
        let node = self.side.node.clone();
        // One too many is told so, but not any number of them at once.
        if node.open.load(Ordering::Acquire) >= node.max.saturating_mul(2) {
            return;
        }
        node.open.fetch_add(1, Ordering::AcqRel);
        let _counted = Counted(node.open.clone());
        let socket = Rc::new(RefCell::new(taken.socket));
        let id = NEXT.replace(NEXT.get() + 1);
        self.open.borrow_mut().push((id, socket.clone()));
        let ended = self.talk(id, &socket, (taken.peer, taken.local, taken.tls)).await;
        // Most often the client went away.
        if let Err(e) = ended {
            defer_failure(Level::Debug, "A connection of the SQL port ended with an error", &e);
        }
        self.open.borrow_mut().retain(|(k, _)| *k != id);
        shut(&socket);
    }

    fn stop(&self) {
        self.open.borrow().iter().for_each(|(_, socket)| shut(socket));
        self.side.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_serial_number_is_written_in_decimal() {
        assert_eq!(decimal(&[]), "0");
        assert_eq!(decimal(&[0, 255]), "255");
        assert_eq!(decimal(&[1, 0, 0, 0, 0]), "4294967296");
        assert_eq!(decimal(&[0xff; 9]), "4722366482869645213695");
    }
}
