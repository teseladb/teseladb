//! The functions and operators of geometry.

use teseladb_rel_core::{FnCall, FnTable, Session, SqlResult};

use super::polygon::{PATH_HEADER, check_count};
use super::segment::Near;
use super::text::ONE_POINT;
use super::{
    Circle, Corners, Line, Path, Point, Polygon, Segment, is_eq, is_ge, is_gt, is_le, is_lt, is_ne,
    is_zero, not_below_zero,
};
use crate::float::{add, mul, sub};
use crate::support::{Ret, bad_parameter, f, get, ok, soft};

/// The point of a distance, unless it is not a number.
fn nearest((distance, point): Near) -> Ret {
    if distance.is_nan() { Ok(None) } else { ok(point) }
}

/// A function whose body gives its result as an option.
macro_rules! some {
    (|$($name:ident : $type:ty),*| $body:expr) => {
        (|_s: &mut Session, c: &mut FnCall<'_>| -> Ret {
            let _args = c.args;
            let mut _n = 0;
            $(let $name: $type = get(_args, _n)?; _n += 1;)*
            Ok($body.map(Into::into))
        }) as teseladb_rel_core::PgFn
    };
}

fn line_through(a: Point, b: Point) -> SqlResult<Line> {
    if a.is_same(b) {
        return Err(bad_parameter(ONE_POINT));
    }
    Line::new(a, a.slope(b)?)
}

fn to_polygon(path: Path) -> SqlResult<Polygon> {
    if !path.is_closed {
        return Err(bad_parameter("open path cannot be converted to polygon"));
    }
    Ok(Polygon::new(path.points))
}

fn join(mut a: Path, b: &Path) -> SqlResult<Option<Path>> {
    if a.is_closed || b.is_closed {
        return Ok(None);
    }
    check_count(a.points.len() + b.points.len(), PATH_HEADER)?;
    a.points.extend(&b.points);
    Ok(Some(a))
}

fn polygon_of(b: Corners) -> Polygon {
    let points =
        vec![b.low, Point { x: b.low.x, y: b.high.y }, b.high, Point { x: b.high.x, y: b.low.y }];
    Polygon { bounds: Corners::new(b.high, b.low), points }
}

fn circle_around(b: Corners) -> SqlResult<Circle> {
    let center = b.center()?;
    Ok(Circle { center, radius: center.distance(b.high)? })
}

fn contains(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(get::<Polygon>(c.args, 0)?.contains(s, &get(c.args, 1)?)?)
}

fn is_contained(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(get::<Polygon>(c.args, 1)?.contains(s, &get(c.args, 0)?)?)
}

fn near_segments(s: Segment, t: Segment) -> Ret {
    if s.slope()? == t.slope()? {
        return Ok(None);
    }
    nearest(t.near_segment(s)?)
}

fn near_line(line: Line, s: Segment) -> Ret {
    if s.slope()? == line.slope()? {
        return Ok(None);
    }
    nearest(s.near_line(line)?)
}

/// The same with a body that gives the result of a function.
macro_rules! ret {
    (|$a:ident : $x:ty, $b:ident : $y:ty| $body:expr) => {
        (|_s: &mut Session, c: &mut FnCall<'_>| -> Ret {
            let ($a, $b): ($x, $y) = (get(c.args, 0)?, get(c.args, 1)?);
            $body
        }) as teseladb_rel_core::PgFn
    };
}

fn far_circle(c: Circle, p: &Polygon) -> SqlResult<f64> {
    Ok(not_below_zero(sub(p.distance_to(c.center)?, c.radius)?))
}

fn is_same_circle(a: Circle, b: Circle) -> bool {
    (a.radius.is_nan() && b.radius.is_nan() || is_eq(a.radius, b.radius))
        && a.center.is_same(b.center)
}

fn low_x(c: Circle) -> SqlResult<f64> {
    sub(c.center.x, c.radius)
}

fn high_x(c: Circle) -> SqlResult<f64> {
    add(c.center.x, c.radius)
}

fn low_y(c: Circle) -> SqlResult<f64> {
    sub(c.center.y, c.radius)
}

fn high_y(c: Circle) -> SqlResult<f64> {
    add(c.center.y, c.radius)
}

fn far(a: Circle, b: Circle) -> SqlResult<f64> {
    a.center.distance(b.center)
}

fn register_points(table: &mut FnTable) {
    table.add(&[
        ("construct_point", f!(|x: f64, y: f64| Point { x, y })),
        ("point_left", f!(|a: Point, b: Point| is_lt(a.x, b.x))),
        ("point_right", f!(|a: Point, b: Point| is_gt(a.x, b.x))),
        ("point_above", f!(|a: Point, b: Point| is_gt(a.y, b.y))),
        ("point_below", f!(|a: Point, b: Point| is_lt(a.y, b.y))),
        ("point_vert", f!(|a: Point, b: Point| is_eq(a.x, b.x))),
        ("point_horiz", f!(|a: Point, b: Point| is_eq(a.y, b.y))),
        ("point_eq", f!(|a: Point, b: Point| a.is_same(b))),
        ("point_ne", f!(|a: Point, b: Point| !a.is_same(b))),
        ("point_distance", f!(|a: Point, b: Point| a.distance(b)?)),
        ("point_slope", f!(|a: Point, b: Point| a.slope(b)?)),
        ("point_add", f!(|a: Point, b: Point| a.plus(b)?)),
        ("point_sub", f!(|a: Point, b: Point| a.minus(b)?)),
        ("point_mul", f!(|a: Point, b: Point| a.times(b)?)),
        ("point_div", f!(|a: Point, b: Point| a.over(b)?)),
        ("point_box", f!(|p: Point| Corners::at(p))),
        ("points_box", f!(|a: Point, b: Point| Corners::new(a, b))),
    ]);
}

fn register_boxes(table: &mut FnTable) {
    table.add(&[
        ("box_same", f!(|a: Corners, b: Corners| a.high.is_same(b.high) && a.low.is_same(b.low))),
        ("box_overlap", f!(|a: Corners, b: Corners| a.overlaps(b))),
        ("box_left", f!(|a: Corners, b: Corners| is_lt(a.high.x, b.low.x))),
        ("box_overleft", f!(|a: Corners, b: Corners| is_le(a.high.x, b.high.x))),
        ("box_right", f!(|a: Corners, b: Corners| is_gt(a.low.x, b.high.x))),
        ("box_overright", f!(|a: Corners, b: Corners| is_ge(a.low.x, b.low.x))),
        ("box_below", f!(|a: Corners, b: Corners| is_lt(a.high.y, b.low.y))),
        ("box_overbelow", f!(|a: Corners, b: Corners| is_le(a.high.y, b.high.y))),
        ("box_above", f!(|a: Corners, b: Corners| is_gt(a.low.y, b.high.y))),
        ("box_overabove", f!(|a: Corners, b: Corners| is_ge(a.low.y, b.low.y))),
        ("box_contained", f!(|a: Corners, b: Corners| b.contains(a))),
        ("box_contain", f!(|a: Corners, b: Corners| a.contains(b))),
        ("box_below_eq", f!(|a: Corners, b: Corners| is_le(a.high.y, b.low.y))),
        ("box_above_eq", f!(|a: Corners, b: Corners| is_ge(a.low.y, b.high.y))),
        ("box_lt", f!(|a: Corners, b: Corners| is_lt(a.area()?, b.area()?))),
        ("box_gt", f!(|a: Corners, b: Corners| is_gt(a.area()?, b.area()?))),
        ("box_eq", f!(|a: Corners, b: Corners| is_eq(a.area()?, b.area()?))),
        ("box_le", f!(|a: Corners, b: Corners| is_le(a.area()?, b.area()?))),
        ("box_ge", f!(|a: Corners, b: Corners| is_ge(a.area()?, b.area()?))),
        ("box_area", f!(|b: Corners| b.area()?)),
        ("box_width", f!(|b: Corners| b.width()?)),
        ("box_height", f!(|b: Corners| b.height()?)),
        ("box_distance", f!(|a: Corners, b: Corners| a.center()?.distance(b.center()?)?)),
        ("box_center", soft!(|b: Corners| b.center())),
        ("box_intersect", some!(|a: Corners, b: Corners| a.intersection(b))),
        ("box_diagonal", f!(|b: Corners| Segment(b.high, b.low))),
        ("box_contain_pt", f!(|b: Corners, p: Point| b.has(p))),
        (
            "box_add",
            f!(|b: Corners, p: Point| Corners { high: b.high.plus(p)?, low: b.low.plus(p)? }),
        ),
        (
            "box_sub",
            f!(|b: Corners, p: Point| Corners { high: b.high.minus(p)?, low: b.low.minus(p)? }),
        ),
        ("box_mul", f!(|b: Corners, p: Point| Corners::new(b.high.times(p)?, b.low.times(p)?))),
        ("box_div", f!(|b: Corners, p: Point| Corners::new(b.high.over(p)?, b.low.over(p)?))),
        ("boxes_bound_box", f!(|a: Corners, b: Corners| a.union(b))),
        ("box_poly", f!(|b: Corners| polygon_of(b))),
        ("box_circle", soft!(|b: Corners| circle_around(b))),
    ]);
}

fn register_segments(table: &mut FnTable) {
    table.add(&[
        ("line_construct_pp", f!(|a: Point, b: Point| line_through(a, b)?)),
        ("line_intersect", f!(|a: Line, b: Line| a.crossing(b)?.is_some())),
        ("line_parallel", f!(|a: Line, b: Line| a.crossing(b)?.is_none())),
        ("line_perp", f!(|a: Line, b: Line| a.is_perpendicular(b)?)),
        ("line_vertical", f!(|l: Line| is_zero(l.b))),
        ("line_horizontal", f!(|l: Line| is_zero(l.a))),
        ("line_eq", f!(|a: Line, b: Line| a.is_same(b)?)),
        ("line_distance", f!(|a: Line, b: Line| a.distance(b)?)),
        ("line_interpt", some!(|a: Line, b: Line| a.crossing(b)?)),
        ("lseg_construct", f!(|a: Point, b: Point| Segment(a, b))),
        ("lseg_length", f!(|s: Segment| s.length()?)),
        ("lseg_intersect", f!(|a: Segment, b: Segment| a.crossing(b)?.is_some())),
        ("lseg_parallel", f!(|a: Segment, b: Segment| is_eq(a.slope()?, b.slope()?))),
        ("lseg_perp", f!(|a: Segment, b: Segment| is_eq(a.slope()?, b.inverse_slope()?))),
        ("lseg_vertical", f!(|s: Segment| is_eq(s.0.x, s.1.x))),
        ("lseg_horizontal", f!(|s: Segment| is_eq(s.0.y, s.1.y))),
        ("lseg_eq", f!(|a: Segment, b: Segment| a.0.is_same(b.0) && a.1.is_same(b.1))),
        ("lseg_ne", f!(|a: Segment, b: Segment| !a.0.is_same(b.0) || !a.1.is_same(b.1))),
        ("lseg_lt", f!(|a: Segment, b: Segment| is_lt(a.length()?, b.length()?))),
        ("lseg_le", f!(|a: Segment, b: Segment| is_le(a.length()?, b.length()?))),
        ("lseg_gt", f!(|a: Segment, b: Segment| is_gt(a.length()?, b.length()?))),
        ("lseg_ge", f!(|a: Segment, b: Segment| is_ge(a.length()?, b.length()?))),
        ("lseg_distance", f!(|a: Segment, b: Segment| a.near_segment(b)?.0)),
        ("lseg_center", soft!(|s: Segment| s.0.middle(s.1))),
        ("lseg_interpt", some!(|a: Segment, b: Segment| a.crossing(b)?)),
        ("on_pl", f!(|p: Point, l: Line| l.has(p)?)),
        ("on_ps", f!(|p: Point, s: Segment| s.has(p)?)),
        ("on_pb", f!(|p: Point, b: Corners| b.has(p))),
        ("on_ppath", f!(|p: Point, path: Path| path.has(p)?)),
        ("on_sl", f!(|s: Segment, l: Line| l.has(s.0)? && l.has(s.1)?)),
        ("on_sb", f!(|s: Segment, b: Corners| b.has(s.0) && b.has(s.1))),
        ("inter_sl", f!(|s: Segment, l: Line| s.crossing_line(l)?.is_some())),
        ("inter_sb", f!(|s: Segment, b: Corners| b.crosses(s)?)),
        ("inter_lb", f!(|l: Line, b: Corners| b.crosses_line(l)?)),
        ("close_pl", ret!(|p: Point, l: Line| nearest(l.near(p)?))),
        ("close_ps", ret!(|p: Point, s: Segment| nearest(s.near(p)?))),
        ("close_lseg", ret!(|a: Segment, b: Segment| near_segments(a, b))),
        ("close_pb", ret!(|p: Point, b: Corners| nearest(b.near(p)?))),
        ("close_ls", ret!(|l: Line, s: Segment| near_line(l, s))),
        ("close_sb", ret!(|s: Segment, b: Corners| nearest(b.near_segment(s)?))),
    ]);
}

fn register_distances(table: &mut FnTable) {
    table.add(&[
        ("dist_pl", f!(|p: Point, l: Line| l.near(p)?.0)),
        ("dist_lp", f!(|l: Line, p: Point| l.near(p)?.0)),
        ("dist_ps", f!(|p: Point, s: Segment| s.near(p)?.0)),
        ("dist_sp", f!(|s: Segment, p: Point| s.near(p)?.0)),
        ("dist_ppath", f!(|p: Point, path: Path| path.distance_to(p)?)),
        ("dist_pathp", f!(|path: Path, p: Point| path.distance_to(p)?)),
        ("dist_pb", f!(|p: Point, b: Corners| b.near(p)?.0)),
        ("dist_bp", f!(|b: Corners, p: Point| b.near(p)?.0)),
        ("dist_sl", f!(|s: Segment, l: Line| s.near_line(l)?.0)),
        ("dist_ls", f!(|l: Line, s: Segment| s.near_line(l)?.0)),
        ("dist_sb", f!(|s: Segment, b: Corners| b.distance_to(s)?)),
        ("dist_bs", f!(|b: Corners, s: Segment| b.distance_to(s)?)),
        ("dist_cpoly", f!(|c: Circle, p: Polygon| far_circle(c, &p)?)),
        ("dist_polyc", f!(|p: Polygon, c: Circle| far_circle(c, &p)?)),
        ("dist_ppoly", f!(|p: Point, polygon: Polygon| polygon.distance_to(p)?)),
        ("dist_polyp", f!(|polygon: Polygon, p: Point| polygon.distance_to(p)?)),
        ("dist_pc", f!(|p: Point, c: Circle| c.distance(p)?)),
        ("dist_cpoint", f!(|c: Circle, p: Point| c.distance(p)?)),
    ]);
}

fn register_paths(table: &mut FnTable) {
    table.add(&[
        ("path_area", some!(|p: Path| p.area()?)),
        ("path_n_lt", f!(|a: Path, b: Path| a.points.len() < b.points.len())),
        ("path_n_gt", f!(|a: Path, b: Path| a.points.len() > b.points.len())),
        ("path_n_eq", f!(|a: Path, b: Path| a.points.len() == b.points.len())),
        ("path_n_le", f!(|a: Path, b: Path| a.points.len() <= b.points.len())),
        ("path_n_ge", f!(|a: Path, b: Path| a.points.len() >= b.points.len())),
        ("path_isclosed", f!(|p: Path| p.is_closed)),
        ("path_isopen", f!(|p: Path| !p.is_closed)),
        ("path_npoints", f!(|p: Path| p.points.len() as i32)),
        ("path_close", f!(|p: Path| Path { is_closed: true, points: p.points })),
        ("path_open", f!(|p: Path| Path { is_closed: false, points: p.points })),
        ("path_inter", f!(|a: Path, b: Path| a.crosses(&b)?)),
        ("path_distance", some!(|a: Path, b: Path| a.distance(&b)?)),
        ("path_length", f!(|p: Path| p.length()?)),
        ("path_add", some!(|a: Path, b: Path| join(a, &b)?)),
        ("path_add_pt", f!(|path: Path, p: Point| path.map(|q| q.plus(p))?)),
        ("path_sub_pt", f!(|path: Path, p: Point| path.map(|q| q.minus(p))?)),
        ("path_mul_pt", f!(|path: Path, p: Point| path.map(|q| q.times(p))?)),
        ("path_div_pt", f!(|path: Path, p: Point| path.map(|q| q.over(p))?)),
        ("path_poly", soft!(|p: Path| to_polygon(p))),
        ("poly_left", f!(|a: Polygon, b: Polygon| a.bounds.high.x < b.bounds.low.x)),
        ("poly_overleft", f!(|a: Polygon, b: Polygon| a.bounds.high.x <= b.bounds.high.x)),
        ("poly_right", f!(|a: Polygon, b: Polygon| a.bounds.low.x > b.bounds.high.x)),
        ("poly_overright", f!(|a: Polygon, b: Polygon| a.bounds.low.x >= b.bounds.low.x)),
        ("poly_below", f!(|a: Polygon, b: Polygon| a.bounds.high.y < b.bounds.low.y)),
        ("poly_overbelow", f!(|a: Polygon, b: Polygon| a.bounds.high.y <= b.bounds.high.y)),
        ("poly_above", f!(|a: Polygon, b: Polygon| a.bounds.low.y > b.bounds.high.y)),
        ("poly_overabove", f!(|a: Polygon, b: Polygon| a.bounds.low.y >= b.bounds.low.y)),
        ("poly_same", f!(|a: Polygon, b: Polygon| a.is_same(&b))),
        ("poly_overlap", f!(|a: Polygon, b: Polygon| a.overlaps(&b)?)),
        ("poly_contain", contains),
        ("poly_contained", is_contained),
        ("poly_contain_pt", f!(|polygon: Polygon, p: Point| polygon.has(p)?)),
        ("pt_contained_poly", f!(|p: Point, polygon: Polygon| polygon.has(p)?)),
        ("poly_distance", some!(|a: Polygon, b: Polygon| a.distance(&b)?)),
        ("poly_npoints", f!(|p: Polygon| p.points.len() as i32)),
        ("poly_center", soft!(|p: Polygon| p.to_circle().map(|c| c.center))),
        ("poly_box", f!(|p: Polygon| p.bounds)),
        ("poly_path", f!(|p: Polygon| Path { is_closed: true, points: p.points })),
        ("poly_circle", soft!(|p: Polygon| p.to_circle())),
    ]);
}

fn register_circles(table: &mut FnTable) {
    table.add(&[
        ("circle_same", f!(|a: Circle, b: Circle| is_same_circle(a, b))),
        ("circle_overlap", f!(|a: Circle, b: Circle| is_le(far(a, b)?, add(a.radius, b.radius)?))),
        ("circle_overleft", f!(|a: Circle, b: Circle| is_le(high_x(a)?, high_x(b)?))),
        ("circle_left", f!(|a: Circle, b: Circle| is_lt(high_x(a)?, low_x(b)?))),
        ("circle_right", f!(|a: Circle, b: Circle| is_gt(low_x(a)?, high_x(b)?))),
        ("circle_overright", f!(|a: Circle, b: Circle| is_ge(low_x(a)?, low_x(b)?))),
        (
            "circle_contained",
            f!(|a: Circle, b: Circle| is_le(far(a, b)?, sub(b.radius, a.radius)?)),
        ),
        ("circle_contain", f!(|a: Circle, b: Circle| is_le(far(a, b)?, sub(a.radius, b.radius)?))),
        ("circle_below", f!(|a: Circle, b: Circle| is_lt(high_y(a)?, low_y(b)?))),
        ("circle_above", f!(|a: Circle, b: Circle| is_gt(low_y(a)?, high_y(b)?))),
        ("circle_overbelow", f!(|a: Circle, b: Circle| is_le(high_y(a)?, high_y(b)?))),
        ("circle_overabove", f!(|a: Circle, b: Circle| is_ge(low_y(a)?, low_y(b)?))),
        ("circle_eq", f!(|a: Circle, b: Circle| is_eq(a.area()?, b.area()?))),
        ("circle_ne", f!(|a: Circle, b: Circle| is_ne(a.area()?, b.area()?))),
        ("circle_lt", f!(|a: Circle, b: Circle| is_lt(a.area()?, b.area()?))),
        ("circle_gt", f!(|a: Circle, b: Circle| is_gt(a.area()?, b.area()?))),
        ("circle_le", f!(|a: Circle, b: Circle| is_le(a.area()?, b.area()?))),
        ("circle_ge", f!(|a: Circle, b: Circle| is_ge(a.area()?, b.area()?))),
        (
            "circle_add_pt",
            f!(|c: Circle, p: Point| Circle { center: c.center.plus(p)?, radius: c.radius }),
        ),
        (
            "circle_sub_pt",
            f!(|c: Circle, p: Point| Circle { center: c.center.minus(p)?, radius: c.radius }),
        ),
        (
            "circle_mul_pt",
            f!(|c: Circle, p: Point| Circle {
                center: c.center.times(p)?,
                radius: mul(c.radius, p.x.hypot(p.y))?
            }),
        ),
        (
            "circle_div_pt",
            f!(|c: Circle, p: Point| Circle {
                center: c.center.over(p)?,
                radius: crate::float::div(c.radius, p.x.hypot(p.y))?
            }),
        ),
        ("circle_area", f!(|c: Circle| c.area()?)),
        ("circle_diameter", f!(|c: Circle| mul(c.radius, 2.0)?)),
        ("circle_radius", f!(|c: Circle| c.radius)),
        (
            "circle_distance",
            f!(|a: Circle, b: Circle| not_below_zero(sub(far(a, b)?, add(a.radius, b.radius)?)?)),
        ),
        ("circle_contain_pt", f!(|c: Circle, p: Point| c.center.distance(p)? <= c.radius)),
        ("pt_contained_circle", f!(|p: Point, c: Circle| c.center.distance(p)? <= c.radius)),
        ("circle_center", f!(|c: Circle| c.center)),
        ("cr_circle", f!(|center: Point, radius: f64| Circle { center, radius })),
        ("circle_box", soft!(|c: Circle| c.inner_box())),
        ("circle_poly", soft!(|n: i32, c: Circle| Polygon::from_circle(n, c))),
        ("circle_to_poly", soft!(|c: Circle| Polygon::from_circle(12, c))),
    ]);
}

pub fn register(table: &mut FnTable) {
    register_points(table);
    register_boxes(table);
    register_segments(table);
    register_distances(table);
    register_paths(table);
    register_circles(table);
}
