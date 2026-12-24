//! `CREATE ROLE`, `ALTER ROLE` and `ALTER ROLE … RENAME TO`.

use teseladb_rel_catalog::acl::{
    check_rolespec_name, has_bypassrls_privilege, has_createdb_privilege, has_createrole_privilege,
    has_replication_privilege, is_reserved_name, is_superuser, role_oid,
};
use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::forms::PgAuthid;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterRoleStmt, CreateRoleStmt, RoleSpec, RoleSpecType, RoleStmtType};
use teseladb_sqlwire::rel::password::{PasswordType, password_type};

use super::members::{GrantOptions, Member, Of, add_members, authorize, members_of, self_grant};
use super::options::{Options, kept, list, on};
use super::revoke::remove_members;
use super::{
    RESERVED, ROLES, check_name, form, named, needs_admin, no_right, outer_user, repeated, reserved,
};
use crate::rows::{add, new_oid, save};

/// The attributes whoever gives them has to have.
type Has = fn(&mut Session, Oid) -> SqlResult<bool>;

fn own_attributes(o: &Options<'_>) -> [(Option<bool>, Has, &'static str); 3] {
    [
        (on(o.createdb), has_createdb_privilege, "CREATEDB"),
        (on(o.replication), has_replication_privilege, "REPLICATION"),
        (on(o.bypassrls), has_bypassrls_privilege, "BYPASSRLS"),
    ]
}

fn may_create(s: &mut Session, o: &Options<'_>) -> SqlResult<()> {
    const DENIED: &str = "permission denied to create role";
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    if !has_createrole_privilege(s, user)? {
        return Err(no_right(DENIED, "Only roles with the CREATEROLE attribute may create roles."));
    }
    let needs = |what: &str| {
        no_right(
            DENIED,
            format!(
                "Only roles with the {what} attribute may create roles with the {what} attribute."
            ),
        )
    };
    if on(o.superuser) == Some(true) {
        return Err(needs("SUPERUSER"));
    }
    for (asked, has, what) in own_attributes(o) {
        if asked == Some(true) && !has(s, user)? {
            return Err(needs(what));
        }
    }
    Ok(())
}

/// `CREATE ROLE`, `CREATE USER` and `CREATE GROUP`: `CreateRole`.
pub(crate) fn create_role(s: &mut Session, stmt: &CreateRoleStmt, text: &str) -> SqlResult<()> {
    let name = stmt.role.as_deref().unwrap_or_default();
    check_name(name)?;
    let o = Options::read(s, &stmt.options, text, (true, true))?;
    let limit = o.limit()?;
    may_create(s, &o)?;
    if is_reserved_name(name) {
        return Err(reserved(name));
    }
    if role_oid(s, name, true)?.is_valid() {
        return Err(repeated(name));
    }
    let until = o.until(s)?;
    let password = o.password().map(|p| kept(s, name, p)).transpose()?.flatten();
    let role = new_oid::<PgAuthid>(s)?;
    let row = PgAuthid {
        oid: role,
        rolname: name.to_owned(),
        rolsuper: on(o.superuser).unwrap_or(false),
        rolinherit: on(o.inherit).unwrap_or(true),
        rolcreaterole: on(o.createrole).unwrap_or(false),
        rolcreatedb: on(o.createdb).unwrap_or(false),
        rolcanlogin: on(o.login).unwrap_or(stmt.stmt_type == RoleStmtType::RolestmtUser),
        rolreplication: on(o.replication).unwrap_or(false),
        rolbypassrls: on(o.bypassrls).unwrap_or(false),
        rolconnlimit: limit.unwrap_or(-1),
        rolpassword: password,
        rolvaliduntil: until,
    };
    add(s, &row)?;
    increment(s)?;
    enter(s, &o, role, name)
}

/// Makes the new role a member of those it is asked to be of, and others its members.
fn enter(s: &mut Session, o: &Options<'_>, role: Oid, name: &str) -> SqlResult<()> {
    let (user, none) = (s.user, Oid::INVALID);
    let plain = GrantOptions::default();
    let own = [Member { role, name: name.to_owned() }];
    for of in super::specs(list(o.of))? {
        let of = named(s, Some(of))?;
        authorize(s, of.oid, true)?;
        add_members(s, user, Of { role: of.oid, name: &of.rolname }, &own, none, &plain)?;
    }
    let of = Of { role, name };
    if !is_superuser(s, user)? {
        // Whoever makes a role administers it. As it is given by the first superuser, they cannot take it from themselves.
        let current =
            RoleSpec { roletype: RoleSpecType::RolespecCurrentRole, ..RoleSpec::default() };
        let me = members_of(s, &[current.into()])?;
        let admin = GrantOptions { admin: Some(true), inherit: Some(false), set: Some(false) };
        add_members(s, BOOTSTRAP_SUPERUSER, of, &me, BOOTSTRAP_SUPERUSER, &admin)?;
        if let Some(options) = self_grant(s) {
            add_members(s, user, of, &me, user, &options)?;
        }
    }
    let members = members_of(s, list(o.members))?;
    add_members(s, user, of, &members, none, &plain)?;
    let admins = members_of(s, list(o.admins))?;
    let admin = GrantOptions { admin: Some(true), ..plain };
    add_members(s, user, of, &admins, none, &admin)
}

fn may_alter(s: &mut Session, o: &Options<'_>, role: &PgAuthid) -> SqlResult<()> {
    const DENIED: &str = "permission denied to alter role";
    let user = s.user;
    let superuser = is_superuser(s, user)?;
    if !superuser && role.rolsuper {
        return super::may_change(s, role, "alter");
    }
    let needs = |what: &str| {
        let detail =
            format!("Only roles with the {what} attribute may change the {what} attribute.");
        no_right(DENIED, detail)
    };
    if !superuser && o.superuser.is_some() {
        return Err(needs("SUPERUSER"));
    }
    if !super::administers(s, role.oid)? {
        let others = [
            o.inherit,
            o.createrole,
            o.createdb,
            o.login,
            o.limit,
            o.until,
            o.replication,
            o.bypassrls,
        ];
        if others.iter().any(Option::is_some) {
            return Err(no_right(DENIED, needs_admin(&role.rolname, "alter")));
        }
        // Everyone can change their own password.
        if o.password.is_some() && role.oid != user {
            let detail = "To change another role's password, the current user must have the \
                          CREATEROLE attribute and the ADMIN option on the role.";
            return Err(no_right(DENIED, detail));
        }
    } else if !superuser {
        for (asked, has, what) in own_attributes(o) {
            if asked.is_some() && !has(s, user)? {
                return Err(needs(what));
            }
        }
    }
    // Here a superuser is an administrator too, and a role is not its own.
    if o.members.is_some() && !can_admit(s, role.oid)? {
        let name = &role.rolname;
        let detail =
            format!("Only roles with the ADMIN option on role \"{name}\" may add or drop members.");
        return Err(no_right(DENIED, detail));
    }
    Ok(())
}

/// Whether the user, or a role whose privileges it has, gives the membership of a role: `has_admin_privs_of_role`.
pub(super) fn can_admit(s: &mut Session, role: Oid) -> SqlResult<bool> {
    let user = s.user;
    Ok(is_superuser(s, user)?
        || teseladb_rel_catalog::acl::select_best_admin(s, user, role)?.is_valid())
}

/// `ALTER ROLE`, and `ALTER GROUP … ADD USER` and `DROP USER`: `AlterRole`.
pub(crate) fn alter_role(s: &mut Session, stmt: &AlterRoleStmt, text: &str) -> SqlResult<()> {
    check_rolespec_name(stmt.role.as_deref(), Some(RESERVED))?;
    let o = Options::read(s, &stmt.options, text, (false, stmt.action != 0))?;
    let limit = o.limit()?;
    let old = named(s, stmt.role.as_deref())?;
    may_alter(s, &o, &old)?;
    let until = if o.until.is_some() { o.until(s)? } else { old.rolvaliduntil };
    if on(o.superuser) == Some(false) && old.oid == BOOTSTRAP_SUPERUSER {
        return Err(SqlError::unsupported("permission denied to alter role".to_owned())
            .detail("The bootstrap superuser must have the SUPERUSER attribute."));
    }
    let password = match (o.password, o.password()) {
        (None, _) => old.rolpassword.clone(),
        (_, Some(password)) => kept(s, &old.rolname, password)?,
        (_, None) => None,
    };
    let new = PgAuthid {
        rolsuper: on(o.superuser).unwrap_or(old.rolsuper),
        rolinherit: on(o.inherit).unwrap_or(old.rolinherit),
        rolcreaterole: on(o.createrole).unwrap_or(old.rolcreaterole),
        rolcreatedb: on(o.createdb).unwrap_or(old.rolcreatedb),
        rolcanlogin: on(o.login).unwrap_or(old.rolcanlogin),
        rolreplication: on(o.replication).unwrap_or(old.rolreplication),
        rolbypassrls: on(o.bypassrls).unwrap_or(old.rolbypassrls),
        rolconnlimit: limit.unwrap_or(old.rolconnlimit),
        rolpassword: password,
        rolvaliduntil: until,
        ..old
    };
    save(s, &new)?;
    increment(s)?;
    if o.members.is_none() {
        return Ok(());
    }
    let members = members_of(s, list(o.members))?;
    let (user, none) = (s.user, Oid::INVALID);
    let (of, plain) = (Of { role: new.oid, name: &new.rolname }, GrantOptions::default());
    if stmt.action > 0 {
        add_members(s, user, of, &members, none, &plain)
    } else {
        remove_members(s, of, &members, none, &plain, false)
    }
}

/// `ALTER ROLE … RENAME TO`: `RenameRole`.
pub(crate) fn rename_role(s: &mut Session, old: &str, new: &str) -> SqlResult<ObjectAddress> {
    check_name(new)?;
    let role = role_oid(s, old, false)?;
    let row = form(s, role)?;
    let taken = |who: &str| SqlError::unsupported(format!("{who} user cannot be renamed"));
    if role == s.session_user {
        return Err(taken("session"));
    }
    if role == outer_user(s)? {
        return Err(taken("current"));
    }
    if let Some(name) = [old, new].into_iter().find(|n| is_reserved_name(n)) {
        return Err(reserved(name));
    }
    if s.lookup(CacheId::Authname, &[new.into()])?.is_some() {
        return Err(repeated(new));
    }
    super::may_change(s, &row, "rename")?;
    // The name is part of what is kept of the old kind of passwords.
    let of_name =
        row.rolpassword.as_deref().is_some_and(|kept| password_type(kept) == PasswordType::Md5);
    if of_name {
        s.notice(SqlError::message(
            teseladb_rel_core::Severity::Notice,
            states::SUCCESSFUL_COMPLETION,
            "MD5 password cleared because of role rename",
        ));
    }
    let rolpassword = row.rolpassword.clone().filter(|_| !of_name);
    save(s, &PgAuthid { rolname: new.to_owned(), rolpassword, ..row })?;
    Ok(ObjectAddress::new(ROLES, role))
}
