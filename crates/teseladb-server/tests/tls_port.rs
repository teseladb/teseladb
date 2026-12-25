//! TLS on the port of SQL (013 T013, FR-007): `requireTLS` serves only TLS and refuses the sessions in
//! clear, `allowTLS` and `preferTLS` take both, `disabled` takes only those in clear; client certificates required, optional
//! or not asked for.
#![cfg(target_os = "linux")]

mod common;
mod started;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use common::{READY, config, open_port};
use started::rel_client::{Client, SqlPort, state};
use started::{sealed, tls_to};
use teseladb_crypto::ec::NamedCurve;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::rel::RelPortConfig;
use teseladb_server::tls_port::{TlsMode, TlsPort};
use teseladb_sqlwire::messages::Initial;
use teseladb_tls::{CertifiedKey, ClientAuth, ServerConfig, Trust};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::generate::{self, CertificateParams};
use teseladb_x509::{Certificate, Name, PrivateKey, oid};

const HOST: &str = "localhost";

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

struct Pki {
    ca: Certificate,
    server: CertifiedKey,
    client: CertifiedKey,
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
    let leaf = |seed: u8, cn: &str| {
        let key = PrivateKey::ed25519(&[seed; 32]);
        let mut lp = CertificateParams::node(
            [seed; 16],
            Name::build(&[(oid::COMMON_NAME, cn)]),
            t - 60,
            t + 86_400,
        );
        lp.alt_names = vec![GeneralName::Dns("localhost".into())];
        CertifiedKey {
            chain: vec![generate::issue(&lp, &key.public_key(), &ca, &ca_key).unwrap()],
            key,
        }
    };
    Pki { ca: ca.clone(), server: leaf(2, "server"), client: leaf(3, "alice") }
}

/// A node whose port of SQL has `mode` and asks for the certificate of its clients as `auth` says.
fn node(mode: TlsMode, auth: ClientAuth, pki: &Pki) -> Node {
    let mut sc = ServerConfig::new(pki.server.clone());
    sc.client_auth = auth;
    sc.trust = Trust::anchors(vec![pki.ca.clone()]);
    let rel = RelPortConfig { tls: Some(TlsPort::new(mode, Some(sc))), ..open_port() };
    let cfg = NodeConfig { rel: Some(rel), ..config(Vec::new()) };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    node
}

/// What a session in clear is told, or that it came in.
fn plain(at: SocketAddr) -> Option<String> {
    let socket = TcpStream::connect(at).unwrap();
    socket.set_read_timeout(Some(READY)).unwrap();
    state(&Client::enter_over(Box::new(socket), PRODUCT_LOWER).1)
}

/// Whether a session under TLS that shows `identity` reads its answer.
fn encrypted(at: SocketAddr, pki: &Pki, identity: Option<CertifiedKey>) -> bool {
    let connect = || sealed(tls_to(at, &pki.ca, HOST, identity.clone()).unwrap());
    Client::over(connect).one("select ssl from pg_stat_ssl where pid = pg_backend_pid()") == "t"
}

#[test]
fn modes_decide_what_connects() {
    let pki = pki();
    let require = node(TlsMode::RequireTls, ClientAuth::None, &pki);
    assert!(encrypted(require.sql_port(), &pki, None));
    assert_eq!(plain(require.sql_port()).as_deref(), Some("28000"));
    require.stop();
    for mode in [TlsMode::AllowTls, TlsMode::PreferTls] {
        let both = node(mode, ClientAuth::None, &pki);
        assert!(encrypted(both.sql_port(), &pki, None), "{mode:?}");
        assert_eq!(plain(both.sql_port()), None, "{mode:?}");
        both.stop();
    }
    let disabled = node(TlsMode::Disabled, ClientAuth::None, &pki);
    Client::of(&disabled).run("select 1");
    // Asked for TLS, it answers that it has none.
    let mut s = TcpStream::connect(disabled.sql_port()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut asks = Vec::new();
    Initial::SslRequest.write(&mut asks);
    s.write_all(&asks).unwrap();
    let mut answer = [0];
    s.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"N");
    disabled.stop();
}

#[test]
fn client_certificates_on_the_port() {
    let pki = pki();
    let required = node(TlsMode::RequireTls, ClientAuth::Required, &pki);
    let at = required.sql_port();
    assert!(encrypted(at, &pki, Some(pki.client.clone())));
    // With TLS 1.3 the refusal comes once the client has ended its part.
    let refused = tls_to(at, &pki.ca, HOST, None).and_then(|mut stream| stream.recv());
    let why = refused.expect_err("came in without a certificate");
    assert!(why.contains("CertificateRequired"), "{why}");
    required.stop();
    let optional = node(TlsMode::RequireTls, ClientAuth::Optional, &pki);
    assert!(encrypted(optional.sql_port(), &pki, None));
    assert!(encrypted(optional.sql_port(), &pki, Some(pki.client.clone())));
    optional.stop();
}

#[test]
fn modes_parse_like_the_reference() {
    for (text, mode) in [
        ("disabled", TlsMode::Disabled),
        ("allowTLS", TlsMode::AllowTls),
        ("preferTLS", TlsMode::PreferTls),
        ("requireTLS", TlsMode::RequireTls),
    ] {
        assert_eq!(TlsMode::parse(text), Some(mode));
        assert_eq!(mode.as_str(), text);
    }
    assert_eq!(TlsMode::parse("requireSSL"), None);
    assert_eq!(TlsPort::default().mode, TlsMode::Disabled);
}
