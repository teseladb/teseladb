//! The `param` document of each audit action type (013 FR-016), with the fields and order that the
//! reference enterprise server 9.0.4 writes (measured), and the arguments of an authorization check
//! without passwords or document values.

use teseladb_bson::{Document, Value};

use crate::users::{RoleName, UserName};

/// What the reference server writes in place of a password.
pub const PASSWORD_MASK: &str = "xxx";
/// What TeselaDB writes in place of a value of the client's data (DV of 013 FR-016).
pub const VALUE_MASK: &str = "###";
/// The field of a password.
const PASSWORD_FIELD: &str = "pwd";
/// The fields of the keys of an embedding provider (`setEmbeddingProvider`, 026 FR-063), which the audit writes as
/// [`VALUE_MASK`].
const PROVIDER_KEY_FIELDS: [&str; 2] = ["indexingKey", "queryKey"];
/// The field of the database of a command.
const DB_FIELD: &str = "$db";

/// The stage of an index build in `createIndex`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBuildState {
    /// The build began.
    Started,
    /// The build ended and the index is ready.
    Succeeded,
}

impl IndexBuildState {
    /// Its name in `indexBuildState`.
    pub fn name(self) -> &'static str {
        match self {
            IndexBuildState::Started => "IndexBuildStarted",
            IndexBuildState::Succeeded => "IndexBuildSucceeded",
        }
    }
}

fn roles_value(roles: &[RoleName]) -> Value {
    Value::Array(roles.iter().map(RoleName::to_value).collect())
}

fn users_value(users: &[UserName]) -> Value {
    Value::Array(
        users
            .iter()
            .map(|u| {
                Value::Document(
                    Document::new().with("user", u.user.as_str()).with("db", u.db.as_str()),
                )
            })
            .collect(),
    )
}

/// `authenticate`: the user, its database and the mechanism.
pub fn authenticate(user: &UserName, mechanism: &str) -> Document {
    Document::new()
        .with("user", user.user.as_str())
        .with("db", user.db.as_str())
        .with("mechanism", mechanism)
}

/// How a request of the HTTP port came (019 FR-018).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// The REST API.
    Rest,
    /// MCP.
    Mcp,
    /// The port of the BI tools (025 FR-078).
    Sql,
    /// Flight SQL (025 FR-078).
    Flight,
}

impl Transport {
    /// Its name in `transport`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Transport::Rest => "rest",
            Transport::Mcp => "mcp",
            Transport::Sql => "sql",
            Transport::Flight => "flight",
        }
    }
}

/// The command of a statement of the native SQL, whose first value is its text.
pub const SQL_COMMAND: &str = "sql";

/// `sqlStatement` (025 FR-078), a TeselaDB action type: a statement that came by a port of the SQL (the BI tools'
/// or Flight SQL), with its transport, the database of its names without one, its text with its literals as `?`
/// (the port redacts it: this crate does not read SQL) and, when it failed, the SQLSTATE it got. Its user and
/// addresses are the connection's, as for every event; the values of its parameters are never written.
#[must_use]
pub fn sql_statement(
    transport: Transport,
    database: &str,
    redacted_text: &str,
    sql_state: Option<&str>,
) -> Document {
    let mut d = Document::new()
        .with("transport", transport.name())
        .with("db", database)
        .with("statement", redacted_text);
    if let Some(s) = sql_state {
        d.push("sqlState", s);
    }
    d
}

/// `httpRequest` (019 FR-018), a TeselaDB action type: how it came, its method, the route's
/// template (`/databases/{db}/collections/{coll}/find`, never the path with its values) or the
/// JSON-RPC method and tool, the answer's status and the `keyId` of the API key that logged in.
/// Never a body, a token or a key.
#[must_use]
pub fn http_request(
    transport: Transport,
    method: &str,
    route: &str,
    tool: Option<&str>,
    status: u16,
    key_id: Option<&str>,
) -> Document {
    let mut d = Document::new()
        .with("transport", transport.name())
        .with("method", method)
        .with("route", route);
    if let Some(t) = tool {
        d.push("tool", t);
    }
    d.push("status", i32::from(status));
    if let Some(k) = key_id {
        d.push("keyId", k);
    }
    d
}

/// `authCheck`: the command, its namespace and, when given, its arguments without passwords or
/// document values. A command refused because the connection has not authenticated goes
/// without arguments and with the database as namespace (measured).
pub fn auth_check(command: &str, ns: &str, args: Option<&Document>) -> Document {
    let doc = Document::new().with("command", command).with("ns", ns);
    match args {
        Some(a) => doc.with("args", redact_args(a)),
        None => doc,
    }
}

/// The namespace the reference server names in `authCheck`: `db.<first value>` when the command's
/// first value is a non-empty string, else the database.
pub fn auth_check_ns(db: &str, cmd: &Document) -> String {
    match cmd.iter().next() {
        // The first value of `sql` is a statement, not a collection: the namespace is the database (025 FR-078).
        Some((SQL_COMMAND, _)) => db.to_owned(),
        Some((_, Value::String(s))) if !s.is_empty() => format!("{db}.{s}"),
        _ => db.to_owned(),
    }
}

/// A command's arguments as the audit log keeps them: its name, `$db` and every top-level
/// scalar as they came, a password as [`PASSWORD_MASK`], and every value inside a document or
/// an array (documents, filters, updates, pipelines) as [`VALUE_MASK`], with its field names.
pub fn redact_args(cmd: &Document) -> Document {
    let mut out = Document::new();
    for (k, v) in cmd.iter() {
        let kept = match v {
            _ if k == PASSWORD_FIELD => Value::String(PASSWORD_MASK.to_owned()),
            _ if PROVIDER_KEY_FIELDS.contains(&k) => Value::String(VALUE_MASK.to_owned()),
            _ if k == DB_FIELD => v.clone(),
            Value::Document(_) | Value::Array(_) => mask(v),
            other => other.clone(),
        };
        out.push(k, kept);
    }
    out
}

fn mask(v: &Value) -> Value {
    match v {
        Value::Document(d) => {
            let mut out = Document::new();
            for (k, inner) in d.iter() {
                out.push(k, mask(inner));
            }
            Value::Document(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(mask).collect()),
        _ => Value::String(VALUE_MASK.to_owned()),
    }
}

/// `createCollection`, `dropCollection`, `createDatabase` and `dropDatabase`: the namespace.
pub fn namespace(ns: &str) -> Document {
    Document::new().with("ns", ns)
}

/// `createIndex`: the namespace, the index, its specification and the stage of the build.
pub fn create_index(ns: &str, name: &str, spec: &Document, state: IndexBuildState) -> Document {
    Document::new()
        .with("ns", ns)
        .with("indexName", name)
        .with("indexSpec", spec.clone())
        .with("indexBuildState", state.name())
}

/// `dropIndex`: the namespace and the index.
pub fn drop_index(ns: &str, name: &str) -> Document {
    Document::new().with("ns", ns).with("indexName", name)
}

/// `renameCollection`: the old and the new namespace.
pub fn rename_collection(old: &str, new: &str) -> Document {
    Document::new().with("old", old).with("new", new)
}

/// `createUser`: the user and its roles (never its password).
pub fn create_user(user: &UserName, roles: &[RoleName]) -> Document {
    user_fields(user).with("roles", roles_value(roles))
}

/// `dropUser`: the user.
pub fn drop_user(user: &UserName) -> Document {
    user_fields(user)
}

/// `updateUser`: the user, whether its password changed, and its custom data and roles when the
/// command set them.
pub fn update_user(
    user: &UserName,
    password_changed: bool,
    custom_data: Option<&Document>,
    roles: Option<&[RoleName]>,
) -> Document {
    let mut doc = user_fields(user).with("passwordChanged", password_changed);
    if let Some(c) = custom_data {
        doc.push("customData", c.clone());
    }
    if let Some(r) = roles {
        doc.push("roles", roles_value(r));
    }
    doc
}

/// `grantRolesToUser` and `revokeRolesFromUser`: the user and the roles.
pub fn user_roles(user: &UserName, roles: &[RoleName]) -> Document {
    user_fields(user).with("roles", roles_value(roles))
}

fn user_fields(user: &UserName) -> Document {
    Document::new().with("user", user.user.as_str()).with("db", user.db.as_str())
}

fn role_fields(role: &RoleName) -> Document {
    Document::new().with("role", role.role.as_str()).with("db", role.db.as_str())
}

/// `createRole`: the role, the roles it inherits and its privileges, as the command gave them.
pub fn create_role(role: &RoleName, roles: &[RoleName], privileges: &[Value]) -> Document {
    role_fields(role)
        .with("roles", roles_value(roles))
        .with("privileges", Value::Array(privileges.to_vec()))
}

/// `updateRole`: the role and what the command replaced.
pub fn update_role(
    role: &RoleName,
    roles: Option<&[RoleName]>,
    privileges: Option<&[Value]>,
) -> Document {
    let mut doc = role_fields(role);
    if let Some(r) = roles {
        doc.push("roles", roles_value(r));
    }
    if let Some(p) = privileges {
        doc.push("privileges", Value::Array(p.to_vec()));
    }
    doc
}

/// `dropRole`: the role.
pub fn drop_role(role: &RoleName) -> Document {
    role_fields(role)
}

/// `grantRolesToRole` and `revokeRolesFromRole`: the role and the roles.
pub fn role_roles(role: &RoleName, roles: &[RoleName]) -> Document {
    role_fields(role).with("roles", roles_value(roles))
}

/// `grantPrivilegesToRole` and `revokePrivilegesFromRole`: the role and the privileges.
pub fn role_privileges(role: &RoleName, privileges: &[Value]) -> Document {
    role_fields(role).with("privileges", Value::Array(privileges.to_vec()))
}

/// `dropAllUsersFromDatabase` and `dropAllRolesFromDatabase`: the database.
pub fn database(db: &str) -> Document {
    Document::new().with("db", db)
}

/// Why a `logout` happened, as the reference server words it.
pub const DISCONNECTED: &str = "Client has disconnected";

/// `logout`: why, the users before and after, and when they logged in.
pub fn logout(reason: &str, initial: &[UserName], updated: &[UserName], login_ms: i64) -> Document {
    Document::new()
        .with("reason", reason)
        .with("initialUsers", users_value(initial))
        .with("updatedUsers", users_value(updated))
        .with("loginTime", Value::DateTime(login_ms))
}

/// `clientMetadata`: the node's end of the connection and the metadata of the first `hello`.
pub fn client_metadata(local: &Document, metadata: &Document) -> Document {
    Document::new().with("localEndpoint", local.clone()).with("clientMetadata", metadata.clone())
}

/// `startup`: the options the node started with.
pub fn startup(options: &Document) -> Document {
    Document::new().with("startupOptions", options.clone())
}

/// `loadEmbeddingModel` and `dropEmbeddingModel` (026 FR-109, 013 `contracts/audit-log.md`): the
/// model's name, its version, the SHA-256 of its file in lowercase hexadecimal and its origin with
/// its revision.
pub fn embedding_model(name: &str, version: i64, sha256: &[u8; 32], origin: &str) -> Document {
    let hex: String = sha256.iter().map(|b| format!("{b:02x}")).collect();
    Document::new()
        .with("name", name)
        .with("version", Value::Int64(version))
        .with("sha256", hex)
        .with("origin", origin)
}

/// `setEmbeddingProvider` (026 FR-078, 013 `contracts/audit-log.md`): the tenant's name (empty for the default one),
/// the provider's name, its endpoint and the names of the fields that change; never a key.
pub fn embedding_provider(tenant: &str, name: &str, endpoint: &str, changed: &[&str]) -> Document {
    Document::new()
        .with("tenant", tenant)
        .with("name", name)
        .with("endpoint", endpoint)
        .with("changed", Value::Array(changed.iter().map(|c| Value::from(*c)).collect()))
}

/// What happened to an index that sends text out of the cluster (`embeddingIndexChange`'s `operation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexChange {
    /// Created.
    Create,
    /// Its definition changed.
    Update,
    /// Dropped.
    Drop,
}

impl IndexChange {
    /// Its name in the message.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            IndexChange::Create => "create",
            IndexChange::Update => "update",
            IndexChange::Drop => "drop",
        }
    }
}

/// `embeddingIndexChange` (026 FR-078, 013 `contracts/audit-log.md`): the index's namespace and name, what happened to
/// it, the provider's model it embeds with and the provider; only for an index whose texts leave the cluster.
#[must_use]
pub fn embedding_index_change(
    ns: &str,
    index: &str,
    operation: IndexChange,
    model: &str,
    provider: &str,
) -> Document {
    Document::new()
        .with("ns", ns)
        .with("indexName", index)
        .with("operation", operation.name())
        .with("model", model)
        .with("provider", provider)
}

/// Where a model was used outside an index (`embeddingModelUse`'s `source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelUseSource {
    /// `POST /v1/embeddings`.
    Embeddings,
    /// The `$rerank` stage.
    RerankStage,
    /// `rerank()` of the SQL.
    Rerank,
    /// `embed()` of the SQL.
    Embed,
}

impl ModelUseSource {
    /// Its name in the message.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ModelUseSource::Embeddings => "/v1/embeddings",
            ModelUseSource::RerankStage => "$rerank",
            ModelUseSource::Rerank => "rerank",
            ModelUseSource::Embed => "embed",
        }
    }
}

/// `embeddingModelUse` (026 FR-078, 013 `contracts/audit-log.md`): where the model was used, the model, its provider
/// when it has one and the number of texts; never the texts.
#[must_use]
pub fn embedding_model_use(
    source: ModelUseSource,
    model: &str,
    provider: Option<&str>,
    texts: usize,
) -> Document {
    let d = Document::new().with("source", source.name()).with("model", model);
    let d = match provider {
        Some(p) => d.with("provider", p),
        None => d,
    };
    d.with("texts", Value::Int32(i32::try_from(texts).unwrap_or(i32::MAX)))
}

/// `setClusterParameter` (013 FR-031): the parameter, the value it had and the one it has.
#[must_use]
pub fn cluster_parameter(name: &str, previous: Document, value: Document) -> Document {
    Document::new().with("name", name).with("previous", previous).with("value", value)
}

/// `auditConfigure` (013 FR-031): the filter a node had and the one it has.
#[must_use]
pub fn audit_configure(previous: Document, filter: Document) -> Document {
    Document::new().with("previous", previous).with("filter", filter)
}

/// `shutdown`: nothing.
pub fn shutdown() -> Document {
    Document::new()
}
