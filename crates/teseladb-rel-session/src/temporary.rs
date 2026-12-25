//! Translated from catalog/namespace.c of the reference (see NOTICE): the temporary tables of a session go when it asks for
//! it and when it ends, or some time after when it broke.

use teseladb_rel_catalog::namespace::{
    TempState, access_temp_namespace, forget_temp_namespace, remove_temp_namespace, temp_namespaces,
};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_store::online::alone;

use crate::node::activity::{all, now_one};
use crate::node::peers;

/// The temporary schemas of the session, if it has them.
fn schemas(s: &mut Session) -> SqlResult<Option<TempState>> {
    match s.call(functions::F_PG_MY_TEMP_SCHEMA, Oid::INVALID, &[])? {
        Some(schema) if schema.as_oid()?.is_valid() => access_temp_namespace(s).map(Some),
        _ => Ok(None),
    }
}

/// Drops what is in the temporary schema of the session: `ResetTempTableNamespace`.
pub fn reset(s: &mut Session) -> SqlResult<()> {
    match schemas(s)? {
        Some(state) => remove_temp_namespace(s, state.schema, true),
        None => Ok(()),
    }
}

/// The session ends, with no transaction open: its temporary schemas go too, because it can be long until another has its
/// number.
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
        remove_temp_namespace(s, schema, false)?;
        remove_temp_namespace(s, toast, false)?;
        forget_temp_namespace(s);
    }
    Ok(())
}

/// Drops the temporary schemas of the database whose sessions are not there: their nodes fell before they ended. The
/// background work of a node calls it, outside any transaction. Without the answer of every node it drops nothing.
///
/// # Errors
///
/// A node does not answer, or a schema cannot be dropped.
pub(crate) fn sweep(s: &mut Session) -> SqlResult<()> {
    let found = alone(s, temp_namespaces)?;
    if found.is_empty() {
        return Ok(());
    }
    let there: Vec<_> = all(&peers(s)?)?.iter().map(|a| a.backend.cast_unsigned()).collect();
    for (schema, number) in found.into_iter().filter(|(_, number)| !there.contains(number)) {
        alone(s, |s| {
            remove_temp_namespace(s, schema, false)?;
            // A session that has just come can have the number, and take the schema for its own.
            match now_one(s, number.cast_signed())? {
                None => Ok(()),
                Some(_) => Err(SqlError::new(
                    states::OBJECT_IN_USE,
                    format!("the temporary schema of session {number} is in use again"),
                )),
            }
        })?;
    }
    Ok(())
}
