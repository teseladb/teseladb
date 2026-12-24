//! `array_agg`, over values and over arrays.

use teseladb_rel_core::array::{Array, MAX_ELEMENTS};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{
    arg_type, check_dimensions, empty, put_together, subscript_error, take_apart, too_many,
};
use crate::support::agg::{other_state, set_state, state, state_or};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_agg_transfn", array_agg_transfn),
        ("array_agg_combine", array_agg_combine),
        ("array_agg_serialize", serialize),
        ("array_agg_deserialize", deserialize),
        ("array_agg_finalfn", array_agg_finalfn),
        ("array_agg_array_transfn", array_agg_array_transfn),
        ("array_agg_array_combine", array_agg_array_combine),
        ("array_agg_array_serialize", serialize),
        ("array_agg_array_deserialize", deserialize),
        ("array_agg_array_finalfn", array_agg_array_finalfn),
    ]);
}

/// The values so far. Those of `array_agg` of a value have no dimensions until the end.
#[derive(Clone)]
struct Built(Array);

fn array_agg_transfn(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let element = arg_type(call, 1)?;
    let value = call.arg_opt(1).cloned();
    let built = state_or(call, || Built(empty(element)))?;
    if built.0.values.len() >= MAX_ELEMENTS {
        return Err(too_many());
    }
    built.0.values.push(value);
    Ok(None)
}

fn array_agg_combine(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(second) = other_state::<Built>(call)? else { return Ok(None) };
    match state::<Built>(call)? {
        None => set_state(call, second)?,
        Some(first) => first.0.values.extend(second.0.values),
    }
    Ok(None)
}

/// Writes a state as an array: the nodes share the layout of every type.
fn serialize(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(Built(array)) = state::<Built>(call)? else { return Ok(None) };
    let mut array = array.clone();
    if array.lengths.is_empty() {
        array = Array::vector(array.element, array.values);
    }
    put_together(s, &array).map(Some)
}

fn deserialize(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut array, _) = take_apart(s, call.arg(0)?)?;
    if &*call.info.source == "array_agg_deserialize" {
        (array.lengths, array.lower) = (vec![], vec![]);
    }
    set_state(call, Built(array))?;
    Ok(None)
}

fn array_agg_finalfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(Built(array)) = state::<Built>(call)? else { return Ok(None) };
    let array = Array::vector(array.element, array.values.clone());
    put_together(s, &array).map(Some)
}

#[cold]
fn different() -> SqlError {
    subscript_error("cannot accumulate arrays of different dimensionality")
}

fn array_agg_array_transfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    arg_type(call, 1)?;
    let Some(value) = call.arg_opt(1).cloned() else {
        return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "cannot accumulate null arrays"));
    };
    let (part, _) = take_apart(s, &value)?;
    let built = state_or(call, || Built(empty(part.element)))?;
    if part.lengths.is_empty() {
        return Err(subscript_error("cannot accumulate empty arrays"));
    }
    let array = &mut built.0;
    if array.lengths.is_empty() {
        check_dimensions(part.lengths.len() + 1)?;
        array.lengths = std::iter::once(0).chain(part.lengths.iter().copied()).collect();
        array.lower = std::iter::once(1).chain(part.lower.iter().copied()).collect();
    } else if array.lengths[1..] != part.lengths[..] || array.lower[1..] != part.lower[..] {
        return Err(different());
    }
    if array.values.len() + part.values.len() > MAX_ELEMENTS {
        return Err(too_many());
    }
    array.lengths[0] += 1;
    array.values.extend(part.values);
    Ok(None)
}

fn array_agg_array_combine(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(Built(second)) = other_state::<Built>(call)? else { return Ok(None) };
    let Some(Built(first)) = state::<Built>(call)? else {
        set_state(call, Built(second))?;
        return Ok(None);
    };
    if second.values.is_empty() {
        return Ok(None);
    }
    if first.lengths.len() != second.lengths.len()
        || first.lengths[1..] != second.lengths[1..]
        || first.lower[1..] != second.lower[1..]
    {
        return Err(different());
    }
    if first.values.len() + second.values.len() > MAX_ELEMENTS {
        return Err(too_many());
    }
    first.lengths[0] += second.lengths[0];
    first.values.extend(second.values);
    Ok(None)
}

fn array_agg_array_finalfn(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(Built(array)) = state::<Built>(call)? else { return Ok(None) };
    let array = array.clone();
    put_together(s, &array).map(Some)
}
