//! Translated from commands/functioncmds.c, catalog/pg_proc.c, catalog/pg_cast.c and commands/proclang.c of the reference
//! (see NOTICE): the commands that define functions, procedures, conversions between types, transforms and languages.

mod alter;
mod attributes;
mod body;
mod casts;
mod create;
mod language;
mod parameters;
mod procedure;
#[cfg(test)]
mod tests;
mod transforms;

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::{Form, PgAggregate, PgProc, PgType};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_namespace_name};
use teseladb_rel_catalog::namespace::{is_any_temp_namespace, is_temp_namespace};
use teseladb_rel_catalog::object::{ObjectAddress, object_namespace};
use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_USAGE;

pub use alter::alter;
pub use casts::{NewCast, create as create_cast, store as store_cast};
pub use create::create;
pub use language::create as create_language;
pub use parameters::{Parameters, interpret as interpret_parameters};
pub use procedure::{NewFunction, define};
pub use transforms::create as create_transform;

/// Takes a function out of the catalogs, or an aggregate, which has a second row: `RemoveFunctionById`.
pub fn remove(s: &mut Session, function: Oid) -> SqlResult<()> {
    let catalog = s.catalog();
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let is_aggregate = row.char(pg_proc::PROKIND)? == pg_proc::PROKIND_AGGREGATE;
    catalog.delete(s, PgProc::CATALOG, &row)?;
    if is_aggregate {
        let row = s.lookup(CacheId::Aggfnoid, &[function.into()])?.ok_or_else(|| {
            let of = format!("pg_aggregate tuple for function {function}");
            SqlError::internal(format!("cache lookup failed for {of}"))
        })?;
        catalog.delete(s, PgAggregate::CATALOG, &row)?;
    }
    Ok(())
}

/// Fails when a schema has already a function with a name and the types of its arguments: `IsThereFunctionInNamespace`.
pub fn require_no_function(
    s: &mut Session,
    name: &str,
    arguments: &[Oid],
    schema: Oid,
) -> SqlResult<()> {
    if procedure::existing(s, name, arguments, schema)?.is_none() {
        return Ok(());
    }
    let mut types = Vec::with_capacity(arguments.len());
    for of in arguments {
        types.push(format_type_be(s, *of)?);
    }
    let schema = get_namespace_name(s, schema)?.unwrap_or_default();
    let message =
        format!("function {name}({}) already exists in schema \"{schema}\"", types.join(", "));
    Err(SqlError::new(states::DUPLICATE_FUNCTION, message))
}

/// Fails when the user cannot use a type.
fn require_type(s: &mut Session, of: Oid) -> SqlResult<()> {
    let user = s.user;
    match object_check(s, PgType::CATALOG, of, user, ACL_USAGE)? {
        AclResult::Ok => Ok(()),
        result => Err(denied_type(s, result, of)?),
    }
}

/// Says that an object will go at the end of the session, when it needs a temporary one. One of the temporary schema of
/// the session can need others of it.
fn tell_temporary(
    s: &mut Session,
    name: &str,
    schema: Oid,
    needs: &[ObjectAddress],
) -> SqlResult<()> {
    let own = is_temp_namespace(s, schema);
    for object in needs {
        let of = object_namespace(s, object.catalog, object.object)?;
        if !of.is_valid() || !is_any_temp_namespace(s, of)? || (own && is_temp_namespace(s, of)) {
            continue;
        }
        let what = description(s, *object, false)?.unwrap_or_default();
        let message = format!("function \"{name}\" will be effectively temporary");
        s.notice(SqlError::notice(message).detail(format!("It depends on temporary {what}.")));
        return Ok(());
    }
    Ok(())
}

/// The error of a definition that is wrong.
fn invalid(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_FUNCTION_DEFINITION, message)
}

/// The same for an object that is not a function.
fn invalid_object(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}
