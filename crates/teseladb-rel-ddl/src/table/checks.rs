//! Translated from catalog/heap.c of the reference (see NOTICE): the defaults and the constraints a command gives to a
//! table.

use teseladb_rel_catalog::dependency::check_types_of_expression;
use teseladb_rel_catalog::forms::{PgClass, PgConstraint};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_attname;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::{pg_class, pg_constraint as c};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ConstrType, Constraint, Node, from_text, to_text};

use super::constraint_change::too_many_parents;
use super::not_null::{free_name, named_column, store_not_null};
use super::{
    ConstraintOwner, NewConstraint, Rule, RuleKind, adjust_not_null, choose_constraint_name,
    columns_of, constraint_name_is_used, cook_check, cook_default, create_constraint,
    store_default,
};
use crate::rows::{class, column, forms, save};

/// The default a command gives to a column, as the user wrote it.
#[derive(Clone, Debug)]
pub struct NewDefault {
    /// The number of the column.
    pub column: i16,
    /// The expression.
    pub raw: Node,
    /// Whether the column is generated with it.
    pub generated: bool,
}

/// What a command gives to a table.
#[derive(Clone, Copy, Debug)]
pub struct NewRules<'a> {
    /// The defaults.
    pub defaults: &'a [NewDefault],
    /// The constraints `CHECK` and `NOT NULL`.
    pub constraints: &'a [Constraint],
    /// Whether a constraint can join one there is with its name.
    pub merge: bool,
    /// Whether the command names this table, and not a parent of it.
    pub local: bool,
    /// Whether it is a step of another command.
    pub internal: bool,
    /// The text of the command.
    pub text: &'a str,
}

fn exists(name: &str, table: &PgClass) -> SqlError {
    let text = format!("constraint \"{name}\" for relation \"{}\" already exists", table.relname);
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

fn too_many_checks(table: &PgClass) -> SqlError {
    let text = format!("too many check constraints on relation \"{}\"", table.relname);
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text)
}

fn store_check(s: &mut Session, table: &PgClass, rule: &Rule) -> SqlResult<Oid> {
    let name = rule.name.as_deref().unwrap_or_default();
    if rule.no_inherit && table.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        let text =
            format!("cannot add NO INHERIT constraint to partitioned table \"{}\"", table.relname);
        return Err(SqlError::new(states::INVALID_TABLE_DEFINITION, text));
    }
    let owner = ConstraintOwner::Relation(table.oid);
    let mut new = NewConstraint::new(name, table.relnamespace, c::CONSTRAINT_CHECK, owner);
    new.form.conenforced = rule.enforced;
    new.form.convalidated = !rule.skip_validation;
    new.form.conkey = rule.expr.as_ref().map(columns_of);
    new.form.conislocal = rule.local;
    new.form.coninhcount = rule.inherited;
    new.form.connoinherit = rule.no_inherit;
    new.expr = rule.expr.clone();
    create_constraint(s, new)
}

fn set_count(s: &mut Session, table: Oid, checks: i16) -> SqlResult<()> {
    let mut form = class(s, table)?;
    if form.relchecks == checks {
        return Ok(());
    }
    form.relchecks = checks;
    save(s, &form)
}

/// Keeps the defaults and the conditions a new table takes ready from its parents.
pub(super) fn store_rules(s: &mut Session, table: Oid, rules: &[Rule]) -> SqlResult<()> {
    if rules.is_empty() {
        return Ok(());
    }
    // The rows of the table and of its columns have to be seen.
    increment(s)?;
    let form = class(s, table)?;
    let mut checks = 0i16;
    for rule in rules {
        match (rule.kind, &rule.expr) {
            (RuleKind::Default, Some(expr)) => {
                store_default(s, table, rule.column, expr)?;
            }
            (RuleKind::Check, _) => {
                checks = checks.checked_add(1).ok_or_else(|| too_many_checks(&form))?;
                store_check(s, &form, rule)?;
            }
            (kind, _) => {
                return Err(SqlError::internal(format!("unrecognized constraint type: {kind:?}")));
            }
        }
    }
    if checks > 0 { set_count(s, table, checks) } else { Ok(()) }
}

/// Makes the defaults and the constraints of a command, and gives those that are new.
pub fn add_rules(s: &mut Session, table: Oid, new: NewRules) -> SqlResult<Vec<Rule>> {
    let table = class(s, table)?;
    let mut rules = Vec::new();
    let user = s.user;
    let base = Rule {
        local: new.local,
        inherited: i16::from(!new.local),
        enforced: true,
        ..Rule::default()
    };
    for default in new.defaults {
        let of = column(s, table.oid, default.column)?;
        let expr = cook_default(s, &default.raw, &of, new.text)?;
        // A null default is none, which matters when a table gets a column: there is nothing to work out. One the column of
        // a domain or of a length keeps is of another kind of node.
        let null = matches!(&expr, Node::Const(value) if value.constvalue.is_none());
        if null && !default.generated {
            continue;
        }
        if !new.internal {
            check_types_of_expression(s, &expr, table.oid, user)?;
        }
        let oid = store_default(s, table.oid, default.column, &expr)?;
        rules.push(Rule { oid, column: default.column, expr: Some(expr), ..base.clone() });
    }
    let mut checks = table.relchecks;
    let (mut check_names, mut null_names) = (Vec::new(), Vec::new());
    for rule in new.constraints {
        let made = match rule.contype {
            ConstrType::ConstrCheck => {
                let Some(made) = new_check(s, &table, rule, new, &mut check_names)? else {
                    continue;
                };
                checks = checks.checked_add(1).ok_or_else(|| too_many_checks(&table))?;
                let made = Rule { enforced: rule.is_enforced, ..made };
                // Whether the rows are looked at now is of who asked; the catalogs say whether it is known to hold.
                let kept = Rule { skip_validation: !rule.initially_valid, ..made.clone() };
                Rule { oid: store_check(s, &table, &kept)?, ..made }
            }
            ConstrType::ConstrNotnull => {
                let Some(made) = new_not_null(s, &table, rule, new, &mut null_names)? else {
                    continue;
                };
                let kept = Rule { skip_validation: !rule.initially_valid, ..made.clone() };
                Rule { oid: store_not_null(s, &table, &kept)?, ..made }
            }
            _ => continue,
        };
        rules.push(made);
    }
    set_count(s, table.oid, checks)?;
    Ok(rules)
}

fn rule_of(kind: RuleKind, rule: &Constraint, new: NewRules) -> Rule {
    Rule {
        kind,
        enforced: true,
        skip_validation: rule.skip_validation,
        local: new.local,
        inherited: i16::from(!new.local),
        no_inherit: rule.is_no_inherit,
        ..Rule::default()
    }
}

/// A `CHECK` ready to be kept, or `None` when one there is counts for it.
fn new_check(
    s: &mut Session,
    table: &PgClass,
    rule: &Constraint,
    new: NewRules,
    names: &mut Vec<String>,
) -> SqlResult<Option<Rule>> {
    let expr = match (&rule.raw_expr, &rule.cooked_expr) {
        (Some(raw), _) => {
            let expr = cook_check(s, raw, table.oid, new.text)?;
            if !new.internal {
                let user = s.user;
                check_types_of_expression(s, &expr, table.oid, user)?;
            }
            expr
        }
        (None, Some(text)) => from_text(text)
            .map_err(|e| SqlError::internal(format!("the expression of a constraint: {e}")))?,
        (None, None) => return Err(SqlError::internal("a constraint has no expression")),
    };
    let name = if let Some(name) = &rule.conname {
        if names.contains(name) {
            let text = format!("check constraint \"{name}\" already exists");
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        names.push(name.clone());
        if merge(s, table, name, &expr, rule, new)? {
            return Ok(None);
        }
        name.clone()
    } else {
        // With the name of its column when it names one only.
        let column = match columns_of(&expr)[..] {
            [number] => get_attname(s, table.oid, number, true)?,
            _ => None,
        };
        let schema = table.relnamespace;
        let name =
            choose_constraint_name(s, &table.relname, column.as_deref(), "check", schema, names)?;
        names.push(name.clone());
        name
    };
    Ok(Some(Rule { name: Some(name), expr: Some(expr), ..rule_of(RuleKind::Check, rule, new) }))
}

fn new_not_null(
    s: &mut Session,
    table: &PgClass,
    rule: &Constraint,
    new: NewRules,
    names: &mut Vec<String>,
) -> SqlResult<Option<Rule>> {
    let (number, column) = named_column(s, table, rule)?;
    let name = rule.conname.as_deref();
    let (local, not_valid) = (new.local, rule.skip_validation);
    if adjust_not_null(s, table.oid, number, name, local, rule.is_no_inherit, not_valid)? {
        return Ok(None);
    }
    let name = match name {
        Some(name) => {
            if constraint_name_is_used(s, ConstraintOwner::Relation(table.oid), name)? {
                return Err(exists(name, table));
            }
            name.to_owned()
        }
        None => free_name(s, table, &column, names)?,
    };
    names.push(name.clone());
    let made = rule_of(RuleKind::NotNull, rule, new);
    Ok(Some(Rule { name: Some(name), column: number, ..made }))
}

/// Looks for a constraint with the name of a new `CHECK`. When it is the same one and they can join, the one there is
/// counts for the new one too, and there is nothing to make.
fn merge(
    s: &mut Session,
    table: &PgClass,
    name: &str,
    expr: &Node,
    rule: &Constraint,
    new: NewRules,
) -> SqlResult<bool> {
    let filter = [
        (c::CONRELID, table.oid.into()),
        (c::CONTYPID, Oid::INVALID.into()),
        (c::CONNAME, name.into()),
    ];
    let Some(mut old) = forms::<PgConstraint>(s, &filter)?.into_iter().next() else {
        return Ok(false);
    };
    let same = old.contype == c::CONSTRAINT_CHECK && {
        let kept = old
            .conbin
            .as_deref()
            .ok_or_else(|| SqlError::internal(format!("null conbin for rel {}", table.relname)))?;
        kept == to_text(expr)
    };
    // A table can take as its own what it only had from a parent.
    let can_join = new.merge || (new.local && !old.conislocal && !table.relispartition);
    if !same || !can_join {
        return Err(exists(name, table));
    }
    let conflict = |with: &str| {
        let relation = &table.relname;
        let text = format!(
            "constraint \"{name}\" conflicts with {with} constraint on relation \"{relation}\""
        );
        Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text))
    };
    if old.connoinherit {
        return conflict("non-inherited");
    }
    if old.coninhcount > 0 && rule.is_no_inherit {
        return conflict("inherited");
    }
    if rule.initially_valid && old.conenforced && !old.convalidated {
        return conflict("NOT VALID");
    }
    if (!new.local && rule.is_enforced && !old.conenforced)
        || (new.local && !rule.is_enforced && old.conenforced)
    {
        return conflict("NOT ENFORCED");
    }
    let text = format!("merging constraint \"{name}\" with inherited definition");
    s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, text));
    if table.relispartition {
        old.coninhcount = 1;
        old.conislocal = false;
    } else if new.local {
        old.conislocal = true;
    } else {
        old.coninhcount = old.coninhcount.checked_add(1).ok_or_else(too_many_parents)?;
    }
    old.connoinherit |= rule.is_no_inherit;
    if rule.is_enforced && !old.conenforced {
        old.conenforced = true;
        old.convalidated = true;
    }
    save(s, &old)?;
    Ok(true)
}
