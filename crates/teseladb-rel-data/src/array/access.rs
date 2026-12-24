//! The elements and the slices of an array, and its dimensions.

use teseladb_rel_core::array::{Array, count};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{
    check_bounds, check_dimensions, construct, empty, subscript_error, take_apart, to_value,
    too_many,
};
use crate::support::next_of;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_ndims", array_ndims),
        ("array_dims", array_dims),
        ("array_lower", array_lower),
        ("array_upper", array_upper),
        ("array_length", array_length),
        ("array_cardinality", array_cardinality),
        ("generate_subscripts", generate_subscripts),
        ("generate_subscripts_nodir", generate_subscripts),
        ("array_unnest", array_unnest),
        ("trim_array", trim_array),
    ]);
}

/// The dimensions of an array, without its elements.
#[derive(Clone, Debug, PartialEq)]
pub struct Dimensions {
    /// The length of each one.
    pub lengths: Vec<i32>,
    /// Its lower bound.
    pub lower: Vec<i32>,
}

/// Reads the dimensions of an array.
pub fn dimensions(value: &Datum) -> SqlResult<Dimensions> {
    let mut r = teseladb_rel_core::bytes::ByteReader::new(value.as_bytes()?);
    let dims = r.i32()?;
    r.take(8)?;
    check_dimensions(dims.max(0) as usize)?;
    let lengths = (0..dims).map(|_| r.i32()).collect::<SqlResult<_>>()?;
    let lower = (0..dims).map(|_| r.i32()).collect::<SqlResult<_>>()?;
    Ok(Dimensions { lengths, lower })
}

/// The place of an element, or `None` outside the array.
fn place(array: &Array, at: &[i32]) -> Option<usize> {
    if array.lengths.is_empty() || array.lengths.len() != at.len() {
        return None;
    }
    let mut place = 0;
    for ((i, length), lower) in at.iter().zip(&array.lengths).zip(&array.lower) {
        let i = i64::from(*i) - i64::from(*lower);
        if i < 0 || i >= i64::from(*length) {
            return None;
        }
        place = place * *length as usize + i as usize;
    }
    Some(place)
}

/// An element, or a null outside the array.
pub fn get_element(array: &Array, at: &[i32]) -> Option<Datum> {
    place(array, at).and_then(|p| array.values[p].clone())
}

/// How many places a dimension grows before to hold an interval, once it is changed to hold it.
fn grow(length: &mut i32, lower: &mut i32, low: i32, high: i32) -> SqlResult<usize> {
    let mut before = 0;
    if low < *lower {
        before = lower.checked_sub(low).ok_or_else(too_many)?;
        *length = length.checked_add(before).ok_or_else(too_many)?;
        *lower = low;
    }
    if i64::from(high) >= i64::from(*length) + i64::from(*lower) {
        *length = high.checked_sub(*lower).and_then(|n| n.checked_add(1)).ok_or_else(too_many)?;
    }
    Ok(before as usize)
}

/// The values moved to a longer array of one dimension, with nulls in the new places.
fn moved(values: Vec<Option<Datum>>, before: usize, total: usize) -> Vec<Option<Datum>> {
    if before == 0 && total == values.len() {
        return values;
    }
    let mut out = Vec::with_capacity(total);
    out.resize(before, None);
    out.extend(values);
    out.resize(total, None);
    out
}

/// The array with an element changed. One of one dimension grows to hold it.
pub fn set_element(mut array: Array, at: &[i32], value: Option<Datum>) -> SqlResult<Array> {
    if at.is_empty() || at.len() > teseladb_rel_core::array::MAX_DIMENSIONS {
        return Err(subscript_error("wrong number of array subscripts"));
    }
    if array.lengths.is_empty() {
        return construct(array.element, vec![1; at.len()], at.to_vec(), vec![value]);
    }
    if array.lengths.len() != at.len() {
        return Err(subscript_error("wrong number of array subscripts"));
    }
    if let [i] = at {
        let before = grow(&mut array.lengths[0], &mut array.lower[0], *i, *i)?;
        let total = count(&array.lengths)?;
        check_bounds(&array.lengths, &array.lower)?;
        array.values = moved(array.values, before, total);
    }
    let place = place(&array, at).ok_or_else(|| subscript_error("array subscript out of range"))?;
    array.values[place] = value;
    Ok(array)
}

/// The bounds of a slice in a dimension; without one it is that of the array.
pub type Bounds = (Option<i32>, Option<i32>);

/// The places of the elements of a slice, in order.
fn slice_places(array: &Array, slice: &[(i32, i32)]) -> Vec<usize> {
    let mut places = vec![0usize];
    for ((low, high), (length, lower)) in slice.iter().zip(array.lengths.iter().zip(&array.lower)) {
        let from = (low - lower) as usize;
        let to = (high - lower) as usize;
        places = places
            .iter()
            .flat_map(|p| (from..=to).map(move |i| p * *length as usize + i))
            .collect();
    }
    places
}

/// A part of an array, whose lower bounds are 1.
pub fn get_slice(array: &Array, bounds: &[Bounds]) -> Array {
    let dims = array.lengths.len();
    if dims < bounds.len() || dims == 0 {
        return empty(array.element);
    }
    let mut slice = Vec::with_capacity(dims);
    for (i, (length, lower)) in array.lengths.iter().zip(&array.lower).enumerate() {
        let (low, high) = bounds.get(i).copied().unwrap_or_default();
        let last = lower + length - 1;
        let low = low.map_or(*lower, |l| l.max(*lower));
        let high = high.map_or(last, |h| h.min(last));
        if low > high {
            return empty(array.element);
        }
        slice.push((low, high));
    }
    let places = slice_places(array, &slice);
    Array {
        element: array.element,
        lengths: slice.iter().map(|(low, high)| high - low + 1).collect(),
        lower: vec![1; dims],
        values: places.into_iter().map(|p| array.values[p].clone()).collect(),
    }
}

/// The array with a part changed for the elements of another. One of one dimension grows to hold it.
pub fn set_slice(mut array: Array, bounds: &[Bounds], source: &Array) -> SqlResult<Array> {
    let dims = array.lengths.len();
    let too_small = || subscript_error("source array too small");
    if dims == 0 {
        let (mut lengths, mut lower) = (Vec::new(), Vec::new());
        for bound in bounds {
            let (Some(low), Some(high)) = bound else {
                return Err(subscript_error("array slice subscript must provide both boundaries")
                    .detail("When assigning to a slice of an empty array value, slice boundaries must be fully specified."));
            };
            let length = high.checked_sub(*low).and_then(|n| n.checked_add(1));
            lengths.push(length.ok_or_else(too_many)?);
            lower.push(*low);
        }
        let total = count(&lengths)?;
        if source.values.len() < total {
            return Err(too_small());
        }
        let values = source.values[..total].to_vec();
        return construct(array.element, lengths, lower, values);
    }
    if dims < bounds.len() {
        return Err(subscript_error("wrong number of array subscripts"));
    }
    let mut slice = Vec::with_capacity(dims);
    for (i, (length, lower)) in array.lengths.iter().zip(&array.lower).enumerate() {
        let (low, high) = bounds.get(i).copied().unwrap_or_default();
        let last = lower + length - 1;
        let (low, high) = (low.unwrap_or(*lower), high.unwrap_or(last));
        if low > high {
            return Err(subscript_error("upper bound cannot be less than lower bound"));
        }
        if dims > 1 && (low < *lower || high > last) {
            return Err(subscript_error("array subscript out of range"));
        }
        slice.push((low, high));
    }
    if let [(low, high)] = slice[..] {
        let before = grow(&mut array.lengths[0], &mut array.lower[0], low, high)?;
        let total = count(&array.lengths)?;
        check_bounds(&array.lengths, &array.lower)?;
        let span = i64::from(high) - i64::from(low) + 1;
        if span > source.values.len() as i64 {
            return Err(too_small());
        }
        array.values = moved(array.values, before, total);
    }
    let places = slice_places(&array, &slice);
    if places.len() > source.values.len() {
        return Err(too_small());
    }
    for (place, value) in places.into_iter().zip(&source.values) {
        array.values[place].clone_from(value);
    }
    Ok(array)
}

/// The elements of a type of fixed length, such as the numbers of a `point`: they count from 0 and none is null.
fn fixed_elements(value: &Datum, length: usize, layout: ElementLayout) -> SqlResult<Vec<Datum>> {
    let mut bytes = value.as_bytes()?.to_vec();
    // The zeros at the end of a `name` are not kept.
    bytes.resize(length, 0);
    let mut r = teseladb_rel_core::bytes::ByteReader::new(&bytes);
    (0..length / layout.length.max(1) as usize).map(|_| layout.read(&mut r)).collect()
}

/// An element of a value of fixed length.
pub fn get_fixed_element(
    value: &Datum,
    length: usize,
    layout: ElementLayout,
    at: &[i32],
) -> SqlResult<Option<Datum>> {
    let [i] = at else { return Ok(None) };
    let elements = fixed_elements(value, length, layout)?;
    Ok(usize::try_from(*i).ok().and_then(|i| elements.get(i).cloned()))
}

/// The value of fixed length with an element changed.
pub fn set_fixed_element(
    value: &Datum,
    length: usize,
    layout: ElementLayout,
    at: &[i32],
    new: Option<Datum>,
) -> SqlResult<Datum> {
    let [i] = at else { return Err(subscript_error("wrong number of array subscripts")) };
    let mut elements = fixed_elements(value, length, layout)?;
    // The last byte of a `name` is always a zero.
    let is_name = layout.length == 1 && length == 64;
    let usable = elements.len() - usize::from(is_name);
    let place = usize::try_from(*i).ok().filter(|i| *i < usable);
    let place = place.ok_or_else(|| subscript_error("array subscript out of range"))?;
    elements[place] = new.ok_or_else(|| {
        SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "cannot assign null value to an element of a fixed-length array",
        )
    })?;
    let mut out = Vec::with_capacity(length);
    for element in &elements {
        layout.write(element, &mut out)?;
    }
    if is_name {
        let text = out.split(|b| *b == 0).next().unwrap_or(&[]);
        let value = Datum::bytes(text);
        value.as_str()?;
        return Ok(value);
    }
    Ok(out.into())
}

fn array_ndims(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let dims = dimensions(call.arg(0)?)?.lengths.len() as i32;
    Ok((dims > 0).then(|| dims.into()))
}

fn array_dims(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let d = dimensions(call.arg(0)?)?;
    let text: String = d
        .lengths
        .iter()
        .zip(&d.lower)
        .map(|(length, lower)| format!("[{lower}:{}]", lower + length - 1))
        .collect();
    Ok((!text.is_empty()).then(|| text.into()))
}

/// The length and the lower bound of the dimension the second argument asks for.
fn dimension(call: &FnCall<'_>) -> SqlResult<Option<(i32, i32)>> {
    let d = dimensions(call.arg(0)?)?;
    let at = usize::try_from(call.arg_i32(1)?).ok().and_then(|n| n.checked_sub(1));
    Ok(at.and_then(|at| Some((*d.lengths.get(at)?, *d.lower.get(at)?))))
}

fn array_lower(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(dimension(call)?.map(|(_, lower)| lower.into()))
}

fn array_upper(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(dimension(call)?.map(|(length, lower)| (lower + length - 1).into()))
}

fn array_length(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(dimension(call)?.map(|(length, _)| length.into()))
}

fn array_cardinality(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((count(&dimensions(call.arg(0)?)?.lengths)? as i32).into()))
}

fn generate_subscripts(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let reverse = call.arg_opt(2).map_or(Ok(false), Datum::as_bool)?;
        let (length, lower) = dimension(call)?.unwrap_or((0, 1));
        Ok((0..length).map(move |i| {
            let at = if reverse { lower + (length - 1 - i) } else { lower + i };
            Ok(Some(at.into()))
        }))
    })
}

fn array_unnest(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| Ok(take_apart(s, call.arg(0)?)?.0.values.into_iter().map(Ok)))
}

fn trim_array(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (array, layout) = take_apart(s, call.arg(0)?)?;
    let n = call.arg_i32(1)?;
    let length = array.lengths.first().copied().unwrap_or(0);
    if n < 0 || n > length {
        return Err(SqlError::new(
            states::ARRAY_ELEMENT_ERROR,
            format!("number of elements to trim must be between 0 and {length}"),
        ));
    }
    let last = array.lower.first().map(|lower| lower + (length - n) - 1);
    to_value(&get_slice(&array, &[(None, last)]), layout).map(Some)
}
