//! The parameters of the cluster (`teseladb admin config`, 007 FR-019, 019 FR-003, 039 FR-004): each one is a document that
//! Group 0 keeps, so that every node reads the same value without a restart. A new value takes the place of the whole one
//! before it, and what it does not say has its default.

use std::collections::BTreeMap;

use crate::error::{BAD_VALUE, CommandError, NO_SUCH_KEY};
use teseladb_auth::audit::AuditType;
use teseladb_auth::audit_param;
use teseladb_bson::{Document, RawDoc, Value};
use teseladb_meta::command::CLUSTER_PARAMETER_PREFIX;

use crate::admin_fields::{bad, int, missing, wrong};
use crate::audit_log::AuditLog;
use crate::catalog_ops::CatalogReq;
use crate::node_client::{NodeClient, refused};

pub mod audit;
pub mod http;

/// How long the versions of the rows before the last one are kept, in `seconds`.
pub const HISTORY_RETENTION: &str = "teselaHistoryRetention";
/// The operations a second, in `opsPerSecond`, that split a range once it has them for ten seconds in a row.
pub const LOAD_SPLIT_OPS: &str = "teselaLoadSplitOpsPerSecond";
/// When a parameter was changed, which its document has first.
const CHANGED_AT: &str = "clusterParameterTime";
const SECONDS: &str = "seconds";
const OPS_PER_SECOND: &str = "opsPerSecond";
const DEFAULT_HISTORY_SECONDS: u64 = 24 * 60 * 60;
const DEFAULT_LOAD_SPLIT_OPS: u64 = 2_500;

/// The settings of the cluster, each under its key.
pub type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

/// A parameter.
struct Known {
    name: &'static str,
    /// Its value with the fields that a new one gives; without any, its default.
    read: fn(&Document) -> Result<Document, CommandError>,
}

const KNOWN: [Known; 5] = [
    Known { name: audit::AUDIT_CONFIG, read: audit::read },
    Known { name: http::HTTP_OPTIONS, read: http::read_http },
    Known { name: http::MCP_OPTIONS, read: http::read_mcp },
    Known { name: HISTORY_RETENTION, read: read_history },
    Known { name: LOAD_SPLIT_OPS, read: read_load_split },
];

fn known(name: &str) -> Result<&'static Known, CommandError> {
    KNOWN.iter().find(|k| k.name == name).ok_or_else(|| {
        let names = KNOWN.map(|k| k.name).join(", ");
        let text = format!("no parameter of the cluster is called {name}: there are {names}");
        CommandError::new(NO_SUCH_KEY, text)
    })
}

/// The fields of a value are some of `fields`.
fn only(given: &Document, of: &str, fields: &[&str]) -> Result<(), CommandError> {
    match given.iter().find(|(name, _)| !fields.contains(name)) {
        Some((name, _)) => Err(bad(format!("{of} has no field {name}"))),
        None => Ok(()),
    }
}

/// A whole number from 1 on.
fn positive(d: &Document, of: &str, field: &str, default: u64) -> Result<i64, CommandError> {
    let n = int(d, of, field)?.unwrap_or_else(|| i64::try_from(default).unwrap_or(i64::MAX));
    if n < 1 {
        return Err(wrong(&format!("{of}.{field}"), "at least 1"));
    }
    Ok(n)
}

/// A value of one field, which a new one has to give.
fn single(given: &Document, of: &str, field: &str, default: u64) -> Result<Document, CommandError> {
    only(given, of, &[field])?;
    if !given.is_empty() && given.get(field).is_none() {
        return Err(missing(of, field));
    }
    Ok(Document::new().with(field, positive(given, of, field, default)?))
}

fn read_history(given: &Document) -> Result<Document, CommandError> {
    single(given, HISTORY_RETENTION, SECONDS, DEFAULT_HISTORY_SECONDS)
}

fn read_load_split(given: &Document) -> Result<Document, CommandError> {
    single(given, LOAD_SPLIT_OPS, OPS_PER_SECOND, DEFAULT_LOAD_SPLIT_OPS)
}

fn key(name: &str) -> Vec<u8> {
    [CLUSTER_PARAMETER_PREFIX, name.as_bytes()].concat()
}

/// The document that Group 0 has of a parameter, empty when nobody set it.
fn stored(settings: &Settings, name: &str) -> Document {
    let bytes = settings.get(&key(name));
    bytes.and_then(|b| RawDoc::from_bytes(b).ok()).map(Document::from).unwrap_or_default()
}

/// When a stored parameter was changed: a second, and which of its changes.
fn changed_at(stored: &Document) -> (u32, u32) {
    match stored.get(CHANGED_AT) {
        Some(Value::Timestamp { time, increment }) => (*time, *increment),
        _ => (0, 0),
    }
}

/// A whole number of a stored value, if it has it.
fn number(d: &Document, field: &str) -> Option<u64> {
    d.get(field).and_then(crate::admin_fields::whole).and_then(|n| u64::try_from(n).ok())
}

/// How long the history is kept, in milliseconds; `None` when nobody set it.
#[must_use]
pub fn history_retention_ms(settings: &Settings) -> Option<u64> {
    number(&stored(settings, HISTORY_RETENTION), SECONDS).map(|s| s.saturating_mul(1_000))
}

/// The operations a second that split a range; `None` when nobody set them.
#[must_use]
pub fn load_split_ops(settings: &Settings) -> Option<u64> {
    number(&stored(settings, LOAD_SPLIT_OPS), OPS_PER_SECOND)
}

/// The value of a parameter: the one it has, or its default.
///
/// # Errors
///
/// No parameter has that name.
pub fn value(settings: &Settings, name: &str) -> Result<Document, CommandError> {
    let known = known(name)?;
    let mut value = stored(settings, name);
    value.remove(CHANGED_AT);
    if value.is_empty() { (known.read)(&value) } else { Ok(value) }
}

/// What the change of a parameter writes.
#[derive(Debug, PartialEq)]
struct Change {
    stored: Document,
    /// The value it has from now on.
    value: Document,
    /// What the audit says of it.
    event: Document,
}

/// The change of a parameter to the value that `given` says, at a second.
fn changed(
    settings: &Settings,
    name: &str,
    given: &Document,
    second: u32,
) -> Result<Change, CommandError> {
    let known = known(name)?;
    if given.is_empty() {
        return Err(CommandError::new(BAD_VALUE, format!("{name} needs a value")));
    }
    let (before, value) = (self::value(settings, name)?, (known.read)(given)?);
    // The nodes tell one change from the next by its time.
    let time = match changed_at(&stored(settings, name)) {
        (last, n) if last >= second => (last, n + 1),
        _ => (second, 1),
    };
    let time = Value::Timestamp { time: time.0, increment: time.1 };
    let first = Document::new().with(CHANGED_AT, time);
    let stored = value.iter().fold(first, |d, (k, v)| d.with(k, v.clone()));
    let event = audit_param::cluster_parameter(name, before, value.clone());
    Ok(Change { stored, value, event })
}

/// Gives a parameter a new value, and says which one it has now.
///
/// # Errors
///
/// No parameter has that name, the value is not one of its own, or Group 0 did not take it.
pub fn set(
    node: &mut NodeClient,
    log: Option<&AuditLog>,
    name: &str,
    given: &Document,
) -> Result<Document, CommandError> {
    if name == audit::AUDIT_CONFIG {
        audit::can_change(log)?;
    }
    let second = u32::try_from(crate::clock::wall_ms() / 1_000).unwrap_or(u32::MAX);
    let change = changed(&*node.settings()?, name, given, second)?;
    let request = CatalogReq::SetSetting { key: key(name), value: change.stored.to_bytes()? };
    if let Err(e) = node.change(request)? {
        return Err(refused("the change of a parameter of the cluster", &e));
    }
    node.audit(AuditType::SetClusterParameter, change.event);
    Ok(change.value)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
