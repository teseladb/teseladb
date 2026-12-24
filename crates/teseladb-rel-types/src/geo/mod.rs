//! Translated from utils/adt/geo_ops.c of the reference (see NOTICE): points, lines, segments, boxes, paths, polygons and
//! circles (029 FR-008).
//!
//! A value keeps its numbers of eight bytes in the order of the reference: a box has its upper right corner first. A path
//! has before them the number of points, whether it is closed and four bytes of padding; a polygon, the number of points
//! and its bounds.

mod functions;
mod polygon;
mod segment;
mod text;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

use crate::float::{add, compare_f64, div, mul, sub};
use crate::support::Arg;

/// How near two numbers have to be to be taken as equal.
const EPSILON: f64 = 1.0e-6;

fn is_zero(a: f64) -> bool {
    a.abs() <= EPSILON
}

fn is_eq(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= EPSILON
}

fn is_ne(a: f64, b: f64) -> bool {
    a != b && (a - b).abs() > EPSILON
}

fn is_lt(a: f64, b: f64) -> bool {
    a + EPSILON < b
}

fn is_le(a: f64, b: f64) -> bool {
    a <= b + EPSILON
}

fn is_gt(a: f64, b: f64) -> bool {
    a > b + EPSILON
}

fn is_ge(a: f64, b: f64) -> bool {
    a + EPSILON >= b
}

/// The smallest of two numbers, with `NaN` after the others.
fn min(a: f64, b: f64) -> f64 {
    if compare_f64(a, b).is_lt() { a } else { b }
}

fn max(a: f64, b: f64) -> f64 {
    if compare_f64(a, b).is_gt() { a } else { b }
}

/// A point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Its abscissa.
    pub x: f64,
    /// Its ordinate.
    pub y: f64,
}

/// A segment from a point to another one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment(pub Point, pub Point);

/// The line where `a x + b y + c` is zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    /// The factor of the abscissa.
    pub a: f64,
    /// The factor of the ordinate.
    pub b: f64,
    /// What is added.
    pub c: f64,
}

/// A box: its upper right corner and its lower left one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Corners {
    /// The upper right corner.
    pub high: Point,
    /// The lower left corner.
    pub low: Point,
}

/// A circle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    /// Its center.
    pub center: Point,
    /// Its radius.
    pub radius: f64,
}

/// Points joined by segments.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    /// Whether the last point is joined to the first.
    pub is_closed: bool,
    /// The points.
    pub points: Vec<Point>,
}

/// A polygon.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    /// The smallest box that has it.
    pub bounds: Corners,
    /// Its vertices.
    pub points: Vec<Point>,
}

#[cold]
fn bad_value() -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, "a geometric value does not have its size")
}

fn number(bytes: &[u8], at: usize) -> SqlResult<f64> {
    let bytes = bytes.get(at * 8..at * 8 + 8).and_then(|b| b.try_into().ok());
    Ok(f64::from_le_bytes(bytes.ok_or_else(bad_value)?))
}

fn point(bytes: &[u8], at: usize) -> SqlResult<Point> {
    Ok(Point { x: number(bytes, at)?, y: number(bytes, at + 1)? })
}

/// The points of a value of variable size after its header.
fn points(bytes: &[u8], header: usize) -> SqlResult<Vec<Point>> {
    let points = bytes.get(header..).ok_or_else(bad_value)?;
    let count = bytes.first_chunk().map(|b| i32::from_le_bytes(*b));
    if points.is_empty() || usize::try_from(count.unwrap_or(0)).ok() != Some(points.len() / 16) {
        return Err(bad_value());
    }
    (0..points.len() / 16).map(|n| point(points, n * 2)).collect()
}

fn bytes(numbers: &[f64]) -> Datum {
    Datum::bytes(numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>())
}

fn with_points(mut header: Vec<u8>, points: &[Point]) -> Datum {
    header.reserve(points.len() * 16);
    for p in points {
        header.extend(p.x.to_le_bytes());
        header.extend(p.y.to_le_bytes());
    }
    Datum::bytes(header)
}

macro_rules! value {
    ($type:ident, |$b:ident| $read:expr, |$v:ident| $write:expr) => {
        impl Arg<'_> for $type {
            fn read(value: &Datum) -> SqlResult<Self> {
                let $b = value.as_bytes()?;
                Ok($read)
            }
        }

        impl From<$type> for Datum {
            fn from($v: $type) -> Datum {
                $write
            }
        }
    };
}

value!(Point, |b| point(b, 0)?, |p| bytes(&[p.x, p.y]));
value!(Segment, |b| Segment(point(b, 0)?, point(b, 2)?), |s| bytes(&[s.0.x, s.0.y, s.1.x, s.1.y]));
value!(Line, |b| Line { a: number(b, 0)?, b: number(b, 1)?, c: number(b, 2)? }, |l| bytes(&[
    l.a, l.b, l.c
]));
value!(Corners, |b| Corners { high: point(b, 0)?, low: point(b, 2)? }, |b| bytes(&[
    b.high.x, b.high.y, b.low.x, b.low.y
]));
value!(Circle, |b| Circle { center: point(b, 0)?, radius: number(b, 2)? }, |c| bytes(&[
    c.center.x, c.center.y, c.radius
]));
value!(
    Path,
    |b| Path { is_closed: b.get(4).is_some_and(|b| *b != 0), points: points(b, 12)? },
    |p| {
        let mut header = (p.points.len() as i32).to_le_bytes().to_vec();
        header.extend(i32::from(p.is_closed).to_le_bytes());
        header.extend([0; 4]);
        with_points(header, &p.points)
    }
);
value!(
    Polygon,
    |b| {
        let bounds = b.get(4..36).ok_or_else(bad_value)?;
        let bounds = Corners { high: point(bounds, 0)?, low: point(bounds, 2)? };
        Polygon { bounds, points: points(b, 36)? }
    },
    |p| {
        let mut header = (p.points.len() as i32).to_le_bytes().to_vec();
        for n in [p.bounds.high.x, p.bounds.high.y, p.bounds.low.x, p.bounds.low.y] {
            header.extend(n.to_le_bytes());
        }
        with_points(header, &p.points)
    }
);

impl Point {
    /// Whether two points are the same but for the last digits.
    pub fn is_same(self, other: Point) -> bool {
        if self.x.is_nan() || self.y.is_nan() || other.x.is_nan() || other.y.is_nan() {
            return compare_f64(self.x, other.x).is_eq() && compare_f64(self.y, other.y).is_eq();
        }
        is_eq(self.x, other.x) && is_eq(self.y, other.y)
    }

    /// How far it is from another one.
    pub fn distance(self, other: Point) -> SqlResult<f64> {
        Ok(sub(self.x, other.x)?.hypot(sub(self.y, other.y)?))
    }

    /// The slope of the line that two points are in.
    fn slope(self, other: Point) -> SqlResult<f64> {
        if is_eq(self.x, other.x) {
            return Ok(f64::INFINITY);
        }
        if is_eq(self.y, other.y) {
            return Ok(0.0);
        }
        div(sub(self.y, other.y)?, sub(self.x, other.x)?)
    }

    /// The slope of the lines perpendicular to that one.
    fn inverse_slope(self, other: Point) -> SqlResult<f64> {
        if is_eq(self.x, other.x) {
            return Ok(0.0);
        }
        if is_eq(self.y, other.y) {
            return Ok(f64::INFINITY);
        }
        div(sub(self.x, other.x)?, sub(other.y, self.y)?)
    }

    fn plus(self, other: Point) -> SqlResult<Point> {
        Ok(Point { x: add(self.x, other.x)?, y: add(self.y, other.y)? })
    }

    fn minus(self, other: Point) -> SqlResult<Point> {
        Ok(Point { x: sub(self.x, other.x)?, y: sub(self.y, other.y)? })
    }

    /// The product as complex numbers, which turns and scales.
    fn times(self, other: Point) -> SqlResult<Point> {
        Ok(Point {
            x: sub(mul(self.x, other.x)?, mul(self.y, other.y)?)?,
            y: add(mul(self.x, other.y)?, mul(self.y, other.x)?)?,
        })
    }

    fn over(self, other: Point) -> SqlResult<Point> {
        let by = add(mul(other.x, other.x)?, mul(other.y, other.y)?)?;
        Ok(Point {
            x: div(add(mul(self.x, other.x)?, mul(self.y, other.y)?)?, by)?,
            y: div(sub(mul(self.y, other.x)?, mul(self.x, other.y)?)?, by)?,
        })
    }

    /// The point in the middle of two.
    fn middle(self, other: Point) -> SqlResult<Point> {
        Ok(Point { x: div(add(self.x, other.x)?, 2.0)?, y: div(add(self.y, other.y)?, 2.0)? })
    }
}

impl Corners {
    /// The box with two opposite corners.
    pub fn new(a: Point, b: Point) -> Corners {
        let order = |a, b| if compare_f64(a, b).is_gt() { (a, b) } else { (b, a) };
        let ((high_x, low_x), (high_y, low_y)) = (order(a.x, b.x), order(a.y, b.y));
        Corners { high: Point { x: high_x, y: high_y }, low: Point { x: low_x, y: low_y } }
    }

    /// The smallest box with some points; at least one.
    fn around(points: &[Point]) -> Corners {
        let first = points.first().copied().unwrap_or_default();
        points.iter().fold(Corners { high: first, low: first }, |b, p| b.union(Corners::at(*p)))
    }

    /// The box of only a point.
    fn at(point: Point) -> Corners {
        Corners { high: point, low: point }
    }

    /// The smallest box with two others.
    pub fn union(self, other: Corners) -> Corners {
        Corners {
            high: Point { x: max(self.high.x, other.high.x), y: max(self.high.y, other.high.y) },
            low: Point { x: min(self.low.x, other.low.x), y: min(self.low.y, other.low.y) },
        }
    }

    /// Whether two boxes have something in common.
    pub fn overlaps(self, other: Corners) -> bool {
        is_le(self.low.x, other.high.x)
            && is_le(other.low.x, self.high.x)
            && is_le(self.low.y, other.high.y)
            && is_le(other.low.y, self.high.y)
    }

    fn intersection(self, other: Corners) -> Option<Corners> {
        self.overlaps(other).then(|| Corners {
            high: Point { x: min(self.high.x, other.high.x), y: min(self.high.y, other.high.y) },
            low: Point { x: max(self.low.x, other.low.x), y: max(self.low.y, other.low.y) },
        })
    }

    /// Whether another box is in this one.
    pub fn contains(self, other: Corners) -> bool {
        is_ge(self.high.x, other.high.x)
            && is_le(self.low.x, other.low.x)
            && is_ge(self.high.y, other.high.y)
            && is_le(self.low.y, other.low.y)
    }

    /// Whether a point is in this box.
    pub fn has(self, p: Point) -> bool {
        self.high.x >= p.x && self.low.x <= p.x && self.high.y >= p.y && self.low.y <= p.y
    }

    fn width(self) -> SqlResult<f64> {
        sub(self.high.x, self.low.x)
    }

    fn height(self) -> SqlResult<f64> {
        sub(self.high.y, self.low.y)
    }

    fn area(self) -> SqlResult<f64> {
        mul(self.width()?, self.height()?)
    }

    fn center(self) -> SqlResult<Point> {
        self.high.middle(self.low)
    }

    /// The sides, in the order in which they are looked at.
    fn sides(self) -> [Segment; 4] {
        let upper_left = Point { x: self.low.x, y: self.high.y };
        let lower_right = Point { x: self.high.x, y: self.low.y };
        [
            Segment(self.low, upper_left),
            Segment(self.high, upper_left),
            Segment(self.low, lower_right),
            Segment(self.high, lower_right),
        ]
    }
}

impl Circle {
    fn area(self) -> SqlResult<f64> {
        mul(mul(self.radius, self.radius)?, std::f64::consts::PI)
    }

    /// The box in the circle, with its corners on it.
    fn inner_box(self) -> SqlResult<Corners> {
        let delta = div(self.radius, 2f64.sqrt())?;
        let Point { x, y } = self.center;
        let (high_x, low_x) = (add(x, delta)?, sub(x, delta)?);
        let (high_y, low_y) = (add(y, delta)?, sub(y, delta)?);
        Ok(Corners { high: Point { x: high_x, y: high_y }, low: Point { x: low_x, y: low_y } })
    }

    /// How far a point is from the circle, or 0 if it is in it.
    fn distance(self, point: Point) -> SqlResult<f64> {
        Ok(not_below_zero(sub(point.distance(self.center)?, self.radius)?))
    }
}

/// A distance, that is 0 for what overlaps.
fn not_below_zero(distance: f64) -> f64 {
    if distance < 0.0 { 0.0 } else { distance }
}

/// Registers the functions of geometry.
pub fn register(table: &mut FnTable) {
    functions::register(table);
    text::register(table);
}
