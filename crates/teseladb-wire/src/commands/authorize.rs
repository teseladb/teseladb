//! Authorization of each command (013 FR-011, T023): the user's privileges from its roles in
//! Group 0, the table of `teseladb_auth::authz_rules`, the cursors of the node for `getMore` and
//! `killCursors`, and the reference server 9.0.4's `Unauthorized` messages (measured on the
//! reference router).

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Check, Target};
use teseladb_auth::authz_rules::{self, Subject};
use teseladb_auth::privileges::Privilege;
use teseladb_auth::users::RoleName;
use teseladb_bson::{Document, Value};

use super::roles::Graph;
use super::{Backend, Shared, display, lock};
use crate::connection::{Connection, Request};
use crate::error::{CommandError, NOT_PRIMARY_OR_SECONDARY, UNAUTHORIZED};

/// Bytes from which the reference server shortens a string it quotes in a message (measured: 159
/// stay whole, 160 are cut).
pub const QUOTE_CUT_FROM: usize = 160;
/// Bytes a shortened string keeps, before `...`.
pub const QUOTE_KEEP: usize = 150;
/// What the reference server writes for a password it quotes.
pub const REDACTED: &str = "xxx";
/// The commands whose `pwd` the reference server hides in its messages.
const WITH_PASSWORD: [&str; 2] = ["createUser", "updateUser"];
/// The answer of a node without an authorization lease: drivers take the code as a node that is
/// recovering and send the command to another (D-073).
pub const LEASE_LOST: &str = "node is recovering: its copy of the users and roles may be behind and it authorizes nothing until it catches up";
/// The same answer of a node that does not authorize (`--insecure`), whose lease covers its copy of
/// the catalog (007 FR-001): there are no users or roles to be behind on.
pub const CATALOG_BEHIND: &str = "node is recovering: its copy of the catalog may be behind and it runs no command until it catches up";
/// The field the reference server hides.
const PASSWORD_FIELD: &str = "pwd";

/// Authorizes `req` on `conn` and returns the user's privileges, or `None` when the node does not
/// authorize (`--insecure`, as a reference server without `--auth`). Also sets whether the
/// connection may skip the default time limit (`bypassDefaultMaxTimeMS` on the cluster).
pub fn authorize<B: Backend + ?Sized>(
    conn: &mut Connection,
    req: &Request,
    name: &str,
    backend: &mut B,
    shared: &Shared,
) -> Result<Option<Vec<Privilege>>, CommandError> {
    let (privileges, roles) = match resolve(conn, backend)? {
        Resolved::NotRequired => return Ok(None),
        // Only the commands open before authentication get here.
        Resolved::Unauthenticated => return Ok(Some(Vec::new())),
        Resolved::User { privileges, roles } => (privileges, roles),
    };
    let Some(auth) = conn.auth.user.clone() else { return Ok(Some(Vec::new())) };
    let who = auth.name.clone();
    conn.bypass_default_max_time =
        authz::allows(&privileges, &Target::Cluster, ActionType::BypassDefaultMaxTimeMS);
    let cmd = by_name(backend, &req.db, &req.command)?;
    let subject = Subject { user: &who, roles: &roles };
    let check = authz_rules::check(name, &req.db, &cmd, &subject);
    let owner = who.to_string();
    match &check {
        Check::GetMore { id, .. } => {
            let found = lock(shared).cursors.get(*id).map(|c| c.owner.clone());
            match found {
                None => return Ok(Some(privileges)),
                Some(o) if o.as_deref() != Some(owner.as_str()) => {
                    let msg = format!(
                        "cursor id {id} was not created by the authenticated user :: caused by :: User not authorized to access cursor"
                    );
                    return Err(CommandError::new(UNAUTHORIZED, msg));
                }
                Some(_) if !check.passes(&privileges, true) => {
                    let msg = format!("not authorized for getMore with cursor id {id}");
                    return Err(CommandError::new(UNAUTHORIZED, msg));
                }
                Some(_) => return Ok(Some(privileges)),
            }
        }
        Check::KillCursors { ids, .. } => {
            let g = lock(shared);
            let own = ids.iter().all(|id| {
                g.cursors.get(*id).is_none_or(|c| c.owner.as_deref() == Some(owner.as_str()))
            });
            drop(g);
            if !check.passes(&privileges, own) {
                return Err(unauthorized(req));
            }
        }
        _ if !check.passes(&privileges, true) => return Err(unauthorized(req)),
        _ => {}
    }
    // `rawData` also asks for `performRawDataOperations` on the collection (measured on
    // a reference replica set member 9.0.4 with authentication on 02-11-2026: `find` alone, or the
    // action alone, is refused with 13).
    let raw = matches!(cmd.get("rawData"), Some(Value::Boolean(true)));
    if raw
        && let Some((_, Value::String(coll))) = cmd.iter().next()
        && !authz::allows(
            &privileges,
            &Target::collection(&req.db, coll),
            ActionType::PerformRawDataOperations,
        )
    {
        return Err(unauthorized(req));
    }
    Ok(Some(privileges))
}

/// The privileges of the user of `conn`: none when the node does not authorize, an empty list before
/// authentication. It waits up to one lease for the node's authorization lease, as [`authorize`]
/// does. A route that runs no command (026 FR-099, `POST /v1/embeddings`) authorizes with them.
///
/// # Errors
///
/// `NotPrimaryOrSecondary` without the lease, or the error of reading the user's roles.
pub fn privileges_of<B: Backend + ?Sized>(
    conn: &Connection,
    backend: &mut B,
) -> Result<Option<Vec<Privilege>>, CommandError> {
    Ok(match resolve(conn, backend)? {
        Resolved::NotRequired => None,
        Resolved::Unauthenticated => Some(Vec::new()),
        Resolved::User { privileges, .. } => Some(privileges),
    })
}

/// Who the user of a connection is, for the authorization.
enum Resolved {
    /// The node does not authorize.
    NotRequired,
    /// No user signed in yet.
    Unauthenticated,
    /// A user, with its privileges and the roles it holds directly.
    User { privileges: Vec<Privilege>, roles: Vec<RoleName> },
}

/// Waits for this node's authorization lease (013 FR-012): with it, the node's copy of the users,
/// roles and catalog holds every change the fence passed. A lease that lapsed may be on its way:
/// on a loaded machine its renewal comes late. The wait lasts up to one lease, then the command is
/// refused as a node cut off from Group 0 refuses it (DV-098). The refusal names the users and roles
/// when the node authorizes (`users`), and the catalog when it does not (F012).
pub(crate) fn await_lease<B: Backend + ?Sized>(
    backend: &mut B,
    users: bool,
) -> Result<(), CommandError> {
    let give_up = backend.now_ms().saturating_add(teseladb_auth::fence::AUTH_LEASE_MS);
    while !backend.authorization_lease() {
        if backend.now_ms() >= give_up || !backend.pause() {
            let behind = if users { LEASE_LOST } else { CATALOG_BEHIND };
            return Err(CommandError::new(NOT_PRIMARY_OR_SECONDARY, behind));
        }
    }
    Ok(())
}

/// [`privileges_of`] with the user's direct roles, which [`authorize`] checks the command against.
fn resolve<B: Backend + ?Sized>(
    conn: &Connection,
    backend: &mut B,
) -> Result<Resolved, CommandError> {
    // Also without authorization: the lease says this node's copy of the catalog holds every
    // change the fence passed, and a node whose copy was behind wrote without a validator
    // `collMod` had set and answered on another node (007 FR-001).
    await_lease(backend, conn.auth.required)?;
    if !conn.auth.required {
        return Ok(Resolved::NotRequired);
    }
    let Some(auth) = conn.auth.user.as_ref() else { return Ok(Resolved::Unauthenticated) };
    let roles = auth.direct_roles(&mut *backend)?;
    let mut privileges = Graph::new(&mut *backend).inherit(&roles, None)?.privileges;
    // What the tenants share is the default tenant's to administer (013 FR-024).
    if auth.tenant != teseladb_meta::tenants::DEFAULT_TENANT {
        privileges = teseladb_auth::privileges::of_tenant(privileges);
    }
    Ok(Resolved::User { privileges, roles })
}

/// The command with a collection given by its UUID named instead, as the reference server resolves
/// it before authorizing; the command itself when its first field is not a UUID of a collection of
/// `db`.
fn by_name<B: Backend + ?Sized>(
    backend: &mut B,
    db: &str,
    cmd: &Document,
) -> Result<Document, CommandError> {
    let Some((field, Value::Binary { subtype: 4, bytes })) = cmd.iter().next() else {
        return Ok(cmd.clone());
    };
    let found = backend
        .collections()?
        .into_iter()
        .find(|(ns, c)| ns.db == db && c.uuid.as_slice() == bytes.as_slice());
    let Some((ns, _)) = found else { return Ok(cmd.clone()) };
    let mut out = Document::new();
    for (k, v) in cmd.iter() {
        if k == field {
            out.push(k, ns.coll.as_str());
        } else {
            out.push(k, v.clone());
        }
    }
    Ok(out)
}

/// `Unauthorized` for `req`: the command as it came in the body of the message, without the
/// fields that came as document sequences, with long strings cut and the password hidden.
pub fn unauthorized(req: &Request) -> CommandError {
    use super::embedding_providers::{KEY_FIELDS, SET_EMBEDDING_PROVIDER};
    let hide = WITH_PASSWORD.contains(&req.name());
    // The keys of an embedding provider never leave in an answer (026 FR-063).
    let keys = req.name() == SET_EMBEDDING_PROVIDER;
    let mut body = Document::new();
    for (k, v) in req.command.iter() {
        if req.sequences.iter().any(|s| s == k) {
            continue;
        }
        if (hide && k == PASSWORD_FIELD) || (keys && KEY_FIELDS.contains(&k)) {
            body.push(k, REDACTED);
        } else {
            body.push(k, quoted(v));
        }
    }
    let msg = format!(
        "not authorized on {} to execute command {}",
        req.db,
        display(&Value::Document(body))
    );
    CommandError::new(UNAUTHORIZED, msg)
}

/// `v` with each string of [`QUOTE_CUT_FROM`] bytes or more cut to [`QUOTE_KEEP`] and `...`.
/// The reference server cuts at the byte even inside a character, which leaves the reply with
/// invalid UTF-8; this cuts at the last character boundary before it (DV-044).
fn quoted(v: &Value) -> Value {
    match v {
        Value::String(s) if s.len() >= QUOTE_CUT_FROM => {
            let mut end = QUOTE_KEEP;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            Value::String(format!("{}...", &s[..end]))
        }
        Value::Document(d) => {
            let mut out = Document::new();
            for (k, x) in d.iter() {
                out.push(k, quoted(x));
            }
            Value::Document(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(quoted).collect()),
        other => other.clone(),
    }
}

/// The privileges `listDatabases` filters its answer with, or `None` to list every database:
/// without authorization, with `authorizedDatabases: false` (which the check already asked
/// `listDatabases` for), or with `listDatabases` on the cluster and no `authorizedDatabases: true`.
pub fn database_filter<B: Backend + ?Sized>(backend: &B, cmd: &Document) -> Option<Vec<Privilege>> {
    let privileges = backend.privileges()?;
    match cmd.get("authorizedDatabases") {
        Some(Value::Boolean(false)) => None,
        Some(Value::Boolean(true)) => Some(privileges),
        _ if authz::allows(&privileges, &Target::Cluster, ActionType::ListDatabases) => None,
        _ => Some(privileges),
    }
}

/// The privileges `listCollections` on `db` filters its answer with, or `None` to list every
/// collection: only with `nameOnly` and `authorizedCollections` and without `listCollections` on
/// the database.
pub fn collection_filter<B: Backend + ?Sized>(
    backend: &B,
    db: &str,
    cmd: &Document,
) -> Option<Vec<Privilege>> {
    let privileges = backend.privileges()?;
    let on = |f: &str| matches!(cmd.get(f), Some(Value::Boolean(true)));
    let all = authz::allows(&privileges, &Target::database(db), ActionType::ListCollections);
    (on("nameOnly") && on("authorizedCollections") && !all).then_some(privileges)
}

/// Whether a filter of [`collection_filter`] shows collection `coll` of `db`.
pub fn collection_shown(filter: Option<&[Privilege]>, db: &str, coll: &str) -> bool {
    let t = Target::collection(db, coll);
    filter.is_none_or(|p| p.iter().any(|x| x.resource.covers(&t)))
}

/// Whether a filter of [`database_filter`] shows database `db`.
pub fn database_shown(filter: Option<&[Privilege]>, db: &str) -> bool {
    filter.is_none_or(|p| authz::touches(p, db))
}
