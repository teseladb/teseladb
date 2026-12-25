//! Translated from `ATExecAddColumn` of commands/tablecmds.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::forms::PgClass;
use teseladb_rel_catalog::forms::{Form, PgAttribute};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::children;
use teseladb_rel_catalog::lsyscache::{
    get_base_type_and_typmod, get_collation_name, get_typcollation,
};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, ColumnDef, NextValueExpr, Node};
use teseladb_rel_parse::analyze::type_name::column_def_collation;
use teseladb_rel_plan::util::clauses::contain_volatile_functions;
use teseladb_rel_plan::util::const_fold::domain_has_constraints;

use super::expressions::{assign_to, column_default, null_of, ready, value_of};
use super::{
    NewValue, Pass, Work, column_named, execute, invalid_table, malformed, notice, open_free,
    permit, reason, wrong_kind,
};
use crate::rows::{column, save};
use crate::table::{
    NewDefault, NewRules, add_rules, append_column, build_column, column_type, has_storage, name_of,
};

/// The definition a step has.
pub(super) fn definition(step: &AlterTableCmd) -> SqlResult<&ColumnDef> {
    match &step.def {
        Some(Node::ColumnDef(definition)) => Ok(definition),
        _ => Err(malformed(step.subtype)),
    }
}

/// `false` when there is a column with this name and the user does not mind: `check_for_column_name_collision`.
pub(crate) fn name_is_free(
    s: &mut Session,
    of: &Relation,
    name: &str,
    if_not_exists: bool,
) -> SqlResult<bool> {
    let Some(old) = column_named(s, of.oid, name)? else { return Ok(true) };
    let state = states::DUPLICATE_COLUMN;
    if old.attnum <= 0 {
        let text = format!("column name \"{name}\" conflicts with a system column name");
        return Err(SqlError::new(state, text));
    }
    let text = format!("column \"{name}\" of relation \"{}\" already exists", of.name);
    if !if_not_exists {
        return Err(SqlError::new(state, text));
    }
    s.notice(SqlError::message(Severity::Notice, state, format!("{text}, skipping")));
    Ok(false)
}

/// A child that already has the column takes it as that of its parent. `false` when it does not have it.
fn join(s: &mut Session, of: &Relation, new: &ColumnDef) -> SqlResult<bool> {
    let name = name_of(new);
    let Some(mut old) = column_named(s, of.oid, name)? else { return Ok(false) };
    let (type_oid, typmod) = column_type(s, new)?;
    if (type_oid, typmod) != (old.atttypid, old.atttypmod) {
        let text = format!("child table \"{}\" has different type for column \"{name}\"", of.name);
        return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
    }
    let collation = column_def_collation(s, new, type_oid, None)?;
    if collation != old.attcollation {
        let text =
            format!("child table \"{}\" has different collation for column \"{name}\"", of.name);
        let ours = get_collation_name(s, collation)?.unwrap_or_default();
        let theirs = get_collation_name(s, old.attcollation)?.unwrap_or_default();
        return Err(SqlError::new(states::COLLATION_MISMATCH, text)
            .detail(format!("\"{ours}\" versus \"{theirs}\"")));
    }
    old.attinhcount = old.attinhcount.checked_add(1).ok_or_else(too_many_parents)?;
    save(s, &old)?;
    notice(s, format!("merging definition of column \"{name}\" for child \"{}\"", of.name));
    increment(s)?;
    Ok(true)
}

pub(super) fn too_many_parents() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too many inheritance parents")
}

/// The array of one value that a column keeps for the rows that came before it.
pub(super) fn only_element(s: &mut Session, type_oid: Oid, value: Datum) -> SqlResult<Datum> {
    let layout = s.type_info(type_oid)?.layout;
    Array::vector(type_oid, vec![Some(value)]).to_datum(layout)
}

/// Keeps the value the rows there are have in a new column, which are not written again: `StoreAttrMissingVal`.
fn store_missing(s: &mut Session, table: Oid, number: i16, value: Datum) -> SqlResult<()> {
    let mut form = column(s, table, number)?;
    form.attmissingval = Some(only_element(s, form.atttypid, value)?);
    form.atthasmissing = true;
    save(s, &form)?;
    increment(s)
}

/// The value of the new column in the rows there are.
fn default_of_new(
    s: &mut Session,
    form: &PgAttribute,
    new: &ColumnDef,
    checked: bool,
) -> SqlResult<Option<Node>> {
    if new.identity != 0 {
        let name = new.identity_sequence.as_deref();
        let name = name.ok_or_else(|| SqlError::internal("an identity has no sequence"))?;
        let seqid = range_var_relid(s, name, Lookup::default(), None)?;
        return Ok(Some(NextValueExpr { seqid, type_id: form.atttypid }.into()));
    }
    let default = column_default(s, form.attrelid, form.attnum)?;
    if default.is_some() || !checked {
        return Ok(default);
    }
    // The null has to be looked at by the domain.
    let (base, typmod) = get_base_type_and_typmod(s, form.atttypid, form.atttypmod)?;
    let collation = get_typcollation(s, base)?;
    let null = null_of(s, base, typmod, collation)?;
    let null = assign_to(s, null, form.atttypid, form.atttypmod)?;
    null.map(Some).ok_or_else(|| SqlError::internal("failed to coerce base type to domain"))
}

/// Says how the rows there are get the value of the new column.
fn fill(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    kind: u8,
    number: i16,
    new: &ColumnDef,
) -> SqlResult<()> {
    let table = work.tables[at].table;
    let form = column(s, table, number)?;
    let checked = domain_has_constraints(s, form.atttypid)?;
    let mut kept = false;
    if let Some(default) = default_of_new(s, &form, new, checked)? {
        let expr = ready(s, default, table)?;
        let generated = new.generated != 0;
        work.tables[at].values.push(NewValue { column: number, expr: expr.clone(), generated });
        if kind == RELKIND_RELATION
            && !generated
            && !checked
            && !contain_volatile_functions(s, &expr)?
        {
            if let Some(value) = value_of(s, &expr, &Row::default())? {
                store_missing(s, table, number, value)?;
                kept = true;
            }
        } else if new.generated != ATTRIBUTE_GENERATED_VIRTUAL {
            work.tables[at].rewrite |= reason::DEFAULT_VALUE;
        }
    }
    if !kept {
        work.tables[at].verify_not_null |= new.is_not_null;
    }
    Ok(())
}

/// Adds a column to a table and to those that inherit from it.
pub(super) fn add(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Rc<Relation>,
    step: &mut AlterTableCmd,
    recursing: bool,
    pass: Pass,
) -> SqlResult<ObjectAddress> {
    s.check_stack()?;
    let nothing = ObjectAddress::default();
    let recurse = step.recurse;
    if recursing {
        let kinds = [RELKIND_RELATION, RELKIND_PARTITIONED_TABLE, RELKIND_FOREIGN_TABLE];
        permit(s, step.subtype, of, &kinds)?;
    }
    let class = PgClass::of(&of.row)?;
    if class.relispartition && !recursing {
        return Err(wrong_kind("cannot add column to a partition"));
    }
    let new = definition(step)?;
    if new.inhcount > 0 && join(s, of, new)? {
        return Ok(nothing);
    }
    if !name_is_free(s, of, name_of(new), step.missing_ok)? {
        return Ok(nothing);
    }
    if !recursing {
        let ready = execute::analyse(s, work, at, step.clone(), recurse, Some(pass))?;
        *step = ready.ok_or_else(|| malformed(AlterTableType::AtAddColumn))?;
    }
    let new = definition(step)?.clone();
    if new.identity != 0
        && recurse
        && of.kind != RELKIND_PARTITIONED_TABLE
        && !children(s, of.oid, true, 0)?.is_empty()
    {
        return Err(invalid_table(
            "cannot recursively add identity column to table that has child tables",
        ));
    }
    let form = build_column(s, &new)?;
    let number = append_column(s, of.oid, form)?;
    if let Some(raw) = &new.raw_default {
        let default =
            NewDefault { column: number, raw: raw.clone(), generated: new.generated != 0 };
        let rules = NewRules {
            defaults: &[default],
            constraints: &[],
            merge: false,
            local: true,
            internal: false,
            text: "",
        };
        add_rules(s, of.oid, rules)?;
        increment(s)?;
    }
    if has_storage(of.kind) {
        fill(s, work, at, of.kind, number, &new)?;
    }
    let below = children(s, of.oid, true, work.mode)?;
    if !below.is_empty() && !recurse {
        return Err(invalid_table("column must be added to child tables too"));
    }
    let mut child_step = step.clone();
    if !recursing && let Some(Node::ColumnDef(new)) = &mut child_step.def {
        new.inhcount = 1;
        new.is_local = false;
    }
    for child in below {
        let child = open_free(s, child)?;
        let at = work.entry(s, &child)?;
        add(s, work, at, &child, &mut child_step.clone(), true, pass)?;
    }
    Ok(ObjectAddress::column(of.oid, number))
}
