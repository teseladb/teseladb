//! The connections to the embedding providers (026 T186): the addresses the node refuses, the TLS against a local
//! server with a test authority that the production client does not trust, the key in the request, the answer read
//! whole and cut past its limit, a redirection handed back as it came, the step's deadline, the cap of connections and
//! a job driven to its end. No real provider is reached.

use std::io::Read;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use teseladb_embed::provider::{ApiShape, BatchLimits, ClientConfig, IndexError, Mode, TextResult};
use teseladb_tls::{CertifiedKey, ServerConfig, Trust};
use teseladb_x509::Certificate;
use teseladb_x509::ext::GeneralName;

use super::*;
use crate::blocking_tls::TlsStream;
use crate::outbound::ConnectionCap;

const KEY: &[u8] = b"test-key-0123";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn nets(list: &[&str]) -> Vec<Network> {
    allowed_networks(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
}

#[test]
fn addresses_in_the_blocks_are_refused_unless_allowed() {
    let refused = [
        "0.1.2.3",
        "10.9.8.7",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.8",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "febf::1",
        "ff02::1",
    ];
    for a in refused {
        let e = check_address(ip(a), &[]).unwrap_err();
        assert!(e.contains(a), "{a}: {e}");
    }
    let public = [
        "1.1.1.1",
        "8.8.8.8",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "192.0.1.1",
        "192.169.0.1",
        "198.17.255.255",
        "198.20.0.0",
        "223.255.255.255",
        "2001:4860:4860::8888",
        "2606:4700::1111",
        "fec0::1",
    ];
    for a in public {
        assert_eq!(check_address(ip(a), &[]), Ok(()), "{a}");
    }
    let allowed = nets(&["10.0.0.0/8", "fd00::/8", "127.0.0.1/32"]);
    for a in ["10.9.8.7", "fd12:3456::1", "127.0.0.1"] {
        assert_eq!(check_address(ip(a), &allowed), Ok(()), "{a}");
    }
    for a in ["127.0.0.2", "192.168.1.1", "fc00::1"] {
        assert!(check_address(ip(a), &allowed).is_err(), "{a}");
    }
}

#[test]
fn an_ipv6_address_that_carries_an_ipv4_one_is_judged_by_it() {
    let v4 = |a: &str| Some(a.parse::<Ipv4Addr>().unwrap());
    let six = |a: &str| a.parse::<Ipv6Addr>().unwrap();
    assert_eq!(embedded_v4(six("::ffff:10.1.2.3")), v4("10.1.2.3"));
    assert_eq!(embedded_v4(six("64:ff9b::7f00:1")), v4("127.0.0.1"));
    assert_eq!(embedded_v4(six("2002:a9fe:a9fe::1")), v4("169.254.169.254"));
    assert_eq!(embedded_v4(six("2001:db8::1")), None);
    assert_eq!(embedded_v4(six("64:ff9b:1::7f00:1")), None);
    for a in ["::ffff:10.1.2.3", "::ffff:127.0.0.1", "64:ff9b::a00:1", "2002:c0a8:101::1"] {
        assert!(check_address(ip(a), &[]).is_err(), "{a}");
    }
    for a in ["::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::1"] {
        assert_eq!(check_address(ip(a), &[]), Ok(()), "{a}");
    }
    let allowed = nets(&["10.0.0.0/8"]);
    assert_eq!(check_address(ip("::ffff:10.1.2.3"), &allowed), Ok(()));
    assert_eq!(check_address(ip("2002:a01:203::1"), &allowed), Ok(()));
}

#[test]
fn networks_and_endpoints_are_read() {
    assert_eq!(Network::parse("10.0.0.0/8"), Some(Network { addr: ip("10.0.0.0"), bits: 8 }));
    assert_eq!(Network::parse("fd00::/8"), Some(Network { addr: ip("fd00::"), bits: 8 }));
    assert_eq!(Network::parse("10.0.0.0/33"), None);
    assert_eq!(Network::parse("ten/8"), None);
    assert!(Network { addr: ip("0.0.0.0"), bits: 0 }.contains(ip("9.9.9.9")));
    assert!(!Network { addr: ip("0.0.0.0"), bits: 0 }.contains(ip("::1")));
    assert!(allowed_networks(&["10.0.0.0/8".into(), "nope".into()]).unwrap_err().contains("nope"));
    let e = Endpoint::parse("https://api.example.test/base/").unwrap();
    assert_eq!(
        e,
        Endpoint { host: "api.example.test".into(), port: 443, base_path: "/base".into() }
    );
    let e = Endpoint::parse("https://[2001:db8::1]:8443").unwrap();
    assert_eq!((e.host.as_str(), e.port, e.base_path.as_str()), ("2001:db8::1", 8443, ""));
    for bad in ["http://a.test/", "https://u:p@a.test/", "https://a.test/?q=1", "a.test"] {
        assert!(Endpoint::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_cap_lets_open_only_its_connections() {
    let cap = ConnectionCap::new(2);
    let a = cap.try_take().unwrap();
    let b = cap.try_take().unwrap();
    assert!(cap.try_take().is_none());
    assert_eq!(cap.open(), 2);
    drop(a);
    let c = cap.try_take().unwrap();
    drop((b, c));
    assert_eq!(cap.open(), 0);
    assert_eq!(ConnectionCap::new(0).max(), 1);
}

/// A test authority and a server certificate for `localhost` it signed.
pub(crate) struct TestPki {
    pub(crate) ca: Certificate,
    pub(crate) config: Arc<ServerConfig>,
}

pub(crate) fn test_pki(tag: &str) -> TestPki {
    let dir = std::env::temp_dir().join(format!("teseladb-embed-out-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap());
    let params =
        crate::pki::PkiParams { now, node_names: vec![GeneralName::Dns("localhost".into())] };
    let pki =
        crate::pki::load_or_create(&dir, &params, &mut |b| teseladb_sys::fill_random(b)).unwrap();
    let config = Arc::new(ServerConfig::new(CertifiedKey {
        chain: pki.node_chain.clone(),
        key: pki.node_key,
    }));
    let _ = std::fs::remove_dir_all(&dir);
    TestPki { ca: pki.ca, config }
}

/// A local provider over TLS: it keeps each request and answers the `n`-th connection with `answers[n]` (the last
/// one again after the end).
pub(crate) struct Fake {
    pub(crate) port: u16,
    pub(crate) requests: Arc<Mutex<Vec<Vec<u8>>>>,
    pub(crate) connections: Arc<AtomicUsize>,
}

/// The request's head and its body, read whole.
fn read_request(s: &mut TlsStream) -> Option<Vec<u8>> {
    let mut got = Vec::new();
    loop {
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) {
            let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if got.len() >= end + len {
                return Some(got);
            }
        }
        match s.recv() {
            Ok(d) if !d.is_empty() => got.extend_from_slice(&d),
            _ => return None,
        }
    }
}

// The whole file is the tests' (`mod tests` under `#[cfg(test)]`); the attribute here also tells
// scripts/check-deps.sh that the server's threads are a test's (023 T067).
#[cfg(test)]
pub(crate) fn fake(config: Arc<ServerConfig>, answers: Vec<Vec<u8>>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(AtomicUsize::new(0));
    let (kept, count) = (requests.clone(), connections.clone());
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(sock) = sock else { return };
            let n = count.fetch_add(1, Ordering::SeqCst);
            let answer = answers[n.min(answers.len() - 1)].clone();
            let (config, kept) = (config.clone(), kept.clone());
            std::thread::spawn(move || {
                let Ok(mut s) = TlsStream::server(sock, config, &[]) else { return };
                let Some(req) = read_request(&mut s) else { return };
                kept.lock().unwrap().push(req);
                let _ = s.send(&answer);
                s.close();
            });
        }
    });
    Fake { port, requests, connections }
}

pub(crate) fn http(status: &str, fields: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\n{fields}Content-Length: {}\r\n\r\n{body}", body.len())
        .into_bytes()
}

fn target(port: u16, timeout: Duration) -> Target {
    Target {
        provider: "0/p".into(),
        name: "p".into(),
        endpoint: Endpoint { host: "localhost".into(), port, base_path: "/api".into() },
        timeout,
        max_connections: 4,
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        path: "/api/v1/embeddings".into(),
        body: r#"{"input":["a"]}"#.into(),
        key: KeyChoice::Indexing,
        texts: 1,
    }
}

pub(crate) fn loopback() -> Vec<Network> {
    nets(&["127.0.0.0/8", "::1/128"])
}

/// Sends one request from the engine with a client that trusts `trust` and admits `allowed`.
fn send_with(trust: Trust, allowed: Vec<Network>, target: Target) -> Exchange {
    crate::outbound::call(move || {
        let out = ProviderOutbound::with_trust(trust, allowed);
        out.send(&target, KEY, &request(), Duration::from_secs(5))
    })
    .unwrap()
}

#[test]
fn a_request_goes_over_tls_with_its_key_and_the_answer_comes_back_whole() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("send");
    let fake = fake(pki.config.clone(), vec![http("429 Too Many", "Retry-After: 3\r\n", "slow")]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let got = send_with(trust, loopback(), target(fake.port, Duration::from_secs(5)));
    let want = Exchange::Reply { status: 429, retry_after_ms: Some(3_000), body: b"slow".to_vec() };
    assert_eq!(got, want);
    let requests = fake.requests.lock().unwrap();
    let text = String::from_utf8_lossy(&requests[0]).into_owned();
    assert!(text.starts_with("POST /api/v1/embeddings HTTP/1.1\r\n"), "{text}");
    assert!(text.contains(&format!("Host: localhost:{}\r\n", fake.port)), "{text}");
    assert!(text.contains("Authorization: Bearer test-key-0123\r\n"), "{text}");
    assert!(text.contains("Content-Type: application/json\r\n"), "{text}");
    assert!(text.contains("Connection: close\r\n"), "{text}");
    assert!(text.ends_with("\r\n\r\n{\"input\":[\"a\"]}"), "{text}");
}

#[test]
fn an_address_the_node_does_not_admit_gets_no_connection() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("refuse");
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", "{}")]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    match send_with(trust, Vec::new(), target(fake.port, Duration::from_secs(5))) {
        Exchange::Refused(why) => {
            assert!(why.contains("127.0.0.1") || why.contains("::1"), "{why}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn a_certificate_the_client_does_not_trust_gets_nothing_sent() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("untrusted");
    let other = test_pki("other-ca");
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", "{}")]);
    let got = send_with(
        Trust::anchors(vec![other.ca.clone()]),
        loopback(),
        target(fake.port, Duration::from_secs(5)),
    );
    assert!(matches!(got, Exchange::Failed(_)), "{got:?}");
    // The production client trusts only the system's authorities, where the test authority is not.
    let port = fake.port;
    let production =
        crate::outbound::call(move || match ProviderOutbound::new(loopback(), false) {
            Ok(out) => out.send(
                &target(port, Duration::from_secs(5)),
                KEY,
                &request(),
                Duration::from_secs(5),
            ),
            Err(e) => teseladb::engine::core::future::make_ready_future(Exchange::Failed(e)),
        })
        .unwrap();
    assert!(matches!(production, Exchange::Failed(_)), "{production:?}");
    assert!(fake.requests.lock().unwrap().is_empty(), "no request reached the server");
}

#[test]
fn a_redirection_comes_back_as_it_came_and_is_not_followed() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("redirect");
    let to = "Location: https://localhost:1/elsewhere\r\n";
    let fake = fake(pki.config.clone(), vec![http("302 Found", to, "")]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let got = send_with(trust, loopback(), target(fake.port, Duration::from_secs(5)));
    assert!(matches!(got, Exchange::Reply { status: 302, .. }), "{got:?}");
    assert_eq!(fake.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn an_answer_past_its_limit_cuts_the_connection() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("big");
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", MAX_RESPONSE_BYTES + 1);
    let fake = fake(pki.config.clone(), vec![head.into_bytes()]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let got = send_with(trust, loopback(), target(fake.port, Duration::from_secs(5)));
    assert!(matches!(got, Exchange::Failed(_)), "{got:?}");
}

#[test]
fn a_silent_provider_times_out_within_the_steps_time() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("silent");
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let began = std::time::Instant::now();
    let got = crate::outbound::call(move || {
        let out = ProviderOutbound::with_trust(trust, loopback());
        out.send(
            &target(port, Duration::from_millis(200)),
            KEY,
            &request(),
            Duration::from_millis(200),
        )
    })
    .unwrap();
    assert!(matches!(got, Exchange::TimedOut(_)), "{got:?}");
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    let mut buf = [0u8; 1];
    let _ = silent.set_nonblocking(true);
    let _ = silent.accept().map(|(mut s, _)| s.read(&mut buf));
}

fn client_config() -> ClientConfig {
    ClientConfig {
        shape: ApiShape::Plain,
        base_path: "/api".into(),
        model: "m".into(),
        dimensions: 2,
        model_dimensions: 2,
        limits: BatchLimits { max_texts: 8, max_tokens: 1_000 },
        announced: None,
        timeout_ms: 5_000,
    }
}

#[test]
fn a_job_runs_to_its_end_with_a_retry_and_the_key_opened_for_each_request() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("job");
    let ok = r#"{"data":[{"embedding":[1,2],"index":0},{"embedding":[3,4],"index":1}],"usage":{"total_tokens":5}}"#;
    let answers = vec![http("503 Busy", "Retry-After: 0\r\n", "busy"), http("200 OK", "", ok)];
    let fake = fake(pki.config.clone(), answers);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let opened = Arc::new(AtomicUsize::new(0));
    let count = opened.clone();
    let port = fake.port;
    let outcome = crate::outbound::call(move || {
        let out = ProviderOutbound::with_trust(trust, loopback());
        let job = Job::new(client_config(), Mode::Document, vec!["a".into(), "b".into()], None);
        let open = move |k: KeyChoice| {
            assert_eq!(k, KeyChoice::Indexing);
            count.fetch_add(1, Ordering::SeqCst);
            Ok(KEY.to_vec())
        };
        let target = Target { name: "retried".into(), ..target(port, Duration::from_secs(5)) };
        embed(out, target, open, job)
    })
    .unwrap();
    let want = vec![TextResult::Vector(vec![1.0, 2.0]), TextResult::Vector(vec![3.0, 4.0])];
    assert_eq!(outcome, Outcome::Embedded { results: want, tokens: 5 });
    assert_eq!(opened.load(Ordering::SeqCst), 2, "one opening per request");
    // 026 FR-102: the requests, their errors and the one sent again, each under the code of its answer.
    let counts = |code: &str| {
        let c = crate::embed_metrics::provider_counts_of("retried", code);
        (c.requests, c.errors, c.retries, c.buckets.iter().sum::<u64>())
    };
    assert_eq!((counts("503"), counts("200")), ((1, 1, 1, 1), (1, 0, 0, 1)));
    assert_eq!(fake.connections.load(Ordering::SeqCst), 2);
}

#[test]
fn a_job_whose_address_is_refused_fails_the_index() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("job-refused");
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", "{}")]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let port = fake.port;
    let outcome = crate::outbound::call(move || {
        let out = ProviderOutbound::with_trust(trust, Vec::new());
        let job = Job::new(client_config(), Mode::Query, vec!["q".into()], None);
        let target = Target { name: "refused".into(), ..target(port, Duration::from_secs(5)) };
        embed(out, target, |_| Ok(KEY.to_vec()), job)
    })
    .unwrap();
    assert!(matches!(outcome, Outcome::Failed(IndexError::NotSent(_))), "{outcome:?}");
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
    let counted = crate::embed_metrics::provider_counts_of("refused", "address");
    assert_eq!((counted.requests, counted.errors, counted.retries), (1, 1, 0));
}

#[test]
fn a_key_that_does_not_open_fails_the_job_without_a_connection() {
    let _engine = crate::outbound::test_engine::scoped();
    let pki = test_pki("job-nokey");
    let fake = fake(pki.config.clone(), vec![http("200 OK", "", "{}")]);
    let trust = Trust::anchors(vec![pki.ca.clone()]);
    let port = fake.port;
    let outcome = crate::outbound::call(move || {
        let out = ProviderOutbound::with_trust(trust, loopback());
        let job = Job::new(client_config(), Mode::Query, vec!["q".into()], None);
        embed(out, target(port, Duration::from_secs(5)), |_| Err("sealed key".into()), job)
    })
    .unwrap();
    assert!(matches!(outcome, Outcome::Failed(IndexError::NotSent(_))), "{outcome:?}");
    assert_eq!(fake.connections.load(Ordering::SeqCst), 0);
}
