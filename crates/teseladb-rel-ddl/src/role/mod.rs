//! Translated from commands/user.c of the reference (see NOTICE): the roles, who is a member of which, their variables and
//! what they own.

mod change;
mod members;
mod options;
mod owned;
mod remove;
mod revoke;
mod settings;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use change::{alter_role, create_role, rename_role};
pub(crate) use members::grant_role;
pub(crate) use owned::{drop_owned, reassign_owned};
pub(crate) use remove::drop_roles;
pub(crate) use settings::{alter_role_set, alter_setting};

use teseladb_rel_catalog::acl::{has_createrole_privilege, is_admin_of_role, is_superuser};
use teseladb_rel_catalog::acl::{role_oid, rolespec_oid};
use teseladb_rel_catalog::forms::{Form, PgAuthid};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, RoleSpec};

const ROLES: Oid = PgAuthid::CATALOG;
const RESERVED: &str = "Cannot alter reserved roles.";

fn no_right(text: impl Into<String>, detail: impl Into<String>) -> SqlError {
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text.into()).detail(detail.into())
}

/// The row of a role.
fn form(s: &mut Session, role: Oid) -> SqlResult<PgAuthid> {
    crate::rows::cached(s, CacheId::Authoid, &[role.into()], &format!("role {role}"))
}

/// The row of the role a statement names.
fn named(s: &mut Session, role: Option<&RoleSpec>) -> SqlResult<PgAuthid> {
    let role = role.ok_or_else(|| SqlError::internal("a statement names no role"))?;
    let role = rolespec_oid(s, role, false)?;
    form(s, role)
}

/// The roles of a list.
fn specs<'a>(list: &'a [Node]) -> SqlResult<Vec<&'a RoleSpec>> {
    let role = |node: &'a Node| match node {
        Node::RoleSpec(role) => Ok(&**role),
        _ => Err(SqlError::internal("a role is not one")),
    };
    list.iter().map(role).collect()
}

/// Their identifiers, in the same order: `roleSpecsToIds`.
fn oids(s: &mut Session, list: &[Node]) -> SqlResult<Vec<Oid>> {
    specs(list)?.into_iter().map(|role| rolespec_oid(s, role, false)).collect()
}

/// Whether the user can change a role: it makes roles, and gives the membership of this one.
fn administers(s: &mut Session, role: Oid) -> SqlResult<bool> {
    let user = s.user;
    Ok(has_createrole_privilege(s, user)? && is_admin_of_role(s, user, role)?)
}

/// Fails for whoever cannot do something to a role: only a superuser does it to another.
fn may_change(s: &mut Session, role: &PgAuthid, verb: &str) -> SqlResult<()> {
    let user = s.user;
    let denied = format!("permission denied to {verb} role");
    if role.rolsuper {
        if is_superuser(s, user)? {
            return Ok(());
        }
        let detail = format!(
            "Only roles with the SUPERUSER attribute may {verb} roles with the SUPERUSER attribute."
        );
        return Err(no_right(denied, detail));
    }
    if administers(s, role.oid)? {
        return Ok(());
    }
    Err(no_right(denied, needs_admin(&role.rolname, verb)))
}

fn needs_admin(name: &str, verb: &str) -> String {
    format!(
        "Only roles with the CREATEROLE attribute and the ADMIN option on role \"{name}\" may {verb} \
         this role."
    )
}

/// The role in use outside the functions that run as their owner: that of `SET ROLE`, or that of the session.
fn outer_user(s: &mut Session) -> SqlResult<Oid> {
    let taken = s.guc.get("role").filter(|name| *name != "none").map(str::to_owned);
    match taken {
        Some(name) => role_oid(s, &name, true),
        None => Ok(s.session_user),
    }
}

/// Fails if the name of a role is one of those kept for the system or cannot be written in a line.
fn check_name(name: &str) -> SqlResult<()> {
    if name.contains(['\n', '\r']) {
        let text = format!("role name \"{name}\" contains a newline or carriage return character");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    Ok(())
}

fn reserved(name: &str) -> SqlError {
    SqlError::new(states::RESERVED_NAME, format!("role name \"{name}\" is reserved"))
        .detail("Role names starting with \"pg_\" are reserved.")
}

fn repeated(name: &str) -> SqlError {
    SqlError::new(states::DUPLICATE_OBJECT, format!("role \"{name}\" already exists"))
}
