//! Translated from `BuildDescForRelation` and what it calls of commands/tablecmds.c and from access/common/toast_compression.c
//! of the reference (see NOTICE): the columns of a new relation, from what its command says of them.

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgType};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_type, get_typstorage};
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_USAGE, ColumnDef, Node, TypeName};
use teseladb_rel_parse::analyze::type_name::{column_def_collation, typename_type_id_and_mod};

use crate::rows::{column, save};

/// The compression methods, by the letter the catalogs keep.
const COMPRESSIONS: [(u8, &str); 2] = [(b'p', "pglz"), (b'l', "lz4")];

/// The name of a compression method, from its letter. 0 is that of the session.
pub fn compression_name(method: u8) -> Option<&'static str> {
    COMPRESSIONS.iter().find(|(letter, _)| *letter == method).map(|(_, name)| *name)
}

/// Whether the values of a type can be kept out of their row.
fn is_toastable(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    Ok(get_typstorage(s, type_oid)? != TYPSTORAGE_PLAIN)
}

/// The compression a command gives to a column of a type.
pub fn compression_method(s: &mut Session, type_oid: Oid, name: Option<&str>) -> SqlResult<u8> {
    let Some(name) = name.filter(|name| *name != "default") else { return Ok(0) };
    if !is_toastable(s, type_oid)? {
        let of = format_type_be(s, type_oid)?;
        let text = format!("column data type {of} does not support compression");
        return Err(SqlError::unsupported(text));
    }
    match COMPRESSIONS.iter().find(|(_, known)| *known == name) {
        Some((letter, _)) => Ok(*letter),
        None => {
            let text = format!("invalid compression method \"{name}\"");
            Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text))
        }
    }
}

/// The way of keeping its long values a command gives to a column of a type.
pub fn storage_mode(s: &mut Session, type_oid: Oid, name: &str) -> SqlResult<u8> {
    let storage = match name.to_ascii_lowercase().as_str() {
        "plain" => TYPSTORAGE_PLAIN,
        "external" => TYPSTORAGE_EXTERNAL,
        "extended" => TYPSTORAGE_EXTENDED,
        "main" => TYPSTORAGE_MAIN,
        "default" => get_typstorage(s, type_oid)?,
        _ => {
            let text = format!("invalid storage type \"{name}\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        }
    };
    if storage != TYPSTORAGE_PLAIN && !is_toastable(s, type_oid)? {
        let of = format_type_be(s, type_oid)?;
        let text = format!("column data type {of} can only have storage PLAIN");
        return Err(SqlError::unsupported(text));
    }
    Ok(storage)
}

/// The name of a way of keeping the long values.
pub fn storage_name(storage: u8) -> &'static str {
    match storage {
        TYPSTORAGE_PLAIN => "PLAIN",
        TYPSTORAGE_EXTERNAL => "EXTERNAL",
        TYPSTORAGE_EXTENDED => "EXTENDED",
        TYPSTORAGE_MAIN => "MAIN",
        _ => "???",
    }
}

/// The name of a type a command already knows.
pub(crate) fn known_type(type_oid: Oid, typmod: i32) -> TypeName {
    TypeName { type_oid, typemod: typmod, location: -1, ..TypeName::default() }
}

/// The type of a column of a command and its modifier.
pub(crate) fn column_type(s: &mut Session, column: &ColumnDef) -> SqlResult<(Oid, i32)> {
    let Some(name) = &column.type_name else {
        return Err(SqlError::internal(format!("column \"{}\" has no type", name_of(column))));
    };
    typename_type_id_and_mod(s, name, None)
}

pub(crate) fn name_of(column: &ColumnDef) -> &str {
    column.colname.as_deref().unwrap_or_default()
}

/// The columns of a list of definitions, which holds nothing else.
pub(crate) fn definitions(list: &[Node]) -> SqlResult<Vec<ColumnDef>> {
    let mut out = Vec::with_capacity(list.len());
    for node in list {
        let Node::ColumnDef(column) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        out.push((**column).clone());
    }
    Ok(out)
}

/// The row a column will have in the catalogs, without its relation and its number.
pub fn build_column(s: &mut Session, definition: &ColumnDef) -> SqlResult<PgAttribute> {
    let name = name_of(definition);
    let (type_oid, typmod) = column_type(s, definition)?;
    let user = s.user;
    let allowed = object_check(s, PgType::CATALOG, type_oid, user, ACL_USAGE)?;
    if allowed != AclResult::Ok {
        return Err(denied_type(s, allowed, type_oid)?);
    }
    let collation = column_def_collation(s, definition, type_oid, None)?;
    let written = definition.type_name.as_deref();
    let Ok(dimensions) = i16::try_from(written.map_or(0, |t| t.array_bounds.len())) else {
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too many array dimensions"));
    };
    if written.is_some_and(|t| t.setof) {
        let text = format!("column \"{name}\" cannot be declared SETOF");
        return Err(SqlError::new(states::INVALID_TABLE_DEFINITION, text));
    }
    let of = get_type(s, type_oid)?;
    let compression = compression_method(s, type_oid, definition.compression.as_deref())?;
    let storage = match (definition.storage, &definition.storage_name) {
        (0, Some(name)) => storage_mode(s, type_oid, name)?,
        (0, None) => of.typstorage,
        (storage, _) => storage,
    };
    Ok(PgAttribute {
        attname: name.to_owned(),
        atttypid: type_oid,
        attlen: of.typlen,
        atttypmod: typmod,
        attndims: dimensions,
        attbyval: of.typbyval,
        attalign: of.typalign,
        attstorage: storage,
        attcompression: compression,
        attnotnull: definition.is_not_null,
        attidentity: definition.identity,
        attgenerated: definition.generated,
        attislocal: definition.is_local,
        attinhcount: definition.inhcount,
        attcollation: collation,
        ..PgAttribute::default()
    })
}

/// Notes in a column that it has no nulls. `false` when it was noted already.
pub(crate) fn set_not_null(s: &mut Session, table: Oid, number: i16) -> SqlResult<bool> {
    let mut form = column(s, table, number)?;
    if form.attnotnull {
        return Ok(false);
    }
    form.attnotnull = true;
    save(s, &form)?;
    Ok(true)
}
