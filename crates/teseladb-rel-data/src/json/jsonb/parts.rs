//! The functions of `jsonb` that take a part of a document out of it.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlResult};

use super::build::Tree;
use super::container::{Container, Item};
use super::text::pretty;
use crate::json::get::{invalid, key_value_rows};
use crate::support::next_of;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("jsonb_object_keys", |_, call| next_of(call, keys)),
        ("jsonb_object_field", |_, call| part(field(call)?, false)),
        ("jsonb_object_field_text", |_, call| part(field(call)?, true)),
        ("jsonb_array_element", |_, call| part(element(call)?, false)),
        ("jsonb_array_element_text", |_, call| part(element(call)?, true)),
        ("jsonb_array_length", |_, call| {
            let root = Container::new(call.arg(0)?)?;
            if root.is_scalar() {
                return Err(invalid("cannot get array length of a scalar"));
            }
            if !root.is_array() {
                return Err(invalid("cannot get array length of a non-array"));
            }
            Ok(Some((root.len() as i32).into()))
        }),
        ("jsonb_each", |s, call| next_of(call, |call| each(s, call, "jsonb_each", false))),
        ("jsonb_each_text", |s, call| next_of(call, |call| each(s, call, "jsonb_each_text", true))),
        ("jsonb_array_elements", |_, call| next_of(call, |call| elements(call, false))),
        ("jsonb_array_elements_text", |_, call| next_of(call, |call| elements(call, true))),
        ("jsonb_pretty", |_, call| Ok(Some(pretty(Container::new(call.arg(0)?)?)?.into()))),
    ]);
}

/// A part as a document, or as its text: then a null is a null.
pub(super) fn part(item: Option<Item<'_>>, as_text: bool) -> SqlResult<Option<Datum>> {
    match item {
        None => Ok(None),
        Some(Item::Null) if as_text => Ok(None),
        Some(item) if as_text => Ok(Some(item.to_text()?.into())),
        Some(item) => Tree::from(item).to_datum().map(Some),
    }
}

fn field<'a>(call: &FnCall<'a>) -> SqlResult<Option<Item<'a>>> {
    let args: &'a [Option<Datum>] = call.args;
    let [Some(document), Some(key), ..] = args else { return Ok(None) };
    let root = Container::new(document)?;
    Ok(if root.is_object() { root.find(key.as_bytes()?) } else { None })
}

fn element<'a>(call: &FnCall<'a>) -> SqlResult<Option<Item<'a>>> {
    let args: &'a [Option<Datum>] = call.args;
    let [Some(document), Some(at), ..] = args else { return Ok(None) };
    let root = Container::new(document)?;
    if !root.is_array() {
        return Ok(None);
    }
    Ok(place(at.as_i32()?, root.len()).and_then(|at| root.get(at)))
}

/// A place that may be counted from the end.
pub(super) fn place(at: i32, length: usize) -> Option<usize> {
    let at = i64::from(at);
    usize::try_from(if at < 0 { at + length as i64 } else { at }).ok()
}

fn keys(
    call: &mut FnCall<'_>,
) -> SqlResult<impl Iterator<Item = SqlResult<Option<Datum>>> + use<>> {
    let root = Container::new(call.arg(0)?)?;
    if root.is_scalar() {
        return Err(invalid("cannot call jsonb_object_keys on a scalar"));
    }
    if root.is_array() {
        return Err(invalid("cannot call jsonb_object_keys on an array"));
    }
    let keys: Vec<_> = root.pairs().map(|(key, _)| Ok(Some(Datum::bytes(key)))).collect();
    Ok(keys.into_iter())
}

fn each(
    s: &mut Session,
    call: &FnCall<'_>,
    function: &str,
    as_text: bool,
) -> SqlResult<std::vec::IntoIter<SqlResult<Option<Datum>>>> {
    let root = Container::new(call.arg(0)?)?;
    if !root.is_object() {
        return Err(invalid(format!("cannot call {function} on a non-object")));
    }
    let pairs = root.pairs().map(|(key, item)| Ok((Datum::bytes(key), part(Some(item), as_text)?)));
    let pairs = pairs.collect::<SqlResult<Vec<_>>>()?;
    key_value_rows(s, if as_text { t::TEXTOID } else { t::JSONBOID }, pairs)
}

fn elements(
    call: &FnCall<'_>,
    as_text: bool,
) -> SqlResult<std::vec::IntoIter<SqlResult<Option<Datum>>>> {
    let root = Container::new(call.arg(0)?)?;
    if root.is_scalar() {
        return Err(invalid("cannot extract elements from a scalar"));
    }
    if !root.is_array() {
        return Err(invalid("cannot extract elements from an object"));
    }
    let values: Vec<_> = root.elements().map(|item| part(Some(item), as_text)).collect();
    Ok(values.into_iter())
}
