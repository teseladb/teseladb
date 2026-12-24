//! Translated from catalog/pg_constraint.c of the reference (see NOTICE): the changes of a constraint that is there.

use teseladb_rel_catalog::dependency::{DependencyType, delete_records_of_class, record};
use teseladb_rel_catalog::forms::{Form, PgConstraint};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_rel_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::{pg_class, pg_constraint as c};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::{ConstraintOwner, constraint_name_is_used};
use crate::rows::{class, constraint, erase, forms, save};

pub(super) fn too_many_parents() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too many inheritance parents")
}

/// Takes a constraint out of its catalog, and out of the count of its table.
pub fn drop_constraint(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let form = constraint(s, oid)?;
    if form.conrelid.is_valid() {
        s.txn().lock_table(s, form.conrelid, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        if form.contype == c::CONSTRAINT_CHECK {
            let mut table = class(s, form.conrelid)?;
            if table.relchecks > 0 {
                table.relchecks -= 1;
            } else {
                let text =
                    format!("relation \"{}\" has relchecks = {}", table.relname, table.relchecks);
                s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
            }
            save(s, &table)?;
        }
    } else if !form.contypid.is_valid() {
        return Err(SqlError::internal(format!("constraint {oid} is not of a known type")));
    }
    erase(s, PgConstraint::CATALOG, &[(c::OID, oid.into())])?;
    Ok(())
}

/// Gives a constraint another name.
pub fn rename_constraint(s: &mut Session, oid: Oid, name: &str) -> SqlResult<()> {
    let mut form = constraint(s, oid)?;
    let exists = |of: String| {
        let text = format!("constraint \"{name}\" for {of} already exists");
        SqlError::new(states::DUPLICATE_OBJECT, text)
    };
    if form.conrelid.is_valid()
        && constraint_name_is_used(s, ConstraintOwner::Relation(form.conrelid), name)?
    {
        let table = get_rel_name(s, form.conrelid)?.unwrap_or_default();
        return Err(exists(format!("relation \"{table}\"")));
    }
    if form.contypid.is_valid()
        && constraint_name_is_used(s, ConstraintOwner::Domain(form.contypid), name)?
    {
        return Err(exists(format!("domain {}", format_type_be(s, form.contypid)?)));
    }
    form.conname = name.to_owned();
    save(s, &form)
}

/// Moves the constraints of a relation or a domain to another schema. `moved` keeps those that went already.
pub fn move_constraints(
    s: &mut Session,
    owner: ConstraintOwner,
    from: Oid,
    to: Oid,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<()> {
    let filter = match owner {
        ConstraintOwner::Relation(oid) => (c::CONRELID, oid.into()),
        ConstraintOwner::Domain(oid) => (c::CONTYPID, oid.into()),
    };
    for mut form in forms::<PgConstraint>(s, &[filter])? {
        let own = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
        if moved.contains(&own) {
            continue;
        }
        if form.connamespace == from && from != to {
            form.connamespace = to;
            save(s, &form)?;
        }
        moved.push(own);
    }
    Ok(())
}

/// Makes the constraint of a partition a part of that of its parent, or leaves it on its own when `parent` is `None`.
pub fn set_parent_constraint(
    s: &mut Session,
    child: Oid,
    parent: Option<Oid>,
    table: Oid,
) -> SqlResult<()> {
    let mut form = constraint(s, child)?;
    let own = ObjectAddress::new(PgConstraint::CATALOG, child);
    let relations = pg_class::RELATION_RELATION_ID;
    let (first, second) = (DependencyType::PartitionPrimary, DependencyType::PartitionSecondary);
    let Some(parent) = parent else {
        form.coninhcount -= 1;
        form.conislocal = true;
        form.conparentid = Oid::INVALID;
        save(s, &form)?;
        delete_records_of_class(s, own.catalog, child, own.catalog, first)?;
        delete_records_of_class(s, own.catalog, child, relations, second)?;
        return Ok(());
    };
    if form.conparentid.is_valid() {
        let text = format!("constraint {child} already has a parent constraint");
        return Err(SqlError::internal(text));
    }
    form.conislocal = false;
    form.coninhcount = form.coninhcount.checked_add(1).ok_or_else(too_many_parents)?;
    form.conparentid = parent;
    save(s, &form)?;
    record(s, own, ObjectAddress::new(own.catalog, parent), first)?;
    record(s, own, ObjectAddress::new(relations, table), second)
}
