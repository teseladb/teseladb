//! Translated from parser/parse_type.c of the reference (see NOTICE). From the name of a type to the type.
//!
//! `text` is the statement the places are of; without it the errors have no position.

use teseladb_rel_catalog::forms::PgType;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_array_type, get_attnum, get_atttype, get_oid, get_typcollation, get_type,
    get_type_io_param,
};
use teseladb_rel_catalog::namespace::{
    Lookup, by_name, fetch_search_path, find_in_path, is_temp_namespace, lookup_explicit_namespace,
    name_list_to_string, qualified_name, range_var_relid,
};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_collation, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ColumnDef, Node, RangeVar, TypeName};

use super::place;
use crate::grammar::raw_parse;
use crate::lexer::is_space;
use teseladb_rel_nodes::hooks::RawParseMode;

/// The name of the column a `%TYPE` is of, and its relation.
fn column_reference(name: &TypeName, text: Option<&str>) -> SqlResult<(RangeVar, String)> {
    let few = |how: &str| {
        let names = name_list_to_string(&name.names);
        let message = format!("improper %TYPE reference (too {how} dotted names): {names}");
        place(SqlError::new(states::SYNTAX_ERROR, message), text, name.location)
    };
    let part = |n: &Node| n.as_string().map(str::to_owned);
    let (database, schema, relation, field) = match &name.names[..] {
        [] | [_] => return Err(few("few")),
        [relation, field] => (None, None, relation, field),
        [schema, relation, field] => (None, part(schema), relation, field),
        [database, schema, relation, field] => (part(database), part(schema), relation, field),
        _ => return Err(few("many")),
    };
    let relation = RangeVar {
        catalogname: database,
        schemaname: schema,
        relname: part(relation),
        inh: true,
        relpersistence: teseladb_rel_core::ids::pg_class::RELPERSISTENCE_PERMANENT,
        location: name.location,
        ..RangeVar::default()
    };
    Ok((relation, part(field).unwrap_or_default()))
}

fn column_type(
    s: &mut Session,
    name: &TypeName,
    missing_ok: bool,
    text: Option<&str>,
) -> SqlResult<Oid> {
    let (relation, field) = column_reference(name, text)?;
    let oid = range_var_relid(s, &relation, Lookup { missing_ok, ..Lookup::default() }, None)?;
    let number = get_attnum(s, oid, &field)?;
    if number == 0 {
        if missing_ok {
            return Ok(Oid::INVALID);
        }
        let relation = relation.relname.unwrap_or_default();
        let message = format!("column \"{field}\" of relation \"{relation}\" does not exist");
        return Err(place(SqlError::new(states::UNDEFINED_COLUMN, message), text, name.location));
    }
    let found = get_atttype(s, oid, number)?;
    let message = format!(
        "type reference {} converted to {}",
        type_name_to_string(s, name)?,
        format_type_be(s, found)?
    );
    s.notice(SqlError::notice(message));
    Ok(found)
}

/// The first type of the path with a name; without `temp_ok`, not one of the temporary schema.
fn type_in_path(s: &mut Session, name: &str, temp_ok: bool) -> SqlResult<Oid> {
    if temp_ok {
        return find_in_path(s, pg_type::TYPE_RELATION_ID, &[], name);
    }
    for schema in fetch_search_path(s, true)? {
        if is_temp_namespace(s, schema) {
            continue;
        }
        let oid = get_oid(s, CacheId::Typenamensp, &[name.into(), schema.into()])?;
        if oid.is_valid() {
            return Ok(oid);
        }
    }
    Ok(Oid::INVALID)
}

/// The type of a name with its modifier, or `None`. The type can be only a shell: the caller has to look.
///
/// Without `temp_ok` the types of the temporary schema do not count, for a caller that does not know whether the name is
/// that of a type.
pub fn lookup_type_name(
    s: &mut Session,
    name: &TypeName,
    temp_ok: bool,
    missing_ok: bool,
    text: Option<&str>,
) -> SqlResult<Option<(PgType, i32)>> {
    let oid = if name.names.is_empty() {
        name.type_oid
    } else if name.pct_type {
        column_type(s, name, missing_ok, text)?
    } else {
        let written = qualified_name(s, &name.names)?;
        let oid = match &written.schema {
            Some(schema) => {
                let schema = lookup_explicit_namespace(s, schema, missing_ok)
                    .map_err(|e| place(e, text, name.location))?;
                match schema.is_valid() {
                    true => {
                        let keys = [written.name.into(), schema.into()];
                        get_oid(s, CacheId::Typenamensp, &keys)?
                    }
                    false => Oid::INVALID,
                }
            }
            None => type_in_path(s, &written.name, temp_ok)?,
        };
        match name.array_bounds.is_empty() {
            true => oid,
            false => get_array_type(s, oid)?,
        }
    };
    if !oid.is_valid() {
        return Ok(None);
    }
    let form = get_type(s, oid)?;
    let typmod = type_modifier(s, name, &form, text)?;
    Ok(Some((form, typmod)))
}

fn undefined(
    s: &mut Session,
    name: &TypeName,
    what: &str,
    text: Option<&str>,
) -> SqlResult<SqlError> {
    let message = format!("type \"{}\" {what}", type_name_to_string(s, name)?);
    Ok(place(SqlError::new(states::UNDEFINED_OBJECT, message), text, name.location))
}

/// The type of a name, which can be a shell; the invalid identifier when there is none and it may be missing.
pub fn lookup_type_name_oid(
    s: &mut Session,
    name: &TypeName,
    missing_ok: bool,
    text: Option<&str>,
) -> SqlResult<Oid> {
    match lookup_type_name(s, name, true, missing_ok, text)? {
        Some((form, _)) => Ok(form.oid),
        None if missing_ok => Ok(Oid::INVALID),
        None => Err(undefined(s, name, "does not exist", text)?),
    }
}

/// The type of a name with its modifier. It has to be there and to be defined.
pub fn typename_type(
    s: &mut Session,
    name: &TypeName,
    text: Option<&str>,
) -> SqlResult<(PgType, i32)> {
    let Some(found) = lookup_type_name(s, name, true, false, text)? else {
        return Err(undefined(s, name, "does not exist", text)?);
    };
    if !found.0.typisdefined {
        return Err(undefined(s, name, "is only a shell", text)?);
    }
    Ok(found)
}

/// The identifier of the type of a name and its modifier.
pub fn typename_type_id_and_mod(
    s: &mut Session,
    name: &TypeName,
    text: Option<&str>,
) -> SqlResult<(Oid, i32)> {
    typename_type(s, name, text).map(|(form, typmod)| (form.oid, typmod))
}

/// The text of a modifier: a number, a string or a name.
fn modifier_text(node: &Node) -> Option<String> {
    match node {
        Node::A_Const(c) => match &c.val {
            Node::Integer(n) => Some(n.to_string()),
            Node::Float(text) | Node::String(text) => Some(text.clone()),
            _ => None,
        },
        Node::ColumnRef(c) => match &c.fields[..] {
            [Node::String(name)] => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn type_modifier(
    s: &mut Session,
    name: &TypeName,
    form: &PgType,
    text: Option<&str>,
) -> SqlResult<i32> {
    if name.typmods.is_empty() {
        return Ok(name.typemod);
    }
    let refused =
        |message: String| place(SqlError::new(states::SYNTAX_ERROR, message), text, name.location);
    if !form.typisdefined {
        let name = type_name_to_string(s, name)?;
        return Err(refused(format!(
            "type modifier cannot be specified for shell type \"{name}\""
        )));
    }
    if !form.typmodin.is_valid() {
        let name = type_name_to_string(s, name)?;
        return Err(refused(format!("type modifier is not allowed for type \"{name}\"")));
    }
    let mut values = Vec::with_capacity(name.typmods.len());
    for node in &name.typmods {
        let Some(value) = modifier_text(node) else {
            let message = "type modifiers must be simple constants or identifiers";
            return Err(refused(message.to_owned()));
        };
        values.push(Some(Datum::from(value)));
    }
    let layout = ElementLayout::builtin(pg_type::CSTRINGOID)
        .ok_or_else(|| SqlError::internal("the layout of cstring is missing"))?;
    let array = Array::vector(pg_type::CSTRINGOID, values).to_datum(layout)?;
    let result = s
        .call(form.typmodin, Oid::INVALID, &[Some(array)])
        .map_err(|e| place(e, text, name.location))?;
    match result {
        Some(typmod) => typmod.as_i32(),
        None => Err(returned_null(form.typmodin)),
    }
}

fn returned_null(function: Oid) -> SqlError {
    SqlError::internal(format!("function {function} returned NULL"))
}

/// The name of a type as it was written, for a message. It does not have to be of any type.
pub fn type_name_to_string(s: &mut Session, name: &TypeName) -> SqlResult<String> {
    if name.names.is_empty() {
        let of = format_type_be(s, name.type_oid)?;
        return Ok(of + suffix(name));
    }
    Ok(type_text(name))
}

fn suffix(name: &TypeName) -> &'static str {
    match (name.pct_type, name.array_bounds.is_empty()) {
        (false, true) => "",
        (true, true) => "%TYPE",
        (false, false) => "[]",
        (true, false) => "%TYPE[]",
    }
}

/// The same for a name read from a text, which always has its words.
pub fn type_text(name: &TypeName) -> String {
    name_list_to_string(&name.names) + suffix(name)
}

/// The type of a name and its modifier, also one that is only declared; `None` when there is no such type.
pub fn find_type(s: &mut Session, name: &TypeName) -> SqlResult<Option<(Oid, i32)>> {
    let found = lookup_type_name(s, name, true, false, None)?;
    Ok(found.map(|(form, typmod)| (form.oid, typmod)))
}

/// The names of some types, between commas.
pub fn type_name_list_to_string(s: &mut Session, names: &[Node]) -> SqlResult<String> {
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let Node::TypeName(name) = name else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", name.tag())));
        };
        out.push(type_name_to_string(s, name)?);
    }
    Ok(out.join(","))
}

/// A collation by its name.
pub fn lookup_collation(
    s: &mut Session,
    names: &[Node],
    text: Option<&str>,
    location: i32,
) -> SqlResult<Oid> {
    by_name(s, pg_collation::COLLATION_RELATION_ID, names, false)
        .map_err(|e| place(e, text, location))
}

/// The collation of a column in definition, once its type is known.
pub fn column_def_collation(
    s: &mut Session,
    column: &ColumnDef,
    type_oid: Oid,
    text: Option<&str>,
) -> SqlResult<Oid> {
    let of_type = get_typcollation(s, type_oid)?;
    let (collation, location) = match &column.coll_clause {
        Some(clause) => {
            (lookup_collation(s, &clause.collname, text, clause.location)?, clause.location)
        }
        None if column.coll_oid.is_valid() => (column.coll_oid, column.location),
        None => (of_type, column.location),
    };
    if collation.is_valid() && !of_type.is_valid() {
        let name = format_type_be(s, type_oid)?;
        let message = format!("collations are not supported by type {name}");
        return Err(place(SqlError::new(states::DATATYPE_MISMATCH, message), text, location));
    }
    Ok(collation)
}

/// The value of a type a text stands for. A null text goes to the function of the type only if it takes nulls.
pub fn string_type_datum(
    s: &mut Session,
    form: &PgType,
    text: Option<&str>,
    typmod: i32,
) -> SqlResult<Option<Datum>> {
    let args = [text.map(Datum::from), Some(get_type_io_param(form).into()), Some(typmod.into())];
    let value = s.call(form.typinput, Oid::INVALID, &args)?;
    match (text, &value) {
        (Some(_), None) => {
            Err(SqlError::internal(format!("input function {} returned NULL", form.typinput)))
        }
        (None, Some(_)) => {
            Err(SqlError::internal(format!("input function {} returned non-NULL", form.typinput)))
        }
        _ => Ok(value),
    }
}

/// The name of a type in a text, such as `character varying(32)`.
pub fn string_to_type_name(s: &Session, text: &str) -> SqlResult<TypeName> {
    let invalid = || SqlError::new(states::SYNTAX_ERROR, format!("invalid type name \"{text}\""));
    if text.bytes().all(is_space) {
        return Err(invalid());
    }
    let nodes = raw_parse(s, text, RawParseMode::TypeName)
        .map_err(|e| e.within(format!("invalid type name \"{text}\"")))?;
    match nodes.into_iter().next() {
        Some(Node::TypeName(name)) if !name.setof => Ok(*name),
        _ => Err(invalid()),
    }
}

/// The type and the modifier in a text. With `missing_ok` a schema that does not exist gives the error of the type, which
/// the caller can take for an answer.
pub fn parse_type_string(s: &mut Session, text: &str, missing_ok: bool) -> SqlResult<(Oid, i32)> {
    let name = string_to_type_name(s, text)?;
    match lookup_type_name(s, &name, true, missing_ok, None)? {
        None => Err(undefined(s, &name, "does not exist", None)?),
        Some((form, _)) if !form.typisdefined => Err(undefined(s, &name, "is only a shell", None)?),
        Some((form, typmod)) => Ok((form.oid, typmod)),
    }
}
