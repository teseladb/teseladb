//! The port of the BI tools of a running node (025 T173; FR-070, FR-071, FR-079, FR-094): it asks for TLS with the
//! rules of the clients' port (`requireTLS` refuses a start in clear, `allowTLS` takes it), binds SCRAM-SHA-256-PLUS to
//! the certificate it serves, signs users in with the credentials of the drivers' port, runs statements as the `sql`
//! command (`0A000` with `sqlEnabled` off), cuts a statement on a cancellation, counts its connections in
//! `--maxConns` and does not open without a configuration (`--sql-port 0`). The options and `teseladb dev`'s ports
//! are in `tests/cli.rs` and in `src/dev.rs`.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use blocking_tls::TlsStream;
use common::{Client, READY, config, ok};
use teseladb_auth::scram::{ClientSession, Mechanism};
use teseladb_bson::{Document, Value};
use teseladb_crypto::ec::NamedCurve;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::sql::listener::SqlPortConfig;
use teseladb_server::tls_port::{TlsMode, TlsPort};
use teseladb_sqlwire::messages::{Backend, Frontend, Initial, read_backend};
use teseladb_tls::{CertifiedKey, ServerConfig, Trust};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::generate::{self, CertificateParams};
use teseladb_x509::{Certificate, Name, PrivateKey, oid};

const USER: &str = "alice";
const PASSWORD: &str = "secret";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

struct Pki {
    ca: Certificate,
    server: CertifiedKey,
}

fn pki() -> Pki {
    let t = now();
    let ca_key = PrivateKey::generate_ec(NamedCurve::P256, &[1; 40]).unwrap();
    let mut p = CertificateParams::node(
        [1; 16],
        Name::build(&[(oid::COMMON_NAME, "CA")]),
        t - 60,
        t + 86_400,
    );
    p.ca = Some(None);
    let ca = generate::self_signed(&p, &ca_key).unwrap();
    let key = PrivateKey::ed25519(&[2; 32]);
    let mut lp = CertificateParams::node(
        [2; 16],
        Name::build(&[(oid::COMMON_NAME, "server")]),
        t - 60,
        t + 86_400,
    );
    lp.alt_names = vec![GeneralName::Dns("localhost".into())];
    let leaf = generate::issue(&lp, &key.public_key(), &ca, &ca_key).unwrap();
    Pki { ca, server: CertifiedKey { chain: vec![leaf], key } }
}

/// A node whose port of the BI tools runs in `mode`, with `max` client connections, a user and some orders.
fn node(pki: &Pki, mode: TlsMode, max: usize) -> Node {
    let tls = TlsPort::new(mode, Some(ServerConfig::new(pki.server.clone())));
    let base = config(Vec::new());
    let client = base.client.clone().map(|c| ClientConfig { max_connections: max, ..c });
    let sql = SqlPortConfig { addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))], tls: Some(tls) };
    // The admin port gives `/metrics`, which some cases read as a monitoring client does.
    let admin_listen = Some(SocketAddr::from(([127, 0, 0, 1], 0)));
    let cfg = NodeConfig { sql: Some(sql), client, admin_listen, ..base };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let role = Document::new().with("role", "readWriteAnyDatabase").with("db", "admin");
    let create = Document::new()
        .with("createUser", USER)
        .with("pwd", PASSWORD)
        .with("roles", Value::Array(vec![Value::Document(role)]));
    let r = c.run("admin", create);
    assert!(ok(&r), "{r:?}");
    let docs: Vec<Value> = (0..5)
        .map(|i| Value::Document(Document::new().with("_id", i).with("total", i64::from(i) * 10)))
        .collect();
    let r = c.run("shop", Document::new().with("insert", "orders").with("documents", docs));
    assert!(ok(&r), "{r:?}");
    node
}

/// The bytes of a connection, in clear or over TLS.
trait Io {
    fn send(&mut self, bytes: &[u8]);
    /// The next bytes, empty when the peer closed.
    fn recv(&mut self) -> Vec<u8>;
}

impl Io for TcpStream {
    fn send(&mut self, bytes: &[u8]) {
        let _ = self.write_all(bytes);
    }

    fn recv(&mut self) -> Vec<u8> {
        let mut buf = vec![0u8; 64 << 10];
        match self.read(&mut buf) {
            Ok(n) => buf[..n].to_vec(),
            Err(_) => Vec::new(),
        }
    }
}

impl Io for TlsStream {
    fn send(&mut self, bytes: &[u8]) {
        let _ = TlsStream::send(self, bytes);
    }

    fn recv(&mut self) -> Vec<u8> {
        TlsStream::recv(self).unwrap_or_default()
    }
}

/// A client of the BI protocol.
struct Bi {
    io: Box<dyn Io>,
    buf: Vec<u8>,
    /// The hash of the certificate the node served, over TLS.
    binding: Option<Vec<u8>>,
}

impl Bi {
    /// Connects to `at`; with `tls`, asks for TLS and runs the handshake trusting `pki`'s CA.
    fn connect(at: SocketAddr, pki: &Pki, tls: bool) -> Result<Bi, String> {
        let mut s = TcpStream::connect(at).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        if !tls {
            return Ok(Bi { io: Box::new(s), buf: Vec::new(), binding: None });
        }
        let mut ssl = Vec::new();
        Initial::SslRequest.write(&mut ssl);
        s.write_all(&ssl).map_err(|e| e.to_string())?;
        let mut answer = [0u8; 1];
        s.read_exact(&mut answer).map_err(|e| e.to_string())?;
        if answer[0] != b'S' {
            return Err(format!("the node answered {:?} to the request of TLS", answer[0]));
        }
        let cc = teseladb_tls::ClientConfig::new(Trust::anchors(vec![pki.ca.clone()]));
        let t = TlsStream::client(s, Arc::new(cc), "localhost")?;
        // The leaf is Ed25519: the binding is the SHA-256 of its encoding (RFC 5929 with SHA-256 by default).
        let leaf = pki.server.chain[0].der();
        let binding = teseladb_crypto::HashAlgorithm::Sha256.hash(leaf).as_ref().to_vec();
        Ok(Bi { io: Box::new(t), buf: Vec::new(), binding: Some(binding) })
    }

    /// Connects to `at` with TLS at once, without `SSLRequest` (direct TLS), offering the protocol's ALPN or none.
    fn connect_direct(at: SocketAddr, pki: &Pki, alpn: bool) -> Result<Bi, String> {
        let s = TcpStream::connect(at).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut cc = teseladb_tls::ClientConfig::new(Trust::anchors(vec![pki.ca.clone()]));
        if alpn {
            cc.alpn = vec![teseladb_names::SQL_WIRE_ALPN.as_bytes().to_vec()];
        }
        let t = TlsStream::client(s, Arc::new(cc), "localhost")?;
        let leaf = pki.server.chain[0].der();
        let binding = teseladb_crypto::HashAlgorithm::Sha256.hash(leaf).as_ref().to_vec();
        Ok(Bi { io: Box::new(t), buf: Vec::new(), binding: Some(binding) })
    }

    fn send(&mut self, messages: &[Frontend]) {
        let mut out = Vec::new();
        for m in messages {
            m.write(&mut out);
        }
        self.io.send(&out);
    }

    /// The next message of the node; `None` once it closed.
    fn next(&mut self) -> Option<Backend> {
        loop {
            if let Ok(Some((m, used))) = read_backend(&self.buf) {
                self.buf.drain(..used);
                return Some(m);
            }
            let more = self.io.recv();
            if more.is_empty() {
                return None;
            }
            self.buf.extend_from_slice(&more);
        }
    }

    /// The messages up to `ReadyForQuery`, a fatal error or the close.
    fn until_ready(&mut self) -> Vec<Backend> {
        let mut all = Vec::new();
        while let Some(m) = self.next() {
            let end = matches!(m, Backend::ReadyForQuery(_)) || fatal(&m);
            all.push(m);
            if end {
                break;
            }
        }
        all
    }

    /// Starts a session of `user` with `password`, bound to the certificate over TLS; the node's answers.
    fn login(&mut self, user: &str, password: &str) -> Vec<Backend> {
        let params = vec![
            ("user".to_owned(), user.to_owned()),
            ("database".to_owned(), "shop".to_owned()),
            ("application_name".to_owned(), "sql_listener".to_owned()),
        ];
        let mut start = Vec::new();
        Initial::Startup { params }.write(&mut start);
        self.io.send(&start);
        let offered = match self.next() {
            Some(Backend::AuthenticationSasl(offered)) => offered,
            Some(other) => return self.after(other),
            None => return Vec::new(),
        };
        let mech = Mechanism::ScramSha256;
        let prepared = mech.prepare_password("", password, false).unwrap();
        let plus = "SCRAM-SHA-256-PLUS";
        let (mut client, first, name) = match &self.binding {
            Some(b) if offered.iter().any(|m| m == plus) => {
                let (c, f) = ClientSession::start_with_channel_binding(
                    mech,
                    "",
                    &prepared,
                    "clientnonce",
                    "tls-server-end-point",
                    b,
                );
                (c, f, plus)
            }
            _ => {
                let (c, f) = ClientSession::start(mech, "", &prepared, "clientnonce");
                (c, f, "SCRAM-SHA-256")
            }
        };
        let mut initial = name.as_bytes().to_vec();
        initial.push(0);
        initial.extend_from_slice(&i32::try_from(first.len()).unwrap().to_be_bytes());
        initial.extend_from_slice(&first);
        self.send(&[Frontend::Password(initial)]);
        let server_first = match self.next() {
            Some(Backend::AuthenticationSaslContinue(server_first)) => server_first,
            Some(other) => return self.after(other),
            None => return Vec::new(),
        };
        let last = client.respond(&server_first).unwrap();
        self.send(&[Frontend::Password(last)]);
        let mut answer = self.until_ready();
        answer.insert(0, Backend::AuthenticationSasl(offered));
        answer
    }

    /// `first` and the messages after it up to `ReadyForQuery`, a fatal error or the close.
    fn after(&mut self, first: Backend) -> Vec<Backend> {
        if matches!(first, Backend::ReadyForQuery(_)) || fatal(&first) {
            return vec![first];
        }
        let mut all = vec![first];
        all.extend(self.until_ready());
        all
    }

    /// A simple query's answer.
    fn query(&mut self, text: &str) -> Vec<Backend> {
        self.send(&[Frontend::Query(text.to_owned())]);
        self.until_ready()
    }
}

fn fatal(m: &Backend) -> bool {
    matches!(m, Backend::ErrorResponse(f) if f.iter().any(|(k, v)| *k == b'S' && v == "FATAL"))
}

fn sqlstate(messages: &[Backend]) -> Option<String> {
    messages.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == b'C').map(|(_, v)| v.clone()),
        _ => None,
    })
}

fn rows(messages: &[Backend]) -> Vec<Vec<Option<String>>> {
    messages
        .iter()
        .filter_map(|m| match m {
            Backend::DataRow(values) => Some(
                values
                    .iter()
                    .map(|v| v.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()))
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

fn signed_in(messages: &[Backend]) -> bool {
    messages.contains(&Backend::AuthenticationOk)
        && matches!(messages.last(), Some(Backend::ReadyForQuery(_)))
}

#[test]
fn require_tls_refuses_a_start_in_clear_and_binds_scram_to_the_certificate() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let at = node.sql_addrs()[0];
    let mut plain = Bi::connect(at, &pki, false).unwrap();
    let refused = plain.login(USER, PASSWORD);
    assert_eq!(sqlstate(&refused).as_deref(), Some("28000"), "{refused:?}");
    let mut bi = Bi::connect(at, &pki, true).unwrap();
    let answer = bi.login(USER, PASSWORD);
    let Some(Backend::AuthenticationSasl(offered)) = answer.first() else { panic!("{answer:?}") };
    assert_eq!(offered, &["SCRAM-SHA-256-PLUS", "SCRAM-SHA-256"]);
    assert!(signed_in(&answer), "{answer:?}");
    let r = bi.query("SELECT count(*) AS n, sum(total) AS s FROM orders");
    assert_eq!(rows(&r), vec![vec![Some("5".to_owned()), Some("100".to_owned())]], "{r:?}");
    // Several statements in one query run in order; a table that does not exist is 42P01.
    let r = bi.query("SELECT 1 AS a; SELECT * FROM nowhere");
    assert_eq!(rows(&r), vec![vec![Some("1".to_owned())]]);
    assert_eq!(sqlstate(&r).as_deref(), Some("42P01"), "{r:?}");
    // SET keeps its variable in the connection's session (FR-077).
    let r = bi.query("SET extra_float_digits = 3");
    assert!(r.contains(&Backend::CommandComplete("SET".to_owned())), "{r:?}");
    node.stop();
}

/// `teseladb_sql_statements_total{port="sql"}` (FR-086): a statement of the BI tools' port counts under its port,
/// not under the drivers' one its `sql` command runs through.
#[test]
fn a_statement_of_the_port_counts_under_its_port() {
    use teseladb_server::sql::metrics::{Port, finished_of};
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    let (ok_before, _) = finished_of(Port::Sql);
    let r = bi.query("SELECT 1 AS a");
    assert_eq!(rows(&r), vec![vec![Some("1".to_owned())]], "{r:?}");
    let (ok_after, _) = finished_of(Port::Sql);
    assert!(ok_after > ok_before, "the statement was not counted under port=\"sql\"");
    // The same counts in `/metrics`, beside the port's connections: this one is open and was taken.
    let text = metrics(&node);
    assert!(
        sample(&text, "teseladb_sql_statements_total{port=\"sql\",result=\"ok\"}") >= 1.0,
        "{text}"
    );
    for family in
        ["# TYPE teseladb_sql_connections gauge", "# TYPE teseladb_sql_connections_total counter"]
    {
        assert!(text.lines().any(|l| l == family), "{family} in {text}");
    }
    assert!(sample(&text, "teseladb_sql_connections{port=\"sql\"}") >= 1.0, "{text}");
    assert!(sample(&text, "teseladb_sql_connections_total{port=\"sql\"}") >= 1.0, "{text}");
    assert!(sample(&text, "teseladb_sql_connections{port=\"flight\"}") >= 0.0, "{text}");
    assert!(sample(&text, "teseladb_sql_connections_total{port=\"flight\"}") >= 0.0, "{text}");
    node.stop();
}

/// The node's `/metrics` as text.
fn metrics(node: &Node) -> String {
    use teseladb_server::admin_http::{Method, request};
    let admin = node.admin_addr().expect("the admin port").to_string();
    let (status, body) = request(&admin, Method::Get, "/metrics", b"").expect("the metrics");
    assert_eq!(status, 200);
    String::from_utf8(body).expect("text")
}

/// The value of the sample `name` (with its labels) of `text`.
fn sample(text: &str, name: &str) -> f64 {
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
        .unwrap_or_else(|| panic!("{name} in {text}"))
}

#[test]
fn allow_tls_takes_a_start_in_clear_without_the_bound_mechanism() {
    let pki = pki();
    let node = node(&pki, TlsMode::AllowTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, false).unwrap();
    let answer = bi.login(USER, PASSWORD);
    assert_eq!(
        answer.first(),
        Some(&Backend::AuthenticationSasl(vec!["SCRAM-SHA-256".to_owned()]))
    );
    assert!(signed_in(&answer), "{answer:?}");
    node.stop();
}

#[test]
fn a_wrong_password_and_an_unknown_user_get_the_same_refusal() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let at = node.sql_addrs()[0];
    let wrong = Bi::connect(at, &pki, true).unwrap().login(USER, "not the password");
    let nobody = Bi::connect(at, &pki, true).unwrap().login("nobody", PASSWORD);
    assert_eq!(sqlstate(&wrong).as_deref(), Some("28P01"), "{wrong:?}");
    assert_eq!(sqlstate(&nobody).as_deref(), Some("28P01"), "{nobody:?}");
    node.stop();
}

/// The names of the columns of the `RowDescription` of an answer.
fn column_names(messages: &[Backend]) -> Vec<String> {
    messages
        .iter()
        .find_map(|m| match m {
            Backend::RowDescription(fields) => {
                Some(fields.iter().map(|f| f.name.clone()).collect())
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// `SHOW <variable>` answers as the protocol does: one column named by the variable with its value, which the
/// connectors read as the first column; the values the start announced are there before any `SET`.
#[test]
fn show_of_a_variable_answers_its_value_in_one_column_named_by_it() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    for (sql, name, value) in [
        ("SHOW standard_conforming_strings", "standard_conforming_strings", "on"),
        ("show transaction isolation level", "transaction_isolation", "read committed"),
        ("SHOW application_name;", "application_name", "sql_listener"),
        ("SHOW TIME ZONE", "timezone", "UTC"),
    ] {
        let r = bi.query(sql);
        assert_eq!(column_names(&r), vec![name.to_owned()], "{sql}: {r:?}");
        assert_eq!(rows(&r), vec![vec![Some(value.to_owned())]], "{sql}: {r:?}");
    }
    // `SHOW ALL` answers with the protocol's columns: name, setting and an empty description.
    let all = bi.query("SHOW ALL");
    let names = ["name", "setting", "description"].map(str::to_owned).to_vec();
    assert_eq!(column_names(&all), names, "{all:?}");
    let timezone = rows(&all).into_iter().find(|r| r[0].as_deref() == Some("timezone"));
    assert_eq!(
        timezone,
        Some(vec![Some("timezone".to_owned()), Some("UTC".to_owned()), Some(String::new())]),
        "{all:?}"
    );
    node.stop();
}

/// `DISCARD ALL`, which connection pools send when a connection goes back to them, takes the variables back to the
/// values of the start, not to the node's defaults; `statement_timeout` set by the session holds its statements.
#[test]
fn discard_all_takes_the_variables_back_to_the_start_and_the_timeout_holds() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    let set = bi.query("SET application_name = 'other'; SET statement_timeout = '30s'");
    assert_eq!(sqlstate(&set), None, "{set:?}");
    assert_eq!(rows(&bi.query("SHOW application_name")), vec![vec![Some("other".to_owned())]]);
    // A statement under its 30 s runs as before.
    let quick = bi.query("SELECT 1 AS a");
    assert_eq!(rows(&quick), vec![vec![Some("1".to_owned())]], "{quick:?}");
    let discarded = bi.query("DISCARD ALL");
    assert_eq!(sqlstate(&discarded), None, "{discarded:?}");
    let name = bi.query("SHOW application_name");
    assert_eq!(rows(&name), vec![vec![Some("sql_listener".to_owned())]], "{name:?}");
    let timeout = bi.query("SHOW statement_timeout");
    assert_eq!(rows(&timeout), vec![vec![Some("0".to_owned())]], "{timeout:?}");
    node.stop();
}

/// A query with parameters whose columns share a name (a join of two tables with an `id` each) is described with
/// its columns, not `NoData`: the drivers refuse rows that come without their description.
#[test]
fn a_query_with_parameters_and_columns_of_one_name_is_described_with_its_columns() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    let query = "SELECT a.x, b.x FROM (VALUES (1)) AS a(x), (VALUES (2)) AS b(x) WHERE a.x = $1";
    bi.send(&[
        Frontend::Parse { name: "s".to_owned(), query: query.to_owned(), param_types: vec![20] },
        Frontend::Describe {
            target: teseladb_sqlwire::messages::Target::Statement,
            name: "s".to_owned(),
        },
        Frontend::Bind {
            portal: String::new(),
            statement: "s".to_owned(),
            param_formats: Vec::new(),
            params: vec![Some(b"1".to_vec())],
            result_formats: Vec::new(),
        },
        Frontend::Execute { portal: String::new(), max_rows: 0 },
        Frontend::Sync,
    ]);
    let answer = bi.until_ready();
    assert_eq!(sqlstate(&answer), None, "{answer:?}");
    assert!(!answer.contains(&Backend::NoData), "{answer:?}");
    assert_eq!(column_names(&answer).len(), 2, "{answer:?}");
    assert_eq!(rows(&answer), vec![vec![Some("1".to_owned()), Some("2".to_owned())]], "{answer:?}");
    node.stop();
}

#[test]
fn with_sql_off_a_statement_answers_feature_not_supported() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut c = Client::new(&node);
    let off = Document::new().with("setParameter", 1).with("sqlEnabled", false);
    assert!(ok(&c.run("admin", off)));
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    let r = bi.query("SELECT 1");
    assert_eq!(sqlstate(&r).as_deref(), Some("0A000"), "{r:?}");
    node.stop();
}

/// A suspended portal goes on until a cancellation from another connection with its key cuts it (FR-025).
#[test]
fn a_cancellation_with_the_connections_key_cuts_its_statement() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let at = node.sql_addrs()[0];
    let mut bi = Bi::connect(at, &pki, true).unwrap();
    let answer = bi.login(USER, PASSWORD);
    let key = answer
        .iter()
        .find_map(|m| match m {
            Backend::BackendKeyData { process_id, secret_key } => Some((*process_id, *secret_key)),
            _ => None,
        })
        .expect("the key of the connection");
    bi.send(&[
        Frontend::Parse {
            name: String::new(),
            query: "SELECT _id FROM orders ORDER BY _id".to_owned(),
            param_types: Vec::new(),
        },
        Frontend::Bind {
            portal: String::new(),
            statement: String::new(),
            param_formats: Vec::new(),
            params: Vec::new(),
            result_formats: Vec::new(),
        },
        Frontend::Execute { portal: String::new(), max_rows: 2 },
        Frontend::Flush,
    ]);
    let mut first = Vec::new();
    while let Some(m) = bi.next() {
        let end = m == Backend::PortalSuspended;
        first.push(m);
        if end {
            break;
        }
    }
    assert_eq!(rows(&first).len(), 2, "{first:?}");
    // Another connection with a key that is not the one cuts nothing; the right key cuts the statement.
    for (process_id, secret_key) in [(key.0, key.1 ^ 1), key] {
        let mut s = TcpStream::connect(at).unwrap();
        let mut cancel = Vec::new();
        Initial::Cancel { process_id, secret_key }.write(&mut cancel);
        s.write_all(&cancel).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(s.read(&mut buf).unwrap_or(0), 0, "a cancellation gets no answer");
    }
    bi.send(&[Frontend::Execute { portal: String::new(), max_rows: 2 }, Frontend::Sync]);
    let rest = bi.until_ready();
    assert_eq!(sqlstate(&rest).as_deref(), Some("57014"), "{rest:?}");
    node.stop();
}

/// A statement that computes long before its first row: a cross join of twelve copies of the five orders
/// (244 million rows) counted.
const SLOW: &str = "SELECT count(*) FROM orders a, orders b, orders c, orders d, orders e, orders f, \
                    orders g, orders h, orders i, orders j, orders k, orders l";

/// The key of the connection, from the answer of its start.
fn key_of(answer: &[Backend]) -> (i32, i32) {
    answer
        .iter()
        .find_map(|m| match m {
            Backend::BackendKeyData { process_id, secret_key } => Some((*process_id, *secret_key)),
            _ => None,
        })
        .expect("the key of the connection")
}

/// A client that opens TLS at once (direct TLS) with the protocol's ALPN signs in, bound to the certificate, with
/// `requireTLS`; one without the ALPN is not served.
#[test]
fn direct_tls_with_the_protocols_alpn_signs_in() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let at = node.sql_addrs()[0];
    let mut bi = Bi::connect_direct(at, &pki, true).unwrap();
    let answer = bi.login(USER, PASSWORD);
    assert!(signed_in(&answer), "{answer:?}");
    assert!(
        matches!(&answer[0], Backend::AuthenticationSasl(m) if m.iter().any(|m| m == "SCRAM-SHA-256-PLUS")),
        "the start inside TLS is offered the bound mechanism: {answer:?}"
    );
    assert_eq!(rows(&bi.query("SELECT 1 AS a")), vec![vec![Some("1".to_owned())]]);
    // Without the ALPN the port does not serve it.
    if let Ok(mut other) = Bi::connect_direct(at, &pki, false) {
        let refused = other.login(USER, PASSWORD);
        assert!(!signed_in(&refused), "{refused:?}");
    }
    node.stop();
}

/// A `SET` of a parameter the protocol reports is announced with `ParameterStatus`, as the protocol does.
#[test]
fn a_set_of_a_reported_parameter_sends_its_new_value() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    let status = |answer: &[Backend], wanted: &str| {
        answer.iter().find_map(|m| match m {
            Backend::ParameterStatus { name, value } if name == wanted => Some(value.clone()),
            _ => None,
        })
    };
    let answer = bi.query("SET application_name = 'a dashboard'");
    assert_eq!(status(&answer, "application_name").as_deref(), Some("a dashboard"), "{answer:?}");
    let answer = bi.query("SET TIME ZONE 'Europe/Madrid'");
    assert_eq!(status(&answer, "TimeZone").as_deref(), Some("Europe/Madrid"), "{answer:?}");
    // Nothing reported changed: nothing announced.
    let answer = bi.query("SET extra_float_digits = 3");
    assert!(!answer.iter().any(|m| matches!(m, Backend::ParameterStatus { .. })), "{answer:?}");
    node.stop();
}

/// An error of syntax carries its place in the statement, in characters from 1 (`P`), as the contract says.
#[test]
fn an_error_of_syntax_carries_its_place_in_the_statement() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    // A word where an expression goes is read as a column's name, as the grammar brought
    // does (a second `WHERE` is the column `WHERE`, 42703): a closing parenthesis there is
    // an error of syntax, at character 28.
    let answer = bi.query("SELECT 1 FROM orders WHERE )");
    assert_eq!(sqlstate(&answer).as_deref(), Some("42601"), "{answer:?}");
    let place = answer.iter().find_map(|m| match m {
        Backend::ErrorResponse(f) => f.iter().find(|(k, _)| *k == b'P').map(|(_, v)| v.clone()),
        _ => None,
    });
    assert_eq!(place.as_deref(), Some("28"), "{answer:?}");
    node.stop();
}

/// A cancellation reaches a statement before its first row, and its message says the client cut it (FR-025).
#[test]
fn a_cancellation_cuts_a_statement_before_its_first_row() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let at = node.sql_addrs()[0];
    let mut bi = Bi::connect(at, &pki, true).unwrap();
    let key = key_of(&bi.login(USER, PASSWORD));
    bi.send(&[Frontend::Query(SLOW.to_owned())]);
    std::thread::sleep(Duration::from_millis(300));
    let mut s = TcpStream::connect(at).unwrap();
    let mut cancel = Vec::new();
    Initial::Cancel { process_id: key.0, secret_key: key.1 }.write(&mut cancel);
    s.write_all(&cancel).unwrap();
    let answer = bi.until_ready();
    assert_eq!(sqlstate(&answer).as_deref(), Some("57014"), "{answer:?}");
    assert!(
        answer.iter().any(|m| matches!(m, Backend::ErrorResponse(f)
            if f.iter().any(|(k, v)| *k == b'M' && v.contains("user request")))),
        "{answer:?}"
    );
    // The connection goes on.
    assert_eq!(rows(&bi.query("SELECT 1 AS a")), vec![vec![Some("1".to_owned())]]);
    node.stop();
}

/// `statement_timeout` cuts a statement before its first row with the protocol's message (FR-077).
#[test]
fn statement_timeout_cuts_a_statement_before_its_first_row() {
    let pki = pki();
    let node = node(&pki, TlsMode::RequireTls, 1_000);
    let mut bi = Bi::connect(node.sql_addrs()[0], &pki, true).unwrap();
    assert!(signed_in(&bi.login(USER, PASSWORD)));
    assert_eq!(sqlstate(&bi.query("SET statement_timeout = '200ms'")), None);
    let answer = bi.query(SLOW);
    assert_eq!(sqlstate(&answer).as_deref(), Some("57014"), "{answer:?}");
    assert!(
        answer.iter().any(|m| matches!(m, Backend::ErrorResponse(f)
            if f.iter().any(|(k, v)| *k == b'M' && v.contains("statement timeout")))),
        "{answer:?}"
    );
    node.stop();
}

/// The port's connections count among `--maxConns` with the clients' port's (FR-079).
#[test]
fn its_connections_count_in_max_conns_with_the_clients_port() {
    let pki = pki();
    let node = node(&pki, TlsMode::AllowTls, 2);
    let at = node.sql_addrs()[0];
    let _drivers = Client::new(&node);
    let mut first = Bi::connect(at, &pki, false).unwrap();
    assert!(signed_in(&first.login(USER, PASSWORD)));
    // A third connection, on either port, is closed at once.
    let mut s = TcpStream::connect(at).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut buf = [0u8; 16];
    assert_eq!(s.read(&mut buf).unwrap_or(0), 0);
    drop(first);
    node.stop();
}

#[test]
fn a_node_without_the_port_does_not_open_it() {
    let cfg = config(Vec::new());
    assert!(cfg.sql.is_none());
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    assert!(node.sql_addrs().is_empty());
    node.stop();
}
