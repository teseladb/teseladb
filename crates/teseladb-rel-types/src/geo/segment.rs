//! Lines and segments, and the point of one that is nearest to something.

use teseladb_rel_core::SqlResult;

use super::{Corners, Line, Point, Segment, is_eq, is_zero, max, min};
use crate::float::{add, compare_f64, div, mul, sub};

/// A distance and the point where it is.
pub type Near = (f64, Point);

/// Whether a distance is less than another one, with `NaN` after the others.
fn is_nearer(a: Near, b: Near) -> bool {
    compare_f64(a.0, b.0).is_lt()
}

fn nearest(a: Near, b: Near) -> Near {
    if is_nearer(b, a) { b } else { a }
}

impl Line {
    /// The line through a point with a slope.
    pub fn new(point: Point, slope: f64) -> SqlResult<Line> {
        Ok(if slope.is_infinite() {
            Line { a: -1.0, b: 0.0, c: point.x }
        } else if slope == 0.0 {
            Line { a: 0.0, b: -1.0, c: point.y }
        } else {
            // Adding zero takes away the sign of a zero.
            Line { a: slope, b: -1.0, c: sub(point.y, mul(slope, point.x)?)? + 0.0 }
        })
    }

    /// Its slope, that is infinite for what goes up straight.
    pub fn slope(self) -> SqlResult<f64> {
        if is_zero(self.a) {
            return Ok(0.0);
        }
        if is_zero(self.b) {
            return Ok(f64::INFINITY);
        }
        div(self.a, -self.b)
    }

    fn inverse_slope(self) -> SqlResult<f64> {
        if is_zero(self.a) {
            return Ok(f64::INFINITY);
        }
        if is_zero(self.b) {
            return Ok(0.0);
        }
        div(self.b, self.a)
    }

    /// Whether two lines make a right angle.
    pub fn is_perpendicular(self, other: Line) -> SqlResult<bool> {
        if is_zero(self.a) {
            return Ok(is_zero(other.b));
        }
        if is_zero(other.a) {
            return Ok(is_zero(self.b));
        }
        if is_zero(self.b) {
            return Ok(is_zero(other.a));
        }
        if is_zero(other.b) {
            return Ok(is_zero(self.a));
        }
        Ok(is_eq(div(mul(self.a, other.a)?, mul(self.b, other.b)?)?, -1.0))
    }

    /// Whether two lines are the same, with factors in proportion.
    pub fn is_same(self, other: Line) -> SqlResult<bool> {
        let pairs = [(self.a, other.a), (self.b, other.b), (self.c, other.c)];
        if pairs.iter().any(|(a, b)| a.is_nan() || b.is_nan()) {
            return Ok(pairs.iter().all(|(a, b)| compare_f64(*a, *b).is_eq()));
        }
        let ratio = match pairs.iter().find(|(_, b)| !is_zero(*b)) {
            Some((a, b)) => div(*a, *b)?,
            None => 1.0,
        };
        for (a, b) in pairs {
            if !is_eq(a, mul(ratio, b)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// How far two lines are.
    pub fn distance(self, other: Line) -> SqlResult<f64> {
        if self.crossing(other)?.is_some() {
            return Ok(0.0);
        }
        let is_usable = |a: f64, b: f64| !is_zero(a) && !a.is_nan() && !is_zero(b) && !b.is_nan();
        let ratio = if is_usable(self.a, other.a) {
            div(self.a, other.a)?
        } else if is_usable(self.b, other.b) {
            div(self.b, other.b)?
        } else {
            1.0
        };
        div(sub(self.c, mul(ratio, other.c)?)?.abs(), self.a.hypot(self.b))
    }

    /// The point where two lines cross, unless they are parallel.
    pub fn crossing(self, other: Line) -> SqlResult<Option<Point>> {
        let (one, two) = if !is_zero(self.b) {
            (self, other)
        } else if !is_zero(other.b) {
            (other, self)
        } else {
            return Ok(None);
        };
        if is_eq(two.a, mul(one.a, div(two.b, one.b)?)?) {
            return Ok(None);
        }
        let x = div(
            sub(mul(one.b, two.c)?, mul(two.b, one.c)?)?,
            sub(mul(one.a, two.b)?, mul(two.a, one.b)?)?,
        )?;
        let y = div(-add(mul(one.a, x)?, one.c)?, one.b)?;
        Ok(Some(Point { x: x + 0.0, y: y + 0.0 }))
    }

    /// Whether a point is on it.
    pub fn has(self, p: Point) -> SqlResult<bool> {
        Ok(is_zero(add(add(mul(self.a, p.x)?, mul(self.b, p.y)?)?, self.c)?))
    }

    /// The point of the line nearest to one. It is at `NaN` when there is none.
    pub fn near(self, point: Point) -> SqlResult<Near> {
        match Line::new(point, self.inverse_slope()?)?.crossing(self)? {
            Some(near) => Ok((near.distance(point)?, near)),
            None => Ok((f64::NAN, point)),
        }
    }
}

impl Segment {
    /// How long it is.
    pub fn length(self) -> SqlResult<f64> {
        self.0.distance(self.1)
    }

    /// Its slope, that is infinite for what goes up straight.
    pub fn slope(self) -> SqlResult<f64> {
        self.0.slope(self.1)
    }

    /// The slope of the lines perpendicular to it.
    pub fn inverse_slope(self) -> SqlResult<f64> {
        self.0.inverse_slope(self.1)
    }

    /// Whether a point is on it.
    pub fn has(self, p: Point) -> SqlResult<bool> {
        Ok(is_eq(p.distance(self.0)? + p.distance(self.1)?, self.length()?))
    }

    /// The point where it crosses a line.
    pub fn crossing_line(self, line: Line) -> SqlResult<Option<Point>> {
        let Some(point) = Line::new(self.0, self.slope()?)?.crossing(line)? else {
            return Ok(None);
        };
        if !self.has(point)? {
            return Ok(None);
        }
        // An end that is as good is better, because it has no error.
        let end = [self.0, self.1].into_iter().find(|end| end.is_same(point));
        Ok(Some(end.unwrap_or(point)))
    }

    /// The point where it crosses another segment.
    pub fn crossing(self, other: Segment) -> SqlResult<Option<Point>> {
        let line = Line::new(other.0, other.slope()?)?;
        match self.crossing_line(line)? {
            Some(point) if other.has(point)? => Ok(Some(point)),
            _ => Ok(None),
        }
    }

    /// Its point nearest to a line.
    pub fn near_line(self, line: Line) -> SqlResult<Near> {
        if let Some(point) = self.crossing_line(line)? {
            return Ok((0.0, point));
        }
        let (first, second) = (line.near(self.0)?.0, line.near(self.1)?.0);
        Ok(if first < second { (first, self.0) } else { (second, self.1) })
    }

    /// Its point nearest to one.
    pub fn near(self, point: Point) -> SqlResult<Near> {
        let across = Line::new(point, self.inverse_slope()?)?;
        let (_, near) = self.near_line(across)?;
        Ok((near.distance(point)?, near))
    }

    /// Its point nearest to another segment.
    pub fn near_segment(self, other: Segment) -> SqlResult<Near> {
        if let Some(point) = self.crossing(other)? {
            return Ok((0.0, point));
        }
        let near = nearest(self.near(other.0)?, self.near(other.1)?);
        let near = nearest(near, (other.near(self.0)?.0, self.0));
        Ok(nearest(near, (other.near(self.1)?.0, self.1)))
    }
}

impl Corners {
    /// Its point nearest to one.
    pub fn near(self, point: Point) -> SqlResult<Near> {
        if self.has(point) {
            return Ok((0.0, point));
        }
        let [first, rest @ ..] = self.sides();
        let first = first.near(point)?;
        rest.iter().try_fold(first, |near, side| Ok(nearest(near, side.near(point)?)))
    }

    /// Its point nearest to a segment. If they cross, the one of the segment nearest to the center.
    pub fn near_segment(self, segment: Segment) -> SqlResult<Near> {
        if self.crosses(segment)? {
            return Ok((0.0, segment.near(self.center()?)?.1));
        }
        self.near_outside(segment)
    }

    /// How far it is from a segment.
    pub fn distance_to(self, segment: Segment) -> SqlResult<f64> {
        if self.crosses(segment)? { Ok(0.0) } else { Ok(self.near_outside(segment)?.0) }
    }

    fn near_outside(self, segment: Segment) -> SqlResult<Near> {
        let [first, rest @ ..] = self.sides();
        let first = first.near_segment(segment)?;
        rest.iter().try_fold(first, |near, side| Ok(nearest(near, side.near_segment(segment)?)))
    }

    /// Whether a segment has something in it.
    pub fn crosses(self, segment: Segment) -> SqlResult<bool> {
        let Segment(a, b) = segment;
        let around = Corners {
            low: Point { x: min(a.x, b.x), y: min(a.y, b.y) },
            high: Point { x: max(a.x, b.x), y: max(a.y, b.y) },
        };
        if !around.overlaps(self) {
            return Ok(false);
        }
        if self.has(a) || self.has(b) {
            return Ok(true);
        }
        for side in self.sides() {
            if side.crossing(segment)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a line goes through it.
    pub fn crosses_line(self, line: Line) -> SqlResult<bool> {
        for side in self.sides() {
            if side.crossing_line(line)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
