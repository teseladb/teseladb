//! `sparsevec`: the vectors that say only the numbers that are not zero. A value is the number of dimensions, how many of them
//! it says and a field that is always zero, of four bytes each, the dimensions that it says, in order and from 0, and their
//! numbers.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_rel_types::float::overflow;
use teseladb_rel_types::wire::Message;

use super::check::{self, Kind, bad_data, limit};
use super::dense::{cosine_distance, norm};

pub(super) const KIND: Kind = Kind { name: "sparsevec", most: 1_000_000_000 };

/// The most numbers that are not zero.
const MOST_ELEMENTS: usize = 16_000;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sparse {
    pub dimensions: i32,
    indices: Vec<i32>,
    values: Vec<f32>,
}

/// Fails if a vector does not have a dimension.
pub(super) fn in_bounds(index: i32, dimensions: i32) -> SqlResult<()> {
    if (0..dimensions).contains(&index) {
        return Ok(());
    }
    Err(bad_data("sparsevec index out of bounds"))
}

/// The error of a dimension that is twice.
#[cold]
pub(super) fn duplicate() -> SqlError {
    bad_data("sparsevec indices must not contain duplicates")
}

fn check_count(count: usize, dimensions: i32) -> SqlResult<()> {
    if count > MOST_ELEMENTS {
        let message = format!("sparsevec cannot have more than {MOST_ELEMENTS} non-zero elements");
        return Err(limit(message));
    }
    if count > dimensions as usize {
        return Err(limit("sparsevec cannot have more elements than dimensions"));
    }
    Ok(())
}

impl Sparse {
    /// A vector from its numbers, in the order of their dimensions. Those that are zero are left out.
    pub(super) fn new(
        dimensions: i32,
        elements: impl IntoIterator<Item = (i32, f32)>,
    ) -> SqlResult<Sparse> {
        let elements = elements.into_iter().filter(|(_, v)| *v != 0.0);
        let (indices, values): (Vec<i32>, Vec<f32>) = elements.unzip();
        check_count(indices.len(), dimensions)?;
        values.iter().try_for_each(|v| check::finite(KIND.name, *v))?;
        Ok(Sparse { dimensions, indices, values })
    }

    /// A vector from all its numbers.
    pub(super) fn from_all(
        type_mod: i32,
        values: impl ExactSizeIterator<Item = f32>,
    ) -> SqlResult<Sparse> {
        let dimensions = values.len() as i32;
        KIND.dimensions(dimensions)?;
        check::expected(type_mod, dimensions)?;
        Sparse::new(dimensions, (0..).zip(values))
    }

    pub(super) fn from_datum(value: &Datum) -> SqlResult<Sparse> {
        let read = |bytes: &[u8]| {
            let words: Vec<[u8; 4]> =
                bytes.chunks(4).map(TryInto::try_into).collect::<Result<_, _>>().ok()?;
            let ([dimensions, count, _], rest) = words.split_first_chunk()?;
            let count = u32::from_le_bytes(*count) as usize;
            let (indices, values) = rest.split_at_checked(count)?;
            (values.len() == count).then(|| Sparse {
                dimensions: i32::from_le_bytes(*dimensions),
                indices: indices.iter().map(|w| i32::from_le_bytes(*w)).collect(),
                values: values.iter().map(|w| f32::from_le_bytes(*w)).collect(),
            })
        };
        read(value.as_bytes()?)
            .ok_or_else(|| SqlError::internal("a value of type sparsevec is broken"))
    }

    pub(super) fn to_datum(&self) -> Datum {
        let header = [self.dimensions, self.indices.len() as i32, 0];
        let indices = header.iter().chain(&self.indices).flat_map(|n| n.to_le_bytes());
        let values = self.values.iter().flat_map(|v| v.to_le_bytes());
        indices.chain(values).collect::<Vec<u8>>().into()
    }

    /// Reads the message of a vector.
    pub(super) fn receive(message: &mut Message<'_>, type_mod: i32) -> SqlResult<Sparse> {
        let [dimensions, count, unused] = [message.i32()?, message.i32()?, message.i32()?];
        KIND.dimensions(dimensions)?;
        let count = usize::try_from(count)
            .map_err(|_| bad_data("sparsevec cannot have negative number of elements"))?;
        check_count(count, dimensions)?;
        check::expected(type_mod, dimensions)?;
        check::unused(unused)?;
        let mut indices: Vec<i32> = Vec::with_capacity(count);
        for _ in 0..count {
            let index = message.i32()?;
            in_bounds(index, dimensions)?;
            match indices.last().map(|last| index.cmp(last)) {
                Some(Ordering::Less) => {
                    return Err(bad_data("sparsevec indices must be in ascending order"));
                }
                Some(Ordering::Equal) => return Err(duplicate()),
                _ => indices.push(index),
            }
        }
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            let value = message.f32()?;
            check::finite(KIND.name, value)?;
            if value == 0.0 {
                let message = "binary representation of sparsevec cannot contain zero values";
                return Err(bad_data(message));
            }
            values.push(value);
        }
        Ok(Sparse { dimensions, indices, values })
    }

    /// The message of the vector.
    pub(super) fn send(&self) -> Vec<u8> {
        let header = [self.dimensions, self.indices.len() as i32, 0];
        let indices = header.iter().chain(&self.indices).flat_map(|n| n.to_be_bytes());
        indices.chain(self.values.iter().flat_map(|v| v.to_be_bytes())).collect()
    }

    /// The numbers that are not zero, with their dimensions from 0.
    pub(super) fn elements(&self) -> impl Iterator<Item = (i32, f32)> {
        self.indices.iter().copied().zip(self.values.iter().copied())
    }

    /// All the numbers.
    pub(super) fn all(&self) -> SqlResult<Vec<f32>> {
        let mut all = vec![0.0; self.dimensions as usize];
        for (index, value) in self.elements() {
            let place = usize::try_from(index).ok().and_then(|i| all.get_mut(i));
            *place.ok_or_else(|| SqlError::internal("index out of bounds"))? = value;
        }
        Ok(all)
    }

    /// Adds up something of each pair of numbers that are not both zero.
    fn sum(&self, other: &Sparse, of: impl Fn(f32, f32) -> f32) -> SqlResult<f32> {
        check::same(KIND.name, self.dimensions, other.dimensions)?;
        let (mut a, mut b) = (self.elements().peekable(), other.elements().peekable());
        let mut sum = 0.0;
        loop {
            let order = match (a.peek(), b.peek()) {
                (Some((i, _)), Some((j, _))) => i.cmp(j),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => return Ok(sum),
            };
            let x = if order.is_le() { a.next() } else { None };
            let y = if order.is_ge() { b.next() } else { None };
            sum += of(x.map_or(0.0, |(_, v)| v), y.map_or(0.0, |(_, v)| v));
        }
    }

    pub(super) fn squared_distance(&self, other: &Sparse) -> SqlResult<f64> {
        self.sum(other, |a, b| (a - b) * (a - b)).map(f64::from)
    }

    pub(super) fn inner_product(&self, other: &Sparse) -> SqlResult<f64> {
        self.sum(other, |a, b| a * b).map(f64::from)
    }

    pub(super) fn cosine_distance(&self, other: &Sparse) -> SqlResult<f64> {
        let product = self.sum(other, |a, b| a * b)?;
        let [first, second] = [self, other].map(|v| v.values.iter().map(|v| v * v).sum());
        Ok(cosine_distance([product, first, second]))
    }

    pub(super) fn taxicab_distance(&self, other: &Sparse) -> SqlResult<f64> {
        self.sum(other, |a, b| (a - b).abs()).map(f64::from)
    }

    /// The length of the vector.
    pub(super) fn norm(&self) -> f64 {
        norm(self.values.iter().copied())
    }

    /// The vector with a length of one, or the same if it has none.
    pub(super) fn normalized(&self) -> SqlResult<Sparse> {
        let norm = self.norm();
        let scaled = |v: f32| (f64::from(v) / norm) as f32;
        let elements: Vec<_> = self.elements().map(|(i, v)| (i, scaled(v))).collect();
        if elements.iter().any(|(_, v)| v.is_infinite()) {
            return Err(overflow());
        }
        Sparse::new(self.dimensions, elements)
    }

    /// The order that the two vectors have with all their numbers written.
    pub(super) fn compare(&self, other: &Sparse) -> Ordering {
        let sign = |v: f32| if v < 0.0 { Ordering::Less } else { Ordering::Greater };
        for ((i, a), (j, b)) in self.elements().zip(other.elements()) {
            // The one that has a number where the other has a zero.
            let order = match i.cmp(&j) {
                Ordering::Less => sign(a),
                Ordering::Greater => sign(b).reverse(),
                Ordering::Equal => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
            };
            if order.is_ne() {
                return order;
            }
        }
        // The next number of the longest, if the other one has that dimension.
        let next = |of: &Sparse, than: &Sparse| {
            let (index, value) = of.elements().nth(than.indices.len())?;
            (index < than.dimensions).then(|| sign(value))
        };
        next(self, other)
            .or_else(|| next(other, self).map(Ordering::reverse))
            .unwrap_or_else(|| self.dimensions.cmp(&other.dimensions))
    }
}
