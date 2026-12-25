//! The vectors that say all their numbers, `vector` and `halfvec`. A value is the number of dimensions and a field that is
//! always zero, of two bytes each, and its numbers. The distances read them where they are.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_rel_types::bit::Bits;
use teseladb_rel_types::float::{overflow, underflow};
use teseladb_rel_types::wire::Message;

use super::check::{self, Kind};
use super::half;
use super::text::{out_of_range, shortest};

/// The most dimensions of the two types.
const MOST: i32 = 16_000;

/// How many bytes there are before the numbers.
const HEADER: usize = 4;

/// How many numbers are worked with at a time.
const LANES: usize = 16;

/// The numbers of a vector.
pub(super) trait Element: Copy + 'static {
    const KIND: Kind;
    /// The bytes of a number.
    type Bytes: Copy + 'static;
    /// The nearest number, infinite if there is none so big.
    fn nearest(value: f32) -> Self;
    fn real(self) -> f32;
    /// The bytes of each number, if there are no more.
    fn split(bytes: &[u8]) -> Option<&[Self::Bytes]>;
    fn load(bytes: Self::Bytes) -> Self;
    fn store(self, out: &mut Vec<u8>);
    fn send(self, out: &mut Vec<u8>);
    fn receive(message: &mut Message<'_>) -> SqlResult<Self>;
}

impl Element for f32 {
    const KIND: Kind = Kind { name: "vector", most: MOST };
    type Bytes = [u8; 4];

    fn nearest(value: f32) -> f32 {
        value
    }

    fn real(self) -> f32 {
        self
    }

    fn split(bytes: &[u8]) -> Option<&[Self::Bytes]> {
        let (numbers, rest) = bytes.as_chunks();
        rest.is_empty().then_some(numbers)
    }

    fn load(bytes: [u8; 4]) -> f32 {
        f32::from_le_bytes(bytes)
    }

    fn store(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }

    fn send(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_be_bytes());
    }

    fn receive(message: &mut Message<'_>) -> SqlResult<f32> {
        message.f32()
    }
}

/// A number of sixteen bits.
#[derive(Clone, Copy, Debug)]
pub(super) struct Half(pub u16);

impl Element for Half {
    const KIND: Kind = Kind { name: "halfvec", most: MOST };
    type Bytes = [u8; 2];

    fn nearest(value: f32) -> Half {
        Half(half::from_f32(value))
    }

    fn real(self) -> f32 {
        half::to_f32(self.0)
    }

    fn split(bytes: &[u8]) -> Option<&[Self::Bytes]> {
        let (numbers, rest) = bytes.as_chunks();
        rest.is_empty().then_some(numbers)
    }

    fn load(bytes: [u8; 2]) -> Half {
        Half(u16::from_le_bytes(bytes))
    }

    fn store(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0.to_le_bytes());
    }

    fn send(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0.to_be_bytes());
    }

    fn receive(message: &mut Message<'_>) -> SqlResult<Half> {
        message.u16().map(Half)
    }
}

/// The nearest number to one that is not infinite because of its size.
pub(super) fn converted<E: Element>(value: f32) -> SqlResult<E> {
    let element = E::nearest(value);
    if element.real().is_infinite() && value.is_finite() {
        return Err(out_of_range(&shortest(value), E::KIND.name));
    }
    Ok(element)
}

/// A vector as it is in its value.
#[derive(Clone, Copy, Debug)]
pub(super) struct Dense<'a, E: Element> {
    numbers: &'a [E::Bytes],
}

/// The value of a vector.
pub(super) fn to_datum<E: Element>(values: impl ExactSizeIterator<Item = E>) -> Datum {
    let mut out = Vec::with_capacity(HEADER + values.len() * size_of::<E::Bytes>());
    out.extend_from_slice(&(values.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    values.for_each(|v| v.store(&mut out));
    out.into()
}

impl<'a, E: Element> Dense<'a, E> {
    pub(super) fn from_datum(value: &'a Datum) -> SqlResult<Self> {
        let read = |bytes: &'a [u8]| {
            let (header, numbers) = bytes.split_first_chunk::<HEADER>()?;
            let numbers = E::split(numbers)?;
            let dimensions = u16::from_le_bytes([header[0], header[1]]);
            (numbers.len() == usize::from(dimensions)).then_some(Dense { numbers })
        };
        read(value.as_bytes()?).ok_or_else(|| {
            SqlError::internal(format!("a value of type {} is broken", E::KIND.name))
        })
    }

    pub(super) fn dimensions(self) -> i32 {
        self.numbers.len() as i32
    }

    pub(super) fn elements(self) -> impl ExactSizeIterator<Item = E> + 'a {
        self.numbers.iter().map(|bytes| E::load(*bytes))
    }

    pub(super) fn reals(self) -> impl ExactSizeIterator<Item = f32> + 'a {
        self.elements().map(E::real)
    }

    /// Fails if another vector does not have the same dimensions.
    fn check_same(self, other: Self) -> SqlResult<()> {
        check::same(E::KIND.name, self.dimensions(), other.dimensions())
    }

    /// Adds up something of each pair of numbers, `N` sums at once. There is a sum in each lane and they are put together at
    /// the end, which lets the processor work with several at a time.
    fn sums<const N: usize>(
        self,
        other: Self,
        of: impl Fn(f32, f32) -> [f32; N],
    ) -> SqlResult<[f32; N]> {
        self.check_same(other)?;
        let mut lanes = [[0f32; LANES]; N];
        let (blocks, rest) = self.numbers.as_chunks::<LANES>();
        let (others, other_rest) = other.numbers.as_chunks::<LANES>();
        for (a, b) in blocks.iter().zip(others) {
            let mut terms = [[0f32; LANES]; N];
            for (lane, (a, b)) in a.iter().zip(b).enumerate() {
                let term = of(E::load(*a).real(), E::load(*b).real());
                terms.iter_mut().zip(term).for_each(|(terms, term)| terms[lane] = term);
            }
            for (sums, terms) in lanes.iter_mut().zip(&terms) {
                sums.iter_mut().zip(terms).for_each(|(sum, term)| *sum += term);
            }
        }
        let mut all = lanes.map(|sums| sums.iter().sum::<f32>());
        for (a, b) in rest.iter().zip(other_rest) {
            let term = of(E::load(*a).real(), E::load(*b).real());
            all.iter_mut().zip(term).for_each(|(sum, term)| *sum += term);
        }
        Ok(all)
    }

    pub(super) fn squared_distance(self, other: Self) -> SqlResult<f64> {
        let [sum] = self.sums(other, |a, b| [(a - b) * (a - b)])?;
        Ok(sum.into())
    }

    pub(super) fn inner_product(self, other: Self) -> SqlResult<f64> {
        let [sum] = self.sums(other, |a, b| [a * b])?;
        Ok(sum.into())
    }

    pub(super) fn cosine_distance(self, other: Self) -> SqlResult<f64> {
        let sums = self.sums(other, |a, b| [a * b, a * a, b * b])?;
        Ok(cosine_distance(sums))
    }

    pub(super) fn taxicab_distance(self, other: Self) -> SqlResult<f64> {
        let [sum] = self.sums(other, |a, b| [(a - b).abs()])?;
        Ok(sum.into())
    }

    /// The length of the vector.
    pub(super) fn norm(self) -> f64 {
        norm(self.reals())
    }

    /// The vector with a length of one, or the same if it has none.
    pub(super) fn normalized(self) -> SqlResult<Datum> {
        let norm = self.norm();
        let scaled = |v: f32| if norm > 0.0 { (f64::from(v) / norm) as f32 } else { 0.0 };
        let values: Vec<E> = self.reals().map(|v| E::nearest(scaled(v))).collect();
        finite(values)
    }

    /// The vector of what is worked out for each pair of numbers.
    pub(super) fn each(self, other: Self, of: impl Fn(f32, f32) -> f32) -> SqlResult<Datum> {
        self.check_same(other)?;
        finite(self.reals().zip(other.reals()).map(|(a, b)| E::nearest(of(a, b))).collect())
    }

    pub(super) fn product(self, other: Self) -> SqlResult<Datum> {
        let product = self.each(other, |a, b| a * b)?;
        let is_lost = |(a, b): (f32, f32)| a != 0.0 && b != 0.0 && E::nearest(a * b).real() == 0.0;
        if self.reals().zip(other.reals()).any(is_lost) { Err(underflow()) } else { Ok(product) }
    }

    pub(super) fn followed_by(self, other: Self) -> SqlResult<Datum> {
        E::KIND.dimensions(self.dimensions() + other.dimensions())?;
        let all: Vec<E> = self.elements().chain(other.elements()).collect();
        Ok(to_datum(all.into_iter()))
    }

    /// Some of the numbers, from one of them, the first being 1.
    pub(super) fn part(self, start: i32, count: i32) -> SqlResult<Datum> {
        let dimensions = i64::from(self.dimensions());
        let end = (i64::from(start) + i64::from(count)).min(dimensions + 1);
        let start = i64::from(start).max(1);
        if count < 1 || end <= start {
            return Err(E::KIND.too_few());
        }
        let from = self.elements().skip(start as usize - 1);
        let part: Vec<E> = from.take((end - start) as usize).collect();
        Ok(to_datum(part.into_iter()))
    }

    /// A bit for each number that says whether it is greater than zero.
    pub(super) fn signs(self) -> Bits {
        let mut bytes = vec![0; self.reals().len().div_ceil(8)];
        for (i, value) in self.reals().enumerate() {
            bytes[i / 8] |= u8::from(value > 0.0) << (7 - i % 8);
        }
        Bits::new(self.dimensions(), bytes)
    }

    /// The order of the first number that is not the same, or that of the dimensions.
    pub(super) fn compare(self, other: Self) -> Ordering {
        let mut pairs = self.reals().zip(other.reals());
        let first = pairs.find_map(|(a, b)| a.partial_cmp(&b).filter(|o| o.is_ne()));
        first.unwrap_or_else(|| self.dimensions().cmp(&other.dimensions()))
    }
}

/// The length of a vector with these numbers.
pub(super) fn norm(values: impl Iterator<Item = f32>) -> f64 {
    // The sum of no numbers is a negative zero for `sum`.
    values.fold(0.0, |all, v| all + f64::from(v) * f64::from(v)).sqrt()
}

/// The distance from the product of two vectors and those of each one with itself.
pub(super) fn cosine_distance([product, first, second]: [f32; 3]) -> f64 {
    let similarity = f64::from(product) / (f64::from(first) * f64::from(second)).sqrt();
    1.0 - similarity.clamp(-1.0, 1.0)
}

/// The value of some numbers, if none of them is too big.
fn finite<E: Element>(values: Vec<E>) -> SqlResult<Datum> {
    if values.iter().any(|v| v.real().is_infinite()) {
        return Err(overflow());
    }
    Ok(to_datum(values.into_iter()))
}
