//! Whether a role may do something with an object, and the errors when it may not.

use teseladb_rel_core::ids::{
    pg_attribute as att, pg_authid, pg_class, pg_database, pg_largeobject, pg_largeobject_metadata,
    pg_namespace, pg_parameter_acl, pg_type,
};
use teseladb_rel_core::{CacheId, Oid, Row, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::*;

use super::{ALL_SCHEMA, Acl, acl_default, has_privs_of_role, is_superuser};
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::forms::{Form, PgClass, PgType};
use crate::lsyscache::{format_type_be, get_element_type};
use crate::object::property;
use crate::{lsyscache, namespace, syscache};

/// What came of asking for a privilege.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum AclResult {
    Ok,
    NoPrivilege,
    NotOwner,
}

impl AclResult {
    fn of(mask: u64) -> AclResult {
        if mask != 0 { AclResult::Ok } else { AclResult::NoPrivilege }
    }
}

fn role(number: i32) -> Oid {
    Oid(number.unsigned_abs())
}

fn acl_of(row: &Row, column: i16, kind: ObjectType, owner: Oid) -> SqlResult<Acl> {
    row.get(column).map_or_else(|| acl_default(kind, owner), Acl::from_datum)
}

fn missing(code: SqlState, text: String) -> SqlError {
    SqlError::new(code, text)
}

/// Which of the privileges of `mask` a role has on a relation; `None` when there is no such relation.
pub fn class_mask(
    s: &mut Session,
    table: Oid,
    who: Oid,
    mut mask: u64,
    any: bool,
) -> SqlResult<Option<u64>> {
    let Some(row) = s.lookup(CacheId::Reloid, &[table.into()])? else { return Ok(None) };
    let class = PgClass::of(&row)?;
    // Nobody but a superuser changes the catalogs, whatever their lists say.
    const WRITE: u64 = ACL_INSERT | ACL_UPDATE | ACL_DELETE | ACL_TRUNCATE | ACL_USAGE;
    if is_superuser(s, who)? {
        return Ok(Some(mask));
    }
    if syscache::is_system_class(&class) && class.relkind != pg_class::RELKIND_VIEW {
        mask &= !WRITE;
    }
    let kind = if class.relkind == pg_class::RELKIND_SEQUENCE {
        ObjectType::ObjectSequence
    } else {
        ObjectType::ObjectTable
    };
    let acl = acl_of(&row, pg_class::RELACL, kind, class.relowner)?;
    let mut result = acl.mask(s, who, class.relowner, mask, any)?;
    for (bits, reader) in [
        (ACL_SELECT, pg_authid::ROLE_PG_READ_ALL_DATA),
        (ACL_INSERT | ACL_UPDATE | ACL_DELETE, pg_authid::ROLE_PG_WRITE_ALL_DATA),
        (ACL_MAINTAIN, pg_authid::ROLE_PG_MAINTAIN),
    ] {
        if mask & bits != 0 && result & bits == 0 && has_privs_of_role(s, who, role(reader))? {
            result |= mask & bits;
        }
    }
    Ok(Some(result))
}

fn no_relation(table: Oid) -> SqlError {
    missing(states::UNDEFINED_TABLE, format!("relation with OID {table} does not exist"))
}

/// Whether a role has any of these privileges on a relation.
pub fn class_check(s: &mut Session, table: Oid, who: Oid, mode: u64) -> SqlResult<AclResult> {
    let mask = class_mask(s, table, who, mode, true)?.ok_or_else(|| no_relation(table))?;
    Ok(AclResult::of(mask))
}

/// Which of the privileges of `mask` a role has on a column by its own list; `None` when there is no such column.
pub fn attribute_mask(
    s: &mut Session,
    table: Oid,
    attnum: i16,
    who: Oid,
    mask: u64,
    any: bool,
) -> SqlResult<Option<u64>> {
    let row = s.lookup(CacheId::Attnum, &[table.into(), attnum.into()])?;
    let Some(row) = row else { return Ok(None) };
    if row.bool(att::ATTISDROPPED)? {
        return Ok(None);
    }
    // Without a list, which is almost always, it has nothing of its own.
    let Some(acl) = row.get(att::ATTACL) else { return Ok(Some(0)) };
    let acl = Acl::from_datum(acl)?;
    let Some(class) = s.lookup(CacheId::Reloid, &[table.into()])? else { return Ok(None) };
    acl.mask(s, who, class.oid(pg_class::RELOWNER)?, mask, any).map(Some)
}

/// Whether a role has any of these privileges on a column by its own list.
pub fn attribute_check(
    s: &mut Session,
    table: Oid,
    attnum: i16,
    who: Oid,
    mode: u64,
) -> SqlResult<AclResult> {
    let mask = attribute_mask(s, table, attnum, who, mode, true)?.ok_or_else(|| {
        missing(
            states::UNDEFINED_COLUMN,
            format!("attribute {attnum} of relation with OID {table} does not exist"),
        )
    })?;
    Ok(AclResult::of(mask))
}

/// Whether a role has a privilege on every column of a relation, or on any of them.
pub fn attribute_check_all(
    s: &mut Session,
    table: Oid,
    who: Oid,
    mode: u64,
    any: bool,
) -> SqlResult<AclResult> {
    let class = s.lookup(CacheId::Reloid, &[table.into()])?.ok_or_else(|| no_relation(table))?;
    let mut result = AclResult::NoPrivilege;
    for attnum in 1..=class.need(pg_class::RELNATTS)?.as_i16()? {
        // A dropped column does not count.
        let Some(mask) = attribute_mask(s, table, attnum, who, mode, true)? else { continue };
        result = AclResult::of(mask);
        if (result == AclResult::Ok) == any {
            break;
        }
    }
    Ok(result)
}

fn schema_mask(
    s: &mut Session,
    schema: Oid,
    who: Oid,
    mask: u64,
    any: bool,
) -> SqlResult<Option<u64>> {
    if namespace::is_temp_namespace(s, schema) {
        // The temporary schema of the session is of whoever can make temporary tables.
        let database = (pg_database::DATABASE_RELATION_ID, s.database);
        return Ok(object_mask(s, database.0, database.1, who, ACL_CREATE_TEMP, true)?
            .map(|m| mask & if m != 0 { ALL_SCHEMA } else { ACL_USAGE }));
    }
    let Some(row) = s.lookup(CacheId::Namespaceoid, &[schema.into()])? else { return Ok(None) };
    let owner = row.oid(pg_namespace::NSPOWNER)?;
    let acl = acl_of(&row, pg_namespace::NSPACL, ObjectType::ObjectSchema, owner)?;
    let mut result = acl.mask(s, who, owner, mask, any)?;
    if mask & ACL_USAGE != 0
        && result & ACL_USAGE == 0
        && (has_privs_of_role(s, who, role(pg_authid::ROLE_PG_READ_ALL_DATA))?
            || has_privs_of_role(s, who, role(pg_authid::ROLE_PG_WRITE_ALL_DATA))?)
    {
        result |= ACL_USAGE;
    }
    Ok(Some(result))
}

fn type_mask(s: &mut Session, oid: Oid, who: Oid, mask: u64, any: bool) -> SqlResult<Option<u64>> {
    let Some(mut row) = s.lookup(CacheId::Typeoid, &[oid.into()])? else { return Ok(None) };
    let form = PgType::of(&row)?;
    // An array has the privileges of its elements, and a multirange those of its range.
    if lsyscache::is_true_array(&form) {
        let Some(element) = s.lookup(CacheId::Typeoid, &[form.typelem.into()])? else {
            return Ok(None);
        };
        row = element;
    }
    if row.char(pg_type::TYPTYPE)? == pg_type::TYPTYPE_MULTIRANGE {
        let range = lsyscache::get_multirange_range(s, row.oid(pg_type::OID)?)?;
        let Some(range) = s.lookup(CacheId::Typeoid, &[range.into()])? else { return Ok(None) };
        row = range;
    }
    let owner = row.oid(pg_type::TYPOWNER)?;
    let acl = acl_of(&row, pg_type::TYPACL, ObjectType::ObjectType, owner)?;
    acl.mask(s, who, owner, mask, any).map(Some)
}

/// Which of the privileges of `mask` a role has on an object that is not a relation; `None` when there is no such
/// object.
pub fn object_mask(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    who: Oid,
    mask: u64,
    any: bool,
) -> SqlResult<Option<u64>> {
    if is_superuser(s, who)? {
        return Ok(Some(mask));
    }
    match catalog {
        pg_namespace::NAMESPACE_RELATION_ID => return schema_mask(s, object, who, mask, any),
        pg_type::TYPE_RELATION_ID => return type_mask(s, object, who, mask, any),
        _ => {}
    }
    let known = property(catalog).and_then(|p| Some((p.owner_column()?, p.acl_column()?, p.kind?)));
    let (owner, acl, kind) = known
        .ok_or_else(|| SqlError::internal(format!("the catalog {catalog} has no privileges")))?;
    let Some(row) = syscache::object_row(s, catalog, object)? else { return Ok(None) };
    let owner = row.oid(owner)?;
    let acl = acl_of(&row, acl, kind, owner)?;
    let mut result = acl.mask(s, who, owner, mask, any)?;
    if catalog == pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID {
        for (bit, reader) in [
            (ACL_SELECT, pg_authid::ROLE_PG_READ_ALL_DATA),
            (ACL_UPDATE, pg_authid::ROLE_PG_WRITE_ALL_DATA),
        ] {
            if mask & bit != 0 && result & bit == 0 && has_privs_of_role(s, who, role(reader))? {
                result |= bit;
            }
        }
    }
    Ok(Some(result))
}

/// Whether a role has any of these privileges on an object that is not a relation.
pub fn object_check(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    who: Oid,
    mode: u64,
) -> SqlResult<AclResult> {
    let mask = object_mask(s, catalog, object, who, mode, true)?.ok_or_else(|| match catalog {
        pg_namespace::NAMESPACE_RELATION_ID => {
            missing(states::UNDEFINED_SCHEMA, format!("schema with OID {object} does not exist"))
        }
        pg_type::TYPE_RELATION_ID => {
            missing(states::UNDEFINED_OBJECT, format!("type with OID {object} does not exist"))
        }
        pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID => {
            missing(states::UNDEFINED_OBJECT, format!("large object {object} does not exist"))
        }
        _ => {
            let name = property(catalog).map_or("object", |p| p.name);
            SqlError::internal(format!("cache lookup failed for {name} {object}"))
        }
    })?;
    Ok(AclResult::of(mask))
}

/// Which of the privileges of `mask` a role has on a configuration variable, by its name in lower case.
pub fn parameter_mask(
    s: &mut Session,
    name: &str,
    who: Oid,
    mask: u64,
    any: bool,
) -> SqlResult<u64> {
    if is_superuser(s, who)? {
        return Ok(mask);
    }
    let name = name.to_lowercase();
    let Some(row) = s.lookup(CacheId::Parameteraclname, &[name.into()])? else { return Ok(0) };
    let (kind, owner) = (ObjectType::ObjectParameterAcl, BOOTSTRAP_SUPERUSER);
    acl_of(&row, pg_parameter_acl::PARACL, kind, owner)?.mask(s, who, owner, mask, any)
}

/// Whether a role owns an object, or has the privileges of who does.
pub fn owner_check(s: &mut Session, catalog: Oid, object: Oid, who: Oid) -> SqlResult<bool> {
    if is_superuser(s, who)? {
        return Ok(true);
    }
    // The owner of a large object is in the catalog of their metadata.
    let catalog = if catalog == pg_largeobject::LARGE_OBJECT_RELATION_ID {
        pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID
    } else {
        catalog
    };
    let property = property(catalog)
        .ok_or_else(|| SqlError::internal(format!("unrecognized class ID: {catalog}")))?;
    let row = syscache::object_row(s, catalog, object)?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for {} {object}", property.name))
    })?;
    let column = property
        .owner_column()
        .ok_or_else(|| SqlError::internal(format!("a {} has no owner", property.name)))?;
    let owner = row.oid(column)?;
    has_privs_of_role(s, who, owner)
}

/// Whether a role may make other roles.
pub fn has_createrole_privilege(s: &mut Session, who: Oid) -> SqlResult<bool> {
    has_attribute(s, who, pg_authid::ROLCREATEROLE)
}

/// Whether a role may make databases.
pub fn has_createdb_privilege(s: &mut Session, who: Oid) -> SqlResult<bool> {
    has_attribute(s, who, pg_authid::ROLCREATEDB)
}

/// Whether a role may start the replication.
pub fn has_replication_privilege(s: &mut Session, who: Oid) -> SqlResult<bool> {
    has_attribute(s, who, pg_authid::ROLREPLICATION)
}

/// Whether the policies of the rows are not for a role.
pub fn has_bypassrls_privilege(s: &mut Session, who: Oid) -> SqlResult<bool> {
    has_attribute(s, who, pg_authid::ROLBYPASSRLS)
}

fn has_attribute(s: &mut Session, who: Oid, column: i16) -> SqlResult<bool> {
    if is_superuser(s, who)? {
        return Ok(true);
    }
    s.lookup(CacheId::Authoid, &[who.into()])?.map_or(Ok(false), |r| r.bool(column))
}

/// What the messages about privileges call an object of a kind.
fn noun(kind: ObjectType) -> Option<&'static str> {
    use ObjectType as K;
    Some(match kind {
        K::ObjectAggregate => "aggregate",
        K::ObjectCollation => "collation",
        K::ObjectColumn => "column",
        K::ObjectConversion => "conversion",
        K::ObjectDatabase => "database",
        K::ObjectDomain => "domain",
        K::ObjectEventTrigger => "event trigger",
        K::ObjectExtension => "extension",
        K::ObjectFdw => "foreign-data wrapper",
        K::ObjectForeignServer => "foreign server",
        K::ObjectForeignTable => "foreign table",
        K::ObjectFunction => "function",
        K::ObjectIndex => "index",
        K::ObjectLanguage => "language",
        K::ObjectLargeobject => "large object",
        K::ObjectMatview => "materialized view",
        K::ObjectOpclass => "operator class",
        K::ObjectOperator => "operator",
        K::ObjectOpfamily => "operator family",
        K::ObjectParameterAcl => "parameter",
        K::ObjectPolicy => "policy",
        K::ObjectProcedure => "procedure",
        K::ObjectPublication => "publication",
        K::ObjectRoutine => "routine",
        K::ObjectSchema => "schema",
        K::ObjectSequence => "sequence",
        K::ObjectStatisticExt => "statistics object",
        K::ObjectSubscription => "subscription",
        K::ObjectTable => "table",
        K::ObjectTablespace => "tablespace",
        K::ObjectTsconfiguration => "text search configuration",
        K::ObjectTsdictionary => "text search dictionary",
        K::ObjectType => "type",
        K::ObjectView => "view",
        _ => return None,
    })
}

/// The error of not having a privilege on an object, or of not being its owner.
pub fn denied(result: AclResult, kind: ObjectType, name: &str) -> SqlError {
    use ObjectType as K;
    let unsupported = || SqlError::internal(format!("unsupported object type: {}", kind as i32));
    let text = match (result, kind) {
        (AclResult::Ok, _) => return SqlError::internal("a privilege was not denied"),
        // Who owns these is who owns their relation.
        (
            AclResult::NotOwner,
            K::ObjectColumn
            | K::ObjectPolicy
            | K::ObjectRule
            | K::ObjectTabconstraint
            | K::ObjectTrigger,
        ) => format!("must be owner of relation {name}"),
        (AclResult::NotOwner, K::ObjectParameterAcl) => return unsupported(),
        (result, kind) => {
            let Some(noun) = noun(kind) else { return unsupported() };
            if result == AclResult::NotOwner {
                format!("must be owner of {noun} {name}")
            } else {
                format!("permission denied for {noun} {name}")
            }
        }
    };
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
}

/// The error for a type, which names the type of the elements of an array.
pub fn denied_type(s: &mut Session, result: AclResult, type_oid: Oid) -> SqlResult<SqlError> {
    let element = get_element_type(s, type_oid)?;
    let name = format_type_be(s, if element.is_valid() { element } else { type_oid })?;
    Ok(denied(result, ObjectType::ObjectType, &name))
}

/// Fails with that error unless the result is `Ok`.
pub fn require(result: AclResult, kind: ObjectType, name: &str) -> SqlResult<()> {
    if result == AclResult::Ok { Ok(()) } else { Err(denied(result, kind, name)) }
}

/// The same for a column.
pub fn require_column(
    result: AclResult,
    kind: ObjectType,
    name: &str,
    column: &str,
) -> SqlResult<()> {
    if result == AclResult::NoPrivilege {
        return Err(SqlError::new(
            states::INSUFFICIENT_PRIVILEGE,
            format!("permission denied for column \"{column}\" of relation \"{name}\""),
        ));
    }
    require(result, kind, name)
}

/// The kind of the messages about a relation, by its `relkind`.
pub fn relation_kind(relkind: u8) -> ObjectType {
    match relkind {
        pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX => ObjectType::ObjectIndex,
        pg_class::RELKIND_SEQUENCE => ObjectType::ObjectSequence,
        pg_class::RELKIND_VIEW => ObjectType::ObjectView,
        pg_class::RELKIND_MATVIEW => ObjectType::ObjectMatview,
        pg_class::RELKIND_FOREIGN_TABLE => ObjectType::ObjectForeignTable,
        _ => ObjectType::ObjectTable,
    }
}
