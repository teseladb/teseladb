//! The members of the roles.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_auth_members as am, pg_authid, pg_database};
use teseladb_rel_core::{CacheId, HashMap, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{RoleSpec, RoleSpecType};

use super::{Acl, grant_option_for};

/// Which memberships are followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Recurse {
    /// All of them.
    Members,
    /// Those that give the privileges.
    Privileges,
    /// Those that let the role be taken with `SET ROLE`.
    SetRole,
}

#[derive(Default)]
struct RoleCache {
    version: u64,
    roles: HashMap<(Recurse, Oid), Rc<Vec<Oid>>>,
}

/// Whether a role is a superuser.
pub fn is_superuser(s: &mut Session, role: Oid) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Authoid, &[role.into()])?;
    row.map_or(Ok(false), |r| r.bool(pg_authid::ROLSUPER))
}

fn walk(s: &mut Session, role: Oid, recurse: Recurse, admin_of: Oid) -> SqlResult<(Vec<Oid>, Oid)> {
    let owner = if s.database.is_valid() {
        s.need(CacheId::Databaseoid, &[s.database.into()])?.oid(pg_database::DATDBA)?
    } else {
        Oid::INVALID
    };
    let (mut roles, mut admin, mut next) = (vec![role], Oid::INVALID, 0);
    let add = |roles: &mut Vec<Oid>, role: Oid| {
        if !roles.contains(&role) {
            roles.push(role);
        }
    };
    while let Some(member) = roles.get(next).copied() {
        next += 1;
        let catalog = s.catalog();
        for row in catalog.list(s, CacheId::Authmemmemrole, &[member.into()])? {
            let other = row.oid(am::ROLEID)?;
            // The first path to it is the shortest one.
            if admin_of.is_valid()
                && other == admin_of
                && !admin.is_valid()
                && row.bool(am::ADMIN_OPTION)?
            {
                admin = member;
            }
            let follow = match recurse {
                Recurse::Members => true,
                Recurse::Privileges => row.bool(am::INHERIT_OPTION)?,
                Recurse::SetRole => row.bool(am::SET_OPTION)?,
            };
            if follow {
                add(&mut roles, other);
            }
        }
        // The owner of the database is a member of `pg_database_owner`.
        if member == owner && owner.is_valid() {
            add(&mut roles, Oid(pg_authid::ROLE_PG_DATABASE_OWNER as u32));
        }
    }
    Ok((roles, admin))
}

/// A role and those it is a member of, itself first.
pub fn roles_is_member_of(s: &mut Session, role: Oid, recurse: Recurse) -> SqlResult<Rc<Vec<Oid>>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<RoleCache>();
    if cache.version != version {
        *cache = RoleCache { version, roles: HashMap::default() };
    }
    if let Some(roles) = cache.roles.get(&(recurse, role)) {
        return Ok(roles.clone());
    }
    let roles = Rc::new(walk(s, role, recurse, Oid::INVALID)?.0);
    s.slot::<RoleCache>().roles.insert((recurse, role), roles.clone());
    Ok(roles)
}

fn reaches(s: &mut Session, member: Oid, role: Oid, recurse: Recurse) -> SqlResult<bool> {
    Ok(member == role
        || is_superuser(s, member)?
        || roles_is_member_of(s, member, recurse)?.contains(&role))
}

/// Whether a role has the privileges of another without `SET ROLE`.
pub fn has_privs_of_role(s: &mut Session, member: Oid, role: Oid) -> SqlResult<bool> {
    reaches(s, member, role, Recurse::Privileges)
}

/// Whether a role can become another with `SET ROLE`.
pub fn member_can_set_role(s: &mut Session, member: Oid, role: Oid) -> SqlResult<bool> {
    reaches(s, member, role, Recurse::SetRole)
}

/// Fails if a role cannot become another.
pub fn check_can_set_role(s: &mut Session, member: Oid, role: Oid) -> SqlResult<()> {
    if member_can_set_role(s, member, role)? {
        return Ok(());
    }
    let name = role_name(s, role)?;
    Err(SqlError::new(
        states::INSUFFICIENT_PRIVILEGE,
        format!("must be able to SET ROLE \"{name}\""),
    ))
}

/// Whether a role is a member of another, through whatever membership.
pub fn is_member_of_role(s: &mut Session, member: Oid, role: Oid) -> SqlResult<bool> {
    reaches(s, member, role, Recurse::Members)
}

/// The same without counting that a superuser is a member of all of them.
pub fn is_member_of_role_nosuper(s: &mut Session, member: Oid, role: Oid) -> SqlResult<bool> {
    Ok(member == role || roles_is_member_of(s, member, Recurse::Members)?.contains(&role))
}

/// Whether a role can give the membership of another.
pub fn is_admin_of_role(s: &mut Session, member: Oid, role: Oid) -> SqlResult<bool> {
    if is_superuser(s, member)? {
        return Ok(true);
    }
    // A role is not its own administrator.
    if member == role {
        return Ok(false);
    }
    Ok(walk(s, member, Recurse::Members, role)?.1.is_valid())
}

/// The role that `member` has the privileges of and can give the membership of `role`, or none.
pub fn select_best_admin(s: &mut Session, member: Oid, role: Oid) -> SqlResult<Oid> {
    if member == role {
        return Ok(Oid::INVALID);
    }
    Ok(walk(s, member, Recurse::Privileges, role)?.1)
}

/// The name of a role that has to be there.
pub fn role_name(s: &mut Session, role: Oid) -> SqlResult<String> {
    role_name_opt(s, role)?
        .ok_or_else(|| SqlError::new(states::UNDEFINED_OBJECT, format!("invalid role OID: {role}")))
}

/// The name of a role, if it is there.
pub fn role_name_opt(s: &mut Session, role: Oid) -> SqlResult<Option<String>> {
    let row = s.lookup(CacheId::Authoid, &[role.into()])?;
    row.map(|r| r.str(pg_authid::ROLNAME).map(str::to_owned)).transpose()
}

fn no_role(name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, format!("role \"{name}\" does not exist"))
}

/// The role of a name; 0 when there is none and that is not an error.
pub fn role_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    match s.lookup(CacheId::Authname, &[name.into()])? {
        Some(row) => row.oid(pg_authid::OID),
        None if missing_ok => Ok(Oid::INVALID),
        None => Err(no_role(name)),
    }
}

/// The same, where `public` is everyone.
pub fn role_oid_or_public(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if name == "public" { Ok(super::PUBLIC) } else { role_oid(s, name, false) }
}

/// The role a statement names.
pub fn rolespec_oid(s: &mut Session, role: &RoleSpec, missing_ok: bool) -> SqlResult<Oid> {
    match role.roletype {
        RoleSpecType::RolespecCstring => {
            role_oid(s, role.rolename.as_deref().unwrap_or_default(), missing_ok)
        }
        RoleSpecType::RolespecCurrentRole | RoleSpecType::RolespecCurrentUser => Ok(s.user),
        RoleSpecType::RolespecSessionUser => Ok(s.session_user),
        RoleSpecType::RolespecPublic => Err(no_role("public")),
    }
}

/// The name of the role a statement names.
pub fn rolespec_name(s: &mut Session, role: &RoleSpec) -> SqlResult<String> {
    let oid = rolespec_oid(s, role, false)?;
    role_name(s, oid)
}

/// Whether a name is kept for the system.
pub fn is_reserved_name(name: &str) -> bool {
    name.starts_with("pg_")
}

/// Fails if a statement names a role of the system.
pub fn check_rolespec_name(role: Option<&RoleSpec>, detail: Option<&str>) -> SqlResult<()> {
    let Some(name) = role
        .filter(|r| r.roletype == RoleSpecType::RolespecCstring)
        .and_then(|r| r.rolename.as_deref())
        .filter(|n| is_reserved_name(n))
    else {
        return Ok(());
    };
    let error = SqlError::new(states::RESERVED_NAME, format!("role name \"{name}\" is reserved"));
    Err(match detail {
        Some(detail) => error.detail(detail),
        None => error,
    })
}

/// Who a grant is made by, and the rights to grant it has. `granted_by` is what the statement says.
pub fn select_best_grantor(
    s: &mut Session,
    granted_by: Option<&RoleSpec>,
    privileges: u64,
    acl: &Acl,
    owner: Oid,
) -> SqlResult<(Oid, u64)> {
    let role = s.user;
    let needed = grant_option_for(privileges);
    if let Some(spec) = granted_by {
        let grantor = rolespec_oid(s, spec, false)?;
        if !has_privs_of_role(s, role, grantor)? {
            let name = role_name(s, grantor)?;
            return Err(SqlError::new(
                states::INSUFFICIENT_PRIVILEGE,
                format!("must inherit privileges of role \"{name}\""),
            ));
        }
        // That one and no other, whether it has the rights or not.
        return Ok((grantor, acl.mask_direct(grantor, owner, needed)));
    }
    // A superuser acts as the owner.
    if role == owner || is_superuser(s, role)? {
        return Ok((owner, needed));
    }
    let mut best = (role, 0u64);
    for other in roles_is_member_of(s, role, Recurse::Privileges)?.iter() {
        let options = acl.mask_direct(*other, owner, needed);
        if options == needed {
            return Ok((*other, options));
        }
        if options.count_ones() > best.1.count_ones() {
            best = (*other, options);
        }
    }
    Ok(best)
}
