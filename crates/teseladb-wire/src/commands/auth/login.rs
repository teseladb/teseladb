//! Logins without a SASL conversation on this connection: `speculativeAuthenticate` in `hello`, and the logins the
//! other ports run with their own credentials (OIDC, SCRAM proven elsewhere, API keys, AWS, PLAIN), each failing as
//! the reference server fails a login.

use super::*;

/// A stored user or role the reference server would not use fails a login as any other failure does
/// (measured on the reference server 9.0.4: `hello` names the fault, `saslStart` does not); errors
/// of the node itself go through.
pub(super) fn login_fault(e: CommandError) -> CommandError {
    match STORED_FAULTS.contains(&e.code.code) {
        true => sasl_error(&SaslError::AuthenticationFailed),
        false => e,
    }
}

/// User `name` acquired for a login: see [`acquire`] and [`login_fault`]. The login reads the
/// node's copy of the users once the node holds its authorization lease, as a command does (013
/// FR-012): a node whose copy was behind a user made on another node answered that user's
/// `saslStart` with `AuthenticationFailed` (the Ruby driver's runner, 026 drivers' battery,
/// 7-12-2026).
pub(super) fn login_user<B: Backend + ?Sized>(
    backend: &mut B,
    name: &UserName,
) -> Result<Option<User>, CommandError> {
    // A login reads the users: without the lease it names them.
    super::super::authorize::await_lease(backend, true)?;
    acquire(backend, name).map_err(login_fault)
}

/// The codes of a stored user or role document the reference server would not use.
const STORED_FAULTS: [i32; 10] = [
    teseladb_auth::users::BAD_VALUE,
    teseladb_auth::users::UNSUPPORTED_FORMAT,
    teseladb_auth::users::INVALID_UUID,
    teseladb_auth::users::EXPECTED_OBJECT,
    teseladb_auth::users::BAD_ITERATION_COUNT,
    teseladb_auth::users::MISSING_SALT,
    teseladb_auth::users::MISSING_SERVER_KEY,
    teseladb_auth::users::MISSING_STORED_KEY,
    teseladb_auth::users::CREDENTIALS_INVALID,
    teseladb_auth::users::MISSING_FIELD,
];

/// User `name` as the reference server acquires it to log in: its document and the roles it
/// inherits, so that a stored user or role it would not use is an error with the reference server's
/// code and words (measured on `hello` with `saslSupportedMechs`).
pub fn acquire<B: Backend + ?Sized>(
    backend: &mut B,
    name: &UserName,
) -> Result<Option<User>, CommandError> {
    let user = backend.user(name)?;
    if let Some(u) = &user {
        super::super::roles::user_inherited(backend, u)?;
    }
    Ok(user)
}

/// The `speculativeAuthenticate` of `hello`, already validated: its `saslStart` or
/// `authenticate` run on its `db`. The reply without `ok`, or `None` if it failed: the field is
/// then left out of `hello` and the client authenticates the usual way (measured).
pub fn speculative<B: Backend + ?Sized>(
    state: &mut AuthState,
    spec: &Document,
    backend: &mut B,
) -> Option<Document> {
    let Some(Value::String(db)) = spec.get("db") else { return None };
    let db = db.clone();
    let mut cmd = spec.clone();
    cmd.remove("db");
    let name = cmd.iter().next().map(|(k, _)| k.to_owned())?;
    crate::generic::check_unknown_fields(&cmd, &name).ok()?;
    let result = match name.as_str() {
        SASL_START => sasl_start(state, &db, &cmd, backend),
        _ => authenticate(state, &db, &cmd, backend),
    };
    let mut doc = result.ok()?;
    doc.remove("ok");
    Some(doc)
}

/// OIDC with the access token `jwt` (013 FR-025): the token checked against its
/// provider's JWKS (read again once for a key it does not know), then the user logged in with the
/// roles of its authorization claim, or with its document in `$external` without one. Every
/// failure is `Authentication failed.`, as the enterprise reference server 9.0.4 answers it.
pub(super) fn oidc_login<B: Backend + ?Sized>(
    state: &mut AuthState,
    jwt: &str,
    backend: &mut B,
) -> Result<(), CommandError> {
    let failed = || sasl_error(&SaslError::AuthenticationFailed);
    let token = oidc::Token::parse(jwt).map_err(|_| failed())?;
    let providers = backend.oidc_providers();
    let now = i64::try_from(backend.now_ms() / 1000).unwrap_or(i64::MAX);
    let keys = backend.oidc_keys(&token.issuer, false).map_err(|_| failed())?;
    let resource = state.oidc_resource.as_deref();
    let identity = match token.verify_for(&providers, &keys, now, resource) {
        Err(e) if e.0.starts_with("Unknown JWT keyId") => {
            let keys = backend.oidc_keys(&token.issuer, true).map_err(|_| failed())?;
            token.verify_for(&providers, &keys, now, resource)
        }
        other => other,
    }
    .map_err(|_| failed())?;
    state.attempt = Some((identity.user.clone(), SaslMechanism::Oidc.name().to_owned()));
    if identity.roles.is_none() && login_user(backend, &identity.user)?.is_none() {
        return Err(failed());
    }
    admit(state, backend, identity.user, SaslMechanism::Oidc, identity.roles)
}

/// The SCRAM-SHA-256 credentials of user `name`, for a port that runs the SCRAM exchange itself (the port of the BI
/// tools, 025 FR-071): `None` for a user that does not exist, has none or whose document does not read.
pub fn scram_sha256_credentials<B: Backend + ?Sized>(
    backend: &mut B,
    name: &UserName,
) -> Option<teseladb_auth::scram::Credentials> {
    login_user(backend, name).ok().flatten().and_then(|u| u.scram_sha256)
}

/// Logs in user `name`, whose SCRAM-SHA-256 proof a port checked itself against
/// [`scram_sha256_credentials`] (025 FR-071): the same admission as a login of the drivers' port, with the user's
/// `authenticationRestrictions`, its tenant's state and access list. `proved` false records a failed attempt of the
/// port, which answers its client by its own protocol.
///
/// # Errors
///
/// `Authentication failed.` when the proof failed or the user is not let in.
pub fn scram_proven_login<B: Backend + ?Sized>(
    state: &mut AuthState,
    name: UserName,
    proved: bool,
    backend: &mut B,
) -> Result<(), CommandError> {
    state.attempt = Some((name.clone(), SaslMechanism::ScramSha256.name().to_owned()));
    if !proved || login_user(backend, &name)?.is_none() {
        return Err(sasl_error(&SaslError::AuthenticationFailed));
    }
    admit(state, backend, name, SaslMechanism::ScramSha256, None)
}

/// Logs in with API key `key` (019 FR-015, FR-017): the key found by its SHA-256, not expired,
/// its user still there and let in from the connection's addresses, and the roles of the key the
/// user still holds as the connection's roles. Every failure is `Authentication failed.`. The key
/// found, for its last use.
pub fn api_key_login<B: Backend + ?Sized>(
    state: &mut AuthState,
    key: &str,
    backend: &mut B,
) -> Result<teseladb_auth::apikey::ApiKey, CommandError> {
    use teseladb_auth::apikey::{self, ApiKey};
    let failed = || sasl_error(&SaslError::AuthenticationFailed);
    if !apikey::is_key(key) {
        return Err(failed());
    }
    let id = teseladb_meta::security::string_id(&apikey::hash_hex(key));
    let doc = backend.principal_by_id(teseladb_meta::security::Principal::ApiKey, &id)?;
    let doc = doc.ok_or_else(failed)?;
    let raw = teseladb_bson::RawDoc::from_bytes(&doc).map_err(|_| failed())?;
    let found = ApiKey::from_document(&Document::from(raw)).map_err(|_| failed())?;
    let name = UserName::new(found.user.as_str(), found.db.as_str());
    state.attempt = Some((name.clone(), SaslMechanism::ApiKey.name().to_owned()));
    let now = i64::try_from(backend.wall_ms()).unwrap_or(i64::MAX);
    if found.expired(now) {
        return Err(failed());
    }
    let Some(user) = login_user(backend, &name)? else { return Err(failed()) };
    admit(state, backend, name, SaslMechanism::ApiKey, None)?;
    if let Some(u) = state.user.as_mut() {
        u.roles = Some(found.effective_roles(&user.roles));
    }
    Ok(found)
}

/// The end of AWS IAM (013 FR-025): the client's signed request goes to the STS, whose
/// answer names the user, which must exist in `$external`. Every failure is `Authentication
/// failed.`, as the enterprise reference server 9.0.4 answers it.
pub(super) fn aws_login<B: Backend + ?Sized>(
    server: &aws::Server,
    payload: &[u8],
    backend: &mut B,
) -> Result<UserName, CommandError> {
    let failed = || sasl_error(&SaslError::AuthenticationFailed);
    let req = server.request(payload).map_err(|_| failed())?;
    // An STS that cannot be reached is a failed login too; the node logs why.
    let (status, body) = backend.aws_sts(&req).map_err(|_| failed())?;
    let arn = aws::caller(status, &body).map_err(|_| failed())?;
    let name = UserName::new(arn, EXTERNAL_DB);
    if login_user(backend, &name)?.is_none() {
        return Err(failed());
    }
    Ok(name)
}

/// PLAIN (013 FR-025): on `$external` the LDAP server checks the password and the user must
/// exist in `$external`, unless the node authorizes by LDAP groups (FR-026): then the groups are
/// its roles and its document, if any, is not read. On another database the password is checked
/// against the user's SCRAM credentials. Measured on the enterprise reference server 9.0.4; any
/// failure is `Authentication failed.`.
pub(super) fn plain_login<B: Backend + ?Sized>(
    state: &mut AuthState,
    db: &str,
    payload: &[u8],
    backend: &mut B,
) -> Result<(UserName, Option<Vec<RoleName>>), CommandError> {
    let failed = || sasl_error(&SaslError::AuthenticationFailed);
    let p = teseladb_auth::plain::parse(payload).map_err(|_| failed())?;
    let name = UserName::new(p.user.as_str(), db);
    state.attempt = Some((name.clone(), SaslMechanism::Plain.name().to_owned()));
    // A user or an address past its failed attempts fails as a wrong password does, without the password being
    // checked (nor sent to the LDAP server).
    let now = backend.wall_ms();
    if state.password_refused(&name, now) {
        state.password_checked(&name, false, now);
        return Err(failed());
    }
    if db == EXTERNAL_DB {
        let answer = match backend.ldap_login(&p.user, &p.password)? {
            LdapLogin::Authorized(roles) => Ok((name.clone(), Some(roles))),
            LdapLogin::LoggedIn if login_user(backend, &name)?.is_some() => {
                Ok((name.clone(), None))
            }
            LdapLogin::LoggedIn | LdapLogin::Refused => Err(failed()),
        };
        state.password_checked(&name, answer.is_ok(), now);
        return answer;
    }
    let ok = login_user(backend, &name)?
        .is_some_and(|u| teseladb_auth::plain::check_local(&u, &p.password));
    state.password_checked(&name, ok, now);
    if ok { Ok((name, None)) } else { Err(failed()) }
}
