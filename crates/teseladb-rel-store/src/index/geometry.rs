//! The geometric values as the classes of operators read them: the numbers of each struct of the reference one after
//! another, without the header of the types of variable length.

use std::cmp::Ordering;

use teseladb_rel_core::functions::F_POINT_DISTANCE;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use crate::key::corrupted;

/// The strategies of the classes of two dimensions.
pub mod strategy {
    /// Number 1.
    pub const LEFT: u16 = 1;
    /// Number 2.
    pub const OVER_LEFT: u16 = 2;
    /// Number 3.
    pub const OVERLAP: u16 = 3;
    /// Number 4.
    pub const OVER_RIGHT: u16 = 4;
    /// Number 5.
    pub const RIGHT: u16 = 5;
    /// Number 6.
    pub const SAME: u16 = 6;
    /// Number 7.
    pub const CONTAINS: u16 = 7;
    /// Number 8.
    pub const CONTAINED: u16 = 8;
    /// Number 9.
    pub const OVER_BELOW: u16 = 9;
    /// Number 10.
    pub const BELOW: u16 = 10;
    /// Number 11.
    pub const ABOVE: u16 = 11;
    /// Number 12.
    pub const OVER_ABOVE: u16 = 12;
    /// Number 29.
    pub const OLD_BELOW: u16 = 29;
    /// Number 30.
    pub const OLD_ABOVE: u16 = 30;
}

/// `EPSILON`.
const EPSILON: f64 = 1.0E-06;

/// `FPeq`.
pub fn near(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= EPSILON
}

/// `FPlt`.
pub fn less(a: f64, b: f64) -> bool {
    a + EPSILON < b
}

/// `FPle`.
pub fn at_most(a: f64, b: f64) -> bool {
    a <= b + EPSILON
}

/// `FPgt`.
pub fn more(a: f64, b: f64) -> bool {
    a > b + EPSILON
}

/// `FPge`.
pub fn at_least(a: f64, b: f64) -> bool {
    a + EPSILON >= b
}

/// `float8_cmp_internal`: not a number is equal to itself and over the rest.
pub fn order(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

fn overflow() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: overflow")
}

fn checked(result: f64, a: f64, b: f64) -> SqlResult<f64> {
    let new = result.is_infinite() && !a.is_infinite() && !b.is_infinite();
    if new { Err(overflow()) } else { Ok(result) }
}

/// `float8_pl`.
pub fn plus(a: f64, b: f64) -> SqlResult<f64> {
    checked(a + b, a, b)
}

/// `float8_mi`.
pub fn minus(a: f64, b: f64) -> SqlResult<f64> {
    checked(a - b, a, b)
}

/// `float8_mul`.
pub fn times(a: f64, b: f64) -> SqlResult<f64> {
    let result = a * b;
    if result == 0.0 && a != 0.0 && b != 0.0 {
        let message = "value out of range: underflow";
        return Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message));
    }
    checked(result, a, b)
}

/// A point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    /// Its two numbers.
    pub at: [f64; 2],
}

/// `point_distance`.
pub fn between(s: &mut Session, a: Point, b: Point) -> SqlResult<f64> {
    let args = [Some(a.datum()), Some(b.datum())];
    s.call(F_POINT_DISTANCE, Oid::INVALID, &args)?.map_or(Ok(0.0), |d| d.as_f64())
}

/// A box, by its opposite corners.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// The upper right.
    pub high: Point,
    /// The lower left.
    pub low: Point,
}

fn numbers<const N: usize>(bytes: &[u8]) -> SqlResult<[f64; N]> {
    let bad = || corrupted("a geometric value");
    let mut out = [0.0; N];
    let mut each = bytes.as_chunks::<8>().0.iter();
    for number in &mut out {
        *number = f64::from_le_bytes(*each.next().ok_or_else(bad)?);
    }
    Ok(out)
}

fn datum(numbers: &[f64]) -> Datum {
    numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>().into()
}

impl Point {
    /// Reads a `point`.
    pub fn read(value: &Datum) -> SqlResult<Point> {
        Ok(Point { at: numbers(value.as_bytes()?)? })
    }

    /// The value of type `point`.
    pub fn datum(self) -> Datum {
        datum(&self.at)
    }
}

impl Rect {
    fn of([high_x, high_y, low_x, low_y]: [f64; 4]) -> Rect {
        Rect { high: Point { at: [high_x, high_y] }, low: Point { at: [low_x, low_y] } }
    }

    /// Reads a `box`.
    pub fn read(value: &Datum) -> SqlResult<Rect> {
        numbers(value.as_bytes()?).map(Rect::of)
    }

    /// The box around a `polygon`, which it keeps after the number of its points.
    pub fn of_polygon(value: &Datum) -> SqlResult<Rect> {
        let rest = value.as_bytes()?.get(4..).ok_or_else(|| corrupted("a polygon"))?;
        numbers(rest).map(Rect::of)
    }

    /// The box around a `circle`.
    pub fn of_circle(value: &Datum) -> SqlResult<Rect> {
        let [x, y, radius] = numbers(value.as_bytes()?)?;
        Ok(Rect {
            high: Point { at: [plus(x, radius)?, plus(y, radius)?] },
            low: Point { at: [minus(x, radius)?, minus(y, radius)?] },
        })
    }

    /// The value of type `box`.
    pub fn datum(&self) -> Datum {
        datum(&[self.high.at, self.low.at].concat())
    }

    /// Grows to hold another.
    pub fn add(&mut self, other: &Rect) {
        for i in 0..2 {
            if order(self.high.at[i], other.high.at[i]).is_lt() {
                self.high.at[i] = other.high.at[i];
            }
            if order(self.low.at[i], other.low.at[i]).is_gt() {
                self.low.at[i] = other.low.at[i];
            }
        }
    }

    /// The one that holds two.
    #[must_use]
    pub fn with(mut self, other: &Rect) -> Rect {
        self.add(other);
        self
    }

    /// Its area.
    pub fn size(&self) -> SqlResult<f64> {
        let ([right, top], [left, bottom]) = (self.high.at, self.low.at);
        if order(right, left).is_le() || order(top, bottom).is_le() {
            return Ok(0.0);
        }
        if right.is_nan() || top.is_nan() {
            return Ok(f64::INFINITY);
        }
        times(minus(right, left)?, minus(top, bottom)?)
    }
}
