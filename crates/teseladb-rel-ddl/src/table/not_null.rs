//! Translated from catalog/pg_constraint.c and catalog/heap.c of the reference (see NOTICE): the constraints `NOT NULL`.

use teseladb_rel_catalog::forms::{PgClass, PgConstraint};
use teseladb_rel_catalog::lsyscache::{get_attname, get_attnum, get_rel_name};
use teseladb_rel_core::ids::{pg_class, pg_constraint as c};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::Constraint;

use super::constraint_change::too_many_parents;
use super::{
    ConstraintOwner, NewConstraint, Rule, RuleKind, choose_constraint_name, create_constraint,
    relation_constraints,
};
use crate::rows::{class, forms, save};

/// The column of a constraint `NOT NULL`.
pub fn not_null_column(form: &PgConstraint) -> SqlResult<i16> {
    match form.conkey.as_deref() {
        Some([column]) => Ok(*column),
        _ => Err(SqlError::internal("conkey is not a 1-D smallint array")),
    }
}

/// The constraint `NOT NULL` of a column.
pub fn not_null_of(s: &mut Session, table: Oid, column: i16) -> SqlResult<Option<PgConstraint>> {
    for form in relation_constraints(s, table)? {
        if form.contype == c::CONSTRAINT_NOTNULL && not_null_column(&form)? == column {
            return Ok(Some(form));
        }
    }
    Ok(None)
}

/// The same, of a column by its name.
pub fn not_null_by_name(
    s: &mut Session,
    table: Oid,
    column: &str,
) -> SqlResult<Option<PgConstraint>> {
    match get_attnum(s, table, column)? {
        number if number > 0 => not_null_of(s, table, number),
        _ => Ok(None),
    }
}

/// The constraint `NOT NULL` of a domain.
pub fn domain_not_null(s: &mut Session, domain: Oid) -> SqlResult<Option<PgConstraint>> {
    let found = forms::<PgConstraint>(s, &[(c::CONTYPID, domain.into())])?;
    Ok(found.into_iter().find(|f| f.contype == c::CONSTRAINT_NOTNULL && f.convalidated))
}

/// The constraints `NOT NULL` of a relation; without `no_inherit`, only those its children get.
pub fn not_nulls(s: &mut Session, table: Oid, no_inherit: bool) -> SqlResult<Vec<Rule>> {
    let mut rules = Vec::new();
    for form in relation_constraints(s, table)? {
        if form.contype != c::CONSTRAINT_NOTNULL || (form.connoinherit && !no_inherit) {
            continue;
        }
        rules.push(Rule {
            kind: RuleKind::NotNull,
            oid: form.oid,
            column: not_null_column(&form)?,
            name: Some(form.conname),
            enforced: true,
            skip_validation: !form.convalidated,
            local: true,
            no_inherit: form.connoinherit,
            ..Rule::default()
        });
    }
    Ok(rules)
}

/// Makes the constraint a column already has count for a new one, as one of the relation itself or as one more of a parent.
/// `false` when the column has none.
pub fn adjust_not_null(
    s: &mut Session,
    table: Oid,
    column: i16,
    name: Option<&str>,
    local: bool,
    no_inherit: bool,
    not_valid: bool,
) -> SqlResult<bool> {
    let Some(mut form) = not_null_of(s, table, column)? else { return Ok(false) };
    let relation = get_rel_name(s, table)?.unwrap_or_default();
    let state = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    let known = form.conname.clone();
    if no_inherit != form.connoinherit {
        let text = format!(
            "cannot change NO INHERIT status of NOT NULL constraint \"{known}\" on relation \"{relation}\""
        );
        return Err(SqlError::new(state, text).hint(
            "You might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT.",
        ));
    }
    if !not_valid && !form.convalidated {
        let text =
            format!("incompatible NOT VALID constraint \"{known}\" on relation \"{relation}\"");
        return Err(SqlError::new(state, text)
            .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
    }
    if let Some(name) = name.filter(|n| local && *n != known) {
        let of = get_attname(s, table, column, false)?.unwrap_or_default();
        let text = format!(
            "cannot create not-null constraint \"{name}\" on column \"{of}\" of table \"{relation}\""
        );
        let detail =
            format!("A not-null constraint named \"{known}\" already exists for this column.");
        return Err(SqlError::new(state, text).detail(detail));
    }
    if !local {
        form.coninhcount = form.coninhcount.checked_add(1).ok_or_else(too_many_parents)?;
    } else if form.conislocal {
        return Ok(true);
    } else {
        form.conislocal = true;
    }
    save(s, &form)?;
    Ok(true)
}

pub(super) fn store_not_null(s: &mut Session, table: &PgClass, rule: &Rule) -> SqlResult<Oid> {
    if rule.no_inherit && table.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        let text = "not-null constraints on partitioned tables cannot be NO INHERIT";
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text));
    }
    let owner = ConstraintOwner::Relation(table.oid);
    let name = rule.name.as_deref().unwrap_or_default();
    let mut new = NewConstraint::new(name, table.relnamespace, c::CONSTRAINT_NOTNULL, owner);
    new.form.convalidated = !rule.skip_validation;
    new.form.conkey = Some(vec![rule.column]);
    new.form.conislocal = rule.local;
    new.form.coninhcount = rule.inherited;
    new.form.connoinherit = rule.no_inherit;
    create_constraint(s, new)
}

/// The column a constraint `NOT NULL` names, which has to be one of the user.
pub(super) fn named_column(
    s: &mut Session,
    table: &PgClass,
    rule: &Constraint,
) -> SqlResult<(i16, String)> {
    let name = rule.keys.first().and_then(|n| n.as_string()).unwrap_or_default().to_owned();
    let number = get_attnum(s, table.oid, &name)?;
    if number == 0 {
        let text = format!("column \"{name}\" of relation \"{}\" does not exist", table.relname);
        return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
    }
    if number < 0 {
        let text = format!("cannot add not-null constraint on system column \"{name}\"");
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text));
    }
    Ok((number, name))
}

/// Joins the constraints of a command that are for the same column.
fn joined(given: &[Constraint]) -> SqlResult<Vec<Constraint>> {
    let mut out: Vec<Constraint> = Vec::new();
    let conflict = |text: String| Err(SqlError::new(states::SYNTAX_ERROR, text));
    for rule in given {
        let Some(known) = out.iter_mut().find(|r| r.keys.first() == rule.keys.first()) else {
            out.push(rule.clone());
            continue;
        };
        if known.is_no_inherit != rule.is_no_inherit {
            let column = rule.keys.first().and_then(|n| n.as_string()).unwrap_or_default();
            return conflict(format!(
                "conflicting NO INHERIT declaration for not-null constraint on column \"{column}\""
            ));
        }
        match (&known.conname, &rule.conname) {
            (Some(a), Some(b)) if a != b => {
                return conflict(format!(
                    "conflicting not-null constraint names \"{a}\" and \"{b}\""
                ));
            }
            (None, Some(name)) => known.conname = Some(name.clone()),
            _ => {}
        }
    }
    Ok(out)
}

/// Makes the constraints `NOT NULL` of a new table: those of the command, and those of its parents. `names` are the names of
/// its other constraints. Gives the columns that have one.
pub fn add_not_nulls(
    s: &mut Session,
    table: Oid,
    given: &[Constraint],
    inherited: &[Rule],
    names: &[String],
) -> SqlResult<Vec<i16>> {
    let table = class(s, table)?;
    let (mut names, mut asked) = (names.to_vec(), Vec::<String>::new());
    let mut inherited = inherited.to_vec();
    let mut columns = Vec::new();
    for rule in joined(given)? {
        let (column, name) = named_column(s, &table, &rule)?;
        let before = inherited.len();
        inherited.retain(|old| old.column != column);
        let parents = before - inherited.len();
        if parents > 0 && rule.is_no_inherit {
            let text =
                format!("cannot define not-null constraint with NO INHERIT on column \"{name}\"");
            return Err(SqlError::new(states::DATATYPE_MISMATCH, text)
                .detail("The column has an inherited not-null constraint."));
        }
        let own = match rule.conname {
            Some(own) if asked.contains(&own) => {
                let relation = &table.relname;
                let text =
                    format!("constraint \"{own}\" for relation \"{relation}\" already exists");
                return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
            }
            Some(own) => {
                asked.push(own.clone());
                own
            }
            None => free_name(s, &table, &name, &names)?,
        };
        names.push(own.clone());
        let new = Rule {
            name: Some(own),
            column,
            local: true,
            inherited: i16::try_from(parents).map_err(|_| too_many_parents())?,
            no_inherit: rule.is_no_inherit,
            ..Rule::default()
        };
        store_not_null(s, &table, &new)?;
        columns.push(column);
    }
    let mut rest = inherited;
    while let Some(first) = rest.first().cloned() {
        let parents = rest.iter().filter(|r| r.column == first.column).count();
        rest.retain(|r| r.column != first.column);
        // The name of the first parent, unless it is taken.
        let name = match first.name.filter(|n| !names.contains(n)) {
            Some(name) => name,
            None => {
                let column = get_attname(s, table.oid, first.column, false)?.unwrap_or_default();
                free_name(s, &table, &column, &names)?
            }
        };
        names.push(name.clone());
        let new = Rule {
            name: Some(name),
            column: first.column,
            inherited: i16::try_from(parents).map_err(|_| too_many_parents())?,
            ..Rule::default()
        };
        store_not_null(s, &table, &new)?;
        columns.push(first.column);
    }
    Ok(columns)
}

pub(super) fn free_name(
    s: &mut Session,
    table: &PgClass,
    column: &str,
    names: &[String],
) -> SqlResult<String> {
    choose_constraint_name(s, &table.relname, Some(column), "not_null", table.relnamespace, names)
}
