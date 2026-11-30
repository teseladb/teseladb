//! Authentication commands (013 FR-008): `saslStart`, `saslContinue` and `authenticate`,
//! `speculativeAuthenticate` in `hello`, the commands a client may run before it
//! authenticates, and what a connection keeps of its authentication. Fields, types, order of
//! checks and messages are those of the reference server 9.0.4 (measured on the reference router
//! with `--keyFile` and a reference replica set member with TLS and client certificates). `logout`,
//! deprecated since 5.0, answers as a command that does not exist (DV-014).

mod login;

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use teseladb_auth::throttle::{self, FailedLogins};

use teseladb_auth::sasl::{
    self, CONVERSATION_ID, Conversation, SERVER_NONCE_BYTES, SaslError, SaslMechanism, Step,
};
use teseladb_auth::users::{EXTERNAL_DB, RoleName, User, UserName};
use teseladb_auth::{aws, kerberos, oidc, restrictions};
use teseladb_bson::{Document, Value};
use teseladb_x509::pem::{base64_decode_strict, base64_encode};

use super::{Backend, LdapLogin};
use crate::concerns::canonical;
use crate::error::{
    AUTHENTICATION_FAILED, BAD_VALUE, CommandError, IDL_FAILED_TO_PARSE, MECHANISM_UNAVAILABLE,
    PROTOCOL_ERROR, SASL_PAYLOAD_NOT_BASE64, UNAUTHORIZED, USER_NOT_FOUND,
};
use crate::types::{truthy, type_name, wrong_type, wrong_types};

pub use login::{
    acquire, api_key_login, scram_proven_login, scram_sha256_credentials, speculative,
};
use login::{aws_login, login_fault, login_user, oidc_login, plain_login};

/// `saslStart`.
pub const SASL_START: &str = "saslStart";
/// `saslContinue`.
pub const SASL_CONTINUE: &str = "saslContinue";
/// `authenticate`.
pub const AUTHENTICATE: &str = "authenticate";
/// The `hello` field that carries the first step of authentication.
pub const SPECULATIVE_AUTHENTICATE: &str = "speculativeAuthenticate";

/// The commands of this module.
pub const NAMES: [&str; 3] = [SASL_START, SASL_CONTINUE, AUTHENTICATE];

/// The commands a client runs before it authenticates (measured: everything else answers
/// `Unauthorized`).
const OPEN: [&str; 9] = [
    crate::hello::HELLO,
    crate::hello::IS_MASTER,
    crate::hello::IS_MASTER_LOWER,
    crate::dispatch::PING,
    super::diagnostics::LIST_COMMANDS,
    super::diagnostics::CONNECTION_STATUS,
    SASL_START,
    SASL_CONTINUE,
    AUTHENTICATE,
];

/// The types `saslStart.autoAuthorize` takes, in the reference server's order.
const AUTO_AUTHORIZE_TYPES: [&str; 5] = ["long", "decimal", "double", "bool", "int"];

/// Whether `name` is an authentication command.
pub fn is_auth_command(name: &str) -> bool {
    NAMES.contains(&name)
}

/// Whether a client that did not authenticate may run `name`.
pub fn allowed_unauthenticated(name: &str) -> bool {
    OPEN.contains(&name)
}

/// The error of command `name` run before authenticating.
pub fn requires_authentication(name: &str) -> CommandError {
    CommandError::new(UNAUTHORIZED, format!("Command {} requires authentication", canonical(name)))
}

/// Who authenticated on a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authenticated {
    /// The user.
    pub name: UserName,
    /// How.
    pub mechanism: SaslMechanism,
    /// When, in milliseconds of cluster time (the `loginTime` of the audit log's `logout`).
    pub login_ms: u64,
    /// Its roles when they come from its LDAP groups (013 FR-026); `None`: those of its document.
    pub roles: Option<Vec<RoleName>>,
    /// Its tenant (007 FR-025), which the connection's requests run in.
    pub tenant: u32,
}

impl Authenticated {
    /// The user's direct roles: those of its LDAP groups, or else those of its document.
    pub fn direct_roles<B: Backend + ?Sized>(
        &self,
        backend: &mut B,
    ) -> Result<Vec<RoleName>, CommandError> {
        match &self.roles {
            Some(r) => Ok(r.clone()),
            None => Ok(backend.user(&self.name)?.map(|u| u.roles).unwrap_or_default()),
        }
    }
}

/// What a connection keeps of its authentication.
#[derive(Default)]
pub struct AuthState {
    /// Commands other than [`allowed_unauthenticated`] need an authenticated user (a node
    /// started without `--insecure`).
    pub required: bool,
    /// The X.509 user name of the client certificate, when the client sent one.
    pub peer_user: Option<String>,
    /// The client's address (`host:port`), for `authenticationRestrictions`.
    pub client_addr: Option<String>,
    /// The node's address the client reached, for `authenticationRestrictions`.
    pub server_addr: Option<String>,
    /// The authenticated user. The reference server 9.0 keeps one per connection.
    pub user: Option<Authenticated>,
    /// The SASL conversation in progress, and whether its payloads go as Base64 strings.
    conversation: Option<(Conversation, bool)>,
    /// The AWS IAM conversation in progress, and whether its payloads go as Base64 strings.
    aws: Option<(teseladb_auth::aws::Server, bool)>,
    /// A GSSAPI conversation: the context, the user, whether the security layer was offered,
    /// and whether its payloads go as Base64 strings.
    gss: Option<(kerberos::Context, UserName, bool, bool)>,
    /// An OIDC conversation waiting for the token, and whether its payloads go as Base64
    /// strings.
    oidc: Option<bool>,
    /// The user and mechanism of the authentication in progress, for the audit log.
    pub attempt: Option<(UserName, String)>,
    /// The connection's identifier in the audit log, once drawn.
    pub audit_uuid: Option<[u8; 16]>,
    /// `authenticationMechanisms`; empty, the reference server's default.
    pub mechanisms: Vec<SaslMechanism>,
    /// The URI of the protected resource the connection serves (`/mcp`): an OIDC access token
    /// must be issued for it (RFC 8707, 019 FR-027) instead of the provider's `audience`.
    pub oidc_resource: Option<String>,
    /// The client certificate is a member's: issued by the cluster's CA with the organization,
    /// unit and domain components of the node's certificate (013 FR-034).
    pub peer_member: bool,
    /// `clusterAuthMode` lets a member's certificate log in as `__system`; set before each
    /// authentication command from the node's parameter.
    pub members_by_x509: bool,
    /// The node's failed password attempts (`teseladb_auth::throttle`); set before each authentication command.
    /// Without it nothing is limited.
    pub failed_logins: Option<Arc<Mutex<FailedLogins>>>,
}

impl fmt::Debug for AuthState {
    /// Without the conversation, which holds the user's stored keys.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthState")
            .field("required", &self.required)
            .field("peer_user", &self.peer_user)
            .field("user", &self.user)
            .field("client_addr", &self.client_addr)
            .field("server_addr", &self.server_addr)
            .field("conversation", &self.conversation.is_some())
            .finish()
    }
}

impl AuthState {
    /// The address the limit of failed password attempts follows: the client's IP.
    fn throttled_address(&self) -> Option<String> {
        self.client_addr.as_deref().map(throttle::address_of)
    }

    /// Whether the limit of failed password attempts refuses a password of `name` from this connection at
    /// `now_ms`: its user or its address failed too often in the window.
    fn password_refused(&self, name: &UserName, now_ms: u64) -> bool {
        let Some(t) = &self.failed_logins else { return false };
        let key = throttle::user_key(&name.user, &name.db);
        let address = self.throttled_address();
        t.lock().unwrap_or_else(PoisonError::into_inner).refuses(
            address.as_deref(),
            Some(&key),
            now_ms,
        )
    }

    /// Records the check of a password of `name` at `now_ms`: a failure counts for the user and the address, a
    /// success forgets the user's failures.
    fn password_checked(&self, name: &UserName, ok: bool, now_ms: u64) {
        let Some(t) = &self.failed_logins else { return };
        let key = throttle::user_key(&name.user, &name.db);
        let mut t = t.lock().unwrap_or_else(PoisonError::into_inner);
        if ok {
            t.succeeded(&key);
        } else {
            t.failed(self.throttled_address().as_deref(), Some(&key), now_ms);
        }
    }

    /// Whether the connection may run command `name` now.
    pub fn may_run(&self, name: &str) -> bool {
        !self.required || self.user.is_some() || allowed_unauthenticated(name)
    }

    /// Records that `name` authenticated with `mechanism`. A connection authenticated as another
    /// user fails, as the reference server 9.0 allows one user per connection (measured: the second
    /// user's SCRAM ends in `Authentication failed.` and the first stays).
    fn login(
        &mut self,
        name: UserName,
        mechanism: SaslMechanism,
        login_ms: u64,
    ) -> Result<(), SaslError> {
        if self.user.as_ref().is_some_and(|u| u.name != name) {
            return Err(SaslError::AuthenticationFailed);
        }
        self.user = Some(Authenticated { name, mechanism, login_ms, roles: None, tenant: 0 });
        Ok(())
    }
}

/// Records that `name` authenticated, if its `authenticationRestrictions` and those of the roles
/// it inherits let it in from the connection's addresses.
fn admit<B: Backend + ?Sized>(
    state: &mut AuthState,
    backend: &mut B,
    name: UserName,
    mechanism: SaslMechanism,
    ldap_roles: Option<Vec<RoleName>>,
) -> Result<(), CommandError> {
    // `__system`, logged in with a member's certificate, may do anything.
    let ldap_roles = if is_internal(&name) {
        Some(vec![RoleName::new(SYSTEM_ROLE, ADMIN_DB)])
    } else {
        ldap_roles
    };
    let (own, roles, tenant) = match &ldap_roles {
        // Roles of LDAP groups: the user's document, if any, is not read (013 FR-026).
        Some(r) => (None, Some(r.clone()), 0),
        None => match login_user(backend, &name)? {
            Some(user) => (user.restrictions, Some(user.roles), user.tenant),
            None => (None, None, 0),
        },
    };
    // A user of a suspended tenant does not sign in (007 FR-034), nor one from outside the
    // tenant's access list (FR-035), which adds to the user's own restrictions.
    if let Some(t) = (tenant != 0).then(|| backend.tenant_state(tenant)).flatten() {
        if !t.admits_users() {
            return Err(CommandError::new(AUTHENTICATION_FAILED, TENANT_SUSPENDED));
        }
        if !restrictions::sources_allow(&t.allowed_sources, state.client_addr.as_deref()) {
            return Err(sasl_error(&SaslError::AuthenticationFailed));
        }
    }
    if let Some(roles) = roles {
        let inherited =
            super::roles::Graph::new(&mut *backend).inherit(&roles, None).map_err(login_fault)?;
        let (client, server) = (state.client_addr.as_deref(), state.server_addr.as_deref());
        if !restrictions::allows(own.as_deref(), &inherited.restrictions, client, server) {
            return Err(sasl_error(&SaslError::AuthenticationFailed));
        }
    }
    state.login(name, mechanism, backend.now_ms()).map_err(|e| sasl_error(&e))?;
    if let Some(u) = state.user.as_mut() {
        u.roles = ldap_roles;
        u.tenant = tenant;
    }
    Ok(())
}

/// The message of an authentication of a user of a suspended tenant (007 FR-034).
pub const TENANT_SUSPENDED: &str = "tenant is suspended";

/// The user members of the cluster log in as (`__system` of `local`), and its role.
pub const INTERNAL_USER: &str = "__system";
const LOCAL_DB: &str = "local";
const SYSTEM_ROLE: &str = "__system";
const ADMIN_DB: &str = "admin";

/// Whether `name` is the cluster's internal user.
pub fn is_internal(name: &UserName) -> bool {
    name.user == INTERNAL_USER && name.db == LOCAL_DB
}

fn sasl_error(e: &SaslError) -> CommandError {
    let code = match e {
        SaslError::UnknownMechanism(_)
        | SaslError::NotEnabled(_)
        | SaslError::WrongDatabase(_)
        | SaslError::ExternalOnly(..)
        | SaslError::NoCredentials(_) => MECHANISM_UNAVAILABLE,
        SaslError::AuthenticationFailed => AUTHENTICATION_FAILED,
        SaslError::NoConversation => PROTOCOL_ERROR,
        SaslError::UserNotFound(_) => USER_NOT_FOUND,
    };
    CommandError::new(code, e.to_string())
}

fn missing(cmd: &str, field: &str) -> CommandError {
    let msg = format!("BSON field '{cmd}.{field}' is missing but a required field");
    CommandError::new(IDL_FAILED_TO_PARSE, msg)
}

/// A SASL payload: binary data or a Base64 string, answered the way it came.
fn payload(v: &Value) -> Result<(Vec<u8>, bool), CommandError> {
    match v {
        Value::Binary { bytes, .. } => Ok((bytes.clone(), false)),
        Value::String(s) => base64_decode_strict(s.as_bytes()).map(|b| (b, true)).map_err(|_| {
            CommandError::new(
                SASL_PAYLOAD_NOT_BASE64,
                "Failed decoding SASL payload: invalid base64",
            )
        }),
        other => {
            let msg = format!(
                "Invalid SASLPayload type. Expected Base64 or BinData, got: {}",
                type_name(other)
            );
            Err(CommandError::new(BAD_VALUE, msg))
        }
    }
}

fn payload_value(bytes: Vec<u8>, as_string: bool) -> Value {
    if as_string {
        Value::String(base64_encode(&bytes))
    } else {
        Value::Binary { subtype: 0, bytes }
    }
}

fn conversation_reply(done: bool, bytes: Vec<u8>, as_string: bool) -> Document {
    Document::new()
        .with("conversationId", CONVERSATION_ID)
        .with("done", done)
        .with("payload", payload_value(bytes, as_string))
        .with("ok", 1.0)
}

/// The fields of `saslStart` once checked.
struct StartArgs {
    mechanism: String,
    payload: Vec<u8>,
    as_string: bool,
    skip_empty: bool,
}

fn start_args(cmd: &Document) -> Result<StartArgs, CommandError> {
    let (mut mechanism, mut data, mut skip_empty) = (None, None, false);
    for (k, v) in cmd.iter().skip(1) {
        let path = format!("{SASL_START}.{k}");
        match k {
            "mechanism" => match v {
                Value::String(m) => mechanism = Some(m.clone()),
                other => return Err(wrong_type(&path, other, "string")),
            },
            "payload" => data = Some(payload(v)?),
            "autoAuthorize" => {
                truthy(v).ok_or_else(|| wrong_types(&path, v, &AUTO_AUTHORIZE_TYPES))?;
            }
            "options" => match v {
                Value::Document(o) => {
                    skip_empty = o.get("skipEmptyExchange").and_then(truthy).unwrap_or(false);
                }
                other => return Err(wrong_type(&path, other, "object")),
            },
            _ => {}
        }
    }
    let mechanism = mechanism.ok_or_else(|| missing(SASL_START, "mechanism"))?;
    let (payload, as_string) = data.ok_or_else(|| missing(SASL_START, "payload"))?;
    Ok(StartArgs { mechanism, payload, as_string, skip_empty })
}

/// `saslStart` on database `db`; a new conversation replaces the one in progress.
fn sasl_start<B: Backend + ?Sized>(
    state: &mut AuthState,
    db: &str,
    cmd: &Document,
    backend: &mut B,
) -> Result<Document, CommandError> {
    let args = start_args(cmd)?;
    state.conversation = None;
    state.aws = None;
    state.oidc = None;
    state.gss = None;
    let mech = sasl::start_mechanism(&args.mechanism, db, &state.mechanisms)
        .map_err(|e| sasl_error(&e))?;
    if mech == SaslMechanism::Aws {
        state.attempt = Some((UserName::new("", db), mech.name().to_owned()));
        let failed = |_| sasl_error(&SaslError::AuthenticationFailed);
        let host = aws::sts_host(&backend.aws_sts_url()).map_err(failed)?;
        let mut random = [0u8; aws::NONCE_LEN];
        backend.secure_random(&mut random)?;
        let (server, reply) = aws::Server::start(&args.payload, random, &host).map_err(failed)?;
        state.aws = Some((server, args.as_string));
        return Ok(conversation_reply(false, reply, args.as_string));
    }
    if mech == SaslMechanism::Oidc {
        state.attempt = Some((UserName::new("", db), mech.name().to_owned()));
        let failed = |_| sasl_error(&SaslError::AuthenticationFailed);
        return match oidc::read_message(&args.payload).map_err(failed)? {
            oidc::First::Jwt(jwt) => {
                oidc_login(state, &jwt, backend)?;
                Ok(conversation_reply(true, Vec::new(), args.as_string))
            }
            oidc::First::Ask(name) => {
                let providers = backend.oidc_providers();
                let reply = oidc::provider_reply(&providers, name.as_deref()).map_err(failed)?;
                state.oidc = Some(args.as_string);
                Ok(conversation_reply(false, reply, args.as_string))
            }
        };
    }
    if mech == SaslMechanism::Gssapi {
        state.attempt = Some((UserName::new("", db), mech.name().to_owned()));
        let failed = |_| sasl_error(&SaslError::AuthenticationFailed);
        let mut confounder = [0u8; 16];
        backend.secure_random(&mut confounder)?;
        let now = i64::try_from(backend.now_ms() / 1000).unwrap_or(i64::MAX);
        let keys = backend.kerberos_keys();
        let accepted = kerberos::accept(&args.payload, &keys, now, confounder).map_err(failed)?;
        state.attempt = Some((accepted.user.clone(), mech.name().to_owned()));
        let mut context = accepted.context;
        // With mutual authentication the AP-REP goes first and the offer after the client's
        // empty answer; without it, the offer at once (RFC 4752).
        let (reply, offered) = match accepted.reply {
            Some(rep) => (rep, false),
            None => (context.wrap(&kerberos::layer_offer()).map_err(failed)?, true),
        };
        state.gss = Some((context, accepted.user, offered, args.as_string));
        return Ok(conversation_reply(false, reply, args.as_string));
    }
    if mech == SaslMechanism::Plain {
        let (name, roles) = plain_login(state, db, &args.payload, backend)?;
        admit(state, backend, name, mech, roles)?;
        return Ok(conversation_reply(true, Vec::new(), args.as_string));
    }
    let Some(scram) = mech.scram() else {
        // X.509: the certificate is the whole proof.
        let name =
            sasl::x509_user(db, None, state.peer_user.as_deref()).map_err(|e| sasl_error(&e))?;
        state.attempt = Some((name.clone(), mech.name().to_owned()));
        let (name, groups) = x509_roles(state, backend, name, true)?;
        admit(state, backend, name, mech, groups)?;
        return Ok(conversation_reply(true, Vec::new(), args.as_string));
    };
    let (first, name) = sasl::scram_user(db, &args.payload).map_err(|e| sasl_error(&e))?;
    state.attempt = Some((name.clone(), mech.name().to_owned()));
    let user = login_user(backend, &name)?;
    let mut random = [0u8; SERVER_NONCE_BYTES];
    backend.secure_random(&mut random)?;
    let nonce = sasl::server_nonce(&random);
    let (conv, reply) = Conversation::start_scram(scram, &first, user, &nonce, args.skip_empty)
        .map_err(|e| sasl_error(&e))?;
    state.conversation = Some((conv, args.as_string));
    Ok(conversation_reply(false, reply, args.as_string))
}

/// `saslContinue`.
fn sasl_continue<B: Backend + ?Sized>(
    state: &mut AuthState,
    cmd: &Document,
    backend: &mut B,
) -> Result<Document, CommandError> {
    let (mut id, mut data) = (None, None);
    for (k, v) in cmd.iter().skip(1) {
        match k {
            "conversationId" => match v {
                Value::Int32(n) => id = Some(*n),
                other => {
                    return Err(wrong_type(&format!("{SASL_CONTINUE}.{k}"), other, "int"));
                }
            },
            "payload" => data = Some(payload(v)?),
            _ => {}
        }
    }
    let id = id.ok_or_else(|| missing(SASL_CONTINUE, "conversationId"))?;
    let (bytes, _) = data.ok_or_else(|| missing(SASL_CONTINUE, "payload"))?;
    let no_state = || sasl_error(&SaslError::NoConversation);
    if let Some((mut context, user, offered, as_string)) = state.gss.take() {
        if id != CONVERSATION_ID {
            state.gss = Some((context, user, offered, as_string));
            return Err(no_state());
        }
        let failed = |_| sasl_error(&SaslError::AuthenticationFailed);
        if !offered {
            let offer = context.wrap(&kerberos::layer_offer()).map_err(failed)?;
            state.gss = Some((context, user, true, as_string));
            return Ok(conversation_reply(false, offer, as_string));
        }
        let answer = context.unwrap(&bytes).map_err(failed)?;
        kerberos::layer_answer(&answer, &user).map_err(failed)?;
        if login_user(backend, &user)?.is_none() {
            return Err(sasl_error(&SaslError::AuthenticationFailed));
        }
        admit(state, backend, user, SaslMechanism::Gssapi, None)?;
        return Ok(conversation_reply(true, Vec::new(), as_string));
    }
    if let Some(as_string) = state.oidc.take() {
        if id != CONVERSATION_ID {
            state.oidc = Some(as_string);
            return Err(no_state());
        }
        let failed = |_| sasl_error(&SaslError::AuthenticationFailed);
        let oidc::First::Jwt(jwt) = oidc::read_message(&bytes).map_err(failed)? else {
            return Err(sasl_error(&SaslError::AuthenticationFailed));
        };
        oidc_login(state, &jwt, backend)?;
        return Ok(conversation_reply(true, Vec::new(), as_string));
    }
    if let Some((server, as_string)) = state.aws.take() {
        if id != CONVERSATION_ID {
            state.aws = Some((server, as_string));
            return Err(no_state());
        }
        let name = aws_login(&server, &bytes, backend)?;
        state.attempt = Some((name.clone(), SaslMechanism::Aws.name().to_owned()));
        admit(state, backend, name, SaslMechanism::Aws, None)?;
        return Ok(conversation_reply(true, Vec::new(), as_string));
    }
    let (mut conv, as_string) = match state.conversation.take() {
        Some(c) if id == CONVERSATION_ID => c,
        other => {
            state.conversation = other;
            return Err(no_state());
        }
    };
    // The step that checks the proof: a user or an address past its failed attempts fails it as a wrong password
    // does (`Authentication failed.` at `saslContinue`), right password or not, and without verifying it.
    let now = backend.wall_ms();
    let attempt = state.attempt.as_ref().map(|(name, _)| name.clone());
    if let Some(name) = &attempt
        && state.password_refused(name, now)
    {
        state.password_checked(name, false, now);
        return Err(sasl_error(&SaslError::AuthenticationFailed));
    }
    let step = conv.step(&bytes);
    if let (Some(name), Err(SaslError::AuthenticationFailed)) = (&attempt, &step) {
        state.password_checked(name, false, now);
    }
    match step.map_err(|e| sasl_error(&e))? {
        Step::Continue(reply) => {
            state.conversation = Some((conv, as_string));
            Ok(conversation_reply(false, reply, as_string))
        }
        Step::Done { payload, user } => {
            if let Some(name) = &attempt {
                state.password_checked(name, true, now);
            }
            admit(state, backend, user, conv_mechanism(&conv), None)?;
            Ok(conversation_reply(true, payload, as_string))
        }
    }
}

fn conv_mechanism(conv: &Conversation) -> SaslMechanism {
    match conv.mechanism() {
        teseladb_auth::scram::Mechanism::ScramSha1 => SaslMechanism::ScramSha1,
        teseladb_auth::scram::Mechanism::ScramSha256 => SaslMechanism::ScramSha256,
    }
}

/// The roles of an X.509 user: with LDAP authorization its LDAP groups, without its
/// document in `$external` being read or needed, whatever `useInternalAuthzForX509` says
/// (measured on the enterprise reference server 9.0.4, 013 FR-033); otherwise its document, which
/// must exist.
fn x509_roles<B: Backend + ?Sized>(
    state: &AuthState,
    backend: &mut B,
    name: UserName,
    via_sasl: bool,
) -> Result<(UserName, Option<Vec<RoleName>>), CommandError> {
    // A member's certificate, while `clusterAuthMode` takes them, is `__system` (measured on
    // a reference replica set member 9.0.4 with `sendX509` and `x509`).
    if state.peer_member && state.members_by_x509 {
        return Ok((UserName::new(INTERNAL_USER, LOCAL_DB), None));
    }
    if let Some(groups) = backend.ldap_groups(&name.user)? {
        return Ok((name, Some(groups)));
    }
    let exists = login_user(backend, &name)?.is_some();
    let name = sasl::x509_found(name, exists, via_sasl).map_err(|e| sasl_error(&e))?;
    Ok((name, None))
}

/// `authenticate`: only X.509 (any other mechanism fails as on the reference server 9.0).
fn authenticate<B: Backend + ?Sized>(
    state: &mut AuthState,
    db: &str,
    cmd: &Document,
    backend: &mut B,
) -> Result<Document, CommandError> {
    let (mut mechanism, mut requested) = (None, None);
    for (k, v) in cmd.iter().skip(1) {
        let path = format!("{AUTHENTICATE}.{k}");
        match (k, v) {
            ("mechanism", Value::String(m)) => mechanism = Some(m.clone()),
            ("user", Value::String(u)) => requested = Some(u.clone()),
            ("mechanism" | "user", other) => return Err(wrong_type(&path, other, "string")),
            _ => {}
        }
    }
    let mechanism = mechanism.ok_or_else(|| missing(AUTHENTICATE, "mechanism"))?;
    if SaslMechanism::from_name(&mechanism) != Some(SaslMechanism::X509) {
        return Err(sasl_error(&SaslError::AuthenticationFailed));
    }
    let name = sasl::x509_user(db, requested.as_deref(), state.peer_user.as_deref())
        .map_err(|e| sasl_error(&e))?;
    state.attempt = Some((name.clone(), SaslMechanism::X509.name().to_owned()));
    // The answer names the certificate's user, also when it logs in as `__system` (measured).
    let shown = name.clone();
    let (name, groups) = x509_roles(state, backend, name, false)?;
    admit(state, backend, name, SaslMechanism::X509, groups)?;
    Ok(Document::new().with("dbname", shown.db).with("user", shown.user).with("ok", 1.0))
}

/// Runs authentication command `name` (one of [`is_auth_command`]) on database `db`.
pub fn run<B: Backend + ?Sized>(
    state: &mut AuthState,
    db: &str,
    cmd: &Document,
    backend: &mut B,
) -> Result<Document, CommandError> {
    match cmd.iter().next().map_or("", |(k, _)| k) {
        SASL_START => sasl_start(state, db, cmd, backend),
        SASL_CONTINUE => sasl_continue(state, cmd, backend),
        _ => authenticate(state, db, cmd, backend),
    }
}
