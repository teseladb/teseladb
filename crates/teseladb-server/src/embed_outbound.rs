//! The node's connections to the embedding providers (026 FR-063, FR-064, FR-079, `contracts/provider.md`): the I/O
//! side of the client whose state machine is [`teseladb_embed::provider`].
//!
//! Each core keeps its own [`ProviderOutbound`] and opens its connections on the engine (023 FR-024) with TLS, trusting
//! only the system's certificate authorities (013 FR-025): an endpoint with an authority of its own needs that
//! authority in the system's store of every node. A request resolves the endpoint's name, judges each address it got
//! ([`check_address`]) and connects to an address it admitted, never to the name again, so a second answer of the
//! resolver cannot move the connection elsewhere. An address in a block of «Direcciones» is refused unless it is in
//! `--embed-provider-allowed-networks`; an IPv6 address that carries an IPv4 one is judged by that IPv4 address.
//!
//! Each connection carries one request and closes (`Connection: close`); a core opens at most `maxConnections` at once
//! to a provider ([`ConnectionCap`]), and a request over the cap fails as a failed connection, which the job retries
//! after its wait. Every step of a connection (connect, handshake, send, each read) has the provider's
//! `timeoutMillis`, or what is left of a query's deadline. An answer past [`MAX_RESPONSE_BYTES`] cuts the connection.
//! A redirection is handed to the job as it came, and the job does not follow it.
//!
//! The key of a request is opened from its sealed form just before the request is written, and the bytes that hold it
//! are overwritten with zeros once the request is sent: it lives in memory only for the time of the request.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::sleep::sleep_steady;
use teseladb_embed::provider::retry::retry_after_ms;
use teseladb_embed::provider::shapes::CONTENT_TYPE;
use teseladb_embed::provider::{
    IndexError, Job, KeyChoice, Outcome, Reply, Request as ProviderRequest, Step,
};
use teseladb_http::client::{Scheme, Url};
use teseladb_http::http1::{Limits, ResponseReader};
use teseladb_io::engine::connect::TlsClient;
use teseladb_io::engine::link::Link;
use teseladb_tls::{ClientConfig, Trust};

use crate::embed_metrics;
use crate::outbound::{ConnectionCap, text};

pub use teseladb_embed::provider::MAX_RESPONSE_BYTES;

/// The connections this process tried to open to embedding providers (026 FR-079, SC-017).
static CONNECTIONS_OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many connections this process tried to open to embedding providers since it started: none while no
/// provider is configured (026 FR-079, SC-017).
#[must_use]
pub fn connections_opened() -> u64 {
    CONNECTIONS_OPENED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The detail of a request the cap of its provider's connections held back.
pub const AT_CAP: &str = "the core has the provider's most connections open";

/// A block of addresses: an address and the bits of its prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Network {
    /// The block's first address.
    pub addr: IpAddr,
    /// The bits of its prefix.
    pub bits: u8,
}

impl Network {
    /// A block written in CIDR notation, `None` for text that is not one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Network> {
        let (bytes, bits) = teseladb_auth::restrictions::cidr(text)?;
        let addr = match bytes.len() {
            4 => IpAddr::from(<[u8; 4]>::try_from(bytes.as_slice()).ok()?),
            _ => IpAddr::from(<[u8; 16]>::try_from(bytes.as_slice()).ok()?),
        };
        Some(Network { addr, bits: u8::try_from(bits).ok()? })
    }

    /// Whether `ip` is in the block (of the same family).
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(a)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits)).unwrap_or(0);
                u32::from(net) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(a)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.bits)).unwrap_or(0);
                u128::from(net) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

const fn v4(a: u8, b: u8, c: u8, d: u8, bits: u8) -> Network {
    Network { addr: IpAddr::V4(Ipv4Addr::new(a, b, c, d)), bits }
}

const fn v6(segments: [u16; 8], bits: u8) -> Network {
    let [a, b, c, d, e, f, g, h] = segments;
    Network { addr: IpAddr::V6(Ipv6Addr::new(a, b, c, d, e, f, g, h)), bits }
}

/// The blocks of «Direcciones» of `contracts/provider.md`: an address in one of them is not public.
pub const NOT_PUBLIC: [Network; 16] = [
    v4(0, 0, 0, 0, 8),
    v4(10, 0, 0, 0, 8),
    v4(100, 64, 0, 0, 10),
    v4(127, 0, 0, 0, 8),
    v4(169, 254, 0, 0, 16),
    v4(172, 16, 0, 0, 12),
    v4(192, 0, 0, 0, 24),
    v4(192, 168, 0, 0, 16),
    v4(198, 18, 0, 0, 15),
    v4(224, 0, 0, 0, 4),
    v4(240, 0, 0, 0, 4),
    v6([0; 8], 128),
    v6([0, 0, 0, 0, 0, 0, 0, 1], 128),
    v6([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    v6([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),
    v6([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),
];

/// The IPv4 address an IPv6 address carries: `::ffff:0:0/96`, `64:ff9b::/96` and `2002::/16`.
#[must_use]
pub fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let o = ip.octets();
    let at = |i: usize| Ipv4Addr::new(o[i], o[i + 1], o[i + 2], o[i + 3]);
    let mapped = v6([0, 0, 0, 0, 0, 0xffff, 0, 0], 96);
    let translated = v6([0x64, 0xff9b, 0, 0, 0, 0, 0, 0], 96);
    let six_to_four = v6([0x2002, 0, 0, 0, 0, 0, 0, 0], 16);
    let ip = IpAddr::V6(ip);
    if mapped.contains(ip) || translated.contains(ip) {
        return Some(at(12));
    }
    six_to_four.contains(ip).then(|| at(2))
}

/// Whether the node connects to `ip` as the endpoint of a provider: a public address, or one in `allowed`
/// (`--embed-provider-allowed-networks`). An IPv6 address that carries an IPv4 one is judged by that IPv4 address.
///
/// # Errors
///
/// Why the address is refused, naming it.
pub fn check_address(ip: IpAddr, allowed: &[Network]) -> Result<(), String> {
    let judged = match ip {
        IpAddr::V6(six) => embedded_v4(six).map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    if !NOT_PUBLIC.iter().any(|n| n.contains(judged)) {
        return Ok(());
    }
    if allowed.iter().any(|n| n.contains(judged) || n.contains(ip)) {
        return Ok(());
    }
    Err(format!("{ip} is not a public address and is not in --embed-provider-allowed-networks"))
}

/// The networks of `--embed-provider-allowed-networks`.
///
/// # Errors
///
/// A network that is not in CIDR notation.
pub fn allowed_networks(list: &[String]) -> Result<Vec<Network>, String> {
    list.iter()
        .map(|n| {
            Network::parse(n).ok_or_else(|| format!("`{n}` is not a network in CIDR notation"))
        })
        .collect()
}

/// A provider's endpoint: `https`, its host and port, and its own path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// Host name or address, without brackets.
    pub host: String,
    /// Port.
    pub port: u16,
    /// The endpoint's own path without the last `/`, empty for none.
    pub base_path: String,
}

impl Endpoint {
    /// The endpoint of `text`.
    ///
    /// # Errors
    ///
    /// Text that is not an `https` URL without credentials, query or fragment.
    pub fn parse(text: &str) -> Result<Endpoint, String> {
        let bad = || format!("{text}: not an https endpoint without credentials or query");
        let url = Url::parse(text).map_err(|_| bad())?;
        if url.scheme != Scheme::Https || url.path_and_query.contains('?') {
            return Err(bad());
        }
        let base_path = url.path_and_query.trim_end_matches('/').to_owned();
        Ok(Endpoint { host: url.host, port: url.port, base_path })
    }

    /// `host[:port]` for the `Host` field.
    fn authority(&self) -> String {
        let host =
            if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == 443 { host } else { format!("{host}:{}", self.port) }
    }
}

/// Where a request goes: the provider (whose connections share one cap on each core), its endpoint and its limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The provider, as its tenant and name; the connections of one provider share a cap.
    pub provider: String,
    /// The provider's name, the label of its series in `/metrics`.
    pub name: String,
    /// The endpoint.
    pub endpoint: Endpoint,
    /// `timeoutMillis`, for each step of a connection.
    pub timeout: Duration,
    /// `maxConnections` of each core.
    pub max_connections: usize,
}

/// What came of one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exchange {
    /// The provider's answer.
    Reply {
        /// Its status code.
        status: u16,
        /// The wait of its `Retry-After`.
        retry_after_ms: Option<u64>,
        /// Its body.
        body: Vec<u8>,
    },
    /// No address of the endpoint is one the node admits: nothing was sent.
    Refused(String),
    /// A step took longer than its time.
    TimedOut(String),
    /// The connection failed (or the cap was reached, or the certificate did not validate).
    Failed(String),
}

/// The connections of one core to the embedding providers.
#[derive(Clone)]
pub struct ProviderOutbound {
    tls: Arc<ClientConfig>,
    allowed: Vec<Network>,
    caps: Rc<RefCell<HashMap<String, ConnectionCap>>>,
}

impl std::fmt::Debug for ProviderOutbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderOutbound").field("allowed", &self.allowed).finish_non_exhaustive()
    }
}

impl ProviderOutbound {
    /// The client of a core, trusting the system's certificate authorities, connecting to public addresses and to
    /// those of `allowed`, with only FIPS-approved algorithms when `fips`.
    ///
    /// # Errors
    ///
    /// The system has no bundle of certificate authorities.
    pub fn new(allowed: Vec<Network>, fips: bool) -> Result<ProviderOutbound, String> {
        let out = ProviderOutbound::with_trust(crate::https::system_trust()?, allowed);
        if !fips {
            return Ok(out);
        }
        Ok(ProviderOutbound { tls: Arc::new(out.tls.as_ref().clone().fips()), ..out })
    }

    /// The client trusting `trust`: [`ProviderOutbound::new`] gives it the system's authorities, and only the tests
    /// another one (`embed_provider::trust_for_tests`).
    pub(crate) fn with_trust(trust: Trust, allowed: Vec<Network>) -> ProviderOutbound {
        let mut config = ClientConfig::new(trust);
        config.min_version = teseladb_tls::Version::Tls12;
        ProviderOutbound { tls: Arc::new(config), allowed, caps: Rc::default() }
    }

    /// The connections open now to `provider` from this core.
    #[must_use]
    pub fn open_connections(&self, provider: &str) -> usize {
        self.caps.borrow().get(provider).map_or(0, ConnectionCap::open)
    }

    /// The cap of `target`'s provider on this core; a new one when its `maxConnections` changed.
    fn cap(&self, target: &Target) -> ConnectionCap {
        let mut caps = self.caps.borrow_mut();
        let cap = caps
            .entry(target.provider.clone())
            .or_insert_with(|| ConnectionCap::new(target.max_connections));
        if cap.max() != target.max_connections.max(1) {
            *cap = ConnectionCap::new(target.max_connections);
        }
        cap.clone()
    }

    /// Sends `request` to `target` with `key`, each step within `timeout`; runs on the shard that awaits it.
    pub fn send(
        &self,
        target: &Target,
        key: &[u8],
        request: &ProviderRequest,
        timeout: Duration,
    ) -> Future<Exchange> {
        let bytes = request_bytes(&target.endpoint, key, request);
        let (out, target) = (self.clone(), target.clone());
        make_coroutine(async move {
            let Ok(mut bytes) = bytes else {
                return Ok(Exchange::Failed("the key is not a valid header value".into()));
            };
            let got = out.exchange(&target, &bytes, timeout).await;
            bytes.fill(0);
            std::hint::black_box(&bytes);
            Ok(got)
        })
    }

    async fn exchange(&self, target: &Target, bytes: &[u8], timeout: Duration) -> Exchange {
        let Some(_permit) = self.cap(target).try_take() else {
            return Exchange::Failed(AT_CAP.to_owned());
        };
        let host = &target.endpoint.host;
        let lookup = teseladb_io::engine::blocking::resolve(host, target.endpoint.port, timeout);
        let addrs = match lookup.await {
            Ok(a) => a,
            Err(e) => return failure(&e),
        };
        let (mut refused, mut last) = (None, None);
        for addr in addrs {
            if let Err(why) = check_address(addr.ip(), &self.allowed) {
                refused = Some(why);
                continue;
            }
            let tls = TlsClient {
                config: self.tls.clone(),
                server_name: Some(host.clone()),
                resume: None,
            };
            CONNECTIONS_OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match Link::open(addr, Some(tls), timeout).await {
                Ok(link) => return talk(link, bytes).await,
                Err(e) => last = Some(failure(&e)),
            }
        }
        match (last, refused) {
            (Some(e), _) => e,
            (None, Some(why)) => Exchange::Refused(why),
            (None, None) => Exchange::Failed(format!("{host}: no address")),
        }
    }
}

/// The exchange of an engine error: a step past its time, or another failure.
fn failure(e: &ExceptionPtr) -> Exchange {
    let detail = text(e);
    // The deadlines of the links and of the handshake say so in their kind or, from the TLS stream, in their text.
    let timed_out =
        e.downcast_ref::<io::Error>().is_some_and(|io| io.kind() == io::ErrorKind::TimedOut)
            || detail.contains("timed out");
    if timed_out { Exchange::TimedOut(detail) } else { Exchange::Failed(detail) }
}

/// Sends `bytes` over `link` and reads the whole answer, up to [`MAX_RESPONSE_BYTES`] of body.
async fn talk(mut link: Link, bytes: &[u8]) -> Exchange {
    if let Err(e) = link.send(bytes).await {
        return failure(&e);
    }
    let mut reader =
        ResponseReader::new(Limits { max_body: MAX_RESPONSE_BYTES, ..Limits::default() });
    let answer = loop {
        let data = match link.recv().await {
            Ok(d) => d,
            Err(e) => return failure(&e),
        };
        let read =
            if data.empty() { reader.finish().map(Some) } else { reader.feed(data.as_slice()) };
        match read {
            Ok(Some(r)) => break r,
            Ok(None) => {}
            // Past the limit, or not HTTP: the connection is cut.
            Err(e) => return Exchange::Failed(crate::error_debug(e)),
        }
    };
    link.close().await;
    let retry_after_ms = answer.header("Retry-After").and_then(retry_after_ms);
    Exchange::Reply { status: answer.status, retry_after_ms, body: answer.body }
}

/// The bytes of `request` to `endpoint` with `key`; `Err` for a key that cannot go in a header.
fn request_bytes(
    endpoint: &Endpoint,
    key: &[u8],
    request: &ProviderRequest,
) -> Result<Vec<u8>, ()> {
    if key.is_empty() || !key.iter().all(u8::is_ascii_graphic) {
        return Err(());
    }
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: application/json\r\nContent-Type: {CONTENT_TYPE}\r\n\
         Content-Length: {}\r\nConnection: close\r\nAuthorization: Bearer ",
        request.path,
        endpoint.authority(),
        crate::USER_AGENT,
        request.body.len(),
    );
    let mut out = Vec::with_capacity(head.len() + key.len() + 4 + request.body.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(b"\r\n\r\n");
    out.extend_from_slice(request.body.as_bytes());
    Ok(out)
}

/// Milliseconds of the process's monotonic clock, the time the jobs take as data.
pub(crate) fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let ms = START.get_or_init(Instant::now).elapsed().as_millis();
    u64::try_from(ms).unwrap_or(u64::MAX)
}

/// Runs `job` against `target` to its end: each request with the key `open_key` gives for it, opened just before the
/// request and dropped after it, each wait on the engine's timers. Runs on the shard that awaits it.
pub fn embed(
    outbound: ProviderOutbound,
    target: Target,
    open_key: impl Fn(KeyChoice) -> Result<Vec<u8>, String> + 'static,
    job: Job,
) -> Future<Outcome> {
    make_coroutine(async move { Ok(drive(&outbound, &target, &open_key, job).await) })
}

/// The label `code` of a request, its status or why it has none, and whether the provider answered it.
fn answer_code<E>(got: &Result<Exchange, E>) -> (String, bool) {
    match got {
        Ok(Exchange::Reply { status, .. }) => (status.to_string(), (200..300).contains(status)),
        Ok(Exchange::Refused(_)) => ("address".to_owned(), false),
        Ok(Exchange::TimedOut(_)) => ("timeout".to_owned(), false),
        Ok(Exchange::Failed(_)) | Err(_) => ("connection".to_owned(), false),
    }
}

async fn drive(
    outbound: &ProviderOutbound,
    target: &Target,
    open_key: &dyn Fn(KeyChoice) -> Result<Vec<u8>, String>,
    mut job: Job,
) -> Outcome {
    // The code of the last answer, while its request waits to go again.
    let mut again: Option<String> = None;
    loop {
        let now = now_ms();
        match job.step(now) {
            Step::Done => break,
            Step::Wait { until_ms } => {
                let _ = sleep_steady(Duration::from_millis(until_ms.saturating_sub(now))).await;
            }
            // The request is awaited where it is sent: a request still in flight here is one whose answer is late.
            Step::AwaitReply { .. } => job.on_timeout(now),
            Step::Send(request) => {
                let deadline = match job.step(now) {
                    Step::AwaitReply { deadline_ms } => deadline_ms,
                    _ => now,
                };
                let mut key = match open_key(request.key) {
                    Ok(k) => k,
                    Err(why) => {
                        job.fail(IndexError::NotSent(why));
                        continue;
                    }
                };
                let timeout = Duration::from_millis(deadline.saturating_sub(now).max(1));
                if let Some(code) = again.take() {
                    embed_metrics::provider_retry(&target.name, &code);
                }
                let began = Instant::now();
                let got = outbound.send(target, &key, &request, timeout).await;
                let took = began.elapsed();
                key.fill(0);
                std::hint::black_box(&key);
                drop(key);
                let at = now_ms();
                let (code, answered) = answer_code(&got);
                let (errors, retries) = (job.errors(), job.retries());
                match got {
                    Ok(Exchange::Reply { status, retry_after_ms, body }) => {
                        job.on_reply(at, &Reply { status, retry_after_ms, body: &body });
                    }
                    Ok(Exchange::Refused(why)) => job.fail(IndexError::NotSent(why)),
                    Ok(Exchange::TimedOut(_)) => job.on_timeout(at),
                    Ok(Exchange::Failed(why)) => job.on_transport_error(at, &why),
                    Err(e) => job.on_transport_error(at, &text(&e)),
                }
                // An answer of 200 whose vectors are not the ones asked for is an error too.
                let failed = !answered || job.errors() > errors;
                embed_metrics::provider_request(&target.name, &code, took, failed);
                again = (job.retries() > retries).then_some(code);
            }
        }
    }
    job.finish().unwrap_or(Outcome::Failed(IndexError::NotSent("the job ended unfinished".into())))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;
