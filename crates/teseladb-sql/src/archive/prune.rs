//! The files a filter rules out by the least and greatest values the manifest keeps of each (025 FR-067). The
//! filter is the scan's (`ScanRequest::prefilter`): conditions `{field: {$op: value}}` joined by `$and` and `$or`.
//! A file is ruled out only when no value between its bounds can meet the filter; a field without bounds, values of
//! types that do not compare, and any other condition keep it.

use std::cmp::Ordering;

use teseladb_bson::{Document, Value};

/// The least and greatest values of the fields of a file, as its manifest entry keeps them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bounds {
    /// The least value of each field.
    pub min: Document,
    /// The greatest value of each field.
    pub max: Document,
}

impl Bounds {
    /// The bounds of a manifest entry: its `min` and `max` BSON documents; none when they do not read.
    pub fn from_entry(min: &[u8], max: &[u8]) -> Self {
        let read = |bytes: &[u8]| Document::from_stored(bytes.to_vec()).unwrap_or_default();
        Self { min: read(min), max: read(max) }
    }
}

/// The order of two values when both are numbers, both texts, both dates, both identifiers or both booleans.
pub(crate) fn order(a: &Value, b: &Value) -> Option<Ordering> {
    let number = |v: &Value| match v {
        Value::Int32(n) => Some(f64::from(*n)),
        Value::Int64(n) => Some(*n as f64),
        Value::Double(n) => Some(*n),
        _ => None,
    };
    match (a, b) {
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        (Value::DateTime(a), Value::DateTime(b)) => Some(a.cmp(b)),
        (Value::ObjectId(a), Value::ObjectId(b)) => Some(a.cmp(b)),
        (Value::Boolean(a), Value::Boolean(b)) => Some(a.cmp(b)),
        (Value::Int64(a), Value::Int64(b)) => Some(a.cmp(b)),
        _ => number(a)?.partial_cmp(&number(b)?),
    }
}

/// Whether some value in `[min, max]` can meet `op value`.
fn may_meet(op: &str, value: &Value, min: &Value, max: &Value) -> bool {
    let (Some(low), Some(high)) = (order(min, value), order(max, value)) else { return true };
    match op {
        "$eq" => low != Ordering::Greater && high != Ordering::Less,
        "$ne" => !(low == Ordering::Equal && high == Ordering::Equal),
        "$lt" => low == Ordering::Less,
        "$lte" => low != Ordering::Greater,
        "$gt" => high == Ordering::Greater,
        "$gte" => high != Ordering::Less,
        _ => true,
    }
}

/// Whether a file with `bounds` may hold a document that meets `filter`: false rules the file out.
pub fn prune(filter: &Document, bounds: &Bounds) -> bool {
    filter.iter().all(|(key, condition)| match (key, condition) {
        ("$and", Value::Array(parts)) => parts.iter().all(|part| part_may_meet(part, bounds)),
        ("$or", Value::Array(parts)) => parts.iter().any(|part| part_may_meet(part, bounds)),
        (field, Value::Document(ops)) => {
            let (Some(min), Some(max)) = (bounds.min.get(field), bounds.max.get(field)) else {
                return true;
            };
            ops.iter().all(|(op, value)| may_meet(op, value, min, max))
        }
        _ => true,
    })
}

fn part_may_meet(part: &Value, bounds: &Bounds) -> bool {
    match part {
        Value::Document(part) => prune(part, bounds),
        _ => true,
    }
}
