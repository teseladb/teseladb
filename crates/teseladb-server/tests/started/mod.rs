//! What the tests of a node started by `teseladb start` share (013): the start in a process of its own with its ports of
//! SQL and of administration, sessions of SQL under TLS and a client certificate signed by the cluster's CA.

// Each test binary that includes this module uses only part of it, as with `common`.
#![allow(dead_code)]

#[path = "../common/blocking_tls.rs"]
pub mod blocking_tls;
#[path = "../common/rel_client.rs"]
pub mod rel_client;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb_server::pki::{CA_CERT, ROOT_CREDENTIALS};
use teseladb_server::procs::STOP_WAIT;
use teseladb_server::run;
use teseladb_sys::process::{Stop, send_stop};
use teseladb_tls::{CertifiedKey, Trust};
use teseladb_x509::Certificate;

use blocking_tls::TlsStream;
use rel_client::Wire;

pub const READY_WAIT: Duration = Duration::from_secs(60);

pub struct Dir(pub PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn dir(name: &str) -> Dir {
    let d = std::env::temp_dir().join(format!("teseladb-secure-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    Dir(d)
}

/// A node started by `teseladb start` in a process of its own (D4: one process per node),
/// stopped with `SIGTERM` when dropped; it has to end with 0.
pub struct Started {
    child: Child,
    /// The address of its port of SQL.
    pub sql: SocketAddr,
    /// The administration port's address.
    pub admin: String,
}

impl Drop for Started {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.child.kill();
            let _ = self.child.wait();
            return;
        }
        send_stop(self.child.id(), Stop::Terminate).unwrap();
        let until = Instant::now() + STOP_WAIT;
        let status = loop {
            match self.child.try_wait().unwrap() {
                Some(s) => break s,
                None if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                None => {
                    let _ = self.child.kill();
                    panic!("the node did not stop in {STOP_WAIT:?}");
                }
            }
        };
        assert_eq!(status.code(), Some(0));
    }
}

/// An address where no one listens now.
pub fn free() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

/// Starts a node with the options `extra`, which do not name its port of SQL.
pub fn start_with(data: &Path, log: &Path, extra: &[&str]) -> Started {
    let _ = std::fs::remove_file(log);
    // The port 0 closes it.
    let sql = free();
    let sql_port = sql.port().to_string();
    let args: Vec<String> = [
        "start",
        "--cores",
        "1",
        "--peer-listen",
        "127.0.0.1:0",
        "--admin-listen",
        "127.0.0.1:0",
        "--dbpath",
        data.to_str().unwrap(),
        "--logpath",
        log.to_str().unwrap(),
        "--sql-port",
        &sql_port,
    ]
    .iter()
    // Several nodes on one machine: none opens the HTTP port of 019 unless `extra` names it.
    .chain(if extra.contains(&"--http-port") { &[][..] } else { &["--http-port", "0"][..] })
    .chain(extra)
    .map(|s| s.to_string())
    .collect();
    // Standard output has the ready line, and standard error what goes wrong before the log
    // opens: both after the log, in the same directory.
    let out = std::fs::File::create(log.with_extension("out")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_teseladb"))
        .args(&args)
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(out)
        .spawn()
        .unwrap();
    // The administration port is the last one that the node logs.
    let until = Instant::now() + READY_WAIT;
    let admin = loop {
        if let Some(status) = child.try_wait().unwrap() {
            let out = std::fs::read_to_string(log.with_extension("out")).unwrap_or_default();
            let text = std::fs::read_to_string(log).unwrap_or_default();
            panic!("the node ended with {status} before it served: {out}{text}");
        }
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let admin = text
            .lines()
            .find_map(|l| l.split("administration port addr=").nth(1).map(|a| a.trim().to_owned()));
        if let Some(a) = admin {
            break a;
        }
        assert!(Instant::now() < until, "the node did not start: {text}");
        std::thread::sleep(Duration::from_millis(50));
    };
    Started { child, sql, admin }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// The CA of a node, in its data directory.
pub fn ca_of(data: &Path) -> Certificate {
    let pem = std::fs::read_to_string(data.join(CA_CERT)).unwrap();
    Certificate::from_pem_all(&pem).unwrap().remove(0)
}

/// The TLS of a connection to the port of SQL that checks that the certificate names `host`, as `sslmode=verify-full`, and
/// shows that of the client.
pub fn tls_to(
    at: SocketAddr,
    ca: &Certificate,
    host: &str,
    identity: Option<CertifiedKey>,
) -> Result<TlsStream, String> {
    let mut socket = TcpStream::connect(at).unwrap();
    socket.set_read_timeout(Some(rel_client::MADE)).unwrap();
    let mut asks = Vec::new();
    teseladb_sqlwire::messages::Initial::SslRequest.write(&mut asks);
    socket.write_all(&asks).unwrap();
    let mut answer = [0];
    socket.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"S");
    let mut trust = teseladb_tls::ClientConfig::new(Trust::anchors(vec![ca.clone()]));
    trust.identity = identity;
    TlsStream::client(socket, Arc::new(trust), host)
}

/// A connection under TLS read and written as a socket.
struct Sealed {
    stream: TlsStream,
    /// What came and was not read.
    came: Vec<u8>,
}

impl Read for Sealed {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        if self.came.is_empty() {
            self.came = self.stream.recv().map_err(std::io::Error::other)?;
        }
        let n = self.came.len().min(to.len());
        to[..n].copy_from_slice(&self.came[..n]);
        self.came.drain(..n);
        Ok(n)
    }
}

impl Write for Sealed {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.stream.send(bytes).map_err(std::io::Error::other)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A stream under TLS as the connection of a session.
pub fn sealed(stream: TlsStream) -> Box<dyn Wire> {
    Box::new(Sealed { stream, came: Vec::new() })
}

impl Started {
    /// A connection to its port of SQL under TLS that trusts `ca` and shows `identity`.
    pub fn wire(&self, ca: &Certificate, identity: Option<CertifiedKey>) -> Box<dyn Wire> {
        sealed(tls_to(self.sql, ca, "localhost", identity).unwrap())
    }

    /// A session of a role with its password, or the state of the refusal.
    pub fn sign_in(
        &self,
        ca: &Certificate,
        user: &str,
        password: &str,
    ) -> Result<rel_client::Client, String> {
        rel_client::Client::sign_in(self.wire(ca, None), user, password)
    }

    /// A session of the first role, with the password of the credentials file, once the cluster is made.
    pub fn owner(&self, data: &Path) -> rel_client::Client {
        let (ca, (user, password)) = (ca_of(data), credentials(data));
        rel_client::Client::login_over(|| self.wire(&ca, None), &user, &password)
    }

    /// The DER of the certificate that a new connection to the port of SQL gets.
    pub fn leaf(&self, ca: &Certificate) -> Vec<u8> {
        tls_to(self.sql, ca, "localhost", None).unwrap().peer_certificates()[0].der().to_vec()
    }
}

/// A client certificate of the node's CA for `subject`, as `teseladb cert client` makes it.
pub fn client_identity(data: &Path, subject: &[(&[u8], &str)]) -> CertifiedKey {
    use teseladb_x509::generate::{self, CertificateParams};
    use teseladb_x509::{Name, PrivateKey};
    let pki = teseladb_server::pki::load(data).unwrap();
    let key = PrivateKey::generate_ec(teseladb_crypto::ec::NamedCurve::P256, &[7; 40]).unwrap();
    let now = now_ms() / 1000;
    let p = CertificateParams::node([5; 16], Name::build(subject), now - 60, now + 86_400);
    let cert = generate::issue(&p, &key.public_key(), &pki.ca, &pki.ca_key).unwrap();
    CertifiedKey { chain: vec![cert], key }
}

pub fn run_once(args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args, &mut out, &mut err, &|| true);
    (code, String::from_utf8(err).unwrap())
}

/// The first role of SQL and its password, which the credentials file has.
pub fn credentials(data: &Path) -> (String, String) {
    let text = std::fs::read_to_string(data.join(ROOT_CREDENTIALS)).unwrap();
    let get =
        |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap().to_owned();
    (get("user"), get("password"))
}
