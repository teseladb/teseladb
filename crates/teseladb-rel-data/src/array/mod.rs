//! Arrays (030 FR-001). Translated from utils/adt/{arrayfuncs,array_userfuncs,arraysubs,arrayutils}.c of the reference
//! (see NOTICE).

pub mod access;
pub mod agg;
pub mod compare;
pub mod create;
pub mod io;
pub mod search;
pub mod subscript;
pub mod user;

use teseladb_rel_core::array::{Array, MAX_DIMENSIONS, MAX_ELEMENTS, count};
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::support::MAX_VALUE;

/// Adds the functions.
pub fn register(table: &mut FnTable) {
    io::register(table);
    access::register(table);
    compare::register(table);
    create::register(table);
    search::register(table);
    subscript::register(table);
    user::register(table);
    agg::register(table);
}

/// The type of the elements an array says it has.
pub fn element_type(value: &Datum) -> SqlResult<Oid> {
    let header = value.as_bytes()?.get(8..12).and_then(|b| b.try_into().ok());
    header.map(|b| Oid(u32::from_le_bytes(b))).ok_or_else(|| {
        SqlError::new(states::DATA_CORRUPTED, "an array ends before its header does")
    })
}

/// An array taken apart, with the layout of its elements.
pub fn take_apart(s: &mut Session, value: &Datum) -> SqlResult<(Array, ElementLayout)> {
    let element = element_type(value)?;
    let layout = layout_of(s, element)?;
    Ok((Array::from_datum(value, layout)?, layout))
}

/// The layout of the values of a type.
pub fn layout_of(s: &mut Session, type_oid: Oid) -> SqlResult<ElementLayout> {
    match ElementLayout::builtin(type_oid) {
        Some(layout) => Ok(layout),
        None => Ok(s.type_info(type_oid)?.layout),
    }
}

/// The values of an array that are not null, such as those of a `text[]`.
pub fn elements(s: &mut Session, value: &Datum) -> SqlResult<Vec<Option<Datum>>> {
    Ok(take_apart(s, value)?.0.values)
}

/// An array without elements.
pub fn empty(element: Oid) -> Array {
    Array { element, lengths: vec![], lower: vec![], values: vec![] }
}

/// The array as a value.
pub fn put_together(s: &mut Session, array: &Array) -> SqlResult<Datum> {
    let layout = layout_of(s, array.element)?;
    to_value(array, layout)
}

/// The array as a value, no larger than a value can be.
pub fn to_value(array: &Array, layout: ElementLayout) -> SqlResult<Datum> {
    let value = array.to_datum(layout)?;
    if value.as_bytes()?.len() > MAX_VALUE { Err(too_large(MAX_VALUE)) } else { Ok(value) }
}

/// A `text[]` of one dimension.
pub fn text_array(values: Vec<Option<Datum>>) -> SqlResult<Datum> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    to_value(&Array::vector(pg_type::TEXTOID, values), layout)
}

/// An array from its parts, which are checked.
pub fn construct(
    element: Oid,
    lengths: Vec<i32>,
    lower: Vec<i32>,
    values: Vec<Option<Datum>>,
) -> SqlResult<Array> {
    check_dimensions(lengths.len())?;
    let total = count(&lengths)?;
    check_bounds(&lengths, &lower)?;
    if total == 0 {
        return Ok(empty(element));
    }
    Ok(Array { element, lengths, lower, values })
}

pub(crate) fn check_dimensions(count: usize) -> SqlResult<()> {
    if count <= MAX_DIMENSIONS {
        return Ok(());
    }
    Err(SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!(
            "number of array dimensions ({count}) exceeds the maximum allowed ({MAX_DIMENSIONS})"
        ),
    ))
}

pub(crate) fn check_bounds(lengths: &[i32], lower: &[i32]) -> SqlResult<()> {
    match lengths.iter().zip(lower).find(|(length, lower)| length.checked_add(**lower).is_none()) {
        None => Ok(()),
        Some((_, lower)) => Err(SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            format!("array lower bound is too large: {lower}"),
        )),
    }
}

#[cold]
pub(crate) fn too_large(limit: usize) -> SqlError {
    SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!("array size exceeds the maximum allowed ({limit})"),
    )
}

#[cold]
pub(crate) fn too_many() -> SqlError {
    too_large(MAX_ELEMENTS)
}

#[cold]
pub(crate) fn subscript_error(message: &str) -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message)
}

/// The type an argument of a call has.
pub(crate) fn arg_type(call: &FnCall<'_>, n: usize) -> SqlResult<Oid> {
    call.info.arg_types.get(n).copied().filter(|t| t.is_valid()).ok_or_else(|| {
        SqlError::new(states::INVALID_PARAMETER_VALUE, "could not determine input data type")
    })
}

#[cfg(test)]
mod tests;
