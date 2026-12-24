//! Making an array from others: `||`, order and chance.

use std::cmp::Ordering;

use teseladb_rel_core::array::{Array, count};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::access::set_element;
use super::{
    arg_type, check_bounds, compare, element_type, empty, layout_of, subscript_error, take_apart,
    to_value,
};
use crate::support::sort::try_sort;
use crate::support::{Func, format_type, type_ops};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_append", array_append),
        ("array_prepend", array_prepend),
        ("array_cat", array_cat),
        ("array_shuffle", array_shuffle),
        ("array_sample", array_sample),
        ("array_reverse", array_reverse),
        ("array_sort", array_sort),
        ("array_sort_order", array_sort),
        ("array_sort_order_nulls_first", array_sort),
    ]);
}

/// An array argument; a null one is an array without elements.
fn array_or_empty(s: &mut Session, call: &FnCall<'_>, n: usize) -> SqlResult<Array> {
    if let Some(value) = call.arg_opt(n) {
        return Ok(take_apart(s, value)?.0);
    }
    let type_oid = arg_type(call, n)?;
    let element = s.type_info(type_oid)?.element;
    if !element.is_valid() {
        return Err(SqlError::new(states::DATATYPE_MISMATCH, "input data type is not an array"));
    }
    Ok(empty(element))
}

/// Adds an element at an end of an array of at most one dimension.
fn add(s: &mut Session, array: Array, value: Option<Datum>, first: bool) -> SqlResult<Datum> {
    let layout = layout_of(s, array.element)?;
    let (at, lower) = match (array.lengths.as_slice(), array.lower.as_slice()) {
        ([], _) => (Some(1), 1),
        ([_], [lower]) if first => (lower.checked_sub(1), *lower),
        ([length], [lower]) => (lower.checked_add(*length), *lower),
        _ => {
            return Err(SqlError::new(
                states::DATA_EXCEPTION,
                "argument must be empty or one-dimensional array",
            ));
        }
    };
    let at = at
        .ok_or_else(|| SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))?;
    let mut array = set_element(array, &[at], value)?;
    array.lower[0] = lower;
    to_value(&array, layout)
}

fn array_append(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let array = array_or_empty(s, call, 0)?;
    add(s, array, call.arg_opt(1).cloned(), false).map(Some)
}

fn array_prepend(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let array = array_or_empty(s, call, 1)?;
    add(s, array, call.arg_opt(0).cloned(), true).map(Some)
}

#[cold]
fn incompatible(detail: &str) -> SqlError {
    subscript_error("cannot concatenate incompatible arrays").detail(detail)
}

fn array_cat(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (first, second) = match (call.arg_opt(0), call.arg_opt(1)) {
        (Some(a), Some(b)) => (a, b),
        (a, b) => return Ok(a.or(b).cloned()),
    };
    let (a_type, b_type) = (element_type(first)?, element_type(second)?);
    if a_type != b_type {
        let (a, b) = (format_type(s, a_type)?, format_type(s, b_type)?);
        return Err(SqlError::new(
            states::DATATYPE_MISMATCH,
            "cannot concatenate incompatible arrays",
        )
        .detail(format!(
            "Arrays with element types {a} and {b} are not compatible for concatenation."
        )));
    }
    let ((a, layout), (b, _)) = (take_apart(s, first)?, take_apart(s, second)?);
    let (a_dims, b_dims) = (a.lengths.len(), b.lengths.len());
    if a_dims == 0 && b_dims > 0 {
        return Ok(Some(second.clone()));
    }
    if b_dims == 0 {
        return Ok(Some(first.clone()));
    }
    if a_dims.abs_diff(b_dims) > 1 {
        return Err(incompatible(&format!(
            "Arrays of {a_dims} and {b_dims} dimensions are not compatible for concatenation."
        )));
    }
    let differ = "Arrays with differing dimensions are not compatible for concatenation.";
    let grown = |n: i32, by: i32| n.checked_add(by).ok_or_else(super::too_many);
    let (mut lengths, lower) = if b_dims > a_dims {
        (b.lengths.clone(), b.lower.clone())
    } else {
        (a.lengths.clone(), a.lower.clone())
    };
    match a_dims.cmp(&b_dims) {
        Ordering::Equal => {
            if a.lengths[1..] != b.lengths[1..] || a.lower[1..] != b.lower[1..] {
                return Err(incompatible(
                    "Arrays with differing element dimensions are not compatible for concatenation.",
                ));
            }
            lengths[0] = grown(a.lengths[0], b.lengths[0])?;
        }
        Ordering::Less => {
            if a.lengths[..] != lengths[1..] || a.lower[..] != lower[1..] {
                return Err(incompatible(differ));
            }
            lengths[0] = grown(lengths[0], 1)?;
        }
        Ordering::Greater => {
            if b.lengths[..] != lengths[1..] || b.lower[..] != lower[1..] {
                return Err(incompatible(differ));
            }
            lengths[0] = grown(lengths[0], 1)?;
        }
    }
    count(&lengths)?;
    check_bounds(&lengths, &lower)?;
    let mut values = a.values;
    values.extend(b.values);
    to_value(&Array { element: a_type, lengths, lower, values }, layout).map(Some)
}

/// A number from 0 to `last`, every one as likely.
fn random_up_to(s: &Session, last: u64) -> u64 {
    if last == 0 {
        return 0;
    }
    let bits = last.ilog2() + 1;
    loop {
        let n = s.env().random() >> (64 - bits);
        if n <= last {
            return n;
        }
    }
}

/// The first `n` items of the first dimension of an array after shuffling it.
fn shuffle(s: &Session, mut array: Array, n: usize, keep_lower: bool) -> Array {
    let items = array.lengths.first().copied().unwrap_or(0) as usize;
    if items < 1 || n < 1 {
        return empty(array.element);
    }
    let size = array.values.len() / items;
    for i in 0..n {
        let j = i + random_up_to(s, (items - 1 - i) as u64) as usize;
        for k in 0..size {
            array.values.swap(i * size + k, j * size + k);
        }
    }
    array.values.drain(n * size..);
    array.lengths[0] = n as i32;
    if !keep_lower {
        array.lower[0] = 1;
    }
    array
}

/// How many items the first dimension has.
fn items(array: &Array) -> i32 {
    array.lengths.first().copied().unwrap_or(0)
}

fn array_shuffle(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (array, layout) = take_apart(s, call.arg(0)?)?;
    if items(&array) < 2 {
        return Ok(Some(call.arg(0)?.clone()));
    }
    let n = items(&array) as usize;
    to_value(&shuffle(s, array, n, true), layout).map(Some)
}

fn array_sample(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (array, layout) = take_apart(s, call.arg(0)?)?;
    let (n, total) = (call.arg_i32(1)?, items(&array));
    if n < 0 || n > total {
        return Err(SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("sample size must be between 0 and {total}"),
        ));
    }
    to_value(&shuffle(s, array, n as usize, false), layout).map(Some)
}

fn array_reverse(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut array, layout) = take_apart(s, call.arg(0)?)?;
    if items(&array) < 2 {
        return Ok(Some(call.arg(0)?.clone()));
    }
    let size = array.values.len() / items(&array) as usize;
    array.values = array.values.rchunks(size).flatten().cloned().collect();
    to_value(&array, layout).map(Some)
}

fn array_sort(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let descending = call.arg_opt(1).map_or(Ok(false), Datum::as_bool)?;
    let nulls_first = call.arg_opt(2).map_or(Ok(descending), Datum::as_bool)?;
    let (mut array, layout) = take_apart(s, call.arg(0)?)?;
    if items(&array) < 2 {
        return Ok(Some(call.arg(0)?.clone()));
    }
    let turn = |order: i32| {
        let order = order.cmp(&0);
        if descending { order.reverse() } else { order }
    };
    if array.lengths.len() == 1 {
        let ops = type_ops(s, array.element)?;
        let sorts = if descending { ops.gt_operator } else { ops.lt_operator };
        if !sorts.is_valid() || !ops.cmp.is_valid() {
            return Err(no_order(s, array.element)?);
        }
        let mut cmp = Func::new(s, ops.cmp)?;
        array.values = try_sort(array.values, |a, b| {
            Ok(match (a, b) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) if nulls_first => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) if nulls_first => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => turn(cmp.compare(s, call.collation, a, b)?),
            })
        })?;
        return to_value(&array, layout).map(Some);
    }
    if !s.type_info(array.element)?.array.is_valid() {
        let name = format_type(s, array.element)?;
        return Err(SqlError::new(
            states::UNDEFINED_OBJECT,
            format!("could not find array type for data type {name}"),
        ));
    }
    let size = array.values.len() / items(&array) as usize;
    let part = |values: &[Option<Datum>]| Array {
        element: array.element,
        lengths: array.lengths[1..].to_vec(),
        lower: array.lower[1..].to_vec(),
        values: values.to_vec(),
    };
    let parts: Vec<Array> = array.values.chunks(size).map(part).collect();
    let parts = try_sort(parts, |a, b| Ok(turn(compare::compare(s, a, b, call.collation)?)))?;
    array.values = parts.into_iter().flat_map(|p| p.values).collect();
    to_value(&array, layout).map(Some)
}

fn no_order(s: &mut Session, element: Oid) -> SqlResult<SqlError> {
    let name = format_type(s, element)?;
    Ok(SqlError::unsupported(format!("could not identify a comparison function for type {name}")))
}
