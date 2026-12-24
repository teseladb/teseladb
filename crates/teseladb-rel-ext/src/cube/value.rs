//! What a `cube` is as a value: two opposite corners of a box, in any order, or one of them when it is a point. These are the
//! bytes of the reference, whose binary format is made of them.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult};

/// The most dimensions a box can have.
pub(super) const MAX_DIMENSIONS: usize = 100;

/// Set in the number of dimensions of a point.
pub(super) const POINT: u32 = 0x8000_0000;

/// A box.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Cube {
    first: Vec<f64>,
    /// The other corner, or `None` in a point.
    second: Option<Vec<f64>>,
}

/// The least of two numbers as the reference finds it, which with a `NaN` depends on the order.
fn min(a: f64, b: f64) -> f64 {
    if a < b { a } else { b }
}

/// The greatest of two numbers as the reference finds it.
fn max(a: f64, b: f64) -> f64 {
    if a > b { a } else { b }
}

/// The two ends of a box in a dimension, as they were given.
type Side = [f64; 2];

fn low([a, b]: Side) -> f64 {
    min(a, b)
}

fn high([a, b]: Side) -> f64 {
    max(a, b)
}

/// How far a side is from another one, or zero if they share something.
fn apart(a: Side, b: Side) -> f64 {
    let pairs = [(a[0], b[0]), (a[1], b[0]), (a[0], b[1]), (a[1], b[1])];
    if pairs.iter().all(|(a, b)| a <= b) {
        return low(b) - high(a);
    }
    if pairs.iter().all(|(a, b)| a > b) {
        return low(a) - high(b);
    }
    0.0
}

fn broken() -> SqlError {
    SqlError::internal("a value of type cube is broken")
}

impl Cube {
    /// A box from two corners, which is a point if they are the same.
    pub(super) fn new(first: Vec<f64>, second: Vec<f64>) -> Cube {
        let second = (first != second).then_some(second);
        Cube { first, second }
    }

    pub(super) fn point(first: Vec<f64>) -> Cube {
        Cube { first, second: None }
    }

    /// A box from the number its dimensions and whether it is a point go in, and a way to read each number.
    pub(super) fn read(header: u32, mut next: impl FnMut() -> SqlResult<f64>) -> SqlResult<Cube> {
        let mut corner = || (0..header & !POINT).map(|_| next()).collect::<SqlResult<Vec<_>>>();
        let first = corner()?;
        let second = if header & POINT == 0 { Some(corner()?) } else { None };
        Ok(Cube { first, second })
    }

    pub(super) fn from_datum(value: &Datum) -> SqlResult<Cube> {
        let (header, rest) = value.as_bytes()?.split_first_chunk().ok_or_else(broken)?;
        let header = u32::from_le_bytes(*header);
        let (numbers, extra) = rest.as_chunks();
        let count = (header & !POINT) as usize * if header & POINT == 0 { 2 } else { 1 };
        if numbers.len() != count || !extra.is_empty() {
            return Err(broken());
        }
        let mut numbers = numbers.iter().map(|n| f64::from_le_bytes(*n));
        Cube::read(header, || numbers.next().ok_or_else(broken))
    }

    /// The number its dimensions and whether it is a point go in.
    pub(super) fn header(&self) -> u32 {
        self.dimensions() as u32 | if self.second.is_none() { POINT } else { 0 }
    }

    /// All its numbers.
    pub(super) fn numbers(&self) -> impl Iterator<Item = f64> {
        self.first.iter().chain(self.second.iter().flatten()).copied()
    }

    pub(super) fn to_datum(&self) -> Datum {
        let mut out = self.header().to_le_bytes().to_vec();
        self.numbers().for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
        out.into()
    }

    pub(super) fn dimensions(&self) -> usize {
        self.first.len()
    }

    /// The two corners.
    pub(super) fn corners(&self) -> [&[f64]; 2] {
        [&self.first, self.second.as_deref().unwrap_or(&self.first)]
    }

    pub(super) fn is_point(&self) -> bool {
        let [first, second] = self.corners();
        self.second.is_none() || first == second
    }

    /// The side in a dimension, from 0; those it does not have are at zero.
    fn side(&self, i: usize) -> Side {
        self.corners().map(|corner| corner.get(i).copied().unwrap_or_default())
    }

    pub(super) fn low(&self, i: usize) -> f64 {
        low(self.side(i))
    }

    pub(super) fn high(&self, i: usize) -> f64 {
        high(self.side(i))
    }

    /// Makes a box side by side of the larger one of two with the other.
    fn join(&self, other: &Cube, side: impl Fn(Side, Side) -> Side) -> Cube {
        let (a, b) = by_size(self, other);
        let sides = (0..a.dimensions()).map(|i| {
            if i < b.dimensions() { side(a.side(i), b.side(i)) } else { side([0.0; 2], a.side(i)) }
        });
        let (first, second) = sides.map(|[a, b]| (a, b)).unzip();
        Cube::new(first, second)
    }

    /// The least box that has both.
    pub(super) fn union(&self, other: &Cube) -> Cube {
        self.join(other, |a, b| [min(low(a), low(b)), max(high(a), high(b))])
    }

    /// What both have; with the ends the wrong way round where they are apart.
    pub(super) fn intersection(&self, other: &Cube) -> Cube {
        self.join(other, |a, b| [max(low(a), low(b)), min(high(a), high(b))])
    }

    pub(super) fn size(&self) -> f64 {
        if self.second.is_none() || self.first.is_empty() {
            return 0.0;
        }
        (0..self.dimensions()).map(|i| self.side(i)).map(|[a, b]| (b - a).abs()).product()
    }

    /// The order of the type: by the low ends, then by the high ones, and then the one with fewer dimensions first. A `NaN`
    /// is the same as any number.
    pub(super) fn compare(&self, other: &Cube) -> Ordering {
        let shared = self.dimensions().min(other.dimensions());
        let all = self.dimensions().max(other.dimensions());
        let ends = |from, to| {
            let lows = (from..to).map(|i| (self.low(i), other.low(i)));
            lows.chain((from..to).map(|i| (self.high(i), other.high(i))))
        };
        ends(0, shared)
            .chain(ends(shared, all))
            .filter_map(|(a, b)| a.partial_cmp(&b))
            .find(|order| order.is_ne())
            .unwrap_or_else(|| self.dimensions().cmp(&other.dimensions()))
    }

    pub(super) fn contains(&self, other: &Cube) -> bool {
        let shared = self.dimensions().min(other.dimensions());
        (shared..other.dimensions()).all(|i| other.side(i) == [0.0; 2])
            && (0..shared).all(|i| {
                let outside = self.low(i) > other.low(i) || self.high(i) < other.high(i);
                !outside
            })
    }

    pub(super) fn overlaps(&self, other: &Cube) -> bool {
        let (a, b) = by_size(self, other);
        (0..a.dimensions()).all(|i| {
            let outside = a.low(i) > b.high(i) || a.high(i) < b.low(i);
            !outside
        })
    }

    /// How far they are in each dimension.
    pub(super) fn apart<'a>(&'a self, other: &'a Cube) -> impl Iterator<Item = f64> + 'a {
        let (a, b) = by_size(self, other);
        (0..a.dimensions()).map(move |i| apart(a.side(i), b.side(i)).abs())
    }

    /// The box with a dimension more, whose other end is the same one if it is not given.
    pub(super) fn with_side(&self, end: f64, other: Option<f64>) -> Cube {
        let [first, second] = self.corners();
        let added = |corner: &[f64], end| corner.iter().copied().chain([end]).collect();
        let point = self.second.is_none() && other.is_none_or(|other| other == end);
        let second = (!point).then(|| added(second, other.unwrap_or(end)));
        Cube { first: added(first, end), second }
    }

    /// The box with only some dimensions, which can be repeated.
    pub(super) fn subset(&self, dimensions: &[usize]) -> Option<Cube> {
        let of = |corner: &[f64]| -> Option<Vec<f64>> {
            dimensions.iter().map(|i| corner.get(*i).copied()).collect()
        };
        let second = match &self.second {
            Some(second) => Some(of(second)?),
            None => None,
        };
        Some(Cube { first: of(&self.first)?, second })
    }

    /// The box with each side moved out by a radius, in this many dimensions at least.
    pub(super) fn enlarge(&self, radius: f64, dimensions: usize) -> Cube {
        let given = self.dimensions();
        let wanted = if radius > 0.0 { dimensions.min(MAX_DIMENSIONS) } else { 0 };
        let side = |i| {
            if i >= given {
                return (-radius, radius);
            }
            let [a, b] = self.side(i);
            let (a, b) = if a >= b { (b, a) } else { (a, b) };
            let (low, high) = (a - radius, b + radius);
            // A box that would be turned over is left as its middle.
            if low > high { ((low + high) / 2.0, (low + high) / 2.0) } else { (low, high) }
        };
        let (first, second) = (0..given.max(wanted)).map(side).unzip();
        Cube::new(first, second)
    }
}

/// The two of them with the one of more dimensions first.
fn by_size<'a>(a: &'a Cube, b: &'a Cube) -> (&'a Cube, &'a Cube) {
    if a.dimensions() < b.dimensions() { (b, a) } else { (a, b) }
}
