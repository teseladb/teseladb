//! Translated from commands/conversioncmds.c and catalog/pg_conversion.c of the reference (see NOTICE): `CREATE CONVERSION`.

#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::{object_check, require};
use teseladb_rel_catalog::dependency::{
    DependencyType, record, record_on_current_extension, record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgConversion, PgNamespace, PgProc};
use teseladb_rel_catalog::lsyscache::{get_func_rettype, get_oid};
use teseladb_rel_catalog::namespace::{
    QualifiedName, creation_namespace, name_list_to_string, qualified_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type::{BOOLOID, CSTRINGOID, INT4OID, INTERNALOID};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_EXECUTE, CreateConversionStmt, ObjectType};
use teseladb_rel_parse::analyze::func::lookup_function;
use teseladb_rel_types::encoding::names::{self, SQL_ASCII};

use crate::rows::{add, new_oid};
use crate::schema::can_create_in;

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text)
}

fn repeated(text: String) -> SqlError {
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

/// The number of an encoding by its name.
fn encoding(name: Option<&str>, which: &str) -> SqlResult<i32> {
    let name = name.unwrap_or_default();
    names::by_name(name).ok_or_else(|| {
        let text = format!("{which} encoding \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })
}

/// `CREATE CONVERSION`: `CreateConversionCommand`.
pub(crate) fn create_conversion(
    s: &mut Session,
    stmt: &CreateConversionStmt,
) -> SqlResult<ObjectAddress> {
    let QualifiedName { schema, name } = qualified_name(s, &stmt.conversion_name)?;
    let schema = creation_namespace(s, schema.as_deref())?;
    can_create_in(s, schema)?;
    let from = encoding(stmt.for_encoding_name.as_deref(), "source")?;
    let to = encoding(stmt.to_encoding_name.as_deref(), "destination")?;
    if from == SQL_ASCII || to == SQL_ASCII {
        let text = "encoding conversion to or from \"SQL_ASCII\" is not supported";
        return Err(invalid(text.to_owned()));
    }
    let function = function(s, stmt, (from, to))?;
    let user = s.user;
    let form = PgConversion {
        oid: Oid::INVALID,
        conname: name,
        connamespace: schema,
        conowner: user,
        conforencoding: from,
        contoencoding: to,
        conproc: function,
        condefault: stmt.def,
    };
    create(s, form)
}

/// The function of a conversion, once it is seen that it converts between these encodings.
fn function(
    s: &mut Session,
    stmt: &CreateConversionStmt,
    (from, to): (i32, i32),
) -> SqlResult<Oid> {
    const ARGUMENTS: [Oid; 6] = [INT4OID, INT4OID, CSTRINGOID, INTERNALOID, INT4OID, BOOLOID];
    let function = lookup_function(s, &stmt.func_name, Some(&ARGUMENTS), false)?;
    let name = name_list_to_string(&stmt.func_name);
    if get_func_rettype(s, function)? != INT4OID {
        return Err(invalid(format!(
            "encoding conversion function {name} must return type integer"
        )));
    }
    let user = s.user;
    let allowed = object_check(s, PgProc::CATALOG, function, user, ACL_EXECUTE)?;
    require(allowed, ObjectType::ObjectFunction, &name)?;
    // It fails for the encodings it is not of, also without a text.
    let nothing = [
        Some(from.into()),
        Some(to.into()),
        Some(Datum::bytes([])),
        Some(Datum::bytes([])),
        Some(0i32.into()),
        Some(false.into()),
    ];
    let read = s.call(function, Oid::INVALID, &nothing)?;
    if read.map(|r| r.as_i32()).transpose()?.unwrap_or_default() != 0 {
        return Err(invalid(format!(
            "encoding conversion function {name} returned incorrect result for empty input"
        )));
    }
    Ok(function)
}

/// Keeps a conversion: `ConversionCreate`.
fn create(s: &mut Session, form: PgConversion) -> SqlResult<ObjectAddress> {
    let (name, schema) = (&form.conname, form.connamespace);
    if get_oid(s, CacheId::Connamensp, &[name.as_str().into(), schema.into()])?.is_valid() {
        return Err(repeated(format!("conversion \"{name}\" already exists")));
    }
    if form.condefault && has_default(s, &form)? {
        let [from, to] =
            [form.conforencoding, form.contoencoding].map(|e| names::name(e).unwrap_or_default());
        return Err(repeated(format!("default conversion for {from} to {to} already exists")));
    }
    let form = PgConversion { oid: new_oid::<PgConversion>(s)?, ..form };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgConversion::CATALOG, form.oid);
    let on = [(PgProc::CATALOG, form.conproc), (PgNamespace::CATALOG, schema)];
    for (catalog, object) in on {
        record(s, itself, ObjectAddress::new(catalog, object), DependencyType::Normal)?;
    }
    record_owner(s, itself.catalog, itself.object, form.conowner)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}

/// Whether the schema of a conversion has the default one between its encodings: `FindDefaultConversion`.
fn has_default(s: &mut Session, form: &PgConversion) -> SqlResult<bool> {
    let keys = [form.connamespace.into(), form.conforencoding.into(), form.contoencoding.into()];
    for row in s.catalog().list(s, CacheId::Condefault, &keys)? {
        if PgConversion::of(&row)?.condefault {
            return Ok(true);
        }
    }
    Ok(false)
}
