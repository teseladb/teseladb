//! The cold tier's object store as the node reaches it (025 FR-063, FR-094, contracts/archive.md,
//! «Almacén de objetos»): `--archive-url` opened as an [`ArchiveStore`] that runs the operations
//! of [`teseladb_objstore`] over the node's outgoing connections, or on a folder for a `file://`
//! URL.
//!
//! An operation on a bucket is a [`Call`]: each request goes on its own engine connection, under
//! the node's TLS with the endpoint's certificate checked against the system's authorities (in
//! clear only for an `http` endpoint, which `--insecure` alone admits), and a failure worth a retry
//! waits from 100 ms to 30 s. The credentials come from the node's environment, then its instance
//! profile, then the temporary credentials service with a web identity, in that order, and are
//! renewed [`RENEW_BEFORE_SECS`] before they expire. No credential goes to a log or an error: a
//! [`Credentials`] prints its key's identifier alone.
//!
//! A `file://` store runs each operation as the [`FileAction`] of [`LocalStore`] on the node's
//! file system, from the engine thread of the archive job.

use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb_http::client::{Scheme, Url};
use teseladb_http::http1::{Limits, Request, Response, ResponseReader};
use teseladb_objstore::client::{Credentials, ObjError, Op, Reply};
use teseladb_objstore::local::{FileAction, FileResult, LocalStore};
use teseladb_objstore::retry::{Backoff, Call, Step, Transport};
use teseladb_objstore::url::{ArchiveUrl, S3Location, parse_archive_url};
use teseladb_tls::{ClientConfig, Trust};

/// How long each step of a request to the store may take.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an operation keeps retrying before it fails with an error worth a later retry.
pub const OPERATION_DEADLINE: Duration = Duration::from_secs(120);
/// Credentials are renewed this long before they expire.
pub const RENEW_BEFORE_SECS: i64 = 300;
/// The most bytes of an answer: a whole file of 256 MiB and its footer.
const MAX_ANSWER_BYTES: usize = 300 << 20;
/// The instance metadata service.
const IMDS: &str = "http://169.254.169.254";
/// How long a request to the instance metadata service or the credentials service may take.
const CREDENTIALS_TIMEOUT: Duration = Duration::from_secs(5);
/// The temporary credentials service, when `AWS_STS_REGIONAL_ENDPOINTS` names no region.
const STS_URL: &str = "https://sts.amazonaws.com";

/// The environment variables the credentials come from.
pub mod env {
    /// The key's identifier.
    pub const ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
    /// The key's secret.
    pub const SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";
    /// The session token of temporary credentials.
    pub const SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";
    /// The role a web identity takes.
    pub const ROLE_ARN: &str = "AWS_ROLE_ARN";
    /// The file of the web identity's token.
    pub const WEB_IDENTITY_TOKEN_FILE: &str = "AWS_WEB_IDENTITY_TOKEN_FILE";
    /// The region of the credentials service; without it, the global endpoint.
    pub const REGION: &str = "AWS_REGION";
}

/// Where the credentials came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The node's environment: they do not expire.
    Environment,
    /// The instance profile, through the instance metadata service.
    InstanceProfile,
    /// The temporary credentials service, with the web identity's token.
    WebIdentity,
}

/// Credentials and when they expire (seconds since the epoch; `None`: never).
#[derive(Clone, Debug)]
pub struct Held {
    /// The credentials.
    pub creds: Credentials,
    /// When they expire.
    pub expires: Option<i64>,
    /// Where they came from.
    pub source: Source,
}

impl Held {
    /// Whether they have to be renewed at `now` (seconds since the epoch).
    #[must_use]
    pub fn stale(&self, now: i64) -> bool {
        self.expires.is_some_and(|at| now >= at - RENEW_BEFORE_SECS)
    }
}

/// The credentials of the environment `get` reads: the key and its secret, with the session token
/// when there is one.
pub fn from_environment(get: &dyn Fn(&str) -> Option<String>) -> Option<Held> {
    let key = get(env::ACCESS_KEY_ID).filter(|k| !k.is_empty())?;
    let secret = get(env::SECRET_ACCESS_KEY).filter(|s| !s.is_empty())?;
    let token = get(env::SESSION_TOKEN).filter(|t| !t.is_empty());
    let creds = Credentials::new(&key, secret.as_bytes(), token.as_deref());
    Some(Held { creds, expires: None, source: Source::Environment })
}

/// Seconds since the epoch of an instant written `YYYY-MM-DDTHH:MM:SS[.fff]Z`.
pub fn parse_instant(text: &str) -> Option<i64> {
    let text = text.trim().strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut d = date.split('-').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time = time.split('.').next()?;
    let mut t = time.split(':').map(str::parse::<i64>);
    let (h, min, s) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    let fine = (1..=12).contains(&m) && (1..=31).contains(&day) && h < 24 && min < 60 && s < 61;
    fine.then(|| teseladb_tz::civil::days_from_civil(y, m, day) * 86_400 + h * 3600 + min * 60 + s)
}

/// The credentials of the instance metadata service's answer for a role (JSON with `AccessKeyId`,
/// `SecretAccessKey`, `Token` and `Expiration`).
pub fn from_instance_profile(body: &[u8]) -> Result<Held, String> {
    let v = teseladb_json::parse(body).map_err(|_| "the instance profile's answer is no JSON")?;
    let o = v.as_object().ok_or("the instance profile's answer is no object")?;
    let field = |name: &str| {
        o.get(name)
            .and_then(teseladb_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("the instance profile's answer has no {name}"))
    };
    let creds = Credentials::new(
        &field("AccessKeyId")?,
        field("SecretAccessKey")?.as_bytes(),
        Some(&field("Token")?),
    );
    let expires = parse_instant(&field("Expiration")?);
    Ok(Held { creds, expires, source: Source::InstanceProfile })
}

/// The text of the first element `name` of `xml`.
fn xml_text(xml: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&format!("</{name}>"))?;
    Some(xml[start..end].trim().to_owned())
}

/// The credentials of the temporary credentials service's answer to `AssumeRoleWithWebIdentity`.
pub fn from_web_identity(body: &[u8]) -> Result<Held, String> {
    let xml =
        std::str::from_utf8(body).map_err(|_| "the credentials service's answer is no text")?;
    let field = |name: &str| {
        xml_text(xml, name).ok_or_else(|| format!("the credentials service's answer has no {name}"))
    };
    let creds = Credentials::new(
        &field("AccessKeyId")?,
        field("SecretAccessKey")?.as_bytes(),
        Some(&field("SessionToken")?),
    );
    let expires = parse_instant(&field("Expiration")?);
    Ok(Held { creds, expires, source: Source::WebIdentity })
}

/// The query of `AssumeRoleWithWebIdentity` for `role` with the web identity `token`.
pub fn web_identity_query(role: &str, token: &str) -> String {
    let enc = |s: &str| {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect::<String>()
    };
    format!(
        "Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleSessionName=teseladb-archive\
         &RoleArn={}&WebIdentityToken={}",
        enc(role),
        enc(token)
    )
}

/// The most idle connections a shard keeps to one endpoint of the store.
pub const MOST_IDLE_LINKS: usize = 4;
/// How long a shard keeps an idle connection: below the idle limit of the usual object stores, which close a
/// connection quiet for about 20 s.
pub const IDLE_LINK: Duration = Duration::from_secs(15);

/// The endpoint of a connection: its host, port and whether it runs under TLS.
type Endpoint = (String, u16, bool);

/// Idle connections to the store's endpoints, with when each went idle: at most [`MOST_IDLE_LINKS`] per endpoint,
/// none kept past [`IDLE_LINK`]. The time is the caller's (the clock now, or a test's).
struct IdlePool<L> {
    idle: Vec<(Endpoint, L, Instant)>,
}

impl<L> IdlePool<L> {
    const fn new() -> Self {
        Self { idle: Vec::new() }
    }

    /// An idle connection to `endpoint` at `now`, the last kept; those idle for [`IDLE_LINK`] or more are dropped
    /// first.
    fn take(&mut self, endpoint: &Endpoint, now: Instant) -> Option<L> {
        self.idle.retain(|(_, _, at)| now.saturating_duration_since(*at) < IDLE_LINK);
        let at = self.idle.iter().rposition(|(e, _, _)| e == endpoint)?;
        Some(self.idle.remove(at).1)
    }

    /// Keeps `link` to `endpoint`, idle from `now`, unless [`MOST_IDLE_LINKS`] to it are kept already (then it is
    /// dropped, and with it its connection); whether it was kept.
    fn keep(&mut self, endpoint: Endpoint, link: L, now: Instant) -> bool {
        if self.idle.iter().filter(|(e, _, _)| *e == endpoint).count() >= MOST_IDLE_LINKS {
            return false;
        }
        self.idle.push((endpoint, link, now));
        true
    }
}

/// The idle connections of one shard. A connection's socket is registered with the shard's reactor, and dropping it
/// unregisters it there; the pool lives in a thread-local, destroyed when the thread exits, which may be after the
/// thread's reactor is gone (the order of thread-local destructors is not fixed). Then each connection is forgotten
/// instead of dropped: with no reactor its socket cannot be unregistered, and the thread is ending.
struct ShardLinks(IdlePool<teseladb_io::engine::link::Link>);

impl Drop for ShardLinks {
    fn drop(&mut self) {
        if !teseladb::engine::core::reactor::engine_is_ready() {
            for (_, link, _) in self.0.idle.drain(..) {
                std::mem::forget(link);
            }
        }
    }
}

thread_local! {
    /// The connections of this shard to the store's endpoints that answered their last request whole and may carry
    /// another (HTTP/1.1 keep-alive). A connection is a shard's: it is used again only on the shard that opened it.
    static IDLE_LINKS: std::cell::RefCell<ShardLinks> =
        const { std::cell::RefCell::new(ShardLinks(IdlePool::new())) };
}

/// An idle connection of this shard to `endpoint` ([`IdlePool::take`] at the clock now).
fn take_idle(endpoint: &Endpoint) -> Option<teseladb_io::engine::link::Link> {
    IDLE_LINKS.with(|idle| idle.borrow_mut().0.take(endpoint, Instant::now()))
}

/// Keeps `link` to `endpoint` for the next request ([`IdlePool::keep`] at the clock now).
fn keep_idle(endpoint: Endpoint, link: teseladb_io::engine::link::Link) {
    IDLE_LINKS.with(|idle| {
        idle.borrow_mut().0.keep(endpoint, link, Instant::now());
    });
}

/// Whether the request `bytes` may be sent again when a kept connection failed under it: a `GET` or a `HEAD`,
/// which change nothing in the store. Any other request goes on a new connection.
fn idempotent(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GET ") || bytes.starts_with(b"HEAD ")
}

/// Whether the response says the server closes the connection after it (`Connection: close`).
fn closes(r: &Response) -> bool {
    r.header("connection")
        .is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("close")))
}

/// Sends `bytes` on `link` and reads the whole answer, of at most `max_body` bytes (`head`: an answer to a `HEAD`);
/// with whether the connection may carry another request: the answer ended by its framing, nothing came past it,
/// and the server did not say it closes.
async fn ask(
    link: &mut teseladb_io::engine::link::Link,
    bytes: &[u8],
    (head, max_body): (bool, usize),
) -> Result<(Response, bool), String> {
    use crate::outbound::text;
    link.send(bytes).await.map_err(|e| text(&e))?;
    let limits = Limits { max_body, ..Limits::default() };
    let mut reader =
        if head { ResponseReader::for_head(limits) } else { ResponseReader::new(limits) };
    loop {
        let data = link.recv().await.map_err(|e| text(&e))?;
        if data.empty() {
            // Ended by the close of the connection: nothing more goes on it.
            return Ok((reader.finish().map_err(crate::error_debug)?, false));
        }
        if let Some(r) = reader.feed(data.as_slice()).map_err(crate::error_debug)? {
            let keep = reader.leftover() == 0 && !closes(&r);
            return Ok((r, keep));
        }
    }
}

/// Keeps `link` for the next request when it may carry one, else closes it.
async fn settle(endpoint: Endpoint, link: teseladb_io::engine::link::Link, keep: bool) {
    if keep {
        keep_idle(endpoint, link);
    } else {
        link.close().await;
    }
}

/// Sends `bytes` to `url` on an engine connection, under TLS with `tls` for `https`, and reads
/// the whole answer, of at most `max_body` bytes (`head`: an answer to a `HEAD`, without body).
///
/// Connections are kept alive (security review R54, after the stores' pool): a `GET` or a `HEAD` goes on an idle
/// connection of this shard to the same endpoint when there is one, and a connection whose answer ended whole is
/// kept for the next request, up to [`MOST_IDLE_LINKS`] per endpoint and for [`IDLE_LINK`]. A connection that
/// failed, ended its answer by closing, or whose server said `Connection: close` is not kept. A kept connection that
/// fails under a `GET` or a `HEAD` (the server closed it meanwhile) is left, and the request goes once more on a new
/// one; any other request always dials a new connection, so it is never sent twice.
fn exchange(
    url: &Url,
    bytes: Vec<u8>,
    tls: Option<Arc<ClientConfig>>,
    (head, max_body): (bool, usize),
    timeout: Duration,
) -> Result<Response, Transport> {
    let (host, port) = (url.host.clone(), url.port);
    let tls = match url.scheme {
        Scheme::Https => Some(tls.ok_or_else(|| Transport::Tls("no TLS client".into()))?),
        Scheme::Http => None,
    };
    let endpoint: Endpoint = (host.clone(), port, tls.is_some());
    let done = crate::outbound::call(move || {
        crate::outbound::future(async move {
            use crate::outbound::text;
            use teseladb_io::engine::connect::TlsClient;
            use teseladb_io::engine::link::Link;

            if idempotent(&bytes)
                && let Some(mut link) = take_idle(&endpoint)
            {
                // A failure on a kept connection drops it; the request goes once more, on a new one.
                if let Ok((answer, keep)) = ask(&mut link, &bytes, (head, max_body)).await {
                    settle(endpoint, link, keep).await;
                    return Ok(answer);
                }
            }
            let tls = tls.map(|config| TlsClient {
                config,
                server_name: Some(host.clone()),
                resume: None,
            });
            let mut link = Link::dial(&host, port, tls, timeout).await.map_err(|e| text(&e))?;
            let (answer, keep) = ask(&mut link, &bytes, (head, max_body)).await?;
            settle(endpoint, link, keep).await;
            Ok(answer)
        })
    });
    done.map_err(|e| {
        let lower = e.to_ascii_lowercase();
        if lower.contains("timed out") {
            Transport::Timeout
        } else if lower.contains("refused") || lower.contains("resolve") {
            Transport::Refused
        } else if lower.contains("tls") || lower.contains("certificate") {
            Transport::Tls(e)
        } else {
            Transport::Closed
        }
    })
}

/// Syncs the folder that holds `path`, so that a file renamed into it stays after a crash, and the
/// two above it, which the first object of a collection creates (`<cluster>/<collection>/`).
fn sync_folder(path: &str) -> std::io::Result<()> {
    for dir in std::path::Path::new(path).ancestors().skip(1).take(3) {
        if dir.as_os_str().is_empty() {
            break;
        }
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Runs a file action of a `file://` store on the node's file system.
pub fn run_file(action: &FileAction) -> FileResult {
    use std::io::{Read, Seek, SeekFrom, Write};

    let failed = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => FileResult::NotFound,
        _ => FileResult::Failed(e.to_string()),
    };
    let parent = |p: &str| std::path::Path::new(p).parent().map_or(Ok(()), std::fs::create_dir_all);
    let write = |path: &str, temp: &str, bytes: &[&[u8]]| -> std::io::Result<()> {
        parent(path)?;
        parent(temp)?;
        let mut f = std::fs::File::create(temp)?;
        for b in bytes {
            f.write_all(b)?;
        }
        f.sync_all()?;
        std::fs::rename(temp, path)?;
        // The rename is durable only once its folder is: without this a crash after the
        // manifest entry was committed could lose the object it names (FR-061: the entry is
        // proposed only after the object is written and checked).
        sync_folder(path)
    };
    let done = |r: std::io::Result<()>| r.map_or_else(failed, |()| FileResult::Done);
    match action {
        FileAction::Answer(_) => FileResult::Done,
        FileAction::Write { path, temp, bytes } => done(write(path, temp, &[bytes])),
        FileAction::Read { path, range } => {
            let read = || -> std::io::Result<Vec<u8>> {
                let mut f = std::fs::File::open(path)?;
                let Some((start, end)) = range else {
                    let mut all = Vec::new();
                    f.read_to_end(&mut all)?;
                    return Ok(all);
                };
                let len = f.metadata()?.len();
                let end = (*end).min(len);
                let mut out = vec![0; usize::try_from(end.saturating_sub(*start)).unwrap_or(0)];
                f.seek(SeekFrom::Start(*start))?;
                f.read_exact(&mut out)?;
                Ok(out)
            };
            read().map_or_else(failed, FileResult::Bytes)
        }
        FileAction::Stat { path } => {
            std::fs::metadata(path).map_or_else(failed, |m| FileResult::Size(m.len()))
        }
        FileAction::List { root, prefix } => {
            let mut found = Vec::new();
            let mut dirs = vec![std::path::PathBuf::from(root)];
            while let Some(dir) = dirs.pop() {
                let entries = match std::fs::read_dir(&dir) {
                    Ok(e) => e,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return FileResult::Failed(e.to_string()),
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(meta) = entry.metadata() else { continue };
                    if meta.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let rel = path.strip_prefix(root).ok().and_then(|p| p.to_str());
                    if let Some(rel) = rel.filter(|r| r.starts_with(prefix.as_str())) {
                        found.push((rel.to_owned(), meta.len()));
                    }
                }
            }
            FileResult::Entries(found)
        }
        FileAction::Remove { path } => done(std::fs::remove_file(path)),
        FileAction::RemoveAll { path } => done(std::fs::remove_dir_all(path)),
        FileAction::Concat { parts, path, temp, upload } => {
            let bytes: std::io::Result<Vec<Vec<u8>>> = parts.iter().map(std::fs::read).collect();
            let r = bytes.and_then(|b| {
                let slices: Vec<&[u8]> = b.iter().map(Vec::as_slice).collect();
                write(path, temp, &slices)?;
                std::fs::remove_dir_all(upload)
            });
            done(r)
        }
    }
}

/// Seconds since the epoch, from the wall clock.
fn unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The node's credentials for a bucket, renewed when they come close to expiring.
#[derive(Debug)]
pub struct CredentialChain {
    held: Option<Held>,
    tls: Option<Arc<ClientConfig>>,
    get: fn(&str) -> Option<String>,
    imds: String,
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl CredentialChain {
    /// The chain over the process's environment, the instance metadata service and the
    /// temporary credentials service, reached with `tls`.
    #[must_use]
    pub fn new(tls: Option<Arc<ClientConfig>>) -> CredentialChain {
        CredentialChain { held: None, tls, get: process_env, imds: IMDS.to_owned() }
    }

    /// The chain with another environment and metadata service, for the tests.
    #[must_use]
    pub fn with(get: fn(&str) -> Option<String>, imds: &str) -> CredentialChain {
        CredentialChain { held: None, tls: None, get, imds: imds.to_owned() }
    }

    /// The credentials to sign with at `now` (seconds since the epoch), fetched again when there
    /// are none or they are stale.
    ///
    /// # Errors
    ///
    /// [`ObjError::Config`] when no source gives credentials (never retried: the node's log
    /// says which sources it tried, without any credential).
    pub fn current(&mut self, now: i64) -> Result<&Credentials, ObjError> {
        if self.held.as_ref().is_none_or(|h| h.stale(now)) {
            let fresh = self.fetch()?;
            self.held = Some(fresh);
        }
        match &self.held {
            Some(h) => Ok(&h.creds),
            None => Err(no_credentials("none held")),
        }
    }

    /// Where the credentials held came from.
    #[must_use]
    pub fn source(&self) -> Option<Source> {
        self.held.as_ref().map(|h| h.source)
    }

    fn fetch(&self) -> Result<Held, ObjError> {
        if let Some(h) = from_environment(&self.get) {
            return Ok(h);
        }
        let profile = self.instance_profile();
        if let Ok(h) = &profile {
            return Ok(h.clone());
        }
        let web = self.web_identity();
        match (profile, web) {
            (_, Ok(h)) => Ok(h),
            (Err(p), Err(w)) => Err(no_credentials(&format!(
                "environment: no {}; instance profile: {p}; web identity: {w}",
                env::ACCESS_KEY_ID
            ))),
            (Ok(h), Err(_)) => Ok(h),
        }
    }

    fn http(&self, req: &Request, url: &Url) -> Result<Response, String> {
        let bytes = req.encode().map_err(crate::error_debug)?;
        exchange(url, bytes, self.tls.clone(), (false, 1 << 20), CREDENTIALS_TIMEOUT)
            .map_err(|t| format!("{t:?}"))
    }

    /// IMDSv2: a session token, the role's name, then its credentials.
    fn instance_profile(&self) -> Result<Held, String> {
        let base = Url::parse(&self.imds).map_err(|e| format!("{e:?}"))?;
        let authority = base.authority();
        let get = |path: &str, token: Option<&str>| {
            let url = Url::parse(&format!("{}{path}", self.imds)).map_err(|e| format!("{e:?}"))?;
            let mut req = Request::new(if token.is_some() { "GET" } else { "PUT" }, path)
                .header("Host", &authority)
                .header("User-Agent", crate::USER_AGENT);
            req = match token {
                Some(t) => req.header("X-aws-ec2-metadata-token", t),
                None => req.header("X-aws-ec2-metadata-token-ttl-seconds", "21600"),
            };
            let r = self.http(&req, &url)?;
            if r.status != 200 {
                return Err(format!("{path}: status {}", r.status));
            }
            Ok(r.body)
        };
        let token = get("/latest/api/token", None)?;
        let token = String::from_utf8(token).map_err(|_| "the session token is no text")?;
        let roles = get("/latest/meta-data/iam/security-credentials/", Some(&token))?;
        let roles = String::from_utf8(roles).map_err(|_| "the role is no text")?;
        let role = roles.lines().next().filter(|r| !r.is_empty()).ok_or("no role")?;
        let path = format!("/latest/meta-data/iam/security-credentials/{role}");
        from_instance_profile(&get(&path, Some(&token))?)
    }

    /// `AssumeRoleWithWebIdentity` with the token of `AWS_WEB_IDENTITY_TOKEN_FILE`.
    fn web_identity(&self) -> Result<Held, String> {
        let role = (self.get)(env::ROLE_ARN).ok_or_else(|| format!("no {}", env::ROLE_ARN))?;
        let file = (self.get)(env::WEB_IDENTITY_TOKEN_FILE)
            .ok_or_else(|| format!("no {}", env::WEB_IDENTITY_TOKEN_FILE))?;
        let token = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
        let base = match (self.get)(env::REGION) {
            Some(r) => format!("https://sts.{r}.amazonaws.com"),
            None => STS_URL.to_owned(),
        };
        let url = Url::parse(&format!("{base}/")).map_err(|e| format!("{e:?}"))?;
        let body = web_identity_query(&role, token.trim());
        let req = teseladb_http::client::post(
            &url,
            crate::USER_AGENT,
            "application/x-www-form-urlencoded",
            body.as_bytes(),
        );
        let r = self.http(&req, &url)?;
        if r.status != 200 {
            return Err(format!("status {}", r.status));
        }
        from_web_identity(&r.body)
    }
}

fn no_credentials(why: &str) -> ObjError {
    ObjError::Config {
        status: 0,
        code: "NoCredentials".to_owned(),
        message: format!("no credentials for the object store: {why}"),
    }
}

/// A number for a store of a `file://` folder that no other store of the folder takes, on this
/// node or another that shares it: the names of its temporary files and uploads carry it. The
/// keys of a new [`RandomState`](std::collections::hash_map::RandomState) differ per call and per
/// process, so two stores draw the same number with a chance of one in 2^64.
fn folder_writer() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(0_u8)
}

/// The cold tier's store of the node.
#[derive(Debug)]
pub enum ArchiveStore {
    /// A bucket.
    Bucket {
        /// Where.
        loc: S3Location,
        /// The node's TLS client for its endpoint.
        tls: Option<Arc<ClientConfig>>,
        /// The credentials.
        creds: Box<CredentialChain>,
        /// The waits between attempts.
        backoff: Backoff,
    },
    /// A folder of the node's file system.
    Folder(LocalStore),
}

impl ArchiveStore {
    /// The store of `url`: `insecure` admits an endpoint in clear (`--insecure`), `fips` keeps
    /// the TLS to FIPS-approved algorithms (`--tlsFIPSMode`).
    ///
    /// # Errors
    ///
    /// The URL's error, or no certificate authorities on the system for an `https` endpoint.
    pub fn open(url: &str, insecure: bool, fips: bool) -> Result<ArchiveStore, String> {
        match parse_archive_url(url, insecure).map_err(|e| e.to_string())? {
            ArchiveUrl::File { root } => {
                Ok(ArchiveStore::Folder(LocalStore::for_writer(&root, folder_writer())))
            }
            ArchiveUrl::S3(loc) => {
                let tls = match loc.tls() {
                    true => Some(Arc::new(client_config(crate::https::system_trust()?, fips))),
                    false => None,
                };
                Ok(ArchiveStore::bucket(loc, tls, CredentialChain::new(None)))
            }
        }
    }

    /// The store of bucket `loc`, reached with `tls`, signing with `creds`.
    #[must_use]
    pub fn bucket(
        loc: S3Location,
        tls: Option<Arc<ClientConfig>>,
        creds: CredentialChain,
    ) -> ArchiveStore {
        let creds = Box::new(CredentialChain { tls: creds.tls.or_else(|| tls.clone()), ..creds });
        ArchiveStore::Bucket { loc, tls, creds, backoff: Backoff::default() }
    }

    /// The same store with other waits between attempts, for the tests.
    #[must_use]
    pub fn with_backoff(self, b: Backoff) -> ArchiveStore {
        match self {
            ArchiveStore::Bucket { loc, tls, creds, .. } => {
                ArchiveStore::Bucket { loc, tls, creds, backoff: b }
            }
            folder => folder,
        }
    }

    /// Runs `op`, retrying what is worth it until [`OPERATION_DEADLINE`]. From an engine thread
    /// or any thread that is not a shard.
    ///
    /// # Errors
    ///
    /// [`ObjError::Config`] at once for an error a retry would repeat; [`ObjError::Transient`]
    /// once the deadline passes.
    pub fn run(&mut self, op: Op) -> Result<Reply, ObjError> {
        // Counted by kind and result, with its time (025 FR-086, `options-metrics.md`).
        let kind = crate::archive_metrics::op_kind(&op);
        let began = std::time::Instant::now();
        let r = self.run_uncounted(op);
        crate::archive_metrics::note_request(kind, r.is_ok(), began.elapsed());
        r
    }

    fn run_uncounted(&mut self, op: Op) -> Result<Reply, ObjError> {
        match self {
            ArchiveStore::Folder(store) => {
                let action = store.action(&op)?;
                let result = run_file(&action);
                // A folder that is not there (a mount gone, a store moved away) is a store that
                // does not answer, retryable; a missing object in a folder that is there is lost.
                if matches!(result, FileResult::NotFound)
                    && !std::path::Path::new(store.root()).is_dir()
                {
                    return Err(ObjError::Transient(format!(
                        "the store's folder {} is not there",
                        store.root()
                    )));
                }
                match action {
                    FileAction::Answer(reply) => Ok(reply),
                    _ => store.reply(&op, result),
                }
            }
            ArchiveStore::Bucket { loc, tls, creds, backoff } => {
                run_call(loc, tls.as_ref(), creds, *backoff, op)
            }
        }
    }
}

/// The TLS client of the store's endpoint.
fn client_config(trust: Trust, fips: bool) -> ClientConfig {
    let mut config = ClientConfig::new(trust);
    config.min_version = teseladb_tls::Version::Tls12;
    if fips { config.fips() } else { config }
}

/// Runs `op` on bucket `loc` as a [`Call`].
fn run_call(
    loc: &S3Location,
    tls: Option<&Arc<ClientConfig>>,
    creds: &mut CredentialChain,
    backoff: Backoff,
    op: Op,
) -> Result<Reply, ObjError> {
    let began = Instant::now();
    let ms = |at: Instant| u64::try_from(at.duration_since(began).as_millis()).unwrap_or(u64::MAX);
    let deadline = u64::try_from(OPERATION_DEADLINE.as_millis()).unwrap_or(u64::MAX);
    let head = matches!(op, Op::Head { .. });
    let mut call = Call::new(op, backoff, Some(deadline));
    loop {
        let now = unix_secs();
        let signer = creds.current(now)?.clone();
        // A word that differs between nodes that fail together: the clock's nanoseconds.
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::from(d.subsec_nanos()));
        match call.next(loc, &signer, ms(Instant::now()), now, jitter) {
            Step::Send(req) => {
                let answer = req.encode().map_err(|e| ObjError::Transient(format!("{e:?}")));
                let answer = answer.map(|bytes| {
                    exchange(
                        &loc.endpoint,
                        bytes,
                        tls.cloned(),
                        (head, MAX_ANSWER_BYTES),
                        STEP_TIMEOUT,
                    )
                })?;
                call.answered(answer, ms(Instant::now()));
            }
            Step::Wait { until } => {
                let wait = Duration::from_millis(until.saturating_sub(ms(Instant::now())));
                if teseladb_io::engine::wait::in_engine_thread() {
                    teseladb_io::engine::wait::sleep(wait);
                } else {
                    std::thread::sleep(wait);
                }
            }
            Step::Done(reply) => return Ok(reply),
            Step::Failed(e) => return Err(e),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn none(_: &str) -> Option<String> {
        None
    }

    fn keys(name: &str) -> Option<String> {
        match name {
            env::ACCESS_KEY_ID => Some("AKIDEXAMPLE".into()),
            env::SECRET_ACCESS_KEY => Some("wJalrXUtnFEMI".into()),
            _ => None,
        }
    }

    #[test]
    fn credentials_of_the_environment_come_first_and_never_expire() {
        let held = from_environment(&keys).unwrap();
        assert_eq!(
            (held.source, held.expires, held.creds.key_id()),
            (Source::Environment, None, "AKIDEXAMPLE")
        );
        assert!(!held.stale(i64::MAX));
        assert!(from_environment(&none).is_none());
        let mut chain = CredentialChain::with(keys, "http://127.0.0.1:1");
        assert_eq!(chain.current(0).unwrap().key_id(), "AKIDEXAMPLE");
        assert_eq!(chain.source(), Some(Source::Environment));
    }

    #[test]
    fn no_credential_shows_in_what_the_node_prints() {
        let held = from_environment(&keys).unwrap();
        let shown = format!("{held:?}");
        assert!(shown.contains("AKIDEXAMPLE") && !shown.contains("wJalrXUtnFEMI"), "{shown}");
        let p = br#"{"AccessKeyId":"ASIA1","SecretAccessKey":"s3cr3t","Token":"t0k3n","Expiration":"2026-11-30T12:00:00Z"}"#;
        let shown = format!("{:?}", from_instance_profile(p).unwrap());
        assert!(!shown.contains("s3cr3t") && !shown.contains("t0k3n"), "{shown}");
    }

    #[test]
    fn instants_of_the_credentials_services_are_read() {
        assert_eq!(parse_instant("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_instant("2026-11-30T12:00:00Z"), Some(1_796_040_000));
        assert_eq!(parse_instant("2026-11-30T12:00:00.123Z"), Some(1_796_040_000));
        assert_eq!(parse_instant("2026-13-30T12:00:00Z"), None);
        assert_eq!(parse_instant("yesterday"), None);
    }

    #[test]
    fn temporary_credentials_are_renewed_five_minutes_before_they_expire() {
        let p = br#"{"Code":"Success","AccessKeyId":"ASIA1","SecretAccessKey":"s","Token":"t","Expiration":"2026-11-30T12:00:00Z"}"#;
        let held = from_instance_profile(p).unwrap();
        let at = 1_796_040_000;
        assert_eq!(held.source, Source::InstanceProfile);
        assert!(!held.stale(at - RENEW_BEFORE_SECS - 1));
        assert!(held.stale(at - RENEW_BEFORE_SECS));
        assert!(from_instance_profile(b"{}").is_err());
        assert!(from_instance_profile(b"not json").is_err());
        let xml = b"<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult>\
            <Credentials><AccessKeyId>ASIA2</AccessKeyId><SecretAccessKey>x</SecretAccessKey>\
            <SessionToken>y</SessionToken><Expiration>2026-11-30T12:00:00Z</Expiration>\
            </Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>";
        let held = from_web_identity(xml).unwrap();
        assert_eq!(
            (held.creds.key_id(), held.expires, held.source),
            ("ASIA2", Some(at), Source::WebIdentity)
        );
        assert!(from_web_identity(b"<Error/>").is_err());
        let q = web_identity_query("arn:aws:iam::1:role/a b", "tok/en");
        assert!(q.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A1%3Arole%2Fa%20b"), "{q}");
        assert!(q.contains("WebIdentityToken=tok%2Fen"), "{q}");
    }

    /// A server that answers each connection with the next of `answers`, and the requests it got.
    fn server(answers: Vec<Vec<u8>>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for a in answers {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = vec![0; 1 << 16];
                let n = s.read(&mut buf).unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(&a).unwrap();
            }
            seen
        });
        (port, t)
    }

    #[test]
    fn the_instance_profile_gives_credentials_through_a_session_token() {
        let _engine = crate::outbound::test_engine::scoped();
        let body = br#"{"AccessKeyId":"ASIA9","SecretAccessKey":"s","Token":"t","Expiration":"2026-11-30T12:00:00Z"}"#;
        let ok = |b: &[u8]| {
            let mut a =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", b.len()).into_bytes();
            a.extend_from_slice(b);
            a
        };
        let (port, t) = server(vec![ok(b"session"), ok(b"role-a\n"), ok(body)]);
        let mut chain = CredentialChain::with(none, &format!("http://127.0.0.1:{port}"));
        assert_eq!(chain.current(0).unwrap().key_id(), "ASIA9");
        assert_eq!(chain.source(), Some(Source::InstanceProfile));
        let seen = t.join().unwrap();
        assert!(seen[0].starts_with("PUT /latest/api/token"), "{}", seen[0]);
        assert!(seen[1].contains("X-aws-ec2-metadata-token: session"), "{}", seen[1]);
        assert!(seen[2].starts_with("GET /latest/meta-data/iam/security-credentials/role-a"));
    }

    #[test]
    fn without_any_source_the_store_fails_with_an_error_of_configuration() {
        let _engine = crate::outbound::test_engine::scoped();
        let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut chain = CredentialChain::with(none, &format!("http://127.0.0.1:{dead}"));
        let e = chain.current(0).unwrap_err();
        assert!(matches!(&e, ObjError::Config { code, .. } if code == "NoCredentials"), "{e:?}");
    }

    fn bucket(port: u16) -> ArchiveStore {
        let ArchiveUrl::S3(loc) = parse_archive_url(
            &format!("s3://bkt/pre?region=eu-west-1&endpoint=http://127.0.0.1:{port}"),
            true,
        )
        .unwrap() else {
            panic!("an s3 URL")
        };
        ArchiveStore::bucket(loc, None, CredentialChain::with(keys, "http://127.0.0.1:1"))
            .with_backoff(Backoff { first_ms: 1, max_ms: 4 })
    }

    #[test]
    fn a_bucket_is_written_and_read_by_signed_requests_retrying_what_is_worth_it() {
        let _engine = crate::outbound::test_engine::scoped();
        let busy = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n".to_vec();
        let stored = b"HTTP/1.1 200 OK\r\nETag: \"e1\"\r\nContent-Length: 0\r\n\r\n".to_vec();
        let read = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\n\r\nabc".to_vec();
        let (port, t) = server(vec![busy, stored, read]);
        let mut store = bucket(port);
        let put = Op::Put { key: "a".into(), body: b"abcdef".to_vec() };
        assert_eq!(store.run(put).unwrap(), Reply::Stored { etag: "\"e1\"".into() });
        let get = Op::Get { key: "a".into(), range: Some((0, 3)) };
        assert_eq!(store.run(get).unwrap(), Reply::Bytes(b"abc".to_vec()));
        let seen = t.join().unwrap();
        assert!(seen[0].starts_with("PUT /bkt/pre/a"), "{}", seen[0]);
        assert!(seen[1].contains("Credential=AKIDEXAMPLE/"), "{}", seen[1]);
        assert!(!seen.iter().any(|s| s.contains("wJalrXUtnFEMI")), "the secret never travels");
        assert!(seen[2].to_ascii_lowercase().contains("range: bytes=0-2"), "{}", seen[2]);
    }

    /// A server that answers every request with `answer`, closing each connection after `per_connection` requests
    /// (silently, unless `answer` says `Connection: close`); the connections it accepted so far.
    fn keep_alive_server(
        answer: Vec<u8>,
        per_connection: usize,
    ) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&accepted);
        std::thread::spawn(move || {
            for stream in l.incoming() {
                let Ok(mut s) = stream else { return };
                counted.fetch_add(1, Ordering::SeqCst);
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut chunk = vec![0; 1 << 16];
                    let mut served = 0;
                    while served < per_connection {
                        let Ok(n) = s.read(&mut chunk) else { return };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        // One request at a time, without a body: its head ends it.
                        while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            buf.drain(..end + 4);
                            if s.write_all(&answer).is_err() {
                                return;
                            }
                            served += 1;
                        }
                    }
                });
            }
        });
        (port, accepted)
    }

    fn accepted(count: &std::sync::atomic::AtomicUsize) -> usize {
        count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Security review R54: a shard keeps at most four idle connections per endpoint, each for less than 15 s, read
    /// with a clock the test moves.
    #[test]
    fn the_idle_connections_of_an_endpoint_are_four_at_most_and_last_under_fifteen_seconds() {
        let mut pool: IdlePool<u32> = IdlePool::new();
        let a: Endpoint = ("a.example".into(), 443, true);
        let b: Endpoint = ("b.example".into(), 443, true);
        let t0 = Instant::now();

        let kept: Vec<bool> = (0..6).map(|i| pool.keep(a.clone(), i, t0)).collect();
        assert_eq!(kept, [true, true, true, true, false, false], "four to one endpoint");
        assert!(pool.keep(b.clone(), 99, t0), "another endpoint has its own four");
        assert!(
            !pool.keep(a.clone(), 7, t0 + Duration::from_secs(1)),
            "still four, a second later"
        );

        // The last kept goes first; another endpoint's is never taken for it.
        assert_eq!(pool.take(&a, t0), Some(3));
        assert_eq!(pool.take(&b, t0), Some(99));
        assert_eq!(pool.take(&b, t0), None);
        // Room again once one was taken.
        assert!(pool.keep(a.clone(), 8, t0 + Duration::from_secs(10)));

        // Just under 15 s idle: still taken.
        let almost = t0 + IDLE_LINK - Duration::from_millis(1);
        assert_eq!(pool.take(&a, almost), Some(8));
        // At 15 s the ones idle since t0 are gone; the one idle since t0 + 10 s would stay, but was taken.
        assert_eq!(pool.take(&a, t0 + IDLE_LINK), None);
        assert!(pool.idle.is_empty(), "expired connections are dropped, not kept");
        assert_eq!(MOST_IDLE_LINKS, 4);
        assert_eq!(IDLE_LINK, Duration::from_secs(15));
    }

    /// Security review R54: the ranged reads of a pooled store go on one connection kept alive, not one each.
    #[test]
    fn ranged_reads_reuse_one_kept_connection() {
        let _engine = crate::outbound::test_engine::scoped();
        let read = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\n\r\nabc".to_vec();
        let (port, count) = keep_alive_server(read, usize::MAX);
        let mut store = bucket(port);
        for _ in 0..5 {
            let get = Op::Get { key: "a".into(), range: Some((0, 3)) };
            assert_eq!(store.run(get).unwrap(), Reply::Bytes(b"abc".to_vec()));
        }
        assert_eq!(accepted(&count), 1, "five reads on one connection");
    }

    /// A server that says `Connection: close` after each answer gets a new connection for each request, and no
    /// request fails for it.
    #[test]
    fn a_server_that_closes_after_each_answer_gets_a_connection_per_request() {
        let _engine = crate::outbound::test_engine::scoped();
        let read =
            b"HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: 3\r\n\r\nabc"
                .to_vec();
        let (port, count) = keep_alive_server(read, 1);
        let mut store = bucket(port);
        for _ in 0..3 {
            let get = Op::Get { key: "a".into(), range: Some((0, 3)) };
            assert_eq!(store.run(get).unwrap(), Reply::Bytes(b"abc".to_vec()));
        }
        assert_eq!(accepted(&count), 3);
    }

    /// A kept connection the server closed meanwhile (stale) fails under the next `GET`, which goes once more on a
    /// new connection and reads; a `PUT` never goes on a kept connection, so it is never sent twice.
    #[test]
    fn a_get_on_a_stale_kept_connection_goes_again_on_a_new_one() {
        let _engine = crate::outbound::test_engine::scoped();
        let read = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\n\r\nabc".to_vec();
        // Each connection answers once and closes without a word: the client keeps it, stale.
        let (port, count) = keep_alive_server(read, 1);
        let mut store = bucket(port);
        let get = || Op::Get { key: "a".into(), range: Some((0, 3)) };
        assert_eq!(store.run(get()).unwrap(), Reply::Bytes(b"abc".to_vec()));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(store.run(get()).unwrap(), Reply::Bytes(b"abc".to_vec()));
        assert_eq!(accepted(&count), 2, "the stale connection was left for a new one");
        assert!(idempotent(b"GET /bkt/a HTTP/1.1\r\n") && idempotent(b"HEAD /bkt/a HTTP/1.1\r\n"));
        assert!(!idempotent(b"PUT /bkt/a HTTP/1.1\r\n") && !idempotent(b"POST /x HTTP/1.1\r\n"));
    }

    #[test]
    fn a_forbidden_answer_is_not_retried() {
        let _engine = crate::outbound::test_engine::scoped();
        let body = "<Error><Code>AccessDenied</Code><Message>no</Message></Error>";
        let denied =
            format!("HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let (port, t) = server(vec![denied.into_bytes()]);
        let mut store = bucket(port);
        let e = store.run(Op::Head { key: "a".into() }).unwrap_err();
        assert!(matches!(&e, ObjError::Config { status: 403, .. }), "{e:?}");
        assert_eq!(t.join().unwrap().len(), 1);
    }

    #[test]
    fn a_folder_store_writes_reads_lists_and_deletes_objects() {
        let dir = std::env::temp_dir().join(format!("teseladb-objstore-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = format!("file://{}", dir.display());
        let mut store = ArchiveStore::open(&url, false, false).unwrap();
        let put = Op::Put { key: "c/1/a.parquet".into(), body: b"0123456789".to_vec() };
        assert!(matches!(store.run(put).unwrap(), Reply::Stored { .. }));
        let get = Op::Get { key: "c/1/a.parquet".into(), range: Some((2, 5)) };
        assert_eq!(store.run(get).unwrap(), Reply::Bytes(b"234".to_vec()));
        let missing = Op::Get { key: "c/1/b.parquet".into(), range: None };
        assert_eq!(store.run(missing).unwrap(), Reply::Missing);
        let size = store.run(Op::Head { key: "c/1/a.parquet".into() }).unwrap();
        assert!(matches!(size, Reply::Head { size: 10, .. }));
        // An upload in parts.
        let id = match store.run(Op::CreateUpload { key: "c/1/m.parquet".into() }).unwrap() {
            Reply::Upload { upload_id } => upload_id,
            other => panic!("{other:?}"),
        };
        let mut parts = Vec::new();
        for (n, body) in [(1, b"ab".to_vec()), (2, b"cd".to_vec())] {
            let op = Op::UploadPart {
                key: "c/1/m.parquet".into(),
                upload_id: id.clone(),
                part: n,
                body,
            };
            let Reply::Part { etag } = store.run(op).unwrap() else { panic!("a part") };
            parts.push((n, etag));
        }
        let done = Op::CompleteUpload { key: "c/1/m.parquet".into(), upload_id: id, parts };
        assert!(matches!(store.run(done).unwrap(), Reply::Stored { .. }));
        let whole = Op::Get { key: "c/1/m.parquet".into(), range: None };
        assert_eq!(store.run(whole).unwrap(), Reply::Bytes(b"abcd".to_vec()));
        let listed = store.run(Op::List { prefix: "c/1/".into(), after: None }).unwrap();
        let Reply::Listing { objects, .. } = listed else { panic!("a listing") };
        let names: Vec<&str> = objects.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["c/1/a.parquet", "c/1/m.parquet"]);
        assert_eq!(store.run(Op::Delete { key: "c/1/a.parquet".into() }).unwrap(), Reply::Deleted);
        assert_eq!(store.run(Op::Delete { key: "c/1/a.parquet".into() }).unwrap(), Reply::Deleted);
        let e = store.run(Op::Get { key: "../x".into(), range: None }).unwrap_err();
        assert!(matches!(e, ObjError::Config { .. }), "{e:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drivers' battery, 1-12-2026: the nodes of a cluster share the folder of a `file://`
    /// archive, and stores that counted their temporary files alike moved each other's bytes into
    /// their objects. Two stores of one folder, as two nodes (or two stores of one node) open it,
    /// write under names of their own.
    #[test]
    fn two_stores_of_one_folder_write_their_files_under_different_names() {
        let open = || match ArchiveStore::open("file:///archive", false, false).unwrap() {
            ArchiveStore::Folder(store) => store,
            ArchiveStore::Bucket { .. } => panic!("a folder"),
        };
        let put = Op::Put { key: "c/1/a.parquet".into(), body: vec![1] };
        let temp = |mut store: LocalStore| match store.action(&put) {
            Ok(FileAction::Write { temp, .. }) => temp,
            other => panic!("{other:?}"),
        };
        assert_ne!(temp(open()), temp(open()));
    }

    #[test]
    fn an_archive_url_in_clear_needs_insecure() {
        assert!(
            ArchiveStore::open("s3://bkt/p?region=r&endpoint=http://127.0.0.1:9", false, false)
                .unwrap_err()
                .contains("--insecure")
        );
        assert!(
            ArchiveStore::open("s3://bkt/p?region=r&endpoint=http://127.0.0.1:9", true, false)
                .is_ok()
        );
        assert!(ArchiveStore::open("ftp://x", true, false).is_err());
    }
}
