//! Looking for elements: positions, removal, change and the bucket of a value.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{empty, put_together, subscript_error, take_apart, to_value};
use crate::support::Func;
use crate::support::typcache::{need_cmp, need_eq};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_position", array_position),
        ("array_position_start", array_position),
        ("array_positions", array_positions),
        ("array_remove", |s, c| replace(s, c, true)),
        ("array_replace", |s, c| replace(s, c, false)),
        ("width_bucket_array", width_bucket_array),
    ]);
}

fn one_dimension(array: &Array) -> SqlResult<()> {
    if array.lengths.len() <= 1 {
        return Ok(());
    }
    Err(SqlError::unsupported("searching for elements in multidimensional arrays is not supported"))
}

fn array_position(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(array) = call.arg_opt(0) else { return Ok(None) };
    let (array, _) = take_apart(s, array)?;
    one_dimension(&array)?;
    let Some(lower) = array.lower.first().copied() else { return Ok(None) };
    let wanted = call.arg_opt(1);
    if wanted.is_none() && array.values.iter().all(Option::is_some) {
        return Ok(None);
    }
    let first = if call.args.len() == 3 {
        let start = call.arg_opt(2).ok_or_else(|| {
            SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "initial position must not be null")
        })?;
        start.as_i32()?
    } else {
        lower
    };
    let eq = need_eq(s, array.element)?;
    let mut eq = Func::new(s, eq)?;
    for (position, value) in (lower..).zip(&array.values).filter(|(p, _)| *p >= first) {
        let found = match (wanted, value) {
            (None, None) => true,
            (Some(wanted), Some(value)) => eq.test(s, call.collation, wanted, value)?,
            _ => false,
        };
        if found {
            return Ok(Some(position.into()));
        }
    }
    Ok(None)
}

fn array_positions(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(array) = call.arg_opt(0) else { return Ok(None) };
    let (array, _) = take_apart(s, array)?;
    one_dimension(&array)?;
    let wanted = call.arg_opt(1);
    let mut positions = Vec::new();
    let lower = array.lower.first().copied().unwrap_or(1);
    let eq = need_eq(s, array.element)?;
    let mut eq = Func::new(s, eq)?;
    for (position, value) in (lower..).zip(&array.values) {
        let found = match (wanted, value) {
            (None, None) => true,
            (Some(wanted), Some(value)) => eq.test(s, call.collation, wanted, value)?,
            _ => false,
        };
        if found {
            positions.push(Some(position.into()));
        }
    }
    put_together(s, &Array::vector(pg_type::INT4OID, positions)).map(Some)
}

/// `array_remove` and `array_replace`.
fn replace(s: &mut Session, call: &mut FnCall<'_>, remove: bool) -> SqlResult<Option<Datum>> {
    let Some(value) = call.arg_opt(0) else { return Ok(None) };
    let (array, layout) = take_apart(s, value)?;
    let (search, new) = (call.arg_opt(1), call.arg_opt(2));
    if array.values.is_empty() {
        return Ok(Some(value.clone()));
    }
    if remove && array.lengths.len() > 1 {
        return Err(SqlError::unsupported(
            "removing elements from multidimensional arrays is not supported",
        ));
    }
    let eq = need_eq(s, array.element)?;
    let mut eq = Func::new(s, eq)?;
    let mut changed = false;
    let mut values = Vec::with_capacity(array.values.len());
    for element in array.values {
        let found = match (&element, search) {
            (None, None) => true,
            (Some(element), Some(search)) => eq.test(s, call.collation, element, search)?,
            _ => false,
        };
        changed |= found;
        if !found {
            values.push(element);
        } else if !remove {
            values.push(new.cloned());
        }
    }
    if !changed {
        return Ok(Some(value.clone()));
    }
    if values.is_empty() {
        return to_value(&empty(array.element), layout).map(Some);
    }
    let lengths = if remove { vec![values.len() as i32] } else { array.lengths };
    to_value(&Array { element: array.element, lengths, lower: array.lower, values }, layout)
        .map(Some)
}

fn width_bucket_array(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let operand = call.arg(0)?;
    let (thresholds, _) = take_apart(s, call.arg(1)?)?;
    if thresholds.lengths.len() > 1 {
        return Err(subscript_error("thresholds must be one-dimensional array"));
    }
    if thresholds.values.iter().any(Option::is_none) {
        return Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "thresholds array must not contain NULLs",
        ));
    }
    let cmp = need_cmp(s, thresholds.element)?;
    let mut cmp = Func::new(s, cmp)?;
    let (mut left, mut right) = (0, thresholds.values.len());
    while left < right {
        let middle = (left + right) / 2;
        let Some(value) = &thresholds.values[middle] else { break };
        if cmp.compare(s, call.collation, operand, value)? < 0 {
            right = middle;
        } else {
            left = middle + 1;
        }
    }
    Ok(Some((left as i32).into()))
}
