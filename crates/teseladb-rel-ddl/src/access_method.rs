//! Translated from commands/amcmds.c of the reference (see NOTICE): `CREATE ACCESS METHOD`.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::dependency::{DependencyType, record, record_on_current_extension};
use teseladb_rel_catalog::forms::{Form, PgAm, PgProc};
use teseladb_rel_catalog::lsyscache::{get_func_name, get_func_rettype};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_am::{AMTYPE_INDEX, AMTYPE_TABLE};
use teseladb_rel_core::ids::pg_type::{INDEX_AM_HANDLEROID, INTERNALOID, TABLE_AM_HANDLEROID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CreateAmStmt, Node};
use teseladb_rel_parse::analyze::func::lookup_function;

use crate::names::{NAME_MAX, clip};
use crate::rows::{add, new_oid};

/// The function that makes a method of a kind.
fn handler(s: &mut Session, name: &[Node], kind: u8) -> SqlResult<Oid> {
    if name.is_empty() {
        let text = "handler function is not specified";
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, text));
    }
    let found = lookup_function(s, name, Some(&[INTERNALOID]), false)?;
    let (wanted, type_name) = match kind {
        AMTYPE_INDEX => (INDEX_AM_HANDLEROID, "index_am_handler"),
        AMTYPE_TABLE => (TABLE_AM_HANDLEROID, "table_am_handler"),
        other => {
            let text = format!("unrecognized access method type \"{}\"", char::from(other));
            return Err(SqlError::internal(text));
        }
    };
    if get_func_rettype(s, found)? != wanted {
        let name = get_func_name(s, found)?.unwrap_or_default();
        let text = format!("function {name} must return type {type_name}");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    Ok(found)
}

/// `CREATE ACCESS METHOD`.
pub(crate) fn create_access_method(
    s: &mut Session,
    stmt: &CreateAmStmt,
) -> SqlResult<ObjectAddress> {
    let name = stmt.amname.as_deref().unwrap_or_default();
    let user = s.user;
    if !is_superuser(s, user)? {
        let text = format!("permission denied to create access method \"{name}\"");
        let error = SqlError::new(states::INSUFFICIENT_PRIVILEGE, text);
        return Err(error.hint("Must be superuser to create an access method."));
    }
    if s.lookup(CacheId::Amname, &[name.into()])?.is_some() {
        let text = format!("access method \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    let handler = handler(s, &stmt.handler_name, stmt.amtype)?;
    let oid = new_oid::<PgAm>(s)?;
    let form = PgAm {
        oid,
        amname: clip(name, NAME_MAX).to_owned(),
        amhandler: handler,
        amtype: stmt.amtype,
    };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgAm::CATALOG, oid);
    record(s, itself, ObjectAddress::new(PgProc::CATALOG, handler), DependencyType::Normal)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}
