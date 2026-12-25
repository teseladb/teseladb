//! Translated from the checks of commands/tablecmds.c of the reference (see NOTICE) before a relation is changed.

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_TEMP;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::RangeVar;

use crate::rows::class;

fn refused(text: String) -> SqlError {
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
}

/// Fails for a catalog, which no command changes unless the session says it can.
pub(crate) fn not_a_system_catalog(s: &Session, form: &PgClass, name: &str) -> SqlResult<()> {
    if is_system_class(form) && !s.guc.on("allow_system_table_mods", false) {
        return Err(refused(format!("permission denied: \"{name}\" is a system catalog")));
    }
    Ok(())
}

/// Fails for a relation of another user and for a catalog. A name that stands for nothing passes.
pub(crate) fn owns_relation(s: &mut Session, var: &RangeVar, relation: Oid) -> SqlResult<()> {
    if !relation.is_valid() {
        return Ok(());
    }
    let form = class(s, relation)?;
    let name = var.relname.as_deref().unwrap_or_default();
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, relation, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(form.relkind), name));
    }
    not_a_system_catalog(s, &form, name)
}

/// Fails for a temporary relation where nothing that lives after the command can be made.
pub(crate) fn temp_is_allowed(s: &mut Session, persistence: u8) -> SqlResult<()> {
    if persistence == RELPERSISTENCE_TEMP && s.slot::<SecurityContext>().restricted {
        let text = "cannot create temporary table within security-restricted operation";
        return Err(refused(text.to_owned()));
    }
    Ok(())
}
