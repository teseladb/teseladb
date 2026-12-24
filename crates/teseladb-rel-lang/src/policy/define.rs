//! Translated from commands/policy.c of the reference (see NOTICE): `CREATE POLICY`, `ALTER POLICY` and what becomes of a
//! policy.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{
    AclResult, denied, owner_check, relation_kind, role_name, rolespec_oid,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, SharedType, delete_records, delete_shared_records, record,
    record_on_expression, record_shared,
};
use teseladb_rel_catalog::forms::{Form, PgAuthid, PgClass, PgPolicy};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::syscache::{is_system_class, object_row};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::{Definition, DefinitionPlace, DefinitionScope, Definitions};
use teseladb_rel_nodes::{
    AlterPolicyStmt, CreatePolicyStmt, Node, RTEKind, RangeTblEntry, RangeVar, RenameStmt,
    RoleSpecType, from_text, to_text,
};

use super::{PUBLIC, command, named, no_such};
use crate::partition::check_usage_of_types;
use crate::tables::{address, open_oid, refuse_catalog};

/// The relations that can have policies.
const WITH_POLICIES: [u8; 2] = [pg_class::RELKIND_RELATION, pg_class::RELKIND_PARTITIONED_TABLE];

fn not_a_table(name: &str) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, format!("\"{name}\" is not a table"))
}

fn syntax(message: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

/// What the commands ask of the table before they lock it.
fn check_table(s: &mut Session, var: &RangeVar, found: Oid, _: Oid) -> SqlResult<()> {
    let Some(row) = s.lookup(CacheId::Reloid, &[found.into()])? else { return Ok(()) };
    let class = PgClass::of(&row)?;
    let name = var.relname.as_deref().unwrap_or_default();
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, found, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(class.relkind), name));
    }
    if is_system_class(&class) && !s.guc.on("allow_system_table_mods", false) {
        let message = format!("permission denied: \"{name}\" is a system catalog");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    if WITH_POLICIES.contains(&class.relkind) { Ok(()) } else { Err(not_a_table(name)) }
}

fn table_of(s: &mut Session, var: Option<&RangeVar>) -> SqlResult<Rc<Relation>> {
    let var = var.ok_or_else(|| SqlError::internal("a policy has no table"))?;
    let how = Lookup { lock: ACCESS_EXCLUSIVE, ..Lookup::default() };
    let oid = range_var_relid(s, var, how, Some(&mut check_table))?;
    s.relation(oid)
}

fn command_letter(name: Option<&str>) -> SqlResult<u8> {
    Ok(match name {
        Some("all") => command::ALL,
        Some("select") => command::SELECT,
        Some("insert") => command::INSERT,
        Some("update") => command::UPDATE,
        Some("delete") => command::DELETE,
        _ => return Err(SqlError::internal("unrecognized policy command")),
    })
}

fn role_list(s: &mut Session, roles: &[Node]) -> SqlResult<Vec<Oid>> {
    if roles.is_empty() {
        return Ok(vec![PUBLIC]);
    }
    let mut found = Vec::new();
    for role in roles {
        let Node::RoleSpec(role) = role else {
            return Err(SqlError::internal("a policy is for something that is not a role"));
        };
        if role.roletype == RoleSpecType::RolespecPublic {
            if roles.len() != 1 {
                let message = "ignoring specified roles other than PUBLIC";
                let code = states::INVALID_PARAMETER_VALUE;
                let warning = SqlError::message(Severity::Warning, code, message)
                    .hint("All roles are members of the PUBLIC role.");
                s.notice(warning);
            }
            return Ok(vec![PUBLIC]);
        }
        found.push(rolespec_oid(s, role, false)?);
    }
    Ok(found)
}

/// Resolves a condition over the columns of the table.
fn condition(
    s: &mut Session,
    table: &Relation,
    raw: Option<&Node>,
) -> SqlResult<Option<Definition>> {
    let Some(raw) = raw else { return Ok(None) };
    let scope = DefinitionScope {
        place: DefinitionPlace::Policy,
        // The errors of a policy do not say their position.
        text: None,
        relations: &[(table.oid, None)],
        condition: Some("POLICY"),
    };
    let define = s.slot::<Definitions>().0;
    define(s, raw, &scope).map(Some)
}

/// A condition that stays as it was.
fn kept(table: &Relation, saved: Option<&str>) -> SqlResult<Option<Definition>> {
    let Some(saved) = saved else { return Ok(None) };
    let expr = from_text::<Node>(saved).map_err(|e| SqlError::internal(e.to_string()))?;
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        relid: table.oid,
        relkind: table.kind,
        ..RangeTblEntry::default()
    };
    Ok(Some(Definition { expr, rtable: vec![entry.into()] }))
}

/// Notes what a policy depends on: its table, and what a condition uses. The types of a condition the command gives have to
/// be ones the user can use.
fn depend(
    s: &mut Session,
    itself: ObjectAddress,
    table: Oid,
    conditions: [(&Option<Definition>, bool); 2],
) -> SqlResult<()> {
    record(s, itself, address(table), DependencyType::Auto)?;
    for (condition, given) in conditions {
        let Some(Definition { expr, rtable }) = condition else { continue };
        if given {
            check_usage_of_types(s, expr, rtable)?;
        }
        record_on_expression(s, itself, expr, rtable, DependencyType::Normal)?;
    }
    Ok(())
}

fn depend_on_roles(s: &mut Session, itself: ObjectAddress, roles: &[Oid]) -> SqlResult<()> {
    for role in roles.iter().filter(|r| **r != PUBLIC) {
        record_shared(s, itself, ObjectAddress::new(PgAuthid::CATALOG, *role), SharedType::Policy)?;
    }
    Ok(())
}

fn saved(condition: &Option<Definition>) -> Option<String> {
    condition.as_ref().map(|c| to_text(&c.expr))
}

fn already(name: &str, table: &str) -> SqlError {
    let message = format!("policy \"{name}\" for table \"{table}\" already exists");
    SqlError::new(states::DUPLICATE_OBJECT, message)
}

/// `CREATE POLICY`.
pub fn create(s: &mut Session, stmt: &CreatePolicyStmt) -> SqlResult<ObjectAddress> {
    let letter = command_letter(stmt.cmd_name.as_deref())?;
    if matches!(letter, command::SELECT | command::DELETE) && stmt.with_check.is_some() {
        return Err(syntax("WITH CHECK cannot be applied to SELECT or DELETE"));
    }
    if letter == command::INSERT && stmt.qual.is_some() {
        return Err(syntax("only WITH CHECK expression allowed for INSERT"));
    }
    let roles = role_list(s, &stmt.roles)?;
    let table = table_of(s, stmt.table.as_deref())?;
    let qual = condition(s, &table, stmt.qual.as_ref())?;
    let check = condition(s, &table, stmt.with_check.as_ref())?;
    let name = stmt.policy_name.as_deref().unwrap_or_default();
    if named(s, table.oid, name)?.is_some() {
        return Err(already(name, &table.name));
    }
    let oid = s.catalog().new_oid(s, PgPolicy::CATALOG)?;
    let row = PgPolicy {
        oid,
        polname: name.to_owned(),
        polrelid: table.oid,
        polcmd: letter,
        polpermissive: stmt.permissive,
        polroles: roles.clone(),
        polqual: saved(&qual),
        polwithcheck: saved(&check),
    };
    s.catalog().insert(s, PgPolicy::CATALOG, row.row())?;
    let itself = ObjectAddress::new(PgPolicy::CATALOG, oid);
    depend(s, itself, table.oid, [(&qual, true), (&check, true)])?;
    depend_on_roles(s, itself, &roles)?;
    Ok(itself)
}

/// `ALTER POLICY`, of its roles and its conditions.
pub fn alter(s: &mut Session, stmt: &AlterPolicyStmt) -> SqlResult<ObjectAddress> {
    let roles = if stmt.roles.is_empty() { None } else { Some(role_list(s, &stmt.roles)?) };
    let table = table_of(s, stmt.table.as_deref())?;
    let qual = condition(s, &table, stmt.qual.as_ref())?;
    let check = condition(s, &table, stmt.with_check.as_ref())?;
    let name = stmt.policy_name.as_deref().unwrap_or_default();
    let old = named(s, table.oid, name)?.ok_or_else(|| no_such(name, &table.name))?;
    if matches!(old.polcmd, command::SELECT | command::DELETE) && stmt.with_check.is_some() {
        return Err(syntax("only USING expression allowed for SELECT, DELETE"));
    }
    if old.polcmd == command::INSERT && stmt.qual.is_some() {
        return Err(syntax("only WITH CHECK expression allowed for INSERT"));
    }
    let (given_qual, given_check) = (qual.is_some(), check.is_some());
    let qual = match qual {
        Some(qual) => Some(qual),
        None => kept(&table, old.polqual.as_deref())?,
    };
    let check = match check {
        Some(check) => Some(check),
        None => kept(&table, old.polwithcheck.as_deref())?,
    };
    let row = PgPolicy {
        polroles: roles.unwrap_or_else(|| old.polroles.clone()),
        polqual: saved(&qual),
        polwithcheck: saved(&check),
        ..old
    };
    s.catalog().update(s, PgPolicy::CATALOG, row.row())?;
    let itself = ObjectAddress::new(PgPolicy::CATALOG, row.oid);
    delete_records(s, PgPolicy::CATALOG, row.oid, false)?;
    depend(s, itself, table.oid, [(&qual, given_qual), (&check, given_check)])?;
    delete_shared_records(s, itself)?;
    depend_on_roles(s, itself, &row.polroles)?;
    Ok(itself)
}

/// `ALTER POLICY … RENAME TO`.
pub fn rename(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let table = table_of(s, stmt.relation.as_deref())?;
    let old = stmt.subname.as_deref().unwrap_or_default();
    let new = stmt.newname.as_deref().unwrap_or_default();
    if named(s, table.oid, new)?.is_some() {
        return Err(already(new, &table.name));
    }
    let policy = named(s, table.oid, old)?.ok_or_else(|| no_such(old, &table.name))?;
    let row = PgPolicy { polname: new.to_owned(), ..policy };
    s.catalog().update(s, PgPolicy::CATALOG, row.row())?;
    Ok(ObjectAddress::new(PgPolicy::CATALOG, row.oid))
}

fn by_oid(s: &mut Session, policy: Oid) -> SqlResult<PgPolicy> {
    let row = object_row(s, PgPolicy::CATALOG, policy)?;
    let missing = || SqlError::internal(format!("could not find tuple for policy {policy}"));
    PgPolicy::of(&*row.ok_or_else(missing)?)
}

/// Takes the row of a policy that is being dropped.
pub fn remove(s: &mut Session, policy: Oid) -> SqlResult<()> {
    let row = by_oid(s, policy)?;
    let table = open_oid(s, row.polrelid, ACCESS_EXCLUSIVE)?;
    if !WITH_POLICIES.contains(&table.kind) {
        return Err(not_a_table(&table.name));
    }
    refuse_catalog(s, &table)?;
    s.catalog().delete(s, PgPolicy::CATALOG, &row.row())
}

/// Takes a role out of those a policy is for, when what the role has is dropped. `false` when the policy was for no other,
/// and then it stays as it was, for the caller to drop it.
pub fn remove_role(s: &mut Session, role: Oid, policy: Oid) -> SqlResult<bool> {
    let row = by_oid(s, policy)?;
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, row.polrelid, user)? {
        let (role, name) = (role_name(s, role)?, &row.polname);
        let table = get_rel_name(s, row.polrelid)?.unwrap_or_default();
        let message = format!(
            "role \"{role}\" could not be removed from policy \"{name}\" for table \"{table}\""
        );
        let code = states::WARNING_PRIVILEGE_NOT_REVOKED;
        s.notice(SqlError::message(Severity::Warning, code, message));
        return Ok(true);
    }
    let roles: Vec<Oid> = row.polroles.iter().copied().filter(|r| *r != role).collect();
    if roles.is_empty() {
        return Ok(false);
    }
    let row = PgPolicy { polroles: roles, ..row };
    s.catalog().update(s, PgPolicy::CATALOG, row.row())?;
    let itself = ObjectAddress::new(PgPolicy::CATALOG, policy);
    delete_shared_records(s, itself)?;
    depend_on_roles(s, itself, &row.polroles)?;
    increment(s)?;
    Ok(true)
}
