//! Who sends a request of the HTTP port, and what runs its statements (036 FR-013): a session of SQL as the role that its
//! credential proves. A request for a cursor that another node opened goes to that node with the caller's credential
//! ([`Forwarded`], 019 FR-008), which proves it again there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb_auth::audit::{AuditType, Client};
use teseladb_auth::audit_param;
use teseladb_auth::bearer;
use teseladb_auth::throttle::{FailedLogins, address_of};
use teseladb_auth::users::UserName;
use teseladb_bson::Document;
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_io::engine::CoreInput;
use teseladb_io::engine::answer::{self, RecvTimeoutError};
use teseladb_rel_session::limits::Door as Entry;
use teseladb_rest::api::{Executor, error_response, header};
use teseladb_rest::error::{AUTHENTICATION_FAILED, CommandError};
use teseladb_rest::media::Format;
use teseladb_rest::statement::{Ask, Batch};
use teseladb_sqlwire::rel::auth::CertNames;
use teseladb_types::{DecodeError, Decoder, Encoder, NodeId};

use crate::audit_log::Pending;
use crate::clock::{uptime_ms, wall_ms};
use crate::http_listener::Caller;
use crate::late_answers;
use crate::logic::NodeMsg;
use crate::node_client::REQUEST_DEADLINE;
use crate::node_handle::NodeHandle;
use crate::rel::audit::{ADMIN, client_of};
use crate::rel::identity::{self, Sender};
use crate::rel::requests::{self, Who};

/// How often a request that waits for another node looks whether its client left.
const LOOK: Duration = Duration::from_millis(200);

/// The failed attempts to come in by the HTTP port of the node.
pub type Attempts = Arc<Mutex<FailedLogins>>;

/// The executor of one request on the node.
pub struct NodeExecutor {
    handle: NodeHandle,
    /// Who sent the request, which a forwarded one carries.
    caller: Credential,
    /// Who its statements run as.
    who: Who,
    /// What tokens have to be issued for, which a forwarded request carries.
    resource: Option<String>,
    /// How the audit names whoever sent it; nobody in a node without an audit.
    client: Option<Client>,
    /// Whether only the node of its cursor can say that it may come in.
    elsewhere: bool,
    /// Whether that node answered.
    answered: bool,
    /// Turns true when the client gives up the request.
    given_up: Arc<AtomicBool>,
}

/// A `401` problem with the challenge of `WWW-Authenticate`; `invalid` when a credential came
/// and failed (RFC 6750, 3.1).
pub fn unauthenticated(invalid: bool) -> Response {
    let mut r = Response::problem(401);
    r.headers.push(("WWW-Authenticate".to_owned(), bearer::challenge(invalid, None)));
    r
}

/// Who sent a request, before it proves who it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credential {
    /// The client's address.
    pub peer: String,
    /// The whole name of its certificate, if it sent one.
    pub x509_user: Option<String>,
    /// The common name of that certificate.
    pub common: Option<String>,
    /// Whether it came over TLS.
    pub encrypted: bool,
}

impl Credential {
    /// The credential of `caller`.
    #[must_use]
    pub fn of(caller: &Caller) -> Credential {
        let names = crate::rel::names(&caller.certificates).unwrap_or_default();
        Credential {
            peer: caller.peer.to_string(),
            x509_user: names.whole,
            common: names.common,
            encrypted: caller.tls,
        }
    }

    /// Who asks for a statement, before it proves who it is.
    fn asks(&self, door: Entry) -> Who {
        let certificate = self
            .x509_user
            .clone()
            .map(|whole| CertNames { common: self.common.clone(), whole: Some(whole) });
        let peer = self.peer.parse().ok();
        Who { role: None, peer, encrypted: self.encrypted, certificate, proof: None, door }
    }
}

/// Whether the request presents a credential: an `Authorization` field or a client certificate.
#[must_use]
pub fn presents_credential(request: &Request, who: &Credential) -> bool {
    header(request, "Authorization").is_some() || who.x509_user.is_some()
}

/// Whether a refused sign-in counts as a failed attempt of its address: a credential that was presented and did
/// not verify (`401`). A request with no credential at all guesses nothing and is not counted.
#[must_use]
pub fn counts_as_failed(status: u16, presented: bool) -> bool {
    status == 401 && presented
}

/// What the node has for the requests of its port.
pub struct Door<'a> {
    /// The node.
    pub handle: &'a NodeHandle,
    /// The failed attempts to come in.
    pub attempts: &'a Attempts,
    /// Whether a request needs a credential: not in a node started with `--insecure`.
    pub auth: bool,
}

impl Door<'_> {
    /// The executor of the request of `caller`, as the role that its credential proves; tokens have to be issued for
    /// `resource` or, without one, for the port of SQL. Its statements stop when `given_up` turns true.
    ///
    /// Every check of a presented credential is under the limit of failed attempts of the node (013 FR-038, security review
    /// R54): an address past its failures gets, before its credential is checked, the very `401` of one that does not verify,
    /// and one that does not verify counts for its address (an IPv6 address for its `/64`).
    ///
    /// # Errors
    ///
    /// The `401` of a request whose credential is not there or proves no role, the `403` of a database that does not take its
    /// statements, or the problem of a node that takes no session now.
    pub fn enter(
        &self,
        request: &Request,
        caller: &Credential,
        resource: Option<String>,
        given_up: &Arc<AtomicBool>,
    ) -> Result<NodeExecutor, Response> {
        let is_mcp = request.target.split('?').next() == Some(crate::http_service::MCP);
        let door = if is_mcp { Entry::Mcp } else { Entry::Rest };
        let mut exec = NodeExecutor {
            handle: self.handle.clone(),
            who: caller.asks(door),
            client: self
                .handle
                .audit
                .as_ref()
                .map(|_| client_of(caller.peer.parse().ok(), crate::rel::random())),
            caller: caller.clone(),
            resource,
            elsewhere: false,
            answered: false,
            given_up: given_up.clone(),
        };
        let presented = presents_credential(request, caller);
        // Whoever says who it is comes in as that, and not as the first role of a node that asks nobody.
        if !self.auth && !presented {
            return Ok(exec);
        }
        let address = address_of(&caller.peer);
        let table = || self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        if presented && table().refuses(Some(&address), None, uptime_ms()) {
            return Err(unauthenticated(true));
        }
        let proved = exec.prove(request);
        if let Err(r) = &proved
            && counts_as_failed(r.status, presented)
        {
            table().failed(Some(&address), None, uptime_ms());
        }
        proved.map(|()| exec)
    }

    /// The answer to a request that came in. One that only the node of its cursor can let in gets a `401` if that node did not
    /// answer, and counts as a failed attempt if it did not let it in.
    pub fn leave(&self, exec: &NodeExecutor, answer: Response) -> Response {
        if !exec.elsewhere {
            return answer;
        }
        if !exec.answered {
            return unauthenticated(true);
        }
        if answer.status == 401 {
            let address = address_of(&exec.caller.peer);
            let mut table = self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
            table.failed(Some(&address), None, uptime_ms());
        }
        answer
    }
}

impl NodeExecutor {
    /// Looks who sends the request.
    fn prove(&mut self, request: &Request) -> Result<(), Response> {
        let node = self.handle.node.0;
        let sender = identity::sender(request, self.who.clone(), self.resource.as_deref(), node);
        match sender.map_err(|e| error_response(&e, Format::Relaxed))? {
            Sender::Role(role, method) => {
                self.audit_role(role.role.as_deref(), method, true);
                self.who = *role;
                Ok(())
            }
            Sender::Elsewhere => {
                self.elsewhere = true;
                Ok(())
            }
            Sender::Refused(role, method) => {
                self.audit_role(role.as_deref(), method, false);
                Err(unauthenticated(true))
            }
            Sender::Nobody => Err(unauthenticated(false)),
        }
    }

    fn record(&self, client: &Client, events: &Pending, result: i32) {
        if let Some(log) = &self.handle.audit {
            log.record(client, wall_ms(), events, result);
        }
    }

    /// The `authenticate` event of the credential of a role, which was good or was not. There is none without a role.
    fn audit_role(&mut self, role: Option<&str>, method: &str, good: bool) {
        let (Some(role), Some(mut client)) = (role, self.client.take()) else { return };
        let name = UserName::new(role, ADMIN);
        let param = audit_param::authenticate(&name, method);
        if good {
            client.users = vec![name];
        }
        let result = if good { 0 } else { AUTHENTICATION_FAILED.code };
        self.record(&client, &vec![(AuditType::Authenticate, param)], result);
        self.client = Some(client);
    }

    /// Writes the `httpRequest` event of the request to the audit log (019 FR-018), with who sent it; `0` as the result of
    /// an answer below `400`, else its status.
    pub fn audit(&self, param: Document, status: u16) {
        let Some(client) = &self.client else { return };
        audit_request(&self.handle, client, param, status);
    }

    /// A request for another node, with who sent it.
    fn forwarded(&self, request: &Request) -> Vec<u8> {
        let (who, resource) = (self.caller.clone(), self.resource.clone());
        Forwarded { who, request: request.clone(), resource }.encode()
    }

    /// What another node answers to a forwarded request; `None` when it cannot be reached, has no HTTP port or does not
    /// answer, or once `given_up` is true.
    fn ask(&self, node: u64, body: Vec<u8>, given_up: &AtomicBool) -> Option<Response> {
        let until = Instant::now() + REQUEST_DEADLINE;
        let (tx, rx) = answer::channel();
        let core = self.handle.senders.first()?.sender();
        core.send(CoreInput::App(NodeMsg::ForwardHttp(NodeId(node), body, tx))).ok()?;
        loop {
            match rx.recv_deadline(until.min(Instant::now() + LOOK)) {
                Ok(answers) => {
                    let answer = answers?.into_iter().next().filter(|a| !a.is_empty())?;
                    return decode_response(&answer).ok();
                }
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    if given_up.load(Ordering::Relaxed) || Instant::now() >= until {
                        return None;
                    }
                }
            }
        }
    }
}

/// Writes the `httpRequest` event of a request of `client` to the audit log of a node.
fn audit_request(handle: &NodeHandle, client: &Client, param: Document, status: u16) {
    let result = if status < 400 { 0 } else { i32::from(status) };
    if let Some(log) = &handle.audit {
        log.record(client, wall_ms(), &vec![(AuditType::HttpRequest, param)], result);
    }
}

/// The same for a request that did not come in.
pub fn audit_refused(handle: &NodeHandle, caller: &Credential, param: Document, status: u16) {
    let client = client_of(caller.peer.parse().ok(), crate::rel::random());
    audit_request(handle, &client, param, status);
}

impl Executor for NodeExecutor {
    fn run(&mut self, database: &str, ask: Ask) -> Result<Batch, CommandError> {
        requests::run(&self.who, database, ask, &self.given_up)
    }

    fn next(&mut self, id: i64, rows: usize) -> Result<Batch, CommandError> {
        requests::next(&self.who, id, rows, &self.given_up)
    }

    fn kill(&mut self, id: i64) -> Result<(), CommandError> {
        requests::kill(&self.who, id)
    }

    fn node(&self) -> u64 {
        self.handle.node.0
    }

    fn forward(&mut self, node: u64, request: &Request) -> Option<Response> {
        let number = format!("{:032x}", u128::from_le_bytes(crate::rel::random()));
        let numbered = late_answers::numbered(request, &number);
        loop {
            match self.ask(node, self.forwarded(&numbered), &self.given_up) {
                Some(answer) if late_answers::still_runs(&answer) => {}
                Some(answer) => {
                    self.answered = true;
                    return Some(answer);
                }
                None => {
                    // Its client left, or the other node does not answer: it stops there, if it can be told.
                    let body = self.forwarded(&late_answers::left(request, &number));
                    let _ = self.ask(node, body, &AtomicBool::new(false));
                    return None;
                }
            }
        }
    }
}

/// A request forwarded to the node that opened its cursor: the caller and the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forwarded {
    /// The caller.
    pub who: Credential,
    /// The request.
    pub request: Request,
    /// The URI of `/mcp` the node the client reached took for the request (019 FR-027), so that
    /// a token is checked against the same resource on this node.
    pub resource: Option<String>,
}

fn encode_text(e: &mut Encoder, text: Option<&String>) {
    match text {
        Some(text) => e.bool(true).str(text),
        None => e.bool(false),
    };
}

fn decode_text(d: &mut Decoder<'_>) -> Result<Option<String>, DecodeError> {
    Ok(if d.bool()? { Some(d.str()?.to_owned()) } else { None })
}

fn encode_headers(e: &mut Encoder, headers: &[(String, String)]) {
    e.u32(headers.len() as u32);
    for (k, v) in headers {
        e.str(k).str(v);
    }
}

fn decode_headers(d: &mut Decoder<'_>) -> Result<Vec<(String, String)>, DecodeError> {
    let n = d.u32()?;
    let mut headers = Vec::new();
    for _ in 0..n {
        headers.push((d.str()?.to_owned(), d.str()?.to_owned()));
    }
    Ok(headers)
}

impl Forwarded {
    /// Its encoding.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.str(&self.who.peer);
        encode_text(&mut e, self.who.x509_user.as_ref());
        encode_text(&mut e, self.who.common.as_ref());
        e.bool(self.who.encrypted);
        e.str(&self.request.method).str(&self.request.target);
        encode_headers(&mut e, &self.request.headers);
        e.bytes(&self.request.body);
        encode_text(&mut e, self.resource.as_ref());
        e.finish()
    }

    /// Reads [`Forwarded::encode`].
    ///
    /// # Errors
    ///
    /// The bytes are not of one.
    pub fn decode(b: &[u8]) -> Result<Forwarded, DecodeError> {
        let mut d = Decoder::new(b);
        let who = Credential {
            peer: d.str()?.to_owned(),
            x509_user: decode_text(&mut d)?,
            common: decode_text(&mut d)?,
            encrypted: d.bool()?,
        };
        let request = Request {
            method: d.str()?.to_owned(),
            target: d.str()?.to_owned(),
            headers: decode_headers(&mut d)?,
            body: d.bytes()?.to_vec(),
        };
        let resource = decode_text(&mut d)?;
        d.finish()?;
        Ok(Forwarded { who, request, resource })
    }
}

/// The encoding of an answer to a forwarded request.
#[must_use]
pub fn encode_response(r: &Response) -> Vec<u8> {
    let mut e = Encoder::new();
    e.u16(r.status);
    encode_headers(&mut e, &r.headers);
    e.bytes(&r.body);
    e.finish()
}

/// Reads [`encode_response`].
///
/// # Errors
///
/// The bytes are not of an answer.
pub fn decode_response(b: &[u8]) -> Result<Response, DecodeError> {
    let mut d = Decoder::new(b);
    let status = d.u16()?;
    let headers = decode_headers(&mut d)?;
    let body = d.bytes()?.to_vec();
    d.finish()?;
    Ok(Response { status, headers, body })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_request_keeps_its_caller_and_the_resource_it_was_taken_for() {
        let request = Request::new("POST", "/mcp").header("Host", "a").body(b"{}".to_vec());
        let certified = Credential {
            peer: "127.0.0.1:9".to_owned(),
            x509_user: Some("CN=c".to_owned()),
            common: Some("c".to_owned()),
            encrypted: true,
        };
        let plain = Credential { peer: "127.0.0.1:9".to_owned(), ..Credential::default() };
        for (who, resource) in
            [(plain, None), (certified, Some("https://db.example.com/mcp".to_owned()))]
        {
            let f = Forwarded { who, request: request.clone(), resource };
            assert_eq!(Forwarded::decode(&f.encode()), Ok(f));
        }
        assert!(Forwarded::decode(b"").is_err());
    }

    #[test]
    fn an_answer_of_another_node_keeps_its_fields() {
        let headers = vec![("Content-Type".to_owned(), "text/plain".to_owned())];
        let answer = Response { status: 409, headers, body: b"no".to_vec() };
        let read = decode_response(&encode_response(&answer)).unwrap();
        assert_eq!((read.status, read.headers, read.body), (409, answer.headers, b"no".to_vec()));
        assert!(decode_response(b"x").is_err());
    }

    #[test]
    fn only_a_credential_that_does_not_verify_counts() {
        let request = Request::new("POST", "/v1/sql");
        let nobody = Credential::default();
        let certified = Credential { x509_user: Some("CN=c".to_owned()), ..nobody.clone() };
        assert!(!presents_credential(&request, &nobody));
        assert!(presents_credential(&request, &certified));
        assert!(presents_credential(&request.header("authorization", "Basic x"), &nobody));
        assert!(counts_as_failed(401, true));
        assert!(!counts_as_failed(401, false) && !counts_as_failed(503, true));
    }
}
