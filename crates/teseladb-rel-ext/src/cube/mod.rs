//! `cube`: boxes of up to a hundred dimensions, their distances and their index.

mod gist;
mod text;
mod value;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{FLOAT8OID, INT4OID};
use teseladb_rel_core::index_support::PLACEHOLDER;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    Datum, Extension, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states,
};
use teseladb_rel_types::float::extra_digits;
use teseladb_rel_types::wire::Message;

use value::{Cube, MAX_DIMENSIONS, POINT};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "cube",
    control: include_str!("../../sql/cube/cube.control"),
    scripts: &[
        ("1.2", include_str!("../../sql/cube/cube--1.2.sql")),
        ("1.0--1.1", include_str!("../../sql/cube/cube--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/cube/cube--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/cube/cube--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/cube/cube--1.3--1.4.sql")),
        ("1.4--1.5", include_str!("../../sql/cube/cube--1.4--1.5.sql")),
    ],
    library: "cube",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("cube_in", |_, c| match text::parse(c.arg_str(0)?) {
        Ok(cube) => Ok(Some(cube.to_datum())),
        Err(error) => c.soft_fail(error),
    }),
    ("cube_out", |s, c| Ok(Some(Datum::text(text::write(&cube(c, 0)?, extra_digits(s)))))),
    ("cube_recv", receive),
    ("cube_send", |_, c| {
        let cube = cube(c, 0)?;
        let mut out = cube.header().to_be_bytes().to_vec();
        cube.numbers().for_each(|n| out.extend_from_slice(&n.to_be_bytes()));
        Ok(Some(out.into()))
    }),
    ("cube_a_f8_f8", |_, c| {
        let [first, second] = [c.arg(0)?, c.arg(1)?].map(|a| elements(a, FLOAT8OID));
        let (first, second) = (first?, second?);
        check(first.len(), "can't extend cube")?;
        if first.len() != second.len() {
            return Err(bad_element("UR and LL arrays must be of same length"));
        }
        made(Cube::new(numbers(&first)?, numbers(&second)?))
    }),
    ("cube_a_f8", |_, c| {
        let corner = elements(c.arg(0)?, FLOAT8OID)?;
        check(corner.len(), "array is too long")?;
        made(Cube::point(numbers(&corner)?))
    }),
    ("cube_f8", |_, c| made(Cube::point(vec![c.arg_f64(0)?]))),
    ("cube_f8_f8", |_, c| made(Cube::new(vec![c.arg_f64(0)?], vec![c.arg_f64(1)?]))),
    ("cube_c_f8", |_, c| with_side(c, None)),
    ("cube_c_f8_f8", |_, c| with_side(c, Some(c.arg_f64(2)?))),
    ("cube_subset", |_, c| {
        let cube = cube(c, 0)?;
        let wanted = elements(c.arg(1)?, INT4OID)?;
        check(wanted.len(), "array is too long")?;
        // A dimension that is not one is taken past the last.
        let place = |i: i32| usize::try_from(i).ok().and_then(|i| i.checked_sub(1));
        let places = wanted.iter().map(|i| Ok(place(i.as_i32()?).unwrap_or(usize::MAX)));
        let subset = cube.subset(&places.collect::<SqlResult<Vec<_>>>()?);
        made(subset.ok_or_else(|| bad_element("Index out of bounds"))?)
    }),
    ("cube_dim", |_, c| Ok(Some((cube(c, 0)?.dimensions() as i32).into()))),
    ("cube_ll_coord", |_, c| end(c, Cube::low)),
    ("cube_ur_coord", |_, c| end(c, Cube::high)),
    ("cube_coord", |_, c| {
        let (cube, wanted) = (cube(c, 0)?, c.arg_i32(1)?);
        let corners = cube.corners();
        let place = usize::try_from(wanted).ok().and_then(|i| i.checked_sub(1));
        let found = place.and_then(|i| corners[0].iter().chain(corners[1]).nth(i));
        let message = || bad_element(format!("cube index {wanted} is out of bounds"));
        Ok(Some(found.copied().ok_or_else(message)?.into()))
    }),
    ("cube_coord_llur", |_, c| {
        coordinate(&cube(c, 0)?, c.arg_i32(1)?, true).map(|n| Some(n.into()))
    }),
    ("cube_eq", |_, c| compare(c, |o| o == 0)),
    ("cube_ne", |_, c| compare(c, |o| o != 0)),
    ("cube_lt", |_, c| compare(c, |o| o < 0)),
    ("cube_gt", |_, c| compare(c, |o| o > 0)),
    ("cube_le", |_, c| compare(c, |o| o <= 0)),
    ("cube_ge", |_, c| compare(c, |o| o >= 0)),
    ("cube_cmp", |_, c| compare(c, |o| o)),
    ("cube_contains", |_, c| Ok(Some(cube(c, 0)?.contains(&cube(c, 1)?).into()))),
    ("cube_contained", |_, c| Ok(Some(cube(c, 1)?.contains(&cube(c, 0)?).into()))),
    ("cube_overlap", |_, c| Ok(Some(cube(c, 0)?.overlaps(&cube(c, 1)?).into()))),
    ("cube_union", |_, c| made(cube(c, 0)?.union(&cube(c, 1)?))),
    ("cube_inter", |_, c| made(cube(c, 0)?.intersection(&cube(c, 1)?))),
    ("cube_size", |_, c| Ok(Some(cube(c, 0)?.size().into()))),
    ("cube_distance", |_, c| Ok(Some(euclidean(&cube(c, 0)?, &cube(c, 1)?).into()))),
    ("distance_taxicab", |_, c| Ok(Some(taxicab(&cube(c, 0)?, &cube(c, 1)?).into()))),
    ("distance_chebyshev", |_, c| Ok(Some(chebyshev(&cube(c, 0)?, &cube(c, 1)?).into()))),
    ("cube_is_point", |_, c| Ok(Some(cube(c, 0)?.is_point().into()))),
    ("cube_enlarge", |_, c| {
        let dimensions = usize::try_from(c.arg_i32(2)?).unwrap_or_default();
        made(cube(c, 0)?.enlarge(c.arg_f64(1)?, dimensions))
    }),
    ("g_cube_consistent", gist::consistent),
    ("g_cube_compress", |_, _| Ok(Some(PLACEHOLDER))),
    ("g_cube_decompress", |_, _| Ok(Some(PLACEHOLDER))),
    ("g_cube_penalty", gist::penalty),
    ("g_cube_picksplit", gist::pick_split),
    ("g_cube_union", gist::union),
    ("g_cube_same", gist::same),
    ("g_cube_distance", gist::distance),
];

fn cube(c: &FnCall<'_>, n: usize) -> SqlResult<Cube> {
    Cube::from_datum(c.arg(n)?)
}

fn made(cube: Cube) -> SqlResult<Option<Datum>> {
    Ok(Some(cube.to_datum()))
}

fn bad_element(message: impl Into<String>) -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message.into())
}

/// Fails with more dimensions than a box can have.
fn check(dimensions: usize, message: &str) -> SqlResult<()> {
    if dimensions <= MAX_DIMENSIONS {
        return Ok(());
    }
    let detail = format!("A cube cannot have more than {MAX_DIMENSIONS} dimensions.");
    Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message).detail(detail))
}

/// The elements of an array without nulls.
fn elements(array: &Datum, of: Oid) -> SqlResult<Vec<Datum>> {
    let layout = ElementLayout::builtin(of)
        .ok_or_else(|| SqlError::internal(format!("the layout of the type {of} is missing")))?;
    let values: Option<Vec<Datum>> = Array::from_datum(array, layout)?.values.into_iter().collect();
    values.ok_or_else(|| bad_element("cannot work with arrays containing NULLs"))
}

fn numbers(values: &[Datum]) -> SqlResult<Vec<f64>> {
    values.iter().map(Datum::as_f64).collect()
}

fn with_side(c: &FnCall<'_>, other: Option<f64>) -> SqlResult<Option<Datum>> {
    let cube = cube(c, 0)?;
    check(cube.dimensions() + 1, "can't extend cube")?;
    made(cube.with_side(c.arg_f64(1)?, other))
}

/// The end of a box in the dimension that is the second argument, or zero if it is not one.
fn end(c: &FnCall<'_>, of: fn(&Cube, usize) -> f64) -> SqlResult<Option<Datum>> {
    let place = usize::try_from(c.arg_i32(1)?).ok().and_then(|i| i.checked_sub(1));
    let cube = cube(c, 0)?;
    Ok(Some(place.map_or(0.0, |i| of(&cube, i)).into()))
}

fn compare<T: Into<Datum>>(c: &FnCall<'_>, is: impl Fn(i32) -> T) -> SqlResult<Option<Datum>> {
    Ok(Some(is(cube(c, 0)?.compare(&cube(c, 1)?) as i32).into()))
}

/// One of the ends of a box: 1 and 2 are the low and the high one of the first dimension, 3 and 4 those of the second. With
/// the sign changed, the number has it changed too. For the key of a page, the least that a row in it can give.
fn coordinate(cube: &Cube, wanted: i32, exact: bool) -> SqlResult<f64> {
    let Some(place) = (wanted.unsigned_abs() as usize).checked_sub(1) else {
        return Err(bad_element("zero cube index is not defined"));
    };
    let inverse = wanted < 0;
    let high = if exact { place % 2 == 1 } else { inverse };
    let end = if high { cube.high(place / 2) } else { cube.low(place / 2) };
    Ok(if inverse { -end } else { end })
}

fn euclidean(a: &Cube, b: &Cube) -> f64 {
    a.apart(b).fold(0.0, |all, d| all + d * d).sqrt()
}

fn taxicab(a: &Cube, b: &Cube) -> f64 {
    a.apart(b).fold(0.0, |all, d| all + d)
}

fn chebyshev(a: &Cube, b: &Cube) -> f64 {
    a.apart(b).fold(0.0, |most, d| if d > most { d } else { most })
}

fn receive(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Message::whole(c.arg_bytes(0)?, |message| {
        let header = message.i32()? as u32;
        check((header & !POINT) as usize, "cube dimension is too large")?;
        made(Cube::read(header, || message.f64())?)
    })
}
