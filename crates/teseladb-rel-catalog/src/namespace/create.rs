//! Translated from catalog/pg_namespace.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_namespace::NAMESPACE_RELATION_ID;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::get_namespace_oid;
use crate::forms::{Form, PgNamespace};

/// Writes a schema without privileges of its own.
pub fn create(s: &mut Session, name: &str, owner: Oid) -> SqlResult<Oid> {
    if get_namespace_oid(s, name, true)?.is_valid() {
        let text = format!("schema \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_SCHEMA, text));
    }
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, NAMESPACE_RELATION_ID)?;
    let row = PgNamespace { oid, nspname: name.to_owned(), nspowner: owner, nspacl: None };
    catalog.insert(s, NAMESPACE_RELATION_ID, row.row())?;
    Ok(oid)
}
