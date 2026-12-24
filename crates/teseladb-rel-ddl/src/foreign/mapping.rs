//! `CREATE USER MAPPING`, `ALTER USER MAPPING` and `DROP USER MAPPING`.

use teseladb_rel_catalog::acl::{AclResult, PUBLIC, denied, owner_check, role_name, rolespec_oid};
use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, drop_object, record, record_owner,
};
use teseladb_rel_catalog::foreign::{self, server_oid};
use teseladb_rel_catalog::forms::{Form, PgForeignServer, PgUserMapping};
use teseladb_rel_catalog::lsyscache::get_oid;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterUserMappingStmt, CreateUserMappingStmt, DropUserMappingStmt, ObjectType, RoleSpec,
    RoleSpecType,
};

use super::{can_use_server, repeated, skipped, word};
use crate::alter_table::generic_options;
use crate::rows::{add, cached, new_oid, save};

const CATALOG: Oid = PgUserMapping::CATALOG;

/// The user of a mapping, where 0 is everyone; also 0 for one that is not there and may not be.
fn user_of(s: &mut Session, role: Option<&RoleSpec>, missing_ok: bool) -> SqlResult<Oid> {
    let role = role.ok_or_else(|| SqlError::internal("a user mapping has no user"))?;
    if role.roletype == RoleSpecType::RolespecPublic {
        return Ok(PUBLIC);
    }
    rolespec_oid(s, role, missing_ok)
}

/// What the messages call the user of a mapping: `MappingUserName`.
fn user_name(s: &mut Session, user: Oid) -> SqlResult<String> {
    if user.is_valid() { role_name(s, user) } else { Ok("public".to_owned()) }
}

fn find(s: &mut Session, user: Oid, server: Oid) -> SqlResult<Oid> {
    get_oid(s, CacheId::Usermappinguserserver, &[user.into(), server.into()])
}

/// The owner of a server changes every mapping of it, and who can use it, their own.
fn can_change(s: &mut Session, user: Oid, server: Oid, name: &str) -> SqlResult<()> {
    let current = s.user;
    if owner_check(s, PgForeignServer::CATALOG, server, current)? {
        return Ok(());
    }
    if user == current {
        return can_use_server(s, server, name).map(|_| ());
    }
    Err(denied(AclResult::NotOwner, ObjectType::ObjectForeignServer, name))
}

/// `CREATE USER MAPPING`: `CreateUserMapping`. `None` when it was there.
pub(crate) fn create_mapping(
    s: &mut Session,
    stmt: &CreateUserMappingStmt,
) -> SqlResult<Option<ObjectAddress>> {
    let user = user_of(s, stmt.user.as_deref(), false)?;
    let name = word(stmt.servername.as_ref());
    let server = server_oid(s, name, false)?;
    can_change(s, user, server, name)?;
    if find(s, user, server)?.is_valid() {
        let who = user_name(s, user)?;
        let text = format!("user mapping for \"{who}\" already exists for server \"{name}\"");
        if !stmt.if_not_exists {
            return Err(repeated(text));
        }
        skipped(s, format!("{text}, skipping"));
        return Ok(None);
    }
    let validator = validator_of(s, server)?;
    let oid = new_oid::<PgUserMapping>(s)?;
    let umoptions = generic_options(s, CATALOG, None, &stmt.options, validator)?;
    add(s, &PgUserMapping { oid, umuser: user, umserver: server, umoptions })?;
    let own = ObjectAddress::new(CATALOG, oid);
    let on = ObjectAddress::new(PgForeignServer::CATALOG, server);
    record(s, own, on, DependencyType::Normal)?;
    if user.is_valid() {
        record_owner(s, CATALOG, oid, user)?;
    }
    Ok(Some(own))
}

fn validator_of(s: &mut Session, server: Oid) -> SqlResult<Oid> {
    let wrapper = foreign::server(s, server)?.wrapper;
    Ok(foreign::wrapper(s, wrapper)?.validator)
}

fn no_mapping(s: &mut Session, user: Oid, server: &str) -> SqlResult<String> {
    let who = user_name(s, user)?;
    Ok(format!("user mapping for \"{who}\" does not exist for server \"{server}\""))
}

/// `ALTER USER MAPPING`: `AlterUserMapping`.
pub(crate) fn alter_mapping(
    s: &mut Session,
    stmt: &AlterUserMappingStmt,
) -> SqlResult<ObjectAddress> {
    let user = user_of(s, stmt.user.as_deref(), false)?;
    let name = word(stmt.servername.as_ref());
    let server = server_oid(s, name, false)?;
    let oid = find(s, user, server)?;
    if !oid.is_valid() {
        return Err(SqlError::new(states::UNDEFINED_OBJECT, no_mapping(s, user, name)?));
    }
    can_change(s, user, server, name)?;
    let what = format!("user mapping {oid}");
    let mut row: PgUserMapping = cached(s, CacheId::Usermappingoid, &[oid.into()], &what)?;
    if !stmt.options.is_empty() {
        let validator = validator_of(s, server)?;
        let old = row.umoptions.take();
        row.umoptions = generic_options(s, CATALOG, old, &stmt.options, validator)?;
    }
    save(s, &row)?;
    Ok(ObjectAddress::new(CATALOG, oid))
}

/// Something `DROP … IF EXISTS` does not find.
fn not_there(s: &mut Session, missing_ok: bool, text: &str) -> SqlResult<()> {
    if !missing_ok {
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    s.notice(SqlError::notice(format!("{text}, skipping")));
    Ok(())
}

/// `DROP USER MAPPING`: `RemoveUserMapping`.
pub(crate) fn drop_mapping(s: &mut Session, stmt: &DropUserMappingStmt) -> SqlResult<()> {
    let role = stmt.user.as_deref();
    let user = user_of(s, role, stmt.missing_ok)?;
    if !user.is_valid()
        && let Some(role) = role.filter(|r| r.roletype != RoleSpecType::RolespecPublic)
    {
        let name = word(role.rolename.as_ref());
        s.notice(SqlError::message(
            Severity::Notice,
            states::SUCCESSFUL_COMPLETION,
            format!("role \"{name}\" does not exist, skipping"),
        ));
        return Ok(());
    }
    let name = word(stmt.servername.as_ref());
    let server = server_oid(s, name, true)?;
    if !server.is_valid() {
        return not_there(s, stmt.missing_ok, &format!("server \"{name}\" does not exist"));
    }
    let oid = find(s, user, server)?;
    if !oid.is_valid() {
        let text = no_mapping(s, user, name)?;
        return not_there(s, stmt.missing_ok, &text);
    }
    can_change(s, user, server, name)?;
    let how = Deletion { cascade: true, ..Deletion::default() };
    drop_object(s, ObjectAddress::new(CATALOG, oid), how)
}
