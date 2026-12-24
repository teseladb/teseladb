//! Translated from catalog/pg_largeobject.c and of `inv_create` and `inv_drop` of the reference (see NOTICE): the large
//! objects in the catalogs. Their pages are of the store.

use teseladb_rel_core::ids::{pg_largeobject as page, pg_largeobject_metadata as meta};
use teseladb_rel_core::large_object::{LargeObjectUse, LargeObjects};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_SELECT, ACL_UPDATE, ObjectType};

use super::{Deletion, drop_object, record_owner};
use crate::acl::{self, AclResult};
use crate::forms::{Form, PgLargeobjectMetadata};
use crate::object::ObjectAddress;

const LARGE_OBJECTS_ID: Oid = page::LARGE_OBJECT_RELATION_ID;

/// What fills the slot of the session for the functions of the large objects.
pub const LARGE_OBJECTS: LargeObjects = LargeObjects { create, remove, owns, allows };

fn create(s: &mut Session, wanted: Oid) -> SqlResult<Oid> {
    let catalog = s.catalog();
    let oid = if wanted.is_valid() {
        wanted
    } else {
        catalog.new_oid(s, PgLargeobjectMetadata::CATALOG)?
    };
    let owner = s.user;
    let list = acl::user_default(s, ObjectType::ObjectLargeobject, owner, Oid::INVALID)?;
    let row = PgLargeobjectMetadata {
        oid,
        lomowner: owner,
        lomacl: list.as_ref().map(acl::Acl::to_datum).transpose()?,
    };
    catalog.insert(s, PgLargeobjectMetadata::CATALOG, row.row())?;
    let address = ObjectAddress::new(LARGE_OBJECTS_ID, oid);
    acl::record_new(s, address, owner, list.as_ref())?;
    record_owner(s, LARGE_OBJECTS_ID, oid, owner)?;
    Ok(oid)
}

fn remove(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let how = Deletion { cascade: true, ..Deletion::default() };
    drop_object(s, ObjectAddress::new(LARGE_OBJECTS_ID, oid), how)
}

fn owns(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    acl::owner_check(s, LARGE_OBJECTS_ID, oid, s.user)
}

fn allows(s: &mut Session, oid: Oid, what: LargeObjectUse) -> SqlResult<bool> {
    let mode = match what {
        LargeObjectUse::Read => ACL_SELECT,
        LargeObjectUse::Write => ACL_UPDATE,
    };
    Ok(acl::object_check(s, PgLargeobjectMetadata::CATALOG, oid, s.user, mode)? == AclResult::Ok)
}

/// Takes the rows of a large object and of its pages.
pub(super) fn drop_rows(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let catalog = s.catalog();
    let found = catalog.scan(s, PgLargeobjectMetadata::CATALOG, &[(meta::OID, oid.into())])?;
    let Some(row) = found.first() else {
        let text = format!("large object {oid} does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    };
    catalog.delete(s, PgLargeobjectMetadata::CATALOG, row)?;
    for row in catalog.scan(s, LARGE_OBJECTS_ID, &[(page::LOID, oid.into())])? {
        catalog.delete(s, LARGE_OBJECTS_ID, &row)?;
    }
    Ok(())
}
