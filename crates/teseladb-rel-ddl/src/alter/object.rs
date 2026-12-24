//! Translated from the generic changes of commands/alter.c of the reference (see NOTICE), for the objects whose name, schema
//! and owner are a column each.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{
    Acl, AclResult, check_can_set_role, denied, has_privs_of_role, is_superuser, object_check,
    require,
};
use teseladb_rel_catalog::dependency::{change_owner, change_reference};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::lsyscache::{
    get_am_name, get_database_name, get_namespace_name, get_oid,
};
use teseladb_rel_catalog::namespace::check_set_namespace;
use teseladb_rel_catalog::object::{ObjectAddress, ObjectProperty, property};
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::ids::{pg_largeobject, pg_largeobject_metadata, pg_proc};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, ObjectType};
use teseladb_rel_parse::analyze::func::function_signature;

use super::{relation, types};
use crate::schema::can_create_in;

/// The number and the name of the encoding of every database.
const ENCODING: (i32, &str) = (6, "UTF8");

fn known(catalog: Oid) -> SqlResult<&'static ObjectProperty> {
    property(catalog)
        .ok_or_else(|| SqlError::internal(format!("unsupported object class: {catalog}")))
}

fn row_of(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Rc<Row>> {
    let name = match property(catalog) {
        Some(_) => s.relation(catalog)?.name.clone(),
        None => catalog.to_string(),
    };
    object_row(s, catalog, object)?.ok_or_else(|| {
        let text = format!("cache lookup failed for object {object} of catalog \"{name}\"");
        SqlError::internal(text)
    })
}

/// Fails for an object of another role. `doing` is for what has no owner.
fn check_owner(
    s: &mut Session,
    of: ObjectAddress,
    known: &ObjectProperty,
    row: &Row,
    doing: &str,
) -> SqlResult<()> {
    let Some(column) = known.owner_column() else {
        let what = description(s, of, false)?.unwrap_or_default();
        let text = format!("must be superuser to {doing} {what}");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    };
    let (user, owner) = (s.user, row.oid(column)?);
    if has_privs_of_role(s, user, owner)? {
        return Ok(());
    }
    let name = match known.name_column() {
        Some(column) => row.str(column)?.to_owned(),
        None => of.object.to_string(),
    };
    Err(denied(AclResult::NotOwner, known.kind.unwrap_or_default(), &name))
}

/// Fails if there is another object with this name in this schema.
fn name_is_free(
    s: &mut Session,
    of: &ObjectProperty,
    row: &Row,
    name: &str,
    schema: Oid,
) -> SqlResult<()> {
    let place = get_namespace_name(s, schema)?.unwrap_or_default();
    let taken = |what: String| {
        let text = format!("{what} already exists in schema \"{place}\"");
        SqlError::new(states::DUPLICATE_OBJECT, text)
    };
    match of.catalog {
        PgProc::CATALOG => {
            let args = row.need(pg_proc::PROARGTYPES)?.clone();
            if get_oid(s, CacheId::Procnameargsnsp, &[name.into(), args, schema.into()])?.is_valid()
            {
                let types = PgProc::of(row)?.proargtypes.0;
                let what = format!("function {}", function_signature(s, name, &[], &types)?);
                return Err(SqlError { code: states::DUPLICATE_FUNCTION, ..taken(what) });
            }
        }
        PgCollation::CATALOG => {
            for (encoding, of) in
                [(ENCODING.0, format!(" for encoding \"{}\"", ENCODING.1)), (-1, String::new())]
            {
                let keys: [Datum; 3] = [name.into(), encoding.into(), schema.into()];
                if get_oid(s, CacheId::Collnameencnsp, &keys)?.is_valid() {
                    return Err(taken(format!("collation \"{name}\"{of}")));
                }
            }
        }
        PgOpclass::CATALOG | PgOpfamily::CATALOG => {
            let (method, cache, noun) = if of.catalog == PgOpclass::CATALOG {
                (PgOpclass::of(row)?.opcmethod, CacheId::Claamnamensp, "operator class")
            } else {
                (PgOpfamily::of(row)?.opfmethod, CacheId::Opfamilyamnamensp, "operator family")
            };
            if get_oid(s, cache, &[method.into(), name.into(), schema.into()])?.is_valid() {
                let method = get_am_name(s, method)?.unwrap_or_default();
                return Err(taken(format!("{noun} \"{name}\" for access method \"{method}\"")));
            }
        }
        PgSubscription::CATALOG => {
            let keys = [s.database.into(), name.into()];
            if get_oid(s, CacheId::Subscriptionname, &keys)?.is_valid() {
                return Err(exists(of, name)?);
            }
        }
        _ => {
            let Some(cache) = of.name_cache else { return Ok(()) };
            if of.namespace_column().is_some() {
                if get_oid(s, cache, &[name.into(), schema.into()])?.is_valid() {
                    return Err(taken(format!("{} \"{name}\"", noun(of)?)));
                }
            } else if get_oid(s, cache, &[name.into()])?.is_valid() {
                return Err(exists(of, name)?);
            }
        }
    }
    Ok(())
}

/// What the messages of a repeated name call the objects of a catalog.
fn noun(of: &ObjectProperty) -> SqlResult<&'static str> {
    Ok(match of.catalog {
        PgStatisticExt::CATALOG => "statistics object",
        PgForeignServer::CATALOG => "server",
        PgEventTrigger::CATALOG
        | PgForeignDataWrapper::CATALOG
        | PgLanguage::CATALOG
        | PgPublication::CATALOG
        | PgSubscription::CATALOG
        | PgConversion::CATALOG
        | PgTsParser::CATALOG
        | PgTsDict::CATALOG
        | PgTsTemplate::CATALOG
        | PgTsConfig::CATALOG => of.name,
        other => return Err(SqlError::internal(format!("unsupported object class: {other}"))),
    })
}

fn exists(of: &ObjectProperty, name: &str) -> SqlResult<SqlError> {
    let text = format!("{} \"{name}\" already exists", noun(of)?);
    Ok(SqlError::new(states::DUPLICATE_OBJECT, text))
}

/// Gives an object another name: `AlterObjectRename_internal`.
pub(super) fn rename(s: &mut Session, of: ObjectAddress, new: &str) -> SqlResult<()> {
    let known = known(of.catalog)?;
    let row = row_of(s, of.catalog, of.object)?;
    let column = known
        .name_column()
        .ok_or_else(|| SqlError::internal(format!("unsupported object class: {}", of.catalog)))?;
    let schema = known.namespace_column().map(|c| row.oid(c)).transpose()?.unwrap_or_default();
    let user = s.user;
    if !is_superuser(s, user)? {
        check_owner(s, of, known, &row, "rename")?;
        if schema.is_valid() {
            can_create_in(s, schema)?;
        }
        if of.catalog == PgSubscription::CATALOG {
            let database = s.database;
            let result = object_check(s, DATABASE_RELATION_ID, database, user, ACL_CREATE)?;
            let name = get_database_name(s, database)?.unwrap_or_default();
            require(result, ObjectType::ObjectDatabase, &name)?;
            if !PgSubscription::of(&row)?.subpasswordrequired {
                let text = "password_required=false is superuser-only";
                return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).hint(
                    "Subscriptions with the password_required option set to false may only be created or modified by the superuser.",
                ));
            }
        }
    }
    name_is_free(s, known, &row, new, schema)?;
    let catalog = s.catalog();
    catalog.update(s, of.catalog, row.with(column, Some(new.into())))
}

/// Takes an object to another schema: `AlterObjectNamespace_internal`. It gives the old one.
pub(super) fn set_schema(s: &mut Session, of: ObjectAddress, to: Oid) -> SqlResult<Oid> {
    let known = known(of.catalog)?;
    let row = row_of(s, of.catalog, of.object)?;
    let (Some(name), Some(column)) = (known.name_column(), known.namespace_column()) else {
        return Err(SqlError::internal(format!("unsupported object class: {}", of.catalog)));
    };
    let from = row.oid(column)?;
    if from == to {
        return Ok(from);
    }
    check_set_namespace(s, from, to)?;
    let user = s.user;
    if !is_superuser(s, user)? {
        check_owner(s, of, known, &row, "set schema of")?;
        can_create_in(s, to)?;
    }
    let name = row.str(name)?.to_owned();
    name_is_free(s, known, &row, &name, to)?;
    let catalog = s.catalog();
    catalog.update(s, of.catalog, row.with(column, Some(to.into())))?;
    if change_reference(s, of, PgNamespace::CATALOG, from, to)? != 1 {
        let text = format!("could not change schema dependency for object {}", of.object);
        return Err(SqlError::internal(text));
    }
    Ok(from)
}

/// Takes a member of an extension to another schema: `AlterObjectNamespace_oid`. It gives the old one, or 0 for what has
/// none or goes with another object.
pub fn move_object(
    s: &mut Session,
    of: ObjectAddress,
    to: Oid,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<Oid> {
    match of.catalog {
        PgClass::CATALOG => {
            let old = crate::rows::class(s, of.object)?.relnamespace;
            relation::move_relation(s, of.object, to, moved)?;
            Ok(old)
        }
        PgType::CATALOG => types::move_named(s, of.object, to, true, moved),
        PgProc::CATALOG
        | PgCollation::CATALOG
        | PgConversion::CATALOG
        | PgOperator::CATALOG
        | PgOpclass::CATALOG
        | PgOpfamily::CATALOG
        | PgStatisticExt::CATALOG
        | PgTsParser::CATALOG
        | PgTsDict::CATALOG
        | PgTsTemplate::CATALOG
        | PgTsConfig::CATALOG => set_schema(s, of, to),
        _ => Ok(Oid::INVALID),
    }
}

/// Gives an object to another role: `AlterObjectOwner_internal`.
pub fn set_owner(s: &mut Session, of: ObjectAddress, to: Oid) -> SqlResult<()> {
    // The rows of a large object are its data: its owner is in another catalog.
    let catalog = if of.catalog == pg_largeobject::LARGE_OBJECT_RELATION_ID {
        pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID
    } else {
        of.catalog
    };
    let known = known(catalog)?;
    let row = row_of(s, catalog, of.object)?;
    let column = known
        .owner_column()
        .ok_or_else(|| SqlError::internal(format!("unsupported object class: {catalog}")))?;
    let old = row.oid(column)?;
    if old == to {
        return Ok(());
    }
    let user = s.user;
    if !is_superuser(s, user)? {
        check_owner(s, of, known, &row, "")?;
        check_can_set_role(s, user, to)?;
        if let Some(schema) = known.namespace_column() {
            let schema = row.oid(schema)?;
            let result = object_check(s, PgNamespace::CATALOG, schema, to, ACL_CREATE)?;
            let name = get_namespace_name(s, schema)?.unwrap_or_default();
            require(result, ObjectType::ObjectSchema, &name)?;
        }
    }
    let mut new = row.with(column, Some(to.into()));
    if let Some(column) = known.acl_column()
        && let Some(list) = row.get(column)
    {
        let list = Acl::from_datum(list)?.with_owner(old, to).to_datum()?;
        new = new.with(column, Some(list));
    }
    let service = s.catalog();
    service.update(s, catalog, new)?;
    change_owner(s, of.catalog, of.object, to)
}
