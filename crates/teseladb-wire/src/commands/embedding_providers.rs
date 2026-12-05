//! The commands of the embedding providers (026 FR-062, FR-063, `contracts/options-metrics.md`, «Forma de los comandos
//! de proveedores y del catálogo»), run on `admin` with the cluster actions `manageEmbeddingProviders` and
//! `getEmbeddingProvider`, on the tenant of the connection or on the one its `$tenant` names (the dispatch resolves it):
//!
//! - `{setEmbeddingProvider: <name>, api, endpoint, models, indexingKey, queryKey, …}` puts the provider in place of
//!   the one of its name, the whole configuration, its keys included; `{setEmbeddingProvider: <name>, clear: true}`
//!   takes it out. The keys arrive only in this command's body: the node seals each with the cluster's archive key
//!   before Group 0 sees it ([`Backend::seal_provider_key`]), and no answer, log line, profile, `currentOp` or audit
//!   record holds them ([`hide_keys`]).
//! - `{getEmbeddingProvider: 1}` lists the providers of the tenant, `{getEmbeddingProvider: 1, name}` the one of that
//!   name (an empty list if there is none), each without its keys and with `indexingKeySet` and `queryKeySet`.

use teseladb_auth::audit::AuditType;
use teseladb_bson::{Document, Value};
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::ModelError;
use teseladb_meta::embedding_providers::{
    DEFAULT_MAX_BATCH_TEXTS, DEFAULT_MAX_BATCH_TOKENS, DEFAULT_MAX_CONNECTIONS, DEFAULT_TIMEOUT_MS,
    KeyUse, MAX_MODELS, MAX_PROVIDERS, ProviderApi, ProviderChange, ProviderConfig, ProviderError,
    ProviderModel, check_config,
};
use teseladb_meta::group0::Group0Error;

use super::{Backend, Ctx};
use crate::error::{BAD_VALUE, CommandError, EMBEDDING_MODEL_IN_USE, INTERNAL_ERROR};

/// `setEmbeddingProvider`.
pub const SET_EMBEDDING_PROVIDER: &str = "setEmbeddingProvider";
/// `getEmbeddingProvider`.
pub const GET_EMBEDDING_PROVIDER: &str = "getEmbeddingProvider";
/// The commands of this module.
pub const NAMES: [&str; 2] = [SET_EMBEDDING_PROVIDER, GET_EMBEDDING_PROVIDER];
/// The fields of `setEmbeddingProvider` that hold a key, which nothing shows.
pub const KEY_FIELDS: [&str; 2] = ["indexingKey", "queryKey"];
/// What a key is shown as where the command is shown.
pub const HIDDEN_KEY: &str = "###";
/// The longest key, in bytes.
pub const MAX_KEY: usize = 8 * 1024;

/// The fields `setEmbeddingProvider` reads; the generic fields of every command (`$`-prefixed, `lsid`, `comment`,
/// `maxTimeMS`, `writeConcern`) are left alone.
const SET_FIELDS: [&str; 12] = [
    SET_EMBEDDING_PROVIDER,
    "clear",
    "api",
    "endpoint",
    "models",
    "rerankModels",
    "indexingKey",
    "queryKey",
    "timeoutMillis",
    "maxBatchTexts",
    "maxBatchTokens",
    "maxConnections",
];
const GENERIC_FIELDS: [&str; 4] = ["lsid", "comment", "maxTimeMS", "writeConcern"];

/// `cmd` with the keys of a `setEmbeddingProvider` as [`HIDDEN_KEY`]; any other command as it came.
#[must_use]
pub fn hide_keys(cmd: &Document) -> Document {
    if cmd.iter().next().is_none_or(|(name, _)| name != SET_EMBEDDING_PROVIDER) {
        return cmd.clone();
    }
    let mut out = Document::new();
    for (k, v) in cmd.iter() {
        let shown = if KEY_FIELDS.contains(&k) { Value::from(HIDDEN_KEY) } else { v.clone() };
        out.push(k, shown);
    }
    out
}

/// Runs the command of `ctx` on the tenant the command runs in; `None` if it is not one of this module's.
pub fn run<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Option<Result<Document, CommandError>> {
    let tenant = ctx.backend.tenant();
    run_in(ctx, tenant)
}

/// Runs the command of `ctx` on the providers of `tenant`: the administration port names the tenant itself, as
/// `teseladb admin embedding provider … --tenant` gives it (FR-101).
pub fn run_in<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    tenant: u32,
) -> Option<Result<Document, CommandError>> {
    let name = ctx.name().to_owned();
    if !NAMES.contains(&name.as_str()) {
        return None;
    }
    if let Err(e) = super::admin::admin_only(&name, ctx.db) {
        return Some(Err(e));
    }
    Some(match name.as_str() {
        SET_EMBEDDING_PROVIDER => set(ctx, tenant),
        _ => get(ctx, tenant),
    })
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

/// A whole number field above 0, or `default` without it.
fn positive(cmd: &Document, field: &str, default: u32) -> Result<u32, CommandError> {
    match super::args::int(cmd, SET_EMBEDDING_PROVIDER, field)? {
        None => Ok(default),
        Some(n) => u32::try_from(n)
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| bad(format!("{SET_EMBEDDING_PROVIDER}.{field} must be above 0"))),
    }
}

/// A whole number of any numeric type, from 0 to 2^32.
fn uint(v: &Value, path: &str) -> Result<u32, CommandError> {
    let whole = match v {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        Value::Double(d) if d.fract() == 0.0 && d.abs() < 1e18 => Some(*d as i64),
        _ => None,
    };
    whole
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| bad(format!("{path} must be a whole number from 0 to 2^32")))
}

fn models_of(cmd: &Document) -> Result<Vec<ProviderModel>, CommandError> {
    let path = format!("{SET_EMBEDDING_PROVIDER}.models");
    let Some(list) = super::args::array(cmd, SET_EMBEDDING_PROVIDER, "models")? else {
        return Ok(Vec::new());
    };
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let Value::Document(m) = v else {
                return Err(bad(format!("{path}.{i} must be a document {{name, dimensions}}")));
            };
            let name = super::args::string(m, &path, "name")?
                .ok_or_else(|| bad(format!("{path}.{i} needs name")))?;
            let dims =
                m.get("dimensions").ok_or_else(|| bad(format!("{path}.{i} needs dimensions")))?;
            let matryoshka = match m.get("matryoshkaDimensions") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|d| uint(d, &format!("{path}.{i}.matryoshkaDimensions")))
                    .collect::<Result<_, _>>()?,
                Some(other) => {
                    return Err(crate::types::wrong_type(
                        &format!("{path}.{i}.matryoshkaDimensions"),
                        other,
                        "array",
                    ));
                }
            };
            Ok(ProviderModel {
                name: name.to_owned(),
                dimensions: uint(dims, &format!("{path}.{i}.dimensions"))?,
                matryoshka_dimensions: matryoshka,
            })
        })
        .collect()
}

fn rerank_of(cmd: &Document) -> Result<Vec<String>, CommandError> {
    let path = format!("{SET_EMBEDDING_PROVIDER}.rerankModels");
    let Some(list) = super::args::array(cmd, SET_EMBEDDING_PROVIDER, "rerankModels")? else {
        return Ok(Vec::new());
    };
    list.iter()
        .map(|v| match v {
            Value::String(s) => Ok(s.clone()),
            other => Err(crate::types::wrong_type(&path, other, "string")),
        })
        .collect()
}

/// A key of the command; never echoed, not even in its errors.
fn key_of<'a>(cmd: &'a Document, field: &str) -> Result<Option<&'a str>, CommandError> {
    match cmd.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= MAX_KEY => Ok(Some(s)),
        Some(Value::String(_)) => Err(bad(format!(
            "{SET_EMBEDDING_PROVIDER}.{field} must hold from 1 to {MAX_KEY} bytes"
        ))),
        Some(_) => Err(bad(format!("{SET_EMBEDDING_PROVIDER}.{field} must be a string"))),
    }
}

/// The configuration the command gives, without its keys.
fn config_of(name: &str, cmd: &Document) -> Result<ProviderConfig, CommandError> {
    let api = super::args::string(cmd, SET_EMBEDDING_PROVIDER, "api")?
        .ok_or_else(|| super::args::missing(SET_EMBEDDING_PROVIDER, "api"))?;
    let api = ProviderApi::parse(api).ok_or_else(|| {
        let forms: Vec<&str> = ProviderApi::ALL.iter().map(|a| a.name()).collect();
        bad(format!("{SET_EMBEDDING_PROVIDER}.api must be one of {}", forms.join(", ")))
    })?;
    let endpoint = super::args::string(cmd, SET_EMBEDDING_PROVIDER, "endpoint")?
        .ok_or_else(|| super::args::missing(SET_EMBEDDING_PROVIDER, "endpoint"))?;
    Ok(ProviderConfig {
        models: models_of(cmd)?,
        rerank_models: rerank_of(cmd)?,
        timeout_ms: positive(cmd, "timeoutMillis", DEFAULT_TIMEOUT_MS)?,
        max_batch_texts: positive(cmd, "maxBatchTexts", DEFAULT_MAX_BATCH_TEXTS)?,
        max_batch_tokens: positive(cmd, "maxBatchTokens", DEFAULT_MAX_BATCH_TOKENS)?,
        max_connections: positive(cmd, "maxConnections", DEFAULT_MAX_CONNECTIONS)?,
        ..ProviderConfig::new(name, api, endpoint)
    })
}

/// Why a provider was refused, in words, with its code.
fn refusal(e: ProviderError, name: &str) -> CommandError {
    let msg = match e {
        ProviderError::TooManyProviders => {
            format!("the tenant has its limit of {MAX_PROVIDERS} embedding providers")
        }
        ProviderError::TooManyModels => {
            format!("a provider has at most {MAX_MODELS} models, its rerank models included")
        }
        ProviderError::RepeatedModel => format!(
            "a model of {name} is named twice, or as a model of another provider of the tenant"
        ),
        ProviderError::InvalidName => {
            "the names of a provider and of its models take from 1 to 128 bytes".to_owned()
        }
        ProviderError::InvalidEndpoint => {
            "endpoint must be an https URL with a host and without credentials".to_owned()
        }
        ProviderError::InvalidModel => "each model needs its dimensions, and its Matryoshka \
                                        dimensions increase up to them"
            .to_owned(),
        ProviderError::InvalidLimits => {
            "timeoutMillis, maxBatchTexts, maxBatchTokens and maxConnections must be above 0"
                .to_owned()
        }
        ProviderError::NotFound => format!("the tenant has no embedding provider {name}"),
        ProviderError::InUse => {
            let msg = format!("a search index of the tenant uses a model of {name}");
            return CommandError::new(EMBEDDING_MODEL_IN_USE, msg);
        }
        ProviderError::Model(ModelError::ReservedName) => {
            "a model of a provider cannot take a name of the prefix teseladb/".to_owned()
        }
        ProviderError::Model(_) => {
            format!("a model of {name} has the name of a model of the cluster's catalog")
        }
        ProviderError::UnsealedKey => {
            let msg = "the keys of the provider were not sealed with a key of the cluster";
            return CommandError::new(INTERNAL_ERROR, msg);
        }
    };
    bad(msg)
}

/// Proposes `change` of the tenant's provider `name`.
fn propose<B: Backend + ?Sized>(
    backend: &mut B,
    tenant: u32,
    name: &str,
    change: ProviderChange,
) -> Result<(), CommandError> {
    match backend.embed_provider_change(Group0Command::SetEmbeddingProvider { tenant, change })? {
        Ok(()) => Ok(()),
        Err(Group0Error::EmbeddingProvider(e)) => Err(refusal(e, name)),
        Err(Group0Error::TenantNotFound) => Err(bad("the tenant does not exist")),
        Err(other) => Err(CommandError::new(
            INTERNAL_ERROR,
            format!("Group 0 refused the change of the provider: {other:?}"),
        )),
    }
}

/// `setEmbeddingProvider`.
fn set<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>, tenant: u32) -> Result<Document, CommandError> {
    let cmd = ctx.cmd;
    let Value::String(name) = ctx.first() else {
        return Err(bad(format!("{SET_EMBEDDING_PROVIDER} takes the provider's name")));
    };
    let name = name.clone();
    for (k, _) in cmd.iter() {
        if !k.starts_with('$') && !SET_FIELDS.contains(&k) && !GENERIC_FIELDS.contains(&k) {
            return Err(bad(format!("{SET_EMBEDDING_PROVIDER} has no field {k}")));
        }
    }
    let before = ctx.backend.embed_models()?.providers.get(tenant, &name).cloned();
    if super::args::bool_field(cmd, SET_EMBEDDING_PROVIDER, "clear")? == Some(true) {
        if before.is_none() {
            return Err(refusal(ProviderError::NotFound, &name));
        }
        propose(&mut *ctx.backend, tenant, &name, ProviderChange::Clear(name.clone()))?;
        audit(ctx.backend, tenant, &name, before.as_ref().map(|b| b.endpoint.as_str()), &["clear"]);
        return Ok(Document::new().with("ok", 1.0));
    }
    let mut config = config_of(&name, cmd)?;
    // The checks that need no key run before any key is sealed.
    check_config(&config).map_err(|e| refusal(e, &name))?;
    for (field, use_) in [("indexingKey", KeyUse::Indexing), ("queryKey", KeyUse::Query)] {
        let Some(plain) = key_of(cmd, field)? else { continue };
        let sealed = ctx.backend.seal_provider_key(tenant, &name, use_, plain.as_bytes())?;
        match use_ {
            KeyUse::Indexing => config.indexing_key = Some(sealed),
            KeyUse::Query => config.query_key = Some(sealed),
        }
    }
    let changed = config.changed_fields(before.as_ref());
    let endpoint = config.endpoint.clone();
    propose(&mut *ctx.backend, tenant, &name, ProviderChange::Set(Box::new(config)))?;
    audit(ctx.backend, tenant, &name, Some(&endpoint), &changed);
    Ok(Document::new().with("ok", 1.0))
}

/// The audit's `setEmbeddingProvider` (`contracts/options-metrics.md`, «Auditoría»): never a key.
fn audit<B: Backend + ?Sized>(
    backend: &mut B,
    tenant: u32,
    name: &str,
    endpoint: Option<&str>,
    changed: &[&str],
) {
    let tenant_name = match tenant {
        teseladb_meta::tenants::DEFAULT_TENANT => String::new(),
        t => backend.tenant_name(t).unwrap_or_default(),
    };
    let param = teseladb_auth::audit_param::embedding_provider(
        &tenant_name,
        name,
        endpoint.unwrap_or_default(),
        changed,
    );
    backend.audit_event(AuditType::SetEmbeddingProvider, param);
}

/// A provider as `getEmbeddingProvider` gives it: no key, whether each is set.
#[must_use]
pub fn provider_doc(p: &ProviderConfig) -> Document {
    let models: Vec<Value> = p
        .models
        .iter()
        .map(|m| {
            let dims =
                m.matryoshka_dimensions.iter().map(|d| Value::Int64(i64::from(*d))).collect();
            Value::Document(
                Document::new()
                    .with("name", m.name.as_str())
                    .with("dimensions", i64::from(m.dimensions))
                    .with("matryoshkaDimensions", Value::Array(dims)),
            )
        })
        .collect();
    let rerank = p.rerank_models.iter().map(|r| Value::from(r.as_str())).collect();
    Document::new()
        .with("name", p.name.as_str())
        .with("api", p.api.name())
        .with("endpoint", p.endpoint.as_str())
        .with("models", Value::Array(models))
        .with("rerankModels", Value::Array(rerank))
        .with("timeoutMillis", i64::from(p.timeout_ms))
        .with("maxBatchTexts", i64::from(p.max_batch_texts))
        .with("maxBatchTokens", i64::from(p.max_batch_tokens))
        .with("maxConnections", i64::from(p.max_connections))
        .with("version", Value::Int64(i64::try_from(p.version).unwrap_or(i64::MAX)))
        .with("indexingKeySet", p.indexing_key.is_some())
        .with("queryKeySet", p.query_key.is_some())
}

/// `getEmbeddingProvider`.
fn get<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>, tenant: u32) -> Result<Document, CommandError> {
    let name = super::args::string(ctx.cmd, GET_EMBEDDING_PROVIDER, "name")?.map(str::to_owned);
    let view = ctx.backend.embed_models()?;
    let providers: Vec<Value> = view
        .providers
        .of(tenant)
        .filter(|p| name.as_ref().is_none_or(|n| *n == p.name))
        .map(|p| Value::Document(provider_doc(p)))
        .collect();
    Ok(Document::new().with("providers", Value::Array(providers)).with("ok", 1.0))
}
