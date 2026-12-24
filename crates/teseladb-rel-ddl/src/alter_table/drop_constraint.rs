//! Translated from `ATExecDropConstraint` and `dropconstraint_internal` of commands/tablecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::dependency::drop_object;
use teseladb_rel_catalog::forms::{Form, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::children;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::ids::pg_constraint::{
    CONSTRAINT_CHECK, CONSTRAINT_FOREIGN, CONSTRAINT_NOTNULL,
};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, DropBehavior};

use super::drop_column::how;
use super::{check_free, invalid_table, named, not_now, notice, open_free, permit};
use crate::rows::{column, save};
use crate::table::{not_null_by_name, not_null_column, relation_constraints};

pub(super) fn constraint_named(
    s: &mut Session,
    table: Oid,
    name: &str,
) -> SqlResult<Option<PgConstraint>> {
    Ok(relation_constraints(s, table)?.into_iter().find(|c| c.conname == name))
}

pub(super) fn no_constraint(name: &str, of: &Relation) -> SqlError {
    let text = format!("constraint \"{name}\" of relation \"{}\" does not exist", of.name);
    SqlError::new(states::UNDEFINED_OBJECT, text)
}

/// `DROP CONSTRAINT`.
pub(super) fn remove(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
) -> SqlResult<()> {
    let name = named(step)?;
    match constraint_named(s, of.oid, name)? {
        Some(form) => {
            drop_one(s, of, form, step.behavior, step.recurse, false, mode)?;
        }
        None if step.missing_ok => {
            let text = no_constraint(name, of).message;
            notice(s, format!("{text}, skipping"));
        }
        None => return Err(no_constraint(name, of)),
    }
    Ok(())
}

/// The columns of the keys whose columns take no nulls: the primary key, also one that is not valid yet in a partitioned
/// table, and the replica identity.
fn key_columns(s: &mut Session, of: &Relation) -> SqlResult<(Vec<i16>, Vec<i16>)> {
    let (_, identity) = key_indexes(s, of)?;
    let (mut primary, mut of_identity) = (Vec::new(), Vec::new());
    for index in &of.indexes {
        let relation = s.relation(*index)?;
        let Some(info) = &relation.index else { continue };
        let key = &info.columns[..info.key_columns];
        if info.primary {
            primary.extend_from_slice(key);
        }
        if *index == identity {
            of_identity.extend_from_slice(key);
        }
    }
    Ok((primary, of_identity))
}

/// Looks at whether a column can take nulls again, and notes that it does.
fn take_nulls(s: &mut Session, of: &Relation, form: &PgConstraint) -> SqlResult<String> {
    let mut column = column(s, of.oid, not_null_column(form)?)?;
    let name = column.attname.clone();
    let (primary, identity) = key_columns(s, of)?;
    if primary.contains(&column.attnum) {
        return Err(invalid_table(format!("column \"{name}\" is in a primary key")));
    }
    if identity.contains(&column.attnum) {
        let text = format!("column \"{name}\" is in index used as replica identity");
        return Err(invalid_table(text));
    }
    if column.attidentity != 0 {
        let text = format!("column \"{name}\" of relation \"{}\" is an identity column", of.name);
        return Err(not_now(text));
    }
    if column.attnotnull {
        column.attnotnull = false;
        save(s, &column)?;
    }
    Ok(name)
}

/// Drops a constraint of a table, and its copies in those that inherit from it.
pub(super) fn drop_one(
    s: &mut Session,
    of: &Relation,
    form: PgConstraint,
    behavior: DropBehavior,
    recurse: bool,
    recursing: bool,
    mode: i32,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    if recursing {
        let kinds = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_FOREIGN_TABLE];
        permit(s, AlterTableType::AtDropConstraint, of, &kinds)?;
    }
    let name = &form.conname;
    if form.coninhcount > 0 && !recursing {
        let text =
            format!("cannot drop inherited constraint \"{name}\" of relation \"{}\"", of.name);
        return Err(invalid_table(text));
    }
    let mut column_name = String::new();
    if form.contype == CONSTRAINT_NOTNULL {
        column_name = take_nulls(s, of, &form)?;
    }
    if form.contype == CONSTRAINT_FOREIGN && form.confrelid != of.oid {
        // Its triggers go too.
        s.txn().lock_table(s, form.confrelid, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        let other = s.relation(form.confrelid)?;
        check_free(s, &other)?;
    }
    let object = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
    drop_object(s, object, how(behavior))?;
    let inherited = matches!(form.contype, CONSTRAINT_CHECK | CONSTRAINT_NOTNULL);
    if form.connoinherit || !inherited && of.kind == RELKIND_PARTITIONED_TABLE {
        return Ok(object);
    }
    for child in children(s, of.oid, true, mode)? {
        let child = open_free(s, child)?;
        let mut copy = if form.contype == CONSTRAINT_NOTNULL {
            not_null_by_name(s, child.oid, &column_name)?.ok_or_else(|| {
                SqlError::internal(format!(
                    "cache lookup failed for not-null constraint on column \"{column_name}\" of \
                     relation {}",
                    child.oid
                ))
            })?
        } else {
            constraint_named(s, child.oid, name)?.ok_or_else(|| no_constraint(name, &child))?
        };
        if !matches!(copy.contype, CONSTRAINT_CHECK | CONSTRAINT_NOTNULL) {
            return Err(SqlError::internal(
                "inherited constraint is not a CHECK or not-null constraint",
            ));
        }
        if copy.coninhcount <= 0 {
            let text =
                format!("relation {} has non-inherited constraint \"{}\"", child.oid, copy.conname);
            return Err(SqlError::internal(text));
        }
        if recurse && copy.coninhcount == 1 && !copy.conislocal {
            drop_one(s, &child, copy, behavior, recurse, true, mode)?;
            continue;
        }
        copy.coninhcount -= 1;
        copy.conislocal |= !recurse && copy.coninhcount == 0;
        save(s, &copy)?;
        increment(s)?;
    }
    Ok(object)
}
