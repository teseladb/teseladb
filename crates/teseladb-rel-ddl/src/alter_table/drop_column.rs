//! Translated from `ATExecDropColumn` of commands/tablecmds.c and from `has_partition_attrs` of catalog/partition.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::dependency::{Deletion, drop_objects};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::children;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::partition::partition_key;
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, DropBehavior};

use super::{
    column_named, invalid_table, named, no_column, notice, open_free, permit, without_only,
};
use crate::rows::save;
use crate::table::columns_of;

/// Whether some of these columns are in the key of a partitioned table; if so, whether they are inside an expression of it.
pub(crate) fn in_partition_key(
    s: &mut Session,
    table: Oid,
    columns: &[i16],
) -> SqlResult<Option<bool>> {
    if s.relation(table)?.kind != RELKIND_PARTITIONED_TABLE {
        return Ok(None);
    }
    let Some(key) = partition_key(s, table)? else { return Ok(None) };
    for part in &key.columns {
        match &part.expr {
            None if columns.contains(&part.attribute) => return Ok(Some(false)),
            Some(expr) if columns_of(expr).iter().any(|c| columns.contains(c)) => {
                return Ok(Some(true));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// How a command drops what depends on something.
pub(super) fn how(behavior: DropBehavior) -> Deletion {
    Deletion { cascade: behavior == DropBehavior::DropCascade, ..Deletion::default() }
}

fn gather(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
    recursing: bool,
    found: &mut Vec<ObjectAddress>,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    if recursing {
        let kinds = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_FOREIGN_TABLE];
        permit(s, AlterTableType::AtDropColumn, of, &kinds)?;
    }
    let name = named(step)?;
    let Some(column) = column_named(s, of.oid, name)? else {
        if !step.missing_ok || recursing {
            return Err(no_column(name, of));
        }
        let text =
            format!("column \"{name}\" of relation \"{}\" does not exist, skipping", of.name);
        notice(s, text);
        return Ok(ObjectAddress::default());
    };
    if column.attnum <= 0 {
        return Err(SqlError::unsupported(format!("cannot drop system column \"{name}\"")));
    }
    if column.attinhcount > 0 && !recursing {
        return Err(invalid_table(format!("cannot drop inherited column \"{name}\"")));
    }
    if in_partition_key(s, of.oid, &[column.attnum])?.is_some() {
        return Err(invalid_table(format!(
            "cannot drop column \"{name}\" because it is part of the partition key of relation \
             \"{}\"",
            of.name
        )));
    }
    let below = children(s, of.oid, true, mode)?;
    if !below.is_empty() && of.kind == RELKIND_PARTITIONED_TABLE && !step.recurse {
        let text = "cannot drop column from only the partitioned table when partitions exist";
        return Err(without_only(invalid_table(text)));
    }
    for child in below {
        let child = open_free(s, child)?;
        let mut inherited = column_named(s, child.oid, name)?.ok_or_else(|| {
            SqlError::internal(format!(
                "cache lookup failed for attribute \"{name}\" of relation {}",
                child.oid
            ))
        })?;
        if inherited.attinhcount <= 0 {
            let text = format!("relation {} has non-inherited attribute \"{name}\"", child.oid);
            return Err(SqlError::internal(text));
        }
        if step.recurse && inherited.attinhcount == 1 && !inherited.attislocal {
            gather(s, &child, step, mode, true, found)?;
            continue;
        }
        inherited.attinhcount -= 1;
        inherited.attislocal |= !step.recurse;
        save(s, &inherited)?;
        increment(s)?;
    }
    let object = ObjectAddress::column(of.oid, column.attnum);
    found.push(object);
    Ok(object)
}

/// Drops a column of a table and of those that have it only from it.
pub(super) fn remove(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
) -> SqlResult<ObjectAddress> {
    let mut found = Vec::new();
    let object = gather(s, of, step, mode, false, &mut found)?;
    if !found.is_empty() {
        drop_objects(s, &found, how(step.behavior))?;
    }
    Ok(object)
}
