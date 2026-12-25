//! The resources (FR-022): the options in force.

use teseladb_json::{Number, Object, Value, to_string};

use crate::calls::Limits;
use crate::jsonrpc::{ErrorObject, INVALID_PARAMS};
use crate::versions::Revision;

/// The options in force.
pub const CONFIG: &str = "config://config";

const JSON: &str = "application/json";

/// `resources/list`.
#[must_use]
pub fn list() -> Object {
    let mut entry = Object::new();
    entry.insert("uri", CONFIG);
    entry.insert("name", "config");
    entry.insert("description", "The limits of each statement and the protocol revision");
    entry.insert("mimeType", JSON);
    let mut o = Object::new();
    o.insert("resources", Value::Array(vec![Value::Object(entry)]));
    o
}

/// `resources/templates/list`: there is none.
#[must_use]
pub fn templates() -> Object {
    let mut o = Object::new();
    o.insert("resourceTemplates", Value::Array(Vec::new()));
    o
}

/// `resources/read` of `uri`.
///
/// # Errors
///
/// There is no resource with that URI.
pub fn read(uri: &str, limits: &Limits, revision: Revision) -> Result<Object, ErrorObject> {
    if uri != CONFIG {
        return Err(ErrorObject::new(INVALID_PARAMS, format!("Resource not found: {uri}")));
    }
    let count = |n: u64| Value::Number(Number::UInt(n));
    let mut config = Object::new();
    config.insert("maxRows", count(limits.max_rows));
    config.insert("maxBytes", count(limits.max_bytes));
    config.insert("maxTimeMS", count(limits.max_time_ms));
    config.insert("protocolVersion", revision.name());
    let mut contents = Object::new();
    contents.insert("uri", uri);
    contents.insert("mimeType", JSON);
    contents.insert("text", to_string(&Value::Object(config)).unwrap_or_default());
    let mut o = Object::new();
    o.insert("contents", Value::Array(vec![Value::Object(contents)]));
    Ok(o)
}
