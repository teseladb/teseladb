//! Translated from `ATExecValidateConstraint` and `ATExecAlterConstraint` of commands/tablecmds.c of the reference (see
//! NOTICE).

use teseladb_rel_catalog::forms::{Form, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{all_inheritors, children};
use teseladb_rel_catalog::lsyscache::{get_attname, get_rel_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
use teseladb_rel_core::ids::pg_constraint::{
    CONSTRAINT_CHECK, CONSTRAINT_FOREIGN, CONSTRAINT_NOTNULL,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{ATAlterConstraint, AlterTableCmd, Node};

use super::drop_constraint::{constraint_named, no_constraint};
use super::{
    Checked, Work, foreign_keys, invalid_table, malformed, not_now, not_null, without_only,
    wrong_kind,
};
use crate::rows::{constraint, save, stored};
use crate::table::{not_null_by_name, not_null_column};

/// `VALIDATE CONSTRAINT`: the rows are read at the end of the command.
pub(super) fn validate(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    name: &str,
    recurse: bool,
    recursing: bool,
) -> SqlResult<ObjectAddress> {
    let form = constraint_named(s, of.oid, name)?.ok_or_else(|| no_constraint(name, of))?;
    let kinds = [CONSTRAINT_FOREIGN, CONSTRAINT_CHECK, CONSTRAINT_NOTNULL];
    if !kinds.contains(&form.contype) {
        let text = format!("cannot validate constraint \"{name}\" of relation \"{}\"", of.name);
        return Err(
            wrong_kind(text).detail("This operation is not supported for this type of constraint.")
        );
    }
    if !form.conenforced {
        return Err(not_now("cannot validate NOT ENFORCED constraint"));
    }
    if form.convalidated {
        return Ok(ObjectAddress::default());
    }
    let address = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
    if form.contype == CONSTRAINT_FOREIGN {
        foreign_keys::validate(s, work, form)?;
        return Ok(address);
    }
    let mut below = Vec::new();
    if !recursing && !form.connoinherit {
        below = all_inheritors(s, of.oid, work.mode)?;
        below.retain(|(child, _)| *child != of.oid);
    }
    if !recurse && !below.is_empty() {
        return Err(invalid_table("constraint must be validated on child tables too"));
    }
    if form.contype == CONSTRAINT_CHECK {
        for (child, _) in below {
            let child = s.relation(child)?;
            validate(s, work, &child, name, false, true)?;
        }
        let kept = form.conbin.as_deref();
        let kept = kept.ok_or_else(|| SqlError::internal("a constraint has no expression"))?;
        let check = Checked { name: name.to_owned(), condition: stored(kept)? };
        let relation = s.relation(of.oid)?;
        let at = work.entry(s, &relation)?;
        work.tables[at].checks.push(check);
    } else {
        let number = not_null_column(&form)?;
        let column = get_attname(s, of.oid, number, false)?.unwrap_or_default();
        for (child, _) in below {
            let own = child_rule(s, child, &column)?;
            if !own.convalidated {
                let child = s.relation(child)?;
                validate(s, work, &child, &own.conname, false, true)?;
            }
        }
        not_null::mark(s, work, of, number, false)?;
        let relation = s.relation(of.oid)?;
        let at = work.entry(s, &relation)?;
        work.tables[at].verify_not_null = true;
    }
    save(s, &PgConstraint { convalidated: true, ..form })?;
    Ok(address)
}

fn child_rule(s: &mut Session, child: Oid, column: &str) -> SqlResult<PgConstraint> {
    if let Some(found) = not_null_by_name(s, child, column)? {
        return Ok(found);
    }
    let name = get_rel_name(s, child)?.unwrap_or_default();
    Err(SqlError::internal(format!(
        "cache lookup failed for not-null constraint on column \"{column}\" of relation \"{name}\""
    )))
}

/// Fails if what a command asks of a constraint is not for one of its kind.
fn check_alter(of: &Relation, form: &PgConstraint, how: &ATAlterConstraint) -> SqlResult<()> {
    let (name, table) = (&form.conname, &of.name);
    let kind = form.contype;
    if how.alter_deferrability && kind != CONSTRAINT_FOREIGN {
        let text = format!(
            "constraint \"{name}\" of relation \"{table}\" is not a foreign key constraint"
        );
        return Err(wrong_kind(text));
    }
    if how.alter_enforceability && !matches!(kind, CONSTRAINT_FOREIGN | CONSTRAINT_CHECK) {
        let text =
            format!("cannot alter enforceability of constraint \"{name}\" of relation \"{table}\"");
        return Err(wrong_kind(text)
            .hint("Only foreign key and check constraints can change enforceability."));
    }
    if !how.alter_inheritability {
        return Ok(());
    }
    if kind != CONSTRAINT_NOTNULL {
        let text =
            format!("constraint \"{name}\" of relation \"{table}\" is not a not-null constraint");
        return Err(wrong_kind(text));
    }
    if how.noinherit && of.kind == RELKIND_PARTITIONED_TABLE {
        return Err(SqlError::unsupported(format!(
            "not-null constraint \"{name}\" on partitioned table \"{table}\" cannot be NO INHERIT"
        )));
    }
    if how.noinherit && form.coninhcount > 0 {
        let text = format!("cannot alter inherited constraint \"{name}\" on relation \"{table}\"");
        return Err(not_now(text));
    }
    Ok(())
}

/// `ALTER CONSTRAINT`.
pub(super) fn alter(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let Some(Node::ATAlterConstraint(how)) = &step.def else {
        return Err(malformed(step.subtype));
    };
    if of.kind == RELKIND_PARTITIONED_TABLE && !step.recurse {
        return Err(without_only(invalid_table("constraint must be altered in child tables too")));
    }
    let name = how.conname.as_deref().unwrap_or_default();
    let form = constraint_named(s, of.oid, name)?.ok_or_else(|| no_constraint(name, of))?;
    check_alter(of, &form, how)?;
    if form.conparentid.is_valid() {
        let mut first = constraint(s, form.conparentid)?;
        while first.conparentid.is_valid() {
            first = constraint(s, first.conparentid)?;
        }
        let table = get_rel_name(s, first.conrelid)?.unwrap_or_default();
        let text = format!("cannot alter constraint \"{name}\" on relation \"{}\"", of.name);
        return Err(not_now(text)
            .detail(format!(
                "Constraint \"{name}\" is derived from constraint \"{}\" of relation \"{table}\".",
                first.conname
            ))
            .hint("You may alter the constraint it derives from instead."));
    }
    let address = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
    let mut changed = false;
    if how.alter_enforceability || how.alter_deferrability {
        changed = foreign_keys::alter(s, work, of, &form, how, step.recurse)?;
    }
    if how.alter_inheritability {
        changed |= alter_inheritance(s, work, of, form, how)?;
    }
    Ok(if changed { address } else { ObjectAddress::default() })
}

/// `INHERIT` and `NO INHERIT`, of a constraint `NOT NULL`.
fn alter_inheritance(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    form: PgConstraint,
    how: &ATAlterConstraint,
) -> SqlResult<bool> {
    if form.connoinherit == how.noinherit {
        return Ok(false);
    }
    let name = form.conname.clone();
    let number = not_null_column(&form)?;
    let column = get_attname(s, of.oid, number, false)?.unwrap_or_default();
    save(s, &PgConstraint { connoinherit: how.noinherit, ..form })?;
    increment(s)?;
    for child in children(s, of.oid, true, work.mode)? {
        if how.noinherit {
            let mut own = child_rule(s, child, &column)?;
            own.coninhcount -= 1;
            own.conislocal = true;
            save(s, &own)?;
        } else {
            let child = s.relation(child)?;
            let step = AlterTableCmd {
                subtype: teseladb_rel_nodes::AlterTableType::AtSetNotNull,
                name: Some(column.clone()),
                recurse: true,
                ..AlterTableCmd::default()
            };
            not_null::set(s, work, &child, &step, Some(&name))?;
            increment(s)?;
        }
    }
    Ok(true)
}
