//! Translated from `CheckRelationTableSpaceMove` and `SetRelationTableSpace` of commands/tablecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::change_tablespace;
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_catalog::namespace::is_other_temp_namespace;
use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_TEMP;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::has_storage;
use crate::rows::{class, save};
use crate::tablespace::of_database;

/// Whether a relation is not in a tablespace already. Fails if it cannot go there.
pub(crate) fn moves_to_tablespace(s: &mut Session, form: &PgClass, to: Oid) -> SqlResult<bool> {
    let now = form.reltablespace;
    if to == now || !now.is_valid() && to == of_database(s)? {
        return Ok(false);
    }
    if is_system_class(form) {
        let text = format!("cannot move system relation \"{}\"", form.relname);
        return Err(SqlError::unsupported(text));
    }
    if to == GLOBAL_TABLESPACE {
        let text = "only shared relations can be placed in pg_global tablespace";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    if form.relpersistence == RELPERSISTENCE_TEMP && is_other_temp_namespace(s, form.relnamespace)?
    {
        return Err(SqlError::unsupported("cannot move temporary tables of other sessions"));
    }
    Ok(true)
}

/// Notes that a relation is in a tablespace.
pub(crate) fn move_to_tablespace(s: &mut Session, relation: Oid, to: Oid) -> SqlResult<()> {
    let mut form = class(s, relation)?;
    form.reltablespace = if to == of_database(s)? { Oid::INVALID } else { to };
    save(s, &form)?;
    if !has_storage(form.relkind) {
        change_tablespace(s, PgClass::CATALOG, relation, form.reltablespace)?;
    }
    Ok(())
}
