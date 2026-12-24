//! Translated from `ATExecDropNotNull`, `ATExecSetNotNull` and `set_attnotnull` of commands/tablecmds.c of the reference
//! (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{children, partition_parent};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterTableCmd, AlterTableType, ConstrType, Constraint, DropBehavior, Node, NullTest,
    NullTestType,
};

use super::add_column::too_many_parents;
use super::expressions::var_of;
use super::{
    Work, check_free, column_named, drop_constraint, invalid_table, named, no_column, permit,
    system_column, user_column, validate, without_only,
};
use crate::rows::{column, save};
use crate::table::{NewRules, add_rules, choose_constraint_name, not_null_of, set_not_null};

/// Notes in a column that it takes no nulls, and that its rows have to be read unless something else proves it.
pub(super) fn mark(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    number: i16,
    verify: bool,
) -> SqlResult<()> {
    check_free(s, of)?;
    if column(s, of.oid, number)?.attisdropped || !set_not_null(s, of.oid, number)? {
        return Ok(());
    }
    if verify && !is_proved(s, of, number)? {
        let relation = s.relation(of.oid)?;
        let at = work.entry(s, &relation)?;
        work.tables[at].verify_not_null = true;
    }
    increment(s)
}

/// Whether the conditions of a table leave no nulls in a column: `NotNullImpliedByRelConstraints`.
fn is_proved(s: &mut Session, of: &Relation, number: i16) -> SqlResult<bool> {
    let test = NullTest {
        arg: Some(var_of(of, number).into()),
        nulltesttype: NullTestType::IsNotNull,
        argisrow: false,
        location: -1,
    };
    // The table as it was: that the column takes no nulls is what is asked.
    let proved = teseladb_rel_lang::partition::implied(s, of, &[test.into()])?;
    if proved {
        let name = &of.desc.attributes[number as usize - 1].name;
        let text = format!(
            "existing constraints on column \"{}.{name}\" are sufficient to prove that it does not \
             contain nulls",
            of.name
        );
        super::debug(s, text);
    }
    Ok(proved)
}

/// `ALTER COLUMN … SET NOT NULL`. `name` is that of the constraint of the parent.
pub(super) fn set(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    step: &AlterTableCmd,
    name: Option<&str>,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    let recursing = name.is_some();
    if recursing {
        let kinds = [RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_FOREIGN_TABLE];
        permit(s, AlterTableType::AtAddConstraint, of, &kinds)?;
    }
    let column_name = named(step)?;
    let column = user_column(s, of, column_name)?;
    if let Some(mut rule) = not_null_of(s, of.oid, column.attnum)? {
        if rule.connoinherit && step.recurse {
            return Err(SqlError::unsupported(format!(
                "cannot change NO INHERIT status of NOT NULL constraint \"{}\" on relation \"{}\"",
                rule.conname, of.name
            )));
        }
        if recursing {
            rule.coninhcount = rule.coninhcount.checked_add(1).ok_or_else(too_many_parents)?;
        } else if !rule.conislocal {
            rule.conislocal = true;
        } else if !rule.convalidated {
            return validate::validate(s, work, of, &rule.conname, step.recurse, recursing);
        } else {
            return Ok(ObjectAddress::default());
        }
        save(s, &rule)?;
        return Ok(ObjectAddress::new(PgConstraint::CATALOG, rule.oid));
    }
    let mut no_inherit = false;
    if !step.recurse && !children(s, of.oid, true, 0)?.is_empty() {
        if of.kind == RELKIND_PARTITIONED_TABLE {
            return Err(without_only(invalid_table(
                "constraint must be added to child tables too",
            )));
        }
        no_inherit = true;
    }
    let name = match name {
        Some(name) => name.to_owned(),
        None => {
            let schema = of.namespace;
            choose_constraint_name(s, &of.name, Some(column_name), "not_null", schema, &[])?
        }
    };
    let rule = Constraint {
        contype: ConstrType::ConstrNotnull,
        conname: Some(name.clone()),
        location: -1,
        keys: vec![Node::string(column_name.to_owned())],
        is_enforced: true,
        initially_valid: true,
        is_no_inherit: no_inherit,
        ..Constraint::default()
    };
    let rules = NewRules {
        defaults: &[],
        constraints: &[rule],
        merge: false,
        local: !recursing,
        internal: false,
        text: "",
    };
    let made = add_rules(s, of.oid, rules)?;
    let made = made.first().ok_or_else(|| SqlError::internal("no constraint was made"))?;
    let address = ObjectAddress::new(PgConstraint::CATALOG, made.oid);
    mark(s, work, of, column.attnum, true)?;
    if step.recurse {
        for child in children(s, of.oid, true, work.mode)? {
            let child = s.relation(child)?;
            increment(s)?;
            set(s, work, &child, step, Some(&name))?;
        }
    }
    Ok(address)
}

/// `ALTER COLUMN … DROP NOT NULL`.
pub(super) fn remove(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
) -> SqlResult<ObjectAddress> {
    let name = named(step)?;
    let column = column_named(s, of.oid, name)?.ok_or_else(|| no_column(name, of))?;
    if !column.attnotnull {
        return Ok(ObjectAddress::default());
    }
    if column.attnum <= 0 {
        return Err(system_column(name));
    }
    if column.attidentity != 0 {
        let text = format!("column \"{name}\" of relation \"{}\" is an identity column", of.name);
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    if PgClass::of(&of.row)?.relispartition {
        let parent = partition_parent(s, of.oid, false)?;
        if column_named(s, parent, name)?.is_some_and(|c| c.attnotnull) {
            let text = format!("column \"{name}\" is marked NOT NULL in parent table");
            return Err(invalid_table(text));
        }
    }
    let rule = not_null_of(s, of.oid, column.attnum)?.ok_or_else(|| {
        SqlError::internal(format!(
            "cache lookup failed for not-null constraint on column \"{name}\" of relation \"{}\"",
            of.name
        ))
    })?;
    let restrict = DropBehavior::DropRestrict;
    drop_constraint::drop_one(s, of, rule, restrict, step.recurse, false, mode)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}
