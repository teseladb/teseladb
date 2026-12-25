//! Who comes in by the HTTP port is who the rules of the port of SQL let in (036 T019, FR-002, FR-013): `POST /v1/sql` and
//! the `sql` tool of MCP with the password, the certificate and the token of a role, on a node with TLS in both ports and
//! the rules of `--sql-hba-file`. What a rule does not take gets the `401` of a password that is not good.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
mod common;
#[path = "common/rel_client.rs"]
mod rel_client;
#[path = "common/statements.rs"]
mod statements;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use blocking_tls::TlsStream;
use common::{DataDir, READY, config, until};
use statements::{OWNER, ROOT, Statements, Who, body, wait_made, with};
use teseladb_auth::sasl::SaslMechanism;
use teseladb_crypto::HashAlgorithm;
use teseladb_crypto::ec::NamedCurve;
use teseladb_crypto::rsa::RsaPrivateKey;
use teseladb_http::http1::{Limits, Request, Response, ResponseReader};
use teseladb_http::server::Settings;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::cli::TlsOpts;
use teseladb_server::http_listener::HttpPortConfig;
use teseladb_server::https::Https;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::oidc_client::{Oidc, QUIESCE};
use teseladb_server::pki::{self, Pki, PkiParams};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_server::service_config::ServiceConfig;
use teseladb_sqlwire::rel::client::login::{Login, Step};
use teseladb_sqlwire::rel::client::options::Options;
use teseladb_tls::{CertifiedKey, ServerConfig, Trust};
use teseladb_x509::ext::GeneralName;
use teseladb_x509::generate::{self, CertificateParams};
use teseladb_x509::pem::base64_encode;
use teseladb_x509::{Name, PrivateKey, oid};

/// The network of the tests, and one where nobody is.
const INSIDE: &str = "127.0.0.0/8";
const ELSEWHERE: &str = "10.99.0.0/16";
/// The superuser of the product, and that of its workers.
const BACKEND: Who<'static> = Who("teseladb-backend", "of the backend");
const WORKER: Who<'static> = Who("teseladb-worker", "of the worker");
/// A role with nothing special.
const ANA: Who<'static> = Who("ana", "of ana");
/// The audience of the tokens of the port of SQL and of the REST API.
const AUDIENCE: &str = "teseladb-sql";
const KEY_ID: &str = "k1";
const TARGETS: [&str; 2] = ["/v1/sql", "/mcp"];

/// The rules of the nodes of the service, with the methods that they do not have before.
fn rules(network: &str, issuer: &str) -> String {
    format!(
        "hostssl all certified all cert\n\
         hostssl all mapped all cert map=people\n\
         hostssl all walker all oauth issuer=\"{issuer}\" scope=\"sql\"\n\
         hostssl all tracked all oauth issuer=\"{issuer}\" scope=\"sql\" map=people\n\
         hostssl kept keeper all scram-sha-256\n\
         host all keeper all reject\n\
         hostssl all {PRODUCT_LOWER},\"{}\" {network} scram-sha-256\n\
         host all {PRODUCT_LOWER},\"{}\",\"{}\" all reject\n\
         hostssl all all all scram-sha-256\n",
        BACKEND.0, BACKEND.0, WORKER.0
    )
}

fn seconds() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    i64::try_from(now.as_secs()).unwrap()
}

fn authority(dir: &DataDir, name: &str) -> Pki {
    let params = PkiParams {
        now: seconds(),
        node_names: vec![GeneralName::Dns("localhost".into()), GeneralName::Ip(vec![127, 0, 0, 1])],
    };
    pki::load_or_create(&dir.0.join(name), &params, &mut |b| teseladb_sys::fill_random(b)).unwrap()
}

/// A certificate of an authority for a name.
fn identity(of: &Pki, name: &str) -> CertifiedKey {
    let key = PrivateKey::generate_ec(NamedCurve::P256, &[name.len() as u8; 40]).unwrap();
    let subject = Name::build(&[(oid::ORGANIZATION, "people"), (oid::COMMON_NAME, name)]);
    let serial = [name.len() as u8; 16];
    let p = CertificateParams::node(serial, subject, seconds() - 60, seconds() + 86_400);
    let certificate = generate::issue(&p, &key.public_key(), &of.ca, &of.ca_key).unwrap();
    CertifiedKey { chain: vec![certificate], key }
}

fn signer() -> RsaPrivateKey {
    let pem = include_str!("../../teseladb-auth/tests/fixtures/oidc/rsa2048.pem");
    match PrivateKey::from_pem(pem, None).unwrap() {
        PrivateKey::Rsa(key, _) => key,
        _ => panic!("not RSA"),
    }
}

fn url_encoded(bytes: &[u8]) -> String {
    base64_encode(bytes).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

/// A token of an issuer for a name.
fn token(issuer: &str, audience: &str, name: &str) -> String {
    let header = format!(r#"{{"alg":"RS256","typ":"JWT","kid":"{KEY_ID}"}}"#);
    let ends = seconds() + 600;
    let claims = format!(r#"{{"iss":"{issuer}","aud":"{audience}","sub":"{name}","exp":{ends}}}"#);
    let signed = format!("{}.{}", url_encoded(header.as_bytes()), url_encoded(claims.as_bytes()));
    let signature = signer().sign_pkcs1v15(HashAlgorithm::Sha256, signed.as_bytes()).unwrap();
    format!("{signed}.{}", url_encoded(&signature))
}

/// An issuer of tokens, which says over HTTPS where its keys are and which.
fn issuer(of: &Pki) -> String {
    let key = CertifiedKey { chain: of.node_chain.clone(), key: of.node_key.clone() };
    let config = Arc::new(ServerConfig::new(key));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let own = at.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming().map_while(Result::ok) {
            let Ok(mut s) = TlsStream::server(socket, config.clone(), &[]) else { continue };
            let mut asked = Vec::new();
            while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.recv() {
                    Ok(more) if !more.is_empty() => asked.extend_from_slice(&more),
                    _ => break,
                }
            }
            let body = if asked.starts_with(b"GET /jwks ") {
                let signer = signer();
                let key = signer.public_key();
                let (n, e) = (url_encoded(&key.modulus()), url_encoded(&key.exponent()));
                format!(
                    r#"{{"keys":[{{"kty":"RSA","kid":"{KEY_ID}","use":"sig","alg":"RS256","n":"{n}","e":"{e}"}}]}}"#
                )
            } else {
                format!(r#"{{"issuer":"{own}","jwks_uri":"{own}/jwks"}}"#)
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = s.send(format!("{head}{body}").as_bytes());
            s.close();
        }
    });
    at
}

struct Started {
    node: Node,
    asks: Statements,
    pki: Pki,
    issuer: String,
    rules: std::path::PathBuf,
    dir: DataDir,
}

fn start(name: &str) -> Started {
    let dir = DataDir::new(name);
    std::fs::create_dir_all(&dir.0).unwrap();
    let pki = authority(&dir, "pki");
    let issuer = issuer(&pki);
    let ca_file = dir.0.join("ca.pem");
    std::fs::write(&ca_file, pki.ca.to_pem()).unwrap();
    let path = dir.0.join("rules");
    std::fs::write(&path, rules(INSIDE, &issuer)).unwrap();

    let opts =
        TlsOpts { ca_file: Some(ca_file), allow_without_certificates: true, ..TlsOpts::default() };
    let tls = teseladb_server::tls_port::build(&opts, &pki).unwrap();
    let https = Https::new(Trust::anchors(vec![pki.ca.clone()]), Duration::from_secs(10));
    let provider = format!(
        r#"[{{"issuer":"{issuer}","audience":"{AUDIENCE}","authNamePrefix":"idp","clientId":"c","useAuthorizationClaim":false,"supportsHumanFlows":false}}]"#
    );
    let oidc = Oidc::with_https(&provider, https, QUIESCE).unwrap();
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let base = config(Vec::new());
    let service = ServiceConfig {
        auth: true,
        oidc: Some(Arc::new(oidc)),
        mechanisms: vec![SaslMechanism::ScramSha256, SaslMechanism::Oidc],
        ..base.service.clone()
    };
    let access = Access {
        password: Some(OWNER.into()),
        rules_file: Some(path.clone()),
        ..Access::default()
    };
    let settings = Settings::default();
    let http = HttpPortConfig { addrs: vec![local], tls: Some(tls.clone()), settings };
    let rel = RelPortConfig { addrs: vec![local], tls: Some(tls), access };
    let config = NodeConfig { service, http: Some(http), rel: Some(rel), ..base };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let asks = Statements { at: node.http_addrs()[0], node: node.node_id().0 };
    let started = Started { node, asks, pki, issuer, rules: path, dir };
    wait_made(|| started.by_password(ROOT, "/v1/sql", "select 1").status);
    started
}

/// What a refusal shows but for the time it has.
fn shown(r: Response) -> (u16, Vec<(String, String)>, String) {
    let mut headers = r.headers;
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("date"));
    (r.status, headers, String::from_utf8_lossy(&r.body).into_owned())
}

impl Started {
    /// The answer to a request, with the certificate of a client if it has one; `None` if the node ends the connection
    /// before it answers.
    fn send(&self, identity: Option<&CertifiedKey>, request: Request) -> Option<Response> {
        let mut tls = teseladb_tls::ClientConfig::new(Trust::anchors(vec![self.pki.ca.clone()]));
        tls.identity = identity.cloned();
        let socket = TcpStream::connect(self.asks.at).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let mut s = TlsStream::client(socket, Arc::new(tls), "localhost").ok()?;
        s.send(&request.header("Connection", "close").encode().unwrap()).ok()?;
        let bytes = s.recv_to_end().ok()?;
        let mut reader = ResponseReader::new(Limits::default());
        reader.feed(&bytes).ok()?.or_else(|| reader.finish().ok())
    }

    /// The body of a request that runs a statement.
    fn asking(&self, target: &str, text: &str) -> String {
        if target == "/mcp" { self.asks.call(text, "") } else { body(text, "") }
    }

    fn by_password(&self, who: Who<'_>, target: &str, text: &str) -> Response {
        self.send(None, with(Some(who), target, &self.asking(target, text))).unwrap()
    }

    fn by_certificate(&self, identity: &CertifiedKey, target: &str) -> Option<Response> {
        let asked = self.asking(target, "select 'it is ' || current_user, system_user");
        self.send(Some(identity), with(None, target, &asked))
    }

    fn by_token(&self, token: &str, target: &str) -> Response {
        let asked = self.asking(target, "select 'it is ' || current_user, system_user");
        let request = with(None, target, &asked);
        self.send(None, request.header("Authorization", &format!("Bearer {token}"))).unwrap()
    }

    fn runs(&self, text: &str) {
        let r = self.by_password(ROOT, "/v1/sql", text);
        assert_eq!(r.status, 200, "{text}: {}", String::from_utf8_lossy(&r.body));
    }

    /// What a password that is not good gets.
    fn refused(&self, target: &str) -> (u16, Vec<(String, String)>, String) {
        let refused = shown(self.by_password(Who(ANA.0, "another"), target, "select 1"));
        assert_eq!(refused.0, 401, "{target}");
        refused
    }

    /// Starts a session in the port of SQL with TLS and the password: the code of the error, if it does not start.
    fn enters(&self, Who(user, password): Who<'_>) -> Result<(), String> {
        let at = self.node.rel_addrs()[0];
        let given = [("host", at.ip().to_string()), ("port", at.port().to_string())].into_iter();
        let given = given.chain([
            ("sslmode", "require".to_owned()),
            ("user", user.to_owned()),
            ("dbname", PRODUCT_LOWER.to_owned()),
        ]);
        let given: Vec<_> = given.map(|(name, value)| (name.to_owned(), value)).collect();
        let options = Rc::new(Options::parse(&given, user).unwrap());
        let place = (options.places[0].clone(), Some(password.to_owned()));
        let tls = teseladb_tls::ClientConfig::new(Trust::anchors(vec![self.pki.ca.clone()]));
        let login = Login::new(options, place, Some(Rc::new(tls)), None, seconds() * 1000, [9; _]);
        let mut login = Box::new(login.map_err(|e| e.text)?);
        let mut socket = TcpStream::connect(at).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        socket.write_all(&login.output()).unwrap();
        let mut came = [0; 8 << 10];
        loop {
            let n = socket.read(&mut came).unwrap();
            assert!(n > 0, "the node closed");
            let (sent, step) = login.receive(&came[..n]);
            let _ = socket.write_all(&sent);
            match step.map_err(|e| e.text)? {
                Step::More(more) => login = more,
                Step::Opened(_) => return Ok(()),
            }
        }
    }
}

/// The rules of a node of the service: its superusers only come in from the network of the backend, by any port.
#[test]
fn a_superuser_comes_in_only_from_its_network() {
    let on = start("rel-rules-network");
    for (Who(name, password), more) in
        [(BACKEND, "superuser"), (WORKER, "superuser"), (ANA, "nosuperuser")]
    {
        on.runs(&format!("create role \"{name}\" login {more} password '{password}'"));
    }
    let comes_in = |who: Who<'_>, is_in: bool| {
        for target in TARGETS {
            let answer = shown(on.by_password(who, target, "select 1 as one"));
            if is_in {
                assert_eq!(answer.0, 200, "{} {target}: {}", who.0, answer.2);
                assert!(!answer.2.contains("\"isError\":true"), "{} {}", who.0, answer.2);
            } else {
                assert_eq!(answer, on.refused(target), "{} {target}", who.0);
            }
        }
        match on.enters(who) {
            Ok(()) => assert!(is_in, "{}", who.0),
            Err(why) => assert!(!is_in && why.contains("pg_hba.conf rejects"), "{}: {why}", who.0),
        }
    };
    for (who, is_in) in [(ROOT, true), (BACKEND, true), (WORKER, false), (ANA, true)] {
        comes_in(who, is_in);
    }
    std::fs::write(&on.rules, rules(ELSEWHERE, &on.issuer)).unwrap();
    on.runs("select pg_reload_conf()");
    until("the new rules", || {
        (on.by_password(ROOT, "/v1/sql", "select 1").status == 401).then_some(())
    });
    for (who, is_in) in [(ROOT, false), (BACKEND, false), (WORKER, false), (ANA, true)] {
        comes_in(who, is_in);
    }
    on.node.stop();
}

/// No address may fail more than 30 times a minute (013 FR-038), so each target has a few of each kind.
#[test]
fn each_method_takes_only_its_credential() {
    let on = start("rel-rules-methods");
    for name in ["certified", "mapped", "walker", "tracked", "ana", "keeper"] {
        on.runs(&format!("create role {name} login password 'known'"));
    }
    on.runs("create database kept");
    let resource = format!("https://{}/mcp", on.asks.at);
    let other = authority(&on.dir, "other");
    for target in TARGETS {
        let refused = on.refused(target);
        let is_in = |r: Response, name: &str, method: &str| {
            let (status, _, text) = shown(r);
            assert_eq!(status, 200, "{name} {target}: {text}");
            assert!(text.contains(&format!("it is {name}")), "{name} {target}: {text}");
            assert!(text.contains(&format!("{method}:")), "{name} {target}: {text}");
        };
        // A certificate is that of the role with its common name.
        let good = identity(&on.pki, "certified");
        is_in(on.by_certificate(&good, target).unwrap(), "certified", "cert");
        // Of a role with a map of names, which the node has not, and of one with a password.
        for name in ["mapped", "ana"] {
            let answer = on.by_certificate(&identity(&on.pki, name), target).unwrap();
            assert_eq!(shown(answer), refused, "{name} {target}");
        }
        // One of another authority does not get to ask.
        let answer = on.by_certificate(&identity(&other, "certified"), target);
        assert!(answer.is_none_or(|r| r.status == 401), "{target}");

        // A token is for the port of SQL and the REST API, or for MCP.
        let audience = if target == "/mcp" { &resource } else { AUDIENCE };
        is_in(on.by_token(&token(&on.issuer, audience, "walker"), target), "walker", "oauth");
        let wrong = if target == "/mcp" { AUDIENCE } else { &resource };
        for (audience, name) in [(audience, "tracked"), (audience, "certified"), (wrong, "walker")]
        {
            let answer = on.by_token(&token(&on.issuer, audience, name), target);
            assert_eq!(shown(answer), refused, "{name} {audience} {target}");
        }
        let forged = token("https://localhost:1", audience, "walker");
        assert_eq!(shown(on.by_token(&forged, target)), refused, "{target}");

        // The password of a role whose rule asks for something else is of no use.
        for name in ["certified", "walker"] {
            let answer = on.by_password(Who(name, "known"), target, "select 1");
            assert_eq!(shown(answer), refused, "{name} {target}");
        }
    }

    // The rule is that of the database of the statement.
    let keeper = Who("keeper", "known");
    let ask = |database: &str| {
        let sent = body("select 1", &format!(", \"database\": \"{database}\""));
        on.send(None, with(Some(keeper), "/v1/sql", &sent)).unwrap()
    };
    assert_eq!(ask("kept").status, 200);
    assert_eq!(shown(ask(PRODUCT_LOWER)), on.refused("/v1/sql"));
    // The last of two names is not a way around the rule of the first, nor the first around that of the last.
    for (one, two) in [("kept", PRODUCT_LOWER), (PRODUCT_LOWER, "kept")] {
        let sent =
            body("select 'inside'", &format!(", \"database\": \"{one}\", \"database\": \"{two}\""));
        let answer = shown(on.send(None, with(Some(keeper), "/v1/sql", &sent)).unwrap());
        let ran = answer.2.contains("inside");
        assert!(!ran || on_database(&on, keeper, one, two) == "kept", "{answer:?}");
    }
    // A cursor is of the database where it was opened.
    let sent =
        body("select g from generate_series(1, 5) g", ", \"database\": \"kept\", \"batchSize\": 2");
    let opened = shown(on.send(None, with(Some(keeper), "/v1/sql", &sent)).unwrap());
    let id = opened.2.split("\"cursor\":\"").nth(1).and_then(|rest| rest.split('"').next());
    let id = id.unwrap_or_else(|| panic!("{}", opened.2));
    let mut request = with(Some(keeper), &format!("/v1/cursors/{id}"), "");
    request.method = "GET".into();
    let rest = shown(on.send(None, request).unwrap());
    assert!(rest.0 == 200 && rest.2.contains("[[3],[4],[5]]"), "{rest:?}");
    on.node.stop();
}

/// The database where a statement with two names runs.
fn on_database(on: &Started, who: Who<'_>, one: &str, two: &str) -> String {
    let rest = format!(", \"database\": \"{one}\", \"database\": \"{two}\"");
    let sent = body("select 'in ' || current_database()", &rest);
    let answer = shown(on.send(None, with(Some(who), "/v1/sql", &sent)).unwrap()).2;
    let at = answer.split("in ").nth(1).and_then(|rest| rest.split('"').next());
    at.unwrap_or_default().to_owned()
}
