//! `DROP OWNED` and `REASSIGN OWNED`, with `shdepDropOwned` and `shdepReassignOwned` of catalog/pg_shdepend.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::acl::{
    check_can_set_role, has_createdb_privilege, has_privs_of_role, role_name, rolespec_oid,
};
use teseladb_rel_catalog::dependency::{
    Deletion, SharedType, drop_objects, is_pinned, lock_to_drop, shared_rows_on, unlock_to_drop,
};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::{lock_object, unlock_object};
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_largeobject;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::{event_trigger, policy};
use teseladb_rel_nodes::{DropBehavior, DropOwnedStmt, Node, ReassignOwnedStmt};

use super::{ROLES, no_right, oids};
use crate::acl;
use crate::alter::{set_owner, types};
use crate::alter_table::give_relation;
use crate::foreign::{change_server_owner, change_wrapper_owner};
use crate::rows::type_row;
use crate::schema::change_schema_owner;

/// The roles of a statement, all of them with their privileges for the user.
fn roles(s: &mut Session, list: &[Node], verb: &str) -> SqlResult<Vec<Oid>> {
    let (roles, user) = (oids(s, list)?, s.user);
    for role in &roles {
        if !has_privs_of_role(s, user, *role)? {
            let name = role_name(s, *role)?;
            let detail = format!(
                "Only roles with privileges of role \"{name}\" may {verb} objects owned by it."
            );
            return Err(no_right(format!("permission denied to {verb} objects"), detail));
        }
    }
    Ok(roles)
}

/// What depends on a role in this database, and in the whole cluster. `cannot` starts the error of one the system needs.
fn dependents(
    s: &mut Session,
    role: Oid,
    cannot: &str,
) -> SqlResult<Vec<(ObjectAddress, SharedType)>> {
    if is_pinned(ROLES, role) {
        let what = description(s, ObjectAddress::new(ROLES, role), false)?.unwrap_or_default();
        let text = format!(
            "cannot {cannot} objects owned by {what} because they are required by the database \
             system"
        );
        return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text));
    }
    let mut out = Vec::new();
    for row in shared_rows_on(s, ROLES, role)? {
        if row.dbid.is_valid() && row.dbid != s.database {
            continue;
        }
        let of = ObjectAddress { catalog: row.classid, object: row.objid, sub: row.objsubid };
        let how = SharedType::of(row.deptype).ok_or_else(|| {
            SqlError::internal(format!("unrecognized dependency type: {}", row.deptype))
        })?;
        out.push((of, how));
    }
    Ok(out)
}

/// Whether an object still depends on a role.
fn depends(s: &mut Session, role: Oid, of: ObjectAddress, how: SharedType) -> SqlResult<bool> {
    Ok(shared_rows_on(s, ROLES, role)?.iter().any(|row| {
        (row.classid, row.objid, row.objsubid) == (of.catalog, of.object, of.sub)
            && SharedType::of(row.deptype) == Some(how)
    }))
}

/// Locks an object that is to go. False if it no longer depends on the role: another transaction dropped or changed it.
fn lock_owned(s: &mut Session, role: Oid, of: ObjectAddress, how: SharedType) -> SqlResult<bool> {
    lock_to_drop(s, of, Deletion::default())?;
    let is_there = depends(s, role, of, how)?;
    if !is_there {
        unlock_to_drop(s, of);
    }
    Ok(is_there)
}

/// Locks a tablespace before its row changes, as who removes it does: the other way round they would wait for each other.
/// False if it no longer depends on the role. It is true for any other object, which needs no lock here.
fn lock_tablespace(
    s: &mut Session,
    role: Oid,
    of: ObjectAddress,
    how: SharedType,
) -> SqlResult<bool> {
    if of.catalog != PgTablespace::CATALOG {
        return Ok(true);
    }
    lock_object(s, of, lock::ACCESS_SHARE)?;
    let is_there = depends(s, role, of, how)?;
    if !is_there {
        unlock_object(s, of, lock::ACCESS_SHARE);
    }
    Ok(is_there)
}

/// `DROP OWNED`: what the roles own goes, and also the privileges they were given.
pub(crate) fn drop_owned(s: &mut Session, stmt: &DropOwnedStmt) -> SqlResult<()> {
    let mut gone = Vec::new();
    for role in roles(s, &stmt.roles, "drop")? {
        for (of, how) in dependents(s, role, "drop")? {
            // A membership is a row of its own, not a list of privileges.
            let membership = of.catalog == PgAuthMembers::CATALOG;
            match how {
                SharedType::Policy => {
                    if !policy::remove_role(s, role, of.object)? && lock_owned(s, role, of, how)? {
                        gone.push(of);
                    }
                }
                SharedType::Acl if !membership => {
                    if lock_tablespace(s, role, of, how)? {
                        acl::remove_role(s, role, of.catalog, of.object)?;
                    }
                }
                SharedType::Acl | SharedType::Owner => {
                    let is_local = !teseladb_rel_catalog::dependency::is_shared(of.catalog);
                    if (membership || is_local) && lock_owned(s, role, of, how)? {
                        gone.push(of);
                    }
                }
                SharedType::InitialAcl => acl::initial::remove_role(s, role, of)?,
                SharedType::Tablespace => {}
            }
        }
    }
    // The last ones made go first.
    gone.sort_by_key(|of| (std::cmp::Reverse(of.object), of.catalog, of.sub as u32));
    gone.dedup();
    let cascade = stmt.behavior == DropBehavior::DropCascade;
    drop_objects(s, &gone, Deletion { cascade, ..Deletion::default() })
}

/// `REASSIGN OWNED`: what the roles own is of another. Their privileges stay as they are.
pub(crate) fn reassign_owned(s: &mut Session, stmt: &ReassignOwnedStmt) -> SqlResult<()> {
    let roles = roles(s, &stmt.roles, "reassign")?;
    let to = stmt.newrole.as_deref();
    let to = to.ok_or_else(|| SqlError::internal("a statement names no role"))?;
    let (to, user) = (rolespec_oid(s, to, false)?, s.user);
    check_can_set_role(s, user, to)?;
    for role in roles {
        for (of, how) in dependents(s, role, "reassign ownership of")? {
            match how {
                SharedType::Owner => {
                    if lock_tablespace(s, role, of, how)? {
                        give(s, of, role, to)?;
                    }
                }
                SharedType::InitialAcl => acl::initial::replace_role(s, role, to, of)?,
                SharedType::Acl | SharedType::Policy | SharedType::Tablespace => {}
            }
            increment(s)?;
        }
    }
    Ok(())
}

/// Gives an object of a role to another: `shdepReassignOwned_Owner`.
fn give(s: &mut Session, of: ObjectAddress, from: Oid, to: Oid) -> SqlResult<()> {
    let (object, user) = (of.object, s.user);
    match of.catalog {
        PgDatabase::CATALOG => {
            if from != to && !has_createdb_privilege(s, user)? {
                let text = "permission denied to change owner of database";
                return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
            }
            set_owner(s, of, to)
        }
        PgType::CATALOG => {
            let form = type_row(s, object)?;
            types::give(s, &form, to)
        }
        PgNamespace::CATALOG => change_schema_owner(s, object, to),
        // The indexes and the sequences of a table can come before it.
        PgClass::CATALOG => give_relation(s, object, to, true, lock::ACCESS_EXCLUSIVE),
        // These are for `DROP OWNED`.
        PgDefaultAcl::CATALOG | PgUserMapping::CATALOG => Ok(()),
        PgForeignServer::CATALOG => change_server_owner(s, object, to),
        PgForeignDataWrapper::CATALOG => change_wrapper_owner(s, object, to),
        PgEventTrigger::CATALOG => event_trigger::change_owner(s, object, to),
        PgPublication::CATALOG => crate::publication::set_owner(s, object, to),
        PgCollation::CATALOG
        | PgConversion::CATALOG
        | PgOperator::CATALOG
        | PgProc::CATALOG
        | PgLanguage::CATALOG
        | pg_largeobject::LARGE_OBJECT_RELATION_ID
        | PgOpfamily::CATALOG
        | PgOpclass::CATALOG
        | PgExtension::CATALOG
        | PgStatisticExt::CATALOG
        | PgTablespace::CATALOG
        | PgTsConfig::CATALOG
        | PgTsDict::CATALOG => set_owner(s, of, to),
        other => Err(SqlError::internal(format!("unexpected classid {other}"))),
    }
}
