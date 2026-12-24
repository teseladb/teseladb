//! Translated from `ATExecAddIndex`, `ATExecAddIndexConstraint` and `RenameRelationInternal` of commands/tablecmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::dependency::index_constraint;
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_relname_relid;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_INDEX, RELKIND_PARTITIONED_INDEX, RELKIND_PARTITIONED_TABLE,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, IndexStmt, Node};

use super::{Work, malformed, notice};
use crate::index::{Defining, define_index, use_as_constraint};
use crate::rows::{class, save};
use crate::table::rename_constraint;
use crate::types::rename_type;

fn index_of(step: &AlterTableCmd) -> SqlResult<&IndexStmt> {
    match &step.def {
        Some(Node::IndexStmt(stmt)) => Ok(stmt),
        _ => Err(malformed(step.subtype)),
    }
}

/// Makes an index of the table. `again` is for one a change of type made again, about whose rights nothing is asked.
pub(super) fn add(
    s: &mut Session,
    work: &Work<'_>,
    at: usize,
    of: &Relation,
    step: &AlterTableCmd,
    again: bool,
) -> SqlResult<ObjectAddress> {
    let how = Defining {
        is_alter_table: true,
        check_rights: !again,
        // The rows are going to be written again, with their entries.
        skip_build: work.tables[at].rewrite != 0,
        text: work.text,
        ..Defining::default()
    };
    let index = define_index(s, of.oid, index_of(step)?, how)?;
    Ok(ObjectAddress::new(PgClass::CATALOG, index))
}

/// `ADD CONSTRAINT … USING INDEX`.
pub(super) fn add_constraint(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let stmt = index_of(step)?;
    if of.kind == RELKIND_PARTITIONED_TABLE {
        return Err(SqlError::unsupported(
            "ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables",
        ));
    }
    let index = s.relation(stmt.index_oid)?;
    if !index.index.as_ref().is_some_and(|i| i.unique) {
        return Err(SqlError::internal(format!("index \"{}\" is not unique", index.name)));
    }
    let name = stmt.idxname.as_deref().unwrap_or(&index.name);
    if name != index.name {
        let text = format!(
            "ALTER TABLE / ADD CONSTRAINT USING INDEX will rename index \"{}\" to \"{name}\"",
            index.name
        );
        notice(s, text);
        rename_relation(s, index.oid, name)?;
        increment(s)?;
    }
    let table = class(s, of.oid)?;
    let constraint = use_as_constraint(s, &table, stmt, name)?;
    Ok(ObjectAddress::new(PgConstraint::CATALOG, constraint))
}

/// Gives a relation another name, and with it the type of its rows, or the constraint an index is of. It asks nothing.
pub(crate) fn rename_relation(s: &mut Session, relation: Oid, name: &str) -> SqlResult<()> {
    let mut form = class(s, relation)?;
    if get_relname_relid(s, name, form.relnamespace)?.is_valid() {
        let text = format!("relation \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_TABLE, text));
    }
    form.relname = name.to_owned();
    save(s, &form)?;
    if form.reltype.is_valid() {
        rename_type(s, form.reltype, name)?;
    }
    if matches!(form.relkind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX) {
        let constraint = index_constraint(s, relation)?;
        if constraint.is_valid() {
            rename_constraint(s, constraint, name)?;
        }
    }
    Ok(())
}
