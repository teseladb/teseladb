//! Translated from catalog/aclchk.c of the reference (see NOTICE): the privileges a new object starts with.

use teseladb_rel_core::ids::pg_default_acl as def;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{DropBehavior, ObjectType};

use super::{Acl, AclChange, acl_default};
use crate::dependency::update_acl;
use crate::object::ObjectAddress;

fn stored(s: &mut Session, role: Oid, schema: Oid, kind: u8) -> SqlResult<Option<Acl>> {
    let keys = [role.into(), schema.into(), Datum::Char(kind)];
    let row = s.lookup(CacheId::Defaclrolenspobj, &keys)?;
    row.as_ref().and_then(|r| r.get(def::DEFACLACL)).map(Acl::from_datum).transpose()
}

/// The list of privileges of a new object of a role in a schema, by what `ALTER DEFAULT PRIVILEGES` said. `None` when it is
/// the one of all objects of its kind, which is not written.
pub fn user_default(
    s: &mut Session,
    kind: ObjectType,
    owner: Oid,
    schema: Oid,
) -> SqlResult<Option<Acl>> {
    let letter = match kind {
        ObjectType::ObjectTable => def::DEFACLOBJ_RELATION,
        ObjectType::ObjectSequence => def::DEFACLOBJ_SEQUENCE,
        ObjectType::ObjectFunction => def::DEFACLOBJ_FUNCTION,
        ObjectType::ObjectType => def::DEFACLOBJ_TYPE,
        ObjectType::ObjectSchema => def::DEFACLOBJ_NAMESPACE,
        ObjectType::ObjectLargeobject => def::DEFACLOBJ_LARGEOBJECT,
        _ => return Ok(None),
    };
    let global = stored(s, owner, Oid::INVALID, letter)?;
    let in_schema = stored(s, owner, schema, letter)?;
    if global.is_none() && in_schema.is_none() {
        return Ok(None);
    }
    let usual = acl_default(kind, owner)?;
    // What a schema gives is added to what the role gives everywhere.
    let mut list = global.unwrap_or_else(|| usual.clone());
    for item in in_schema.map(|a| a.0).unwrap_or_default() {
        list = list.update(s, item, AclChange::Add, owner, DropBehavior::DropRestrict)?;
    }
    let list = list.sorted();
    Ok((list != usual.sorted()).then_some(list))
}

/// Notes that a new object depends on the roles of its list of privileges.
pub fn record_new(
    s: &mut Session,
    of: ObjectAddress,
    owner: Oid,
    list: Option<&Acl>,
) -> SqlResult<()> {
    match list {
        Some(list) => update_acl(s, of, owner, &[], &list.members()),
        None => Ok(()),
    }
}
