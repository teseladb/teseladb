//! Translated from catalog/namespace.c of the reference (see NOTICE): the temporary tables of a session go when it asks for
//! it and when it ends.

use teseladb_rel_catalog::dependency::{Deletion, drop_object};
use teseladb_rel_catalog::forms::{Form, PgNamespace};
use teseladb_rel_catalog::namespace::{TempState, access_temp_namespace, forget_temp_namespace};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Oid, Session, SqlResult, functions};

/// The temporary schemas of the session, if it has them.
fn schemas(s: &mut Session) -> SqlResult<Option<TempState>> {
    match s.call(functions::F_PG_MY_TEMP_SCHEMA, Oid::INVALID, &[])? {
        Some(schema) if schema.as_oid()?.is_valid() => access_temp_namespace(s).map(Some),
        _ => Ok(None),
    }
}

fn remove(s: &mut Session, schema: Oid, skip_original: bool) -> SqlResult<()> {
    let how = Deletion {
        cascade: true,
        internal: true,
        quietly: true,
        skip_original,
        skip_extensions: true,
        ..Deletion::default()
    };
    drop_object(s, ObjectAddress::new(PgNamespace::CATALOG, schema), how)
}

/// Drops what is in the temporary schema of the session: `ResetTempTableNamespace`.
pub fn reset(s: &mut Session) -> SqlResult<()> {
    match schemas(s)? {
        Some(state) => remove(s, state.schema, true),
        None => Ok(()),
    }
}

/// The session ends, with no transaction open: its temporary schemas go too, because no other session takes their names.
pub fn end(s: &mut Session) -> SqlResult<()> {
    s.txn().begin(s, Isolation::ReadCommitted, false, false)?;
    let removed = seen(s);
    if removed.is_ok() {
        return s.txn().commit(s);
    }
    s.txn().rollback(s)?;
    removed
}

fn seen(s: &mut Session) -> SqlResult<()> {
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let removed = remove_all(s);
    s.txn().pop_snapshot(s);
    removed
}

fn remove_all(s: &mut Session) -> SqlResult<()> {
    if let Some(TempState { schema, toast }) = schemas(s)? {
        remove(s, schema, false)?;
        remove(s, toast, false)?;
        forget_temp_namespace(s);
    }
    Ok(())
}
