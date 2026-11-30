//! The ALPN of the BI port's direct TLS (025 FR-069, contracts/bi-wire.md, FR-092): a client that starts TLS at
//! once must agree on the protocol's ALPN, which the port's server offers alone, and the port serves a direct
//! connection only when the session's ALPN is that one. Clients offer random lists (the protocol's name first, last,
//! in the middle or nowhere, names like it, random names), over TLS 1.3 and 1.2, and their first flight is damaged
//! in the extension as well. The server agrees on the protocol's ALPN exactly when the client offers it, refuses a
//! client that offers others with `no_application_protocol`, takes one that offers none without an ALPN, and never
//! holds any other protocol, whatever bytes arrive.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::sync::Arc;
use std::time::Instant;

use teseladb_crypto::ec::NamedCurve;
use teseladb_names::SQL_WIRE_ALPN;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_tls::{
    Alert, CertifiedKey, ClientConfig, Connection, Error, ServerConfig, Trust, Version,
};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::generate::{self, CertificateParams};
use teseladb_x509::{Name, PrivateKey, oid};

const NOW_MS: i64 = 1_800_000_000_000;
const HOST: &str = "fuzz.test";
const CASES: u64 = if cfg!(miri) { 4 } else { 600 };
const DAMAGED_CASES: u64 = if cfg!(miri) { 20 } else { 5_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The port's server, which offers the protocol's ALPN alone, and the trust of its clients.
struct Port {
    server: Arc<ServerConfig>,
    trust: Trust,
}

fn port() -> Port {
    let now = NOW_MS / 1000;
    let ca_key = PrivateKey::generate_ec(NamedCurve::P256, &[1; 40]).expect("a CA key");
    let mut p = CertificateParams::node(
        [1; 16],
        Name::build(&[(oid::COMMON_NAME, "CA")]),
        now - 60,
        now + 86_400,
    );
    p.ca = Some(None);
    let ca = generate::self_signed(&p, &ca_key).expect("a CA");
    let key = PrivateKey::ed25519(&[2; 32]);
    let mut leaf = CertificateParams::node(
        [2; 16],
        Name::build(&[(oid::COMMON_NAME, HOST)]),
        now - 60,
        now + 86_400,
    );
    leaf.alt_names = vec![GeneralName::Dns(HOST.into())];
    let chain = vec![generate::issue(&leaf, &key.public_key(), &ca, &ca_key).expect("a leaf")];
    let mut server = ServerConfig::new(CertifiedKey { chain, key });
    server.alpn = vec![SQL_WIRE_ALPN.as_bytes().to_vec()];
    server.min_version = Version::Tls12;
    Port { server: Arc::new(server), trust: Trust::anchors(vec![ca]) }
}

/// A protocol a client may offer: the port's, names that are almost it, or any.
fn protocol(rng: &mut StdRng) -> Vec<u8> {
    let sql = SQL_WIRE_ALPN.as_bytes();
    match rng.random_range(0..7u8) {
        0 | 1 => sql.to_vec(),
        2 => sql.to_ascii_uppercase(),
        3 => sql[..sql.len() - 1].to_vec(),
        4 => {
            let mut with_nul = sql.to_vec();
            with_nul.push(0);
            with_nul
        }
        5 => (*fuzz::pick(rng, &[&b"h2"[..], &b"http/1.1"[..], &b"x"[..]])).to_vec(),
        _ => {
            let mut any = fuzz::random_bytes(rng, 40);
            any.push(rng.random());
            any
        }
    }
}

fn client(port: &Port, alpn: Vec<Vec<u8>>, tls12: bool) -> Connection {
    let mut config = ClientConfig::new(port.trust.clone());
    config.alpn = alpn;
    if tls12 {
        config.min_version = Version::Tls12;
        config.max_version = Version::Tls12;
    }
    Connection::client(Arc::new(config), Some(HOST), NOW_MS, &[5; 48], None).expect("a client")
}

/// Moves the flights between both sides until neither has more: each side's first failure, if any.
fn handshake(c: &mut Connection, s: &mut Connection) -> (Result<(), Error>, Result<(), Error>) {
    let (mut client_result, mut server_result) = (Ok(()), Ok(()));
    for _ in 0..12 {
        let to_server = c.take_output();
        let to_client = s.take_output();
        if to_server.is_empty() && to_client.is_empty() {
            break;
        }
        if !to_server.is_empty() && server_result.is_ok() {
            server_result = s.feed(&to_server);
        }
        if !to_client.is_empty() && client_result.is_ok() {
            client_result = c.feed(&to_client);
        }
    }
    (client_result, server_result)
}

#[test]
fn the_server_agrees_on_the_protocols_alpn_exactly_when_the_client_offers_it() {
    let port = port();
    let sql = SQL_WIRE_ALPN.as_bytes();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x414c_504e,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let offered: Vec<Vec<u8>> =
                (0..rng.random_range(0..5u8)).map(|_| protocol(rng)).collect();
            let tls12 = rng.random_bool(0.3);
            let mut c = client(&port, offered.clone(), tls12);
            let mut s = Connection::server(port.server.clone(), NOW_MS, &[6; 48]);
            let (client_result, server_result) = handshake(&mut c, &mut s);
            if offered.iter().any(|p| p.as_slice() == sql) {
                assert_eq!((client_result, server_result), (Ok(()), Ok(())), "{offered:?}");
                assert!(!s.is_handshaking() && !c.is_handshaking(), "{offered:?}");
                assert_eq!(s.alpn_protocol(), Some(sql), "{offered:?}");
                assert_eq!(c.alpn_protocol(), Some(sql), "{offered:?}");
            } else if offered.is_empty() {
                assert_eq!((client_result, server_result), (Ok(()), Ok(())));
                assert_eq!(s.alpn_protocol(), None);
            } else {
                assert_eq!(
                    server_result,
                    Err(Error::Local(Alert::NoApplicationProtocol)),
                    "{offered:?}"
                );
                assert_eq!(s.alpn_protocol(), None);
            }
        },
    );
}

#[test]
fn a_damaged_first_flight_never_leaves_the_server_with_another_protocol() {
    let port = port();
    let sql = SQL_WIRE_ALPN.as_bytes();
    // First flights of clients that offer the protocol among others, over each version.
    let flights: Vec<Vec<u8>> = [false, true]
        .iter()
        .map(|&tls12| {
            let alpn = vec![b"h2".to_vec(), sql.to_vec(), b"x".to_vec()];
            client(&port, alpn, tls12).take_output()
        })
        .collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x414c_504f,
        DAMAGED_CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let flight = fuzz::pick(rng, &flights);
            let other = fuzz::pick(rng, &flights);
            let damaged = fuzz::damage(rng, flight, 3, other);
            let mut s = Connection::server(port.server.clone(), NOW_MS, &[6; 48]);
            let mut rest = damaged.as_slice();
            while !rest.is_empty() {
                let n = rng.random_range(1..=rest.len().min(300));
                if s.feed(&rest[..n]).is_err() {
                    assert!(s.is_failed());
                    break;
                }
                rest = &rest[n..];
            }
            let _ = s.take_output();
            assert!(
                s.alpn_protocol().is_none_or(|p| p == sql),
                "the server holds {:?}",
                s.alpn_protocol()
            );
        },
    );
}
