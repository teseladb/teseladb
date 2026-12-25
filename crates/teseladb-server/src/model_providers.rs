//! The embedding providers as the administration port changes them (026 FR-062, FR-063, `contracts/options-metrics.md`,
//! «Forma de los comandos de proveedores y del catálogo»):
//!
//! - [`set`] puts a provider in place of the one of its name, the whole configuration, its keys included, and [`clear`]
//!   takes one out. The keys come only in the body of the request: the node seals each with the cluster's key before
//!   Group 0 sees it, and no answer, log line or audit record holds them.
//! - [`get`] lists the providers without their keys, with `indexingKeySet` and `queryKeySet`.

use crate::error::{CommandError, EMBEDDING_MODEL_IN_USE, INTERNAL_ERROR};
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
use teseladb_meta::tenants::DEFAULT_TENANT;

use crate::admin_fields::{array, bad, int, missing, string, whole, wrong};
use crate::model_node::ModelNode;
use crate::node_client::refused;

/// How an error names the request that sets a provider.
const PROVIDER: &str = "an embedding provider";
/// What the body of [`set`] may have.
const FIELDS: [&str; 10] = [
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
/// The longest key, in bytes.
pub const MAX_KEY: usize = 8 * 1024;

/// A whole number field above 0, or `default` without it.
fn positive(cmd: &Document, field: &str, default: u32) -> Result<u32, CommandError> {
    match int(cmd, PROVIDER, field)? {
        None => Ok(default),
        Some(n) => u32::try_from(n)
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| bad(format!("{PROVIDER}.{field} must be above 0"))),
    }
}

/// A whole number of any numeric type, from 0 to 2^32.
fn uint(v: &Value, path: &str) -> Result<u32, CommandError> {
    whole(v)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| bad(format!("{path} must be a whole number from 0 to 2^32")))
}

fn models_of(cmd: &Document) -> Result<Vec<ProviderModel>, CommandError> {
    let path = format!("{PROVIDER}.models");
    let Some(list) = array(cmd, PROVIDER, "models")? else {
        return Ok(Vec::new());
    };
    list.iter()
        .enumerate()
        .map(|(i, v)| {
            let Value::Document(m) = v else {
                return Err(bad(format!("{path}.{i} must be a document {{name, dimensions}}")));
            };
            let name =
                string(m, &path, "name")?.ok_or_else(|| bad(format!("{path}.{i} needs name")))?;
            let dims =
                m.get("dimensions").ok_or_else(|| bad(format!("{path}.{i} needs dimensions")))?;
            let matryoshka = match m.get("matryoshkaDimensions") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|d| uint(d, &format!("{path}.{i}.matryoshkaDimensions")))
                    .collect::<Result<_, _>>()?,
                Some(_) => {
                    return Err(wrong(&format!("{path}.{i}.matryoshkaDimensions"), "a list"));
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
    let path = format!("{PROVIDER}.rerankModels");
    let Some(list) = array(cmd, PROVIDER, "rerankModels")? else {
        return Ok(Vec::new());
    };
    list.iter()
        .map(|v| match v {
            Value::String(s) => Ok(s.clone()),
            _ => Err(wrong(&path, "a list of strings")),
        })
        .collect()
}

/// A key of the command; never echoed, not even in its errors.
fn key_of<'a>(cmd: &'a Document, field: &str) -> Result<Option<&'a str>, CommandError> {
    match cmd.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= MAX_KEY => Ok(Some(s)),
        Some(Value::String(_)) => {
            Err(bad(format!("{PROVIDER}.{field} must hold from 1 to {MAX_KEY} bytes")))
        }
        Some(_) => Err(bad(format!("{PROVIDER}.{field} must be a string"))),
    }
}

/// The configuration the command gives, without its keys.
fn config_of(name: &str, cmd: &Document) -> Result<ProviderConfig, CommandError> {
    let api = string(cmd, PROVIDER, "api")?.ok_or_else(|| missing(PROVIDER, "api"))?;
    let api = ProviderApi::parse(api).ok_or_else(|| {
        let forms: Vec<&str> = ProviderApi::ALL.iter().map(|a| a.name()).collect();
        bad(format!("{PROVIDER}.api must be one of {}", forms.join(", ")))
    })?;
    let endpoint =
        string(cmd, PROVIDER, "endpoint")?.ok_or_else(|| missing(PROVIDER, "endpoint"))?;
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
            format!("the cluster has its limit of {MAX_PROVIDERS} embedding providers")
        }
        ProviderError::TooManyModels => {
            format!("a provider has at most {MAX_MODELS} models, its rerank models included")
        }
        ProviderError::RepeatedModel => {
            format!("a model of {name} is named twice, or as a model of another provider")
        }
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
        ProviderError::NotFound => format!("there is no embedding provider {name}"),
        ProviderError::InUse => {
            let msg = format!("a search index uses a model of {name}");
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

/// Changes a provider in Group 0.
fn propose<N: ModelNode + ?Sized>(
    node: &mut N,
    name: &str,
    change: ProviderChange,
) -> Result<(), CommandError> {
    let cmd = Group0Command::SetEmbeddingProvider { tenant: DEFAULT_TENANT, change };
    match node.change(cmd)? {
        Ok(()) => Ok(()),
        Err(Group0Error::EmbeddingProvider(e)) => Err(refusal(e, name)),
        Err(other) => Err(refused("the change of the provider", &other)),
    }
}

/// Puts a provider in place of the one of its name, the whole of it, its keys included.
///
/// # Errors
///
/// A field is wrong, the cluster refuses it or has no key to seal those of the provider with, or the node does not answer.
pub fn set<N: ModelNode + ?Sized>(
    node: &mut N,
    name: &str,
    body: &Document,
) -> Result<Document, CommandError> {
    if let Some((k, _)) = body.iter().find(|(k, _)| !FIELDS.contains(k)) {
        return Err(bad(format!("{PROVIDER} has no field {k}")));
    }
    let before = node.models()?.providers.get(DEFAULT_TENANT, name).cloned();
    let mut config = config_of(name, body)?;
    // The checks that need no key run before any key is sealed.
    check_config(&config).map_err(|e| refusal(e, name))?;
    for (field, what_for) in [("indexingKey", KeyUse::Indexing), ("queryKey", KeyUse::Query)] {
        let Some(plain) = key_of(body, field)? else { continue };
        let sealed = Some(node.seal((DEFAULT_TENANT, name, what_for), plain.as_bytes())?);
        match what_for {
            KeyUse::Indexing => config.indexing_key = sealed,
            KeyUse::Query => config.query_key = sealed,
        }
    }
    let changed = config.changed_fields(before.as_ref());
    let endpoint = config.endpoint.clone();
    propose(node, name, ProviderChange::Set(Box::new(config)))?;
    audit(node, name, &endpoint, &changed);
    Ok(Document::new().with("ok", 1.0))
}

/// Takes a provider out.
///
/// # Errors
///
/// There is none of that name, a search index uses a model of it, or the node does not answer.
pub fn clear<N: ModelNode + ?Sized>(node: &mut N, name: &str) -> Result<Document, CommandError> {
    let before = node.models()?.providers.get(DEFAULT_TENANT, name).cloned();
    let before = before.ok_or_else(|| refusal(ProviderError::NotFound, name))?;
    propose(node, name, ProviderChange::Clear(name.to_owned()))?;
    audit(node, name, &before.endpoint, &["clear"]);
    Ok(Document::new().with("ok", 1.0))
}

/// The line of the audit of a change (`contracts/options-metrics.md`, «Auditoría»): never a key.
fn audit<N: ModelNode + ?Sized>(node: &mut N, name: &str, endpoint: &str, changed: &[&str]) {
    let param = teseladb_auth::audit_param::embedding_provider("", name, endpoint, changed);
    node.audit(AuditType::SetEmbeddingProvider, param);
}

/// A provider as [`get`] gives it: no key, whether each is set.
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

/// The providers of the cluster, or the one of a name (an empty list if there is none), without their keys.
///
/// # Errors
///
/// The node does not answer.
pub fn get<N: ModelNode + ?Sized>(
    node: &mut N,
    name: Option<&str>,
) -> Result<Document, CommandError> {
    let view = node.models()?;
    let providers: Vec<Value> = view
        .providers
        .of(DEFAULT_TENANT)
        .filter(|p| name.is_none_or(|n| n == p.name))
        .map(|p| Value::Document(provider_doc(p)))
        .collect();
    Ok(Document::new().with("providers", Value::Array(providers)).with("ok", 1.0))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
