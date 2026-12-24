//! `earthdistance`: the distances over the surface of the Earth. Almost all of it is SQL over `cube`. Translated from
//! contrib/earthdistance/earthdistance.c of the reference (see NOTICE).

use std::f64::consts::{PI, TAU};

use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlResult};
use teseladb_rel_types::geo::Point;
use teseladb_rel_types::support::Arg;

/// The radius of the Earth, in statute miles.
const RADIUS: f64 = 3958.747716;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "earthdistance",
    control: include_str!("../sql/earthdistance/earthdistance.control"),
    scripts: &[
        ("1.1", include_str!("../sql/earthdistance/earthdistance--1.1.sql")),
        ("1.0--1.1", include_str!("../sql/earthdistance/earthdistance--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../sql/earthdistance/earthdistance--1.1--1.2.sql")),
    ],
    library: "earthdistance",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[("geo_distance", geo_distance)];

/// The degrees as radians. The order of the operations is that of the reference, which gives the same last digit.
fn radians(degrees: f64) -> f64 {
    (degrees / 360.0) * TAU
}

/// The miles between two points, whose abscissa is the degrees to the west of Greenwich and whose ordinate is those over the
/// equator.
fn miles(a: Point, b: Point) -> f64 {
    let (latitude_a, latitude_b) = (radians(a.y), radians(b.y));
    let apart = (radians(a.x) - radians(b.x)).abs();
    let longitudes = if apart > PI { TAU - apart } else { apart };
    let half = ((latitude_a - latitude_b).abs() / 2.0).sin();
    let across = (longitudes / 2.0).sin();
    let sine = (half * half + latitude_a.cos() * latitude_b.cos() * across * across).sqrt();
    2.0 * RADIUS * if sine > 1.0 { 1.0 } else { sine }.asin()
}

fn geo_distance(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (a, b) = (Point::read(c.arg(0)?)?, Point::read(c.arg(1)?)?);
    Ok(Some(miles(a, b).into()))
}
