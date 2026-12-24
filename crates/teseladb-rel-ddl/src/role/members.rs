//! `GRANT` and `REVOKE` of roles, and who becomes a member of one.

use teseladb_rel_catalog::acl::{
    has_privs_of_role, is_member_of_role_nosuper, is_superuser, role_name, role_oid, rolespec_name,
    rolespec_oid, select_best_admin,
};
use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::dependency::update_acl;
use teseladb_rel_catalog::forms::{Form, PgAuthMembers};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_authid::ROLE_PG_DATABASE_OWNER;
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DropBehavior, GrantRoleStmt, Node};
use teseladb_rel_types::ids::parse_bool;

use super::change::can_admit;
use super::revoke::{Plan, remove_members};
use super::{ROLES, form, no_right, oids, specs};
use crate::define;
use crate::rows::{add, new_oid, save};

const DATABASE_OWNER: Oid = Oid(ROLE_PG_DATABASE_OWNER as u32);

/// What is asked of a membership.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GrantOptions {
    pub(super) admin: Option<bool>,
    pub(super) inherit: Option<bool>,
    pub(super) set: Option<bool>,
}

/// The role that has members.
#[derive(Clone, Copy)]
pub(super) struct Of<'a> {
    pub(super) role: Oid,
    pub(super) name: &'a str,
}

/// A role that is, or will be, a member of another.
pub(super) struct Member {
    pub(super) role: Oid,
    pub(super) name: String,
}

/// The roles of a list, with their names for the messages.
pub(super) fn members_of(s: &mut Session, list: &[Node]) -> SqlResult<Vec<Member>> {
    let mut out = Vec::with_capacity(list.len());
    for spec in specs(list)? {
        out.push(Member { role: rolespec_oid(s, spec, false)?, name: rolespec_name(s, spec)? });
    }
    Ok(out)
}

/// The memberships a role gives itself in those it makes, from the variable that says so.
pub(super) fn self_grant(s: &Session) -> Option<GrantOptions> {
    let words = s.guc.get("createrole_self_grant").unwrap_or_default();
    let has = |word: &str| words.split(',').any(|w| w.trim().eq_ignore_ascii_case(word));
    let (inherit, set) = (has("inherit"), has("set"));
    (inherit || set).then_some(GrantOptions {
        admin: Some(false),
        inherit: Some(inherit),
        set: Some(set),
    })
}

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_GRANT_OPERATION, text.into())
}

fn options(s: &mut Session, stmt: &GrantRoleStmt, text: &str) -> SqlResult<GrantOptions> {
    let mut out = GrantOptions::default();
    for option in define::options(&stmt.opt)? {
        let (name, value) = (define::name(option), define::string(s, option)?);
        let place = match name {
            "admin" => &mut out.admin,
            "inherit" => &mut out.inherit,
            "set" => &mut out.set,
            _ => {
                let error = format!("unrecognized role option \"{name}\"");
                return Err(SqlError::new(states::SYNTAX_ERROR, error).at(text, option.location));
            }
        };
        *place = Some(parse_bool(&value).ok_or_else(|| {
            let error = format!("unrecognized value for role option \"{name}\": \"{value}\"");
            SqlError::new(states::INVALID_PARAMETER_VALUE, error).at(text, option.location)
        })?);
    }
    Ok(out)
}

/// `GRANT` and `REVOKE` of roles: `GrantRole`.
pub(crate) fn grant_role(s: &mut Session, stmt: &GrantRoleStmt, text: &str) -> SqlResult<()> {
    let options = options(s, stmt, text)?;
    let grantor = match stmt.grantor.as_deref() {
        Some(role) => rolespec_oid(s, role, false)?,
        None => Oid::INVALID,
    };
    oids(s, &stmt.grantee_roles)?;
    let members = members_of(s, &stmt.grantee_roles)?;
    for granted in &stmt.granted_roles {
        let name = match granted {
            Node::AccessPriv(given) if given.cols.is_empty() => given.priv_name.as_deref(),
            _ => None,
        };
        let name =
            name.ok_or_else(|| invalid("column names cannot be included in GRANT/REVOKE ROLE"))?;
        let of = Of { role: role_oid(s, name, false)?, name };
        authorize(s, of.role, stmt.is_grant)?;
        if stmt.is_grant {
            let user = s.user;
            add_members(s, user, of, &members, grantor, &options)?;
        } else {
            let cascade = stmt.behavior == DropBehavior::DropCascade;
            remove_members(s, of, &members, grantor, &options, cascade)?;
        }
    }
    Ok(())
}

/// Fails if the user cannot change the members of a role: `check_role_membership_authorization`.
pub(super) fn authorize(s: &mut Session, role: Oid, gives: bool) -> SqlResult<()> {
    let name = role_name(s, role)?;
    if gives && role == DATABASE_OWNER {
        let text = format!("role \"{name}\" cannot have explicit members");
        return Err(SqlError::unsupported(text));
    }
    let verb = if gives { "grant" } else { "revoke" };
    let denied = format!("permission denied to {verb} role \"{name}\"");
    let user = s.user;
    if is_superuser(s, role)? {
        if is_superuser(s, user)? {
            return Ok(());
        }
        let detail = format!(
            "Only roles with the SUPERUSER attribute may {verb} roles with the SUPERUSER attribute."
        );
        return Err(no_right(denied, detail));
    }
    if can_admit(s, role)? {
        return Ok(());
    }
    let detail =
        format!("Only roles with the ADMIN option on role \"{name}\" may {verb} this role.");
    Err(no_right(denied, detail))
}

/// Who gives or takes a membership: `check_role_grantor`. `asked` is 0 when the statement does not say it.
pub(super) fn grantor(
    s: &mut Session,
    user: Oid,
    role: Oid,
    asked: Oid,
    gives: bool,
) -> SqlResult<Oid> {
    if !asked.is_valid() {
        // What the first superuser gives depends on nobody else.
        if is_superuser(s, user)? {
            return Ok(BOOTSTRAP_SUPERUSER);
        }
        let best = select_best_admin(s, user, role)?;
        return if best.is_valid() {
            Ok(best)
        } else {
            Err(SqlError::internal("no possible grantors"))
        };
    }
    let can = has_privs_of_role(s, user, asked)?;
    if !gives {
        if can {
            return Ok(asked);
        }
        let name = role_name(s, asked)?;
        return Err(no_right(
            format!("permission denied to revoke privileges granted by role \"{name}\""),
            format!(
                "Only roles with privileges of role \"{name}\" may revoke privileges granted by \
                 this role."
            ),
        ));
    }
    let detail = if !can {
        let name = role_name(s, asked)?;
        format!("Only roles with privileges of role \"{name}\" may grant privileges as this role.")
    } else if asked != BOOTSTRAP_SUPERUSER && select_best_admin(s, asked, role)? != asked {
        let name = role_name(s, role)?;
        format!("The grantor must have the ADMIN option on role \"{name}\".")
    } else {
        return Ok(asked);
    };
    let name = role_name(s, asked)?;
    Err(no_right(format!("permission denied to grant privileges as role \"{name}\""), detail))
}

/// The memberships of a role.
pub(super) fn grants(s: &mut Session, role: Oid) -> SqlResult<Vec<PgAuthMembers>> {
    let catalog = s.catalog();
    let rows = catalog.list(s, CacheId::Authmemrolemem, &[role.into()])?;
    rows.iter().map(|row| PgAuthMembers::of(row)).collect()
}

/// Locks a role whose members change: one session at a time, so that no two of them make a circle between both.
pub(super) fn lock_members(s: &mut Session, role: Oid) -> SqlResult<()> {
    lock_object(s, ObjectAddress::new(ROLES, role), lock::SHARE_UPDATE_EXCLUSIVE)
}

/// Fails if whoever gives the right to administer a role would have it only through those they give it to.
fn check_circle(s: &mut Session, role: Oid, members: &[Member], by: Oid) -> SqlResult<()> {
    let back = || Err(invalid("ADMIN option cannot be granted back to your own grantor"));
    let mut plan = Plan::new(grants(s, role)?);
    for member in members {
        if member.role == BOOTSTRAP_SUPERUSER {
            return back();
        }
        plan.take_all(member.role)?;
    }
    if plan.administers(by) { Ok(()) } else { back() }
}

/// Makes some roles members of another, or changes how they are: `AddRoleMems`.
pub(super) fn add_members(
    s: &mut Session,
    user: Oid,
    of: Of<'_>,
    members: &[Member],
    by: Oid,
    options: &GrantOptions,
) -> SqlResult<()> {
    let by = grantor(s, user, of.role, by, true)?;
    lock_members(s, of.role)?;
    for member in members {
        let name = &member.name;
        if member.role == DATABASE_OWNER {
            let text = format!("role \"{name}\" cannot be a member of any role");
            return Err(SqlError::unsupported(text));
        }
        if is_member_of_role_nosuper(s, of.role, member.role)? {
            return Err(invalid(format!("role \"{}\" is a member of role \"{name}\"", of.name)));
        }
    }
    if options.admin == Some(true) && by != BOOTSTRAP_SUPERUSER {
        check_circle(s, of.role, members, by)?;
    }
    for member in members {
        let keys = [of.role.into(), member.role.into(), by.into()];
        match s.lookup(CacheId::Authmemrolemem, &keys)? {
            Some(row) => {
                let old = PgAuthMembers::of(&row)?;
                let new = PgAuthMembers {
                    admin_option: options.admin.unwrap_or(old.admin_option),
                    inherit_option: options.inherit.unwrap_or(old.inherit_option),
                    set_option: options.set.unwrap_or(old.set_option),
                    ..old.clone()
                };
                if new == old {
                    let by = role_name(s, by)?;
                    let text = format!(
                        "role \"{}\" has already been granted membership in role \"{}\" by role \"{by}\"",
                        member.name, of.name
                    );
                    let state = states::SUCCESSFUL_COMPLETION;
                    s.notice(SqlError::message(Severity::Notice, state, text));
                    continue;
                }
                save(s, &new)?;
            }
            None => {
                let oid = new_oid::<PgAuthMembers>(s)?;
                let row = PgAuthMembers {
                    oid,
                    roleid: of.role,
                    member: member.role,
                    grantor: by,
                    admin_option: options.admin.unwrap_or(false),
                    inherit_option: match options.inherit {
                        Some(inherit) => inherit,
                        None => form(s, member.role)?.rolinherit,
                    },
                    set_option: options.set.unwrap_or(true),
                };
                add(s, &row)?;
                let of = ObjectAddress::new(PgAuthMembers::CATALOG, oid);
                update_acl(s, of, Oid::INVALID, &[], &[by])?;
            }
        }
        // The next one can be the same.
        increment(s)?;
    }
    Ok(())
}
