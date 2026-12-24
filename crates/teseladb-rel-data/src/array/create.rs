//! `array_fill`.

use teseladb_rel_core::array::{Array, count};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{
    check_bounds, check_dimensions, empty, put_together, subscript_error, take_apart, too_large,
};
use crate::support::MAX_VALUE;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[("array_fill", array_fill), ("array_fill_with_lower_bounds", array_fill)]);
}

#[cold]
fn null_error(message: &str) -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
}

/// The numbers of an array of one dimension.
fn numbers(s: &mut Session, value: &Datum) -> SqlResult<Vec<i32>> {
    let (array, _) = take_apart(s, value)?;
    if array.lengths.len() > 1 {
        return Err(subscript_error("wrong number of array subscripts")
            .detail("Dimension array must be one dimensional."));
    }
    let number = |v: &Option<Datum>| match v {
        Some(v) => v.as_i32(),
        None => Err(null_error("dimension values cannot be null")),
    };
    array.values.iter().map(number).collect()
}

fn array_fill(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let with_bounds = call.args.len() > 2;
    let nulls = || null_error("dimension array or low bound array cannot be null");
    let dims = call.arg_opt(1).ok_or_else(nulls)?;
    let bounds = if with_bounds { Some(call.arg_opt(2).ok_or_else(nulls)?) } else { None };
    let element = call.info.arg_types.first().copied().filter(|t| t.is_valid());
    let element =
        element.ok_or_else(|| SqlError::internal("could not determine data type of input"))?;
    let lengths = numbers(s, dims)?;
    check_dimensions(lengths.len())?;
    let lower = match bounds {
        Some(bounds) => numbers(s, bounds)?,
        None => vec![1; lengths.len()],
    };
    if lower.len() != lengths.len() {
        return Err(subscript_error("wrong number of array subscripts")
            .detail("Low bound array has different size than dimensions array."));
    }
    let total = count(&lengths)?;
    check_bounds(&lengths, &lower)?;
    if total == 0 {
        return put_together(s, &empty(element)).map(Some);
    }
    let value = call.arg_opt(0).cloned();
    if let Some(Datum::Bytes(bytes)) = &value
        && bytes.len().checked_mul(total).is_none_or(|n| n > MAX_VALUE)
    {
        return Err(too_large(MAX_VALUE));
    }
    put_together(s, &Array { element, lengths, lower, values: vec![value; total] }).map(Some)
}
