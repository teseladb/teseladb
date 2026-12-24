//! Translated from `ATExecAddConstraint`, `ATAddCheckNNConstraint` and `ATPrepAddPrimaryKey` of commands/tablecmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::children;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, ConstrType, Constraint, Node};

use super::{
    Checked, Pass, Work, foreign_keys, invalid_table, not_now, not_null, open_free, permit,
};
use crate::table::{
    ConstraintOwner, NewRules, RuleKind, add_rules, choose_constraint_name,
    constraint_name_is_used, not_null_by_name,
};

/// The constraint of a step.
pub(super) fn constraint_of(step: &AlterTableCmd) -> SqlResult<&Constraint> {
    match &step.def {
        Some(Node::Constraint(rule)) => Ok(rule),
        _ => Err(super::malformed(step.subtype)),
    }
}

/// The name of the columns of a foreign key in the one the server gives it.
fn columns_in_name(columns: &[Node]) -> String {
    let mut out = String::new();
    for column in columns {
        if !out.is_empty() {
            out.push('_');
        }
        out.push_str(column.as_string().unwrap_or_default());
        if out.len() >= 64 {
            break;
        }
    }
    out
}

/// `ADD CONSTRAINT`, of those that are not of an index. `again` is for one a change of type made again.
pub(super) fn add(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    step: &AlterTableCmd,
    again: bool,
) -> SqlResult<ObjectAddress> {
    let mut rule = constraint_of(step)?.clone();
    let recurse = step.recurse || again;
    match rule.contype {
        ConstrType::ConstrCheck | ConstrType::ConstrNotnull => {
            add_condition(s, work, at, of, &mut rule, recurse, false, again)
        }
        ConstrType::ConstrForeign => {
            match &rule.conname {
                Some(name) => {
                    if constraint_name_is_used(s, ConstraintOwner::Relation(of.oid), name)? {
                        let text = format!(
                            "constraint \"{name}\" for relation \"{}\" already exists",
                            of.name
                        );
                        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
                    }
                }
                None => {
                    let columns = columns_in_name(&rule.fk_attrs);
                    let schema = of.namespace;
                    let name =
                        choose_constraint_name(s, &of.name, Some(&columns), "fkey", schema, &[])?;
                    rule.conname = Some(name);
                }
            }
            foreign_keys::add(s, work, at, of, &rule, recurse)
        }
        kind => Err(SqlError::internal(format!("unrecognized constraint type: {}", kind as i32))),
    }
}

#[allow(clippy::too_many_arguments)]
fn add_condition(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    rule: &mut Constraint,
    recurse: bool,
    recursing: bool,
    again: bool,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    if recursing {
        let kinds = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_FOREIGN_TABLE];
        permit(s, AlterTableType::AtAddConstraint, of, &kinds)?;
    }
    let rules = NewRules {
        defaults: &[],
        constraints: std::slice::from_ref(rule),
        merge: recursing || again,
        local: !recursing,
        internal: again,
        text: "",
    };
    let made = add_rules(s, of.oid, rules)?;
    let mut address = ObjectAddress::default();
    for new in &made {
        if !new.skip_validation && new.kind != RuleKind::NotNull {
            let name = new.name.clone().unwrap_or_default();
            let condition = new.expr.clone();
            let condition =
                condition.ok_or_else(|| SqlError::internal("a constraint has no expression"))?;
            work.tables[at].checks.push(Checked { name, condition });
        }
        // The copies of the children have the same name.
        if rule.conname.is_none() {
            rule.conname.clone_from(&new.name);
        }
        if rule.contype == ConstrType::ConstrNotnull {
            not_null::mark(s, work, of, new.column, !rule.skip_validation)?;
        }
        address = ObjectAddress::new(PgConstraint::CATALOG, new.oid);
    }
    increment(s)?;
    if made.is_empty() || rule.is_no_inherit {
        return Ok(address);
    }
    let below = children(s, of.oid, true, work.mode)?;
    if !recurse && !below.is_empty() {
        return Err(invalid_table("constraint must be added to child tables too"));
    }
    for child in below {
        let child = open_free(s, child)?;
        let at = work.entry(s, &child)?;
        add_condition(s, work, at, &child, &mut rule.clone(), recurse, true, again)?;
    }
    Ok(address)
}

/// Fails if a column of a primary key has a constraint `NOT NULL` that is not of all its rows.
fn fits_primary_key(s: &mut Session, rule: &PgConstraint, column: &str) -> SqlResult<()> {
    let (mark, hint) = if rule.connoinherit {
        (
            "NO INHERIT",
            "You might need to make the existing constraint inheritable using ALTER TABLE ... \
             ALTER CONSTRAINT ... INHERIT.",
        )
    } else if !rule.convalidated {
        ("NOT VALID", "You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT.")
    } else {
        return Ok(());
    };
    let table = get_rel_name(s, rule.conrelid)?.unwrap_or_default();
    Err(not_now(format!("cannot create primary key on column \"{column}\""))
        .detail(format!(
            "The constraint \"{}\" on column \"{column}\" of table \"{table}\", marked {mark}, is \
             incompatible with a primary key.",
            rule.conname
        ))
        .hint(hint))
}

/// The columns of a primary key take no nulls: puts in the queue the constraints that they lack.
pub(super) fn before_primary_key(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<()> {
    let rule = constraint_of(step)?;
    if rule.contype != ConstrType::ConstrPrimary || rule.indexname.is_some() {
        return Ok(());
    }
    for node in &rule.keys {
        let name = node.as_string().unwrap_or_default();
        if let Some(old) = not_null_by_name(s, of.oid, name)? {
            fits_primary_key(s, &old, name)?;
            continue;
        }
        if !step.recurse {
            for child in children(s, of.oid, true, work.mode)? {
                let Some(old) = not_null_by_name(s, child, name)? else {
                    let table = get_rel_name(s, child)?.unwrap_or_default();
                    let text =
                        format!("column \"{name}\" of table \"{table}\" is not marked NOT NULL");
                    return Err(SqlError::internal(text));
                };
                fits_primary_key(s, &old, name)?;
            }
        }
        let new = Constraint {
            contype: ConstrType::ConstrNotnull,
            location: -1,
            keys: vec![node.clone()],
            is_enforced: true,
            initially_valid: true,
            ..Constraint::default()
        };
        work.tables[at].passes[Pass::ColumnAttributes as usize].push(AlterTableCmd {
            subtype: AlterTableType::AtAddConstraint,
            recurse: true,
            def: Some(new.into()),
            ..AlterTableCmd::default()
        });
    }
    Ok(())
}
