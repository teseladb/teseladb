//! Translated from `ALTER DOMAIN` of commands/typecmds.c of the reference (see NOTICE).

use std::ops::ControlFlow;

use teseladb_rel_catalog::dependency::{Deletion, drop_object, rows_on};
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint, PgType};
use teseladb_rel_catalog::lock::SHARE;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_namespace_name, get_typtype};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{RELKIND_MATVIEW, RELKIND_RELATION, RELTYPE};
use teseladb_rel_core::ids::pg_constraint::{self as c, CONSTRAINT_CHECK, CONSTRAINT_NOTNULL};
use teseladb_rel_core::ids::pg_type::TYPTYPE_DOMAIN;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::partition::check_usage_of_types;
use teseladb_rel_nodes::{
    AlterDomainStmt, AlterDomainType, ConstrType, Constraint, DropBehavior, Flow, Node, VisitorMut,
    to_text,
};

use super::domain::{add_check, add_not_null, default_value};
use super::{NewType, record_dependencies};
use crate::alter::types::{named, own};
use crate::alter_table::{Origin, check_uses, each_row, ready, value_of, var_of};
use crate::rows::{forms, save, stored};
use crate::table::domain_not_null;

/// The object that changed and the constraint it was about, which can be none.
type Changed = (ObjectAddress, ObjectAddress);

const NOTHING: Changed = (NO_OBJECT, NO_OBJECT);
const NO_OBJECT: ObjectAddress =
    ObjectAddress { catalog: Oid::INVALID, object: Oid::INVALID, sub: 0 };

/// `ALTER DOMAIN`.
pub fn alter_domain(s: &mut Session, stmt: &AlterDomainStmt) -> SqlResult<Changed> {
    alter(s, stmt, false)
}

/// Adds again a constraint that a change of type took away.
pub(crate) fn add_again(s: &mut Session, stmt: &AlterDomainStmt) -> SqlResult<()> {
    alter(s, stmt, true).map(drop)
}

fn alter(s: &mut Session, stmt: &AlterDomainStmt, again: bool) -> SqlResult<Changed> {
    use AlterDomainType::*;
    let form = named(s, &Node::List(stmt.type_name.clone()))?;
    if form.typtype != TYPTYPE_DOMAIN {
        let text = format!("{} is not a domain", format_type_be(s, form.oid)?);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    own(s, form.oid)?;
    match stmt.subtype {
        AdAlterDefault => set_default(s, form, stmt.def.as_ref()),
        AdDropNotNull => set_not_null(s, form, false),
        AdSetNotNull => set_not_null(s, form, true),
        AdAddConstraint => {
            let Some(Node::Constraint(rule)) = &stmt.def else {
                return Err(SqlError::internal("a constraint is not one"));
            };
            add_constraint(s, form, rule, again)
        }
        AdDropConstraint => drop_constraint(s, form, stmt),
        AdValidateConstraint => validate(s, &form, stmt),
    }
}

fn itself(form: &PgType) -> Changed {
    (ObjectAddress::new(PgType::CATALOG, form.oid), NO_OBJECT)
}

fn set_default(s: &mut Session, form: PgType, raw: Option<&Node>) -> SqlResult<Changed> {
    let value = raw.map(|raw| default_value(s, &form, raw, "")).transpose()?.flatten();
    if let Some((_, expr)) = &value {
        check_usage_of_types(s, expr, &[])?;
    }
    let (written, kept) = value.unzip();
    let form = PgType { typdefault: written, typdefaultbin: kept.as_ref().map(to_text), ..form };
    save(s, &form)?;
    let changed = itself(&form);
    record_dependencies(s, &NewType { form, ..NewType::default() }, false, false, true)?;
    Ok(changed)
}

fn set_not_null(s: &mut Session, form: PgType, on: bool) -> SqlResult<Changed> {
    if form.typnotnull == on {
        return Ok(NOTHING);
    }
    if on {
        let rule = Constraint {
            contype: ConstrType::ConstrNotnull,
            initially_valid: true,
            location: -1,
            ..Constraint::default()
        };
        add_not_null(s, &form, &rule)?;
        find_nulls(s, form.oid)?;
    } else {
        let rule = domain_not_null(s, form.oid)?.ok_or_else(|| {
            let name = &form.typname;
            SqlError::internal(format!("could not find not-null constraint on domain \"{name}\""))
        })?;
        drop_object(s, ObjectAddress::new(PgConstraint::CATALOG, rule.oid), Deletion::default())?;
    }
    let form = PgType { typnotnull: on, ..form };
    save(s, &form)?;
    Ok(itself(&form))
}

/// Adds a constraint, which the values there are have to meet: `AlterDomainAddConstraint`.
pub(crate) fn add_constraint(
    s: &mut Session,
    form: PgType,
    rule: &Constraint,
    again: bool,
) -> SqlResult<Changed> {
    match rule.contype {
        ConstrType::ConstrCheck => {
            let (made, condition) = add_check(s, &form, rule, again)?;
            if !rule.skip_validation {
                find_violations(s, form.oid, &condition)?;
            }
            // Who keeps the domain has to look at it again, even though its row is the same.
            save(s, &form)?;
            Ok((itself(&form).0, made))
        }
        ConstrType::ConstrNotnull if form.typnotnull => Ok(NOTHING),
        ConstrType::ConstrNotnull => {
            let made = add_not_null(s, &form, rule)?;
            if !rule.skip_validation {
                find_nulls(s, form.oid)?;
            }
            let form = PgType { typnotnull: true, ..form };
            save(s, &form)?;
            Ok((itself(&form).0, made))
        }
        other => {
            let text = format!("unrecognized constraint type: {}", other as i32);
            Err(SqlError::internal(text))
        }
    }
}

fn constraint_of(s: &mut Session, domain: Oid, name: &str) -> SqlResult<Option<PgConstraint>> {
    let filter = [
        (c::CONRELID, Oid::INVALID.into()),
        (c::CONTYPID, domain.into()),
        (c::CONNAME, name.into()),
    ];
    Ok(forms(s, &filter)?.pop())
}

/// The name of the constraint of a command, and the domain as it was written.
fn written(stmt: &AlterDomainStmt) -> (&str, String) {
    let domain = teseladb_rel_catalog::namespace::name_list_to_string(&stmt.type_name);
    (stmt.name.as_deref().unwrap_or_default(), domain)
}

fn drop_constraint(
    s: &mut Session,
    mut form: PgType,
    stmt: &AlterDomainStmt,
) -> SqlResult<Changed> {
    let (name, domain) = written(stmt);
    if let Some(rule) = constraint_of(s, form.oid, name)? {
        form.typnotnull &= rule.contype != CONSTRAINT_NOTNULL;
        let cascade = stmt.behavior == DropBehavior::DropCascade;
        let how = Deletion { cascade, ..Deletion::default() };
        drop_object(s, ObjectAddress::new(PgConstraint::CATALOG, rule.oid), how)?;
    } else {
        let text = format!("constraint \"{name}\" of domain \"{domain}\" does not exist");
        if !stmt.missing_ok {
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        s.notice(SqlError::notice(format!("{text}, skipping")));
    }
    save(s, &form)?;
    Ok(itself(&form))
}

fn validate(s: &mut Session, form: &PgType, stmt: &AlterDomainStmt) -> SqlResult<Changed> {
    let (name, domain) = written(stmt);
    let rule = constraint_of(s, form.oid, name)?.ok_or_else(|| {
        let text = format!("constraint \"{name}\" of domain \"{domain}\" does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    if rule.contype != CONSTRAINT_CHECK {
        let text =
            format!("constraint \"{name}\" of domain \"{domain}\" is not a check constraint");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    if rule.convalidated {
        return Ok(NOTHING);
    }
    let kept = rule.conbin.as_deref();
    let kept = kept.ok_or_else(|| SqlError::internal("a constraint has no expression"))?;
    find_violations(s, form.oid, &stored(kept)?)?;
    save(s, &PgConstraint { convalidated: true, ..rule })?;
    Ok(itself(form))
}

/// A table with the columns that are of a domain, in their order.
type Uses = (std::rc::Rc<Relation>, Vec<i16>);

/// The tables that keep values of a domain, or of one over it: `get_rels_with_domain`. A column with the domain inside a
/// composite type, an array or a range is an error, because nobody looks there.
fn tables_with(s: &mut Session, domain: Oid) -> SqlResult<Vec<Uses>> {
    s.check_stack()?;
    let name = format_type_be(s, domain)?;
    let origin = Origin::Type(&name);
    let mut found: Vec<Uses> = Vec::new();
    for row in rows_on(s, ObjectAddress::new(PgType::CATALOG, domain))? {
        if row.classid == PgType::CATALOG {
            if get_typtype(s, row.objid)? == TYPTYPE_DOMAIN {
                found.extend(tables_with(s, row.objid)?);
            } else {
                check_uses(s, row.objid, origin)?;
            }
            continue;
        }
        if row.classid != PgClass::CATALOG || row.objsubid <= 0 {
            continue;
        }
        let at = match found.iter().position(|(table, _)| table.oid == row.objid) {
            Some(at) => at,
            None => {
                s.txn().lock_table(s, row.objid, SHARE, WaitPolicy::Block)?;
                let table = s.relation(row.objid)?;
                let row_type = table.row.oid(RELTYPE)?;
                if row_type.is_valid() {
                    check_uses(s, row_type, origin)?;
                }
                if !matches!(table.kind, RELKIND_RELATION | RELKIND_MATVIEW) {
                    continue;
                }
                found.push((table, Vec::new()));
                found.len() - 1
            }
        };
        let (table, columns) = &mut found[at];
        // Its default can need the domain when the column does not.
        let column = table.desc.attributes.get(row.objsubid as usize - 1);
        if column.is_some_and(|a| !a.dropped && a.type_oid == domain) {
            columns.push(row.objsubid as i16);
            columns.sort_unstable();
        }
    }
    Ok(found)
}

/// The error of a value that does not meet a new constraint.
fn refuse(
    s: &mut Session,
    of: &Relation,
    column: i16,
    state: teseladb_rel_core::SqlState,
    what: &str,
) -> SqlResult<SqlError> {
    let name = &*of.desc.attributes[column as usize - 1].name;
    let text = format!("column \"{name}\" of table \"{}\" contains {what}", of.name);
    let error = SqlError::new(state, text).table(&*of.name).column(name);
    Ok(match get_namespace_name(s, of.namespace)? {
        Some(schema) => error.schema(&*schema),
        None => error,
    })
}

/// Fails if a table keeps a null in a column of a domain.
fn find_nulls(s: &mut Session, domain: Oid) -> SqlResult<()> {
    for (table, columns) in tables_with(s, domain)? {
        each_row(s, &table, |s, row| match columns.iter().find(|n| row.get(**n).is_none()) {
            None => Ok(()),
            Some(n) => Err(refuse(s, &table, *n, states::NOT_NULL_VIOLATION, "null values")?),
        })?;
    }
    Ok(())
}

/// Puts a column in the place of the value of a domain. A conversion to another domain inside has its own.
struct Value(Node);

impl VisitorMut for Value {
    fn node(&mut self, node: &mut Node) -> Flow {
        if matches!(node, Node::CoerceToDomainValue(_)) {
            *node = self.0.clone();
            return ControlFlow::Continue(());
        }
        node.visit_children_mut(self)
    }
}

/// Fails if a table keeps a value of a domain that does not meet a condition. A null of the condition is met.
fn find_violations(s: &mut Session, domain: Oid, condition: &Node) -> SqlResult<()> {
    for (table, columns) in tables_with(s, domain)? {
        let mut conditions = Vec::with_capacity(columns.len());
        for number in columns {
            let mut condition = condition.clone();
            let _ = Value(var_of(&table, number).into()).node(&mut condition);
            conditions.push((number, ready(s, condition, table.oid)?));
        }
        each_row(s, &table, |s, row| {
            for (number, condition) in &conditions {
                if let Some(met) = value_of(s, condition, &row)?
                    && !met.as_bool()?
                {
                    let what = "values that violate the new constraint";
                    return Err(refuse(s, &table, *number, states::CHECK_VIOLATION, what)?);
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}
