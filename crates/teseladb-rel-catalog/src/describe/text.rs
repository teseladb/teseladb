//! Translated from `getObjectDescription` of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult};

use super::kinds::{
    OF_RELATION, SCHEMED, SINGLE, attrdef_column, large_object_exists, needed,
    relation_description, row_of, unsupported,
};
use super::regtypes::{
    format_operator, format_operator_extended, format_procedure, format_procedure_extended,
    visible_name,
};
use super::visible::any_type;
use crate::acl::role_name;
use crate::lsyscache::{
    format_type_be, format_type_extended, get_attname, get_language_name, get_namespace_name,
    get_publication_name,
};
use crate::object::ObjectAddress;

/// An object for a person: `column a of table t`. `None` when there is no such object: `missing_ok` says whether that is
/// an error, except for the kinds that are named by the functions of `reg…`, which never fail.
pub fn description(
    s: &mut Session,
    address: ObjectAddress,
    missing_ok: bool,
) -> SqlResult<Option<String>> {
    let of = address.catalog;
    if let Some(kind) = SINGLE.iter().find(|k| k.catalog == of) {
        let row = row_of(s, address, kind.lost, missing_ok)?;
        return row.map(|r| Ok(format!("{} {}", kind.noun, r.str(kind.name)?))).transpose();
    }
    if let Some(kind) = SCHEMED.iter().find(|k| k.catalog == of) {
        if of == pg_statistic_ext::STATISTIC_EXT_RELATION_ID {
            missing_statistics(s, address, missing_ok)?;
        }
        if row_of(s, address, kind.noun, missing_ok)?.is_none() {
            return Ok(None);
        }
        let name = visible_name(s, of, address.object)?;
        return Ok(name.map(|n| format!("{} {n}", kind.noun)));
    }
    if let Some(kind) = OF_RELATION.iter().find(|k| k.catalog == of) {
        let Some(row) = row_of(s, address, kind.noun, missing_ok)? else { return Ok(None) };
        let on = relation(s, row.oid(kind.relation)?)?;
        return Ok(Some(format!("{} {} on {on}", kind.noun, row.str(kind.name)?)));
    }
    match of {
        pg_class::RELATION_RELATION_ID => of_relation(s, address, missing_ok),
        pg_proc::PROCEDURE_RELATION_ID => {
            let name = format_procedure_extended(s, address.object, false)?;
            Ok(name.map(|n| format!("function {n}")))
        }
        pg_type::TYPE_RELATION_ID => {
            let name = format_type_extended(s, address.object, None, false)?;
            Ok(name.map(|n| format!("type {n}")))
        }
        pg_operator::OPERATOR_RELATION_ID => {
            let name = format_operator_extended(s, address.object, false)?;
            Ok(name.map(|n| format!("operator {n}")))
        }
        pg_attrdef::ATTR_DEFAULT_RELATION_ID => match attrdef_column(s, address.object)? {
            Some(column) => {
                let of = description(s, column, false)?.unwrap_or_default();
                Ok(Some(format!("default value for {of}")))
            }
            None if missing_ok => Ok(None),
            None => {
                let text = format!("could not find tuple for attrdef {}", address.object);
                Err(SqlError::internal(text))
            }
        },
        pg_largeobject::LARGE_OBJECT_RELATION_ID => {
            let found = large_object_exists(s, address.object)?;
            Ok(found.then(|| format!("large object {}", address.object)))
        }
        _ => {
            let (lost, write) = other(of)?;
            row_of(s, address, lost, missing_ok)?.map(|row| write(s, &row)).transpose()
        }
    }
}

/// The statistics say it in another way than the rest of what has a cache.
fn missing_statistics(s: &mut Session, address: ObjectAddress, missing_ok: bool) -> SqlResult<()> {
    if row_of(s, address, "statistics object", true)?.is_none() && !missing_ok {
        let text = format!("could not find tuple for statistics object {}", address.object);
        return Err(SqlError::internal(text));
    }
    Ok(())
}

fn relation(s: &mut Session, oid: Oid) -> SqlResult<String> {
    Ok(relation_description(s, oid, false)?.unwrap_or_default())
}

fn of_relation(
    s: &mut Session,
    address: ObjectAddress,
    missing_ok: bool,
) -> SqlResult<Option<String>> {
    if address.sub == 0 {
        return relation_description(s, address.object, missing_ok);
    }
    let number = address.sub as i16;
    let Some(column) = get_attname(s, address.object, number, missing_ok)? else {
        return Ok(None);
    };
    let of = relation_description(s, address.object, missing_ok)?.unwrap_or_default();
    Ok(Some(format!("column {column} of {of}")))
}

type Write = fn(&mut Session, &Row) -> SqlResult<String>;

/// The kinds written from their row: how the error of a missing one calls it, and how it is written.
fn other(catalog: Oid) -> SqlResult<(&'static str, Write)> {
    Ok(match catalog {
        pg_cast::CAST_RELATION_ID => ("cast", cast),
        pg_constraint::CONSTRAINT_RELATION_ID => ("constraint", constraint),
        pg_opclass::OPERATOR_CLASS_RELATION_ID => ("opclass", opclass),
        pg_opfamily::OPERATOR_FAMILY_RELATION_ID => ("opfamily", |s, r| family(s, r.oid(1)?)),
        pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID => ("amop entry", amop),
        pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID => ("amproc entry", amproc),
        pg_auth_members::AUTH_MEM_RELATION_ID => ("role membership", membership),
        pg_user_mapping::USER_MAPPING_RELATION_ID => ("user mapping", user_mapping),
        pg_default_acl::DEFAULT_ACL_RELATION_ID => ("default ACL", default_acl),
        pg_publication_namespace::PUBLICATION_NAMESPACE_RELATION_ID => {
            ("publication schema", publication_schema)
        }
        pg_publication_rel::PUBLICATION_REL_RELATION_ID => {
            ("publication table", publication_relation)
        }
        pg_transform::TRANSFORM_RELATION_ID => ("transform", transform),
        _ => return Err(unsupported(catalog)),
    })
}

fn cast(s: &mut Session, r: &Row) -> SqlResult<String> {
    let from = format_type_be(s, r.oid(pg_cast::CASTSOURCE)?)?;
    let to = format_type_be(s, r.oid(pg_cast::CASTTARGET)?)?;
    Ok(format!("cast from {from} to {to}"))
}

fn constraint(s: &mut Session, r: &Row) -> SqlResult<String> {
    let name = r.str(pg_constraint::CONNAME)?;
    let table = r.oid(pg_constraint::CONRELID)?;
    if !table.is_valid() {
        return Ok(format!("constraint {name}"));
    }
    Ok(format!("constraint {name} on {}", relation(s, table)?))
}

/// The name of an access method that has to be there.
pub(super) fn method_name(s: &mut Session, method: Oid) -> SqlResult<String> {
    let address = ObjectAddress::new(pg_am::ACCESS_METHOD_RELATION_ID, method);
    needed(s, address, "access method")?.str(pg_am::AMNAME).map(str::to_owned)
}

fn opclass(s: &mut Session, r: &Row) -> SqlResult<String> {
    let method = method_name(s, r.oid(pg_opclass::OPCMETHOD)?)?;
    let name = visible_name(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, r.oid(1)?)?;
    Ok(format!("operator class {} for access method {method}", name.unwrap_or_default()))
}

fn family(s: &mut Session, family: Oid) -> SqlResult<String> {
    let catalog = pg_opfamily::OPERATOR_FAMILY_RELATION_ID;
    let row = needed(s, ObjectAddress::new(catalog, family), "opfamily")?;
    let method = method_name(s, row.oid(pg_opfamily::OPFMETHOD)?)?;
    let name = visible_name(s, catalog, family)?.unwrap_or_default();
    Ok(format!("operator family {name} for access method {method}"))
}

fn amop(s: &mut Session, r: &Row) -> SqlResult<String> {
    let of = family(s, r.oid(pg_amop::AMOPFAMILY)?)?;
    let left = any_type(s, r.oid(pg_amop::AMOPLEFTTYPE)?, None)?;
    let right = any_type(s, r.oid(pg_amop::AMOPRIGHTTYPE)?, None)?;
    let operator = format_operator(s, r.oid(pg_amop::AMOPOPR)?)?;
    let strategy = r.need(pg_amop::AMOPSTRATEGY)?.as_i16()?;
    Ok(format!("operator {strategy} ({left}, {right}) of {of}: {operator}"))
}

fn amproc(s: &mut Session, r: &Row) -> SqlResult<String> {
    let of = family(s, r.oid(pg_amproc::AMPROCFAMILY)?)?;
    let left = any_type(s, r.oid(pg_amproc::AMPROCLEFTTYPE)?, None)?;
    let right = any_type(s, r.oid(pg_amproc::AMPROCRIGHTTYPE)?, None)?;
    let function = format_procedure(s, r.oid(pg_amproc::AMPROC)?)?;
    let number = r.need(pg_amproc::AMPROCNUM)?.as_i16()?;
    Ok(format!("function {number} ({left}, {right}) of {of}: {function}"))
}

/// Written the same in the identity.
pub(super) fn membership(s: &mut Session, r: &Row) -> SqlResult<String> {
    let member = role_name(s, r.oid(pg_auth_members::MEMBER)?)?;
    let role = role_name(s, r.oid(pg_auth_members::ROLEID)?)?;
    Ok(format!("membership of role {member} in role {role}"))
}

/// The user and the server of a mapping.
pub(super) fn mapping_parts(s: &mut Session, r: &Row) -> SqlResult<(String, String)> {
    let catalog = pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
    let server = ObjectAddress::new(catalog, r.oid(pg_user_mapping::UMSERVER)?);
    let server = needed(s, server, "foreign server")?.str(pg_foreign_server::SRVNAME)?.to_owned();
    let user = r.oid(pg_user_mapping::UMUSER)?;
    let user = if user.is_valid() { role_name(s, user)? } else { "public".to_owned() };
    Ok((user, server))
}

fn user_mapping(s: &mut Session, r: &Row) -> SqlResult<String> {
    let (user, server) = mapping_parts(s, r)?;
    Ok(format!("user mapping for {user} on server {server}"))
}

fn default_acl(s: &mut Session, r: &Row) -> SqlResult<String> {
    let role = role_name(s, r.oid(pg_default_acl::DEFACLROLE)?)?;
    let schema = get_namespace_name(s, r.oid(pg_default_acl::DEFACLNAMESPACE)?)?;
    let what = match r.char(pg_default_acl::DEFACLOBJTYPE)? {
        pg_default_acl::DEFACLOBJ_RELATION => " on new relations",
        pg_default_acl::DEFACLOBJ_SEQUENCE => " on new sequences",
        pg_default_acl::DEFACLOBJ_FUNCTION => " on new functions",
        pg_default_acl::DEFACLOBJ_TYPE => " on new types",
        pg_default_acl::DEFACLOBJ_NAMESPACE => " on new schemas",
        pg_default_acl::DEFACLOBJ_LARGEOBJECT => " on new large objects",
        _ => "",
    };
    let inside = schema.map(|n| format!(" in schema {n}")).unwrap_or_default();
    Ok(format!("default privileges{what} belonging to role {role}{inside}"))
}

/// The name of a publication that has to be there.
pub(super) fn publication(s: &mut Session, oid: Oid) -> SqlResult<String> {
    get_publication_name(s, oid)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for publication {oid}")))
}

/// The schema and the publication.
pub(super) fn publication_schema_parts(s: &mut Session, r: &Row) -> SqlResult<(String, String)> {
    let publication = publication(s, r.oid(pg_publication_namespace::PNPUBID)?)?;
    let schema = r.oid(pg_publication_namespace::PNNSPID)?;
    let name = get_namespace_name(s, schema)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for schema {schema}")))?;
    Ok((name, publication))
}

fn publication_schema(s: &mut Session, r: &Row) -> SqlResult<String> {
    let (schema, publication) = publication_schema_parts(s, r)?;
    Ok(format!("publication of schema {schema} in publication {publication}"))
}

fn publication_relation(s: &mut Session, r: &Row) -> SqlResult<String> {
    let publication = publication(s, r.oid(pg_publication_rel::PRPUBID)?)?;
    let of = relation(s, r.oid(pg_publication_rel::PRRELID)?)?;
    Ok(if r.bool(pg_publication_rel::PREXCEPT)? {
        format!("exclusion of {of} from publication {publication}")
    } else {
        format!("publication of {of} in publication {publication}")
    })
}

/// The name of a language that has to be there.
pub(super) fn language(s: &mut Session, oid: Oid) -> SqlResult<String> {
    get_language_name(s, oid)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for language {oid}")))
}

fn transform(s: &mut Session, r: &Row) -> SqlResult<String> {
    let of = format_type_be(s, r.oid(pg_transform::TRFTYPE)?)?;
    let language = language(s, r.oid(pg_transform::TRFLANG)?)?;
    Ok(format!("transform for {of} language {language}"))
}
