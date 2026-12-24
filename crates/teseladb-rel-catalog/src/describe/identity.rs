//! Translated from `getObjectIdentityParts` of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult};

use super::kinds::{
    OF_RELATION, SCHEMED, SINGLE, attrdef_column, large_object_exists, needed, row_of, unsupported,
};
use super::regtypes::{
    format_operator_extended, format_operator_parts, format_procedure_extended,
    format_procedure_parts,
};
use super::text::{
    language, mapping_parts, membership, method_name, publication, publication_schema_parts,
};
use crate::acl::role_name;
use crate::lsyscache::{
    format_type_be_qualified, format_type_extended, get_attname, get_namespace_name_or_temp,
    quote_identifier, quote_qualified_identifier,
};
use crate::object::ObjectAddress;

/// A name of an object that is the same for every search path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// The whole name, quoted.
    pub text: String,
    /// The names and the arguments that `pg_get_object_address` takes.
    pub names: Vec<String>,
    /// The arguments.
    pub args: Vec<String>,
}

impl Identity {
    fn new(text: String, names: Vec<String>) -> Identity {
        Identity { text, names, args: Vec::new() }
    }
}

/// The identity of an object, or `None` when there is no such object and that is no error.
pub fn identity(
    s: &mut Session,
    address: ObjectAddress,
    missing_ok: bool,
) -> SqlResult<Option<Identity>> {
    let found = find(s, address, missing_ok)?;
    let found = found.filter(|i| !missing_ok || !i.text.is_empty());
    if !missing_ok && found.as_ref().is_none_or(|i| i.names.is_empty()) {
        return Err(SqlError::internal(format!(
            "requested object address for unsupported object class {}: text result \"{}\"",
            address.catalog,
            found.unwrap_or_default().text
        )));
    }
    Ok(found)
}

/// The text of the identity, for the kinds without parts too.
pub fn identity_text(
    s: &mut Session,
    address: ObjectAddress,
    missing_ok: bool,
) -> SqlResult<Option<String>> {
    Ok(find(s, address, missing_ok)?.map(|i| i.text))
}

fn find(s: &mut Session, address: ObjectAddress, missing_ok: bool) -> SqlResult<Option<Identity>> {
    let of = address.catalog;
    if let Some(kind) = SINGLE.iter().find(|k| k.catalog == of) {
        let Some(row) = row_of(s, address, kind.lost, missing_ok)? else { return Ok(None) };
        let mut name = row.str(kind.name)?.to_owned();
        if of == pg_namespace::NAMESPACE_RELATION_ID {
            name = get_namespace_name_or_temp(s, address.object)?.unwrap_or(name);
        }
        let plain = of == pg_parameter_acl::PARAMETER_ACL_RELATION_ID;
        let text = if plain { name.clone() } else { quote_identifier(s, &name) };
        return Ok(Some(Identity::new(text, vec![name])));
    }
    if let Some(kind) = SCHEMED.iter().find(|k| k.catalog == of) {
        let row = row_of(s, address, kind.noun, missing_ok)?;
        return row.map(|r| in_schema(s, r.oid(kind.schema)?, r.str(kind.name)?)).transpose();
    }
    if let Some(kind) = OF_RELATION.iter().find(|k| k.catalog == of) {
        let Some(row) = row_of(s, address, kind.noun, missing_ok)? else { return Ok(None) };
        return on_relation(s, row.str(kind.name)?, row.oid(kind.relation)?).map(Some);
    }
    match of {
        pg_class::RELATION_RELATION_ID => of_relation(s, address, missing_ok),
        pg_proc::PROCEDURE_RELATION_ID => {
            let text = format_procedure_extended(s, address.object, true)?;
            let parts = format_procedure_parts(s, address.object, true)?;
            Ok(text.zip(parts).map(|(text, (names, args))| Identity { text, names, args }))
        }
        pg_operator::OPERATOR_RELATION_ID => {
            let text = format_operator_extended(s, address.object, true)?;
            let parts = format_operator_parts(s, address.object, true)?;
            Ok(text.zip(parts).map(|(text, (names, args))| Identity { text, names, args }))
        }
        pg_type::TYPE_RELATION_ID => {
            let name = format_type_extended(s, address.object, None, true)?;
            Ok(name.map(|n| Identity::new(n.clone(), vec![n])))
        }
        pg_attrdef::ATTR_DEFAULT_RELATION_ID => match attrdef_column(s, address.object)? {
            Some(column) => {
                let of = identity(s, column, false)?.unwrap_or_default();
                Ok(Some(Identity { text: format!("for {}", of.text), ..of }))
            }
            None if missing_ok => Ok(None),
            None => {
                let text = format!("could not find tuple for attrdef {}", address.object);
                Err(SqlError::internal(text))
            }
        },
        pg_largeobject::LARGE_OBJECT_RELATION_ID => {
            let name = address.object.to_string();
            let found = large_object_exists(s, address.object)?;
            Ok(found.then(|| Identity::new(name.clone(), vec![name])))
        }
        _ => {
            let (lost, write) = other(of)?;
            row_of(s, address, lost, missing_ok)?.map(|row| write(s, &row)).transpose()
        }
    }
}

fn in_schema(s: &mut Session, schema: Oid, name: &str) -> SqlResult<Identity> {
    let schema = get_namespace_name_or_temp(s, schema)?;
    let text = quote_qualified_identifier(s, schema.as_deref(), name);
    Ok(Identity::new(text, vec![schema.unwrap_or_default(), name.to_owned()]))
}

fn relation(s: &mut Session, relation: Oid, missing_ok: bool) -> SqlResult<Option<Identity>> {
    let address = ObjectAddress::new(pg_class::RELATION_RELATION_ID, relation);
    let row = row_of(s, address, "relation", missing_ok)?;
    row.map(|r| in_schema(s, r.oid(pg_class::RELNAMESPACE)?, r.str(pg_class::RELNAME)?)).transpose()
}

fn on_relation(s: &mut Session, name: &str, table: Oid) -> SqlResult<Identity> {
    let mut of = relation(s, table, false)?.unwrap_or_default();
    of.text = format!("{} on {}", quote_identifier(s, name), of.text);
    of.names.push(name.to_owned());
    Ok(of)
}

fn of_relation(
    s: &mut Session,
    address: ObjectAddress,
    missing_ok: bool,
) -> SqlResult<Option<Identity>> {
    if address.sub == 0 {
        return relation(s, address.object, missing_ok);
    }
    let column = get_attname(s, address.object, address.sub as i16, missing_ok)?;
    let Some(column) = column else { return Ok(None) };
    let Some(mut of) = relation(s, address.object, missing_ok)? else { return Ok(None) };
    of.text = format!("{}.{}", of.text, quote_identifier(s, &column));
    of.names.push(column);
    Ok(Some(of))
}

type Write = fn(&mut Session, &Row) -> SqlResult<Identity>;

fn other(catalog: Oid) -> SqlResult<(&'static str, Write)> {
    Ok(match catalog {
        pg_cast::CAST_RELATION_ID => ("cast", cast),
        pg_constraint::CONSTRAINT_RELATION_ID => ("constraint", constraint),
        pg_opclass::OPERATOR_CLASS_RELATION_ID => ("opclass", opclass),
        pg_opfamily::OPERATOR_FAMILY_RELATION_ID => ("opfamily", |s, r| family(s, r.oid(1)?)),
        pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID => ("amop entry", |s, r| {
            let number = r.need(pg_amop::AMOPSTRATEGY)?.as_i16()?;
            let types = [r.oid(pg_amop::AMOPLEFTTYPE)?, r.oid(pg_amop::AMOPRIGHTTYPE)?];
            member(s, "operator", number, types, r.oid(pg_amop::AMOPFAMILY)?)
        }),
        pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID => ("amproc entry", |s, r| {
            let number = r.need(pg_amproc::AMPROCNUM)?.as_i16()?;
            let types = [r.oid(pg_amproc::AMPROCLEFTTYPE)?, r.oid(pg_amproc::AMPROCRIGHTTYPE)?];
            member(s, "function", number, types, r.oid(pg_amproc::AMPROCFAMILY)?)
        }),
        pg_auth_members::AUTH_MEM_RELATION_ID => {
            ("pg_auth_members entry", |s, r| Ok(Identity::new(membership(s, r)?, Vec::new())))
        }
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

fn cast(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let from = format_type_be_qualified(s, r.oid(pg_cast::CASTSOURCE)?)?;
    let to = format_type_be_qualified(s, r.oid(pg_cast::CASTTARGET)?)?;
    Ok(Identity { text: format!("({from} AS {to})"), names: vec![from], args: vec![to] })
}

fn constraint(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let name = r.str(pg_constraint::CONNAME)?;
    let table = r.oid(pg_constraint::CONRELID)?;
    if table.is_valid() {
        return on_relation(s, name, table);
    }
    let domain = ObjectAddress::new(pg_type::TYPE_RELATION_ID, r.oid(pg_constraint::CONTYPID)?);
    let mut of = identity(s, domain, false)?.unwrap_or_default();
    of.text = format!("{} on {}", quote_identifier(s, name), of.text);
    of.args.push(name.to_owned());
    Ok(of)
}

fn opclass(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let mut of = in_schema(s, r.oid(pg_opclass::OPCNAMESPACE)?, r.str(pg_opclass::OPCNAME)?)?;
    let method = method_name(s, r.oid(pg_opclass::OPCMETHOD)?)?;
    of.text = format!("{} USING {}", of.text, quote_identifier(s, &method));
    of.names.insert(0, method);
    Ok(of)
}

fn family(s: &mut Session, family: Oid) -> SqlResult<Identity> {
    let address = ObjectAddress::new(pg_opfamily::OPERATOR_FAMILY_RELATION_ID, family);
    let r = needed(s, address, "opfamily")?;
    let mut of = in_schema(s, r.oid(pg_opfamily::OPFNAMESPACE)?, r.str(pg_opfamily::OPFNAME)?)?;
    let method = method_name(s, r.oid(pg_opfamily::OPFMETHOD)?)?;
    of.text = format!("{} USING {method}", of.text);
    of.names.insert(0, method);
    Ok(of)
}

/// An operator or a function of a family.
fn member(
    s: &mut Session,
    what: &str,
    number: i16,
    types: [Oid; 2],
    of: Oid,
) -> SqlResult<Identity> {
    let mut of = family(s, of)?;
    let left = format_type_be_qualified(s, types[0])?;
    let right = format_type_be_qualified(s, types[1])?;
    of.text = format!("{what} {number} ({left}, {right}) of {}", of.text);
    of.names.push(number.to_string());
    of.args = vec![left, right];
    Ok(of)
}

fn user_mapping(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let (user, server) = mapping_parts(s, r)?;
    let text = format!("{} on server {server}", quote_identifier(s, &user));
    Ok(Identity { text, names: vec![user], args: vec![server] })
}

fn default_acl(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let role = role_name(s, r.oid(pg_default_acl::DEFACLROLE)?)?;
    let mut text = format!("for role {}", quote_identifier(s, &role));
    let mut names = vec![role];
    let schema = r.oid(pg_default_acl::DEFACLNAMESPACE)?;
    if schema.is_valid() {
        let schema = get_namespace_name_or_temp(s, schema)?.unwrap_or_default();
        text = format!("{text} in schema {}", quote_identifier(s, &schema));
        names.push(schema);
    }
    let kind = r.char(pg_default_acl::DEFACLOBJTYPE)?;
    text += match kind {
        pg_default_acl::DEFACLOBJ_RELATION => " on tables",
        pg_default_acl::DEFACLOBJ_SEQUENCE => " on sequences",
        pg_default_acl::DEFACLOBJ_FUNCTION => " on functions",
        pg_default_acl::DEFACLOBJ_TYPE => " on types",
        pg_default_acl::DEFACLOBJ_NAMESPACE => " on schemas",
        pg_default_acl::DEFACLOBJ_LARGEOBJECT => " on large objects",
        _ => "",
    };
    Ok(Identity { text, names, args: vec![char::from(kind).to_string()] })
}

fn publication_schema(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let (schema, publication) = publication_schema_parts(s, r)?;
    let text = format!("{schema} in publication {publication}");
    Ok(Identity { text, names: vec![schema], args: vec![publication] })
}

fn publication_relation(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let publication = publication(s, r.oid(pg_publication_rel::PRPUBID)?)?;
    let mut of = relation(s, r.oid(pg_publication_rel::PRRELID)?, false)?.unwrap_or_default();
    let how = if r.bool(pg_publication_rel::PREXCEPT)? { "excluded from" } else { "in" };
    of.text = format!("{} {how} publication {publication}", of.text);
    of.args = vec![publication];
    Ok(of)
}

fn transform(s: &mut Session, r: &Row) -> SqlResult<Identity> {
    let of = format_type_be_qualified(s, r.oid(pg_transform::TRFTYPE)?)?;
    let language = language(s, r.oid(pg_transform::TRFLANG)?)?;
    let text = format!("for {of} language {language}");
    Ok(Identity { text, names: vec![of], args: vec![language] })
}
