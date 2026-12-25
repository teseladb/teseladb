//! Translated from the functions of SQL of catalog/objectaddress.c of the reference (see NOTICE).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::*;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    Attribute, CacheId, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc,
    record,
};

use super::{description, identity, identity_text, object_type};
use crate::lsyscache::{get_namespace_name, get_typcollation, quote_identifier};
use crate::object::{ObjectAddress, property};
use crate::syscache::object_row;

fn address(call: &FnCall) -> SqlResult<ObjectAddress> {
    Ok(ObjectAddress { catalog: call.arg_oid(0)?, object: call.arg_oid(1)?, sub: call.arg_i32(2)? })
}

/// Whether the address is that of the rows of `pg_depend` that stand for a pinned object.
fn is_nothing(of: ObjectAddress) -> bool {
    !of.catalog.is_valid() && !of.object.is_valid()
}

fn describe_object(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let of = address(call)?;
    if is_nothing(of) {
        return Ok(None);
    }
    Ok(description(s, of, true)?.map(|t| t.as_str().into()))
}

/// A `record` with these columns.
pub(crate) fn composite(
    s: &mut Session,
    columns: &[(&str, Oid)],
    values: Vec<Option<Datum>>,
) -> SqlResult<Datum> {
    let mut list = Vec::with_capacity(columns.len());
    for (name, of) in columns {
        list.push(Attribute::new(name, *of, -1, get_typcollation(s, *of)?));
    }
    let desc = record::bless(s, &TupleDesc::new(list));
    record::form(s, &desc, Row(values))
}

fn text(value: Option<String>) -> Option<Datum> {
    value.map(|t| t.as_str().into())
}

fn identify_object(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let of = address(call)?;
    let (mut schema, mut name) = (None, None);
    if let Some(p) = property(of.catalog)
        && let Some(row) = object_row(s, of.catalog, of.object)?
    {
        schema = p.namespace_column().map(|c| row.oid(c)).transpose()?;
        if p.unique_name {
            let column = p.name_column();
            name = column.map(|c| Ok(quote_identifier(s, row.str(c)?))).transpose()?;
        }
    }
    let kind = object_type(s, of, true)?;
    let whole = identity_text(s, of, true)?;
    let schema = match schema.filter(|o| o.is_valid() && whole.is_some()) {
        Some(schema) => get_namespace_name(s, schema)?.map(|n| quote_identifier(s, &n)),
        None => None,
    };
    let name = name.filter(|_| whole.is_some());
    let values = vec![text(Some(kind)), text(schema), text(name), text(whole)];
    let columns = ["type", "schema", "name", "identity"].map(|n| (n, pg_type::TEXTOID));
    composite(s, &columns, values).map(Some)
}

/// An array of texts.
pub(super) fn text_array(values: Vec<String>) -> SqlResult<Datum> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let values = values.iter().map(|v| Some(v.as_str().into())).collect();
    Array::vector(pg_type::TEXTOID, values).to_datum(layout)
}

fn identify_as_address(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let of = address(call)?;
    let kind = object_type(s, of, true)?;
    let mut values = vec![text(Some(kind)), None, None];
    if let Some(found) = identity(s, of, true)? {
        values[1] = Some(text_array(found.names)?);
        values[2] = Some(text_array(found.args)?);
    }
    let columns = [
        ("type", pg_type::TEXTOID),
        ("object_names", pg_type::TEXTARRAYOID),
        ("object_args", pg_type::TEXTARRAYOID),
    ];
    composite(s, &columns, values).map(Some)
}

fn get_acl(s: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    let of = address(call)?;
    if is_nothing(of) {
        return Ok(None);
    }
    let catalog = match of.catalog {
        pg_largeobject::LARGE_OBJECT_RELATION_ID => {
            pg_largeobject_metadata::LARGE_OBJECT_METADATA_RELATION_ID
        }
        other => other,
    };
    let known = property(catalog)
        .ok_or_else(|| SqlError::internal(format!("unrecognized class ID: {catalog}")))?;
    let Some(column) = known.acl_column() else { return Ok(None) };
    if of.catalog == pg_class::RELATION_RELATION_ID && of.sub != 0 {
        return column_acl(s, of.object, of.sub as i16);
    }
    Ok(object_row(s, catalog, of.object)?.and_then(|r| r.get(column).cloned()))
}

fn column_acl(s: &mut Session, table: Oid, number: i16) -> SqlResult<Option<Datum>> {
    let row = s.lookup(CacheId::Attnum, &[table.into(), number.into()])?;
    let Some(row) = row else { return Ok(None) };
    if row.bool(pg_attribute::ATTISDROPPED)? {
        return Ok(None);
    }
    Ok(row.get(pg_attribute::ATTACL).cloned())
}

/// The functions of this module.
pub(super) fn functions() -> &'static [(&'static str, PgFn)] {
    &[
        ("pg_describe_object", describe_object),
        ("pg_identify_object", identify_object),
        ("pg_identify_object_as_address", identify_as_address),
        ("pg_get_acl", get_acl),
        ("pg_get_object_address", crate::object::written::get_object_address),
    ]
}
