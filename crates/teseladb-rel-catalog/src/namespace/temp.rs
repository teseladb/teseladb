//! The schemas of the temporary tables of a session (031 FR-008). Each session makes its own on first use, with its number,
//! which no other session of the cluster has while it is there, or has with another round ([`Round`]).

use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::ids::pg_namespace::{NAMESPACE_RELATION_ID, NSPNAME, OID};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_CREATE_TEMP;

use super::{create, get_namespace_oid, path};
use crate::acl::{AclResult, object_check};
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::dependency::{Deletion, drop_object};
use crate::forms::{Form, PgNamespace};
use crate::lsyscache::{get_database_name, get_namespace_name};
use crate::object::ObjectAddress;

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

/// What tells the session from another one of the cluster with its number: how many times the numbers of the nodes went
/// round before that of its own. It is 0 but in a cluster that has had more than a thousand nodes.
#[derive(Default)]
pub struct Round(pub u64);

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

/// A temporary schema for the session. One that is there is of a session that had its number and broke: it is emptied.
fn empty(s: &mut Session, name: &str) -> SqlResult<Oid> {
    let found = get_namespace_oid(s, name, true)?;
    if found.is_valid() {
        remove_temp_namespace(s, found, true)?;
        // It is locked now. A node may have taken it away until then.
        if path::exists(s, found)? {
            return Ok(found);
        }
    }
    create(s, name, BOOTSTRAP_SUPERUSER)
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
    let mut number = s.env().backend().to_string();
    let round = s.slot::<Round>().0;
    if round > 0 {
        // The names differ from the start: nobody waits for the transaction of another to know whether it is taken.
        number = format!("{number}_{round}");
    }
    let schema = empty(s, &format!("{TABLES}{number}"))?;
    let toast = empty(s, &format!("{LARGE_VALUES}{number}"))?;
    crate::increment(s)?;
    let state = TempState { schema, toast };
    s.slot::<Slot>().0 = state;
    path::forget(s);
    Ok(state)
}

/// Drops what is in a temporary schema, and the schema too unless it is kept: `RemoveTempRelations`.
pub fn remove_temp_namespace(s: &mut Session, schema: Oid, is_kept: bool) -> SqlResult<()> {
    let how = Deletion {
        cascade: true,
        internal: true,
        quietly: true,
        skip_original: is_kept,
        skip_extensions: true,
        ..Deletion::default()
    };
    drop_object(s, ObjectAddress::new(PgNamespace::CATALOG, schema), how)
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
        // The round comes after it.
        let number = number.and_then(|n| n.split('_').next()?.parse().ok());
        if let Some(number) = number {
            found.push((row.oid(OID)?, number));
        }
    }
    Ok(found)
}
