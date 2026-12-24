//! Translated from the initial privileges of catalog/aclchk.c of the reference (see NOTICE): those an object of an extension
//! had when it was made, or of a new cluster.

use teseladb_rel_catalog::acl::Acl;
use teseladb_rel_catalog::dependency::{CurrentExtension, update_initial_acl};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgInitPrivs};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::{ObjectAddress, property};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_COMPOSITE_TYPE, RELKIND_INDEX, RELKIND_PARTITIONED_INDEX, RELKIND_SEQUENCE,
};
use teseladb_rel_core::ids::{
    pg_attribute, pg_init_privs as p, pg_largeobject, pg_largeobject_metadata,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{DropBehavior, ObjectType};

use super::Change;
use crate::rows::{add, class, erase, forms, save};

/// `INITPRIVS_EXTENSION`: the privileges come with an extension.
const OF_EXTENSION: u8 = b'e';

/// Notes a list of privileges as the initial one of an object, or of a column, when the script of an extension gives it:
/// `recordExtensionInitPriv`.
pub fn record(s: &mut Session, of: ObjectAddress, list: Option<&Acl>) -> SqlResult<()> {
    match s.slot::<CurrentExtension>().0 {
        Some(_) => write(s, of, list),
        None => Ok(()),
    }
}

fn write(s: &mut Session, of: ObjectAddress, list: Option<&Acl>) -> SqlResult<()> {
    let list = list.filter(|l| !l.0.is_empty());
    let new = list.map(Acl::members).unwrap_or_default();
    let filter = [
        (p::OBJOID, of.object.into()),
        (p::CLASSOID, of.catalog.into()),
        (p::OBJSUBID, of.sub.into()),
    ];
    let value = list.map(Acl::to_datum).transpose()?;
    match (forms::<PgInitPrivs>(s, &filter)?.pop(), value) {
        (Some(form), value) => {
            let old = form.initprivs.as_ref().map(Acl::from_datum).transpose()?;
            let old = old.as_ref().map(Acl::members).unwrap_or_default();
            update_initial_acl(s, of, &old, &new)?;
            if value.is_some() {
                save(s, &PgInitPrivs { initprivs: value, ..form })?;
            } else {
                erase(s, PgInitPrivs::CATALOG, &filter)?;
            }
        }
        (None, Some(value)) => {
            let form = PgInitPrivs {
                objoid: of.object,
                classoid: of.catalog,
                objsubid: of.sub,
                privtype: OF_EXTENSION,
                initprivs: Some(value),
            };
            add(s, &form)?;
            update_initial_acl(s, of, &[], &new)?;
        }
        (None, None) => {}
    }
    increment(s)
}

/// The initial privileges of an object, if any is noted.
fn noted(s: &mut Session, of: ObjectAddress) -> SqlResult<Option<Acl>> {
    let filter = [
        (p::OBJOID, of.object.into()),
        (p::CLASSOID, of.catalog.into()),
        (p::OBJSUBID, of.sub.into()),
    ];
    let form = forms::<PgInitPrivs>(s, &filter)?.pop();
    form.and_then(|f| f.initprivs).as_ref().map(Acl::from_datum).transpose()
}

/// Writes a role in the place of another: `ReplaceRoleInInitPriv`.
pub(crate) fn replace_role(
    s: &mut Session,
    from: Oid,
    to: Oid,
    of: ObjectAddress,
) -> SqlResult<()> {
    match noted(s, of)? {
        Some(list) => write(s, of, Some(&list.with_owner(from, to))),
        None => Ok(()),
    }
}

/// Takes a role out: `RemoveRoleFromInitPriv`.
pub(crate) fn remove_role(s: &mut Session, role: Oid, of: ObjectAddress) -> SqlResult<()> {
    let Some(list) = noted(s, of)? else { return Ok(()) };
    let catalog = rows_catalog(of.catalog);
    let missing = || SqlError::internal(format!("cache lookup failed for object {}", of.object));
    let row = object_row(s, catalog, of.object)?.ok_or_else(missing)?;
    let owner = property(catalog).and_then(|p| p.owner_column()).ok_or_else(missing)?;
    let owner = row.oid(owner)?;
    let kind = ObjectType::ObjectTable;
    let change = Change { behavior: DropBehavior::DropRestrict, ..Change::take_all(kind, role) };
    let new = change.merge(s, &list, u64::from(u32::MAX), owner, owner)?;
    write(s, of, Some(&new))
}

/// The rows of a large object are its data: what is known of it is in another catalog.
fn rows_catalog(catalog: Oid) -> Oid {
    if catalog == pg_largeobject::LARGE_OBJECT_RELATION_ID {
        pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID
    } else {
        catalog
    }
}

/// The columns of a relation that can have privileges; none when the relation has none itself.
fn columns(s: &mut Session, relation: Oid) -> SqlResult<Option<Vec<PgAttribute>>> {
    let kind = class(s, relation)?.relkind;
    if matches!(kind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX | RELKIND_COMPOSITE_TYPE) {
        return Ok(None);
    }
    if kind == RELKIND_SEQUENCE {
        return Ok(Some(Vec::new()));
    }
    let mut out = forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, relation.into())])?;
    out.retain(|c| c.attnum > 0);
    out.sort_by_key(|c| c.attnum);
    Ok(Some(out))
}

/// Notes the privileges of an object that enters an extension: `recordExtObjInitPriv`.
pub(crate) fn enter(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    if of.catalog == PgClass::CATALOG {
        let Some(columns) = columns(s, of.object)? else { return Ok(()) };
        for column in columns.iter().filter(|c| !c.attisdropped) {
            if let Some(list) = &column.attacl {
                let list = Acl::from_datum(list)?;
                write(s, ObjectAddress::column(of.object, column.attnum), Some(&list))?;
            }
        }
    }
    let catalog = rows_catalog(of.catalog);
    let Some(column) = property(catalog).and_then(|p| p.acl_column()) else { return Ok(()) };
    let row = object_row(s, catalog, of.object)?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for object {}", of.object))
    })?;
    match row.get(column) {
        Some(list) => write(s, of, Some(&Acl::from_datum(list)?)),
        None => Ok(()),
    }
}

/// Forgets those of an object that leaves its extension: `removeExtObjInitPriv`.
pub(crate) fn leave(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    if of.catalog == PgClass::CATALOG {
        let Some(columns) = columns(s, of.object)? else { return Ok(()) };
        for column in columns {
            write(s, ObjectAddress::column(of.object, column.attnum), None)?;
        }
    }
    write(s, of, None)
}
