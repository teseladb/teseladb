//! `ALTER ROLE … SET`, with `AlterSetting` of catalog/pg_db_role_setting.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{
    AclResult, check_rolespec_name, denied, is_superuser, owner_check,
};
use teseladb_rel_catalog::dependency::lock_and_check;
use teseladb_rel_catalog::forms::{Form, PgDatabase, PgDbRoleSetting};
use teseladb_rel_core::ids::{pg_database, pg_db_role_setting as d};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{AlterRoleSetStmt, ObjectType, VariableSetKind, VariableSetStmt};

use super::{RESERVED, ROLES, may_change, named, no_right};
use crate::rows::{erase, forms};

/// The database of a name.
fn database_oid(s: &mut Session, name: &str) -> SqlResult<Oid> {
    let found = forms::<PgDatabase>(s, &[(pg_database::DATNAME, name.into())])?;
    found.first().map(|row| row.oid).ok_or_else(|| {
        SqlError::new(states::UNDEFINED_DATABASE, format!("database \"{name}\" does not exist"))
    })
}

/// `ALTER ROLE … SET` and `RESET`, of a role or of all, in a database or in any: `AlterRoleSet`.
pub(crate) fn alter_role_set(s: &mut Session, stmt: &AlterRoleSetStmt) -> SqlResult<()> {
    let (mut database, mut role) = (Oid::INVALID, Oid::INVALID);
    let user = s.user;
    if let Some(spec) = stmt.role.as_deref() {
        check_rolespec_name(Some(spec), Some(RESERVED))?;
        let row = named(s, Some(spec))?;
        role = row.oid;
        lock_and_check(s, ROLES, role)?;
        // Everyone can change their own.
        if row.rolsuper || role != user {
            may_change(s, &row, "alter")?;
        }
    }
    if let Some(name) = stmt.database.as_deref() {
        database = database_oid(s, name)?;
        lock_and_check(s, PgDatabase::CATALOG, database)?;
        if stmt.role.is_none() && !owner_check(s, PgDatabase::CATALOG, database, user)? {
            return Err(denied(AclResult::NotOwner, ObjectType::ObjectDatabase, name));
        }
    }
    if stmt.role.is_none() && stmt.database.is_none() && !is_superuser(s, user)? {
        let detail = "Only roles with the SUPERUSER attribute may alter settings globally.";
        return Err(no_right("permission denied to alter setting", detail));
    }
    let set = stmt.setstmt.as_deref();
    let set = set.ok_or_else(|| SqlError::internal("a command sets nothing"))?;
    alter_setting(s, database, role, set)
}

/// Changes the variables kept for a role in a database; 0 is any of them.
pub(crate) fn alter_setting(
    s: &mut Session,
    database: Oid,
    role: Oid,
    set: &VariableSetStmt,
) -> SqlResult<()> {
    let settings = *s.slot::<Settings>();
    let value = (settings.value)(s, set)?;
    let name = set.name.as_deref().unwrap_or_default();
    let filter = [(d::SETDATABASE, database.into()), (d::SETROLE, role.into())];
    let (catalog, table) = (s.catalog(), PgDbRoleSetting::CATALOG);
    let row = catalog.scan(s, table, &filter)?.first().cloned();
    let old = row.as_ref().and_then(|row| row.get(d::SETCONFIG).cloned());
    let new = match value {
        _ if set.kind == VariableSetKind::VarResetAll => match &row {
            Some(_) => (settings.reset)(s, old.as_ref())?,
            None => None,
        },
        Some(value) => Some((settings.add)(s, old.as_ref(), name, &value)?),
        None => (settings.remove)(s, old.as_ref(), name)?,
    };
    match (row, new) {
        (Some(row), Some(new)) => catalog.update(s, table, row.with(d::SETCONFIG, Some(new))),
        (Some(_), None) => erase(s, table, &filter).map(drop),
        (None, Some(new)) => {
            let row = PgDbRoleSetting { setdatabase: database, setrole: role, setconfig: None };
            catalog.insert(s, table, row.row().with(d::SETCONFIG, Some(new)))
        }
        (None, None) => Ok(()),
    }
}
