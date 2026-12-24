//! The version of the tables that give the texts their order. Keys written with one order are never read with another:
//! an index says which it was written with, and one of another version has to be made again.

use teseladb_keys::rel::{DESCRIPTOR, TableSpace, tag};
use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use crate::key::{Codec, KeyColumn, orders_by_bytes};

/// The version of this build.
pub fn now() -> &'static str {
    teseladb_collation::uca_version()
}

/// The version some keys are written with, when a text in them has an order of its own.
pub fn needed(s: &mut Session, keys: &[KeyColumn]) -> SqlResult<Option<&'static str>> {
    let mut collations = Vec::new();
    // The columns of a row can have any collation, and it can change: its keys are always of a version.
    if !keys.iter().all(|k| gather(&k.codec, &mut collations)) {
        return Ok(Some(now()));
    }
    for collation in collations {
        let SortKeys(sort_key) = *s.slot::<SortKeys>();
        if matches!(sort_key(s, collation, "")?, SortKey::Key(_)) {
            return Ok(Some(now()));
        }
    }
    Ok(None)
}

/// Adds the collations of an encoding; `false` when they are not known.
fn gather(codec: &Codec, out: &mut Vec<Oid>) -> bool {
    match codec {
        Codec::Text { collation, .. } if !orders_by_bytes(*collation) => out.push(*collation),
        Codec::Array(inner, _) | Codec::Range(inner, _) => return gather(inner, out),
        Codec::Record => return false,
        _ => {}
    }
    true
}

/// The key of the record of an index.
pub fn record(space: TableSpace, part: u32) -> Vec<u8> {
    let mut key = space.part(DESCRIPTOR);
    key.extend_from_slice(&part.to_be_bytes());
    key
}

/// The record of an index.
pub fn write(version: &str) -> Vec<u8> {
    let mut out = vec![tag::RECORD];
    out.extend_from_slice(version.as_bytes());
    out
}

/// The error of an index in another order.
#[cold]
pub fn changed(name: &str) -> SqlError {
    SqlError::new(
        states::INDEX_CORRUPTED,
        format!("the texts of \"{name}\" are in the order of another version of the collations"),
    )
    .hint("Build it again with REINDEX.")
}
