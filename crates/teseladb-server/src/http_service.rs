//! What the HTTP port of a node answers (019, 036 FR-013): `/healthz` without credentials (FR-028), the statements and the
//! cursors of `/v1`, MCP in `/mcp`, and a `404` problem for a path it does not serve. Whoever asks is a role of SQL, by the
//! rules of the port of SQL.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use teseladb_auth::audit_param::{Transport, http_request};
use teseladb_auth::bearer::{self, Bearer};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_http::sse::{EVENT_STREAM, Event, HEARTBEAT};
use teseladb_io::engine::answer::{self, RecvTimeoutError};
use teseladb_io::engine::wait;
use teseladb_json::{Object, Value};
use teseladb_mcp::oauth_metadata;
use teseladb_mcp::server::{Call, Options, PROGRESS_TOKEN, SESSION_HEADER, Server};
use teseladb_rest::api::{Answer, handle, header};
use teseladb_rest::routes::{BASE, find};
use teseladb_rest::sql::ArrowRows;

use crate::cluster_parameters::http::{HttpOptions, McpOptions, http_options, mcp_options};
use crate::http_listener::{self, Caller, HttpService, Pieces, Reply};
use crate::late_answers::LateAnswers;
use crate::log::{Level, defer_failure};
use crate::node_handle::NodeHandle;
use crate::oidc_client::Oidc;
use crate::rest_executor::{
    Attempts, Credential, Door, Forwarded, NodeExecutor, audit_refused, encode_response,
};

/// The path a load balancer asks whether the node answers.
pub const HEALTHZ: &str = "/healthz";
/// The path of MCP's Streamable HTTP transport.
pub const MCP: &str = "/mcp";
/// The `route` of the audit event of a request no route takes.
const UNROUTED: &str = "-";
/// How long a stream says nothing before it says that it is still there.
const HEARTBEAT_AFTER: Duration = Duration::from_secs(10);
/// How often the stream of an MCP session looks whether its client left.
const STREAM_POLL: Duration = Duration::from_secs(1);
/// How often the stream of a call with progress looks whether its client left.
const PROGRESS_POLL: Duration = Duration::from_millis(200);

/// The HTTP service of a node.
pub struct NodeHttp {
    handle: NodeHandle,
    /// Requests need a credential (a node started without `--insecure`).
    auth: bool,
    /// The failed attempts to come in.
    attempts: Attempts,
    /// The sessions of MCP on this node.
    mcp: Arc<Server>,
    /// The identity providers, which the metadata of `/mcp` names.
    oidc: Option<Arc<Oidc>>,
    /// The `host:port` clients reach the port by, once the port listens (FR-027).
    advertised: OnceLock<String>,
    /// The requests of other nodes that take long.
    late: LateAnswers,
}

/// The path of a request, without its query.
fn path_of(request: &Request) -> &str {
    request.target.split('?').next().unwrap_or_default()
}

/// The fields of a stream of events.
fn of_events() -> Vec<(String, String)> {
    vec![
        ("Content-Type".to_owned(), EVENT_STREAM.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ]
}

impl NodeHttp {
    /// The service of the node of `handle`; with `auth`, each request says who sends it.
    #[must_use]
    pub fn new(handle: NodeHandle, auth: bool) -> NodeHttp {
        let mcp = Arc::new(Server::new(handle.node.0));
        NodeHttp {
            handle,
            auth,
            attempts: Attempts::default(),
            mcp,
            oidc: None,
            advertised: OnceLock::new(),
            late: LateAnswers::default(),
        }
    }

    /// The service with the identity providers of the node.
    #[must_use]
    pub fn with_auth(self, oidc: Option<Arc<Oidc>>) -> NodeHttp {
        NodeHttp { oidc, ..self }
    }

    /// Sets the `host:port` clients reach the port by, of which `/mcp`'s resource URI is made
    /// while `mcpOptions.resourceUri` is not set (FR-027); only the first call counts.
    pub fn advertise(&self, authority: String) {
        let _ = self.advertised.set(authority);
    }

    /// `httpOptions` and `mcpOptions` as this node has them now; their defaults before there is a cluster.
    fn parameters(&self) -> (HttpOptions, McpOptions) {
        let settings = self.handle.routes.settings().unwrap_or_default();
        (http_options(&settings), mcp_options(&settings))
    }

    fn door(&self) -> Door<'_> {
        Door { handle: &self.handle, attempts: &self.attempts, auth: self.auth }
    }

    /// The URI of `/mcp` as tokens for MCP name it (RFC 8707): `mcpOptions.resourceUri`, or the
    /// one at the address the port is reached by, from the node's configuration. Never the
    /// request's `Host`, which the client chooses: a token the provider issued for another
    /// resource would pass by naming that resource's host. `None` when the node does not know it.
    fn resource(&self) -> Option<String> {
        if let Some(fixed) = self.parameters().1.resource_uri {
            return Some(fixed);
        }
        let authority = self.advertised.get()?;
        let scheme = if self.auth { "https" } else { "http" };
        Some(oauth_metadata::resource_uri(scheme, authority))
    }

    /// The metadata of the protected resource `/mcp` (RFC 9728, FR-027), public.
    fn oauth_metadata(&self) -> Response {
        let Some(resource) = self.resource() else { return unknown_resource(404) };
        let providers = self.oidc.as_ref().map(|o| o.providers.0.as_slice()).unwrap_or_default();
        let issuers: Vec<String> = providers.iter().map(|p| p.issuer.clone()).collect();
        let mut scopes: Vec<String> = providers.iter().flat_map(|p| p.scopes.clone()).collect();
        scopes.sort();
        scopes.dedup();
        let body = oauth_metadata::document(&resource, &issuers, &scopes).into_bytes();
        let headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
        Response { status: 200, headers, body }
    }

    /// The options of MCP's calls now, from `mcpOptions`.
    fn mcp_options(&self) -> Options {
        let m = self.parameters().1;
        Options {
            limits: teseladb_mcp::calls::Limits {
                max_rows: m.max_rows,
                max_bytes: m.max_bytes,
                max_time_ms: m.max_time_ms,
            },
        }
    }

    /// Whoever sends a request of `/mcp` (FR-015, FR-027): a token must be issued for `resource`, and without one the node
    /// takes no token, with a `401` that says how to fix it. A `401` names the metadata of the resource in
    /// `WWW-Authenticate`.
    fn mcp_enter(
        &self,
        request: &Request,
        who: &Credential,
        resource: Option<String>,
        given_up: &Arc<AtomicBool>,
    ) -> Result<NodeExecutor, Response> {
        let token = header(request, "Authorization")
            .is_some_and(|v| matches!(bearer::parse(v), Ok(Bearer::Jwt(_))));
        if resource.is_none() && self.auth && token {
            return Err(unknown_resource(401));
        }
        let entered = self.door().enter(request, who, resource.clone(), given_up);
        entered.map_err(|r| match &resource {
            Some(resource) => with_metadata(resource, r),
            None => r,
        })
    }

    /// The answer of `/mcp` to `request` of `who` (019 FR-020), whose tokens name `resource`. With `audit`, the request goes
    /// to the audit log (a forwarded one went on the node the client reached).
    fn mcp(
        &self,
        request: &Request,
        who: &Credential,
        audit: bool,
        resource: Option<String>,
        given_up: &Arc<AtomicBool>,
    ) -> Response {
        match self.mcp_enter(request, who, resource, given_up) {
            Ok(mut exec) => {
                let options = self.mcp_options();
                let answer = run_mcp(&self.mcp, &mut exec, request, (options, given_up), None);
                if audit {
                    exec.audit(of_mcp(request, answer.status), answer.status);
                }
                answer
            }
            Err(r) => {
                if audit {
                    audit_refused(&self.handle, who, of_mcp(request, r.status), r.status);
                }
                r
            }
        }
    }

    /// A `tools/call` with a `progressToken` that accepts an event stream (FR-026): the stream
    /// opens at once, and each `notifications/progress` goes in it as its batch is read, before
    /// the result. The call runs in an engine thread of its own on the request's shard (023
    /// FR-019), which also writes the audit event; the stream's pieces wait for it on the
    /// engine's answer channel.
    fn mcp_progress(
        &self,
        request: &Request,
        who: &Credential,
        given_up: &Arc<AtomicBool>,
    ) -> Reply {
        let mut exec = match self.mcp_enter(request, who, self.resource(), given_up) {
            Ok(exec) => exec,
            Err(r) => {
                audit_refused(&self.handle, who, of_mcp(request, r.status), r.status);
                return Reply::Whole(r);
            }
        };
        let (tx, rx) = answer::channel::<Vec<u8>>();
        let (mcp, options, request) = (self.mcp.clone(), self.mcp_options(), request.clone());
        let stop = given_up.clone();
        crate::engine_jobs::spawn_or_run(move || {
            let notes = tx.clone();
            let mut send = |note: Value| {
                let data = teseladb_json::to_string(&note).unwrap_or_default();
                // The client may have left.
                let _ = notes.send(Event::data(data).encode());
            };
            let r = run_mcp(&mcp, &mut exec, &request, (options, &stop), Some(&mut send));
            let streamed = r.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("Content-Type") && v.starts_with(EVENT_STREAM)
            });
            let last = if streamed {
                r.body.clone()
            } else {
                Event::data(String::from_utf8_lossy(&r.body)).encode()
            };
            let _ = tx.send(last);
            exec.audit(of_mcp(&request, r.status), r.status);
        });
        let pieces: Pieces = Box::new(move |cancelled: &AtomicBool| {
            loop {
                match rx.recv_timeout(PROGRESS_POLL) {
                    Ok(piece) => return Some(piece),
                    Err(RecvTimeoutError::Timeout) if !cancelled.load(Ordering::Relaxed) => {}
                    Err(_) => return None,
                }
            }
        });
        Reply::Stream { status: 200, headers: of_events(), pieces }
    }

    /// `GET /mcp` of a session (revisions with `initialize`): the stream of the server (FR-023), which any node serves.
    fn mcp_stream(&self, request: &Request, who: &Credential, given_up: &Arc<AtomicBool>) -> Reply {
        match self.mcp_enter(request, who, self.resource(), given_up) {
            Ok(_) => Reply::Stream { status: 200, headers: of_events(), pieces: quiet_stream() },
            Err(r) => Reply::Whole(r),
        }
    }

    /// The answer of `/v1` to `request` of `who`. With `audit`, the request goes to the audit log (019 FR-018).
    fn rest(
        &self,
        request: &Request,
        who: &Credential,
        audit: bool,
        given_up: &Arc<AtomicBool>,
    ) -> Reply {
        let door = self.door();
        let mut exec = match door.enter(request, who, None, given_up) {
            Ok(exec) => exec,
            Err(r) => {
                if audit {
                    audit_refused(&self.handle, who, of_rest(request, r.status), r.status);
                }
                return Reply::Whole(r);
            }
        };
        let answer = match handle(request, &mut exec) {
            Answer::Whole(r) => Answer::Whole(door.leave(&exec, r)),
            rows @ Answer::Rows(..) => rows,
        };
        if audit {
            exec.audit(of_rest(request, answer.status()), answer.status());
        }
        match answer {
            Answer::Whole(r) => Reply::Whole(r),
            Answer::Rows(head, rows) => Reply::Stream {
                status: head.status,
                headers: head.headers,
                pieces: arrow_pieces(exec, *rows),
            },
        }
    }

    /// The answer, encoded, to a request another node forwarded ([`Forwarded`]); an empty
    /// answer when it does not read.
    #[must_use]
    pub fn answer_forwarded(self: &Arc<Self>, body: &[u8]) -> Vec<u8> {
        let Ok(Forwarded { who, request, resource }) = Forwarded::decode(body) else {
            return Vec::new();
        };
        let service = self.clone();
        self.late.answer(&request, encode_response, move |request, given_up| {
            if path_of(request) == MCP {
                let resource = resource.or_else(|| service.resource());
                return encode_response(&service.mcp(request, &who, false, resource, given_up));
            }
            // Only the requests about a cursor go to another node, and their answers are whole.
            match service.rest(request, &who, false, given_up) {
                Reply::Whole(r) => encode_response(&r),
                Reply::Stream { .. } => encode_response(&Response::problem(500)),
            }
        })
    }
}

/// Why `/mcp` takes no token on a node that does not know its URI.
const UNKNOWN_RESOURCE: &str = "this node does not know the URI clients reach /mcp by, so it \
     takes no OIDC access token there: set mcpOptions.resourceUri with setClusterParameter";

/// The answer of `/mcp` (`401`) or of its metadata (`404`) while the node does not know the
/// resource's URI (FR-027): a problem that says how to set it.
fn unknown_resource(status: u16) -> Response {
    let mut r = Response::problem(status);
    let mut problem = Object::new();
    problem.insert("type", "about:blank");
    problem.insert("title", if status == 401 { "Unauthorized" } else { "Not Found" });
    problem.insert("status", i64::from(status));
    problem.insert("detail", UNKNOWN_RESOURCE);
    r.body = teseladb_json::to_string(&Value::Object(problem)).unwrap_or_default().into_bytes();
    if status == 401 {
        let challenge =
            format!("{}, error_description=\"{UNKNOWN_RESOURCE}\"", bearer::challenge(true, None));
        r.headers.push(("WWW-Authenticate".to_owned(), challenge));
    }
    r
}

/// A `401` of `/mcp` with the URL of the metadata of `resource` in `WWW-Authenticate`
/// (RFC 9728, 5.1). A resource always has a scheme (`mcpOptions.resourceUri` takes only `http` and `https` URIs, and the
/// node's own has one), so its metadata always has a URL.
fn with_metadata(resource: &str, mut r: Response) -> Response {
    let url = oauth_metadata::metadata_url(resource).unwrap_or_default();
    for (k, v) in &mut r.headers {
        if k.eq_ignore_ascii_case("WWW-Authenticate") {
            let invalid = v.contains("invalid_token");
            *v = bearer::challenge(invalid, Some(&url));
        }
    }
    r
}

/// The server's stream of an MCP session (`GET /mcp`, 019 FR-023): the tools never change, so it only has the comment that
/// keeps it open, after [`HEARTBEAT_AFTER`] without anything.
fn quiet_stream() -> Pieces {
    let mut last = Instant::now();
    Box::new(move |cancelled: &AtomicBool| {
        while !cancelled.load(Ordering::Relaxed) {
            wait::sleep(STREAM_POLL);
            if last.elapsed() >= HEARTBEAT_AFTER {
                last = Instant::now();
                return Some(HEARTBEAT.to_vec());
            }
        }
        None
    })
}

/// The rows of a statement in Arrow, each batch read when the one before went. One that fails ends the answer without its
/// mark of the end, which a client reads as a stream cut short; the log says with which code, never with what values. The
/// cursor of a client that left ends with its statement.
fn arrow_pieces(mut exec: NodeExecutor, mut rows: ArrowRows) -> Pieces {
    Box::new(move |cancelled: &AtomicBool| {
        if cancelled.load(Ordering::Relaxed) {
            rows.leave(&mut exec);
            return None;
        }
        match rows.next(&mut exec) {
            Ok(piece) => piece,
            Err(e) => {
                let what = "A statement of the HTTP port failed after its first rows";
                defer_failure(Level::Warn, what, &e.code.name);
                None
            }
        }
    })
}

/// The JSON-RPC method of an MCP request (`batch` for a batch, `-` for a body that is not one)
/// and, for `tools/call`, the tool's name: what the audit log records of it (019 FR-018).
fn mcp_call(request: &Request) -> (String, Option<String>) {
    let Ok(call) = teseladb_json::parse(&request.body) else { return (UNROUTED.to_owned(), None) };
    if matches!(call, Value::Array(_)) {
        return ("batch".to_owned(), None);
    }
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let method = text(call.get("method")).unwrap_or_else(|| UNROUTED.to_owned());
    let named = call.get("params").filter(|_| method == "tools/call");
    let tool = named.and_then(|params| text(params.get("name")));
    (method, tool)
}

/// What the audit says of a request of `/mcp` (FR-018).
fn of_mcp(request: &Request, status: u16) -> teseladb_bson::Document {
    let (route, tool) = mcp_call(request);
    http_request(Transport::Mcp, &request.method, &route, tool.as_deref(), status, None)
}

/// What the audit says of a request of `/v1` (019 FR-018).
fn of_rest(request: &Request, status: u16) -> teseladb_bson::Document {
    let route = match find(&request.method, path_of(request)) {
        Ok((r, _)) => format!("{BASE}{}", r.path),
        Err(_) => UNROUTED.to_owned(),
    };
    http_request(Transport::Rest, &request.method, &route, None, status, None)
}

/// `request` on `/mcp` as the role of `exec`, which stops when its client gives it up; the notes of progress go to `stream`
/// when one is open.
fn run_mcp(
    mcp: &Server,
    exec: &mut NodeExecutor,
    request: &Request,
    (options, given_up): (Options, &Arc<AtomicBool>),
    stream: Option<&mut dyn FnMut(Value)>,
) -> Response {
    let mut random = crate::rel::random::<16>;
    let mut call = Call {
        exec: &mut *exec,
        options,
        now_ms: crate::clock::uptime_ms(),
        random: &mut random,
        progress: Vec::new(),
        stream: match stream {
            Some(s) => Some(s as &mut dyn FnMut(Value)),
            None => None,
        },
        given_up: given_up.clone(),
    };
    mcp.http(request, &mut call)
}

/// Whether `request` is a `tools/call` with a `progressToken` from a client that accepts an
/// event stream: its notes of progress go as they come (FR-026).
fn wants_progress(request: &Request) -> bool {
    let accepts = header(request, "Accept").is_some_and(|a| a.contains(EVENT_STREAM));
    if request.method != "POST" || !accepts {
        return false;
    }
    let Ok(v) = teseladb_json::parse(&request.body) else { return false };
    let call = v.get("method").and_then(Value::as_str) == Some("tools/call");
    let token = v.get("params").and_then(|p| p.get("_meta")).and_then(|m| m.get(PROGRESS_TOKEN));
    call && token.is_some()
}

impl HttpService for NodeHttp {
    fn serve(&self, request: &Request, caller: &Caller, given_up: &Arc<AtomicBool>) -> Reply {
        let path = path_of(request);
        if path == HEALTHZ && matches!(request.method.as_str(), "GET" | "HEAD") {
            let headers = vec![("Content-Type".to_owned(), "text/plain".to_owned())];
            return Reply::Whole(Response { status: 200, headers, body: b"ok\n".to_vec() });
        }
        if oauth_metadata::is_metadata_path(path) && request.method == "GET" {
            return Reply::Whole(self.oauth_metadata());
        }
        let who = Credential::of(caller);
        if path == MCP {
            if request.method == "GET" && header(request, SESSION_HEADER).is_some() {
                return self.mcp_stream(request, &who, given_up);
            }
            if wants_progress(request) {
                return self.mcp_progress(request, &who, given_up);
            }
            return Reply::Whole(self.mcp(request, &who, true, self.resource(), given_up));
        }
        if path != BASE && !path.starts_with(&format!("{BASE}/")) {
            return Reply::Whole(Response::problem(404));
        }
        self.rest(request, &who, true, given_up)
    }

    fn route(&self, request: &Request) -> String {
        let path = path_of(request);
        if path == HEALTHZ || path == MCP {
            return path.to_owned();
        }
        match find(&request.method, path) {
            Ok((r, _)) => format!("{BASE}{}", r.path),
            Err(_) => http_listener::UNROUTED.to_owned(),
        }
    }

    fn options(&self) -> HttpOptions {
        self.parameters().0
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn post(body: &str) -> Request {
        Request::new("POST", MCP).body(body.as_bytes().to_vec())
    }

    #[test]
    fn the_audit_says_the_method_and_the_tool_of_a_call() {
        let call = r#"{"method":"tools/call","params":{"name":"sql"}}"#;
        assert_eq!(mcp_call(&post(call)), ("tools/call".to_owned(), Some("sql".to_owned())));
        let list = r#"{"method":"tools/list","params":{"name":"x"}}"#;
        assert_eq!(mcp_call(&post(list)), ("tools/list".to_owned(), None));
        assert_eq!(mcp_call(&post(&format!("[{call}]"))), ("batch".to_owned(), None));
        assert_eq!(mcp_call(&post("no json")), (UNROUTED.to_owned(), None));
        assert_eq!(mcp_call(&post("{}")), (UNROUTED.to_owned(), None));
    }

    #[test]
    fn only_a_call_with_a_token_that_takes_events_has_progress() {
        let call = r#"{"method":"tools/call","params":{"_meta":{"progressToken":1},"name":"sql"}}"#;
        assert!(wants_progress(&post(call).header("Accept", EVENT_STREAM)));
        assert!(!wants_progress(&post(call)));
        let without = r#"{"method":"tools/call","params":{"name":"sql"}}"#;
        assert!(!wants_progress(&post(without).header("Accept", EVENT_STREAM)));
    }

    #[test]
    fn a_node_that_does_not_know_its_resource_says_how_to_set_it() {
        let r = unknown_resource(401);
        assert!(String::from_utf8_lossy(&r.body).contains("mcpOptions.resourceUri"));
        assert!(r.headers.iter().any(|(k, _)| k == "WWW-Authenticate"));
        assert!(unknown_resource(404).headers.iter().all(|(k, _)| k != "WWW-Authenticate"));
    }

    #[test]
    fn a_refusal_of_mcp_names_its_metadata() {
        let refused = crate::rest_executor::unauthenticated(true);
        let r = with_metadata("https://db.example.com/mcp", refused);
        let (_, v) = r.headers.iter().find(|(k, _)| k == "WWW-Authenticate").unwrap();
        assert!(v.contains("invalid_token") && v.contains("https://db.example.com/"), "{v}");
    }
}
