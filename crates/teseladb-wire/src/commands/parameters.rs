//! Cluster parameters (006 FR-020): `setClusterParameter` and `getClusterParameter`, kept in
//! Group 0 so every node reads the same value, with the forms and errors of the reference router
//! 9.0.4 (measured). Each specification adds its parameters to [`KNOWN`]; 006 has
//! `defaultMaxTimeMS`, 013 `auditConfig` (FR-031) and 007 TeselaDB's own `teselaHistoryRetention`
//! (FR-019, DV-016) and `teselaLoadSplitOpsPerSecond` (D-075) and the reference server's
//! `changeStreamOptions` (FR-019), and 019 `httpOptions` and `mcpOptions` (DV-016). Each read and
//! change goes to the audit log as on the reference server Enterprise 9.0.4: `getClusterParameter`
//! with the names asked for, `setClusterParameter` and `updateCachedClusterServerParameter` with
//! the value before and the one given.

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc, Value};

use teseladb_auth::audit::AuditType;

use super::admin::admin_only;
use super::audit as audit_log;
use super::http_parameters;
use super::{Backend, Ctx};
use crate::error::{
    BAD_VALUE, Code, CommandError, IDL_DUPLICATE_FIELD, IDL_UNKNOWN_FIELD, INVALID_OPTIONS,
    NO_SUCH_KEY,
};
use crate::ops::{DEFAULT_MAX_TIME_MS, READ_OPERATIONS};
use crate::types::{number, wrong_type, wrong_types};

/// `setClusterParameter`.
pub const SET_CLUSTER_PARAMETER: &str = "setClusterParameter";
/// `getClusterParameter`.
pub const GET_CLUSTER_PARAMETER: &str = "getClusterParameter";
/// Field with the time of the last change of a parameter.
pub const PARAMETER_TIME: &str = "clusterParameterTime";
/// `getClusterParameter: "*"` lists every parameter.
pub const ALL_PARAMETERS: &str = "*";

/// A cluster parameter: its name, its value when nobody set it, how a new value is read and
/// how its errors are written.
struct Known {
    name: &'static str,
    default: fn() -> Document,
    parse: fn(&Document) -> Result<Document, (Code, String)>,
    /// The name of its structure in the reference server's errors.
    idl: &'static str,
    /// Whether its errors go after `Failed parsing ClusterServerParameter '<name>' :: caused by ::`.
    prefixed: bool,
    /// Whether `getClusterParameter` shows its fields inside a field with its name.
    nested: bool,
}

/// The cluster parameters TeselaDB has, in name order.
const KNOWN: [Known; 9] = [
    Known {
        name: ARCHIVE_BACKUP_RETENTION,
        default: archive_retention_default,
        parse: archive_retention_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: audit_log::AUDIT_CONFIG,
        default: audit_log::audit_config_default,
        parse: audit_log::audit_config_parse,
        idl: audit_log::AUDIT_CONFIG_IDL,
        prefixed: false,
        nested: true,
    },
    Known {
        name: CHANGE_STREAM_OPTIONS,
        default: change_stream_default,
        parse: change_stream_parse,
        idl: "ClusterServerParameter",
        prefixed: false,
        nested: false,
    },
    Known {
        name: DEFAULT_MAX_TIME_MS,
        default: default_max_time_default,
        parse: default_max_time_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: http_parameters::HTTP_OPTIONS,
        default: http_parameters::http_default,
        parse: http_parameters::http_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: http_parameters::MCP_OPTIONS,
        default: http_parameters::mcp_default,
        parse: http_parameters::mcp_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: HISTORY_RETENTION,
        default: history_default,
        parse: history_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: super::presentation::TOPOLOGY_PRESENTATION,
        default: super::presentation::default_value,
        parse: super::presentation::parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
    Known {
        name: LOAD_SPLIT_OPS,
        default: load_split_default,
        parse: load_split_parse,
        idl: "ClusterServerParameter",
        prefixed: true,
        nested: false,
    },
];

/// `teselaHistoryRetention` (007 FR-019, DV-016): `{seconds}` of history every range keeps for
/// reads at an earlier mark; 24 hours without a value.
pub const HISTORY_RETENTION: &str = "teselaHistoryRetention";
/// `teselaLoadSplitOpsPerSecond` (007 FR-006, D-075): `{opsPerSecond}` a range has to serve for
/// 10 seconds in a row to split by load; 2,500 without a value.
pub const LOAD_SPLIT_OPS: &str = "teselaLoadSplitOpsPerSecond";
/// `teselaArchiveBackupRetention` (025 FR-068, decision of 30-11-2026): `{seconds}` the objects
/// of a dropped or purged collection are kept before they are deleted, so that a backup taken
/// within that time restores and finds them; 0 (the default) deletes them at once.
pub const ARCHIVE_BACKUP_RETENTION: &str = "teselaArchiveBackupRetention";
const SECONDS: &str = "seconds";
const OPS_PER_SECOND: &str = "opsPerSecond";
/// History kept without a value, in seconds.
pub const DEFAULT_HISTORY_SECONDS: i64 = 24 * 60 * 60;
/// Load split threshold without a value.
pub const DEFAULT_LOAD_SPLIT_OPS: i64 = 2_500;

/// `changeStreamOptions` (007 FR-019): `preAndPostImages.expireAfterSeconds`, how long the
/// images of a change are served, `"off"` without a value.
pub const CHANGE_STREAM_OPTIONS: &str = "changeStreamOptions";
const PRE_AND_POST_IMAGES: &str = "preAndPostImages";
const EXPIRE_AFTER_SECONDS: &str = "expireAfterSeconds";
const OFF: &str = "off";

fn change_stream_default() -> Document {
    Document::new().with(PRE_AND_POST_IMAGES, Document::new().with(EXPIRE_AFTER_SECONDS, OFF))
}

/// Reads `changeStreamOptions` with the order of checks and the messages of the reference router
/// 9.0.4 (measured on 07-11-2026): the parser's errors after «Failed parsing new
/// changeStreamOptions value», the value's own without it, all `BadValue`.
fn change_stream_parse(v: &Document) -> Result<Document, (Code, String)> {
    let parser =
        |why: String| (BAD_VALUE, format!("Failed parsing new {CHANGE_STREAM_OPTIONS} value{why}"));
    let Some(images) = v.get(PRE_AND_POST_IMAGES) else {
        let why = format!(
            "BSON field '{CHANGE_STREAM_OPTIONS}.{PRE_AND_POST_IMAGES}' is missing but a required field"
        );
        return Err(parser(why));
    };
    if let Some((k, _)) = v.iter().find(|(k, _)| *k != PRE_AND_POST_IMAGES) {
        return Err(parser(format!(
            "BSON field '{CHANGE_STREAM_OPTIONS}.{k}' is an unknown field."
        )));
    }
    let Value::Document(images) = images else {
        return Err(parser(format!(
            "invalid parameter: expected an object ({PRE_AND_POST_IMAGES})"
        )));
    };
    let Some(expire) = images.get(EXPIRE_AFTER_SECONDS) else {
        let why = format!(
            "BSON field '{CHANGE_STREAM_OPTIONS}.{EXPIRE_AFTER_SECONDS}' is missing but a required field"
        );
        return Err(parser(why));
    };
    if let Some((k, _)) = images.iter().find(|(k, _)| *k != EXPIRE_AFTER_SECONDS) {
        let why = format!(
            "BSON field '{CHANGE_STREAM_OPTIONS}.{PRE_AND_POST_IMAGES}.{k}' is an unknown field."
        );
        return Err(parser(why));
    }
    let kept = match expire {
        Value::String(s) if s == OFF => Value::from(OFF),
        Value::String(_) => {
            let why = format!("Non-numeric value of '{EXPIRE_AFTER_SECONDS}' should be '{OFF}'");
            return Err((BAD_VALUE, why));
        }
        Value::Int32(_) | Value::Int64(_) | Value::Double(_) | Value::Decimal128(_) => {
            let seconds = whole_seconds(expire).unwrap_or(0);
            if seconds < 1 {
                let why = format!("Numeric value of '{EXPIRE_AFTER_SECONDS}' should be positive");
                return Err((BAD_VALUE, why));
            }
            Value::Int64(seconds)
        }
        other => {
            let path =
                format!("{CHANGE_STREAM_OPTIONS}.{PRE_AND_POST_IMAGES}.{EXPIRE_AFTER_SECONDS}");
            let e = wrong_types(&path, other, &["string", "long"]);
            return Err(parser(e.errmsg));
        }
    };
    Ok(Document::new().with(PRE_AND_POST_IMAGES, Document::new().with(EXPIRE_AFTER_SECONDS, kept)))
}

/// The whole seconds of a number as a `long` takes it: a double truncated, a decimal rounded
/// half to even (measured).
fn whole_seconds(v: &Value) -> Option<i64> {
    let x = number(v)?;
    let whole = match v {
        Value::Decimal128(_) => x.round_ties_even(),
        _ => x.trunc(),
    };
    Some(if whole >= i64::MAX as f64 { i64::MAX } else { whole as i64 })
}

/// How long the images of a change are served, in milliseconds, from the stored value of
/// `changeStreamOptions`: `None` while `expireAfterSeconds` is `"off"` or not set.
pub fn images_expire_after_ms(stored: Option<&[u8]>) -> Option<u64> {
    let doc = Document::from(RawDoc::from_bytes(stored?).ok()?);
    let Some(Value::Document(images)) = doc.get(PRE_AND_POST_IMAGES) else { return None };
    match images.get(EXPIRE_AFTER_SECONDS)? {
        Value::Int64(n) => u64::try_from(*n).ok().map(|s| s.saturating_mul(1_000)),
        _ => None,
    }
}

fn history_default() -> Document {
    Document::new().with(SECONDS, DEFAULT_HISTORY_SECONDS)
}

fn load_split_default() -> Document {
    Document::new().with(OPS_PER_SECOND, DEFAULT_LOAD_SPLIT_OPS)
}

/// A document with one field `field`, a whole number of at least 1 (a double is truncated).
fn positive_field(v: &Document, field: &str) -> Result<Document, (Code, String)> {
    let mut n = None;
    for (k, x) in v.iter() {
        if k != field {
            let why = format!("BSON field 'ClusterServerParameter.{k}' is an unknown field.");
            return Err((IDL_UNKNOWN_FIELD, why));
        }
        let Some(x) = number(x) else {
            let path = format!("ClusterServerParameter.{field}");
            let e = wrong_types(&path, x, &["long", "int", "double", "decimal"]);
            return Err((e.code, e.errmsg));
        };
        if x.trunc() < 1.0 {
            let why =
                format!("BSON field '{field}' value must be >= 1, actual value '{}'", x.trunc());
            return Err((BAD_VALUE, why));
        }
        n = Some(x.trunc() as i64);
    }
    let n = n.ok_or_else(|| {
        (
            crate::error::IDL_FAILED_TO_PARSE,
            format!("BSON field 'ClusterServerParameter.{field}' is missing but a required field"),
        )
    })?;
    Ok(Document::new().with(field, n))
}

fn history_parse(v: &Document) -> Result<Document, (Code, String)> {
    positive_field(v, SECONDS)
}

fn archive_retention_default() -> Document {
    Document::new().with(SECONDS, 0i64)
}

/// Reads `teselaArchiveBackupRetention`: `seconds`, a whole number of at least 0 (0: objects of a
/// dropped collection are deleted at once).
fn archive_retention_parse(v: &Document) -> Result<Document, (Code, String)> {
    let zero = v.get(SECONDS).and_then(number).is_some_and(|x| (0.0..1.0).contains(&x));
    if zero && v.iter().count() == 1 {
        return Ok(archive_retention_default());
    }
    positive_field(v, SECONDS)
}

/// How long the objects of a dropped or purged collection wait before they are deleted, in
/// milliseconds, from the stored value of `teselaArchiveBackupRetention` (`None`: not set, 0).
pub fn archive_backup_retention_ms(stored: Option<&[u8]>) -> u64 {
    stored_number(stored, SECONDS).unwrap_or(0).saturating_mul(1_000)
}

fn load_split_parse(v: &Document) -> Result<Document, (Code, String)> {
    positive_field(v, OPS_PER_SECOND)
}

/// The whole number `field` of a stored value, if it has one.
fn stored_number(stored: Option<&[u8]>, field: &str) -> Option<u64> {
    let doc = RawDoc::from_bytes(stored?).ok()?;
    match Document::from(doc).get(field)? {
        Value::Int64(n) => u64::try_from(*n).ok(),
        Value::Int32(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// The history every range keeps, in milliseconds, from the stored value of
/// `teselaHistoryRetention` (`None`: not set).
pub fn history_retention_ms(stored: Option<&[u8]>) -> u64 {
    let secs = stored_number(stored, SECONDS).unwrap_or(DEFAULT_HISTORY_SECONDS as u64);
    secs.saturating_mul(1_000)
}

/// The load split threshold from the stored value of `teselaLoadSplitOpsPerSecond`.
pub fn load_split_ops(stored: Option<&[u8]>) -> u64 {
    stored_number(stored, OPS_PER_SECOND).unwrap_or(DEFAULT_LOAD_SPLIT_OPS as u64)
}

fn default_max_time_default() -> Document {
    Document::new().with(READ_OPERATIONS, 0i64)
}

/// Reads `defaultMaxTimeMS`: `readOperations`, a whole number of milliseconds (a double is
/// truncated), 0 if missing.
fn default_max_time_parse(v: &Document) -> Result<Document, (Code, String)> {
    let mut ms = 0i64;
    for (k, x) in v.iter() {
        if k != READ_OPERATIONS {
            let why = format!("BSON field 'ClusterServerParameter.{k}' is an unknown field.");
            return Err((IDL_UNKNOWN_FIELD, why));
        }
        let Some(n) = number(x) else {
            let e = wrong_types(
                &format!("ClusterServerParameter.{READ_OPERATIONS}"),
                x,
                &["long", "int", "double", "decimal"],
            );
            return Err((e.code, e.errmsg));
        };
        if n < 0.0 {
            let why = format!(
                "BSON field '{READ_OPERATIONS}' value must be >= 0, actual value '{}'",
                n.trunc()
            );
            return Err((BAD_VALUE, why));
        }
        ms = n.trunc() as i64;
    }
    Ok(Document::new().with(READ_OPERATIONS, ms))
}

/// `a` followed by the fields of `b`.
fn joined(a: Document, b: Document) -> Document {
    b.iter().fold(a, |d, (k, v)| d.with(k, v.clone()))
}

fn known(name: &str) -> Result<&'static Known, CommandError> {
    KNOWN
        .iter()
        .find(|k| k.name == name)
        .ok_or_else(|| CommandError::new(NO_SUCH_KEY, format!("Unknown server parameter: {name}")))
}

/// The parameter as stored: its time and its fields, or the time 0 and its default.
fn stored_value(k: &Known, stored: &BTreeMap<String, Vec<u8>>) -> Document {
    stored.get(k.name).and_then(|b| RawDoc::from_bytes(b).ok().map(Document::from)).unwrap_or_else(
        || {
            let unset =
                Document::new().with(PARAMETER_TIME, Value::Timestamp { time: 0, increment: 0 });
            joined(unset, (k.default)())
        },
    )
}

/// The parameter's value as `getClusterParameter` shows it: `_id`, its time and its fields, or
/// for `auditConfig` its fields and then its time inside a field with its name.
fn shown(k: &Known, stored: &BTreeMap<String, Vec<u8>>) -> Document {
    let value = stored_value(k, stored);
    let id = Document::new().with("_id", k.name);
    if !k.nested {
        return joined(id, value);
    }
    let time = value.get(PARAMETER_TIME).cloned().unwrap_or(Value::Null);
    let mut fields = value;
    fields.remove(PARAMETER_TIME);
    id.with(k.name, fields.with(PARAMETER_TIME, time))
}

/// The stored value of `name` as `getClusterParameter` would show it (013: `auditConfig` on the
/// nodes that apply it later).
pub fn shown_value(name: &str, stored: &BTreeMap<String, Vec<u8>>) -> Option<Document> {
    KNOWN.iter().find(|k| k.name == name).map(|k| shown(k, stored))
}

/// The value a restore sets for cluster parameter `name` from the `stored` bytes a backup
/// carries (025 lane R47): `name` must be one a backup carries
/// ([`teseladb_meta::command::RESTORED_PARAMETERS`]) and its value must pass the checks of the
/// command that sets it, `setClusterParameter` for those it sets (with its time), and
/// `setQuerySettings` and `setDefaultRWConcern` for their internal parameters. The answer is the
/// value as that command stores it, so a changed backup file cannot leave a value the nodes'
/// readers do not expect, such as query settings that are not BSON and make every `find` fail.
///
/// # Errors
///
/// The parameter's name and why its value is refused.
pub fn restored_value(name: &str, stored: &[u8]) -> Result<Vec<u8>, String> {
    if !teseladb_meta::command::RESTORED_PARAMETERS.contains(&name) {
        return Err(format!("a backup does not carry the cluster parameter '{name}'"));
    }
    let doc = RawDoc::from_bytes(stored)
        .map(Document::from)
        .map_err(|e| format!("'{name}': its value is not a BSON document ({e:?})"))?;
    let value = match name {
        super::query_settings::PARAMETER => super::query_settings::restored(&doc),
        super::cluster_admin::RW_DEFAULTS => super::cluster_admin::restored(&doc),
        _ => restored_known(name, &doc),
    }
    .map_err(|why| format!("'{name}': {why}"))?;
    value.to_bytes().map_err(|e| format!("'{name}': {e:?}"))
}

/// A parameter of [`KNOWN`] as stored: its time, then fields its parser takes.
fn restored_known(name: &str, stored: &Document) -> Result<Document, String> {
    let k = known(name).map_err(|e| e.errmsg)?;
    let time = match stored.get(PARAMETER_TIME) {
        Some(t @ Value::Timestamp { .. }) => t.clone(),
        _ => return Err(format!("the value has no {PARAMETER_TIME} timestamp")),
    };
    let mut fields = stored.clone();
    fields.remove(PARAMETER_TIME);
    if fields.get("_id").is_some() || fields.get(PARAMETER_TIME).is_some() {
        return Err("the value repeats _id or its time".to_owned());
    }
    let parsed = (k.parse)(&fields).map_err(|(_, why)| why)?;
    Ok(joined(Document::new().with(PARAMETER_TIME, time), parsed))
}

/// `setClusterParameter`: one parameter, stored with the cluster time of the change.
pub fn set_cluster_parameter<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
) -> Result<Document, CommandError> {
    admin_only(SET_CLUSTER_PARAMETER, ctx.db)?;
    let cmd = ctx.cmd;
    let arg = match cmd.iter().next().map_or(&Value::Null, |(_, v)| v) {
        Value::Document(d) => d,
        other => {
            let path = format!("{SET_CLUSTER_PARAMETER}.{SET_CLUSTER_PARAMETER}");
            return Err(wrong_type(&path, other, "object"));
        }
    };
    let mut fields = arg.iter();
    let Some((name, value)) = fields.next() else {
        return Err(CommandError::new(NO_SUCH_KEY, "No cluster parameter provided"));
    };
    if fields.next().is_some() {
        let msg = "setClusterParameter only supports setting exactly one parameter";
        return Err(CommandError::new(INVALID_OPTIONS, msg));
    }
    let k = known(name)?;
    if k.name == audit_log::AUDIT_CONFIG {
        audit_log::runtime_enabled(ctx.shared)?;
    }
    let Value::Document(v) = value else {
        return Err(CommandError::new(BAD_VALUE, "Cluster parameter value must be an object"));
    };
    if v.get("_id").is_some() {
        return Err(CommandError::new(BAD_VALUE, "Can't have multiple _id fields in one document"));
    }
    let failed = |code, why: String| match k.prefixed {
        true => CommandError::new(
            code,
            format!("Failed parsing ClusterServerParameter '{name}' :: caused by :: {why}"),
        ),
        false => CommandError::new(code, why),
    };
    if v.get(PARAMETER_TIME).is_some() {
        let why = format!("BSON field '{}.{PARAMETER_TIME}' is a duplicate field", k.idl);
        return Err(failed(IDL_DUPLICATE_FIELD, why));
    }
    let mut parsed = (k.parse)(v).map_err(|(code, why)| failed(code, why))?;
    if k.name == super::presentation::TOPOLOGY_PRESENTATION {
        let before = super::presentation::stored(ctx.backend)?;
        let hosts = super::presentation::hosts(ctx.backend)?;
        let mark = ctx.backend.cluster_mark();
        parsed = super::presentation::next(&before, &parsed, &hosts)?
            .elected(&before, mark, super::presentation::REASON_TIMEOUT)
            .to_document();
    }
    let secs = u32::try_from(ctx.backend.now_ms() / 1000).unwrap_or(u32::MAX);
    let time_value = Value::Timestamp { time: secs, increment: 1 };
    let stored = joined(Document::new().with(PARAMETER_TIME, time_value.clone()), parsed);
    let all = ctx.backend.cluster_parameters()?;
    let before = shown(k, &all);
    let previous = stored_value(k, &all);
    ctx.backend.set_cluster_parameter(k.name, stored.to_bytes()?)?;
    // The value given, as it came, with its name and its new time (measured).
    let id = Document::new().with("_id", k.name).with(PARAMETER_TIME, time_value);
    let p = Document::new()
        .with("originalClusterServerParameter", before)
        .with("updatedClusterServerParameter", joined(id, v.clone()));
    ctx.backend.audit_event(AuditType::SetClusterParameter, p.clone());
    ctx.backend.audit_event(AuditType::UpdateCachedClusterServerParameter, p);
    if k.name == audit_log::AUDIT_CONFIG {
        let configure = audit_log::apply_audit_config(ctx.shared, &previous, &stored)?;
        ctx.backend.audit_event(AuditType::AuditConfigure, configure);
    }
    Ok(Document::new().with("ok", 1.0))
}

/// `getClusterParameter`: a name, a list of names, or `"*"` for all.
pub fn get_cluster_parameter<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
) -> Result<Document, CommandError> {
    admin_only(GET_CLUSTER_PARAMETER, ctx.db)?;
    // Recorded as asked, before the names are checked (measured).
    let asked = Document::new().with("requestedClusterServerParameters", ctx.first().clone());
    ctx.backend.audit_event(AuditType::GetClusterParameter, asked);
    let path = format!("{GET_CLUSTER_PARAMETER}.{GET_CLUSTER_PARAMETER}");
    let names: Vec<&str> = match ctx.first() {
        Value::String(s) if s == ALL_PARAMETERS => KNOWN.iter().map(|k| k.name).collect(),
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => {
            if a.is_empty() {
                let msg =
                    "Must supply at least one cluster server parameter name to getClusterParameter";
                return Err(CommandError::new(BAD_VALUE, msg));
            }
            let mut out = Vec::new();
            for (i, v) in a.iter().enumerate() {
                match v {
                    Value::String(s) => out.push(s.as_str()),
                    other => return Err(wrong_type(&format!("{path}.{i}"), other, "string")),
                }
            }
            out
        }
        other => return Err(wrong_types(&path, other, &["string"])),
    };
    let ks = names.iter().map(|n| known(n)).collect::<Result<Vec<_>, _>>()?;
    let stored = ctx.backend.cluster_parameters()?;
    let list: Vec<Value> = ks.iter().map(|k| Value::Document(shown(k, &stored))).collect();
    Ok(Document::new().with("clusterParameters", Value::Array(list)).with("ok", 1.0))
}
