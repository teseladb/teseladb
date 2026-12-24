//! Paths and polygons.

use teseladb_rel_core::SqlError;
use teseladb_rel_core::{Session, SqlResult, states};

use super::{
    Circle, Corners, Path, Point, Polygon, Segment, is_eq, is_ge, is_gt, is_le, is_lt, is_zero,
};
use crate::float::{add, compare_f64, div, mul, sub};
use crate::support::bad_parameter;

/// The segments of some points, from the one that joins the last to the first.
fn segments(points: &[Point], is_closed: bool) -> impl Iterator<Item = Segment> + Clone {
    let last = points.last().zip(points.first()).filter(|_| is_closed);
    let last = last.map(|(last, first)| Segment(*last, *first));
    last.into_iter().chain(points.windows(2).map(|two| Segment(two[0], two[1])))
}

/// The least distance between segments of two sides.
fn distance<A: Iterator<Item = Segment>>(
    a: impl Fn() -> A,
    b: impl Iterator<Item = Segment> + Clone,
) -> SqlResult<Option<f64>> {
    let mut least: Option<f64> = None;
    for one in a() {
        for two in b.clone() {
            let far = one.near_segment(two)?.0;
            if least.is_none_or(|least| compare_f64(far, least).is_lt()) {
                least = Some(far);
            }
        }
    }
    Ok(least)
}

impl Path {
    fn segments(&self) -> impl Iterator<Item = Segment> + Clone {
        segments(&self.points, self.is_closed)
    }

    /// The area of a closed path.
    pub fn area(&self) -> SqlResult<Option<f64>> {
        if !self.is_closed {
            return Ok(None);
        }
        let mut area = 0.0;
        for (i, p) in self.points.iter().enumerate() {
            let next = self.points[(i + 1) % self.points.len()];
            area = add(area, mul(p.x, next.y)?)?;
            area = sub(area, mul(p.y, next.x)?)?;
        }
        div(area.abs(), 2.0).map(Some)
    }

    /// The sum of its segments.
    pub fn length(&self) -> SqlResult<f64> {
        self.segments().try_fold(0.0, |all, segment| add(all, segment.length()?))
    }

    /// Whether two paths have a point in common.
    pub fn crosses(&self, other: &Path) -> SqlResult<bool> {
        if !Corners::around(&self.points).overlaps(Corners::around(&other.points)) {
            return Ok(false);
        }
        for one in self.segments() {
            for two in other.segments() {
                if one.crossing(two)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// How far the nearest segments are.
    pub fn distance(&self, other: &Path) -> SqlResult<Option<f64>> {
        distance(|| self.segments(), other.segments())
    }

    /// How far a point is from the nearest segment, or 0 if there is none.
    pub fn distance_to(&self, point: Point) -> SqlResult<f64> {
        let mut least: Option<f64> = None;
        for segment in self.segments() {
            let far = segment.near(point)?.0;
            if least.is_none_or(|least| compare_f64(far, least).is_lt()) {
                least = Some(far);
            }
        }
        Ok(least.unwrap_or(0.0))
    }

    /// Whether a point is on an open path, or in a closed one.
    pub fn has(&self, point: Point) -> SqlResult<bool> {
        if self.is_closed {
            return is_inside(point, &self.points);
        }
        for Segment(from, to) in self.segments() {
            if is_eq(add(point.distance(from)?, point.distance(to)?)?, from.distance(to)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Changes each point.
    pub fn map(mut self, change: impl Fn(Point) -> SqlResult<Point>) -> SqlResult<Path> {
        for p in &mut self.points {
            *p = change(*p)?;
        }
        Ok(self)
    }
}

impl Polygon {
    /// The polygon with these vertices.
    pub fn new(points: Vec<Point>) -> Polygon {
        Polygon { bounds: Corners::around(&points), points }
    }

    fn segments(&self) -> impl Iterator<Item = Segment> + Clone {
        segments(&self.points, true)
    }

    /// Whether a point is in the polygon or on its border.
    pub fn has(&self, point: Point) -> SqlResult<bool> {
        is_inside(point, &self.points)
    }

    /// Whether two polygons have the same vertices in the same order or in the opposite one, from any of them.
    pub fn is_same(&self, other: &Polygon) -> bool {
        let (a, b) = (&self.points, &other.points);
        let n = a.len();
        n == b.len()
            && (0..n).any(|i| {
                (0..n).all(|k| b[(i + k) % n].is_same(a[k]))
                    || (0..n).all(|k| b[(i + n - k) % n].is_same(a[k]))
            })
    }

    /// Whether two polygons have a point in common.
    pub fn overlaps(&self, other: &Polygon) -> SqlResult<bool> {
        if !self.bounds.overlaps(other.bounds) {
            return Ok(false);
        }
        for one in self.segments() {
            for two in other.segments() {
                if one.crossing(two)?.is_some() {
                    return Ok(true);
                }
            }
        }
        // One can be in the other.
        Ok(other.has(self.points[0])? || self.has(other.points[0])?)
    }

    /// Whether another polygon is in this one.
    pub fn contains(&self, s: &Session, other: &Polygon) -> SqlResult<bool> {
        if !self.bounds.contains(other.bounds) {
            return Ok(false);
        }
        for segment in other.segments() {
            if !self.has_segment(s, segment, 0)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a segment is in the polygon, looking from one of the sides on.
    fn has_segment(&self, s: &Session, t: Segment, start: usize) -> SqlResult<bool> {
        s.check_stack()?;
        let mut has_crossed = false;
        let mut from = self.points[start.checked_sub(1).unwrap_or(self.points.len() - 1)];
        for (i, to) in self.points.iter().enumerate().skip(start) {
            s.check()?;
            let side = Segment(from, *to);
            from = *to;
            let is_in = if side.has(t.0)? {
                if side.has(t.1)? {
                    return Ok(true);
                }
                self.has_touching(s, t, side, i + 1)?
            } else if side.has(t.1)? {
                self.has_touching(s, Segment(t.1, t.0), side, i + 1)?
            } else if let Some(at) = t.crossing(side)? {
                has_crossed = true;
                self.has_segment(s, Segment(t.0, at), i + 1)?
                    && self.has_segment(s, Segment(t.1, at), i + 1)?
            } else {
                true
            };
            if !is_in {
                return Ok(false);
            }
        }
        if has_crossed {
            return Ok(true);
        }
        // It does not cross any side: it is all in or all out.
        self.has(t.0.middle(t.1)?)
    }

    /// The same for a segment whose first end is on a side.
    fn has_touching(
        &self,
        s: &Session,
        t: Segment,
        side: Segment,
        start: usize,
    ) -> SqlResult<bool> {
        let rest = |end| self.has_segment(s, Segment(t.1, end), start);
        if t.0.is_same(side.0) {
            return if t.has(side.1)? { rest(side.1) } else { Ok(true) };
        }
        if t.0.is_same(side.1) {
            return if t.has(side.0)? { rest(side.0) } else { Ok(true) };
        }
        if t.has(side.0)? {
            return rest(side.0);
        }
        if t.has(side.1)? { rest(side.1) } else { Ok(true) }
    }

    /// How far the nearest segments are.
    pub fn distance(&self, other: &Polygon) -> SqlResult<Option<f64>> {
        if self.overlaps(other)? {
            return Ok(Some(0.0));
        }
        distance(|| self.segments(), other.segments())
    }

    /// How far a point is, or 0 if it is in the polygon.
    pub fn distance_to(&self, point: Point) -> SqlResult<f64> {
        if self.has(point)? {
            return Ok(0.0);
        }
        // The side that closes it is taken from the first vertex.
        let mut least = Segment(self.points[0], self.points[self.points.len() - 1]).near(point)?.0;
        for segment in self.segments().skip(1) {
            let far = segment.near(point)?.0;
            if compare_f64(far, least).is_lt() {
                least = far;
            }
        }
        Ok(least)
    }

    /// The circle with the mean of the vertices and of their distances to it.
    pub fn to_circle(&self) -> SqlResult<Circle> {
        let count = self.points.len() as f64;
        let sum = self.points.iter().try_fold(Point::default(), |sum, p| sum.plus(*p))?;
        let center = Point { x: div(sum.x, count)?, y: div(sum.y, count)? };
        let mut radius = 0.0;
        for p in &self.points {
            radius = add(radius, p.distance(center)?)?;
        }
        Ok(Circle { center, radius: div(radius, count)? })
    }

    /// The polygon with some points of a circle.
    pub fn from_circle(count: i32, circle: Circle) -> SqlResult<Polygon> {
        if is_zero(circle.radius) {
            return Err(SqlError::unsupported("cannot convert circle with radius zero to polygon"));
        }
        if count < 2 {
            return Err(bad_parameter("must request at least 2 points"));
        }
        check_count(count as usize, POLYGON_HEADER)?;
        let step = div(2.0 * std::f64::consts::PI, f64::from(count))?;
        let points = (0..count).map(|i| {
            let angle = mul(step, f64::from(i))?;
            Ok(Point {
                x: sub(circle.center.x, mul(circle.radius, angle.cos())?)?,
                y: add(circle.center.y, mul(circle.radius, angle.sin())?)?,
            })
        });
        Ok(Polygon::new(points.collect::<SqlResult<_>>()?))
    }
}

/// The bytes before the points of a path in the reference, which counts them for its limits.
pub const PATH_HEADER: usize = 16;
/// The same of a polygon.
pub const POLYGON_HEADER: usize = 40;

/// Fails if a value with this many points would be too large.
pub fn check_count(count: usize, header: usize) -> SqlResult<()> {
    if count * 16 + header <= i32::MAX as usize {
        return Ok(());
    }
    Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too many points requested"))
}

/// Whether a point is in a polygon or on its border.
fn is_inside(p: Point, points: &[Point]) -> SqlResult<bool> {
    let first = points[0].minus(p)?;
    let (mut last, mut crossings) = (first, 0);
    for at in &points[1..] {
        let at = at.minus(p)?;
        let Some(crossing) = crossing(at, last)? else { return Ok(true) };
        (crossings, last) = (crossings + crossing, at);
    }
    let Some(crossing) = crossing(first, last)? else { return Ok(true) };
    Ok(crossings + crossing != 0)
}

/// How a side crosses the half line from the origin to the right: 2 or -2, half of it if it ends there, or `None` if the
/// origin is on the side.
fn crossing(at: Point, last: Point) -> SqlResult<Option<i32>> {
    let Point { x, y } = at;
    if is_zero(y) {
        if is_zero(x) {
            return Ok(None);
        }
        if is_gt(x, 0.0) {
            if is_zero(last.y) {
                return Ok(is_gt(last.x, 0.0).then_some(0));
            }
            return Ok(Some(if is_lt(last.y, 0.0) { 1 } else { -1 }));
        }
        if is_zero(last.y) {
            return Ok(is_lt(last.x, 0.0).then_some(0));
        }
        return Ok(Some(0));
    }
    let sign = if is_gt(y, 0.0) { 1 } else { -1 };
    let is_beyond = |v| (sign < 0 && is_lt(v, 0.0)) || (sign > 0 && is_gt(v, 0.0));
    if is_zero(last.y) {
        return Ok(Some(if is_lt(last.x, 0.0) { 0 } else { sign }));
    }
    if is_beyond(last.y) {
        return Ok(Some(0));
    }
    if is_ge(x, 0.0) && is_gt(last.x, 0.0) {
        return Ok(Some(2 * sign));
    }
    if is_lt(x, 0.0) && is_le(last.x, 0.0) {
        return Ok(Some(0));
    }
    let z = sub(mul(sub(x, last.x)?, y)?, mul(sub(y, last.y)?, x)?)?;
    if is_zero(z) {
        return Ok(None);
    }
    Ok(Some(if is_beyond(z) { 0 } else { 2 * sign }))
}
