//! The schemas of the temporary tables of a session (031 FR-008). Each session makes its own on first use, with a number
//! no other session of the cluster has.

use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::ids::pg_namespace::{NAMESPACE_RELATION_ID, NSPNAME, OID};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_CREATE_TEMP;

use super::{create, path};
use crate::acl::{AclResult, object_check};
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::lsyscache::{get_database_name, get_namespace_name};

const TABLES: &str = "pg_temp_";
const LARGE_VALUES: &str = "pg_toast_temp_";

/// The temporary schemas of the session; the invalid identifier while it has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TempState {
    /// That of the tables.
    pub schema: Oid,
    /// That of their large values.
    pub toast: Oid,
}

#[derive(Default)]
struct Slot(TempState);

/// The temporary schemas, without those of a transaction that was undone.
pub(crate) fn current(s: &mut Session) -> SqlResult<TempState> {
    let state = s.slot::<Slot>().0;
    if state.schema.is_valid() && !path::exists(s, state.schema)? {
        s.slot::<Slot>().0 = TempState::default();
    }
    Ok(s.slot::<Slot>().0)
}

/// Says that the transaction has to do with temporary objects, which is why it cannot be prepared.
pub fn note_temp_access(s: &mut Session) {
    let text = "cannot PREPARE a transaction that has operated on temporary objects";
    s.txn().cannot_prepare(s, SqlError::unsupported(text));
}

/// The temporary schemas of the session, made if it has none.
pub fn access_temp_namespace(s: &mut Session) -> SqlResult<TempState> {
    note_temp_access(s);
    let state = current(s)?;
    if state.schema.is_valid() {
        return Ok(state);
    }
    let (database, user) = (s.database, s.user);
    let allowed = object_check(s, DATABASE_RELATION_ID, database, user, ACL_CREATE_TEMP)?;
    if allowed != AclResult::Ok {
        let name = get_database_name(s, database)?.unwrap_or_default();
        return Err(SqlError::new(
            states::INSUFFICIENT_PRIVILEGE,
            format!("permission denied to create temporary tables in database \"{name}\""),
        ));
    }
    // No two sessions of the cluster get the same identifier, so neither do they get the same name.
    let number = s.catalog().new_oid(s, NAMESPACE_RELATION_ID)?;
    let schema = create(s, &format!("{TABLES}{number}"), BOOTSTRAP_SUPERUSER)?;
    let toast = create(s, &format!("{LARGE_VALUES}{number}"), BOOTSTRAP_SUPERUSER)?;
    crate::increment(s)?;
    let state = TempState { schema, toast };
    s.slot::<Slot>().0 = state;
    path::forget(s);
    Ok(state)
}

/// Forgets the temporary schemas: they are no longer there.
pub fn forget_temp_namespace(s: &mut Session) {
    s.slot::<Slot>().0 = TempState::default();
    path::forget(s);
}

/// Whether a schema is that of the temporary tables of the session.
pub fn is_temp_namespace(s: &mut Session, schema: Oid) -> bool {
    schema.is_valid() && s.slot::<Slot>().0.schema == schema
}

/// Whether a schema is that of the large values of the temporary tables of the session.
pub fn is_temp_toast_namespace(s: &mut Session, schema: Oid) -> bool {
    schema.is_valid() && s.slot::<Slot>().0.toast == schema
}

/// Whether a schema is one of those two.
pub fn is_temp_or_toast_namespace(s: &mut Session, schema: Oid) -> bool {
    let state = s.slot::<Slot>().0;
    schema.is_valid() && [state.schema, state.toast].contains(&schema)
}

/// Whether a schema is a temporary one of any session.
pub fn is_any_temp_namespace(s: &mut Session, schema: Oid) -> SqlResult<bool> {
    let temporary = |n: String| n.starts_with(TABLES) || n.starts_with(LARGE_VALUES);
    get_namespace_name(s, schema).map(|n| n.is_some_and(temporary))
}

/// Whether a schema is a temporary one of another session.
pub fn is_other_temp_namespace(s: &mut Session, schema: Oid) -> SqlResult<bool> {
    Ok(!is_temp_or_toast_namespace(s, schema) && is_any_temp_namespace(s, schema)?)
}

/// The temporary schemas there are in the database with the number of each, so that the node can take away those of the
/// sessions that ended without doing it.
pub fn temp_namespaces(s: &mut Session) -> SqlResult<Vec<(Oid, u32)>> {
    let mut found = Vec::new();
    for row in s.catalog().scan(s, NAMESPACE_RELATION_ID, &[])? {
        let name = row.str(NSPNAME)?;
        let number = name.strip_prefix(TABLES).or_else(|| name.strip_prefix(LARGE_VALUES));
        if let Some(number) = number.and_then(|n| n.parse().ok()) {
            found.push((row.oid(OID)?, number));
        }
    }
    Ok(found)
}
