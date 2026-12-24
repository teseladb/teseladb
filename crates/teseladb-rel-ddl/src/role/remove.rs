//! `DROP ROLE`.

use teseladb_rel_catalog::acl::{has_createrole_privilege, is_superuser};
use teseladb_rel_catalog::dependency::{delete_labels, delete_shared_comments, shared_dependents};
use teseladb_rel_catalog::forms::{Form, PgAuthMembers, PgAuthid, PgDbRoleSetting};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::{pg_auth_members, pg_authid, pg_db_role_setting};
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DropRoleStmt, RoleSpecType};

use super::revoke::delete;
use super::{ROLES, form, may_change, no_right, outer_user, specs};
use crate::rows::{erase, forms};

fn in_use(who: &str) -> SqlError {
    SqlError::new(states::OBJECT_IN_USE, format!("{who} user cannot be dropped"))
}

/// Fails for a role that is in use, or that is not for the user to take away.
fn check(s: &mut Session, role: &PgAuthid) -> SqlResult<()> {
    if role.oid == s.user || role.oid == outer_user(s)? {
        return Err(in_use("current"));
    }
    if role.oid == s.session_user {
        return Err(in_use("session"));
    }
    may_change(s, role, "drop")
}

/// `DROP ROLE`: `DropRole`.
pub(crate) fn drop_roles(s: &mut Session, stmt: &DropRoleStmt) -> SqlResult<()> {
    let user = s.user;
    if !is_superuser(s, user)? && !has_createrole_privilege(s, user)? {
        let detail = "Only roles with the CREATEROLE attribute and the ADMIN option on the target \
                      roles may drop roles.";
        return Err(no_right("permission denied to drop role", detail));
    }
    let mut found: Vec<Oid> = Vec::new();
    for spec in specs(&stmt.roles)? {
        if spec.roletype != RoleSpecType::RolespecCstring {
            let text = "cannot use special role specifier in DROP ROLE";
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        }
        let name = spec.rolename.as_deref().unwrap_or_default();
        let Some(row) = s.lookup(CacheId::Authname, &[name.into()])? else {
            let text = format!("role \"{name}\" does not exist");
            if !stmt.missing_ok {
                return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
            }
            let (state, text) = (states::SUCCESSFUL_COMPLETION, format!("{text}, skipping"));
            s.notice(SqlError::message(Severity::Notice, state, text));
            continue;
        };
        let role = PgAuthid::of(&row)?;
        check(s, &role)?;
        lock_object(s, ObjectAddress::new(ROLES, role.oid), lock::ACCESS_EXCLUSIVE)?;
        // Its memberships go with it, whatever the order of the roles; those it gave to others do not let it go.
        for column in [pg_auth_members::ROLEID, pg_auth_members::MEMBER] {
            for grant in forms::<PgAuthMembers>(s, &[(column, role.oid.into())])? {
                delete(s, &grant)?;
            }
        }
        increment(s)?;
        if !found.contains(&role.oid) {
            found.push(role.oid);
        }
    }
    for role in found {
        take_away(s, role)?;
    }
    Ok(())
}

fn take_away(s: &mut Session, role: Oid) -> SqlResult<()> {
    if let Some(detail) = shared_dependents(s, ROLES, role)? {
        let name = form(s, role)?.rolname;
        let text = format!("role \"{name}\" cannot be dropped because some objects depend on it");
        return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text).detail(detail));
    }
    let of = ObjectAddress::new(ROLES, role);
    erase(s, ROLES, &[(pg_authid::OID, role.into())])?;
    delete_shared_comments(s, of)?;
    delete_labels(s, of)?;
    erase(s, PgDbRoleSetting::CATALOG, &[(pg_db_role_setting::SETROLE, role.into())])?;
    Ok(())
}
