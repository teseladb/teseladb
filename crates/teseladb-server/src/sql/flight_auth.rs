//! Who a call of the port of Flight SQL is (025 FR-076, FR-079): the status of a refused credential, which refusals
//! count as failed attempts, the connection counted once per tenant, who may cancel a `DoGet`, and the user and
//! password of `Handshake`, which the port checks against the user's SCRAM credentials and answers with a bearer
//! token of the connection.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use teseladb_auth::scram::{Credentials, Mechanism};
use teseladb_auth::users::UserName;
use teseladb_http::grpc::{Code, Status};
use teseladb_http::http1::Request;

use crate::backend::NodeHandle;
use crate::rest_executor::{Credential, NodeExecutor};

/// The database a user of `Handshake` signs in with, as the drivers' port's default.
pub(super) const AUTH_DB: &str = "admin";
/// How long a token of `Handshake` signs the connection's calls in; it dies with its connection before that.
pub(super) const TOKEN_TTL_MS: u64 = 60 * 60 * 1_000;
/// The most tokens a connection keeps: a client that shakes hands again and again replaces its oldest.
pub(super) const MAX_TOKENS: usize = 16;
/// The start of a token of `Handshake`, which tells it from an API key or an OIDC token in `authorization`.
pub(super) const TOKEN_PREFIX: &str = "tdbf_";

/// The user and the password of `authorization: Basic <base64 of user:password>`, as `Handshake` takes them; `None`
/// when the field is not of that scheme.
///
/// # Errors
///
/// `UNAUTHENTICATED` for a field of the scheme that does not decode to `user:password` in UTF-8.
pub(super) fn basic_credentials(request: &Request) -> Option<Result<(String, String), Status>> {
    let value = teseladb_rest::api::header(request, "authorization")?;
    let (scheme, encoded) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let damaged = || Status::new(Code::Unauthenticated, "a Basic credential that does not decode");
    let decoded = teseladb_x509::pem::base64_decode_strict(encoded.trim().as_bytes())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(text) = decoded else { return Some(Err(damaged())) };
    let Some((user, password)) = text.split_once(':') else { return Some(Err(damaged())) };
    if user.is_empty() {
        return Some(Err(damaged()));
    }
    Some(Ok((user.to_owned(), password.to_owned())))
}

/// Whether `password` is the user's: the SCRAM-SHA-256 stored key derived from it with the user's salt and
/// iterations is the one kept, compared in constant time. A password that SASLprep refuses matches nothing.
pub(super) fn password_matches(credentials: &Credentials, password: &str) -> bool {
    let Ok(prepared) = Mechanism::ScramSha256.prepare_password("", password, false) else {
        return false;
    };
    let derived = Credentials::derive(
        Mechanism::ScramSha256,
        &prepared,
        &credentials.salt,
        credentials.iterations,
    );
    teseladb_crypto::ct::ct_eq(&derived.stored_key, &credentials.stored_key)
}

/// Credentials that match no password, with the iterations a user's take by default: what a password is checked
/// against when there is no user's to check it against.
fn decoy_credentials() -> Credentials {
    let mechanism = Mechanism::ScramSha256;
    Credentials {
        iterations: mechanism.default_iterations(),
        salt: vec![0; mechanism.salt_len()],
        stored_key: Vec::new(),
        server_key: Vec::new(),
    }
}

/// Whether `password` is that of the user whose SCRAM-SHA-256 credentials are `credentials`. Without them (no such
/// user, or an attempt refused by the limit) the password is still derived, against [`decoy_credentials`], and
/// matches nothing: the answer takes as long either way, so its time does not tell whether the user exists (security
/// review R54).
pub(super) fn password_proves(credentials: Option<&Credentials>, password: &str) -> bool {
    match credentials {
        Some(credentials) => password_matches(credentials, password),
        None => {
            std::hint::black_box(password_matches(&decoy_credentials(), password));
            false
        }
    }
}

/// The answer of a `Handshake` whose user and password do not sign in, whatever the reason: a wrong password, a user
/// that does not exist, or an address or user past its failed attempts, which the answer does not tell apart.
pub(super) fn handshake_refused() -> Status {
    Status::new(Code::Unauthenticated, "Authentication failed.")
}

/// Whether the limit of failed attempts of the call's address applies to a call other than `Handshake`: only to
/// one whose credential is verified now, on a node with credentials. A call with a token of `Handshake` was signed in
/// by a password checked under the limit; its address's failures since do not touch it (013 FR-038, lane D2).
pub(super) fn throttle_applies(request: &Request, auth: bool) -> bool {
    auth && handshake_token(request).is_none()
}

/// The answer of a call other than `Handshake` whose address is past its failed attempts: the answer of a credential
/// that does not verify, word for word, so that it does not tell the limit (013 FR-038).
pub(super) fn throttled_refusal() -> Status {
    refused(401)
}

/// The token of `authorization: Bearer <token>` when it is one of `Handshake`'s ([`TOKEN_PREFIX`]).
pub(super) fn handshake_token(request: &Request) -> Option<&str> {
    let value = teseladb_rest::api::header(request, "authorization")?;
    let (scheme, token) = value.trim().split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && token.starts_with(TOKEN_PREFIX)).then_some(token)
}

/// A new token from `random` bytes: [`TOKEN_PREFIX`] and their hex.
pub(super) fn new_token(random: &[u8; 32]) -> String {
    let mut token = String::from(TOKEN_PREFIX);
    for b in random {
        token.push_str(&format!("{b:02x}"));
    }
    token
}

/// Who a token signs in, and until when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Token {
    /// The user's tenant.
    pub(super) tenant: u32,
    /// The user.
    pub(super) user: UserName,
    /// When it stops signing calls in, in milliseconds since 1970.
    pub(super) expires_ms: u64,
}

/// The tokens `Handshake` gave on one connection: a token signs in only the calls of the connection it was given on.
#[derive(Debug, Default)]
pub(super) struct Tokens {
    by_token: BTreeMap<String, Token>,
}

impl Tokens {
    /// Keeps `token` for `user` of `tenant` until [`TOKEN_TTL_MS`] from `now_ms`, dropping the expired ones and, past
    /// [`MAX_TOKENS`], the one that expires first.
    pub(super) fn issue(&mut self, token: String, tenant: u32, user: UserName, now_ms: u64) {
        self.by_token.retain(|_, t| t.expires_ms > now_ms);
        while self.by_token.len() >= MAX_TOKENS {
            let oldest =
                self.by_token.iter().min_by_key(|(_, t)| t.expires_ms).map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            self.by_token.remove(&oldest);
        }
        let expires_ms = now_ms.saturating_add(TOKEN_TTL_MS);
        self.by_token.insert(token, Token { tenant, user, expires_ms });
    }

    /// Who `token` signs in at `now_ms`, if it was given on this connection and has not expired.
    pub(super) fn find(&self, token: &str, now_ms: u64) -> Option<Token> {
        self.by_token.get(token).filter(|t| t.expires_ms > now_ms).cloned()
    }
}

/// Signs `exec` in as the user of `token` (its password was checked by `Handshake`): the user's restrictions and the
/// audit apply to each call as to a sign-in, and a user moved to another tenant since does not get in.
///
/// # Errors
///
/// `UNAUTHENTICATED` when the user cannot sign in now (removed, restricted, suspended).
pub(super) fn token_sign_in(
    exec: &mut NodeExecutor,
    who: &Credential,
    token: &Token,
) -> Result<(), Status> {
    let refused = || Status::new(Code::Unauthenticated, "the user of the token cannot sign in");
    exec.set_peer(&who.peer, true);
    exec.login_proven(&token.user.user, &token.user.db, true).map_err(|_| refused())?;
    match exec.signed_in() {
        Some((tenant, _)) if tenant == token.tenant => Ok(()),
        _ => Err(refused()),
    }
}

/// The status of a refused credential of the HTTP port.
pub(super) fn refused(status: u16) -> Status {
    match status {
        401 => Status::new(Code::Unauthenticated, "the call carries no credential the node takes"),
        403 => Status::new(Code::PermissionDenied, "the credential may not use this port"),
        _ => Status::new(Code::Unavailable, "the node cannot sign the call in now"),
    }
}

/// Who signed a call in: its tenant and user, `None` on a node without credentials.
pub(super) type Signer = Option<(u32, teseladb_auth::users::UserName)>;

/// A `DoGet` streaming: its ticket and who signed it in.
pub(super) type Fetching = (Vec<u8>, Signer);

/// Whether a `CancelFlightInfo` of `caller` naming `tickets` stops the `DoGet` `streaming`. Only the connection's own
/// `DoGet` calls are looked at (the tickets are kept per connection), and among them only those signed in by the same
/// user of the same tenant: a ticket carries its statement's text, which anyone could guess, and the calls of one
/// connection may carry the credentials of different users, so the ticket alone does not let one stop another's
/// statement.
pub(super) fn may_cancel(fetching: &Fetching, tickets: &[Vec<u8>], caller: &Signer) -> bool {
    let (ticket, owner) = fetching;
    tickets.contains(ticket) && owner == caller
}

/// Whether a call signed in to `tenant` must count the connection among that tenant's: the default tenant counts
/// nothing, and a tenant the connection already counts for is not counted twice.
fn needs_count(counted: &BTreeSet<u32>, tenant: u32) -> bool {
    tenant != 0 && !counted.contains(&tenant)
}

/// Whether the call presents a credential: an `authorization` field or a client certificate.
pub(super) fn presents_credential(request: &Request, who: &Credential) -> bool {
    teseladb_rest::api::header(request, "authorization").is_some() || who.x509_user.is_some()
}

/// Whether a refused sign-in counts as a failed attempt of its address: a credential that was presented and did
/// not verify (`401`). A call with no credential at all guesses nothing and is not counted.
pub(super) fn counts_as_failed(status: u16, presented: bool) -> bool {
    status == 401 && presented
}

/// Counts the connection among the connections of the tenant of each call's own credential, once per tenant
/// (FR-079): a connection whose calls carry credentials of several tenants counts in each of them, so a second
/// tenant's credential cannot ride a connection the first one paid for.
pub(super) fn count_connection(
    counted: &RefCell<BTreeSet<u32>>,
    handle: &NodeHandle,
    exec: &mut NodeExecutor,
) -> Result<(), Status> {
    let Some((tenant, name)) = exec.signed_in() else { return Ok(()) };
    if !needs_count(&counted.borrow(), tenant) {
        return Ok(());
    }
    let limits = exec.tenant_state(tenant).map(|s| s.limits).unwrap_or_default();
    if crate::tenant_limits::is_service_user(&limits, &name) {
        return Ok(());
    }
    if !handle.routes.limiter().connect(tenant, limits.max_connections, crate::clock::wall_ms()) {
        return Err(Status::new(Code::ResourceExhausted, "too many connections for the tenant"));
    }
    counted.borrow_mut().insert(tenant);
    Ok(())
}

#[cfg(test)]
mod fuzz;

#[cfg(test)]
mod tests {
    use super::*;

    fn with_authorization(value: &str) -> Request {
        let mut r = Request::new("POST", "/arrow.flight.protocol.FlightService/Handshake");
        r.headers.push(("authorization".to_owned(), value.to_owned()));
        r
    }

    /// `Handshake` takes `Basic <base64 of user:password>`, the password may hold `:`, and anything else is no
    /// Basic credential or a damaged one.
    #[test]
    fn handshake_reads_a_user_and_a_password_of_basic() {
        let encoded = teseladb_x509::pem::base64_encode(b"ana:pa:ss");
        let got = basic_credentials(&with_authorization(&format!("Basic {encoded}")));
        assert_eq!(got.map(Result::ok), Some(Some(("ana".to_owned(), "pa:ss".to_owned()))));
        let lower = basic_credentials(&with_authorization(&format!("basic {encoded}")));
        assert!(matches!(lower, Some(Ok(_))), "the scheme is read in any case");
        assert!(basic_credentials(&with_authorization("Bearer tdb_x")).is_none());
        assert!(basic_credentials(&Request::new("POST", "/")).is_none());
        for damaged in ["Basic !!!", "Basic bm9jb2xvbg==", "Basic OnB3"] {
            // Not base64; "nocolon"; ":pw" with no user.
            let got = basic_credentials(&with_authorization(damaged));
            assert_eq!(got.map(|r| r.err().map(|s| s.code)), Some(Some(Code::Unauthenticated)));
        }
    }

    /// The password is checked as SCRAM-SHA-256 checks it: the stored key derived again from the user's salt and
    /// iterations.
    #[test]
    fn only_the_users_own_password_matches_its_scram_credentials() {
        let prepared =
            Mechanism::ScramSha256.prepare_password("", "pencil", true).expect("prepared");
        let credentials =
            Credentials::derive(Mechanism::ScramSha256, &prepared, b"salty-salt", 4_096);
        assert!(password_matches(&credentials, "pencil"));
        assert!(!password_matches(&credentials, "pencil2"));
        assert!(!password_matches(&credentials, ""));
    }

    /// Security review R54: without a user's credentials (no such user, or an attempt the limit refuses) the password
    /// is derived all the same, against credentials of the default iterations, and proves nothing; the answer is a
    /// wrong password's.
    #[test]
    fn a_password_without_credentials_is_derived_as_a_users_and_proves_nothing() {
        let decoy = decoy_credentials();
        assert_eq!(decoy.iterations, Mechanism::ScramSha256.default_iterations());
        assert_eq!(decoy.salt.len(), Mechanism::ScramSha256.salt_len());
        assert!(!password_proves(None, "pencil"));
        assert!(!password_proves(None, ""));
        let prepared =
            Mechanism::ScramSha256.prepare_password("", "pencil", true).expect("prepared");
        let credentials =
            Credentials::derive(Mechanism::ScramSha256, &prepared, b"salty-salt", 4_096);
        assert!(password_proves(Some(&credentials), "pencil"));
        assert!(!password_proves(Some(&credentials), "pencil2"));
        let refused = handshake_refused();
        assert_eq!(refused.code, Code::Unauthenticated);
        assert_eq!(refused.message, "Authentication failed.");
    }

    /// Lane D2, 013 FR-038: a call with a token of `Handshake` is not touched by its address's limit; any other call
    /// of a throttled address gets the answer of a credential that does not verify, which never names the limit.
    #[test]
    fn a_handshake_token_passes_the_address_limit_and_a_throttled_call_says_nothing_of_it() {
        let token = new_token(&[0x5a; 32]);
        let with_token = with_authorization(&format!("Bearer {token}"));
        assert!(!throttle_applies(&with_token, true), "a call with a token of the connection");
        let api_key = with_authorization("Bearer tdb_apikey");
        assert!(throttle_applies(&api_key, true), "an API key is verified now");
        let basic = with_authorization("Basic YW5hOnB3");
        assert!(throttle_applies(&basic, true));
        assert!(throttle_applies(&Request::new("POST", "/"), true), "a call without credential");
        assert!(!throttle_applies(&api_key, false), "a node without credentials has no limit");

        let refusal = throttled_refusal();
        assert_eq!(refusal, refused(401), "the answer of a credential that does not verify");
        assert_eq!(refusal.code, Code::Unauthenticated);
        let text = refusal.message.to_ascii_lowercase();
        assert!(!text.contains("attempt") && !text.contains("try again"), "{text}");
    }

    /// A token signs in only on the connection that holds it, until it expires; a connection keeps a bounded number.
    #[test]
    fn a_token_of_the_handshake_signs_in_until_it_expires_and_a_connection_keeps_few() {
        let token = new_token(&[0xab; 32]);
        assert!(token.starts_with(TOKEN_PREFIX));
        assert_eq!(token.len(), TOKEN_PREFIX.len() + 64);
        let request = with_authorization(&format!("Bearer {token}"));
        assert_eq!(handshake_token(&request), Some(token.as_str()));
        assert_eq!(handshake_token(&with_authorization("Bearer tdb_apikey")), None);
        let mut tokens = Tokens::default();
        let ana = UserName::new("ana", AUTH_DB);
        tokens.issue(token.clone(), 7, ana.clone(), 1_000);
        let found = tokens.find(&token, 1_000 + TOKEN_TTL_MS - 1).expect("valid");
        assert_eq!((found.tenant, found.user), (7, ana.clone()));
        assert!(tokens.find(&token, 1_000 + TOKEN_TTL_MS).is_none(), "expired");
        assert!(Tokens::default().find(&token, 1_000).is_none(), "another connection's");
        for i in 0..=MAX_TOKENS {
            let at = 2_000 + u64::try_from(i).expect("small");
            tokens.issue(format!("{TOKEN_PREFIX}{i}"), 7, ana.clone(), at);
        }
        assert!(tokens.find(&format!("{TOKEN_PREFIX}0"), 2_100).is_none(), "the oldest went");
        assert!(tokens.find(&format!("{TOKEN_PREFIX}{MAX_TOKENS}"), 2_100).is_some());
    }

    #[test]
    fn each_tenant_whose_credential_a_call_carries_counts_the_connection_once() {
        let mut counted = BTreeSet::new();
        assert!(needs_count(&counted, 7), "the first call of tenant 7 counts");
        counted.insert(7);
        assert!(!needs_count(&counted, 7), "its next calls do not count again");
        assert!(
            needs_count(&counted, 9),
            "a call of another tenant on the same connection counts in it"
        );
        assert!(!needs_count(&counted, 0), "the default tenant counts nothing");
    }

    #[test]
    fn only_a_presented_credential_that_does_not_verify_counts_as_a_failed_attempt() {
        assert!(counts_as_failed(401, true));
        assert!(!counts_as_failed(401, false), "no credential guesses nothing");
        assert!(
            !counts_as_failed(503, true),
            "the node could not sign it in: no guess was refused"
        );
        let mut r = Request::new("POST", "/arrow.flight.protocol.FlightService/DoGet");
        let nobody = Credential::default();
        assert!(!presents_credential(&r, &nobody));
        r.headers.push(("Authorization".to_owned(), "Bearer tdb_x".to_owned()));
        assert!(presents_credential(&r, &nobody));
        let certified =
            Credential { x509_user: Some("CN=ana".to_owned()), ..Credential::default() };
        assert!(presents_credential(&Request::new("POST", "/"), &certified));
    }

    /// A ticket carries its statement's text, which anyone could guess: `CancelFlightInfo` stops a `DoGet` of its
    /// connection only when the same user of the same tenant signed both in, never another user's or another
    /// tenant's of the same name, and never a `DoGet` of another ticket.
    #[test]
    fn cancel_flight_info_stops_only_the_callers_own_do_get() {
        use teseladb_auth::users::UserName;
        let user = |tenant: u32, name: &str| Some((tenant, UserName::new(name, "admin")));
        let ticket = b"SELECT * FROM orders".to_vec();
        let running = (ticket.clone(), user(7, "ana"));
        let named = [ticket.clone()];
        assert!(may_cancel(&running, &named, &user(7, "ana")), "the same user stops it");
        assert!(!may_cancel(&running, &named, &user(7, "eva")), "another user does not");
        assert!(
            !may_cancel(&running, &named, &user(9, "ana")),
            "nor the same name in another tenant"
        );
        assert!(!may_cancel(&running, &named, &None), "nor a call with no credential");
        assert!(
            !may_cancel(&running, &[b"SELECT 1".to_vec()], &user(7, "ana")),
            "nor another ticket"
        );
        let open_node = (ticket, None);
        assert!(
            may_cancel(&open_node, &named, &None),
            "a node without credentials: the connection's own"
        );
    }
}
