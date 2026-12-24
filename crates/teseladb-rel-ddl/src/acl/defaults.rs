//! Translated from `ALTER DEFAULT PRIVILEGES` of catalog/aclchk.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{Acl, acl_default, has_privs_of_role, rolespec_oid};
use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, drop_object, record, record_owner, update_acl,
};
use teseladb_rel_catalog::forms::{Form, PgDefaultAcl, PgNamespace};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::namespace::get_namespace_oid;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_default_acl as d;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::event_trigger::collect_default_privileges;
use teseladb_rel_nodes::{AlterDefaultPrivilegesStmt, DefElem, Node, ObjectType};

use super::{Change, invalid, rights};
use crate::define;
use crate::rows::{add, forms, new_oid, save};

/// `ALTER DEFAULT PRIVILEGES`.
pub fn alter_default_privileges(
    s: &mut Session,
    stmt: &AlterDefaultPrivilegesStmt,
    text: &str,
) -> SqlResult<()> {
    let (mut schemas, mut roles) = (None, None);
    for option in define::options(&stmt.options)? {
        match define::name(option) {
            "schemas" => define::once(&mut schemas, option, text)?,
            "roles" => define::once(&mut roles, option, text)?,
            other => {
                let text = format!("option \"{other}\" not recognized");
                return Err(SqlError::internal(text));
            }
        }
    }
    let action = stmt.action.as_deref();
    let action = action.ok_or_else(|| SqlError::internal("a command is empty"))?;
    let accepts = rights(action.objtype)?.0;
    let of_columns = Some("default privileges cannot be set for columns");
    let change = Change::of(s, action, accepts, of_columns)?;
    let schemas = list(schemas)?;
    if roles.is_none() {
        let user = s.user;
        in_schemas(s, &change, user, schemas)?;
    }
    for role in list(roles)? {
        let Node::RoleSpec(role) = role else {
            return Err(SqlError::internal("a role is not one"));
        };
        let (role, user) = (rolespec_oid(s, role, false)?, s.user);
        if !has_privs_of_role(s, user, role)? {
            let text = "permission denied to change default privileges";
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
        }
        in_schemas(s, &change, role, schemas)?;
    }
    collect_default_privileges(s, stmt)
}

/// Takes from a role what a row gives it of the objects others will make.
pub(super) fn remove_role(s: &mut Session, role: Oid, object: Oid) -> SqlResult<()> {
    let found: Option<PgDefaultAcl> = forms(s, &[(d::OID, object.into())])?.pop();
    let row = found.ok_or_else(|| {
        SqlError::internal(format!("could not find tuple for default ACL {object}"))
    })?;
    let kind = match row.defaclobjtype {
        d::DEFACLOBJ_RELATION => ObjectType::ObjectTable,
        d::DEFACLOBJ_SEQUENCE => ObjectType::ObjectSequence,
        d::DEFACLOBJ_FUNCTION => ObjectType::ObjectFunction,
        d::DEFACLOBJ_TYPE => ObjectType::ObjectType,
        d::DEFACLOBJ_NAMESPACE => ObjectType::ObjectSchema,
        d::DEFACLOBJ_LARGEOBJECT => ObjectType::ObjectLargeobject,
        other => {
            return Err(SqlError::internal(format!("unexpected default ACL type: {other}")));
        }
    };
    set(s, &Change::take_all(kind, role), row.defaclrole, row.defaclnamespace)
}

fn list(option: Option<&DefElem>) -> SqlResult<&[Node]> {
    match option.map(|o| &o.arg) {
        None => Ok(&[]),
        Some(Some(Node::List(list))) => Ok(list),
        Some(_) => Err(SqlError::internal("a list is not one")),
    }
}

fn in_schemas(s: &mut Session, change: &Change<'_>, role: Oid, names: &[Node]) -> SqlResult<()> {
    if names.is_empty() {
        return set(s, change, role, Oid::INVALID);
    }
    for name in names {
        let schema = get_namespace_oid(s, name.as_string().unwrap_or_default(), false)?;
        set(s, change, role, schema)?;
    }
    Ok(())
}

/// The privileges of the objects a role will make in a schema, or in any: `SetDefaultACL`.
fn set(s: &mut Session, change: &Change<'_>, role: Oid, schema: Oid) -> SqlResult<()> {
    let outside = |what: &str| {
        let text = format!("cannot use IN SCHEMA clause when using GRANT/REVOKE ON {what}");
        Err(invalid(text))
    };
    let letter = match change.kind {
        ObjectType::ObjectTable => d::DEFACLOBJ_RELATION,
        ObjectType::ObjectSequence => d::DEFACLOBJ_SEQUENCE,
        ObjectType::ObjectFunction => d::DEFACLOBJ_FUNCTION,
        ObjectType::ObjectType => d::DEFACLOBJ_TYPE,
        ObjectType::ObjectSchema if schema.is_valid() => return outside("SCHEMAS"),
        ObjectType::ObjectSchema => d::DEFACLOBJ_NAMESPACE,
        ObjectType::ObjectLargeobject if schema.is_valid() => return outside("LARGE OBJECTS"),
        ObjectType::ObjectLargeobject => d::DEFACLOBJ_LARGEOBJECT,
        other => {
            let text = format!("unrecognized object type: {}", other as i32);
            return Err(SqlError::internal(text));
        }
    };
    // Those of a schema are added to those of the role, so they start with none.
    let usual = if schema.is_valid() { Acl::default() } else { acl_default(change.kind, role)? };
    let keys = [role.into(), schema.into(), Datum::Char(letter)];
    let form = s.lookup(CacheId::Defaclrolenspobj, &keys)?;
    let form = form.map(|row| PgDefaultAcl::of(&row)).transpose()?;
    let kept = form.as_ref().and_then(|f| f.defaclacl.as_ref());
    let kept = kept.map(Acl::from_datum).transpose()?;
    let members = kept.as_ref().map(Acl::members).unwrap_or_default();
    let old = kept.unwrap_or_else(|| usual.clone());
    let asked = change.privileges.map_or_else(|| rights(change.kind).map(|r| r.0), Ok)?;
    let new = change.merge(s, &old, asked, role, role)?.sorted();
    let of = |oid| ObjectAddress::new(PgDefaultAcl::CATALOG, oid);
    if new == usual.sorted() {
        if let Some(form) = form {
            drop_object(s, of(form.oid), Deletion::default())?;
        }
        return increment(s);
    }
    let list = Some(new.to_datum()?);
    let oid = match form {
        Some(form) => {
            save(s, &PgDefaultAcl { defaclacl: list, ..form.clone() })?;
            form.oid
        }
        None => {
            let oid = new_oid::<PgDefaultAcl>(s)?;
            let form = PgDefaultAcl {
                oid,
                defaclrole: role,
                defaclnamespace: schema,
                defaclobjtype: letter,
                defaclacl: list,
            };
            add(s, &form)?;
            record_owner(s, PgDefaultAcl::CATALOG, oid, role)?;
            if schema.is_valid() {
                let schema = ObjectAddress::new(PgNamespace::CATALOG, schema);
                record(s, of(oid), schema, DependencyType::Auto)?;
            }
            oid
        }
    };
    update_acl(s, of(oid), role, &members, &new.members())?;
    increment(s)
}
