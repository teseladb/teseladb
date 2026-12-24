//! Translated from check_object_ownership and get_object_namespace of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_constraint::CONSTRAINT_RELATION_ID;
use teseladb_rel_core::ids::pg_type::TYPE_RELATION_ID;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, ObjectType};

use super::address::{list, malformed, text, type_name, type_oid, with_args};
use super::{Found, property};
use crate::acl::{
    AclResult, denied, denied_type, has_createrole_privilege, is_admin_of_role, is_superuser,
    owner_check, role_name_opt,
};
use crate::forms::{Form, PgConstraint};
use crate::lsyscache::{format_type_be, get_rel_name};
use crate::namespace::name_list_to_string;
use crate::syscache::object_row;

fn no_privilege(text: String) -> SqlError {
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
}

fn own_type(s: &mut Session, role: Oid, type_oid: Oid) -> SqlResult<()> {
    if owner_check(s, TYPE_RELATION_ID, type_oid, role)? {
        return Ok(());
    }
    Err(denied_type(s, AclResult::NotOwner, type_oid)?)
}

/// Fails unless a role can do to an object what only its owner can. `object` is how the command names it.
pub fn check_ownership(
    s: &mut Session,
    role: Oid,
    kind: ObjectType,
    found: Found,
    object: &Node,
) -> SqlResult<()> {
    use ObjectType as K;
    let address = found.address;
    let name = match kind {
        K::ObjectIndex
        | K::ObjectSequence
        | K::ObjectTable
        | K::ObjectView
        | K::ObjectMatview
        | K::ObjectForeignTable
        | K::ObjectColumn
        | K::ObjectRule
        | K::ObjectTrigger
        | K::ObjectPolicy
        | K::ObjectTabconstraint => {
            let relations = teseladb_rel_core::ids::pg_class::RELATION_RELATION_ID;
            if owner_check(s, relations, found.relation, role)? {
                return Ok(());
            }
            let name = get_rel_name(s, found.relation)?.unwrap_or_default();
            return Err(denied(AclResult::NotOwner, kind, &name));
        }
        K::ObjectType | K::ObjectDomain | K::ObjectAttribute => {
            return own_type(s, role, address.object);
        }
        K::ObjectDomconstraint => {
            let row = object_row(s, CONSTRAINT_RELATION_ID, address.object)?.ok_or_else(|| {
                SqlError::internal(format!("constraint with OID {} does not exist", address.object))
            })?;
            return own_type(s, role, PgConstraint::of(&row)?.contypid);
        }
        K::ObjectCast => {
            let names = list(kind, object)?;
            let from = type_oid(s, type_name(kind, names.first())?, false)?;
            let to = type_oid(s, type_name(kind, names.get(1))?, false)?;
            if owner_check(s, TYPE_RELATION_ID, from, role)?
                || owner_check(s, TYPE_RELATION_ID, to, role)?
            {
                return Ok(());
            }
            let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
            return Err(no_privilege(format!("must be owner of type {from} or type {to}")));
        }
        K::ObjectTransform => {
            let names = list(kind, object)?;
            let of = type_oid(s, type_name(kind, names.first())?, false)?;
            return own_type(s, role, of);
        }
        K::ObjectRole => return own_role(s, role, address.object),
        K::ObjectTsparser | K::ObjectTstemplate | K::ObjectAccessMethod | K::ObjectParameterAcl => {
            if is_superuser(s, role)? {
                return Ok(());
            }
            return Err(no_privilege("must be superuser".to_owned()));
        }
        K::ObjectLargeobject => {
            if s.guc.on("lo_compat_privileges", false)
                || owner_check(s, address.catalog, address.object, role)?
            {
                return Ok(());
            }
            let text = format!("must be owner of large object {}", address.object);
            return Err(no_privilege(text));
        }
        K::ObjectAggregate
        | K::ObjectFunction
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectOperator => name_list_to_string(&with_args(kind, object)?.objname),
        K::ObjectDatabase
        | K::ObjectEventTrigger
        | K::ObjectExtension
        | K::ObjectFdw
        | K::ObjectForeignServer
        | K::ObjectLanguage
        | K::ObjectPublication
        | K::ObjectSchema
        | K::ObjectSubscription
        | K::ObjectTablespace => text(kind, Some(object))?.to_owned(),
        K::ObjectCollation
        | K::ObjectConversion
        | K::ObjectOpclass
        | K::ObjectOpfamily
        | K::ObjectStatisticExt
        | K::ObjectTsdictionary
        | K::ObjectTsconfiguration => name_list_to_string(list(kind, object)?),
        K::ObjectAmop
        | K::ObjectAmproc
        | K::ObjectDefault
        | K::ObjectDefacl
        | K::ObjectPublicationExcludedRel
        | K::ObjectPublicationNamespace
        | K::ObjectPublicationRel
        | K::ObjectUserMapping => return Err(malformed(kind)),
    };
    if owner_check(s, address.catalog, address.object, role)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, kind, &name))
}

/// Who can do that to a role: a superuser to another, and one with `CREATEROLE` to those it is an admin of.
fn own_role(s: &mut Session, role: Oid, of: Oid) -> SqlResult<()> {
    let needs = |what: &str| {
        let detail = format!("The current user must have the {what}.");
        Err(no_privilege("permission denied".to_owned()).detail(detail))
    };
    if is_superuser(s, of)? {
        return if is_superuser(s, role)? { Ok(()) } else { needs("SUPERUSER attribute") };
    }
    if !has_createrole_privilege(s, role)? {
        return needs("CREATEROLE attribute");
    }
    if !is_admin_of_role(s, role, of)? {
        let name = role_name_opt(s, of)?.unwrap_or_default();
        return needs(&format!("ADMIN option on role \"{name}\""));
    }
    Ok(())
}

/// The schema of an object, or 0 for a kind that has none.
pub fn object_namespace(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Oid> {
    let Some(column) = property(catalog).and_then(|p| p.namespace_column()) else {
        return Ok(Oid::INVALID);
    };
    let row = object_row(s, catalog, object)?;
    let row = row.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for cache {catalog} oid {object}"))
    })?;
    row.oid(column)
}

/// The cache of the relations, by their identifier: whether a relation is there.
pub fn relation_exists(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    Ok(s.lookup(CacheId::Reloid, &[relation.into()])?.is_some())
}
