//! `httpOptions` and `mcpOptions` (019 FR-003, FR-004, FR-025, FR-027), the parameters of the HTTP port and of MCP:
//!
//! - `httpOptions`: `cors.allowedOrigins`, the origins that CORS lets in (without any, CORS is off), and `rateLimits` with the
//!   `concurrentRequests` and the `requestsPerSecond` of each credential;
//! - `mcpOptions`: `maxRows`, `maxBytes` and `maxTimeMS` of the answer of the tool `sql`, and `resourceUri`, the resource
//!   that the tokens for MCP name. Without it, that of `/mcp` at the address the HTTP port is configured with, and never the
//!   `Host` of a request.

use crate::error::CommandError;
use teseladb_bson::{Document, Value};

use super::{Settings, number, only, positive, stored};
use crate::admin_fields::{array, bad, string, wrong};

/// The parameter of the HTTP port.
pub const HTTP_OPTIONS: &str = "httpOptions";
/// The parameter of MCP.
pub const MCP_OPTIONS: &str = "mcpOptions";

const CORS: &str = "cors";
const ALLOWED_ORIGINS: &str = "allowedOrigins";
const RATE_LIMITS: &str = "rateLimits";
const CONCURRENT_REQUESTS: &str = "concurrentRequests";
const REQUESTS_PER_SECOND: &str = "requestsPerSecond";
const MAX_ROWS: &str = "maxRows";
const MAX_BYTES: &str = "maxBytes";
const MAX_TIME_MS: &str = "maxTimeMS";
const RESOURCE_URI: &str = "resourceUri";

/// What `httpOptions` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpOptions {
    /// The origins that CORS lets in; without any it is off.
    pub allowed_origins: Vec<String>,
    /// How many requests a credential has at once.
    pub concurrent_requests: u64,
    /// How many requests a credential starts each second.
    pub requests_per_second: u64,
}

impl Default for HttpOptions {
    fn default() -> HttpOptions {
        HttpOptions {
            allowed_origins: Vec::new(),
            concurrent_requests: 1_000,
            requests_per_second: 10_000,
        }
    }
}

/// What `mcpOptions` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpOptions {
    /// The rows of an answer.
    pub max_rows: u64,
    /// The bytes of an answer.
    pub max_bytes: u64,
    /// How long a statement takes, in milliseconds.
    pub max_time_ms: u64,
    /// The resource that the tokens name, when it is not that of the address of the port.
    pub resource_uri: Option<String>,
}

impl Default for McpOptions {
    fn default() -> McpOptions {
        McpOptions { max_rows: 100, max_bytes: 1 << 20, max_time_ms: 30_000, resource_uri: None }
    }
}

/// Whether a text is an origin of RFC 6454: `http` or `https`, a host, maybe a port, and nothing after. The address of IPv6
/// goes between brackets.
fn is_origin(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")) else {
        return false;
    };
    let after_host = match rest.strip_prefix('[') {
        Some(v6) => v6.split_once(']').filter(|(addr, _)| is_v6(addr)).map(|(_, after)| after),
        None => {
            let (host, after) = rest.split_at(rest.find(':').unwrap_or(rest.len()));
            is_name(host).then_some(after)
        }
    };
    after_host.is_some_and(|after| after.is_empty() || after.strip_prefix(':').is_some_and(is_port))
}

fn is_name(host: &str) -> bool {
    !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn is_v6(address: &str) -> bool {
    address.contains(':')
        && address.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
}

fn is_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Whether a text names a protected resource: `http` or `https`, a host, and no fragment (RFC 8707, 2).
fn is_resource(uri: &str) -> bool {
    let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://"));
    rest.is_some_and(|r| {
        let host = r.split(['/', '?']).next().unwrap_or_default();
        !host.is_empty() && !uri.contains('#') && !uri.chars().any(char::is_whitespace)
    })
}

/// The document of a field, empty when it is not there.
fn inner(d: &Document, of: &str, field: &str) -> Result<Document, CommandError> {
    match d.get(field) {
        None => Ok(Document::new()),
        Some(Value::Document(inner)) => Ok(inner.clone()),
        Some(_) => Err(wrong(&format!("{of}.{field}"), "a document")),
    }
}

fn origins(cors: &Document, of: &str) -> Result<Vec<Value>, CommandError> {
    let given = array(cors, of, ALLOWED_ORIGINS)?.unwrap_or_default();
    for origin in given {
        match origin {
            Value::String(s) if is_origin(s) => {}
            Value::String(s) => {
                let text = format!("{s} is not an origin: it goes as scheme://host[:port]");
                return Err(bad(text));
            }
            _ => return Err(wrong(&format!("{of}.{ALLOWED_ORIGINS}"), "a list of strings")),
        }
    }
    Ok(given.to_vec())
}

pub(super) fn read_http(given: &Document) -> Result<Document, CommandError> {
    only(given, HTTP_OPTIONS, &[CORS, RATE_LIMITS])?;
    let default = HttpOptions::default();
    let (cors_path, limits_path) =
        (format!("{HTTP_OPTIONS}.{CORS}"), format!("{HTTP_OPTIONS}.{RATE_LIMITS}"));
    let cors = inner(given, HTTP_OPTIONS, CORS)?;
    only(&cors, &cors_path, &[ALLOWED_ORIGINS])?;
    let limits = inner(given, HTTP_OPTIONS, RATE_LIMITS)?;
    only(&limits, &limits_path, &[CONCURRENT_REQUESTS, REQUESTS_PER_SECOND])?;
    let limit = |field, default| positive(&limits, &limits_path, field, default);
    let rates = Document::new()
        .with(CONCURRENT_REQUESTS, limit(CONCURRENT_REQUESTS, default.concurrent_requests)?)
        .with(REQUESTS_PER_SECOND, limit(REQUESTS_PER_SECOND, default.requests_per_second)?);
    let cors = Document::new().with(ALLOWED_ORIGINS, Value::Array(origins(&cors, &cors_path)?));
    Ok(Document::new().with(CORS, cors).with(RATE_LIMITS, rates))
}

pub(super) fn read_mcp(given: &Document) -> Result<Document, CommandError> {
    only(given, MCP_OPTIONS, &[MAX_ROWS, MAX_BYTES, MAX_TIME_MS, RESOURCE_URI])?;
    let default = McpOptions::default();
    let limit = |field, default| positive(given, MCP_OPTIONS, field, default);
    let value = Document::new()
        .with(MAX_ROWS, limit(MAX_ROWS, default.max_rows)?)
        .with(MAX_BYTES, limit(MAX_BYTES, default.max_bytes)?)
        .with(MAX_TIME_MS, limit(MAX_TIME_MS, default.max_time_ms)?);
    match string(given, MCP_OPTIONS, RESOURCE_URI)? {
        None => Ok(value),
        Some(uri) if is_resource(uri) => Ok(value.with(RESOURCE_URI, uri)),
        Some(uri) => {
            let text = format!("{uri} is not an http or https address without a fragment");
            Err(bad(text))
        }
    }
}

fn document(d: &Document, field: &str) -> Document {
    match d.get(field) {
        Some(Value::Document(inner)) => inner.clone(),
        _ => Document::new(),
    }
}

/// What the cluster says of the HTTP port.
#[must_use]
pub fn http_options(settings: &Settings) -> HttpOptions {
    let (stored, default) = (stored(settings, HTTP_OPTIONS), HttpOptions::default());
    let limits = document(&stored, RATE_LIMITS);
    let cors = document(&stored, CORS);
    let origins = match cors.get(ALLOWED_ORIGINS) {
        Some(Value::Array(list)) => list.as_slice(),
        _ => &[],
    };
    let text = |v: &Value| if let Value::String(s) = v { Some(s.clone()) } else { None };
    HttpOptions {
        allowed_origins: origins.iter().filter_map(text).collect(),
        concurrent_requests: number(&limits, CONCURRENT_REQUESTS)
            .unwrap_or(default.concurrent_requests),
        requests_per_second: number(&limits, REQUESTS_PER_SECOND)
            .unwrap_or(default.requests_per_second),
    }
}

/// What the cluster says of MCP.
#[must_use]
pub fn mcp_options(settings: &Settings) -> McpOptions {
    let (stored, default) = (stored(settings, MCP_OPTIONS), McpOptions::default());
    let uri = string(&stored, MCP_OPTIONS, RESOURCE_URI).ok().flatten();
    McpOptions {
        max_rows: number(&stored, MAX_ROWS).unwrap_or(default.max_rows),
        max_bytes: number(&stored, MAX_BYTES).unwrap_or(default.max_bytes),
        max_time_ms: number(&stored, MAX_TIME_MS).unwrap_or(default.max_time_ms),
        resource_uri: uri.map(str::to_owned),
    }
}
