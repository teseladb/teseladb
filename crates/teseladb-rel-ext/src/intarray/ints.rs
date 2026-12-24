//! Arrays of integers as lists, and as sets when they are in order without repetitions.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};

fn layout(s: &mut Session) -> SqlResult<ElementLayout> {
    Ok(s.type_info(INT4OID)?.layout)
}

/// The array of a value.
pub(super) fn array(s: &mut Session, value: &Datum) -> SqlResult<Array> {
    Array::from_datum(value, layout(s)?)
}

/// The elements of an array, which cannot have nulls.
pub(super) fn elements(array: &Array) -> SqlResult<Vec<i32>> {
    let nulls = || SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "array must not contain nulls");
    array.values.iter().map(|v| v.as_ref().ok_or_else(nulls)?.as_i32()).collect()
}

/// The elements of a value.
pub(super) fn read(s: &mut Session, value: &Datum) -> SqlResult<Vec<i32>> {
    elements(&array(s, value)?)
}

/// The elements in order and without repetitions.
pub(super) fn read_set(s: &mut Session, value: &Datum) -> SqlResult<Vec<i32>> {
    read(s, value).map(set)
}

/// An array of one dimension.
pub(super) fn write(s: &mut Session, ints: Vec<i32>) -> SqlResult<Datum> {
    let values = ints.into_iter().map(|i| Some(i.into())).collect();
    Array::vector(INT4OID, values).to_datum(layout(s)?)
}

/// The array with other elements. With fewer of them it has one dimension left, from where the first one started.
pub(super) fn replace(s: &mut Session, array: Array, ints: Vec<i32>) -> SqlResult<Datum> {
    if ints.is_empty() {
        return write(s, ints);
    }
    let lengths = if ints.len() == array.values.len() {
        array.lengths
    } else {
        let rest = array.lengths.iter().skip(1).map(|_| 1);
        [ints.len() as i32].into_iter().chain(rest).collect()
    };
    let values = ints.into_iter().map(|i| Some(i.into())).collect();
    Array { lengths, values, ..array }.to_datum(layout(s)?)
}

/// Puts the elements in order and takes out the repetitions.
pub(super) fn set(mut ints: Vec<i32>) -> Vec<i32> {
    ints.sort_unstable();
    ints.dedup();
    ints
}

/// Whether a set has every element of another.
pub(super) fn contains(set: &[i32], other: &[i32]) -> bool {
    let mut rest = set.iter();
    other.iter().all(|o| rest.by_ref().find(|s| *s >= o) == Some(o))
}

/// Whether two sets share an element.
pub(super) fn overlap(a: &[i32], b: &[i32]) -> bool {
    shared(a, b).next().is_some()
}

/// The elements two sets share, in order.
pub(super) fn shared<'a>(a: &'a [i32], b: &'a [i32]) -> impl Iterator<Item = i32> + use<'a> {
    let (mut i, mut j) = (0, 0);
    std::iter::from_fn(move || {
        while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
            i += usize::from(x <= y);
            j += usize::from(y <= x);
            if x == y {
                return Some(*x);
            }
        }
        None
    })
}

/// The elements of either set.
pub(super) fn union(a: &[i32], b: &[i32]) -> Vec<i32> {
    set([a, b].concat())
}
