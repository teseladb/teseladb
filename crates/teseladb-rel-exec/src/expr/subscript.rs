//! Reading and changing parts of an array. Translated from utils/adt/arraysubs.c and utils/adt/arrayfuncs.c of the
//! reference (see NOTICE).

use teseladb_rel_core::array::{Array, MAX_DIMENSIONS, MAX_ELEMENTS, count};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

/// What a subscript works on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Container {
    /// `typlen` of the array: some types of fixed length are arrays too.
    pub length: i16,
    pub element: teseladb_rel_core::Oid,
    pub layout: ElementLayout,
}

/// The bounds of a slice; one that was not written is `None`.
pub(crate) type Bounds = [(Option<i32>, Option<i32>)];

fn subscript_error(message: &str) -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message)
}

fn too_large() -> SqlError {
    SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!("array size exceeds the maximum allowed ({MAX_ELEMENTS})"),
    )
}

/// The place of an element, or `None` when it is outside.
fn offset(array: &Array, index: &[i32]) -> Option<usize> {
    let mut at = 0usize;
    for ((i, length), lower) in index.iter().zip(&array.lengths).zip(&array.lower) {
        let i = i64::from(*i) - i64::from(*lower);
        if i < 0 || i >= i64::from(*length) {
            return None;
        }
        at = at * *length as usize + i as usize;
    }
    Some(at)
}

/// Fails when a bound of the array does not fit in its type.
pub(crate) fn check_bounds(lengths: &[i32], lower: &[i32]) -> SqlResult<()> {
    match lengths.iter().zip(lower).find(|(n, l)| n.checked_add(**l).is_none()) {
        Some((_, l)) => Err(SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            format!("array lower bound is too large: {l}"),
        )),
        None => Ok(()),
    }
}

impl Container {
    fn open(&self, array: Option<&Datum>) -> SqlResult<Array> {
        match array {
            Some(array) => Array::from_datum(array, self.layout),
            None => Ok(self.empty()),
        }
    }

    fn empty(&self) -> Array {
        Array { element: self.element, lengths: vec![], lower: vec![], values: vec![] }
    }

    /// An element, or null when it is outside.
    pub fn get(&self, array: &Datum, index: &[i32]) -> SqlResult<Option<Datum>> {
        if self.length > 0 {
            let size = self.layout.length.max(1) as usize;
            let [at] = index else { return Ok(None) };
            let Some(at) = usize::try_from(*at).ok().filter(|i| i * size < self.length as usize)
            else {
                return Ok(None);
            };
            // A `name` is held without the zeros at its end.
            let mut bytes = array.as_bytes()?.to_vec();
            bytes.resize(self.length as usize, 0);
            let mut r = teseladb_rel_core::bytes::ByteReader::new(&bytes[at * size..]);
            return self.layout.read(&mut r).map(Some);
        }
        let mut array = self.open(Some(array))?;
        if array.lengths.len() != index.len() {
            return Ok(None);
        }
        Ok(offset(&array, index)
            .filter(|_| !index.is_empty())
            .and_then(|at| array.values.swap_remove(at)))
    }

    /// The part of an array inside some bounds.
    pub fn slice(&self, array: &Datum, bounds: &Bounds) -> SqlResult<Datum> {
        if self.length > 0 {
            return Err(SqlError::unsupported("slices of fixed-length arrays not implemented"));
        }
        let array = self.open(Some(array))?;
        if array.lengths.len() < bounds.len() || array.lengths.is_empty() {
            return self.empty().to_datum(self.layout);
        }
        let mut ranges = Vec::with_capacity(array.lengths.len());
        for (i, (length, lower)) in array.lengths.iter().zip(&array.lower).enumerate() {
            let last = lower + length - 1;
            let (from, to) = bounds.get(i).copied().unwrap_or((None, None));
            let from = from.map_or(*lower, |f| f.max(*lower));
            let to = to.map_or(last, |t| t.min(last));
            if from > to {
                return self.empty().to_datum(self.layout);
            }
            ranges.push((from, to));
        }
        let lengths: Vec<i32> = ranges.iter().map(|(from, to)| to - from + 1).collect();
        let mut values = Vec::with_capacity(count(&lengths)?);
        each(&ranges, |index| {
            values.push(offset(&array, index).and_then(|at| array.values[at].clone()));
        });
        Array { element: array.element, lower: vec![1; lengths.len()], lengths, values }
            .to_datum(self.layout)
    }

    /// The array with an element changed. A null array is taken as an empty one.
    pub fn set(
        &self,
        array: Option<&Datum>,
        index: &[i32],
        value: Option<Datum>,
    ) -> SqlResult<Option<Datum>> {
        if self.length > 0 {
            return self.set_fixed(array, index, value);
        }
        if index.is_empty() || index.len() > MAX_DIMENSIONS {
            return Err(subscript_error("wrong number of array subscripts"));
        }
        let mut array = self.open(array)?;
        if array.lengths.is_empty() {
            array.lengths = vec![1; index.len()];
            array.lower = index.to_vec();
            array.values = vec![value];
            check_bounds(&array.lengths, &array.lower)?;
            return array.to_datum(self.layout).map(Some);
        }
        if array.lengths.len() != index.len() {
            return Err(subscript_error("wrong number of array subscripts"));
        }
        if let [at] = index {
            extend(&mut array, *at, *at)?;
        }
        let at =
            offset(&array, index).ok_or_else(|| subscript_error("array subscript out of range"))?;
        array.values[at] = value;
        array.to_datum(self.layout).map(Some)
    }

    fn set_fixed(
        &self,
        array: Option<&Datum>,
        index: &[i32],
        value: Option<Datum>,
    ) -> SqlResult<Option<Datum>> {
        // The value of a type of fixed length cannot be made from nothing.
        let (Some(array), Some(value)) = (array, value) else { return Ok(array.cloned()) };
        let [at] = index else {
            return Err(subscript_error("wrong number of array subscripts"));
        };
        let size = self.layout.length.max(1) as usize;
        let is_name = size == 1 && self.length == 64;
        let elements = self.length as usize / size - usize::from(is_name);
        let at = usize::try_from(*at)
            .ok()
            .filter(|i| *i < elements)
            .ok_or_else(|| subscript_error("array subscript out of range"))?;
        let mut bytes = array.as_bytes()?.to_vec();
        bytes.resize(self.length as usize, 0);
        let mut element = Vec::new();
        self.layout.write(&value, &mut element)?;
        bytes[at * size..at * size + element.len()].copy_from_slice(&element);
        if !is_name {
            return Ok(Some(Datum::from(bytes)));
        }
        let name = Datum::bytes(bytes.split(|b| *b == 0).next().unwrap_or(&[]));
        name.as_str()?;
        Ok(Some(name))
    }

    /// The array with the part inside some bounds changed for another array.
    pub fn set_slice(
        &self,
        array: Option<&Datum>,
        bounds: &Bounds,
        source: Option<&Datum>,
    ) -> SqlResult<Option<Datum>> {
        let Some(source) = source else {
            return match array {
                Some(array) => Ok(Some(array.clone())),
                None if self.length > 0 => Ok(None),
                None => self.empty().to_datum(self.layout).map(Some),
            };
        };
        if self.length > 0 {
            return Err(SqlError::unsupported(
                "updates on slices of fixed-length arrays not implemented",
            ));
        }
        let mut array = self.open(array)?;
        let source = self.open(Some(source))?;
        let small = || subscript_error("source array too small");
        if array.lengths.is_empty() {
            for bound in bounds {
                let (Some(from), Some(to)) = *bound else {
                    return Err(subscript_error(
                        "array slice subscript must provide both boundaries",
                    )
                    .detail("When assigning to a slice of an empty array value, slice boundaries must be fully specified."));
                };
                let length =
                    to.checked_sub(from).and_then(|n| n.checked_add(1)).ok_or_else(too_large)?;
                array.lengths.push(length);
                array.lower.push(from);
            }
            let wanted = count(&array.lengths)?;
            array.values = source.values.get(..wanted).ok_or_else(small)?.to_vec();
            check_bounds(&array.lengths, &array.lower)?;
            return array.to_datum(self.layout).map(Some);
        }
        if array.lengths.len() < bounds.len() {
            return Err(subscript_error("wrong number of array subscripts"));
        }
        let mut ranges = Vec::with_capacity(array.lengths.len());
        for (i, (length, lower)) in array.lengths.iter().zip(&array.lower).enumerate() {
            let last = lower + length - 1;
            let (from, to) = bounds.get(i).copied().unwrap_or((None, None));
            let (from, to) = (from.unwrap_or(*lower), to.unwrap_or(last));
            if from > to {
                return Err(subscript_error("upper bound cannot be less than lower bound"));
            }
            if array.lengths.len() > 1 && (from < *lower || to > last) {
                return Err(subscript_error("array subscript out of range"));
            }
            ranges.push((from, to));
        }
        if let [(from, to)] = ranges[..] {
            extend(&mut array, from, to)?;
        }
        let wanted = ranges
            .iter()
            .try_fold(1usize, |n, (from, to)| {
                n.checked_mul((i64::from(*to) - i64::from(*from) + 1) as usize)
            })
            .ok_or_else(too_large)?;
        if wanted > source.values.len() {
            return Err(small());
        }
        let mut values = source.values.into_iter();
        each(&ranges, |index| {
            if let (Some(at), Some(value)) = (offset(&array, index), values.next()) {
                array.values[at] = value;
            }
        });
        array.to_datum(self.layout).map(Some)
    }
}

/// Makes an array of one dimension reach from an index to another, with nulls between.
fn extend(array: &mut Array, from: i32, to: i32) -> SqlResult<()> {
    let (lower, length) = (array.lower[0], array.lengths[0]);
    let first = lower.min(from);
    let last = i64::from(lower) + i64::from(length) - 1;
    let last = last.max(i64::from(to));
    let total = last - i64::from(first) + 1;
    let total = i32::try_from(total).map_err(|_| too_large())?;
    count(&[total])?;
    check_bounds(&[total], &[first])?;
    let before = (i64::from(lower) - i64::from(first)) as usize;
    if before > 0 {
        array.values.splice(0..0, std::iter::repeat_n(None, before));
    }
    array.values.resize(total as usize, None);
    (array.lower[0], array.lengths[0]) = (first, total);
    Ok(())
}

/// Calls `f` with every index inside the ranges, the last one running fastest.
fn each(ranges: &[(i32, i32)], mut f: impl FnMut(&[i32])) {
    let mut index: Vec<i32> = ranges.iter().map(|r| r.0).collect();
    loop {
        f(&index);
        let Some(at) = (0..ranges.len()).rev().find(|i| index[*i] < ranges[*i].1) else { return };
        index[at] += 1;
        for i in at + 1..ranges.len() {
            index[i] = ranges[i].0;
        }
    }
}
